use std::cell::{Cell, RefCell};

use super::*;

fn tmp_home(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("openhl-bugreport-{name}-{}", std::process::id()));
    let _ = std::fs::remove_file(d.join(STATE_FILE));
    std::fs::create_dir_all(&d).unwrap();
    d
}

// ---- Normaliser and fingerprint -----------------------------------------------------------------

#[test]
fn same_bug_on_two_machines_same_fingerprint() {
    let a = "opening C:\\Users\\Alice\\AppData\\Local\\OpenHL\\cache\\15938921\\rt\\world.json: The system cannot find the file specified. (os error 2)";
    let b = "opening D:\\Games\\OpenHL Home\\cache\\16000001\\rt\\world.json: The system cannot find the file specified. (os error 2)";
    assert_eq!(normalise(a), normalise(b));
    assert_eq!(normalise(a), "opening <path>: The system cannot find the file specified. (os error <n>)");
    let k = |s: &str| fingerprint(App::Launcher, Kind::Setup, &chain_key([s, "preparing the world"]));
    assert_eq!(k(a), k(b));
    assert_eq!(k(a).len(), 32);
    assert!(k(a).bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)));
    // A different app or kind is a different problem.
    assert_ne!(fingerprint(App::Client, Kind::Setup, "x"), fingerprint(App::Launcher, Kind::Setup, "x"));
    assert_ne!(fingerprint(App::Client, Kind::Setup, "x"), fingerprint(App::Client, Kind::Launch, "x"));
}

#[test]
fn normaliser_placeholders() {
    let cases = [
        ("index out of bounds: the len is 3 but the index is 7", "index out of bounds: the len is <n> but the index is <n>"),
        ("buffer 0x7ff6a1b2c3d4 freed twice", "buffer <hex> freed twice"),
        ("bad hash 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08", "bad hash <hex>"),
        ("certificate AB:CD:12:34:56:78:9A:BC changed", "certificate <hex> changed"),
        ("id 123e4567-e89b-12d3-a456-426614174000 gone", "id <hex> gone"),
        ("saving \"Ottoline Vex\" failed", "saving \"<s>\" failed"),
        ("1.5 GB free of 931,512 MB", "<n> GB free of <n> MB"),
        ("reading ~/x/y.pak: denied", "reading <path>: denied"),
        ("C:\\Program Files (x86)\\Steam\\steamapps\\common\\Hogwarts Legacy\\Phoenix is in use", "<path> is in use"),
        ("open /home/ada/.local/share/OpenHL/settings.ron failed", "open <path> failed"),
        ("  many\n\n  spaces\t", "many spaces"),
        ("and/or N/A stays words", "and/or N/A stays words"),
    ];
    for (input, want) in cases {
        assert_eq!(normalise(input), want, "{input}");
    }
}

#[test]
fn panic_key_drops_the_column_and_numbers() {
    let a = panic_key("crates\\client\\src\\net\\mod.rs:649:9", "called `Option::unwrap()` on a `None` value at frame 1234");
    let b = panic_key("crates/client/src/net/mod.rs:649:17", "called `Option::unwrap()` on a `None` value at frame 99");
    assert_eq!(a, b);
    assert!(a.starts_with("crates/client/src/net/mod.rs:649\n"), "{a}");
    assert_ne!(a, panic_key("crates/client/src/net/mod.rs:650:9", "called `Option::unwrap()` on a `None` value at frame 1"));
}

// ---- Text helpers ---------------------------------------------------------------------------------

#[test]
fn summary_is_one_short_line() {
    assert_eq!(one_line("\n\n  first\u{7} line  \nsecond", 300), "first line");
    assert_eq!(one_line(&"x".repeat(500), MAX_SUMMARY).chars().count(), MAX_SUMMARY);
    let r = Report::new(App::Client, Kind::Error, "k", &"é".repeat(400), String::new());
    assert_eq!(r.summary.chars().count(), MAX_SUMMARY);
}

#[test]
fn trimming_keeps_start_and_end() {
    let t = format!("START{}END", "é".repeat(10_000));
    let cut = trim_detail(&t, 1000);
    assert!(cut.len() <= 1000 && cut.starts_with("START") && cut.ends_with("END") && cut.contains("bytes cut"), "{}", cut.len());
    assert_eq!(trim_detail("short", 1000), "short");
    assert!(trim_detail(&t, 10).len() <= 10);
    assert_eq!(tail_lines("a\nb\nc\nd", 2), "c\nd");
}

#[test]
fn home_folder_becomes_tilde() {
    let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) else { return };
    let h = home.to_string_lossy().into_owned();
    if h.len() <= 3 {
        return;
    }
    let s = shorten_home(&format!("log at {h}\\AppData\\x.log and {}/y", h.replace('\\', "/")));
    assert!(!s.contains(&h) && s.contains("~\\AppData") && s.contains("~/y"), "{s}");
}

// ---- Payload -----------------------------------------------------------------------------------

fn meta() -> Meta {
    Meta { version: "1.0.0".into(), build: "1.0.0+abc".into(), os: "Windows 11 26200".into() }
}

#[test]
fn payload_has_exactly_the_contract_fields() {
    let r = Report::new(App::Installer, Kind::Install, "k", "Downloading failed", "detail".into());
    let v: serde_json::Value = serde_json::from_slice(&payload(&r, &meta(), "0123456789abcdef", 3)).unwrap();
    let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(keys, ["app", "build", "detail", "fingerprint", "install", "kind", "os", "repeats", "summary", "v", "version"]);
    assert!(v.get("server").is_none(), "a `server` field would make it a server report");
    assert_eq!(v["v"], 1);
    assert_eq!(v["app"], "installer");
    assert_eq!(v["kind"], "install");
    assert_eq!(v["repeats"], 3);
    assert_eq!(v["fingerprint"].as_str().unwrap().len(), 32);
}

#[test]
fn payload_never_exceeds_64_kib() {
    // Worst cases for JSON: quotes and control characters escape to 2 and 6 bytes.
    for fill in ["\"", "\u{1}", "a", "é", "\\"] {
        let r = Report::new(App::Client, Kind::Panic, "k", &fill.repeat(1000), fill.repeat(200_000));
        let body = payload(&r, &meta(), "0123456789abcdef", 0);
        assert!(body.len() <= MAX_BODY, "{fill:?}: {}", body.len());
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(v["detail"].as_str().unwrap().len() <= MAX_DETAIL);
        assert!(v["summary"].as_str().unwrap().chars().count() <= MAX_SUMMARY);
    }
}

#[test]
fn url_resolution() {
    assert_eq!(resolve_url(None, None).as_deref(), Some("https://api.openhl.app/v1/reports"));
    assert_eq!(resolve_url(Some("http://127.0.0.1:9/"), Some("https://x")).as_deref(), Some("http://127.0.0.1:9/v1/reports"));
    assert_eq!(resolve_url(None, Some("http://127.0.0.1:7")).as_deref(), Some("http://127.0.0.1:7/v1/reports"));
    assert_eq!(resolve_url(Some(" "), None), None, "empty = off");
}

#[test]
fn windows_names() {
    assert_eq!(windows_name(10, 26200), "Windows 11 26200");
    assert_eq!(windows_name(10, 19045), "Windows 10 19045");
    assert!(!os().is_empty());
}

// ---- Limits (injected clock) -------------------------------------------------------------------

#[test]
fn same_fingerprint_once_a_day_with_repeats() {
    let mut s = State::default();
    let t0 = 1_000_000;
    assert_eq!(s.admit("a", 1, t0), Some(0));
    s.mark_done("a", t0);
    for i in 1..=4 {
        assert_eq!(s.admit("a", 1, t0 + i * 600), None, "held within 24 h");
    }
    assert_eq!(s.seen["a"].held, 4);
    assert_eq!(s.admit("a", 2, t0 + SAME_EVERY), Some(5), "4 held + 2 now - this one");
    s.mark_done("a", t0 + SAME_EVERY);
    assert_eq!(s.seen["a"].held, 0);
}

#[test]
fn hourly_and_daily_caps() {
    let mut s = State::default();
    let t0 = 5_000_000;
    for i in 0..MAX_PER_HOUR {
        assert!(s.admit(&format!("h{i}"), 1, t0 + i as u64).is_some());
    }
    assert_eq!(s.admit("h-over", 1, t0 + 10), None, "6th in the hour");
    assert!(s.admit("h-later", 1, t0 + HOUR).is_some(), "the next hour has room");
    // Fill the day: 5 an hour for 4 hours = 20.
    let mut s = State::default();
    let mut n = 0;
    for h in 0..4u64 {
        for i in 0..MAX_PER_HOUR as u64 {
            assert!(s.admit(&format!("d{n}"), 1, t0 + h * HOUR + i).is_some());
            n += 1;
        }
    }
    assert_eq!(n, MAX_PER_DAY);
    assert_eq!(s.admit("d-over", 1, t0 + 5 * HOUR), None, "21st in the day");
    assert!(s.admit("d-next", 1, t0 + DAY + 4 * HOUR).is_some(), "a day later");
}

#[test]
fn a_429_blocks_for_retry_after_at_least_an_hour() {
    let mut s = State::default();
    s.block(100, Some(60));
    assert_eq!(s.blocked_until, 100 + MIN_BLOCK);
    assert_eq!(s.admit("x", 1, 100 + MIN_BLOCK - 1), None);
    assert!(s.admit("x", 1, 100 + MIN_BLOCK).is_some());
    s.block(1000, Some(DAY));
    assert_eq!(s.blocked_until, 1000 + DAY);
    s.block(1000, None);
    assert_eq!(s.blocked_until, 1000 + MIN_BLOCK);
}

#[test]
fn state_round_trips_and_install_id_is_stable() {
    let home = tmp_home("state");
    let mut s = State::load(&home);
    assert_eq!(s.consent, Consent::Ask);
    let id = s.install_id();
    assert_eq!(id.len(), 16);
    assert!(id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    s.consent = Consent::Always;
    s.save(&home).unwrap();
    let mut back = State::load(&home);
    assert_eq!(back.install_id(), id);
    assert_eq!(back.consent, Consent::Always);
    set_consent(&home, Consent::Never).unwrap();
    assert_eq!(consent(&home), Consent::Never);
    assert_eq!(State::load(&home).install, id, "the id survives a consent change");
    std::fs::write(State::path(&home), b"{ not json").unwrap();
    assert_eq!(State::load(&home), State::default(), "a broken file is a fresh one");
    assert_eq!(Consent::Ask.next().next().next(), Consent::Ask);
}

#[test]
fn injected_answers() {
    assert_eq!(dialog::parse_answer("send"), Some(Some(Answer { send: true, remember: false })));
    assert_eq!(dialog::parse_answer("always"), Some(Some(Answer { send: true, remember: true })));
    assert_eq!(dialog::parse_answer("dont"), Some(Some(Answer { send: false, remember: false })));
    assert_eq!(dialog::parse_answer("never"), Some(Some(Answer { send: false, remember: true })));
    assert_eq!(dialog::parse_answer("none"), Some(None));
    assert_eq!(dialog::parse_answer("maybe"), None);
}

// ---- The consent state machine -----------------------------------------------------------------

struct Rig {
    home: PathBuf,
    answer: Cell<Option<Answer>>,
    asked: Cell<u32>,
    posts: RefCell<Vec<serde_json::Value>>,
    status: Cell<u16>,
    now: Cell<u64>,
}

impl Rig {
    fn new(name: &str) -> Rig {
        Rig { home: tmp_home(name), answer: Cell::new(None), asked: Cell::new(0), posts: RefCell::new(vec![]), status: Cell::new(200), now: Cell::new(10_000_000) }
    }

    fn offer(&self, reports: Vec<Report>) -> Outcome {
        let transport = |_url: &str, body: &[u8]| -> Result<Reply, String> {
            assert!(body.len() <= MAX_BODY);
            self.posts.borrow_mut().push(serde_json::from_slice(body).unwrap());
            Ok(Reply { status: self.status.get(), retry_after: Some(7200), body: br#"{"ok":true,"known":false}"#.to_vec() })
        };
        let ask = || {
            self.asked.set(self.asked.get() + 1);
            self.answer.get()
        };
        let now = || self.now.get();
        let r = Reporter { meta: meta(), home: self.home.clone(), url: Some("http://127.0.0.1:1/v1/reports".into()), unattended: false, transport: &transport, ask: &ask, now: &now, log: &|_| {} };
        r.offer(reports)
    }
}

fn rep(tag: &str) -> Report {
    // Unique per test run: the once-per-process filter is global to the test binary.
    Report::new(App::Client, Kind::Error, &format!("{tag}-{}", std::process::id()), tag, format!("detail of {tag}"))
}

#[test]
fn ask_once_then_remember_send() {
    let rig = Rig::new("always");
    rig.answer.set(Some(Answer { send: true, remember: true }));
    assert_eq!(rig.offer(vec![rep("al-1"), rep("al-2")]), Outcome::Sent { sent: 2, known: 0 });
    assert_eq!(rig.asked.get(), 1, "one question for the batch");
    assert_eq!(consent(&rig.home), Consent::Always);
    rig.now.set(rig.now.get() + 2 * HOUR);
    assert_eq!(rig.offer(vec![rep("al-3")]), Outcome::Sent { sent: 1, known: 0 });
    assert_eq!(rig.asked.get(), 1, "Always: no more questions");
    let posts = rig.posts.borrow();
    assert_eq!(posts.len(), 3);
    assert!(posts.iter().all(|p| p["install"] == posts[0]["install"]), "one install id");
}

#[test]
fn dont_send_and_never() {
    let rig = Rig::new("never");
    rig.answer.set(Some(Answer { send: false, remember: false }));
    assert_eq!(rig.offer(vec![rep("nv-1")]), Outcome::Declined);
    assert_eq!(consent(&rig.home), Consent::Ask, "not remembered");
    assert!(rig.posts.borrow().is_empty());
    assert!(State::load(&rig.home).sends.is_empty(), "a decline uses no send budget");
    rig.answer.set(Some(Answer { send: false, remember: true }));
    assert_eq!(rig.offer(vec![rep("nv-2")]), Outcome::Declined);
    assert_eq!(consent(&rig.home), Consent::Never);
    let asked = rig.asked.get();
    assert_eq!(rig.offer(vec![rep("nv-3")]), Outcome::Off);
    assert_eq!(rig.asked.get(), asked, "Never: never asked again");
    assert!(rig.posts.borrow().is_empty(), "and never sent");
}

#[test]
fn no_dialog_means_no_send() {
    let rig = Rig::new("nodialog");
    rig.answer.set(None);
    assert_eq!(rig.offer(vec![rep("nd-1")]), Outcome::Declined);
    assert!(rig.posts.borrow().is_empty());
}

#[test]
fn a_repeating_error_is_offered_once_per_process() {
    let rig = Rig::new("loop");
    rig.answer.set(Some(Answer { send: true, remember: false }));
    let r = rep("lp-1");
    assert_eq!(rig.offer(vec![r.clone()]), Outcome::Sent { sent: 1, known: 0 });
    for _ in 0..50 {
        rig.now.set(rig.now.get() + 2 * DAY);
        assert_eq!(rig.offer(vec![r.clone()]), Outcome::Off);
    }
    assert_eq!(rig.asked.get(), 1, "never a dialog loop");
    assert_eq!(rig.posts.borrow().len(), 1);
}

#[test]
fn unattended_and_no_service_never_ask_or_send() {
    let rig = Rig::new("unattended");
    let transport = |_: &str, _: &[u8]| -> Result<Reply, String> { panic!("sent") };
    let ask = || -> Option<Answer> { panic!("asked") };
    let now = || 0;
    for (unattended, url) in [(true, Some("http://127.0.0.1:1/v1/reports".to_owned())), (false, None)] {
        let r = Reporter { meta: meta(), home: rig.home.clone(), url, unattended, transport: &transport, ask: &ask, now: &now, log: &|_| {} };
        assert_eq!(r.offer(vec![rep(&format!("un-{unattended}"))]), Outcome::Off);
    }
}

#[test]
fn a_429_stops_the_batch_and_later_sends() {
    let rig = Rig::new("busy");
    rig.answer.set(Some(Answer { send: true, remember: true }));
    rig.status.set(429);
    assert_eq!(rig.offer(vec![rep("b-1"), rep("b-2"), rep("b-3")]), Outcome::Sent { sent: 0, known: 0 });
    assert_eq!(rig.posts.borrow().len(), 1, "the rest of the batch is not tried");
    let st = State::load(&rig.home);
    assert_eq!(st.blocked_until, rig.now.get() + 7200);
    assert_eq!(st.seen.get(&rep("b-2").fingerprint).map(|s| s.held), Some(1), "kept for later");
    rig.status.set(200);
    rig.now.set(rig.now.get() + 3600);
    assert_eq!(rig.offer(vec![rep("b-4")]), Outcome::Held, "still blocked");
    rig.now.set(rig.now.get() + 3601);
    assert_eq!(rig.offer(vec![rep("b-5")]), Outcome::Sent { sent: 1, known: 0 });
}

#[test]
fn other_answers_are_dropped_by_status() {
    let rig = Rig::new("413");
    rig.answer.set(Some(Answer { send: true, remember: false }));
    rig.status.set(413);
    assert_eq!(rig.offer(vec![rep("t-1")]), Outcome::Sent { sent: 0, known: 0 });
    assert_eq!(rig.posts.borrow().len(), 1, "no retry");
}

#[test]
fn limits_hold_a_flood() {
    let rig = Rig::new("flood");
    rig.answer.set(Some(Answer { send: true, remember: true }));
    let batch: Vec<Report> = (0..30).map(|i| rep(&format!("fl-{i}"))).collect();
    assert_eq!(rig.offer(batch), Outcome::Sent { sent: MAX_PER_HOUR, known: 0 });
    assert_eq!(rig.posts.borrow().len(), MAX_PER_HOUR);
}

#[test]
fn automatic_reports_send_occurrences() {
    let rig = Rig::new("occurrences");
    rig.answer.set(Some(Answer { send: true, remember: false }));
    assert_eq!(rig.offer(vec![rep("occ")]), Outcome::Sent { sent: 1, known: 0 });
    assert_eq!(rig.posts.borrow()[0]["repeats"], 1, "one occurrence: 1 (1.0.2 sent 0, which the service refused)");
}

// ---- Written reports ----------------------------------------------------------------------------

#[test]
fn written_title_and_fingerprint() {
    let r = written("\u{feff}\n\n  ## Lumos goes dark  \r\n\r\nSteps:\r\n1. cast\r\n", "").unwrap();
    assert_eq!((r.app, r.kind, r.summary.as_str(), r.count), (App::Client, Kind::Report, "Lumos goes dark", 1));
    assert_eq!(r.detail, "\n\n  ## Lumos goes dark  \n\nSteps:\n1. cast\n","the text as written (LF line ends)");
    // Line ends, indentation and trailing blank lines don't make a new report; any word does.
    let same = written("## Lumos goes dark\nSteps: 1. cast\n\n\n", "## Log\nx").unwrap();
    assert_eq!(r.fingerprint, same.fingerprint, "the attachments are not part of it");
    assert!(same.detail.ends_with("1. cast\n\n## Log\nx\n"), "{:?}", same.detail);
    assert_ne!(r.fingerprint, written("## Lumos goes dark\nSteps: 2. cast", "").unwrap().fingerprint);
    assert_eq!(r.fingerprint.len(), 32);
    assert_eq!(written("x", "").unwrap().fingerprint, written("x", "").unwrap().fingerprint, "stable");
    for empty in ["", "  \n\t\n", "###\n#\n", "\u{feff}"] {
        assert!(written(empty, "").is_none(), "{empty:?}");
    }
    assert_eq!(written(&format!("# {}", "w".repeat(1000)), "").unwrap().summary.chars().count(), MAX_SUMMARY);
}

#[test]
fn written_reports_are_refused_not_cut() {
    let fits = written(&"a".repeat(MAX_DETAIL - 1), "").unwrap();
    let body = payload_whole(&fits, &meta(), "0123456789abcdef").unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["detail"].as_str().unwrap().len(), MAX_DETAIL, "whole");
    assert_eq!((v["kind"].as_str(), v["repeats"].as_u64()), (Some("report"), Some(1)));
    assert!(v.get("server").is_none());
    assert!(payload_whole(&written(&"a".repeat(MAX_DETAIL), "").unwrap(), &meta(), "").is_none(), "over by the closing newline");
    // Escapes: 40 KB of quotes is 80 KB of JSON.
    assert!(payload_whole(&written(&"\"".repeat(40_000), "").unwrap(), &meta(), "").is_none());
}

fn send_written(rig: &Rig, r: &Report, unattended: bool, answer: Result<Reply, String>) -> Written {
    let transport = |_url: &str, body: &[u8]| -> Result<Reply, String> {
        assert!(body.len() <= MAX_BODY);
        rig.posts.borrow_mut().push(serde_json::from_slice(body).unwrap());
        answer.clone()
    };
    let now = || rig.now.get();
    let ask = || -> Option<Answer> { panic!("a written report never asks") };
    let reporter = Reporter { meta: meta(), home: rig.home.clone(), url: Some("http://127.0.0.1:1/v1/reports".into()), unattended, transport: &transport, ask: &ask, now: &now, log: &|_| {} };
    reporter.send_written(r)
}

fn ok(known: bool) -> Result<Reply, String> {
    Ok(Reply { status: 200, retry_after: None, body: format!("{{\"ok\":true,\"known\":{known}}}").into_bytes() })
}

#[test]
fn written_send_then_already_sent() {
    let rig = Rig::new("written");
    set_consent(&rig.home, Consent::Never).unwrap();
    let r = written("# The owl post never arrives\nwhat happened", "").unwrap();
    // Running the command is the consent: Never and unattended runs don't stop it.
    assert_eq!(send_written(&rig, &r, true, ok(false)), Written::Sent { known: false });
    assert_eq!(rig.posts.borrow()[0]["kind"], "report");
    assert_eq!(send_written(&rig, &r, false, ok(false)), Written::AlreadySent);
    assert_eq!(rig.posts.borrow().len(), 1, "not posted again");
    rig.now.set(rig.now.get() + SAME_EVERY);
    assert_eq!(send_written(&rig, &r, false, ok(true)), Written::Sent { known: true });
    let st = State::load(&rig.home);
    assert_eq!((st.consent, st.sends.len()), (Consent::Never, 1), "the consent is untouched");
}

#[test]
fn written_send_failures() {
    let rig = Rig::new("written-fail");
    let r = |s: &str| written(&format!("# {s}"), "").unwrap();
    assert!(matches!(send_written(&rig, &r("offline"), false, Err("connection refused".into())), Written::Offline(e) if e.contains("refused")));
    assert!(State::load(&rig.home).sends.is_empty(), "an attempt that never arrived doesn't count");
    let bad = Ok(Reply { status: 400, retry_after: None, body: br#"{"error":"bad_request","message":"summary is empty"}"#.to_vec() });
    assert_eq!(send_written(&rig, &r("refused"), false, bad), Written::Refused(400, "summary is empty".into()));
    let busy = Ok(Reply { status: 429, retry_after: Some(7200), body: vec![] });
    let t0 = rig.now.get();
    assert_eq!(send_written(&rig, &r("busy"), false, busy), Written::Wait(t0 + 7200));
    let n = rig.posts.borrow().len();
    assert_eq!(send_written(&rig, &r("later"), false, ok(false)), Written::Wait(t0 + 7200), "blocked locally");
    assert_eq!(rig.posts.borrow().len(), n);
    let big = written(&"b".repeat(MAX_DETAIL + 10), "").unwrap();
    assert_eq!(send_written(&rig, &big, false, ok(false)), Written::TooLarge(big.detail.len()));
}

#[test]
fn written_sends_share_the_caps() {
    let rig = Rig::new("written-caps");
    let t0 = rig.now.get();
    for i in 0..MAX_PER_HOUR as u64 {
        rig.now.set(t0 + i * 60);
        assert_eq!(send_written(&rig, &written(&format!("# report {i}"), "").unwrap(), false, ok(false)), Written::Sent { known: false });
    }
    assert_eq!(send_written(&rig, &written("# one more", "").unwrap(), false, ok(false)), Written::Wait(t0 + HOUR), "when the oldest leaves the hour");
}
