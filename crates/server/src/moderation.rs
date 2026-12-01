//! rc76 (launch audit A3): text mutes and account bans, server only.
//!
//! - Console `/mute <name> [minutes]` (0 or none = until `/unmute`), `/unmute <name>`, `/ban <name|account
//!   id|username> [reason]`, `/unban <name|account id|username>`, `/bans`. The same lines (and `/kick`) from
//!   in-game chat for players holding [`NODE`] (`server.toml [permissions] admins` hold every node).
//! - Kept in `world_state` `mod:list` (realm '': Hogwarts and Hogwarts II share it), changed under the
//!   key's lock and reloaded every [`RELOAD_S`]. A ban is refused at `/v1/connect` ([`banned_in_store`]) and
//!   kicks a banned account that is online or joins; a mute drops that account's chat lines (commands still
//!   work). Keyed by account, so an alt of the same account is covered.
//! - OpenHL network bans (docs/design/trust-and-safety.md): a join ticket can say its account is banned by the
//!   OpenHL maintainers. `auth.reject_banned` (on) refuses it; `/ban allow <name>` / `/ban disallow <name>` keep
//!   a per-server allow list of OpenHL accounts let in anyway (in the same `mod:list`, by account id). The
//!   server only ever gets the flag and a reason code. Players let in with the flag show in `/bans` and `/status`.
//! - `OPENHL_MODERATION=0`: none of it (rc75: `/kick` only).

use std::collections::{BTreeMap, HashSet};
use std::sync::{Mutex, RwLock, mpsc};

use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use serde::{Deserialize, Serialize};
use shared::net::{PlayerName, ReliableChannel, ServerNotice};

use crate::{persist::Persisted, store::Store};

/// The permission node for in-game moderation lines.
pub const NODE: &str = "openhl.moderate";
/// The `world_state` key.
pub const KEY: &str = "mod:list";
/// Seconds between reloads of the shared list.
const RELOAD_S: f32 = 30.0;

pub fn enabled() -> bool {
    shared::social::env_on("OPENHL_MODERATION")
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Ban {
    pub who: String,
    pub why: String,
    pub at: i64,
}

/// The shared list.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct List {
    #[serde(default)]
    pub bans: BTreeMap<i64, Ban>,
    /// Account -> muted until (Unix s; 0 = until unmuted).
    #[serde(default)]
    pub mutes: BTreeMap<i64, i64>,
    /// OpenHL account id (a ticket's `sub`) -> its name: let in despite an OpenHL network ban.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub allow: BTreeMap<String, String>,
}

impl List {
    pub fn parse(s: Option<&str>) -> List {
        s.and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default()
    }

    pub fn muted(&self, account: i64, now: i64) -> bool {
        self.mutes.get(&account).is_some_and(|&until| until == 0 || until > now)
    }

    /// Applies one change and drops expired mutes.
    pub fn apply(&mut self, op: &Op, now: i64) {
        match op {
            Op::Mute { account, until } => {
                self.mutes.insert(*account, *until);
            }
            Op::Unmute { account } => {
                self.mutes.remove(account);
            }
            Op::Ban { account, ban } => {
                self.bans.insert(*account, ban.clone());
            }
            Op::Unban { account } => {
                self.bans.remove(account);
            }
            Op::Allow { sub, name } => {
                self.allow.insert(sub.clone(), name.clone());
            }
            Op::Disallow { sub } => {
                self.allow.remove(sub);
            }
        }
        self.mutes.retain(|_, until| *until == 0 || *until > now);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Mute { account: i64, until: i64 },
    Unmute { account: i64 },
    Ban { account: i64, ban: Ban },
    Unban { account: i64 },
    /// Let OpenHL account `sub` in despite a network ban.
    Allow { sub: String, name: String },
    Disallow { sub: String },
}

/// Banned join tickets refused lately: (lowercase name, name, sub), newest last (`/ban allow <name>` finds a
/// player who has no account here yet).
static REFUSED: Mutex<Vec<(String, String, String)>> = Mutex::new(Vec::new());
/// Accounts let in with an OpenHL network ban this run (allowed, or `auth.reject_banned` off) -> reason code.
static FLAGGED: Mutex<BTreeMap<i64, String>> = Mutex::new(BTreeMap::new());

/// A banned ticket was refused (its name and OpenHL account id; never more).
pub fn note_refused(name: &str, sub: &str) {
    let mut r = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    let low = name.to_ascii_lowercase();
    r.retain(|(l, _, _)| *l != low);
    r.push((low, name.to_owned(), sub.to_owned()));
    if r.len() > 64 {
        r.remove(0);
    }
}

fn refused(name: &str) -> Option<(String, String)> {
    let low = name.to_ascii_lowercase();
    REFUSED.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().find(|(l, _, _)| *l == low).map(|(_, n, s)| (s.clone(), n.clone()))
}

/// Account `a` joined with an OpenHL network ban (`reason`).
pub fn flag_network_ban(a: i64, reason: &str) {
    FLAGGED.lock().unwrap_or_else(|e| e.into_inner()).insert(a, reason.to_owned());
}

/// Account `a`'s OpenHL network ban reason, if it joined with one.
pub fn network_ban(a: i64) -> Option<String> {
    FLAGGED.lock().unwrap_or_else(|e| e.into_inner()).get(&a).cloned()
}

/// A ticket's ban check: is OpenHL account `sub` on this server's allow list (read under the key's lock;
/// false when the store can't answer)?
pub fn allowed_in_store(store: &Store, sub: &str) -> bool {
    let sub = sub.to_owned();
    let got = store.auth_blocking(|r| r.update_world_state(KEY, &mut |_| None, crate::store::now())).ok().and_then(Result::ok);
    got.is_some_and(|v| List::parse(v.as_deref()).allow.contains_key(&sub))
}

/// `/ban allow <name>` / `/ban disallow <name>` (`None`: another line). `find` names the OpenHL account of a
/// player: (sub, name).
pub fn parse_allow(line: &str, list: &List, find: impl Fn(&str) -> Option<(String, String)>) -> Option<Result<(Op, String), String>> {
    let w: Vec<&str> = line.split_whitespace().collect();
    if !w.first().is_some_and(|c| c.eq_ignore_ascii_case("/ban")) {
        return None;
    }
    let verb = w.get(1).map(|v| v.to_ascii_lowercase())?;
    if verb != "allow" && verb != "disallow" {
        return None;
    }
    let Some(name) = w.get(2) else { return Some(Err(format!("usage: /ban {verb} <name>"))) };
    if verb == "disallow" {
        let hit = list.allow.iter().find(|(s, n)| n.eq_ignore_ascii_case(name) || s.as_str() == *name).map(|(s, n)| (s.clone(), n.clone())).or_else(|| find(name));
        return Some(match hit {
            Some((sub, n)) => Ok((Op::Disallow { sub }, format!("{n} is no longer let in despite an OpenHL ban"))),
            None => Err(format!("/ban disallow: {name} isn't on the allow list")),
        });
    }
    Some(match find(name) {
        Some((sub, n)) => Ok((Op::Allow { sub, name: n.clone() }, format!("{n} may join despite an OpenHL ban"))),
        None => Err(format!("/ban allow: no OpenHL player {name} known here (they need to try joining once)")),
    })
}

/// The OpenHL account behind `name`: an account here bound to one, else a banned ticket refused lately.
fn find_openhl(name: &str, online: &[(Entity, String, i64)], store: Option<&Store>) -> Option<(String, String)> {
    let by_store = |id: Option<i64>, n: String| -> Option<(String, String)> {
        let s = store?;
        let row = match id {
            Some(id) => s.auth_blocking(move |r| r.account_by_id(id)).ok()?.ok()??,
            None => s.auth_blocking(move |r| r.account_by_name(&n)).ok()?.ok()??,
        };
        row.sub.map(|sub| (sub, row.username))
    };
    online
        .iter()
        .find(|(_, n, _)| n.eq_ignore_ascii_case(name))
        .and_then(|(_, _, a)| by_store(Some(*a), String::new()))
        .or_else(|| by_store(None, name.to_owned()))
        .or_else(|| refused(name))
}

/// Characters online whose account is muted (the chat routing asks [`is_muted`]).
static MUTED: RwLock<Option<HashSet<i64>>> = RwLock::new(None);
/// Lines to run: (the admin's link for the reply, or None for the console; the line).
static QUEUE: Mutex<Vec<(Option<Entity>, String)>> = Mutex::new(Vec::new());

/// Is this character's account muted? (Chat routing: `crate::plugins`.)
pub fn is_muted(character: i64) -> bool {
    MUTED.read().ok().and_then(|m| m.as_ref().map(|s| s.contains(&character))).unwrap_or(false)
}

/// A console line (`/mute`, `/unmute`, `/ban`, `/unban`, `/bans`).
pub fn push_console(line: String) {
    if let Ok(mut q) = QUEUE.lock() {
        q.push((None, line));
    }
}

/// The moderation commands (with `/kick`) a player may send from chat.
pub fn is_command(line: &str) -> bool {
    let cmd = line.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    matches!(cmd.as_str(), "/kick" | "/mute" | "/unmute" | "/ban" | "/unban" | "/bans")
}

/// An in-game moderation line from `link` by a player with [`NODE`]: queued, `true` (consumed).
pub fn intercept(link: Entity, line: &str, allowed: bool) -> bool {
    if !enabled() || !is_command(line) || !allowed {
        return false;
    }
    if let Ok(mut q) = QUEUE.lock() {
        q.push((Some(link), line.to_owned()));
    }
    true
}

/// `/v1/connect`: is account `a` banned (read under the key's lock; fails open when the store can't answer)?
pub fn banned_in_store(store: &Store, a: i64) -> Option<String> {
    if !enabled() {
        return None;
    }
    let got = store.auth_blocking(|r| r.update_world_state(KEY, &mut |_| None, crate::store::now())).ok()?.ok()?;
    List::parse(got.as_deref()).bans.get(&a).map(|b| if b.why.is_empty() { "This account is banned from this server.".to_owned() } else { format!("This account is banned from this server: {}", b.why) })
}

type Load = Mutex<mpsc::Receiver<anyhow::Result<Option<String>>>>;

#[derive(Resource, Default)]
pub struct Moderation {
    pub list: List,
    loading: Option<Load>,
    next_reload: f32,
}

/// What a command's name argument resolves to. rc79: an offline character banned by name (the name `/bans`
/// shows) resolves to that ban's account, so `/unban <name>` works after the kick.
fn resolve(arg: &str, online: &[(Entity, String, i64)], bans: &BTreeMap<i64, Ban>, store: Option<&Store>) -> Option<(i64, String)> {
    if let Some((_, n, a)) = online.iter().find(|(_, n, _)| n.eq_ignore_ascii_case(arg)) {
        return Some((*a, n.clone()));
    }
    if let Ok(id) = arg.parse::<i64>() {
        return Some((id, format!("account {id}")));
    }
    if let Some((a, b)) = bans.iter().find(|(_, b)| b.who.eq_ignore_ascii_case(arg)) {
        return Some((*a, b.who.clone()));
    }
    let name = arg.to_owned();
    let row = store?.auth_blocking(move |r| r.account_by_name(&name)).ok()?.ok()??;
    Some((row.id, row.username))
}

/// Parses one line into a change (or a reply). Pure: the console and chat share it.
pub fn parse(line: &str, now: i64, resolve: impl Fn(&str) -> Option<(i64, String)>) -> Result<(Op, String), String> {
    let w: Vec<&str> = line.split_whitespace().collect();
    let cmd = w.first().map(|c| c.to_ascii_lowercase()).unwrap_or_default();
    let target = || w.get(1).ok_or_else(|| format!("usage: {cmd} <name|account id|username>{}", if cmd == "/mute" { " [minutes]" } else if cmd == "/ban" { " [reason]" } else { "" })).and_then(|a| resolve(a).ok_or_else(|| format!("{cmd}: no player or account {a}")));
    match cmd.as_str() {
        "/mute" => {
            let (account, who) = target()?;
            let mins = w.get(2).and_then(|m| m.parse::<i64>().ok()).unwrap_or(0).max(0);
            let until = if mins == 0 { 0 } else { now + mins * 60 };
            Ok((Op::Mute { account, until }, if mins == 0 { format!("{who} is muted until /unmute") } else { format!("{who} is muted for {mins} min") }))
        }
        "/unmute" => target().map(|(account, who)| (Op::Unmute { account }, format!("{who} may chat again"))),
        "/ban" => {
            let (account, who) = target()?;
            let why = w[2..].join(" ");
            Ok((Op::Ban { account, ban: Ban { who: who.clone(), why: why.clone(), at: now } }, format!("{who} is banned{}", if why.is_empty() { String::new() } else { format!(": {why}") })))
        }
        "/unban" => target().map(|(account, who)| (Op::Unban { account }, format!("{who} is unbanned"))),
        _ => Err(format!("unknown moderation command {cmd}")),
    }
}

#[allow(clippy::type_complexity)]
fn run(
    time: Res<Time<Real>>,
    store: Option<Res<Store>>,
    mut m: ResMut<Moderation>,
    players: Query<(Entity, &PlayerName, &Persisted, &crate::ServerPlayer)>,
    joined: Query<(), Added<Persisted>>,
    mut links: Query<(&mut crate::ClientInfo, &mut MessageSender<ServerNotice>), With<ClientOf>>,
) {
    let now_s = time.elapsed_secs();
    let now = crate::store::now();
    // Reload the shared list (another realm's changes).
    if let Some(rx) = m.loading.take() {
        let got = rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected));
        match got {
            Ok(Ok(v)) => m.list = List::parse(v.as_deref()),
            Err(mpsc::TryRecvError::Empty) => m.loading = Some(rx),
            Ok(Err(e)) => warn!("moderation: loading {KEY} failed: {e:#}"),
            Err(mpsc::TryRecvError::Disconnected) => {}
        }
    } else if now_s >= m.next_reload
        && let Some(s) = store.as_deref()
    {
        m.next_reload = now_s + RELOAD_S;
        m.loading = Some(Mutex::new(s.call(|r| r.update_world_state(KEY, &mut |_| None, crate::store::now()))));
    }
    // Commands.
    let lines = QUEUE.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default();
    let online: Vec<(Entity, String, i64)> = players.iter().map(|(e, n, p, _)| (e, n.0.clone(), p.account_id)).collect();
    let mut kick: Vec<(i64, String)> = vec![];
    for (from, line) in lines {
        let reply = if line.split_whitespace().next().is_some_and(|c| c.eq_ignore_ascii_case("/bans")) {
            let mut out = format!("{} ban(s), {} mute(s)", m.list.bans.len(), m.list.mutes.len());
            for (a, b) in &m.list.bans {
                out.push_str(&format!("\n  ban {a} {} {}", b.who, b.why));
            }
            for (a, until) in &m.list.mutes {
                out.push_str(&format!("\n  mute {a} {}", if *until == 0 { "until unmuted".to_owned() } else { format!("{} min left", (until - now).max(0) / 60) }));
            }
            for n in m.list.allow.values() {
                out.push_str(&format!("\n  allowed despite an OpenHL ban: {n}"));
            }
            for (_, n, a) in &online {
                if let Some(why) = network_ban(*a) {
                    out.push_str(&format!("\n  online with an OpenHL ban: {n} ({why})"));
                }
            }
            out
        } else if line.split_whitespace().next().is_some_and(|c| c.eq_ignore_ascii_case("/kick")) {
            match line.split_whitespace().nth(1).and_then(|n| online.iter().find(|o| o.1.eq_ignore_ascii_case(n))) {
                Some((_, n, a)) => {
                    let why: Vec<&str> = line.split_whitespace().skip(2).collect();
                    kick.push((*a, if why.is_empty() { "kicked by a moderator".to_owned() } else { why.join(" ") }));
                    format!("kicking {n}")
                }
                None => "usage: /kick <online name> [reason]".to_owned(),
            }
        } else {
            let bans = m.list.bans.clone();
            let parsed = parse_allow(&line, &m.list, |n| find_openhl(n, &online, store.as_deref())).unwrap_or_else(|| parse(&line, now, |a| resolve(a, &online, &bans, store.as_deref())));
            match parsed {
                Ok((op, text)) => {
                    m.list.apply(&op, now);
                    // rc77: a reload already in flight read the list before this change; it would undo it
                    // until the next reload. The next one is queued after this save.
                    m.loading = None;
                    if let Op::Ban { account, ban } = &op {
                        kick.push((*account, if ban.why.is_empty() { "banned".to_owned() } else { format!("banned: {}", ban.why) }));
                    }
                    if let Some(s) = store.as_deref() {
                        let op2 = op.clone();
                        s.save("moderation", move |r| {
                            r.update_world_state(
                                KEY,
                                &mut |v| {
                                    let mut l = List::parse(v);
                                    l.apply(&op2, crate::store::now());
                                    serde_json::to_string(&l).ok()
                                },
                                crate::store::now(),
                            )
                            .map(|_| ())
                        });
                    }
                    info!("moderation: {text} ({})", if from.is_some() { "in game" } else { "console" });
                    text
                }
                Err(e) => e,
            }
        };
        match from.and_then(|l| links.get_mut(l).ok()) {
            Some((_, mut tx)) => tx.send::<ReliableChannel>(ServerNotice { text: reply, kicked: false }),
            None => println!("{reply}"),
        }
    }
    // A banned account online, or joining: out it goes.
    if !joined.is_empty() || !kick.is_empty() {
        for (_, n, p, sp) in &players {
            let why = kick.iter().find(|k| k.0 == p.account_id).map(|k| k.1.clone()).or_else(|| m.list.bans.get(&p.account_id).map(|b| if b.why.is_empty() { "banned".to_owned() } else { format!("banned: {}", b.why) }));
            if let Some(why) = why
                && let Ok((mut info, mut tx)) = links.get_mut(sp.link)
                && info.kick_at.is_none()
            {
                info!("moderation: {} leaves ({why})", n.0);
                tx.send::<ReliableChannel>(ServerNotice { text: why, kicked: true });
                info.kick_at = Some(time.elapsed_secs() + 0.5);
            }
        }
    }
    // The muted characters online.
    let set: HashSet<i64> = players.iter().filter(|(_, _, p, _)| m.list.muted(p.account_id, now)).map(|(_, _, p, _)| p.character_id).collect();
    if let Ok(mut g) = MUTED.write() {
        *g = Some(set);
    }
}

pub struct ModerationPlugin;

impl Plugin for ModerationPlugin {
    fn build(&self, app: &mut App) {
        if !enabled() {
            info!("moderation: off (OPENHL_MODERATION=0)");
            return;
        }
        app.init_resource::<Moderation>().add_systems(Update, run);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc79 (two-realm headless run): `/ban Ada` kicked her, then `/unban Ada` answered "no player or account
    /// Ada" (offline names only matched account usernames). The ban's own name resolves now.
    #[test]
    fn an_offline_banned_name_resolves_for_unban() {
        let bans = BTreeMap::from([(2, Ban { who: "Ada".into(), why: String::new(), at: 0 })]);
        assert_eq!(resolve("ada", &[], &bans, None), Some((2, "Ada".to_owned())));
        assert_eq!(resolve("Bea", &[], &bans, None), None);
        assert_eq!(resolve("5", &[], &bans, None), Some((5, "account 5".to_owned())));
        let (op, text) = parse("/unban ada", 0, |a| resolve(a, &[], &bans, None)).unwrap();
        assert_eq!((op, text.as_str()), (Op::Unban { account: 2 }, "Ada is unbanned"));
    }

    /// `/ban allow|disallow <name>`: by the player's OpenHL account; a name with no account here is found among
    /// the banned tickets refused lately; the list round-trips and an older list (no allow list) still reads.
    #[test]
    fn the_openhl_allow_list() {
        let find = |n: &str| (n.eq_ignore_ascii_case("ada")).then(|| ("acct_1".to_owned(), "Ada".to_owned()));
        let mut l = List::default();
        let (op, text) = parse_allow("/ban allow ada", &l, find).unwrap().unwrap();
        assert_eq!(op, Op::Allow { sub: "acct_1".into(), name: "Ada".into() });
        assert!(text.contains("Ada"));
        l.apply(&op, 0);
        assert_eq!(l.allow.get("acct_1").map(String::as_str), Some("Ada"));
        assert!(parse_allow("/ban allow bob", &l, find).unwrap().is_err());
        assert!(parse_allow("/ban allow", &l, find).unwrap().is_err());
        assert!(parse_allow("/ban ada spam", &l, find).is_none(), "an ordinary ban");
        assert!(parse_allow("/mute ada", &l, find).is_none());
        let (op, _) = parse_allow("/BAN disallow ADA", &l, |_| None).unwrap().unwrap();
        assert_eq!(op, Op::Disallow { sub: "acct_1".into() });
        let json = serde_json::to_string(&l).unwrap();
        assert_eq!(List::parse(Some(&json)), l);
        l.apply(&op, 0);
        assert!(l.allow.is_empty());
        assert!(!serde_json::to_string(&l).unwrap().contains("allow"), "an empty allow list isn't written");
        assert!(List::parse(Some(r#"{"bans":{},"mutes":{}}"#)).allow.is_empty());
        note_refused("Zed_9", "acct_9");
        assert_eq!(find_openhl("zed_9", &[], None), Some(("acct_9".into(), "Zed_9".into())));
        assert_eq!(find_openhl("nobody", &[], None), None);
        flag_network_ban(77, "malware");
        assert_eq!(network_ban(77).as_deref(), Some("malware"));
        assert_eq!(network_ban(78), None);
    }

    #[test]
    fn commands_parse_and_apply() {
        let res = |a: &str| (a == "Ada").then(|| (7, "Ada".to_owned()));
        let (op, text) = parse("/mute Ada 10", 1_000, res).unwrap();
        assert_eq!(op, Op::Mute { account: 7, until: 1_600 });
        assert!(text.contains("10 min"));
        let mut l = List::default();
        l.apply(&op, 1_000);
        assert!(l.muted(7, 1_599) && !l.muted(7, 1_600) && !l.muted(8, 1_000));
        l.apply(&parse("/ban Ada spam bot", 1_000, res).unwrap().0, 1_000);
        assert_eq!(l.bans.get(&7).map(|b| b.why.as_str()), Some("spam bot"));
        l.apply(&parse("/unban Ada", 1_000, res).unwrap().0, 2_000);
        assert!(l.bans.is_empty() && l.mutes.is_empty(), "expired mutes are dropped");
        assert!(parse("/mute Bob", 1_000, res).is_err());
        assert!(parse("/mute", 1_000, res).is_err());
        let json = serde_json::to_string(&List { bans: [(3, Ban { who: "x".into(), why: String::new(), at: 1 })].into(), mutes: [(4, 0)].into(), ..Default::default() }).unwrap();
        assert!(List::parse(Some(&json)).muted(4, i64::MAX), "0 = until unmuted");
        assert!(is_command("/BAN x") && is_command("/kick y") && !is_command("/w y hi"));
    }

    /// A mute in the store reaches the chat check; a ban kicks the online account (initialise + run in an App).
    #[test]
    fn moderation_runs_in_an_app() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(ModerationPlugin);
        let e = app
            .world_mut()
            .spawn((
                PlayerName("Ada".into()),
                Persisted::new(7, 70, 0.0, None, 30.0),
                crate::ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None },
            ))
            .id();
        app.update();
        push_console("/mute Ada".into());
        app.update();
        assert!(app.world().resource::<Moderation>().list.muted(7, crate::store::now()));
        assert!(is_muted(70));
        push_console("/unmute Ada".into());
        app.update();
        assert!(!is_muted(70));
        let _ = e;
    }
}
