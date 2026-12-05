//! `openhl report <file>`: sends a bug report the player (or an AI agent helping them) wrote, a text
//! or Markdown file, as kind `report` ([`bugreport::written`]). Running the command is the consent:
//! no dialog. The text goes as written, the home folder shortened to `~`. `--attach-log` adds the
//! end of the newest log and `hardware.ron`, scrubbed like the automatic reports, when they fit.
//! Too large is refused, never cut.

use std::io::Read;

use anyhow::{Context, Result, anyhow, bail};
use bugreport::{MAX_DETAIL, Meta, Report, Written};

/// Log lines `--attach-log` tries, most first (fewer when they don't fit).
const LOG_LINES: [usize; 4] = [200, 100, 50, 20];

/// Log lines `--attach-log` also keeps from anywhere in the log, however old: the pipeline and
/// shader caches' summaries, the compile cap, system sleep (1.0.8: the lines that explain a slow
/// load were never in the last 200).
const KEY_LINES: [&str; 4] = ["pipeline cache:", "shader translate:", "pipelines: ", "frames: resumed after"];
/// The first and the last key lines kept (the first: the cache file as the launch found it).
const KEY_FIRST: usize = 2;
const KEY_LAST: usize = 22;

/// `openhl report <file|-> [--attach-log]`.
pub fn main(file: &str, attach: bool) -> Result<()> {
    let text = read(file)?;
    let meta = Meta::new(shared::version::VERSION, &shared::version::build_stamp());
    let (log, hardware, names) = if attach {
        let log = super::logs_dir().and_then(|d| super::newest(&d, "openhl-").into_iter().next());
        let log = log.map(|p| {
            let keys = key_lines(&String::from_utf8_lossy(&std::fs::read(&p).unwrap_or_default()));
            (p.file_name().unwrap_or_default().to_string_lossy().into_owned(), bugreport::tail(&p, 256 * 1024), keys)
        });
        (log, std::fs::read_to_string(crate::hw::detect::record_path()).ok(), super::scrub::Scrub::from_files(&crate::launcher::settings_path()))
    } else {
        (None, None, super::scrub::Scrub::default())
    };
    let report = build(&text, log.as_ref().map(|(n, t, k)| (n.as_str(), t.as_str(), k.as_slice())), hardware.as_deref(), &names, &meta)?;
    let home = shared::paths::openhl_home().context("no per-user data folder (set OPENHL_HOME)")?;
    let reporter = bugreport::Reporter {
        meta,
        home,
        url: bugreport::url_from_env(),
        unattended: false,
        transport: &super::autoreport::Service,
        ask: &|| None,
        now: &bugreport::unix_now,
        log: &super::autoreport::local_log,
    };
    say(reporter.send_written(&report), bugreport::unix_now())
}

/// The file's text (`-`: standard input). UTF-8, or UTF-16 with its byte-order mark (what
/// Windows PowerShell 5.1 writes).
fn read(file: &str) -> Result<String> {
    let mut b = vec![];
    if file == "-" {
        std::io::stdin().read_to_end(&mut b).map_err(|e| anyhow!("Can't read the input: {e}"))?;
    } else {
        let len = std::fs::metadata(file).map_err(|e| anyhow!("Can't read {file}: {e}"))?.len();
        if len > 4 * MAX_DETAIL as u64 {
            bail!(too_large(len as usize));
        }
        b = std::fs::read(file).map_err(|e| anyhow!("Can't read {file}: {e}"))?;
    }
    decode(&b).ok_or_else(|| anyhow!("{} is not text (save it as UTF-8).", if file == "-" { "The input" } else { file }))
}

fn decode(b: &[u8]) -> Option<String> {
    if let [0xFF, 0xFE, rest @ ..] = b {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return String::from_utf16(&units).ok();
    }
    String::from_utf8(b.to_vec()).ok()
}

fn too_large(bytes: usize) -> String {
    format!("Too large: {} KB. The limit is {} KB.", bytes.div_ceil(1024), MAX_DETAIL / 1024)
}

/// The [`KEY_LINES`] of a whole log: the first [`KEY_FIRST`] and the last [`KEY_LAST`].
fn key_lines(log: &str) -> Vec<String> {
    let mut first = vec![];
    let mut last = std::collections::VecDeque::new();
    for line in log.lines().filter(|l| KEY_LINES.iter().any(|k| l.contains(k))) {
        if first.len() < KEY_FIRST {
            first.push(line.to_owned());
        } else {
            last.push_back(line.to_owned());
            if last.len() > KEY_LAST {
                last.pop_front();
            }
        }
    }
    first.extend(last);
    first
}

/// The report: the written text, then (when given and they fit) `hardware.ron`, the log's key
/// lines its tail lacks ([`KEY_LINES`]) and its last lines, all scrubbed (`names`, home folder).
/// Errors: empty, or the text alone over the limit.
fn build(text: &str, log: Option<(&str, &str, &[String])>, hardware: Option<&str>, names: &super::scrub::Scrub, meta: &Meta) -> Result<Report> {
    let text = bugreport::shorten_home(text);
    let fits = |extra: &[String]| bugreport::written(&text, &extra.join("\n\n")).filter(|r| bugreport::payload_whole(r, meta, &"0".repeat(16)).is_some());
    let Some(alone) = bugreport::written(&text, "") else { bail!("The report is empty.") };
    if fits(&[]).is_none() {
        bail!(too_large(alone.detail.len().max(MAX_DETAIL + 1)));
    }
    let clean = |t: &str| bugreport::shorten_home(&names.apply(t)).trim_end().to_owned();
    let mut extra = vec![];
    if let Some(h) = hardware {
        extra.push(format!("## hardware.ron\n\n```\n{}\n```", clean(h)));
        if fits(&extra).is_none() {
            extra.pop();
        }
    }
    if let Some((name, t, keys)) = log {
        // With the key lines; without them only when not even the shortest tail fits beside them.
        'tried: for with_keys in [true, false] {
            for n in LOG_LINES {
                let tail = bugreport::tail_lines(t, n);
                let older: Vec<&str> = keys.iter().map(String::as_str).filter(|k| with_keys && !tail.contains(k)).collect();
                let added = if older.is_empty() { 1 } else { 2 };
                if !older.is_empty() {
                    extra.push(format!("## Log {name}, key lines from earlier\n\n```\n{}\n```", clean(&older.join("\n"))));
                }
                extra.push(format!("## Log {name}, last {n} lines\n\n```\n{}\n```", clean(&tail)));
                if fits(&extra).is_some() {
                    break 'tried;
                }
                extra.truncate(extra.len() - added);
            }
        }
    }
    Ok(fits(&extra).unwrap_or(alone))
}

/// One line on success; a short plain reason (an error: exit 1) otherwise.
fn say(w: Written, now: u64) -> Result<()> {
    match w {
        Written::Sent { known: false } => println!("Report sent."),
        Written::Sent { known: true } => println!("Already received."),
        Written::AlreadySent => println!("Already sent."),
        Written::TooLarge(n) => bail!(too_large(n)),
        Written::Wait(t) => bail!("Not sent: too many reports from this PC. Try again in {}.", wait_text(t.saturating_sub(now))),
        Written::Refused(status, m) => bail!("Not sent: the report service said no (HTTP {status}{}).", if m.is_empty() { String::new() } else { format!(": {m}") }),
        Written::Offline(e) => {
            super::autoreport::local_log(&format!("written report not sent: {e}"));
            bail!("Not sent: can't reach the report service. Check your connection and try again.")
        }
    }
    Ok(())
}

fn wait_text(secs: u64) -> String {
    let m = secs.div_ceil(60).max(1);
    match m {
        1 => "1 minute".into(),
        2..90 => format!("{m} minutes"),
        _ => format!("{} hours", m.div_ceil(60)),
    }
}

#[cfg(test)]
mod tests {
    use super::super::scrub::{ACCOUNT, CHARACTER, Scrub};
    use super::*;

    fn meta() -> Meta {
        Meta::new("1.0.2", "1.0.2+0123456789ab")
    }

    #[test]
    fn title_size_and_reading() {
        let r = build("\n# FPS drops in Hogsmeade\n\nSteps: walk in.\n", None, None, &Scrub::default(), &meta()).unwrap();
        assert_eq!((r.summary.as_str(), r.kind), ("FPS drops in Hogsmeade", bugreport::Kind::Report));
        assert_eq!(r.fingerprint, build("# FPS drops in Hogsmeade\r\n\r\nSteps: walk in.", None, None, &Scrub::default(), &meta()).unwrap().fingerprint, "same text, same report");
        let e = build(&"x".repeat(60 * 1024), None, None, &Scrub::default(), &meta()).unwrap_err().to_string();
        assert_eq!(e, "Too large: 61 KB. The limit is 48 KB.");
        assert_eq!(build(" \n#\n", None, None, &Scrub::default(), &meta()).unwrap_err().to_string(), "The report is empty.");
        // PowerShell 5.1's `>` writes UTF-16 with a byte-order mark.
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain("# Hé\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(decode(&utf16).as_deref(), Some("# Hé\n"));
        assert_eq!(decode(&[0xC3, 0x28]), None);
        assert_eq!((wait_text(30), wait_text(600), wait_text(7200)), ("1 minute".into(), "10 minutes".into(), "2 hours".into()));
    }

    /// `--attach-log`: the log tail and hardware.ron go scrubbed (names, addresses, the home
    /// folder) and only as much as fits; the written text is never touched or cut.
    #[test]
    fn attach_log_is_scrubbed_and_fits() {
        let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_else(|_| "/home/someone".into());
        let mut names = Scrub::default();
        names.add("moonbadger42", ACCOUNT);
        names.add("Quillwright", CHARACTER);
        let mut log = String::new();
        for i in 0..400 {
            log.push_str(&format!("INFO client: line {i} {}\n", "x".repeat(300)));
        }
        log.push_str(&format!("INFO launcher: signed in as \"moonbadger42\" on play.example-realm.org:5000\nINFO cache at {home}\\AppData\\Local\\OpenHL\nERROR client: Quillwright fell through the floor\n"));
        let hardware = format!("(gpu: \"Some GPU\", tier: High, home: \"{}\")", home.replace('\\', "\\\\"));
        let text = "# Fell through the floor\n\nQuillwright fell through the floor near the bridge.\n";
        let r = build(text, Some(("openhl-1.log", &log, &[])), Some(&hardware), &names, &meta()).unwrap();
        assert!(r.detail.starts_with(text), "the written text first, as written");
        assert!(r.detail.contains("## hardware.ron") && r.detail.contains("Some GPU"));
        assert!(r.detail.contains("## Log openhl-1.log, last ") && r.detail.contains("fell through the floor\n```"), "the newest lines");
        let attached = &r.detail[text.len()..];
        for secret in ["moonbadger42", "play.example-realm.org", "Quillwright"] {
            assert!(!attached.contains(secret), "{secret} survived");
        }
        if home.len() > 3 {
            assert!(!r.detail.contains(&home), "home folder survived");
        }
        assert!(r.detail.len() <= MAX_DETAIL && !r.detail.contains("last 200 lines"), "200 long lines don't fit: fewer go");
        assert_eq!(r.fingerprint, build(text, None, None, &names, &meta()).unwrap().fingerprint, "the attachments are not part of the fingerprint");
        // A text that nearly fills the limit goes alone.
        let big = format!("# Big\n{}", "y".repeat(MAX_DETAIL - 20));
        let r = build(&big, Some(("openhl-1.log", &log, &[])), Some(&hardware), &names, &meta()).unwrap();
        assert_eq!(r.detail, format!("{big}\n"));
    }

    /// 1.0.8: the cache summaries came long before the last 200 lines. They go along from anywhere
    /// in the log (the first two and the last ones), once each, and the tail still comes last.
    #[test]
    fn key_lines_from_earlier_go_along() {
        let mut log = String::new();
        for i in 0..3000 {
            match i {
                3 => log.push_str("INFO bevy_render: pipeline cache: C:\\gpu\\x.bin (seeded with 48812 KiB)\n"),
                40 => log.push_str("INFO openhl::loadscreen: pipelines: 2 render pipeline compiles at once\n"),
                900 => log.push_str("INFO openhl::perf: frames: resumed after 20560 s with the whole process stopped\n"),
                1500 => log.push_str("INFO openhl::perf: pipeline cache: at world ready: 812 pipelines created, 135 slow\n"),
                2990 => log.push_str("INFO bevy_render: shader translate: 410 modules built (398 from disk)\n"),
                _ => log.push_str(&format!("INFO client: line {i} {}\n", "x".repeat(60))),
            }
        }
        let keys = key_lines(&log);
        assert_eq!(keys.len(), 5);
        let r = build("# Slow load\n\nIt took 200 s.\n", Some(("openhl-2.log", &log, &keys)), None, &Scrub::default(), &meta()).unwrap();
        let (earlier, tail) = r.detail.split_once("## Log openhl-2.log, last ").expect("the tail");
        for k in ["seeded with 48812 KiB", "pipelines: 2 render", "resumed after 20560 s", "at world ready: 812"] {
            assert!(earlier.contains(k), "{k} is kept");
        }
        assert!(earlier.contains("key lines from earlier") && !earlier.contains("shader translate:"), "a key line in the tail goes once");
        assert!(tail.contains("shader translate: 410") && tail.trim_end().ends_with("```"));
        // Many key lines: the first two and the last ones.
        let many: String = (0..100).map(|i| format!("pipeline cache: saved {i}\n")).collect();
        let k = key_lines(&many);
        assert_eq!(k.len(), KEY_FIRST + KEY_LAST);
        assert_eq!((k[0].as_str(), k[1].as_str(), k[2].as_str(), k.last().unwrap().as_str()), ("pipeline cache: saved 0", "pipeline cache: saved 1", "pipeline cache: saved 78", "pipeline cache: saved 99"));
    }

    /// A local mock service on 127.0.0.1 (never the live one), through the client's real HTTP
    /// client: new, then known from another PC, then offline.
    #[test]
    fn sends_to_a_local_mock_service() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/reports", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut got = vec![];
            for known in [false, true] {
                let (mut s, _) = listener.accept().unwrap();
                let (mut buf, mut chunk) = (vec![], [0u8; 8192]);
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
                let body = format!("{{\"ok\":true,\"known\":{known}}}");
                s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).unwrap();
            }
            got
        });
        let tag = std::process::id();
        let text = format!("# Mock written report {tag}\n\nWhat happened: the owl post never arrived.\n");
        let report = build(&text, None, None, &Scrub::default(), &meta()).unwrap();
        let send = |home: &std::path::Path, url: &str| {
            std::fs::create_dir_all(home).unwrap();
            let _ = std::fs::remove_file(bugreport::State::path(home));
            let reporter = bugreport::Reporter {
                meta: meta(),
                home: home.to_path_buf(),
                url: Some(url.to_owned()),
                unattended: false,
                transport: &super::super::autoreport::Service,
                ask: &|| None,
                now: &bugreport::unix_now,
                log: &|_| {},
            };
            reporter.send_written(&report)
        };
        let (a, b) = (std::env::temp_dir().join(format!("openhl-sendreport-a-{tag}")), std::env::temp_dir().join(format!("openhl-sendreport-b-{tag}")));
        assert_eq!(send(&a, &url), Written::Sent { known: false });
        assert_eq!(send(&b, &url), Written::Sent { known: true });
        let got = server.join().unwrap();
        assert!(got[0].0.starts_with("post /v1/reports "), "{}", got[0].0);
        let v: serde_json::Value = serde_json::from_slice(&got[0].1).unwrap();
        assert_eq!((v["kind"].as_str(), v["app"].as_str(), v["repeats"].as_u64(), v["version"].as_str()), (Some("report"), Some("client"), Some(1), Some("1.0.2")));
        assert_eq!((v["summary"].as_str(), v["detail"].as_str()), (Some(format!("Mock written report {tag}").as_str()), Some(text.as_str())));
        assert_eq!(v["install"].as_str().map(str::len), Some(16));
        assert!(v.get("server").is_none());
        // Offline: nothing listens on the port any more.
        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}/v1/reports", l.local_addr().unwrap())
        };
        let c = std::env::temp_dir().join(format!("openhl-sendreport-c-{tag}"));
        assert!(matches!(send(&c, &closed), Written::Offline(_)));
        assert!(say(Written::Offline("connection refused".into()), 0).unwrap_err().to_string().starts_with("Not sent: can't reach"));
        for d in [a, b, c] {
            let _ = std::fs::remove_file(bugreport::State::path(&d));
            let _ = std::fs::remove_dir(&d);
        }
    }
}
