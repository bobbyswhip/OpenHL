//! Error reports from the installer (the `bugreport` crate; docs/legal/PRIVACY.md "Bug reports").
//!
//! A failure the window shows is offered as a report unless it is the player's situation (no
//! network, no release yet, OpenHL still running, setup already running, a full disk, an outdated
//! setup). The consent and limits are the game's own (`<OpenHL home>/error-reports.json`).
//! `--quiet` and unattended runs never ask or send.

use std::path::Path;

use bugreport::{App, Kind, Report};

use crate::install::Say;

/// Failures that are not bugs.
pub fn expected(say: Say) -> bool {
    [Say::OFFLINE, Say::NOT_FOUND, Say::NO_SOURCE, Say::NEW_SETUP, Say::IN_USE, Say::BUSY, Say::DISK].contains(&say)
}

/// The report for `e`: the error chain, the sentence shown, the setup log's last 200 lines; the
/// home folder shortened to `~`.
pub fn build(e: &anyhow::Error, kind: Kind, log: &Path) -> Report {
    let msgs: Vec<String> = e.chain().map(ToString::to_string).collect();
    let key = bugreport::chain_key(msgs.iter().map(String::as_str));
    let detail = format!(
        "OpenHL-Setup {}\nos: {}\nshown: {}\n\n{e:?}\n\n## OpenHL-Setup.log, last 200 lines\n{}\n",
        env!("CARGO_PKG_VERSION"),
        bugreport::os(),
        crate::install::say_of(e),
        bugreport::tail_lines(&bugreport::tail(log, 64 * 1024), 200)
    );
    Report::new(App::Installer, kind, &key, &bugreport::shorten_home(&format!("{e:#}")), bugreport::shorten_home(&detail))
}

/// Offers `e` on its own thread (`parent`: the setup window, for the dialog). Expected failures,
/// `--quiet` and unattended runs do nothing.
#[cfg(windows)]
pub fn offer(e: &anyhow::Error, kind: Kind, parent: isize) {
    if expected(crate::install::say_of(e)) || bugreport::unattended_env() {
        return;
    }
    let Some(home) = crate::platform::openhl_home() else { return };
    let report = build(e, kind, &std::env::temp_dir().join("OpenHL-Setup.log"));
    std::thread::spawn(move || {
        let ask = || bugreport::dialog::ask(parent);
        let reporter = bugreport::Reporter {
            meta: bugreport::Meta::new(env!("CARGO_PKG_VERSION"), &build_stamp()),
            home,
            url: bugreport::url_from_env(),
            unattended: false,
            transport: &crate::http::WinHttp,
            ask: &ask,
            now: &bugreport::unix_now,
            log: &crate::app::log,
        };
        let outcome = reporter.offer(vec![report]);
        crate::app::log(&format!("error report: {outcome:?}"));
    });
}

/// `openhl-build.txt` beside this exe (the install folder has it), else `dev`.
fn build_stamp() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|e| std::fs::read_to_string(e.with_file_name("openhl-build.txt")).ok())
        .map(|s| bugreport::one_line(&s, 80))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "dev".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::said;

    #[test]
    fn only_bugs_are_reported() {
        for s in [Say::OFFLINE, Say::NOT_FOUND, Say::NO_SOURCE, Say::NEW_SETUP, Say::IN_USE, Say::BUSY, Say::DISK] {
            assert!(expected(s), "{s}");
        }
        for s in [Say::DAMAGED, Say::UNVERIFIED, Say::OTHER] {
            assert!(!expected(s), "{s}");
        }
    }

    #[test]
    fn same_failure_same_fingerprint_on_two_machines() {
        let log = std::env::temp_dir().join(format!("openhl-setup-report-{}.log", std::process::id()));
        std::fs::write(&log, "1 installed\n2 error: x\n").unwrap();
        let a = said::<()>(Say::DAMAGED, r"C:\Users\Alice\AppData\Local\Programs\OpenHL\.openhl-setup\archive.zip: 1234 bytes, sha256 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08").unwrap_err();
        let b = said::<()>(Say::DAMAGED, r"D:\Other\OpenHL\.openhl-setup\archive.zip: 99 bytes, sha256 0000d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08").unwrap_err();
        let (ra, rb) = (build(&a, Kind::Install, &log), build(&b, Kind::Install, &log));
        assert_eq!(ra.fingerprint, rb.fingerprint);
        assert_eq!(ra.app, App::Installer);
        assert!(ra.detail.contains("The download was damaged") && ra.detail.contains("2 error: x"), "{}", ra.detail);
        let _ = std::fs::remove_file(&log);
    }

    /// WinHTTP POST against a local mock on 127.0.0.1 (never the live service): body, status and Retry-After.
    #[cfg(windows)]
    #[test]
    fn winhttp_posts_to_a_local_mock() {
        use bugreport::Transport;
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/reports", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = vec![];
            let mut chunk = [0u8; 8192];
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
                    s.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 3600\r\nContent-Type: text/html\r\nContent-Length: 6\r\n\r\n<html>").unwrap();
                    return (head, buf[end + 4..end + 4 + len].to_vec());
                }
            }
        });
        let reply = crate::http::WinHttp.post(&url, br#"{"v":1}"#).unwrap();
        let (head, body) = server.join().unwrap();
        assert!(head.starts_with("post /v1/reports "), "{head}");
        assert!(head.contains("content-type: application/json"), "{head}");
        assert_eq!(body, br#"{"v":1}"#);
        assert_eq!((reply.status, reply.retry_after), (429, Some(3600)));
        assert_eq!(reply.body, b"<html>");
    }
}
