//! RC66: the one-press PLAY (docs/design/launcher.md "Launcher v3").
//!
//! PLAY joins the official realm: it asks the realms directory ([`super::realms`]) for the realms,
//! takes the first one with room (a full one is skipped for the next), wakes it if it sleeps
//! (`POST /v1/wake` once, then the directory every [`realms::POLL_S`]), waits until its server's
//! `/v1/health` answers 200 (503 "still waking" means wait), checks the version, signs in (a
//! remembered session, else the account screen) and joins. Every step is behind the one press,
//! shown as one line ([`Phase::line`]) with Cancel; a failure is one plain sentence with the one
//! action that fixes it ([`Fail::line`], [`Fail::action`]).
//!
//! [`PlayFlow`] is the state machine (no IO, no Bevy: unit-tested step by step); [`Flow`] adds the
//! worker threads for the directory, the wake and the health checks, and hands the launcher the
//! two steps only it can do: [`Do::Account`] (sign in on that server: `ui`) and [`Do::Join`].
//! `OPENHL_NO_WAKE=1` (test runs against the live directory): an asleep realm fails as
//! [`Fail::Asleep`] instead of being woken.

use std::sync::{Mutex, mpsc};

use super::realms::{self, Realm, RealmState};

/// How long a realm may take from the press to answering health before PLAY gives up (s).
pub const GIVE_UP_S: f32 = realms::GIVE_UP_S;
/// Health is asked this often while a realm comes up (s).
pub const HEALTH_EVERY_S: f32 = 3.0;

/// What PLAY wants at the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Goal {
    /// Join the realm.
    Play,
    /// Only sign in (the account screen's Create account / Sign in): stop once the account is ready.
    SignIn,
}

/// Where PLAY is (the main menu shows it in place of the button).
#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Idle,
    /// Asking the realms directory.
    Finding,
    /// The realm is waking (or booting: up in the directory, its server not answering yet).
    Waking { name: String },
    /// Its server answers; checking it can take players.
    Connecting { name: String },
    /// Signing in on the realm (the launcher's account step).
    SigningIn { name: String },
    /// The account screen is needed for this realm (no remembered session, or it expired).
    NeedAccount { addr: String, name: String },
    /// Signed in (goal SignIn): done.
    Ready { addr: String, name: String },
    /// Handed to the launcher: joining `addr` (the loading screen takes over).
    Joining { addr: String, name: String },
    Failed(Fail),
}

impl Phase {
    /// The one line the main menu shows (`eta`: seconds left on the wake estimate, if known).
    pub fn line(&self, eta: Option<u32>) -> String {
        match self {
            Phase::Idle | Phase::Ready { .. } | Phase::NeedAccount { .. } => String::new(),
            Phase::Finding => "Finding a realm…".into(),
            Phase::Waking { name } => match eta {
                Some(s) if s > 0 => format!("Waking {name}… {}:{:02}", s / 60, s % 60),
                _ => format!("Waking {name}…"),
            },
            Phase::Connecting { name } | Phase::Joining { name, .. } => format!("Connecting to {name}…"),
            Phase::SigningIn { name } => format!("Signing in to {name}…"),
            Phase::Failed(f) => f.line(),
        }
    }

    /// PLAY is working (Cancel shows).
    pub fn busy(&self) -> bool {
        matches!(self, Phase::Finding | Phase::Waking { .. } | Phase::Connecting { .. } | Phase::SigningIn { .. })
    }
}

/// Why PLAY stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fail {
    /// The realms directory didn't answer (no internet, or the service is down).
    NoDirectory,
    /// The directory lists no realm.
    NoRealm,
    /// Every realm is full.
    Full,
    /// The realm runs a newer OpenHL: this one must update.
    Outdated,
    /// The realm runs an older OpenHL (it is being updated).
    ServerOutdated(String),
    /// The wake was refused (the service's sentence).
    WakeRefused(String, String),
    /// The realm didn't come up in time.
    WakeTimeout(String),
    /// The realm's certificate is not the one this PC trusted (name, addr, new fingerprint).
    CertChanged(String, String, String),
    /// Asleep and waking is off (`OPENHL_NO_WAKE=1`).
    Asleep(String),
    /// Signing in failed for a reason other than "sign in again" (the server's sentence).
    Account(String),
}

/// The one button a failure offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailAction {
    Retry,
    /// Get the new OpenHL ([`update_url`]).
    Update,
    /// Trust the realm's new certificate (confirmed first).
    TrustCertificate,
}

impl Fail {
    pub fn line(&self) -> String {
        match self {
            Fail::NoDirectory => "Can't reach OpenHL. Check your connection.".into(),
            Fail::NoRealm => "No realm is open right now.".into(),
            Fail::Full => "Every realm is full.".into(),
            Fail::Outdated => "This OpenHL is out of date.".into(),
            Fail::ServerOutdated(n) => format!("{n} is being updated. Try again soon."),
            Fail::WakeRefused(n, why) => format!("{n} can't start: {}.", why.trim().trim_end_matches('.')),
            Fail::WakeTimeout(n) => format!("{n} didn't wake up."),
            Fail::CertChanged(n, ..) => format!("{n}'s certificate changed."),
            Fail::Asleep(n) => format!("{n} is asleep."),
            Fail::Account(why) => sentence(why),
        }
    }

    pub fn action(&self) -> FailAction {
        match self {
            Fail::Outdated => FailAction::Update,
            Fail::CertChanged(..) => FailAction::TrustCertificate,
            _ => FailAction::Retry,
        }
    }

    pub fn action_label(&self) -> &'static str {
        match self.action() {
            FailAction::Retry => "Try again",
            FailAction::Update => "Update OpenHL",
            FailAction::TrustCertificate => "Trust it",
        }
    }
}

/// Capital first letter, one full stop.
pub fn sentence(why: &str) -> String {
    let mut s = why.trim().trim_end_matches('.').to_owned();
    if let Some(c) = s.get(..1) {
        s.replace_range(..1, &c.to_uppercase());
    }
    format!("{s}.")
}

/// Where "Update OpenHL" goes: `OPENHL_UPDATE_URL`, else the built-in [`UPDATE_URL`] (empty: the
/// button only says so).
pub fn update_url() -> Option<String> {
    let u = std::env::var("OPENHL_UPDATE_URL").unwrap_or_else(|_| UPDATE_URL.to_owned());
    let u = u.trim();
    (!u.is_empty()).then(|| u.to_owned())
}

/// The built-in download page (owner decision; empty until there is one).
pub const UPDATE_URL: &str = "";

/// The installer's copy beside the game (crates/installer, docs/design/release-layout.md):
/// "Update OpenHL" runs it with `--update`, which updates and starts the game again.
pub fn setup_exe() -> Option<std::path::PathBuf> {
    let p = std::env::current_exe().ok()?.parent()?.join("OpenHL-Setup.exe");
    p.is_file().then_some(p)
}

/// "Update OpenHL" can do something (else the button says "Try again").
pub fn can_update() -> bool {
    setup_exe().is_some() || update_url().is_some()
}

/// What a health check found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Health {
    Ready { players: u32, capacity: u32, protocol: u64 },
    /// 503: the server is up but not taking players yet.
    Waking,
    Unreachable(String),
    /// The certificate isn't the pinned one (its fingerprint).
    CertChanged(String),
}

impl Health {
    pub fn from_result(r: Result<(shared::account::ServerInfo, u32), shared::account::AccountError>) -> Self {
        use shared::account::AccountError;
        match r {
            Ok((i, _)) => Health::Ready { players: i.players, capacity: i.capacity, protocol: i.protocol },
            Err(AccountError::Http { status: 503, .. }) => Health::Waking,
            Err(AccountError::PinMismatch { got, .. }) => Health::CertChanged(got),
            Err(e) => Health::Unreachable(e.to_string()),
        }
    }
}

/// What the state machine was told.
#[derive(Clone, Debug)]
pub enum Obs {
    Realms(Result<Vec<Realm>, String>),
    Wake(Result<realms::WakeReply, String>),
    Health(Health),
    /// The launcher's sign-in on the realm: `Ok` = signed in with a character ready; `Err(None)` =
    /// the account screen is needed; `Err(Some(why))` = it failed.
    Account(Result<(), Option<String>>),
}

/// What the state machine asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Do {
    FetchRealms,
    Wake(String),
    Health(String),
    /// Sign in on `addr` (a remembered session, or the one in memory) and make sure a character is
    /// ready; answer with [`Obs::Account`].
    Account(String),
    /// Join `addr` (the launcher's `Request::Play`).
    Join(String),
    /// Trust `addr`'s new certificate (the fingerprint), which the directory listed, then check its
    /// health again.
    Repin(String, String),
}

/// PLAY's state machine (times are seconds on one monotonic clock).
#[derive(Clone, Debug)]
pub struct PlayFlow {
    pub phase: Phase,
    pub goal: Goal,
    target: Option<Realm>,
    /// Realms found full this press (skipped for the next).
    skip: Vec<String>,
    /// Only this realm (a Join on the server list); `None`: the first with room.
    only: Option<String>,
    started: f32,
    eta_at: Option<f32>,
    next_dir: Option<f32>,
    next_health: Option<f32>,
    dir_pending: bool,
    health_pending: bool,
    woke: bool,
    /// Never POST a wake (`OPENHL_NO_WAKE=1`).
    pub no_wake: bool,
    /// The directory was reached over verified HTTPS, so a realm's listed `cert` is trusted
    /// (`OPENHL_DIRECTORY_CERTS=0`: never).
    pub vouch: bool,
    /// This press already re-pinned from the directory (once).
    repinned: bool,
}

impl Default for PlayFlow {
    fn default() -> Self {
        PlayFlow {
            phase: Phase::Idle,
            goal: Goal::Play,
            target: None,
            skip: vec![],
            only: None,
            started: 0.0,
            eta_at: None,
            next_dir: None,
            next_health: None,
            dir_pending: false,
            health_pending: false,
            woke: false,
            no_wake: std::env::var("OPENHL_NO_WAKE").is_ok_and(|v| v.trim() == "1"),
            vouch: false,
            repinned: false,
        }
    }
}

impl PlayFlow {
    /// A press: start from the directory (`only`: that realm, else the first with room).
    pub fn start(&mut self, now: f32, goal: Goal, only: Option<String>) -> Vec<Do> {
        let (no_wake, vouch) = (self.no_wake, self.vouch);
        *self = PlayFlow { goal, started: now, no_wake, vouch, only, ..Default::default() };
        self.phase = Phase::Finding;
        self.dir_pending = true;
        vec![Do::FetchRealms]
    }

    pub fn cancel(&mut self) {
        let (no_wake, vouch, goal) = (self.no_wake, self.vouch, self.goal);
        *self = PlayFlow { no_wake, vouch, goal, ..Default::default() };
    }

    /// Verification only (`--launcher-test sheet`): show `phase` as if PLAY were there, with no
    /// timers running (`eta_s`: the wake estimate shown).
    pub fn force(&mut self, now: f32, phase: Phase, eta_s: Option<f32>) {
        self.cancel();
        self.phase = phase;
        self.started = now;
        self.eta_at = eta_s.map(|e| now + e);
    }

    /// The realm PLAY is going to (once the directory answered).
    pub fn target(&self) -> Option<&Realm> {
        self.target.as_ref()
    }

    /// Seconds left on the wake estimate.
    pub fn eta_left(&self, now: f32) -> Option<u32> {
        self.eta_at.map(|t| (t - now).max(0.0).ceil() as u32)
    }

    fn name(&self) -> String {
        self.target.as_ref().map_or_else(|| "the realm".to_owned(), |r| r.name.clone())
    }

    fn addr(&self) -> String {
        self.target.as_ref().map(|r| crate::net::account::normalize_server(&r.addr)).unwrap_or_default()
    }

    fn fail(&mut self, f: Fail) -> Vec<Do> {
        self.phase = Phase::Failed(f);
        self.next_dir = None;
        self.next_health = None;
        vec![]
    }

    /// The first realm with room, in the directory's order (asleep ones count as having room: the
    /// directory wakes realm 2 only while realm 1 is up and full).
    pub fn pick(realms: &[Realm], skip: &[String], only: Option<&str>) -> Result<Realm, Fail> {
        let mut full = false;
        for r in realms {
            if only.is_some_and(|o| o != r.id) {
                continue;
            }
            if skip.contains(&r.id) {
                full = true;
                continue;
            }
            if r.state == RealmState::Up && r.capacity > 0 && r.players >= r.capacity {
                full = true;
                continue;
            }
            if r.state == RealmState::Unknown {
                continue;
            }
            return Ok(r.clone());
        }
        Err(if full { Fail::Full } else { Fail::NoRealm })
    }

    /// Takes one observation.
    pub fn on(&mut self, now: f32, obs: Obs) -> Vec<Do> {
        match obs {
            Obs::Realms(r) => {
                self.dir_pending = false;
                self.on_realms(now, r)
            }
            Obs::Wake(r) => self.on_wake(now, r),
            Obs::Health(h) => {
                self.health_pending = false;
                self.on_health(now, h)
            }
            Obs::Account(r) => {
                if !matches!(self.phase, Phase::SigningIn { .. }) {
                    return vec![];
                }
                let (addr, name) = (self.addr(), self.name());
                match r {
                    Ok(()) if self.goal == Goal::Play => {
                        self.phase = Phase::Joining { addr: addr.clone(), name };
                        vec![Do::Join(addr)]
                    }
                    Ok(()) => {
                        self.phase = Phase::Ready { addr, name };
                        vec![]
                    }
                    Err(None) => {
                        self.phase = Phase::NeedAccount { addr, name };
                        vec![]
                    }
                    Err(Some(why)) => self.fail(Fail::Account(why)),
                }
            }
        }
    }

    fn on_realms(&mut self, now: f32, r: Result<Vec<Realm>, String>) -> Vec<Do> {
        match (&self.phase, r) {
            (Phase::Finding, Err(_)) => self.fail(Fail::NoDirectory),
            (Phase::Finding, Ok(list)) => match Self::pick(&list, &self.skip, self.only.as_deref()) {
                Err(f) => self.fail(f),
                Ok(realm) => {
                    let name = realm.name.clone();
                    let state = realm.state;
                    self.target = Some(realm);
                    match state {
                        RealmState::Up => {
                            self.phase = Phase::Connecting { name };
                            self.health_pending = true;
                            vec![Do::Health(self.addr())]
                        }
                        RealmState::Asleep if self.no_wake => self.fail(Fail::Asleep(name)),
                        RealmState::Asleep => {
                            self.phase = Phase::Waking { name };
                            self.woke = true;
                            self.next_dir = Some(now + realms::POLL_S);
                            vec![Do::Wake(self.target.as_ref().map(|r| r.id.clone()).unwrap_or_default())]
                        }
                        _ => {
                            // Starting: someone else's press woke it; wait with them.
                            self.phase = Phase::Waking { name };
                            self.next_dir = Some(now + realms::POLL_S);
                            vec![]
                        }
                    }
                }
            },
            // While waking: the directory's word on our realm.
            (Phase::Waking { .. }, Ok(list)) => {
                let Some(id) = self.target.as_ref().map(|r| r.id.clone()) else { return vec![] };
                let Some(now_realm) = list.into_iter().find(|r| r.id == id) else { return vec![] };
                let up = now_realm.state == RealmState::Up;
                self.target = Some(now_realm);
                if up && self.next_health.is_none() && !self.health_pending {
                    self.health_pending = true;
                    return vec![Do::Health(self.addr())];
                }
                vec![]
            }
            _ => vec![],
        }
    }

    fn on_wake(&mut self, now: f32, r: Result<realms::WakeReply, String>) -> Vec<Do> {
        if !matches!(self.phase, Phase::Waking { .. }) {
            return vec![];
        }
        match r {
            Ok(w) => {
                if w.eta_s > 0 {
                    self.eta_at = Some(now + w.eta_s as f32);
                }
                if w.state == RealmState::Up && !self.health_pending {
                    self.health_pending = true;
                    return vec![Do::Health(self.addr())];
                }
                vec![]
            }
            Err(why) => {
                let n = self.name();
                self.fail(Fail::WakeRefused(n, why))
            }
        }
    }

    fn on_health(&mut self, now: f32, h: Health) -> Vec<Do> {
        if !matches!(self.phase, Phase::Waking { .. } | Phase::Connecting { .. }) {
            return vec![];
        }
        let name = self.name();
        match h {
            Health::Ready { protocol, .. } if protocol != 0 && protocol != shared::net::PROTOCOL_ID => {
                if protocol > shared::net::PROTOCOL_ID { self.fail(Fail::Outdated) } else { self.fail(Fail::ServerOutdated(name)) }
            }
            Health::Ready { players, capacity, .. } if capacity > 0 && players >= capacity => {
                // Full since the directory looked: the next realm (the directory wakes it).
                if let Some(id) = self.target.as_ref().map(|r| r.id.clone()) {
                    self.skip.push(id);
                }
                self.target = None;
                self.phase = Phase::Finding;
                self.dir_pending = true;
                self.next_dir = None;
                self.next_health = None;
                vec![Do::FetchRealms]
            }
            Health::Ready { .. } => {
                self.phase = Phase::SigningIn { name };
                self.next_dir = None;
                self.next_health = None;
                vec![Do::Account(self.addr())]
            }
            Health::CertChanged(got) => {
                let addr = self.addr();
                let listed = self.target.as_ref().and_then(|r| shared::account::parse_fingerprint(&r.cert));
                if self.vouch && !self.repinned && listed.is_some() && listed == shared::account::parse_fingerprint(&got) {
                    // The directory (verified HTTPS) vouches for the new certificate: trust it, no question.
                    self.repinned = true;
                    self.health_pending = true;
                    return vec![Do::Repin(addr, got)];
                }
                self.fail(Fail::CertChanged(name, addr, got))
            }
            Health::Waking | Health::Unreachable(_) => {
                // Up in the directory but not answering yet (booting, DNS) or 503: it is waking.
                if matches!(self.phase, Phase::Connecting { .. }) {
                    self.phase = Phase::Waking { name };
                }
                self.next_health = Some(now + HEALTH_EVERY_S);
                vec![]
            }
        }
    }

    /// The timers: directory polls while waking, health retries, the give-up.
    pub fn tick(&mut self, now: f32) -> Vec<Do> {
        if !matches!(self.phase, Phase::Waking { .. } | Phase::Connecting { .. }) {
            return vec![];
        }
        if now - self.started >= GIVE_UP_S {
            let n = self.name();
            return self.fail(Fail::WakeTimeout(n));
        }
        let mut out = vec![];
        if let Some(t) = self.next_health
            && now >= t
            && !self.health_pending
        {
            self.next_health = None;
            self.health_pending = true;
            out.push(Do::Health(self.addr()));
        }
        // The directory is polled only while the realm isn't up yet (once up, health decides).
        let up = self.target.as_ref().is_some_and(|r| r.state == RealmState::Up);
        if let Some(t) = self.next_dir
            && now >= t
        {
            self.next_dir = if up { None } else { Some(now + realms::POLL_S) };
            if !up && !self.dir_pending {
                self.dir_pending = true;
                out.push(Do::FetchRealms);
            }
        }
        out
    }
}

/// [`PlayFlow`] with its worker threads: the directory, the wake and the health checks run here;
/// [`Do::Account`] and [`Do::Join`] come out of [`Flow::pump`] for the launcher.
pub struct Flow {
    pub machine: PlayFlow,
    base: Option<String>,
    rx: Option<Mutex<mpsc::Receiver<Obs>>>,
    tx: Option<mpsc::Sender<Obs>>,
}

impl Flow {
    /// `base`: the realms directory (`None`: realms are off; PLAY can't start).
    pub fn new(base: Option<String>) -> Self {
        let vouch = base.as_deref().is_some_and(|b| b.starts_with("https://")) && shared::social::env_on("OPENHL_DIRECTORY_CERTS");
        Flow { machine: PlayFlow { vouch, ..PlayFlow::default() }, base, rx: None, tx: None }
    }

    pub fn enabled(&self) -> bool {
        self.base.is_some()
    }

    pub fn start(&mut self, now: f32, goal: Goal, only: Option<String>) -> Vec<Do> {
        // A fresh channel: a cancelled press's late answers go nowhere.
        let (tx, rx) = mpsc::channel();
        self.tx = Some(tx);
        self.rx = Some(Mutex::new(rx));
        let todo = self.machine.start(now, goal, only);
        self.run(todo)
    }

    pub fn cancel(&mut self) {
        self.machine.cancel();
        self.tx = None;
        self.rx = None;
    }

    /// Feeds the launcher's account answer.
    pub fn account_done(&mut self, now: f32, r: Result<(), Option<String>>) -> Vec<Do> {
        let todo = self.machine.on(now, Obs::Account(r));
        self.run(todo)
    }

    /// Once a frame: finished requests and timers; returns what only the launcher can do.
    pub fn pump(&mut self, now: f32) -> Vec<Do> {
        let mut got = vec![];
        if let Some(rx) = &self.rx
            && let Ok(r) = rx.lock()
        {
            got.extend(r.try_iter());
        }
        let mut todo = vec![];
        for o in got {
            todo.extend(self.machine.on(now, o));
        }
        todo.extend(self.machine.tick(now));
        self.run(todo)
    }

    fn run(&mut self, todo: Vec<Do>) -> Vec<Do> {
        let mut out = vec![];
        for d in todo {
            let (Some(tx), Some(base)) = (self.tx.clone(), self.base.clone()) else {
                out.push(d);
                continue;
            };
            match d {
                Do::FetchRealms => {
                    std::thread::spawn(move || {
                        let _ = tx.send(Obs::Realms(realms::fetch(&base)));
                    });
                }
                Do::Wake(id) => {
                    bevy::log::info!("play: waking realm {id}");
                    std::thread::spawn(move || {
                        let _ = tx.send(Obs::Wake(realms::wake(&base, &id)));
                    });
                }
                Do::Repin(addr, got) => {
                    bevy::log::info!("play: {addr}'s new certificate is the one the realms directory lists; trusting it");
                    std::thread::spawn(move || {
                        crate::net::account::trust(&addr, &got);
                        let _ = tx.send(Obs::Health(Health::from_result(crate::net::account::server_info(&addr))));
                    });
                }
                Do::Health(addr) => {
                    std::thread::spawn(move || {
                        let _ = tx.send(Obs::Health(Health::from_result(crate::net::account::server_info(&addr))));
                    });
                }
                other => out.push(other),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn realm(id: &str, state: RealmState, players: u32) -> Realm {
        Realm { id: id.into(), name: format!("Realm{id}"), addr: format!("realm{id}.example:5000"), state, players, capacity: 64, cert: String::new() }
    }

    fn ready(players: u32) -> Obs {
        Obs::Health(Health::Ready { players, capacity: 64, protocol: shared::net::PROTOCOL_ID })
    }

    fn flow() -> PlayFlow {
        PlayFlow { no_wake: false, ..Default::default() }
    }

    /// Returning player, realm up: directory -> health -> sign in -> join.
    #[test]
    fn up_realm_joins_in_one_press() {
        let mut f = flow();
        assert_eq!(f.start(0.0, Goal::Play, None), vec![Do::FetchRealms]);
        assert_eq!(f.phase.line(None), "Finding a realm…");
        assert_eq!(f.on(0.2, Obs::Realms(Ok(vec![realm("1", RealmState::Up, 3)]))), vec![Do::Health("realm1.example:5000".into())]);
        assert!(matches!(f.phase, Phase::Connecting { .. }));
        assert_eq!(f.on(0.4, ready(3)), vec![Do::Account("realm1.example:5000".into())]);
        assert_eq!(f.phase.line(None), "Signing in to Realm1…");
        assert_eq!(f.on(0.9, Obs::Account(Ok(()))), vec![Do::Join("realm1.example:5000".into())]);
        assert!(matches!(f.phase, Phase::Joining { .. }));
    }

    /// Asleep: one wake, the countdown, directory polls every 5 s, 503s while it boots, then join.
    #[test]
    fn asleep_realm_wakes_waits_out_503_and_joins() {
        let mut f = flow();
        f.start(0.0, Goal::Play, None);
        assert_eq!(f.on(0.1, Obs::Realms(Ok(vec![realm("1", RealmState::Asleep, 0)]))), vec![Do::Wake("1".into())]);
        assert!(f.on(0.3, Obs::Wake(Ok(realms::WakeReply { state: RealmState::Starting, eta_s: 150 }))).is_empty());
        assert_eq!(f.phase.line(f.eta_left(16.0)), "Waking Realm1… 2:15");
        assert!(f.tick(4.0).is_empty());
        assert_eq!(f.tick(5.2), vec![Do::FetchRealms], "a directory poll every 5 s");
        assert!(f.tick(6.0).is_empty(), "one poll in flight at a time");
        assert!(f.on(6.1, Obs::Realms(Ok(vec![realm("1", RealmState::Starting, 0)]))).is_empty());
        assert_eq!(f.tick(10.5), vec![Do::FetchRealms]);
        // Up in the directory: health at once; 503 = still waking, asked again every 3 s.
        assert_eq!(f.on(10.7, Obs::Realms(Ok(vec![realm("1", RealmState::Up, 0)]))), vec![Do::Health("realm1.example:5000".into())]);
        assert!(f.on(11.0, Obs::Health(Health::Waking)).is_empty());
        assert!(matches!(f.phase, Phase::Waking { .. }), "503: still waking");
        assert!(f.tick(13.0).is_empty());
        assert_eq!(f.tick(14.1), vec![Do::Health("realm1.example:5000".into())]);
        assert!(f.on(14.2, Obs::Health(Health::Unreachable("refused".into()))).is_empty());
        assert_eq!(f.tick(17.3), vec![Do::Health("realm1.example:5000".into())]);
        assert_eq!(f.on(17.4, ready(0)), vec![Do::Account("realm1.example:5000".into())]);
        assert_eq!(f.on(18.0, Obs::Account(Ok(()))), vec![Do::Join("realm1.example:5000".into())]);
    }

    #[test]
    fn a_full_realm_hands_over_to_the_next() {
        let mut f = flow();
        f.start(0.0, Goal::Play, None);
        let list = vec![realm("1", RealmState::Up, 64), realm("2", RealmState::Asleep, 0)];
        assert_eq!(f.on(0.1, Obs::Realms(Ok(list.clone()))), vec![Do::Wake("2".into())], "realm 1 full in the directory: wake realm 2");
        // Full only by the time health answers: the next one.
        let mut f = flow();
        f.start(0.0, Goal::Play, None);
        f.on(0.1, Obs::Realms(Ok(vec![realm("1", RealmState::Up, 60), realm("2", RealmState::Up, 0)])));
        assert_eq!(f.on(0.2, ready(64)), vec![Do::FetchRealms]);
        assert_eq!(f.on(0.3, Obs::Realms(Ok(vec![realm("1", RealmState::Up, 64), realm("2", RealmState::Up, 0)]))), vec![Do::Health("realm2.example:5000".into())]);
        // One realm only (a Join on the server list): never another.
        let mut f = flow();
        f.start(0.0, Goal::Play, Some("1".into()));
        f.on(0.1, Obs::Realms(Ok(vec![realm("1", RealmState::Up, 64), realm("2", RealmState::Up, 0)])));
        assert_eq!(f.phase, Phase::Failed(Fail::Full));
        let mut f = flow();
        assert_eq!(f.start(0.0, Goal::Play, Some("2".into())), vec![Do::FetchRealms]);
        assert_eq!(f.on(0.1, Obs::Realms(Ok(vec![realm("1", RealmState::Up, 0), realm("2", RealmState::Up, 0)]))), vec![Do::Health("realm2.example:5000".into())]);
        // All full: one sentence.
        let mut f = flow();
        f.start(0.0, Goal::Play, None);
        f.on(0.1, Obs::Realms(Ok(vec![realm("1", RealmState::Up, 64)])));
        assert_eq!(f.phase, Phase::Failed(Fail::Full));
        assert_eq!(f.phase.line(None), "Every realm is full.");
    }

    /// First run / expired session: the account screen; SignIn stops at Ready instead of joining.
    #[test]
    fn sign_in_needed_and_sign_in_only() {
        let mut f = flow();
        f.start(0.0, Goal::Play, None);
        f.on(0.1, Obs::Realms(Ok(vec![realm("1", RealmState::Up, 0)])));
        f.on(0.2, ready(0));
        assert!(f.on(0.3, Obs::Account(Err(None))).is_empty());
        assert!(matches!(&f.phase, Phase::NeedAccount { addr, .. } if addr == "realm1.example:5000"));
        let mut f = flow();
        f.start(0.0, Goal::SignIn, None);
        f.on(0.1, Obs::Realms(Ok(vec![realm("1", RealmState::Up, 0)])));
        f.on(0.2, ready(0));
        assert!(f.on(0.3, Obs::Account(Ok(()))).is_empty());
        assert!(matches!(f.phase, Phase::Ready { .. }));
        let mut f = flow();
        f.start(0.0, Goal::SignIn, None);
        f.on(0.1, Obs::Realms(Ok(vec![realm("1", RealmState::Up, 0)])));
        f.on(0.2, ready(0));
        f.on(0.3, Obs::Account(Err(Some("that username is taken".into()))));
        assert_eq!(f.phase.line(None), "That username is taken.");
    }

    /// A changed certificate the HTTPS directory lists is trusted without asking (once a press); one it
    /// doesn't list, or any from a plain-HTTP directory, asks "Trust it".
    #[test]
    fn a_certificate_the_directory_lists_is_trusted_without_asking() {
        let fp = "AB:".repeat(31) + "AB";
        let other = "CD:".repeat(31) + "CD";
        let listed = Realm { cert: fp.to_lowercase(), ..realm("1", RealmState::Up, 0) };
        let run = |vouch: bool, got: &str| {
            let mut f = PlayFlow { vouch, ..flow() };
            f.start(0.0, Goal::Play, None);
            f.on(0.1, Obs::Realms(Ok(vec![listed.clone()])));
            let todo = f.on(0.2, Obs::Health(Health::CertChanged(got.into())));
            (f, todo)
        };
        let (mut f, todo) = run(true, &fp);
        assert_eq!(todo, vec![Do::Repin("realm1.example:5000".into(), fp.clone())]);
        assert!(matches!(f.phase, Phase::Connecting { .. }), "{:?}", f.phase);
        assert_eq!(f.on(0.3, ready(0)), vec![Do::Account("realm1.example:5000".into())], "then signs in as usual");
        let (mut f, _) = run(true, &fp);
        assert!(f.on(0.3, Obs::Health(Health::CertChanged(fp.clone()))).is_empty());
        assert!(matches!(f.phase, Phase::Failed(Fail::CertChanged(..))), "only once a press");
        let (f, todo) = run(true, &other);
        assert!(todo.is_empty() && matches!(f.phase, Phase::Failed(Fail::CertChanged(..))), "not the listed one");
        let (f, todo) = run(false, &fp);
        assert!(todo.is_empty() && matches!(f.phase, Phase::Failed(Fail::CertChanged(..))), "directory not verified");
        assert!(!Flow::new(Some("http://127.0.0.1:8080".into())).machine.vouch);
    }

    /// Each failure: one plain sentence and one action.
    #[test]
    fn errors_are_one_line_with_one_action() {
        let fail = |f: &PlayFlow| match &f.phase {
            Phase::Failed(x) => x.clone(),
            p => panic!("not failed: {p:?}"),
        };
        let mut f = flow();
        f.start(0.0, Goal::Play, None);
        f.on(0.1, Obs::Realms(Err("dns".into())));
        assert_eq!((fail(&f).line(), fail(&f).action()), ("Can't reach OpenHL. Check your connection.".to_owned(), FailAction::Retry));
        let mut f = flow();
        f.start(0.0, Goal::Play, None);
        f.on(0.1, Obs::Realms(Ok(vec![realm("1", RealmState::Up, 0)])));
        f.on(0.2, Obs::Health(Health::Ready { players: 0, capacity: 64, protocol: shared::net::PROTOCOL_ID + 1 }));
        assert_eq!((fail(&f).line(), fail(&f).action_label()), ("This OpenHL is out of date.".to_owned(), "Update OpenHL"));
        let mut f = flow();
        f.start(0.0, Goal::Play, None);
        f.on(0.1, Obs::Realms(Ok(vec![realm("1", RealmState::Up, 0)])));
        f.on(0.2, Obs::Health(Health::Ready { players: 0, capacity: 64, protocol: shared::net::PROTOCOL_ID - 1 }));
        assert_eq!(fail(&f).line(), "Realm1 is being updated. Try again soon.");
        let mut f = flow();
        f.start(0.0, Goal::Play, None);
        f.on(0.1, Obs::Realms(Ok(vec![realm("1", RealmState::Asleep, 0)])));
        f.on(0.2, Obs::Wake(Err("an earlier realm has room".into())));
        assert_eq!(fail(&f).line(), "Realm1 can't start: an earlier realm has room.");
        let mut f = flow();
        f.start(0.0, Goal::Play, None);
        f.on(0.1, Obs::Realms(Ok(vec![realm("1", RealmState::Asleep, 0)])));
        assert!(f.tick(GIVE_UP_S + 0.1).is_empty());
        assert_eq!(fail(&f).line(), "Realm1 didn't wake up.");
        let mut f = flow();
        f.start(0.0, Goal::Play, None);
        f.on(0.1, Obs::Realms(Ok(vec![realm("1", RealmState::Up, 0)])));
        f.on(0.2, Obs::Health(Health::CertChanged("ab:cd".into())));
        assert_eq!((fail(&f).line(), fail(&f).action()), ("Realm1's certificate changed.".to_owned(), FailAction::TrustCertificate));
        let mut f = flow();
        f.start(0.0, Goal::Play, None);
        f.on(0.1, Obs::Realms(Ok(vec![])));
        assert_eq!(fail(&f), Fail::NoRealm);
        // Waking off (test runs): an asleep realm is reported, never woken.
        let mut f = PlayFlow { no_wake: true, ..Default::default() };
        assert_eq!(f.start(0.0, Goal::Play, None), vec![Do::FetchRealms]);
        assert!(f.on(0.1, Obs::Realms(Ok(vec![realm("1", RealmState::Asleep, 0)]))).is_empty());
        assert_eq!(fail(&f).line(), "Realm1 is asleep.");
    }

    #[test]
    fn cancel_and_stale_answers() {
        let mut f = flow();
        f.start(0.0, Goal::Play, None);
        f.on(0.1, Obs::Realms(Ok(vec![realm("1", RealmState::Asleep, 0)])));
        f.cancel();
        assert_eq!(f.phase, Phase::Idle);
        assert!(f.on(1.0, Obs::Wake(Ok(realms::WakeReply { state: RealmState::Up, eta_s: 0 }))).is_empty());
        assert!(f.on(1.0, ready(0)).is_empty());
        assert!(f.on(1.0, Obs::Account(Ok(()))).is_empty());
        assert!(f.tick(400.0).is_empty(), "an idle flow never times out");
        assert_eq!(f.phase, Phase::Idle);
    }

    /// The whole press against local mocks (never the real directory or wake): a plain-HTTP realms
    /// directory that answers asleep, accepts the wake, then reports the realm up at a local TLS
    /// server, which answers health 503 "still waking" first and then 200.
    #[test]
    fn whole_press_against_local_mocks() {
        use std::io::{Read, Write};
        // The realm's server: TLS with a throwaway self-signed certificate (trusted on first use).
        let tls_l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let realm_addr = format!("127.0.0.1:{}", tls_l.local_addr().unwrap().port());
        let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()));
        let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
        let cfg = std::sync::Arc::new(
            rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_no_client_auth().with_single_cert(vec![cert.cert.der().clone()], key).unwrap(),
        );
        let health_seen = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let hs = health_seen.clone();
        std::thread::spawn(move || {
            for (n, conn) in tls_l.incoming().enumerate() {
                let Ok(tcp) = conn else { continue };
                let mut s = rustls::StreamOwned::new(rustls::ServerConnection::new(cfg.clone()).unwrap(), tcp);
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf);
                hs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let (status, body) = if n == 0 {
                    ("503 Service Unavailable", r#"{"ok":false,"starting":true,"error":"the castle is still waking"}"#.to_owned())
                } else {
                    ("200 OK", format!(r#"{{"name":"Mock","players":1,"capacity":64,"protocol":{}}}"#, shared::net::PROTOCOL_ID))
                };
                let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = s.flush();
                s.conn.send_close_notify();
                let _ = s.flush();
            }
        });
        // The directory.
        let dir_l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", dir_l.local_addr().unwrap());
        let seen = std::sync::Arc::new(Mutex::new(Vec::<String>::new()));
        let seen2 = seen.clone();
        let ra = realm_addr.clone();
        std::thread::spawn(move || {
            let mut gets = 0;
            for conn in dir_l.incoming() {
                let Ok(mut s) = conn else { continue };
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let line = String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or_default().to_owned();
                seen2.lock().unwrap().push(line.clone());
                let (status, body) = if line.starts_with("POST /v1/wake") {
                    ("202 Accepted", r#"{"state":"starting","eta_s":120}"#.to_owned())
                } else {
                    gets += 1;
                    let state = if gets == 1 { "asleep" } else { "up" };
                    ("200 OK", format!(r#"{{"realms":[{{"id":"1","name":"Hogwarts","addr":"{ra}","state":"{state}","players":0,"capacity":64}}]}}"#))
                };
                let _ = write!(s, "HTTP/1.0 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            }
        });
        let _env = crate::net::account::PIN_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let known = std::env::temp_dir().join(format!("openhl-flow-test-known-{}.json", std::process::id()));
        // SAFETY: test-only env for the pin store (no other test in this process reads it concurrently with a write that matters).
        unsafe { std::env::set_var("OPENHL_KNOWN_SERVERS", &known) };
        let mut f = Flow { machine: PlayFlow { no_wake: false, ..Default::default() }, ..Flow::new(Some(base)) };
        let mut now = 0.0;
        let mut phases = vec![];
        let mut out = f.start(now, Goal::Play, None);
        let t0 = std::time::Instant::now();
        while out.is_empty() && t0.elapsed().as_secs() < 30 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            now += 0.5; // the flow's clock runs fast: polls come due without real waiting
            out = f.pump(now);
            let p = format!("{:?}", std::mem::discriminant(&f.machine.phase));
            if phases.last() != Some(&p) {
                phases.push(p);
            }
        }
        let _ = std::fs::remove_file(&known);
        assert_eq!(out, vec![Do::Account(realm_addr.clone())], "phases {phases:?}, directory saw {:?}", seen.lock().unwrap());
        assert!(health_seen.load(std::sync::atomic::Ordering::SeqCst) >= 2, "a 503 first, then 200");
        let lines = seen.lock().unwrap().clone();
        assert_eq!(lines.iter().filter(|l| l.starts_with("POST /v1/wake")).count(), 1, "one wake per press: {lines:?}");
        assert!(lines[0].starts_with("GET /v1/realms"));
        assert_eq!(f.account_done(now, Ok(())), vec![Do::Join(realm_addr)]);
    }
}
