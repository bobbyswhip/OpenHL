//! Graceful shutdown that tells the players (docs/release/readiness-audit.md H5).
//!
//! `/quit [message]`, `/restart [message]` and Ctrl+C no longer drop every link at once: the server
//! first sends each connected client a [`ServerShutdown`] (inside a `ServerNotice`, so no protocol
//! change), gives it [`NOTICE_GRACE_S`] to leave, unlinks every client (they see Disconnected at
//! once instead of a timeout), then exits. Saving (`persist::flush_on_exit`) and the plugins'
//! `server-stopping` (`plugins::stopping`) still run on the `AppExit`, as before.
//!
//! Ctrl+C replaces Bevy's `TerminalCtrlCHandlerPlugin`: the first press starts this sequence, a
//! second press exits immediately (exit 130, as Bevy's handler did).

use std::sync::atomic::{AtomicU8, Ordering};

use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use shared::net::{ReliableChannel, ServerNotice, ServerShutdown};

/// Time the notice gets to reach the clients before their links are closed.
pub const NOTICE_GRACE_S: f32 = 0.5;
/// Time the disconnect packets get before the process exits.
const UNLINK_GRACE_S: f32 = 0.25;
/// Exit code of a Ctrl+C shutdown (Bevy's `TerminalCtrlCHandlerPlugin` used the same). RC63: SIGTERM
/// and SIGHUP (unix) take the same path (ctrlc's `termination` feature), so a systemd stop saves.
pub const CTRL_C_EXIT: u8 = 130;
/// RC63: exit code of an idle shutdown (`server.idle_exit_s`; BSD `EX_TEMPFAIL`).
pub const IDLE_EXIT: u8 = 75;
/// Shared store phase 6a: exit code of the stop after the database was unreachable for `realm.outage_stop_s`
/// (BSD `EX_UNAVAILABLE`): not a crash, not an idle sleep; systemd's `Restart=always` starts the realm again and
/// it waits for the database before taking players.
pub const STORE_EXIT: u8 = 69;

static CTRL_C: AtomicU8 = AtomicU8::new(0);

/// A shutdown in progress (or None).
#[derive(Resource, Default)]
pub struct Shutdown {
    pending: Option<Pending>,
}

struct Pending {
    notice: ServerShutdown,
    exit: AppExit,
    /// Real seconds when the notice went out (None: not sent yet).
    sent_at: Option<f32>,
    unlinked_at: Option<f32>,
    done: bool,
}

impl Shutdown {
    /// Starts a shutdown (a second request while one runs is ignored).
    pub fn request(&mut self, notice: ServerShutdown, exit: AppExit) {
        if self.pending.is_none() {
            self.pending = Some(Pending { notice, exit, sent_at: None, unlinked_at: None, done: false });
        }
    }

    pub fn in_progress(&self) -> bool {
        self.pending.is_some()
    }
}

pub struct ShutdownPlugin;

impl Plugin for ShutdownPlugin {
    fn build(&self, app: &mut App) {
        match install_signal_handler() {
            Ok(()) => info!("shutdown: Ctrl+C{} start the graceful shutdown", if cfg!(unix) { " / SIGTERM / SIGHUP" } else { "" }),
            Err(e) => warn!("shutdown: no Ctrl+C handler ({e}); use /quit"),
        }
        app.init_resource::<Shutdown>().init_resource::<IdleTimer>().add_systems(Update, (watch_ctrl_c, watch_idle, run_shutdown).chain());
    }
}

fn on_signal() {
    if CTRL_C.fetch_add(1, Ordering::SeqCst) > 0 {
        eprintln!("second Ctrl+C: exiting now (players were not told, nothing more is saved)");
        std::process::exit(CTRL_C_EXIT.into());
    }
}

/// RC63 (the first aarch64 realm: "no Ctrl+C handler (Ctrl-C signal handler already registered)"):
/// ctrlc's `try_set_handler` refuses when SIGINT, SIGTERM or SIGHUP is anything but the default,
/// including an *ignored* signal the process inherited (a background start from a script ignores
/// SIGINT, `nohup` ignores SIGHUP), so systemd / Spot stops killed the server unsaved. The server owns
/// these signals: `set_handler` replaces whatever was inherited. `OPENHL_CTRLC_OVERWRITE=0`: as before.
pub fn install_signal_handler() -> Result<(), ctrlc::Error> {
    if shared::social::env_on("OPENHL_CTRLC_OVERWRITE") { ctrlc::set_handler(on_signal) } else { ctrlc::try_set_handler(on_signal) }
}

fn watch_ctrl_c(mut shutdown: ResMut<Shutdown>) {
    if CTRL_C.load(Ordering::Relaxed) > 0 && !shutdown.in_progress() {
        println!("Ctrl+C: shutting down (press Ctrl+C again to exit at once)");
        shutdown.request(ServerShutdown { restarting: false, message: String::new() }, AppExit::from_code(CTRL_C_EXIT));
    }
}

/// RC63: how long the server has had nobody in it (no player body, parked or not, and no link).
#[derive(Resource, Default, Debug)]
pub struct IdleTimer {
    quiet_since: Option<f32>,
}

impl IdleTimer {
    /// One look at the server at `now` (real s): `busy` resets the timer. True once it has been quiet
    /// for `limit` s (`limit` 0: never).
    pub fn tick(&mut self, now: f32, busy: bool, limit: f32) -> bool {
        if busy || limit <= 0.0 {
            self.quiet_since = None;
            return false;
        }
        now - *self.quiet_since.get_or_insert(now) >= limit
    }
}

fn watch_idle(
    time: Res<Time<Real>>,
    mut idle: ResMut<IdleTimer>,
    mut shutdown: ResMut<Shutdown>,
    players: Query<(), With<crate::ServerPlayer>>,
    links: Query<(), With<ClientOf>>,
) {
    if shutdown.in_progress() {
        return;
    }
    let limit = crate::server_tuning::IDLE_EXIT_S.get();
    let busy = !players.is_empty() || !links.is_empty();
    if idle.tick(time.elapsed_secs(), busy, limit) {
        println!("idle: no players for {limit:.0}s, exiting to sleep");
        info!("idle: no players for {limit:.0}s, exiting to sleep");
        shutdown.request(ServerShutdown { restarting: false, message: String::new() }, AppExit::from_code(IDLE_EXIT));
    }
}

fn run_shutdown(
    time: Res<Time<Real>>,
    mut shutdown: ResMut<Shutdown>,
    mut links: Query<(Entity, &mut MessageSender<ServerNotice>), With<ClientOf>>,
    mut commands: Commands,
    mut exit: MessageWriter<AppExit>,
) {
    let Some(p) = shutdown.pending.as_mut() else { return };
    let now = time.elapsed_secs();
    if p.done {
        // The AppExit is out; keep writing it in case something swallowed the first frame.
        exit.write(p.exit.clone());
        return;
    }
    match (p.sent_at, p.unlinked_at) {
        (None, _) => {
            let notice = p.notice.notice();
            let mut n = 0;
            for (_, mut tx) in &mut links {
                tx.send::<ReliableChannel>(notice.clone());
                n += 1;
            }
            println!("shutting down: told {n} connected client(s) \"{}\"", notice.text);
            info!("shutdown: notice sent to {n} client(s): {}", notice.text);
            p.sent_at = Some(now);
            if n == 0 {
                p.unlinked_at = Some(now - UNLINK_GRACE_S);
            }
        }
        (Some(t), None) if now - t >= NOTICE_GRACE_S => {
            for (link, _) in &links {
                commands.trigger(Unlink { entity: link, reason: UnlinkReason::UserRequested(Some("server shutting down".into())) });
            }
            p.unlinked_at = Some(now);
        }
        (Some(_), Some(u)) if now - u >= UNLINK_GRACE_S => {
            exit.write(p.exit.clone());
            p.done = true;
        }
        _ => {}
    }
}

/// `/quit [message]` and `/restart [message]` (the console's words after the command).
pub fn console_request(restarting: bool, words: &[&str]) -> ServerShutdown {
    ServerShutdown { restarting, message: words.join(" ") }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shutdown systems initialise in a World with no clients and exit after the grace.
    #[test]
    fn shutdown_without_clients_exits() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<Shutdown>().add_systems(Update, (watch_ctrl_c, run_shutdown).chain());
        app.world_mut().resource_mut::<Shutdown>().request(console_request(true, &["back", "soon"]), AppExit::Success);
        let t0 = std::time::Instant::now();
        loop {
            app.update();
            if app.should_exit().is_some() {
                break;
            }
            assert!(t0.elapsed().as_secs_f32() < 5.0, "no AppExit");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(app.should_exit(), Some(AppExit::Success));
    }

    /// RC63 (aarch64 realm: no graceful stop): with SIGINT/SIGHUP/SIGTERM inherited as ignored (a
    /// background or `nohup` start), the server's handler still installs. Runs itself in a child whose
    /// shell ignores them first, so this test process never installs a global handler.
    #[cfg(unix)]
    #[test]
    fn signal_handler_installs_over_inherited_ignored_signals() {
        if std::env::var_os("OPENHL_SIGNAL_CHILD").is_some() {
            install_signal_handler().expect("installs over inherited ignored signals");
            return;
        }
        if !shared::social::env_on("OPENHL_CTRLC_OVERWRITE") {
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let script = "trap '' INT HUP TERM; exec \"$0\" --exact shutdown::tests::signal_handler_installs_over_inherited_ignored_signals --nocapture";
        let st = std::process::Command::new("sh").arg("-c").arg(script).arg(&exe).env("OPENHL_SIGNAL_CHILD", "1").status().unwrap();
        assert!(st.success(), "the child could not install the handler over ignored signals");
    }

    /// RC63: the idle timer runs only while nobody is in, a join resets it, 0 never fires.
    #[test]
    fn idle_timer_counts_quiet_time_and_a_join_resets_it() {
        let mut t = IdleTimer::default();
        assert!(!t.tick(0.0, false, 60.0));
        assert!(!t.tick(59.0, false, 60.0));
        assert!(!t.tick(70.0, true, 60.0), "a join resets it");
        assert!(!t.tick(80.0, false, 60.0));
        assert!(!t.tick(139.0, false, 60.0));
        assert!(t.tick(140.0, false, 60.0), "60 s quiet after the join left");
        let mut off = IdleTimer::default();
        assert!(!off.tick(0.0, false, 0.0) && !off.tick(1e6, false, 0.0), "0: never");
    }

    /// RC63: the idle watch initialises in a World and, with `server.idle_exit_s` at its default 0,
    /// never starts a shutdown on an empty server.
    #[test]
    fn idle_watch_initialises_and_is_off_by_default() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<Shutdown>().init_resource::<IdleTimer>().add_systems(Update, (watch_ctrl_c, watch_idle, run_shutdown).chain());
        for _ in 0..3 {
            app.update();
        }
        assert!(!app.world().resource::<Shutdown>().in_progress());
    }

    #[test]
    fn console_words_become_the_message() {
        let s = console_request(false, &["maintenance,", "back", "at", "6"]);
        assert_eq!(s.notice().text, "The server is shutting down. maintenance, back at 6");
        assert_eq!(console_request(true, &[]).notice().text, "The server is restarting.");
    }
}
