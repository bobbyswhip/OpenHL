//! RC83: hosting a server on this PC from the launcher (owner 2026-11-15: "localhosts are servers
//! that can get spun up in the client"). Servers > Host starts the release's own `openhl-server`
//! (`..\server\` in the unzipped bundle, else the copy next to `openhl.exe`; `OPENHL_SERVER_EXE` overrides)
//! with `--public` (every interface, OpenHL accounts: players sign in with a join ticket, 32 players) on [`PORT`], no
//! console window, its output in `<home>\logs\hosted-server.log`. The launcher shows the address
//! friends join (this PC's LAN address) and Stop; the row "This PC" lists it while it answers.
//! Quitting the launcher stops it (`/quit`, then a kill after [`STOP_WAIT_S`]).
//!
//! `openhl host [--port N] [--secs S]` runs the same start headless (testers, scripts).

use std::{
    io::Write,
    net::{IpAddr, Ipv4Addr},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    time::{Duration, Instant},
};

/// The port a hosted server listens on (UDP for the game, TCP for accounts).
pub const PORT: u16 = shared::net::DEFAULT_PORT;
/// How long a stop waits for the server to save and exit before it is killed.
pub const STOP_WAIT_S: u64 = 20;

/// The server executable shipped with this client.
pub fn server_exe() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("OPENHL_SERVER_EXE").map(PathBuf::from) {
        return p.is_file().then_some(p);
    }
    let me = std::env::current_exe().ok()?;
    let dir = me.parent()?;
    let name = if cfg!(windows) { "openhl-server.exe" } else { "openhl-server" };
    // The server bundle beside the player's (it carries the plugins) first, then the player's own copy.
    [dir.join("..").join("server").join(name), dir.join(name)].into_iter().find(|p| p.is_file())
}

/// This PC's LAN address: the source address the OS would use for a public one (a UDP `connect`
/// only picks a route; nothing is sent). The server's own `hosting:` lines use the same rule.
pub fn lan_ip() -> Option<IpAddr> {
    let s = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    s.local_addr().ok().map(|a| a.ip()).filter(|ip| !ip.is_unspecified() && !ip.is_loopback())
}

/// The address friends type to join (`<LAN IP>:<port>`; this PC's loopback without a network).
pub fn share_addr(port: u16) -> String {
    format!("{}:{port}", lan_ip().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST)))
}

/// The one line about internet play.
pub fn internet_line(port: u16) -> String {
    format!("Internet: forward UDP and TCP {port} to this PC")
}

/// The server's arguments: the hosting preset (`--auth openhl`: the sign-in every server takes) plus `--lan`, so the
/// host's own PC and home network join too (their tickets name the public address).
/// `OPENHL_HOST_BIND=<ip>` (tests on a shared PC) keeps them but listens on that address only.
fn args(port: u16) -> Vec<String> {
    let mut v = vec!["--public".into(), "--lan".into(), "--port".into(), port.to_string()];
    if let Some(ip) = std::env::var("OPENHL_HOST_BIND").ok().filter(|ip| ip.trim().parse::<IpAddr>().is_ok()) {
        v.extend(["--bind".into(), ip.trim().to_owned()]);
    }
    v
}

/// A server this launcher started.
pub struct Hosted {
    child: Child,
    stdin: Option<ChildStdin>,
    pub port: u16,
    pub log: Option<PathBuf>,
}

impl std::fmt::Debug for Hosted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hosted").field("pid", &self.child.id()).field("port", &self.port).finish()
    }
}

impl Hosted {
    /// Starts `openhl-server` (no window; output to the log).
    pub fn start(port: u16) -> Result<Hosted, String> {
        let exe = server_exe().ok_or("openhl-server isn't next to OpenHL")?;
        let log = shared::paths::openhl_path("logs").map(|d| {
            let _ = std::fs::create_dir_all(&d);
            d.join("hosted-server.log")
        });
        let file = log.as_ref().and_then(|p| std::fs::File::create(p).ok());
        let err = file.as_ref().and_then(|f| f.try_clone().ok()).map_or(Stdio::null(), Stdio::from);
        let out = file.map_or(Stdio::null(), Stdio::from);
        let mut cmd = Command::new(&exe);
        cmd.args(args(port)).stdin(Stdio::piped()).stdout(out).stderr(err);
        if let Some(dir) = exe.parent() {
            cmd.current_dir(dir);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW: no console window over the launcher.
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().map_err(|e| format!("couldn't start {}: {e}", exe.display()))?;
        let stdin = child.stdin.take();
        bevy::log::info!("host: started {} {} (pid {}, log {})", exe.display(), args(port).join(" "), child.id(), log.as_ref().map_or("-".into(), |p| p.display().to_string()));
        Ok(Hosted { child, stdin, port, log })
    }

    /// Still running (false once it exited, e.g. the port was taken).
    pub fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// The last lines of its log (why it stopped).
    pub fn last_error(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.log.as_ref()?).ok()?;
        text.lines().rev().find(|l| l.contains("ERROR") || l.contains("error:") || l.contains("panicked")).map(|l| l.trim().chars().take(200).collect())
    }

    /// Asks the server to save and stop (`/quit`), waits up to [`STOP_WAIT_S`], then kills it.
    pub fn stop(&mut self) {
        if !self.running() {
            return;
        }
        if let Some(mut s) = self.stdin.take() {
            let _ = s.write_all(b"/quit\n");
            let _ = s.flush();
        }
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(STOP_WAIT_S) {
            if !self.running() {
                bevy::log::info!("host: the server stopped after {:.1} s", t.elapsed().as_secs_f32());
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        bevy::log::warn!("host: the server didn't stop in {STOP_WAIT_S} s; ending it");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Hosted {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Copies `text` to the clipboard (Windows' `clip`).
pub fn copy(text: &str) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let Ok(mut c) = Command::new("clip").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(0x0800_0000).spawn() else { return false };
        if let Some(mut s) = c.stdin.take() {
            let _ = s.write_all(text.as_bytes());
        }
        c.wait().is_ok_and(|s| s.success())
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        false
    }
}

/// `openhl host [--port N] [--secs S]`: starts the hosted server as the launcher does, prints the
/// address to share, waits until it answers `/v1/health`, keeps it up `S` seconds (default: until
/// Enter), then stops it.
pub fn main(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let (mut port, mut secs) = (PORT, None::<f32>);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" => port = args.next().ok_or_else(|| anyhow::anyhow!("--port needs a value"))?.parse()?,
            "--secs" => secs = Some(args.next().ok_or_else(|| anyhow::anyhow!("--secs needs a value"))?.parse()?),
            s => anyhow::bail!("unknown argument {s}\nusage: openhl host [--port N] [--secs S]"),
        }
    }
    let mut h = Hosted::start(port).map_err(|e| anyhow::anyhow!(e))?;
    let local = format!("127.0.0.1:{port}");
    let t = Instant::now();
    loop {
        if !h.running() {
            anyhow::bail!("the server stopped: {}", h.last_error().unwrap_or_else(|| "see logs/hosted-server.log".into()));
        }
        // Read-only health: never pins a certificate.
        match crate::net::account::server_info(&local) {
            Ok((i, _)) => {
                println!("host: {} is up after {:.1} s ({} / {} players)", i.name, t.elapsed().as_secs_f32(), i.players, i.capacity);
                break;
            }
            Err(shared::account::AccountError::PinMismatch { .. }) => {
                println!("host: up after {:.1} s (its certificate differs from this PC's pin)", t.elapsed().as_secs_f32());
                break;
            }
            Err(_) if t.elapsed().as_secs() < 600 => std::thread::sleep(Duration::from_millis(500)),
            Err(e) => anyhow::bail!("the server didn't answer in 10 min: {e}"),
        }
    }
    println!("host: friends join {}", share_addr(port));
    println!("host: {}", internet_line(port));
    match secs {
        Some(s) => std::thread::sleep(Duration::from_secs_f32(s)),
        None => {
            println!("host: press Enter to stop");
            let _ = std::io::stdin().read_line(&mut String::new());
        }
    }
    h.stop();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_address_and_args() {
        let a = share_addr(5000);
        assert!(a.ends_with(":5000") && !a.starts_with("0.0.0.0"), "{a}");
        assert_eq!(args(5100), vec!["--public", "--lan", "--port", "5100"]);
        assert_eq!(internet_line(5000), "Internet: forward UDP and TCP 5000 to this PC");
    }

    /// A missing server executable is a sentence, not a panic.
    #[test]
    fn a_missing_server_is_reported() {
        // SAFETY: test-only env, read only by `server_exe`.
        unsafe { std::env::set_var("OPENHL_SERVER_EXE", std::env::temp_dir().join("no-such-openhl-server.exe")) };
        assert!(server_exe().is_none());
        assert!(Hosted::start(5999).is_err());
        unsafe { std::env::remove_var("OPENHL_SERVER_EXE") };
    }
}
