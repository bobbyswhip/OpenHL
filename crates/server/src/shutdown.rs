//! Graceful shutdown that tells the players (docs/release/readiness-audit.md H5).
//!
//! `/quit [message]`, `/restart [message]` and Ctrl+C no longer drop every link at once: the server
//! first sends each connected client a [`ServerShutdown`] (inside a `ServerNotice`, so no protocol
//! change), gives it [`NOTICE_GRACE_S`] to leave, unlinks every client (they see Disconnected at
//! once instead of a timeout), then exits. Saving (`persist::flush_on_exit`) and the plugins'
//! `server-stopping` (`plugins::stopping`) still run on the `AppExit`, as before.
//!
//! **Countdown** (`server.restart_countdown_s`, 60 s): `/restart` and `/quit` from the console first
//! count down while players are online, like an MMO's update timer. Everyone reads how long is left
//! in chat (at the start, then at 5 min, 2 min, 60, 30, 10 and 5..1 s; a toast too down to 5 s), can finish what
//! they are doing, and is saved when the server stops. `/restart 300 patch` picks the time,
//! `/restart now` skips it, `/cancel` calls it off. Ctrl+C, SIGTERM and the idle exit never wait.
//!
//! Ctrl+C replaces Bevy's `TerminalCtrlCHandlerPlugin`: the first press starts this sequence, a
//! second press exits immediately (exit 130, as Bevy's handler did).

use std::sync::atomic::{AtomicU8, Ordering};

use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use shared::net::{ReliableChannel, ServerNotice, ServerShutdown};
use shared::plugin_ui::{ChatChannel, ChatLine};
use shared::quests::{NoticeKind, QuestNotice, Txt};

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
    countdown: Option<Countdown>,
    /// A countdown was called off and the players have not been told yet (true: it was a restart).
    cancelled: Option<bool>,
}

/// A `/restart` or `/quit` that is still counting down.
struct Countdown {
    notice: ServerShutdown,
    exit: AppExit,
    secs: f32,
    /// Real seconds when it ends (None: not started yet).
    ends_at: Option<f32>,
    /// Seconds left at the last look (the announcements fire as it crosses [`MARKS`]).
    last_left: f32,
}

/// Seconds left at which everyone is told again.
const MARKS: [u32; 10] = [300, 120, 60, 30, 10, 5, 4, 3, 2, 1];

/// The mark crossed between two looks (`before` s left, now `left` s left), if any: the smallest one.
pub fn mark_crossed(before: f32, left: f32) -> Option<u32> {
    MARKS.iter().rev().copied().find(|m| (*m as f32) < before && left <= *m as f32)
}

/// One look at a countdown of `secs` (`last` s left at the previous look, infinite before the first; `left` now): what
/// to announce (the whole time first, then each mark as it is crossed) and the `last` to keep. That is never above
/// the mark just announced: `ends - now` can read 60.000004 on the first look, and the 60 was announced twice.
pub fn look(secs: f32, last: f32, left: f32) -> (Option<u32>, f32) {
    let say = if last.is_infinite() { Some(secs.ceil() as u32) } else { mark_crossed(last, left) };
    (say, say.map_or(left, |s| left.min(s as f32)))
}

/// "60 seconds", "1 second", "5 minutes".
pub fn span(secs: u32) -> String {
    match secs {
        1 => "1 second".into(),
        s if s >= 120 && s % 60 == 0 => format!("{} minutes", s / 60),
        s => format!("{s} seconds"),
    }
}

/// What players read while it counts down.
pub fn countdown_text(notice: &ServerShutdown, left: u32) -> String {
    let head = format!("The server {} in {}.", if notice.restarting { "restarts" } else { "shuts down" }, span(left));
    let msg = notice.message.trim();
    if msg.is_empty() { head } else { format!("{head} {msg}") }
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
        self.countdown = None;
        if self.pending.is_none() {
            self.pending = Some(Pending { notice, exit, sent_at: None, unlinked_at: None, done: false });
        }
    }

    pub fn in_progress(&self) -> bool {
        self.pending.is_some()
    }

    /// Starts a shutdown after `secs` of countdown (0: at once). A second one while one counts or runs is ignored.
    pub fn schedule(&mut self, notice: ServerShutdown, exit: AppExit, secs: f32) {
        if secs <= 0.0 {
            self.request(notice, exit);
        } else if self.pending.is_none() && self.countdown.is_none() {
            self.countdown = Some(Countdown { notice, exit, secs, ends_at: None, last_left: f32::INFINITY });
        }
    }

    pub fn counting(&self) -> bool {
        self.countdown.is_some()
    }

    /// `/cancel`: calls a countdown off (false: none was running, or the shutdown has already begun).
    pub fn cancel(&mut self) -> bool {
        self.cancelled = self.countdown.take().map(|c| c.notice.restarting);
        self.cancelled.is_some()
    }
}

pub struct ShutdownPlugin;

impl Plugin for ShutdownPlugin {
    fn build(&self, app: &mut App) {
        match install_signal_handler() {
            Ok(()) => info!("shutdown: Ctrl+C{} start the graceful shutdown", if cfg!(unix) { " / SIGTERM / SIGHUP" } else { "" }),
            Err(e) => warn!("shutdown: no Ctrl+C handler ({e}); use /quit"),
        }
        app.init_resource::<Shutdown>().init_resource::<IdleTimer>().add_systems(Update, (watch_ctrl_c, watch_idle, run_countdown, run_shutdown).chain());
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

type Tell<'w, 's> = Query<'w, 's, (&'static mut MessageSender<ChatLine>, &'static mut MessageSender<QuestNotice>), With<ClientOf>>;

/// Chat line to everyone connected, and a toast when `toast`.
fn tell_all(links: &mut Tell, header: &str, text: &str, toast: bool) -> usize {
    let mut n = 0;
    for (mut chat, mut notice) in links.iter_mut() {
        chat.send::<ReliableChannel>(ChatLine { channel: ChatChannel::System, from: None, text: text.to_owned(), system: true });
        if toast {
            notice.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Happening, header: Txt::en(header.to_owned()), text: Txt::en(text.to_owned()), have: 0, need: 0, quest: None });
        }
        n += 1;
    }
    n
}

/// Toasts stand one at a time for about 5 s (client `hudextra`): the last seconds (4..1) are chat lines only, or
/// they queued behind each other and "restarts in 3 seconds" showed after the server had gone.
pub fn toast_at(left: u32) -> bool {
    left >= 5
}

fn header(restarting: bool) -> &'static str {
    if restarting { "Server restart" } else { "Server shutdown" }
}

fn run_countdown(time: Res<Time<Real>>, mut shutdown: ResMut<Shutdown>, mut links: Tell) {
    if let Some(restarting) = shutdown.cancelled.take() {
        let text = if restarting { "The restart was called off." } else { "The shutdown was called off." };
        let n = tell_all(&mut links, header(restarting), text, true);
        println!("countdown called off: told {n} connected client(s)");
        info!("shutdown: countdown called off, {n} client(s) told");
    }
    let now = time.elapsed_secs();
    let Some(c) = shutdown.countdown.as_mut() else { return };
    let ends = *c.ends_at.get_or_insert(now + c.secs);
    let left = (ends - now).max(0.0);
    if left <= 0.0 {
        let c = shutdown.countdown.take().expect("checked above");
        shutdown.request(c.notice, c.exit);
        return;
    }
    let (say, last) = look(c.secs, c.last_left, left);
    c.last_left = last;
    if let Some(s) = say {
        let text = countdown_text(&c.notice, s);
        let n = tell_all(&mut links, header(c.notice.restarting), &text, toast_at(s));
        println!("countdown: told {n} connected client(s) \"{text}\"");
        info!("shutdown: countdown {s} s, {n} client(s) told");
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

/// `/quit [seconds|now] [message]`: the countdown and the notice. No number: `server.restart_countdown_s`
/// while anyone is connected, else none.
pub fn console_schedule(restarting: bool, words: &[&str], anyone_online: bool) -> (f32, ServerShutdown) {
    let (secs, rest) = match words.first().map(|w| w.to_ascii_lowercase()) {
        Some(w) if w == "now" => (Some(0.0), &words[1..]),
        Some(w) if w.parse::<u32>().is_ok() => (w.parse::<u32>().ok().map(|s| s.min(3600) as f32), &words[1..]),
        _ => (None, words),
    };
    let secs = secs.unwrap_or_else(|| if anyone_online { crate::server_tuning::RESTART_COUNTDOWN_S.get() } else { 0.0 });
    (secs, console_request(restarting, rest))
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
    fn countdown_marks_and_words() {
        assert_eq!(mark_crossed(61.0, 60.0), Some(60));
        assert_eq!(mark_crossed(60.0, 59.9), None, "each mark once");
        assert_eq!(mark_crossed(45.0, 44.0), None);
        assert_eq!(mark_crossed(12.0, 4.5), Some(5), "a long frame says the nearest mark");
        assert_eq!(mark_crossed(1.2, 0.9), Some(1));
        assert_eq!((span(1).as_str(), span(60).as_str(), span(90).as_str(), span(300).as_str()), ("1 second", "60 seconds", "90 seconds", "5 minutes"));
        assert_eq!(countdown_text(&console_request(true, &["Back", "in", "a", "minute."]), 60), "The server restarts in 60 seconds. Back in a minute.");
        assert_eq!(countdown_text(&console_request(false, &[]), 5), "The server shuts down in 5 seconds.");
    }

    /// Toasts down to 5 s (each stands about 5 s); the last four seconds are chat lines only.
    #[test]
    fn countdown_toasts_never_pile_up() {
        let toasted: Vec<u32> = MARKS.iter().copied().filter(|m| toast_at(*m)).collect();
        assert_eq!(toasted, [300, 120, 60, 30, 10, 5]);
    }

    /// The opening announcement is said once, even when the first look reads a hair over the whole time.
    #[test]
    fn the_whole_time_is_said_once() {
        let (say, last) = look(60.0, f32::INFINITY, 60.000004);
        assert_eq!(say, Some(60));
        assert_eq!(look(60.0, last, 59.99).0, None, "not the 60 mark again");
        assert_eq!(look(60.0, 30.2, 29.9).0, Some(30));
        assert_eq!(look(90.0, f32::INFINITY, 90.0), (Some(90), 90.0));
    }

    #[test]
    fn console_picks_the_countdown() {
        let d = crate::server_tuning::RESTART_COUNTDOWN_S.get();
        assert_eq!(console_schedule(true, &[], true), (d, console_request(true, &[])));
        assert_eq!(console_schedule(true, &[], false).0, 0.0, "nobody online: no wait");
        assert_eq!(console_schedule(true, &["now", "hotfix"], true), (0.0, console_request(true, &["hotfix"])));
        assert_eq!(console_schedule(false, &["300", "new", "build"], false), (300.0, console_request(false, &["new", "build"])));
        assert_eq!(console_schedule(false, &["maintenance"], false), (0.0, console_request(false, &["maintenance"])));
    }

    /// A countdown waits, can be called off, and otherwise ends in the ordinary shutdown.
    #[test]
    fn countdown_then_shutdown_and_cancel() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<Shutdown>().add_systems(Update, (run_countdown, run_shutdown).chain());
        app.world_mut().resource_mut::<Shutdown>().schedule(console_request(true, &[]), AppExit::Success, 30.0);
        app.update();
        assert!(app.world().resource::<Shutdown>().counting() && !app.world().resource::<Shutdown>().in_progress());
        assert!(app.should_exit().is_none());
        assert!(app.world_mut().resource_mut::<Shutdown>().cancel());
        app.update();
        assert!(!app.world().resource::<Shutdown>().counting());
        assert!(!app.world_mut().resource_mut::<Shutdown>().cancel(), "nothing left to call off");
        app.world_mut().resource_mut::<Shutdown>().schedule(console_request(true, &[]), AppExit::Success, 0.2);
        let t0 = std::time::Instant::now();
        while app.should_exit().is_none() {
            app.update();
            assert!(t0.elapsed().as_secs_f32() < 5.0, "no AppExit");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(t0.elapsed().as_secs_f32() >= 0.2);
    }

    #[test]
    fn console_words_become_the_message() {
        let s = console_request(false, &["maintenance,", "back", "at", "6"]);
        assert_eq!(s.notice().text, "The server is shutting down. maintenance, back at 6");
        assert_eq!(console_request(true, &[]).notice().text, "The server is restarting.");
    }
}
