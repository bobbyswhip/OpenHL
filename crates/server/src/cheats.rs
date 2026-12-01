//! Validation ledger (server hardening, 2026-10-30): one place every refused or implausible client
//! request is counted, so an operator can see who is sending them without reading a log flood.
//!
//! The checks themselves live where the request is handled (`combat::receive_casts` refuses a
//! cast on cooldown, `inventory::handle_buy` a far-away purchase, ...); each refusal that a
//! well-behaved client never produces calls [`note`] with its [`Check`]. The ledger logs **once
//! per offender per check** (then every 100th event), keeps counters, and `/cheats` prints them.
//! Two checks run here: a 4 Hz **speed / teleport monitor** on every player body (structural on
//! a server that simulates inputs itself, so it catches physics blow-ups and future bugs rather
//! than cheaters) and a per-link **packet flood** monitor that kicks a link that stays over
//! `cheats.flood_pkt_s` for `FLOOD_KICK_SECS`.
//!
//! Escapes: `OPENHL_CHEATS=0` turns the ledger off (the per-event log lines of each handler stay
//! as before); `OPENHL_CHECK_<NAME>=0` turns one check off (`NAME` = the check's upper-case name,
//! e.g. `OPENHL_CHECK_MSG_FLOOD=0`).

// Bevy systems take their queries as parameters.
#![allow(clippy::type_complexity)]

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Mutex, OnceLock},
};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, input::native::ActionState, server::ClientOf};
use shared::{
    PlayerInput,
    flight::Flight,
    net::{LinkTraffic, PlayerName, PlayerWorld, ReliableChannel, ServerNotice, Transit},
};

use crate::{ClientInfo, ServerPlayer};

/// Tunables as `cheats.*` properties (docs/properties/cheats.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "cheats";
        /// Inbound packets per second a link may send before the flood check counts it (a healthy
        /// client sends ~60-75: one input packet per tick plus acks).
        #[prop(unit = "pkt/s", min = 60.0, max = 10000.0)]
        pub static FLOOD_PKT_S: u32 = 300;
        /// Kick a link that stays over `cheats.flood_pkt_s` for 10 s (false: count and log only).
        #[prop()]
        pub static FLOOD_KICK: bool = true;
        /// Speed monitor tolerance: a body may move this many times the mode's cap between two
        /// samples before the `speed` check counts it (sampling and knock-back need slack).
        #[prop(min = 1.0, max = 5.0)]
        pub static SPEED_SLACK: f32 = 1.3;
        /// Economy Stage E (docs/design/economy.md §9): gathering picks per real hour the `harvest_rate`
        /// check allows, sustained (a bot's pace, not a keen player's).
        #[prop(min = 1.0)]
        pub static HARVEST_RATE_PER_H: u32 = 120;
        /// Consecutive real hours over `cheats.harvest_rate_per_h` before `harvest_rate` counts.
        #[prop(min = 1.0, max = 24.0)]
        pub static HARVEST_RATE_HOURS: u32 = 2;
        /// Commission deliveries one player may make per real minute before `commission_rate` counts.
        #[prop(min = 1.0)]
        pub static COMMISSION_RATE_PER_MIN: u32 = 10;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// Seconds over the flood threshold before the link is noted / kicked.
const FLOOD_NOTE_SECS: u8 = 3;
const FLOOD_KICK_SECS: u8 = 10;
/// Seconds after a hold / transit / world change during which the speed monitor skips a body.
const SPEED_GRACE_S: f32 = 2.0;

/// Everything the ledger counts. `name()` is the `/cheats` column and the `OPENHL_CHECK_<NAME>` key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Check {
    /// A body moved further between two samples than its mode allows.
    Speed,
    /// A non-finite yaw / pitch / move direction in an input.
    Input,
    /// Casts over `combat.max_casts_per_sec`.
    CastRate,
    /// A cut, locked or unlearned spell.
    CastLocked,
    /// A cast while the spell was on cooldown.
    CastCooldown,
    /// A zero or non-finite aim.
    CastAim,
    /// A non-finite utility-spell aim.
    UtilityAim,
    /// A vendor request from out of reach.
    TradeFar,
    /// A purchase over `inventory.max_buy_qty`.
    TradeQty,
    /// A purchase the purse can't pay.
    TradeMoney,
    /// A Gringotts request from out of reach.
    BankFar,
    /// A lock picked faster than the minigame allows.
    UnlockFast,
    /// A re-dress inside the 1 s rate.
    AppearanceRate,
    /// More inbound packets per second than `cheats.flood_pkt_s`.
    MsgFlood,
    /// A second `Hello` on a link that already joined.
    HelloRepeat,
    /// Economy Stage D: trade-window requests over `trade.requests_per_s`.
    TradeRate,
    /// Economy Stage D: a trade offer or letter parcel of things not carried, untradeable, or malformed.
    TradeInvalid,
    /// Economy Stage D: a flagged (not blocked) transfer: galleons for nothing (§9 gold sellers).
    TradeFlag,
    /// Economy Stage D: Owl Post requests over `owlpost.requests_per_s`.
    MailRate,
    /// Economy Stage E (§9 bots): more than `cheats.harvest_rate_per_h` picks in each of the last
    /// `cheats.harvest_rate_hours` real hours.
    HarvestRate,
    /// Economy Stage E: commission deliveries over `cheats.commission_rate_per_min`.
    CommissionRate,
    /// Economy Stage E: Exchange requests over `exchange.requests_per_s`.
    ExchangeRate,
    /// Economy Stage E (§9 manipulation): an Exchange order priced outside the band.
    ExchangeBand,
}

/// How many checks there are (the ledger's arrays).
const N: usize = 23;

impl Check {
    pub const ALL: [Check; N] = [
        Check::Speed,
        Check::Input,
        Check::CastRate,
        Check::CastLocked,
        Check::CastCooldown,
        Check::CastAim,
        Check::UtilityAim,
        Check::TradeFar,
        Check::TradeQty,
        Check::TradeMoney,
        Check::BankFar,
        Check::UnlockFast,
        Check::AppearanceRate,
        Check::MsgFlood,
        Check::HelloRepeat,
        Check::TradeRate,
        Check::TradeInvalid,
        Check::TradeFlag,
        Check::MailRate,
        Check::HarvestRate,
        Check::CommissionRate,
        Check::ExchangeRate,
        Check::ExchangeBand,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Check::Speed => "speed",
            Check::Input => "input",
            Check::CastRate => "cast_rate",
            Check::CastLocked => "cast_locked",
            Check::CastCooldown => "cast_cooldown",
            Check::CastAim => "cast_aim",
            Check::UtilityAim => "utility_aim",
            Check::TradeFar => "trade_far",
            Check::TradeQty => "trade_qty",
            Check::TradeMoney => "trade_money",
            Check::BankFar => "bank_far",
            Check::UnlockFast => "unlock_fast",
            Check::AppearanceRate => "appearance_rate",
            Check::MsgFlood => "msg_flood",
            Check::HelloRepeat => "hello_repeat",
            Check::TradeRate => "trade_rate",
            Check::TradeInvalid => "trade_invalid",
            Check::TradeFlag => "trade_flag",
            Check::MailRate => "mail_rate",
            Check::HarvestRate => "harvest_rate",
            Check::CommissionRate => "commission_rate",
            Check::ExchangeRate => "exchange_rate",
            Check::ExchangeBand => "exchange_band",
        }
    }

    fn index(self) -> usize {
        Check::ALL.iter().position(|c| *c == self).unwrap_or(0)
    }
}

/// `OPENHL_CHEATS=0`: the ledger is off; `OPENHL_CHECK_<NAME>=0`: that check is off.
pub fn enabled(check: Check) -> bool {
    static V: OnceLock<[bool; N]> = OnceLock::new();
    V.get_or_init(|| {
        let all = std::env::var("OPENHL_CHEATS").map_or(true, |v| v.trim() != "0");
        let mut on = [all; N];
        for (i, c) in Check::ALL.iter().enumerate() {
            if std::env::var(format!("OPENHL_CHECK_{}", c.name().to_ascii_uppercase())).is_ok_and(|v| v.trim() == "0") {
                on[i] = false;
            }
        }
        on
    })[check.index()]
}

#[derive(Default, Clone, Debug)]
struct Offender {
    events: u64,
    last_detail: String,
}

/// The counters (process-wide, so a handler anywhere notes with one line and no new system param).
#[derive(Default, Debug)]
pub struct Ledger {
    by: BTreeMap<(String, Check), Offender>,
    totals: [u64; N],
    pub kicked: u32,
}

static LEDGER: Mutex<Ledger> = Mutex::new(Ledger { by: BTreeMap::new(), totals: [0; N], kicked: 0 });

fn ledger() -> std::sync::MutexGuard<'static, Ledger> {
    LEDGER.lock().unwrap_or_else(|e| e.into_inner())
}

/// Counts one event of `check` against `who` (a player name). Logs the first event of each
/// offender/check pair and every 100th after it. Returns true when it logged.
pub fn note(who: &str, check: Check, detail: &str) -> bool {
    if !enabled(check) {
        return false;
    }
    let mut l = ledger();
    l.totals[check.index()] += 1;
    let o = l.by.entry((who.to_owned(), check)).or_default();
    o.events += 1;
    if detail.is_empty() {
        o.last_detail.clear();
    } else {
        o.last_detail = detail.chars().take(80).collect();
    }
    let log = o.events == 1 || o.events.is_multiple_of(100);
    if log {
        let n = o.events;
        warn!("cheats: {} [{}] x{n}{}{}", who, check.name(), if detail.is_empty() { "" } else { ": " }, detail);
    }
    log
}

/// A refused cast's reason word (`combat::receive_casts`) as a check, when it is one a honest
/// client never produces ("mana", "stunned", "riding" are ordinary refusals).
pub fn note_cast(who: &str, why: &str, spell: &str) {
    let check = match why {
        "rate" => Check::CastRate,
        "not available" | "not learned" | "not in your spell sets" => Check::CastLocked,
        "cooldown" => Check::CastCooldown,
        "bad aim" => Check::CastAim,
        _ => return,
    };
    note(who, check, spell);
}

/// A refused trade's reason (`inventory::handle_buy` / `handle_sell`) as a check.
pub fn note_trade(who: &str, why: &str, item: &str) {
    let check = match why {
        "too far away" => Check::TradeFar,
        "too many" => Check::TradeQty,
        "not enough money" => Check::TradeMoney,
        _ => return,
    };
    note(who, check, item);
}

/// Picks per real hour per player (the `harvest_rate` check): (player, hour) -> picks.
static PICKS: Mutex<BTreeMap<String, VecDeque<(i64, u32)>>> = Mutex::new(BTreeMap::new());

/// Economy Stage E (§9 bots): one gathering pick by `who` at Unix `unix`. Counts the check (once per
/// hour) when every one of the last `cheats.harvest_rate_hours` whole hours had more than
/// `cheats.harvest_rate_per_h` picks and this hour has too. `true` when it counted.
pub fn note_harvest(who: &str, unix: i64) -> bool {
    let hour = unix.div_euclid(3600);
    let need = HARVEST_RATE_HOURS.get().max(1) as i64;
    let per_h = HARVEST_RATE_PER_H.get();
    let mut m = PICKS.lock().unwrap_or_else(|e| e.into_inner());
    let q = m.entry(who.to_owned()).or_default();
    match q.back_mut() {
        Some((h, n)) if *h == hour => *n += 1,
        _ => q.push_back((hour, 1)),
    }
    while q.front().is_some_and(|(h, _)| *h < hour - need) {
        q.pop_front();
    }
    let (_, now_n) = *q.back().expect("just pushed");
    // Fire once, on the pick that takes this hour over the line.
    if now_n != per_h + 1 {
        return false;
    }
    let sustained = (1..need).all(|k| q.iter().any(|(h, n)| *h == hour - k && *n > per_h));
    if !sustained {
        return false;
    }
    drop(m);
    note(who, Check::HarvestRate, &format!("> {per_h} picks an hour for {need} h"))
}

/// Commission deliveries per player in the current minute: (minute, count).
static DELIVERIES: Mutex<BTreeMap<String, (i64, u32)>> = Mutex::new(BTreeMap::new());

/// Economy Stage E: one commission delivery request by `who`; `true` if it is over the rate (counted).
pub fn note_delivery(who: &str, unix: i64) -> bool {
    let minute = unix.div_euclid(60);
    let mut m = DELIVERIES.lock().unwrap_or_else(|e| e.into_inner());
    let e = m.entry(who.to_owned()).or_insert((minute, 0));
    if e.0 != minute {
        *e = (minute, 0);
    }
    e.1 += 1;
    let over = e.1 > COMMISSION_RATE_PER_MIN.get();
    drop(m);
    if over {
        note(who, Check::CommissionRate, "");
    }
    over
}

/// Events of one offender/check pair so far.
#[cfg(test)]
pub fn events(who: &str, check: Check) -> u64 {
    ledger().by.get(&(who.to_owned(), check)).map_or(0, |o| o.events)
}

/// Counts so far (events in all, offender/check pairs), for `/status`.
pub fn totals() -> (u64, usize) {
    let l = ledger();
    (l.totals.iter().sum(), l.by.len())
}

/// The `/cheats` table.
pub fn summary() -> String {
    let l = ledger();
    let mut out = String::new();
    let total: u64 = l.totals.iter().sum();
    if total == 0 {
        out.push_str("cheats: nothing noted");
        if !enabled(Check::Speed) && !enabled(Check::MsgFlood) {
            out.push_str(" (OPENHL_CHEATS=0?)");
        }
        return out;
    }
    out.push_str(&format!("cheats: {total} event(s), {} offender/check pair(s), {} kicked for flooding\n", l.by.len(), l.kicked));
    out.push_str(&format!("  {:<16} {:>8} {:>9}  worst offender\n", "check", "events", "offenders"));
    for c in Check::ALL {
        let n = l.totals[c.index()];
        if n == 0 {
            continue;
        }
        let mut worst: Option<(&String, &Offender)> = None;
        let offenders = l.by.iter().filter(|((_, ck), _)| *ck == c).count();
        for ((who, ck), o) in &l.by {
            if *ck == c && worst.is_none_or(|w| o.events > w.1.events) {
                worst = Some((who, o));
            }
        }
        let w = worst.map_or(String::new(), |(who, o)| format!("{who} x{}{}", o.events, if o.last_detail.is_empty() { String::new() } else { format!(" ({})", o.last_detail) }));
        out.push_str(&format!("  {:<16} {:>8} {:>9}  {w}\n", c.name(), n, offenders));
    }
    out.trim_end().to_owned()
}

/// Forgets every count (tests, `/cheats reset`).
pub fn reset() {
    *ledger() = Ledger::default();
}

pub struct CheatsPlugin;

impl Plugin for CheatsPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, (monitor_speed, monitor_flood));
    }
}

/// Last sample of a body for the speed monitor.
struct Sample {
    pos: Vec3,
    at: f32,
    world: PlayerWorld,
    /// Real time of the last hold / transit / world change seen (grace).
    held_at: f32,
}

/// The cap (m/s) a body in this state may move at between samples, before the slack.
pub fn speed_cap(flying: bool, knocked: bool) -> f32 {
    if flying {
        return shared::flight::MAX_FLIGHT_SPEED;
    }
    let ground = shared::net::MAX_GROUND_SPEED.max(if knocked { shared::combat::KNOCK_MAX_SPEED.get() } else { 0.0 });
    // Falling adds the vertical cap; samples are 3D distances.
    (ground * ground + shared::net::MAX_FALL_SPEED * shared::net::MAX_FALL_SPEED).sqrt()
}

/// True when `moved` metres in `dt` seconds exceeds `cap` with the slack and a 1 m sampling allowance.
pub fn too_fast(moved: f32, dt: f32, cap: f32, slack: f32) -> bool {
    dt > 0.05 && moved > cap * slack * dt + 1.0
}

/// 4 Hz: every placed body's travel since the last sample against its mode's cap; non-finite inputs.
fn monitor_speed(
    time: Res<Time<Real>>,
    timeline: Option<Res<lightyear::prelude::LocalTimeline>>,
    mut next: Local<f32>,
    mut last: Local<HashMap<Entity, Sample>>,
    players: Query<(Entity, &PlayerName, &ServerPlayer, &Position, &PlayerWorld, &ActionState<PlayerInput>, Option<&Flight>, Option<&shared::combat::CombatState>, Has<Transit>, Has<crate::TpHold>, Has<crate::floo::FlooHold>)>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.25;
    let tick = timeline.map_or(0, |t| t.tick().0);
    let slack = SPEED_SLACK.get();
    for (e, name, sp, pos, world, input, flight, st, transit, tp, floo) in &players {
        // The raw input as received (`shared::net::apply_net_input` zeroes non-finite values before use).
        if enabled(Check::Input) && shared::net::sanitise_input(&mut input.0.clone()) {
            note(&name.0, Check::Input, "non-finite yaw/pitch/move");
        }
        let held = transit || tp || floo || !sp.placed;
        let s = last.entry(e).or_insert(Sample { pos: pos.0, at: now, world: world.clone(), held_at: now });
        if held || s.world != *world {
            s.held_at = now;
        }
        let (dt, moved) = (now - s.at, pos.0.distance(s.pos));
        if enabled(Check::Speed) && now - s.held_at > SPEED_GRACE_S {
            let cap = speed_cap(flight.is_some_and(|f| f.flying()), st.is_some_and(|st| st.knocked_back(tick)));
            if too_fast(moved, dt, cap, slack) {
                note(&name.0, Check::Speed, &format!("{:.1} m in {dt:.2} s ({:.0} m/s, cap {cap:.0})", moved, moved / dt));
            }
        }
        s.pos = pos.0;
        s.at = now;
        s.world = world.clone();
    }
    if last.len() > players.iter().len() + 64 {
        last.retain(|e, _| players.contains(*e));
    }
}

/// Per link: seconds over the packet threshold so far and the packets_in at the last second.
#[derive(Default)]
struct FloodState {
    packets: u64,
    over: u8,
}

/// What one 1 s sample of a link means: (packets this second, note it now, kick it now).
fn flood_step(s: &mut FloodState, packets_in: u64, cap: u64) -> (u64, bool, bool) {
    let first = s.packets == 0 && s.over == 0;
    let delta = packets_in.saturating_sub(s.packets);
    s.packets = packets_in;
    if first || delta <= cap {
        s.over = 0;
        return (delta, false, false);
    }
    s.over = s.over.saturating_add(1);
    let note = s.over == FLOOD_NOTE_SECS || (s.over > FLOOD_NOTE_SECS && s.over.is_multiple_of(60));
    (delta, note, s.over >= FLOOD_KICK_SECS)
}

/// 1 Hz: inbound packets per link against `cheats.flood_pkt_s`; a persistent flood is kicked.
fn monitor_flood(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut state: Local<HashMap<Entity, FloodState>>,
    mut links: Query<(Entity, &LinkTraffic, &mut ClientInfo, &mut MessageSender<ServerNotice>), With<ClientOf>>,
) {
    let now = time.elapsed_secs();
    if now < *next || !enabled(Check::MsgFlood) {
        return;
    }
    *next = now + 1.0;
    let cap = FLOOD_PKT_S.get() as u64;
    for (link, traffic, mut info, mut tx) in &mut links {
        let s = state.entry(link).or_default();
        let (delta, noted, kick) = flood_step(s, traffic.packets_in, cap);
        if !noted && !kick {
            continue;
        }
        let who = info.name.clone().unwrap_or_else(|| format!("link {link:?}"));
        if noted {
            note(&who, Check::MsgFlood, &format!("{delta} pkt/s for {} s", s.over));
        }
        if kick && FLOOD_KICK.get() && info.kick_at.is_none() {
            warn!("cheats: kicking {who} ({delta} pkt/s for {} s)", s.over);
            tx.send::<ReliableChannel>(ServerNotice { text: "too many requests".into(), kicked: true });
            info.kick_at = Some(time.elapsed_secs() + 0.5);
            ledger().kicked += 1;
        }
    }
    if state.len() > links.iter().len() + 64 {
        state.retain(|e, _| links.contains(*e));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ledger logs the first event of an offender/check pair and every 100th, and counts all.
    #[test]
    fn ledger_logs_once_per_offender_and_counts() {
        // The ledger is process-wide and other tests' handlers note into it too: unique names.
        let (ada, bob) = ("LedgerTestAda", "LedgerTestBob");
        assert!(note(ada, Check::TradeFar, "Potion"));
        assert!(!note(ada, Check::TradeFar, "Potion"));
        assert!(note(bob, Check::TradeFar, ""));
        assert!(note(ada, Check::CastRate, "Stupefy"), "another check logs again");
        for _ in 0..97 {
            assert!(!note(ada, Check::TradeFar, ""));
        }
        assert!(note(ada, Check::TradeFar, "100th"), "every 100th");
        assert_eq!((events(ada, Check::TradeFar), events(bob, Check::TradeFar), events(ada, Check::CastRate)), (100, 1, 1));
        let s = summary();
        assert!(s.contains("trade_far") && s.contains("LedgerTestAda x100") && s.contains("cast_rate"), "{s}");
        note_cast(ada, "mana", "Stupefy");
        note_trade(ada, "closed", "x");
        assert_eq!((events(ada, Check::CastCooldown), events(ada, Check::TradeQty)), (0, 0), "ordinary refusals are not cheats");
        note_cast(ada, "cooldown", "Stupefy");
        note_trade(ada, "too many", "Potion");
        assert_eq!((events(ada, Check::CastCooldown), events(ada, Check::TradeQty)), (1, 1));
        assert!(totals().0 >= 104);
    }

    /// The speed rule: a sprint, a dodge and a fall pass; a 50 m hop in a quarter second doesn't;
    /// flying and knock-back raise the cap.
    #[test]
    fn speed_rule() {
        let cap = speed_cap(false, false);
        assert!(!too_fast(5.8 * 0.25, 0.25, cap, 1.3), "sprint");
        assert!(!too_fast(12.0 * 0.25 + 0.9, 0.25, cap, 1.3), "dodge + allowance");
        assert!(!too_fast(20.0 * 0.25, 0.25, cap, 1.3), "fall");
        assert!(too_fast(50.0, 0.25, cap, 1.3), "teleport");
        assert!(!too_fast(50.0, 0.01, cap, 1.3), "a stalled sample is not judged");
        assert!(speed_cap(true, false) > cap && speed_cap(false, true) >= cap);
    }

    /// A link over the cap is noted after 3 s and kicked after 10; a quiet second resets it; the
    /// first sample (a link's whole history) is never judged.
    #[test]
    fn flood_timing() {
        let mut s = FloodState::default();
        assert_eq!(flood_step(&mut s, 100_000, 300), (100_000, false, false), "first sample");
        let mut total = 100_000;
        let mut seen = vec![];
        for _ in 0..10 {
            total += 1000;
            let (_, n, k) = flood_step(&mut s, total, 300);
            seen.push((n, k));
        }
        assert_eq!(seen.iter().position(|x| x.0), Some(2), "noted at 3 s");
        assert_eq!(seen.iter().position(|x| x.1), Some(9), "kicked at 10 s");
        total += 70;
        assert_eq!(flood_step(&mut s, total, 300), (70, false, false));
        assert_eq!(s.over, 0, "a normal second resets");
    }

    /// Both monitors initialise and run in a World with a player body and a link.
    #[test]
    fn monitors_initialise_in_world() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_systems(Update, (monitor_speed, monitor_flood));
        app.world_mut().spawn((
            PlayerName("Ada".into()),
            ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None },
            Position(Vec3::ZERO),
            PlayerWorld::Overland,
            ActionState::<PlayerInput>::default(),
        ));
        app.update();
        app.update();
    }

    /// Economy Stage E (§9): `harvest_rate` counts only a sustained bot pace, once.
    #[test]
    fn harvest_rate_needs_two_hours_over_the_line() {
        let who = "harvest-bot-test";
        let per_h = HARVEST_RATE_PER_H.get();
        let h0 = 1_000 * 3600;
        // One busy hour alone: nothing.
        for i in 0..=per_h + 5 {
            assert!(!note_harvest(who, h0 + i as i64));
        }
        assert_eq!(events(who, Check::HarvestRate), 0);
        // The next hour over the line too: counted once, on the pick that crosses it.
        let mut fired = 0;
        for i in 0..=per_h + 5 {
            fired += note_harvest(who, h0 + 3600 + i as i64) as u32;
        }
        assert_eq!((fired, events(who, Check::HarvestRate)), (1, 1));
        // A keen player at 100 an hour never trips it.
        for h in 0..4 {
            for i in 0..100 {
                note_harvest("keen-player-test", h0 + h * 3600 + i);
            }
        }
        assert_eq!(events("keen-player-test", Check::HarvestRate), 0);
        // Deliveries: the 11th in a minute is over the rate.
        let over: Vec<bool> = (0..COMMISSION_RATE_PER_MIN.get() + 1).map(|_| note_delivery("deliver-test", 600)).collect();
        assert_eq!(over.iter().filter(|o| **o).count(), 1);
        assert!(!note_delivery("deliver-test", 660), "a new minute");
    }
}
