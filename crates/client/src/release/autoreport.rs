//! Automatic error reports for `openhl.exe` (the `bugreport` crate; docs/legal/PRIVACY.md "Bug reports").
//!
//! Every failure the client shows the player, or exits on, comes here: [`error`] / [`text`] for an
//! internal error, [`expected`] for a condition that is not a bug (no network, a server offline,
//! a wrong password, a full disk, Hogwarts Legacy not installed). Expected ones are only logged.
//!
//! A report is written to `<home>/reports/pending/<pid>-<fingerprint>.json` and a detached
//! `openhl --send-reports <pid>` process asks the player and sends it, so a dying process never
//! waits on a dialog and the game's window is never blocked:
//!
//! - **Now** for a failure shown on a screen (prep, launch, sign-in).
//! - **At exit** for the panics and `error!` lines of a session: the error lines of our own crates
//!   (and wgpu's device-lost line) are collected with counts ([`Collector`]) and offered as ONE
//!   report, never one per line.
//! - **On the next start** for what a dead process left: a panic that ended the process, or a
//!   native crash (Windows: [`install_crash_filter`] writes `<pid>-native.txt`).
//!
//! The sender builds the detail: the error (or panic and backtrace), version, OS and GPU, and the
//! last 200 log lines, scrubbed like `openhl report` (`scrub::Scrub`: account, character and
//! server names; home folder `~`). Unattended runs never write, ask or send.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use bugreport::{App, Kind, Report};
use serde::{Deserialize, Serialize};
use shared::account::AccountError;

/// Hidden argument of the sender process.
pub const SEND_ARG: &str = "--send-reports";
/// Hidden self-test: `openhl --report-test` offers a deliberate error through the real path.
pub const TEST_ARG: &str = "--report-test";

static APP: OnceLock<App> = OnceLock::new();

/// Which program this process is (the launcher, or `openhl play` and the other tools).
pub fn set_app(app: App) {
    let _ = APP.set(app);
}

fn app() -> App {
    APP.get().copied().unwrap_or(App::Client)
}

fn unattended() -> bool {
    static U: OnceLock<bool> = OnceLock::new();
    *U.get_or_init(super::unattended)
}

fn pending_dir() -> Option<PathBuf> {
    shared::paths::openhl_path("reports").map(|d| d.join("pending"))
}

/// A report waiting for the sender (the raw, unscrubbed detail stays on this PC until then).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Pending {
    app: App,
    kind: Kind,
    fingerprint: String,
    summary: String,
    detail: String,
    /// The session's log file (its last lines go with the report).
    log: Option<PathBuf>,
    count: u32,
}

// ---- What is reported ---------------------------------------------------------------------------

/// Texts already handled (reported, or expected): the error-log collector skips lines containing them.
static HANDLED: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn handled(text: &str) {
    let n = bugreport::normalise(text);
    if n.len() >= 8
        && let Ok(mut h) = HANDLED.lock()
        && h.len() < 256
        && !h.contains(&n)
    {
        h.push(n);
    }
}

fn is_handled(normalised: &str) -> bool {
    HANDLED.lock().is_ok_and(|h| h.iter().any(|x| normalised.contains(x.as_str())))
}

/// A condition that is not a bug (no network, server offline, wrong password, a full disk, HL not
/// installed, the player cancelled): never reported, also not as an error-log line.
pub fn expected(text: &str) {
    handled(text);
}

/// An internal error, offered as a report now.
pub fn error(kind: Kind, e: &anyhow::Error) {
    let msgs: Vec<String> = e.chain().map(ToString::to_string).collect();
    for m in &msgs {
        handled(m);
    }
    handled(&format!("{e:#}"));
    let key = bugreport::chain_key(msgs.iter().map(String::as_str));
    submit(kind, &key, &format!("{e:#}"), format!("{e:?}"), true);
}

/// An internal error known only as text, offered as a report now.
pub fn text(kind: Kind, text: &str) {
    handled(text);
    submit(kind, &bugreport::chain_key([text]), text, text.to_owned(), true);
}

/// A setup failure (`openhl prepare`, the launcher's background prep): reported unless expected.
pub fn setup_failed(why: &str) {
    if expected_setup(why) {
        expected(why);
    } else {
        text(Kind::Setup, why);
    }
}

/// Setup outcomes that are the player's situation, not a bug.
pub fn expected_setup(why: &str) -> bool {
    const EXPECTED: [&str; 7] = [
        "not enough free disk space",
        "no Hogwarts Legacy install",
        "Hogwarts Legacy not found",
        "unknown argument",
        "damaged or unfinished cache file",
        "close the game and the server",
        "needs a folder",
    ];
    EXPECTED.iter().any(|x| why.contains(x))
}

/// An account / service answer that is our bug: one we can't read, or a server error (5xx other
/// than 503, which is a realm waking up). No network, a refused sign-in, a changed certificate: expected.
pub fn internal_account(e: &AccountError) -> bool {
    matches!(e, AccountError::Protocol(_)) || matches!(e, AccountError::Http { status, .. } if *status >= 500 && *status != 503)
}

/// A failed account or service call that ends on an error line.
pub fn account_failed(what: &str, e: &AccountError) {
    if internal_account(e) {
        text(Kind::Error, &format!("{what}: {e}"));
    } else {
        expected(&e.to_string());
    }
}

/// A failed launcher job: an account error is judged by [`account_failed`]; anything else is ours.
pub fn job_failed(what: &str, e: &anyhow::Error) {
    match e.chain().find_map(|c| c.downcast_ref::<AccountError>()) {
        Some(a) => account_failed(what, a),
        None => error(Kind::Error, &anyhow::anyhow!("{what}: {e:#}")),
    }
}

fn submit(kind: Kind, key: &str, summary: &str, detail: String, now: bool) {
    if unattended() {
        return;
    }
    let app = app();
    let fp = bugreport::fingerprint(app, kind, key);
    if !bugreport::first_in_process(&fp) {
        return;
    }
    let Some(home) = shared::paths::openhl_home() else { return };
    if bugreport::consent(&home) == bugreport::Consent::Never {
        return;
    }
    let p = Pending { app, kind, fingerprint: fp.clone(), summary: summary.to_owned(), detail, log: super::LOG_PATH.get().cloned(), count: 1 };
    if write_pending(&format!("{}-{fp}.json", std::process::id()), &p) && now {
        spawn_sender(true);
    }
}

fn write_pending(name: &str, p: &Pending) -> bool {
    let Some(dir) = pending_dir() else { return false };
    std::fs::create_dir_all(&dir).is_ok() && serde_json::to_vec(p).is_ok_and(|b| std::fs::write(dir.join(name), b).is_ok())
}

/// The panic hook's part (no dialog: the process may be dying; the sender runs at exit or next start).
pub fn panic(location: &str, message: &str, crash_text: &str) {
    if unattended() {
        return;
    }
    let key = bugreport::panic_key(location, message);
    handled(message);
    let fp = bugreport::fingerprint(app(), Kind::Panic, &key);
    if !bugreport::first_in_process(&fp) {
        return;
    }
    let p = Pending {
        app: app(),
        kind: Kind::Panic,
        fingerprint: fp.clone(),
        summary: format!("panicked at {location}: {message}"),
        detail: crash_text.to_owned(),
        log: super::LOG_PATH.get().cloned(),
        count: 1,
    };
    write_pending(&format!("{}-{fp}.json", std::process::id()), &p);
}

// ---- Session errors (`error!` lines) ------------------------------------------------------------

struct Logged {
    first: String,
    count: u32,
    order: usize,
}

static SESSION: Mutex<BTreeMap<String, Logged>> = Mutex::new(BTreeMap::new());
/// Distinct error lines kept per session.
const MAX_DISTINCT: usize = 40;

/// Targets whose `error!` lines are ours to report (plus wgpu's device-lost / validation line).
fn ours(target: &str) -> bool {
    ["client", "shared", "hlassets", "packs", "plugin_host", "bevy_render::error_handler"].iter().any(|p| target == *p || target.strip_prefix(p).is_some_and(|r| r.starts_with("::")))
}

/// One `error!` line (from [`Collector`]).
fn note_error(target: &str, message: &str) {
    if unattended() || !ours(target) {
        return;
    }
    let norm = bugreport::normalise(message);
    if is_handled(&norm) {
        return;
    }
    let key = format!("{target}\n{norm}");
    let new = {
        let Ok(mut s) = SESSION.lock() else { return };
        let n = s.len();
        match s.get_mut(&key) {
            Some(l) => {
                l.count = l.count.saturating_add(1);
                false
            }
            None if n < MAX_DISTINCT => {
                s.insert(key, Logged { first: format!("{target}: {}", bugreport::one_line(message, 2000)), count: 1, order: n });
                true
            }
            None => false,
        }
    };
    // Kept on disk at once, so a process that dies later still leaves it for the next start.
    if new {
        persist_session();
    }
}

/// The session's error lines as one pending report (fingerprint: the session's first error).
fn session_pending() -> Option<Pending> {
    let s = SESSION.lock().ok()?;
    let mut all: Vec<(&String, &Logged)> = s.iter().collect();
    all.sort_by_key(|(_, l)| l.order);
    let (key, first) = *all.first()?;
    let more = if all.len() > 1 { format!(" (+{} more)", all.len() - 1) } else { String::new() };
    let mut detail = format!("Errors logged in this session ({} distinct; count, first line):\n", all.len());
    for (_, l) in &all {
        detail.push_str(&format!("{:>6} x {}\n", l.count, l.first));
    }
    Some(Pending {
        app: app(),
        kind: Kind::Error,
        fingerprint: bugreport::fingerprint(app(), Kind::Error, key),
        summary: format!("{}{more}", bugreport::one_line(&first.first, 250)),
        detail,
        log: super::LOG_PATH.get().cloned(),
        count: first.count,
    })
}

fn persist_session() {
    if let Some(p) = session_pending() {
        write_pending(&format!("{}-session.json", std::process::id()), &p);
    }
}

/// The session ends (a clean exit, an error exit or a crash): its error lines are saved with their
/// final counts and the sender offers whatever this process left.
pub fn session_end() {
    if unattended() {
        return;
    }
    persist_session();
    let mine = format!("{}-", std::process::id());
    let any = pending_dir().is_some_and(|d| std::fs::read_dir(d).into_iter().flatten().flatten().any(|e| e.file_name().to_string_lossy().starts_with(&mine)));
    if any {
        spawn_sender(true);
    }
}

/// A windowed session starts: what an earlier process left (a crash, a hard exit) is offered now.
pub fn session_start() {
    if unattended() {
        return;
    }
    let mine = format!("{}-", std::process::id());
    let left = pending_dir().is_some_and(|d| {
        std::fs::read_dir(d).into_iter().flatten().flatten().any(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            !n.starts_with(&mine) && (n.ends_with(".json") || n.ends_with(".txt"))
        })
    });
    if left {
        spawn_sender(false);
    }
}

/// The tracing layer that feeds [`note_error`] (windowed sessions: `release::log_layer`).
pub struct Collector;

impl<S: bevy::log::tracing::Subscriber> bevy::log::tracing_subscriber::Layer<S> for Collector {
    fn on_event(&self, event: &bevy::log::tracing::Event<'_>, _ctx: bevy::log::tracing_subscriber::layer::Context<'_, S>) {
        let meta = event.metadata();
        if *meta.level() != bevy::log::Level::ERROR || !ours(meta.target()) {
            return;
        }
        struct Message(String);
        impl bevy::log::tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &bevy::log::tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                } else if self.0.len() < 1000 {
                    self.0.push_str(&format!(" {}={value:?}", field.name()));
                }
            }
        }
        let mut m = Message(String::new());
        event.record(&mut m);
        note_error(meta.target(), &m.0);
    }
}

// ---- The sender process -------------------------------------------------------------------------

/// Starts `openhl --send-reports [<pid>]`, detached (`mine`: also this process's reports).
fn spawn_sender(mine: bool) {
    let Ok(exe) = std::env::current_exe() else { return };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(SEND_ARG);
    if mine {
        cmd.arg(std::process::id().to_string());
    }
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW; and let its dialog come to the front.
        cmd.creation_flags(0x0800_0000);
        // SAFETY: plain Win32 call.
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(windows_sys::Win32::UI::WindowsAndMessaging::ASFW_ANY) };
    }
    if let Err(e) = cmd.spawn() {
        eprintln!("error report: could not start the sender ({e})");
    }
}

/// One sender at a time (`<pending>/.lock`; a lock older than 15 minutes is stale).
struct SendLock(PathBuf);

impl SendLock {
    fn take(dir: &Path) -> Option<SendLock> {
        let p = dir.join(".lock");
        let stale = std::fs::metadata(&p).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e.as_secs() > 15 * 60));
        if stale {
            let _ = std::fs::remove_file(&p);
        }
        std::fs::OpenOptions::new().write(true).create_new(true).open(&p).ok()?;
        Some(SendLock(p))
    }
}

impl Drop for SendLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn alive(pid: u32) -> bool {
    use sysinfo::{Pid, ProcessesToUpdate, System};
    let mut sys = System::new();
    let p = Pid::from_u32(pid);
    sys.refresh_processes(ProcessesToUpdate::Some(&[p]), true);
    sys.process(p).is_some()
}

/// The files the sender takes: those of `me`, and those of processes that have ended.
fn eligible(dir: &Path, me: Option<u32>) -> Vec<PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !(name.ends_with(".json") || name.ends_with(".txt")) {
            continue;
        }
        let Some(pid) = name.split('-').next().and_then(|p| p.parse::<u32>().ok()) else { continue };
        if Some(pid) == me || (pid != std::process::id() && !alive(pid)) {
            out.push(e.path());
        }
    }
    out.sort();
    out
}

/// `<pid>-native.txt` (written by the crash filter): `code=0x.. module=.. offset=0x..` and `log=<path>`.
fn native_pending(text: &str) -> Pending {
    let field = |k: &str| text.split_whitespace().find_map(|w| w.strip_prefix(k)).unwrap_or("?").to_owned();
    let (code, module, offset) = (field("code="), field("module="), field("offset="));
    let log = text.lines().find_map(|l| l.strip_prefix("log=")).map(PathBuf::from);
    let key = format!("{code} {module}+{offset}");
    Pending {
        app: app(),
        kind: Kind::Crash,
        fingerprint: bugreport::fingerprint(app(), Kind::Crash, &key),
        summary: format!("native crash {code} in {module}+{offset}"),
        detail: text.to_owned(),
        log,
        count: 1,
    }
}

/// The report as sent: header, the error, the last 200 log lines; scrubbed, trimmed.
fn finish(p: &Pending, names: &super::scrub::Scrub) -> Report {
    let mut d = format!("{}\nos: {}\n", shared::version::describe(shared::net::PROTOCOL_ID), bugreport::os());
    if let Ok(g) = std::fs::read_to_string(shared::paths::platform_home().unwrap_or_default().join("gpu_seen.txt")) {
        d.push_str(&format!("gpu: {}\n", bugreport::one_line(&g, 200)));
    }
    d.push_str(&format!("app: {}, kind: {}\n\n{}\n", p.app.as_str(), p.kind.as_str(), p.detail.trim_end()));
    if let Some(log) = &p.log {
        d.push_str(&format!("\n## Log, last 200 lines\n{}\n", bugreport::tail_lines(&bugreport::tail(log, 256 * 1024), 200)));
    }
    let detail = bugreport::trim_detail(&bugreport::shorten_home(&names.apply(&d)), bugreport::MAX_DETAIL);
    let summary = bugreport::shorten_home(&names.apply(&p.summary));
    Report { app: p.app, kind: p.kind, fingerprint: p.fingerprint.clone(), summary: bugreport::one_line(&summary, bugreport::MAX_SUMMARY), detail, count: p.count.max(1) }
}

/// Pending files read, merged by fingerprint.
fn collect(files: &[PathBuf], names: &super::scrub::Scrub) -> Vec<Report> {
    let mut by_fp: BTreeMap<String, Report> = BTreeMap::new();
    for f in files {
        let Ok(text) = std::fs::read_to_string(f) else { continue };
        let p = if f.extension().is_some_and(|x| x == "txt") { native_pending(&text) } else if let Ok(p) = serde_json::from_str::<Pending>(&text) { p } else { continue };
        match by_fp.get_mut(&p.fingerprint) {
            Some(r) => r.count = r.count.saturating_add(p.count.max(1)),
            None => {
                let r = finish(&p, names);
                by_fp.insert(r.fingerprint.clone(), r);
            }
        }
    }
    by_fp.into_values().collect()
}

/// The service through the client's own HTTPS client (5 s to connect, 10 s per step).
pub(super) struct Service;

impl bugreport::Transport for Service {
    fn post(&self, url: &str, json: &[u8]) -> Result<bugreport::Reply, String> {
        let t = std::time::Duration::from_secs;
        shared::account::public_post(url, json, t(5), t(10)).map(|(status, retry_after, body)| bugreport::Reply { status, retry_after, body }).map_err(|e| e.to_string())
    }
}

/// One line in `<home>/logs/error-reports.log` (kept under 256 KiB).
pub(super) fn local_log(line: &str) {
    let Some(p) = shared::paths::openhl_path("logs").map(|d| d.join("error-reports.log")) else { return };
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > 256 * 1024) {
        let _ = std::fs::remove_file(&p);
    }
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{} {line}", hlassets::cachecheck::utc_stamp(std::time::SystemTime::now()));
    }
}

/// `openhl --send-reports [<pid>]`: asks once about everything pending, sends, removes the files.
pub fn send_main(mut args: impl Iterator<Item = String>) {
    let me = args.next().and_then(|a| a.parse::<u32>().ok());
    let (Some(dir), Some(home)) = (pending_dir(), shared::paths::openhl_home()) else { return };
    let Some(_lock) = SendLock::take(&dir) else { return };
    let files = eligible(&dir, me);
    if files.is_empty() {
        return;
    }
    // The parent may still be writing its last lines: give it a moment.
    if me.is_some() {
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    let names = super::scrub::Scrub::from_files(&crate::launcher::settings_path());
    let reports = collect(&files, &names);
    let ask = || bugreport::dialog::ask(0);
    let reporter = bugreport::Reporter {
        meta: bugreport::Meta::new(shared::version::VERSION, &shared::version::build_stamp()),
        home,
        url: bugreport::url_from_env(),
        unattended: super::unattended(),
        transport: &Service,
        ask: &ask,
        now: &bugreport::unix_now,
        log: &local_log,
    };
    let outcome = reporter.offer(reports);
    local_log(&format!("{} pending file(s): {outcome:?}", files.len()));
    for f in files {
        let _ = std::fs::remove_file(f);
    }
}

/// `openhl --report-test`: one deliberate error through the real path (pending file, sender,
/// dialog, POST to `OPENHL_REPORT_URL`), without a game window.
pub fn test_main() {
    set_app(App::Launcher);
    text(Kind::Error, "report self-test: a deliberate error");
}

// ---- Native crashes (Windows) -------------------------------------------------------------------

/// A crash that is not a panic (an access violation in a driver, say) leaves
/// `<pid>-native.txt` for the next start. Installed once per windowed session.
pub fn install_crash_filter(log: Option<&Path>) {
    if unattended() {
        return;
    }
    #[cfg(windows)]
    if let Some(dir) = pending_dir()
        && std::fs::create_dir_all(&dir).is_ok()
    {
        native::install(&dir.join(format!("{}-native.txt", std::process::id())), log);
    }
    #[cfg(not(windows))]
    let _ = log;
}

#[cfg(windows)]
mod native {
    use std::path::Path;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_WRITE, HMODULE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, WriteFile};
    use windows_sys::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, SetUnhandledExceptionFilter};
    use windows_sys::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW};

    /// The file to write (wide, NUL-terminated) and its fixed second line (`log=<path>`).
    static TARGET: OnceLock<(Vec<u16>, Vec<u8>)> = OnceLock::new();
    static FIRED: AtomicBool = AtomicBool::new(false);

    pub fn install(file: &Path, log: Option<&Path>) {
        let wide: Vec<u16> = file.as_os_str().to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        let tail = log.map(|l| format!("log={}\n", l.display())).unwrap_or_default().into_bytes();
        if TARGET.set((wide, tail)).is_ok() {
            // SAFETY: registers a filter that only reads the exception record and writes one file.
            unsafe { SetUnhandledExceptionFilter(Some(filter)) };
        }
    }

    /// A fixed buffer as a `fmt::Write` (no allocation inside a crashing process).
    struct Buf<'a>(&'a mut [u8], usize);

    impl std::fmt::Write for Buf<'_> {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let n = s.len().min(self.0.len() - self.1);
            self.0[self.1..self.1 + n].copy_from_slice(&s.as_bytes()[..n]);
            self.1 += n;
            Ok(())
        }
    }

    unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
        use std::fmt::Write as _;
        const CONTINUE_SEARCH: i32 = 0;
        if FIRED.swap(true, Ordering::SeqCst) {
            return CONTINUE_SEARCH;
        }
        let Some((path, tail)) = TARGET.get() else { return CONTINUE_SEARCH };
        // SAFETY: the OS hands a valid record; every buffer below is on the stack, nothing allocates.
        unsafe {
            let rec = (*info).ExceptionRecord;
            if rec.is_null() {
                return CONTINUE_SEARCH;
            }
            let (code, addr) = ((*rec).ExceptionCode as u32, (*rec).ExceptionAddress);
            let mut module: HMODULE = std::ptr::null_mut();
            let mut name = [0u8; 128];
            let mut name_len = 0;
            let mut offset = addr as usize;
            if GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, addr as *const u16, &mut module) != 0 {
                offset = (addr as usize).wrapping_sub(module as usize);
                let mut wide = [0u16; 260];
                let n = GetModuleFileNameW(module, wide.as_mut_ptr(), wide.len() as u32) as usize;
                let start = wide[..n].iter().rposition(|c| *c == u16::from(b'\\')).map_or(0, |i| i + 1);
                for &c in &wide[start..n] {
                    if name_len < name.len() {
                        name[name_len] = if c < 0x80 && c > 0x20 { c as u8 } else { b'?' };
                        name_len += 1;
                    }
                }
            }
            let module_name = std::str::from_utf8(&name[..name_len]).unwrap_or("?");
            let mut line = [0u8; 256];
            let mut b = Buf(&mut line, 0);
            let _ = writeln!(b, "code=0x{code:08X} module={} offset=0x{offset:x}", if module_name.is_empty() { "?" } else { module_name });
            let used = b.1;
            let h = CreateFileW(path.as_ptr(), GENERIC_WRITE, 0, std::ptr::null(), CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, std::ptr::null_mut());
            if h != INVALID_HANDLE_VALUE {
                let mut w = 0u32;
                WriteFile(h, line.as_ptr(), used as u32, &mut w, std::ptr::null_mut());
                WriteFile(h, tail.as_ptr(), tail.len() as u32, &mut w, std::ptr::null_mut());
                CloseHandle(h);
            }
        }
        CONTINUE_SEARCH
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification() {
        assert!(internal_account(&AccountError::Protocol("bad json".into())));
        assert!(internal_account(&AccountError::Http { status: 500, message: "x".into(), code: String::new() }));
        for e in [
            AccountError::Network("refused".into()),
            AccountError::Tls("x".into()),
            AccountError::PinMismatch { expected: "a".into(), got: "b".into() },
            AccountError::Http { status: 401, message: "Wrong username or password.".into(), code: "bad_login".into() },
            AccountError::Http { status: 409, message: "full".into(), code: String::new() },
            AccountError::Http { status: 503, message: "waking".into(), code: String::new() },
        ] {
            assert!(!internal_account(&e), "{e:?}");
        }
        assert!(expected_setup(&crate::release::low_disk_message_text(1.2, Path::new("C:/x"))));
        assert!(expected_setup("no Hogwarts Legacy install"));
        assert!(!expected_setup("preparing the world: index.bin: unexpected end of file"));
    }

    #[test]
    fn only_our_crates_error_lines() {
        for t in ["client", "client::net", "hlassets::cache", "bevy_render::error_handler", "shared::account"] {
            assert!(ours(t), "{t}");
        }
        for t in ["wgpu_core::device", "bevy_render", "clientx", "lightyear::client", "naga"] {
            assert!(!ours(t), "{t}");
        }
    }

    #[test]
    fn native_marker_parses() {
        let p = native_pending("code=0xC0000005 module=nvwgf2umx.dll offset=0x1a2b3c\nlog=C:/x/openhl-1.log\n");
        assert_eq!(p.kind, Kind::Crash);
        assert_eq!(p.summary, "native crash 0xC0000005 in nvwgf2umx.dll+0x1a2b3c");
        assert_eq!(p.log.as_deref(), Some(Path::new("C:/x/openhl-1.log")));
        assert_eq!(p.fingerprint, native_pending("code=0xC0000005 module=nvwgf2umx.dll offset=0x1a2b3c\n").fingerprint, "the log path is not part of it");
    }

    /// The detail that leaves the PC: no account, character or server names, no home folder; the
    /// error and the log tail kept; never over the limit.
    #[test]
    fn detail_is_scrubbed_and_trimmed() {
        let dir = std::env::temp_dir().join(format!("openhl-autoreport-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("openhl-test.log");
        let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_else(|_| "/home/someone".into());
        let mut text = String::new();
        for i in 0..500 {
            text.push_str(&format!("INFO launcher: line {i}\n"));
        }
        text.push_str(&format!("INFO launcher: signed in as \"moonbadger42\" on play.example-realm.org:5000\nINFO net: remote player \"Strangerly\" appears\nINFO cache at {home}\\AppData\\Local\\OpenHL\n"));
        std::fs::write(&log, &text).unwrap();
        let mut names = super::super::scrub::Scrub::default();
        names.add("moonbadger42", super::super::scrub::ACCOUNT);
        names.add("Quillwright", super::super::scrub::CHARACTER);
        let p = Pending {
            app: App::Launcher,
            kind: Kind::Launch,
            fingerprint: "0".repeat(32),
            summary: "joining play.example-realm.org:5000 as \"Quillwright\" failed".into(),
            detail: format!("Error: couldn't start Quillwright's session\n{}", "backtrace frame\n".repeat(10_000)),
            log: Some(log.clone()),
            count: 3,
        };
        let r = finish(&p, &names);
        let all = format!("{}\n{}", r.summary, r.detail);
        for secret in ["moonbadger42", "play.example-realm.org", "Strangerly", "Quillwright"] {
            assert!(!all.contains(secret), "{secret} survived");
        }
        if home.len() > 3 {
            assert!(!all.contains(&home), "home folder survived");
        }
        assert!(r.detail.len() <= bugreport::MAX_DETAIL, "{}", r.detail.len());
        assert!(r.detail.contains("couldn't start") && r.detail.contains("line 499") && !r.detail.contains("line 299\n"), "the error and the last 200 lines");
        assert_eq!(r.count, 3);
        let _ = std::fs::remove_file(&log);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn pending_files_merge_by_fingerprint() {
        let dir = std::env::temp_dir().join(format!("openhl-autoreport-merge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = Pending { app: App::Client, kind: Kind::Panic, fingerprint: "a".repeat(32), summary: "s".into(), detail: "d".into(), log: None, count: 2 };
        let (a, b) = (dir.join("1-a.json"), dir.join("2-a.json"));
        std::fs::write(&a, serde_json::to_vec(&p).unwrap()).unwrap();
        std::fs::write(&b, serde_json::to_vec(&p).unwrap()).unwrap();
        let r = collect(&[a.clone(), b.clone()], &super::super::scrub::Scrub::default());
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].count, 4);
        for f in [a, b] {
            let _ = std::fs::remove_file(f);
        }
        let _ = std::fs::remove_dir(&dir);
    }

    /// The sender end to end against a local mock service on 127.0.0.1 (never the live one): the
    /// real HTTP client, the real payload, a 429 honoured.
    #[test]
    fn sends_to_a_local_mock_service() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/reports", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut got = vec![];
            for answer in ["HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 25\r\n\r\n{\"ok\":true,\"known\":false}", "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 7200\r\nContent-Length: 0\r\n\r\n"] {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = vec![];
                let mut chunk = [0u8; 8192];
                // Read the head, then Content-Length bytes of body.
                loop {
                    let n = s.read(&mut chunk).unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
                        let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).map_or(0, |v| v.trim().parse().unwrap());
                        while buf.len() < end + 4 + len {
                            let n = s.read(&mut chunk).unwrap();
                            buf.extend_from_slice(&chunk[..n]);
                        }
                        got.push((head, buf[end + 4..].to_vec()));
                        break;
                    }
                }
                s.write_all(answer.as_bytes()).unwrap();
            }
            got
        });
        let home = std::env::temp_dir().join(format!("openhl-autoreport-mock-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let _ = std::fs::remove_file(bugreport::State::path(&home));
        let tag = std::process::id();
        let reports: Vec<Report> = (0..3).map(|i| Report::new(App::Launcher, Kind::Setup, &format!("mock-{tag}-{i}"), &format!("mock failure {i}"), "detail".into())).collect();
        let ask = || Some(bugreport::Answer { send: true, remember: false });
        let reporter = bugreport::Reporter {
            meta: bugreport::Meta::new("1.0.0", "dev"),
            home: home.clone(),
            url: Some(url),
            unattended: false,
            transport: &Service,
            ask: &ask,
            now: &bugreport::unix_now,
            log: &|_| {},
        };
        assert_eq!(reporter.offer(reports), bugreport::Outcome::Sent { sent: 1, known: 0 });
        let got = server.join().unwrap();
        assert_eq!(got.len(), 2, "the third is not tried after the 429");
        assert!(got[0].0.starts_with("post /v1/reports "), "{}", got[0].0);
        let v: serde_json::Value = serde_json::from_slice(&got[0].1).unwrap();
        assert_eq!((v["v"].as_u64(), v["app"].as_str(), v["kind"].as_str()), (Some(1), Some("launcher"), Some("setup")));
        assert!(v.get("server").is_none());
        let st = bugreport::State::load(&home);
        assert!(st.blocked_until >= bugreport::unix_now() + 7000, "Retry-After honoured");
        let _ = std::fs::remove_file(bugreport::State::path(&home));
        let _ = std::fs::remove_dir(&home);
    }
}
