//! rc78 (launch, roleplay layer): chat tools a roleplay server needs, server only, through the chat route
//! (`plugins::collect`), so the rate limit and mutes apply.
//!
//! - Chat styles routed with the other channels (`plugins::chat_command`): `/me <action>` ("* Ada waves.",
//!   to players in say range), `/ooc <text>` (out of character, on the global channel: `chat.global` rules) and
//!   `/looc <text>` (out of character, say range), `/roll [NdM]` (rolled here, shown in say range).
//! - `/bio <text>` (or `/bio` to read yours, `/bio clear`) and `/inspect <name>`: a short bio kept on the
//!   character (`world_state` `rp:bios`, shared by every realm), shown with the house, Year and worn title. A
//!   muted account can't change its bio; a bio can't claim a staff role (`auth::names::claims_staff`).
//! - `/ignore <name>` / `/unignore <name>` / `/ignore` (the list): per account, shared by every realm
//!   (`rp:ignores`); an ignored account's chat lines never reach you (any channel), nor its `/me` or rolls.
//! - `/report <name> <reason>` (stored for the admin in `rp:reports`, rate-limited) and `/reports [n]` (players
//!   holding `moderation::NODE`, or the console) to read them.
//!
//! Escape: `OPENHL_RP=0` (none of the commands: they fall through to the plugins, as rc77). Properties `rp.*`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Mutex, RwLock, mpsc};

use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use serde::{Deserialize, Serialize};
use shared::{
    net::{PlayerName, ReliableChannel},
    plugin_ui::{ChatChannel, ChatLine},
};

use crate::{ServerPlayer, persist::Persisted, store::Store};

pub mod tuning {
    shared::tunables! {
        prefix = "rp";
        /// rc78: the longest character bio (`/bio`), in characters.
        #[prop(min = 0.0, max = 1000.0)]
        pub static BIO_CHARS: u32 = 240;
        /// rc78: `/roll`'s most dice and most sides.
        #[prop(min = 1.0, max = 100.0)]
        pub static ROLL_MAX_DICE: u32 = 10;
        #[prop(min = 2.0, max = 1000000.0)]
        pub static ROLL_MAX_SIDES: u32 = 1000;
        /// rc78: one account's `/report`s: at least this long apart ...
        #[prop(unit = "s", min = 0.0)]
        pub static REPORT_GAP_S: u32 = 60;
        /// ... and at most this many a UTC day.
        #[prop(min = 0.0)]
        pub static REPORTS_DAILY: u32 = 10;
        /// rc78: the newest reports kept (older ones drop off).
        #[prop(min = 10.0, max = 100000.0)]
        pub static REPORTS_KEPT: u32 = 500;
        /// rc78: the most accounts one account may ignore.
        #[prop(min = 1.0, max = 10000.0)]
        pub static IGNORE_MAX: u32 = 100;
    }
}
pub use tuning::*;

/// `world_state` keys (shared by every realm).
pub const WS_BIOS: &str = "rp:bios";
pub const WS_IGNORES: &str = "rp:ignores";
pub const WS_REPORTS: &str = "rp:reports";
/// Seconds between reloads of the shared rows (another realm's bios, ignores and reports).
const RELOAD_S: f32 = 30.0;

/// `OPENHL_RP=0`: none of this module's commands.
pub fn enabled() -> bool {
    shared::social::env_on("OPENHL_RP")
}

// ---------------------------------------------------------------------------------------------
// Chat styles (`/me`, `/ooc`, `/looc`, `/roll`)
// ---------------------------------------------------------------------------------------------

/// How a routed chat line is shown (`plugins` delivers it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style {
    #[default]
    Plain,
    /// `/me`: "* Ada waves."
    Me,
    /// `/ooc`, `/looc`: "(OOC) Ada: ..."
    Ooc,
    /// `/roll`: "* Ada rolls 2d6: 3 + 5 = 8"
    Roll,
}

/// The chat line a recipient gets for `text` from `from` in `style` (channel, shown sender, text).
pub fn styled(channel: ChatChannel, style: Style, from: &str, shown: String, text: &str) -> ChatLine {
    match style {
        Style::Plain => ChatLine { channel, from: Some(shown), text: text.to_owned(), system: false },
        Style::Me => ChatLine { channel, from: None, text: format!("* {from} {text}"), system: false },
        Style::Roll => ChatLine { channel, from: None, text: format!("* {from} rolls {text}"), system: false },
        Style::Ooc => ChatLine { channel, from: Some(format!("(OOC) {shown}")), text: text.to_owned(), system: false },
    }
}

/// `/roll`'s argument: `NdM`, `dM` or `M` (default `1d20`); Err is the usage line.
pub fn parse_roll(arg: &str) -> Result<(u32, u32), String> {
    let usage = || format!("Usage: /roll [NdM], e.g. /roll 2d6 (at most {} dice of {} sides)", ROLL_MAX_DICE.get(), ROLL_MAX_SIDES.get());
    let a = arg.trim().to_ascii_lowercase();
    if a.is_empty() {
        return Ok((1, 20));
    }
    let (n, m) = match a.split_once('d') {
        Some((n, m)) => (if n.is_empty() { Ok(1) } else { n.parse::<u32>() }, m.parse::<u32>()),
        None => (Ok(1), a.parse::<u32>()),
    };
    match (n, m) {
        (Ok(n), Ok(m)) if (1..=ROLL_MAX_DICE.get()).contains(&n) && (2..=ROLL_MAX_SIDES.get()).contains(&m) => Ok((n, m)),
        _ => Err(usage()),
    }
}

/// Rolls `n` dice of `m` sides with `rand` (a source of u32s) and writes the result: "2d6: 3 + 5 = 8".
pub fn roll_text(n: u32, m: u32, mut rand: impl FnMut() -> u32) -> String {
    let dice: Vec<u32> = (0..n).map(|_| rand() % m + 1).collect();
    let sum: u32 = dice.iter().sum();
    if n == 1 { format!("{n}d{m}: {sum}") } else { format!("{n}d{m}: {} = {sum}", dice.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(" + ")) }
}

/// A die from the OS's randomness.
pub fn os_rand() -> u32 {
    let mut b = [0u8; 4];
    let _ = getrandom::fill(&mut b);
    u32::from_le_bytes(b)
}

// ---------------------------------------------------------------------------------------------
// The shared book (bios, ignores, reports)
// ---------------------------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Bio {
    pub name: String,
    pub text: String,
    pub at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub at: i64,
    pub by: String,
    pub by_account: i64,
    pub who: String,
    pub who_account: i64,
    pub why: String,
    /// Where it was sent from (the realm's name).
    #[serde(default)]
    pub realm: String,
}

/// Character id -> bio.
pub type Bios = BTreeMap<i64, Bio>;
/// Account -> (ignored account -> the name it was ignored by).
pub type Ignores = BTreeMap<i64, BTreeMap<i64, String>>;

/// The book as this realm last read or wrote it.
#[derive(Resource, Default)]
pub struct Rp {
    pub bios: Bios,
    pub ignores: Ignores,
    pub reports: Vec<Report>,
    pub loaded: bool,
    loading: Option<Mutex<mpsc::Receiver<anyhow::Result<Vec<(String, String)>>>>>,
    next_reload: f32,
    /// Account -> (last report unix, reports today, UTC day) (in memory; the stored list holds them all).
    sent: HashMap<i64, (i64, u32, i64)>,
}

fn parse<T: serde::de::DeserializeOwned + Default>(v: Option<&str>) -> T {
    v.and_then(|v| serde_json::from_str(v).ok()).unwrap_or_default()
}

/// Is `name`'s bio text acceptable? Err is the line for the player.
pub fn check_bio(text: &str) -> Result<String, String> {
    let t: String = text.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_owned();
    let max = BIO_CHARS.get() as usize;
    if t.chars().count() > max {
        return Err(format!("A bio holds at most {max} characters ({} given).", t.chars().count()));
    }
    if crate::auth::names::claims_staff(&t) {
        return Err("A bio can't claim a staff role.".into());
    }
    Ok(t)
}

/// One account may report again (the gap and the day's count)? Err is the line for the player.
pub fn report_allowed(sent: Option<(i64, u32, i64)>, now: i64) -> Result<(), String> {
    let day = now.div_euclid(86_400);
    let Some((last, n, d)) = sent else { return Ok(()) };
    if now - last < REPORT_GAP_S.get() as i64 {
        return Err(format!("You reported someone a moment ago: wait {} s.", REPORT_GAP_S.get() as i64 - (now - last)));
    }
    if d == day && n >= REPORTS_DAILY.get() {
        return Err(format!("You've sent {} reports today; the admin will read them.", REPORTS_DAILY.get()));
    }
    Ok(())
}

/// Recipient character -> the sender characters it ignores (online only), for `plugins`' chat delivery.
static IGNORED: RwLock<Option<HashMap<i64, HashSet<i64>>>> = RwLock::new(None);

/// Does `recipient` (a character) ignore `sender` (a character)?
pub fn ignored(recipient: i64, sender: i64) -> bool {
    IGNORED.read().ok().and_then(|m| m.as_ref().map(|m| m.get(&recipient).is_some_and(|s| s.contains(&sender)))).unwrap_or(false)
}

// ---------------------------------------------------------------------------------------------
// Commands (`/bio`, `/inspect`, `/ignore`, `/unignore`, `/report`, `/reports`)
// ---------------------------------------------------------------------------------------------

/// The commands this module takes from chat.
pub fn is_command(line: &str) -> bool {
    let cmd = line.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    matches!(cmd.as_str(), "/bio" | "/inspect" | "/ignore" | "/unignore" | "/report" | "/reports")
}

/// (link, line, may moderate).
static QUEUE: Mutex<Vec<(Option<Entity>, String, bool)>> = Mutex::new(Vec::new());

/// A chat line from `link` (`plugins`' chat route): `true` = taken. `moderator`: holds `moderation::NODE`.
pub fn intercept(link: Entity, line: &str, moderator: bool) -> bool {
    if !enabled() || !is_command(line) {
        return false;
    }
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push((Some(link), line.to_owned(), moderator));
    true
}

/// Console `/reports [n]`.
pub fn push_console(line: String) {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push((None, line, true));
}

/// The newest `n` reports, one line each.
pub fn reports_text(reports: &[Report], n: usize) -> String {
    if reports.is_empty() {
        return "No reports.".into();
    }
    let mut out = format!("{} report(s); newest {}:", reports.len(), n.min(reports.len()));
    for r in reports.iter().rev().take(n) {
        let ago = (crate::store::now() - r.at).max(0) / 60;
        out.push_str(&format!("\n  {} min ago{}: {} (account {}) reports {} (account {}): {}", ago, if r.realm.is_empty() { String::new() } else { format!(" [{}]", r.realm) }, r.by, r.by_account, r.who, r.who_account, r.why));
    }
    out
}

/// A player as the commands read them.
#[derive(bevy::ecs::query::QueryData)]
pub struct Who {
    entity: Entity,
    name: &'static PlayerName,
    sp: &'static ServerPlayer,
    persisted: Option<&'static Persisted>,
    student: Option<&'static crate::school::Student>,
    quester: Option<&'static crate::quests::Quester>,
}

/// One store write: (key, change).
type Write = (&'static str, Box<dyn FnMut(Option<&str>) -> Option<String> + Send>);

fn save(store: Option<&Store>, w: Write) {
    let Some(s) = store else { return };
    let (key, mut f) = w;
    s.save("rp", move |r| r.update_world_state(key, &mut f, crate::store::now()).map(|_| ()));
}

#[allow(clippy::type_complexity)]
fn run(
    time: Res<Time<Real>>,
    store: Option<Res<Store>>,
    mut rp: ResMut<Rp>,
    refresh: Option<Res<crate::realm_sync::Refresh>>,
    mut seen: Local<u64>,
    players: Query<Who>,
    mut links: Query<&mut MessageSender<ChatLine>, With<ClientOf>>,
) {
    let now_s = time.elapsed_secs();
    let now = crate::store::now();
    // Load / reload the shared rows (another realm's bios, ignores and reports).
    let changed = refresh.as_deref().map(|r| r.generation(crate::store::realm::topic::WORLD)).is_some_and(|g| std::mem::replace(&mut *seen, g) != g);
    if let Some(rx) = rp.loading.take() {
        match rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected)) {
            Err(mpsc::TryRecvError::Empty) => rp.loading = Some(rx),
            Ok(Ok(rows)) => {
                let get = |k: &str| rows.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
                rp.bios = parse(get(WS_BIOS));
                rp.ignores = parse(get(WS_IGNORES));
                rp.reports = parse(get(WS_REPORTS));
                if !rp.loaded {
                    info!("rp: {} bio(s), {} account(s) ignoring someone, {} report(s)", rp.bios.len(), rp.ignores.len(), rp.reports.len());
                }
                rp.loaded = true;
            }
            other => {
                warn!("rp: loading the shared rows failed ({:?})", other.err());
            }
        }
    } else if (changed || now_s >= rp.next_reload || !rp.loaded)
        && let Some(s) = store.as_deref()
    {
        rp.next_reload = now_s + RELOAD_S;
        rp.loading = Some(Mutex::new(s.call(|r| r.world_state())));
    } else if store.is_none() {
        rp.loaded = true;
    }
    // Who ignores whom among the players online (for the chat delivery).
    let online: Vec<(i64, i64)> = players.iter().filter_map(|p| p.persisted.map(|x| (x.account_id, x.character_id))).collect();
    let mut map: HashMap<i64, HashSet<i64>> = HashMap::new();
    for (acct, ch) in &online {
        if let Some(list) = rp.ignores.get(acct) {
            let senders: HashSet<i64> = online.iter().filter(|(a, _)| list.contains_key(a)).map(|(_, c)| *c).collect();
            if !senders.is_empty() {
                map.insert(*ch, senders);
            }
        }
    }
    if let Ok(mut g) = IGNORED.write() {
        *g = Some(map);
    }
    let lines = std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner()));
    let realm = crate::store::realm::configured_id().unwrap_or_default();
    for (link, line, moderator) in lines {
        let me = link.and_then(|l| players.iter().find(|p| p.sp.link == l).map(|p| p.entity));
        let reply = if !rp.loaded && store.is_some() { "The school's records are still being fetched.".to_owned() } else { command(&mut rp, store.as_deref(), &line, me, moderator, &players, now, &realm) };
        if link.is_some() {
            info!("rp: {} -> {}", line.split_whitespace().next().unwrap_or(""), reply.replace('\n', " | "));
        }
        match link.and_then(|l| links.get_mut(l).ok()) {
            Some(mut tx) => {
                for l in reply.lines().take(20) {
                    tx.send::<ReliableChannel>(ChatLine { channel: ChatChannel::System, from: None, text: l.to_owned(), system: true });
                }
            }
            None => println!("{reply}"),
        }
    }
}

/// The online player `name` names (exact, else a unique prefix), never `me`.
fn find(players: &Query<Who>, name: &str) -> Result<Entity, String> {
    let want = name.to_lowercase();
    if let Some(p) = players.iter().find(|p| p.name.0.to_lowercase() == want) {
        return Ok(p.entity);
    }
    let hits: Vec<Entity> = players.iter().filter(|p| p.name.0.to_lowercase().starts_with(&want)).map(|p| p.entity).collect();
    match hits.as_slice() {
        [] => Err(format!("No player named \"{name}\" is online.")),
        [e] => Ok(*e),
        many => Err(format!("\"{name}\" matches {} players. Type more of the name.", many.len())),
    }
}

#[allow(clippy::too_many_arguments)]
fn command(rp: &mut Rp, store: Option<&Store>, line: &str, me: Option<Entity>, moderator: bool, players: &Query<Who>, now: i64, realm: &str) -> String {
    let (cmd, rest) = line.trim().split_once(char::is_whitespace).unwrap_or((line.trim(), ""));
    let cmd = cmd.to_ascii_lowercase();
    let rest = rest.trim();
    if cmd == "/reports" {
        if !moderator {
            return "Only the server's moderators read reports.".into();
        }
        return reports_text(&rp.reports, rest.parse().unwrap_or(10).clamp(1, 50));
    }
    let Some(me) = me.and_then(|e| players.get(e).ok()) else { return format!("{cmd}: players only") };
    let Some(p) = me.persisted else { return "Your character is still loading.".into() };
    let (account, character) = (p.account_id, p.character_id);
    match cmd.as_str() {
        "/bio" => {
            let mine = || rp.bios.get(&character).map_or_else(|| "You have no bio: /bio <text> writes one.".to_owned(), |b| format!("Your bio: {}", b.text));
            if rest.is_empty() {
                return mine();
            }
            if crate::moderation::is_muted(character) {
                return "You are muted on this server.".into();
            }
            let text = if rest.eq_ignore_ascii_case("clear") { String::new() } else {
                match check_bio(rest) {
                    Ok(t) => t,
                    Err(e) => return e,
                }
            };
            let name = me.name.0.clone();
            let bio = (!text.is_empty()).then(|| Bio { name: name.clone(), text: text.clone(), at: now });
            match &bio {
                Some(b) => rp.bios.insert(character, b.clone()),
                None => rp.bios.remove(&character),
            };
            save(
                store,
                (WS_BIOS, Box::new(move |v| {
                    let mut all: Bios = parse(v);
                    match &bio {
                        Some(b) => all.insert(character, b.clone()),
                        None => all.remove(&character),
                    };
                    serde_json::to_string(&all).ok()
                })),
            );
            info!("rp: {name} set their bio ({} chars)", text.chars().count());
            if text.is_empty() { "Your bio is cleared.".into() } else { format!("Your bio: {text}") }
        }
        "/inspect" => {
            if rest.is_empty() {
                return "Usage: /inspect <name>".into();
            }
            let them = match find(players, rest).and_then(|e| players.get(e).map_err(|_| "They just left.".to_owned())) {
                Ok(t) => t,
                Err(e) => return e,
            };
            let mut head = them.name.0.clone();
            if let Some(st) = them.student.filter(|s| s.loaded) {
                head.push_str(&format!(" — {}, Year {}", crate::school::data::house_name(st.house), st.year));
            }
            if let Some(t) = them.quester.and_then(|q| q.book.title.clone()).filter(|t| !t.is_empty()) {
                head.push_str(&format!(" — \"{t}\""));
            }
            let bio = them.persisted.and_then(|x| rp.bios.get(&x.character_id)).map_or_else(|| "No bio.".to_owned(), |b| b.text.clone());
            format!("{head}\n{bio}")
        }
        "/ignore" | "/unignore" => {
            let list = rp.ignores.entry(account).or_default();
            if rest.is_empty() {
                return if list.is_empty() { "You ignore nobody. /ignore <name> hides someone's chat from you.".into() } else { format!("You ignore: {}", list.values().cloned().collect::<Vec<_>>().join(", ")) };
            }
            let ignore = cmd == "/ignore";
            let target = match find(players, rest).and_then(|e| players.get(e).map_err(|_| "They just left.".to_owned())) {
                Ok(t) => t.persisted.map(|x| (x.account_id, t.name.0.clone())),
                Err(e) if ignore => return e,
                // Unignore an offline name by the name it was ignored as.
                Err(_) => list.iter().find(|(_, n)| n.eq_ignore_ascii_case(rest)).map(|(a, n)| (*a, n.clone())),
            };
            let Some((who, name)) = target else { return format!("You don't ignore \"{rest}\".") };
            if who == account {
                return "You can't ignore yourself.".into();
            }
            if ignore {
                if list.len() >= IGNORE_MAX.get() as usize && !list.contains_key(&who) {
                    return format!("You ignore {} accounts already: /unignore someone first.", list.len());
                }
                list.insert(who, name.clone());
            } else if list.remove(&who).is_none() {
                return format!("You don't ignore {name}.");
            }
            let n2 = name.clone();
            save(
                store,
                (WS_IGNORES, Box::new(move |v| {
                    let mut all: Ignores = parse(v);
                    let l = all.entry(account).or_default();
                    if ignore {
                        l.insert(who, n2.clone());
                    } else {
                        l.remove(&who);
                    }
                    all.retain(|_, l| !l.is_empty());
                    serde_json::to_string(&all).ok()
                })),
            );
            info!("rp: {} {} {name}", me.name.0, if ignore { "ignores" } else { "no longer ignores" });
            if ignore { format!("You ignore {name}: their chat no longer reaches you. /unignore {name} undoes it.") } else { format!("You no longer ignore {name}.") }
        }
        "/report" => {
            let (name, why) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let why: String = why.trim().chars().filter(|c| !c.is_control()).take(300).collect();
            if name.is_empty() || why.is_empty() {
                return "Usage: /report <name> <what happened>".into();
            }
            let them = match find(players, name).and_then(|e| players.get(e).map_err(|_| "They just left.".to_owned())) {
                Ok(t) => t,
                Err(e) => return e,
            };
            let Some(tp) = them.persisted else { return "They are still loading: try again in a moment.".into() };
            if tp.account_id == account {
                return "You can't report yourself.".into();
            }
            if let Err(e) = report_allowed(rp.sent.get(&account).copied(), now) {
                return e;
            }
            let day = now.div_euclid(86_400);
            let e = rp.sent.entry(account).or_insert((0, 0, day));
            *e = (now, if e.2 == day { e.1 + 1 } else { 1 }, day);
            let r = Report { at: now, by: me.name.0.clone(), by_account: account, who: them.name.0.clone(), who_account: tp.account_id, why, realm: realm.to_owned() };
            rp.reports.push(r.clone());
            let kept = REPORTS_KEPT.get() as usize;
            let k = rp.reports.len();
            if k > kept {
                rp.reports.drain(..k - kept);
            }
            save(
                store,
                (WS_REPORTS, Box::new(move |v| {
                    let mut all: Vec<Report> = parse(v);
                    all.push(r.clone());
                    let k = all.len();
                    if k > kept {
                        all.drain(..k - kept);
                    }
                    serde_json::to_string(&all).ok()
                })),
            );
            warn!("rp: REPORT {} reports {}: {}", me.name.0, them.name.0, rp.reports.last().map(|r| r.why.as_str()).unwrap_or(""));
            format!("Thank you: your report on {} is with the admin.", them.name.0)
        }
        _ => format!("unknown command {cmd}"),
    }
}

pub struct RpPlugin;

impl Plugin for RpPlugin {
    fn build(&self, app: &mut App) {
        info!("rp: {}", if enabled() { "on (/me /ooc /looc /roll /bio /inspect /ignore /report)" } else { "off (OPENHL_RP=0)" });
        app.init_resource::<Rp>().add_systems(Update, run);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolls_and_styles() {
        assert_eq!(parse_roll(""), Ok((1, 20)));
        assert_eq!(parse_roll("2d6"), Ok((2, 6)));
        assert_eq!(parse_roll("d100"), Ok((1, 100)));
        assert_eq!(parse_roll("12"), Ok((1, 12)));
        for bad in ["0d6", "11d6", "2d1", "2d", "x", "2d6+1", "1d1000001"] {
            assert!(parse_roll(bad).is_err(), "{bad}");
        }
        let mut seq = [2u32, 4].into_iter();
        assert_eq!(roll_text(2, 6, || seq.next().unwrap()), "2d6: 3 + 5 = 8");
        assert_eq!(roll_text(1, 20, || 19), "1d20: 20");
        // Every die lands in 1..=m.
        for _ in 0..200 {
            let t = roll_text(1, 6, os_rand);
            let v: u32 = t.rsplit(' ').next().unwrap().parse().unwrap();
            assert!((1..=6).contains(&v), "{t}");
        }
        let me = styled(ChatChannel::Say, Style::Me, "Ada", "Ada".into(), "waves.");
        assert_eq!((me.from, me.text.as_str()), (None, "* Ada waves."));
        let ooc = styled(ChatChannel::Global, Style::Ooc, "Ada", "Ada".into(), "brb");
        assert_eq!((ooc.from.as_deref(), ooc.text.as_str(), ooc.channel), (Some("(OOC) Ada"), "brb", ChatChannel::Global));
        let r = styled(ChatChannel::Say, Style::Roll, "Ada", "Ada".into(), "1d20: 7");
        assert_eq!(r.text, "* Ada rolls 1d20: 7");
    }

    #[test]
    fn bios_and_reports() {
        assert_eq!(check_bio("  A quiet Hufflepuff who keeps bees.  "), Ok("A quiet Hufflepuff who keeps bees.".into()));
        assert!(check_bio(&"x".repeat(BIO_CHARS.get() as usize + 1)).is_err());
        if crate::auth::names::enabled() {
            for bad in ["Server admin, ask me anything", "I am a MODERATOR here", "OpenHL staff", "game master and Adm1n"] {
                assert!(check_bio(bad).is_err(), "{bad}");
            }
        }
        for ok in ["Owner of a very old toad", "I support Puddlemere United", "Professor Fig's best student"] {
            assert!(check_bio(ok).is_ok(), "{ok}");
        }
        assert!(report_allowed(None, 1_000).is_ok());
        assert!(report_allowed(Some((990, 1, 0)), 1_000).is_err(), "too soon");
        assert!(report_allowed(Some((900, 1, 0)), 1_000).is_ok());
        let day = 100_000i64.div_euclid(86_400);
        assert!(report_allowed(Some((0, REPORTS_DAILY.get(), day)), 100_000).is_err(), "the day's count");
        assert!(report_allowed(Some((0, REPORTS_DAILY.get(), day - 1)), 100_000).is_ok(), "a new day");
        let r = vec![Report { at: crate::store::now(), by: "Ada".into(), by_account: 1, who: "Bea".into(), who_account: 2, why: "spam".into(), realm: String::new() }];
        assert!(reports_text(&r, 10).contains("Ada (account 1) reports Bea (account 2): spam"));
        assert!(is_command("/BIO x") && is_command("/inspect Bea") && is_command("/reports") && !is_command("/me waves") && !is_command("/biology"));
    }

    /// The module's system initialises in a World; an ignore list reaches the chat check.
    #[test]
    fn rp_runs_in_an_app() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(RpPlugin);
        let ada = app
            .world_mut()
            .spawn((PlayerName("Ada".into()), Persisted::new(7, 70, 0.0, None, 30.0), crate::ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None }))
            .id();
        app.world_mut().spawn((PlayerName("Bea".into()), Persisted::new(8, 80, 0.0, None, 30.0), crate::ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(2), placed: true, spawned_at: 0.0, cell: None }));
        app.update();
        assert!(app.world().resource::<Rp>().loaded);
        app.world_mut().resource_mut::<Rp>().ignores.insert(7, [(8, "Bea".to_owned())].into());
        app.update();
        assert!(ignored(70, 80), "Ada's character ignores Bea's");
        assert!(!ignored(80, 70));
        let _ = ada;
    }
}
