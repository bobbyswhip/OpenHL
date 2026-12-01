//! Lore-loop §8 (docs/design/lore-loop.md): **the Term's Tale**. Server only; no wire change. The finale (its
//! boss, the Feast, the title and cape) is not built: act 4 only reports the term's outcome.
//!
//! - **One tale a term** ([`tale_for`]): the term's house project ([`crate::school::house::project_for`])
//!   names it through [`TALES`]: Ranrok's loyalists, Rookwood's dark wizards or the Dragon Pox. A project
//!   the list doesn't name tells tale `term % 3`.
//! - **Four acts** ([`act_of`]): the term's four quarters (weeks of a 28-day term): rumours, incidents, the
//!   Ministry's crackdown and the reckoning. Each act gives the tale's incursions [`ACT_SHARE`] of the
//!   incursions' slots in the happening rotation and its day-long market event [`MARKET_SHARE`] of the daily
//!   roll ([`rotation_weights`], [`market_weights`]). Reweighted, never removed: every happening and event keeps
//!   at least one slot, and the incursions' total share stays the same, so the raids a day are unchanged.
//!   Act 3 holds the smuggler's heat at [`CRACKDOWN_HEAT`], kept strictly below his `lie_low_at`.
//! - **Threat** ([`Record::apply`]): +[`RISE`] for a raid (an incursion or a poacher raid) that ends uncleared
//!   while anyone is online; −[`FALL`] ÷ the server's size for one cleared; −1 for every [`PROJECT_GOODS`] ×
//!   the size of house-project goods given (every house). The size ([`scale`]) is yesterday's active
//!   player-hours ÷ [`THREAT_HOURS`] (as `economy.commission_board_hours` sizes the board), so a small server's
//!   clears and gifts count for more. It pays nothing. Held at the reckoning below [`HOLD_BELOW`].
//! - **The paper**: one line an issue ([`Tale::prophet_line`]); "What next?" says the act with a happening.
//! - **Store**: `world_state` `tale:<term>` (JSON [`Record`]), school-wide (not a `realm::local_key`), changed
//!   under the key's lock (`Repo::update_world_state`): each realm adds its own raids, and the project goods
//!   (shared by every realm) are counted once against the record's `goods_seen`.
//!
//! Escape: `OPENHL_TALE=0` (no tale: the plain rotation and roll, no floor, no Threat, no lines). Properties:
//! `tale.*`. Console: `/tale` (state), `/tale advance [days]` (moves the tale's own clock: tests; a moved
//! clock keeps its Threat in memory and never writes the store), `/tale reset`.

#![allow(clippy::type_complexity, clippy::too_many_arguments)]

use std::sync::{
    Mutex,
    atomic::{AtomicI64, Ordering},
    mpsc,
};

use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use serde::{Deserialize, Serialize};
use shared::{
    net::ReliableChannel,
    quests::{NoticeKind, QuestNotice, Txt},
    school::{TERM_S, term_of},
};

use crate::{
    ServerPlayer,
    quests::happenings::{Happenings, Kind, MarketEvent, MarketEvents},
    store::{Store, now},
};

pub mod tuning {
    shared::tunables! {
        prefix = "tale";
        /// Which tale each house project's term tells, `project id:tale id` separated by `,` (tales: ranrok,
        /// rookwood, dragon_pox). A project not named tells tale term % 3.
        #[prop()]
        pub static TALES: String = "greenhouses:rookwood,hospital:dragon_pox,potions:rookwood,loom:ranrok".to_owned();
        /// Acts 1-4: the share of the incursions' slots in the happening rotation the tale's own incursions
        /// take, separated by `,`. Never below their even share.
        #[prop()]
        pub static ACT_SHARE: String = "0.4,0.6,0.5,0.6".to_owned();
        /// Acts 1-4: the share of the daily market roll the tale's own day-long event takes (never below an
        /// even third), separated by `,`. Tuned on `economy::sim_fun2` (the gold gate).
        #[prop()]
        pub static MARKET_SHARE: String = "0.5,0.5,0.5,0.5".to_owned();
        /// Act 3 (the Ministry's crackdown): the smuggler's heat is at least this, kept below his `lie_low_at`.
        #[prop(min = 0.0)]
        pub static CRACKDOWN_HEAT: u32 = 2;
        /// The Threat a term's tale starts at (0-100).
        #[prop(min = 0.0, max = 100.0)]
        pub static THREAT_START: f32 = 40.0;
        /// The reckoning: the term is held while the Threat is below this.
        #[prop(min = 0.0, max = 100.0)]
        pub static HOLD_BELOW: f32 = 50.0;
        /// Threat a raid or incursion adds when it ends uncleared while anyone is online.
        #[prop(min = 0.0)]
        pub static RISE: f32 = 0.5;
        /// Threat a cleared raid or incursion takes off, ÷ the server's size (`tale.threat_hours`).
        #[prop(min = 0.0)]
        pub static FALL: f32 = 1.0;
        /// House-project goods (every house together) that take a point of Threat off, × the server's size.
        #[prop(min = 1.0)]
        pub static PROJECT_GOODS: f32 = 25.0;
        /// The active player-hours a day that are a server of size 1 (yesterday's, as the commission board).
        #[prop(unit = "h", min = 1.0)]
        pub static THREAT_HOURS: f32 = 120.0;
        /// The smallest the server's size is taken to be (after a quiet day a clear counts at most 1 ÷ this).
        #[prop(min = 0.01)]
        pub static MIN_SCALE: f32 = 0.25;
        /// The largest the server's size is taken to be.
        #[prop(min = 0.01)]
        pub static MAX_SCALE: f32 = 8.0;
    }
}
pub use tuning::*;

pub const WS_PREFIX: &str = "tale:";
pub const MAX_THREAT: f32 = 100.0;
/// A happening's base weight (every kind in the plain rotation).
const BASE: u32 = 5;
/// Seconds between writes of the realm's Threat changes.
const FLUSH_S: f32 = 10.0;

/// `OPENHL_TALE=0`: no tale.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_TALE"))
}

pub fn key(term: i64) -> String {
    format!("{WS_PREFIX}{term}")
}

// ---------------------------------------------------------------------------
// The tales and their acts (pure)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TaleId {
    Ranrok,
    Rookwood,
    DragonPox,
}

impl TaleId {
    pub const ALL: [TaleId; 3] = [TaleId::Ranrok, TaleId::Rookwood, TaleId::DragonPox];

    pub fn id(self) -> &'static str {
        match self {
            TaleId::Ranrok => "ranrok",
            TaleId::Rookwood => "rookwood",
            TaleId::DragonPox => "dragon_pox",
        }
    }
    pub fn from_id(s: &str) -> Option<TaleId> {
        TaleId::ALL.into_iter().find(|t| t.id() == s.trim())
    }
    pub fn title(self) -> &'static str {
        match self {
            TaleId::Ranrok => "Ranrok's loyalists",
            TaleId::Rookwood => "Rookwood's dark wizards",
            TaleId::DragonPox => "the Dragon Pox",
        }
    }
    /// The incursions the tale weights up (happening ids).
    pub fn raids(self) -> &'static [&'static str] {
        match self {
            TaleId::Ranrok => &["incursion_goblin"],
            TaleId::Rookwood => &["incursion_ashwinder", "incursion_poacher"],
            // Its order is J. Pippin's Wiggenweld (`quests.happening_orders`).
            TaleId::DragonPox => &["incursion_ashwinder"],
        }
    }
    /// The day-long market event it weights up.
    pub fn event(self) -> Option<MarketEvent> {
        match self {
            TaleId::Ranrok => Some(MarketEvent::GoblinUnrest),
            TaleId::DragonPox => Some(MarketEvent::DragonPox),
            TaleId::Rookwood => None,
        }
    }
}

/// The tale `term` tells: its house project's, by [`TALES`].
pub fn tale_for(term: i64) -> TaleId {
    let project = crate::school::house::project_for(term).map(|p| p.id);
    let named = project.and_then(|p| TALES.get().split(',').filter_map(|e| e.split_once(':')).find(|(k, _)| k.trim() == p).and_then(|(_, t)| TaleId::from_id(t)));
    named.unwrap_or(TaleId::ALL[term.rem_euclid(3) as usize])
}

/// The act (1-4) a moment falls in: the quarter of its term.
pub fn act_of(unix: i64) -> u8 {
    let len = TERM_S.get().max(4);
    let start = term_of(unix) * len - 3 * 86_400;
    ((unix - start) * 4 / len + 1).clamp(1, 4) as u8
}

pub fn act_name(act: u8) -> &'static str {
    match act {
        1 => "Rumours",
        2 => "Incidents",
        3 => "The Ministry's crackdown",
        _ => "The reckoning",
    }
}

/// The `act`'th of a `,`-list of shares (0 if missing).
fn share_of(list: &str, act: u8) -> f32 {
    list.split(',').nth(act.clamp(1, 4) as usize - 1).and_then(|s| s.trim().parse::<f32>().ok()).unwrap_or(0.0).clamp(0.0, 1.0)
}

/// `total` over `n` (the first ones take the remainder), each at least `min`.
fn spread(total: u32, n: usize, min: u32) -> Vec<u32> {
    if n == 0 {
        return vec![];
    }
    (0..n).map(|i| (total / n as u32 + u32::from((i as u32) < total % n as u32)).max(min)).collect()
}

/// The rotation's weights for `tale`'s `act` (happening id, weight): the tale's incursions take `act`'s share
/// of the incursions' slots, the other incursions the rest (each at least 1), every other happening its base
/// weight. The incursions' total is the plain rotation's, so they come as often as before.
pub fn rotation_weights(tale: TaleId, act: u8, rot: &[Kind]) -> Vec<(String, u32)> {
    rotation_weights_in(tale, act, rot, &ACT_SHARE.get())
}

/// [`rotation_weights`] with the shares given (`tale.act_share`'s format; the sims' sweeps).
pub fn rotation_weights_in(tale: TaleId, act: u8, rot: &[Kind], shares: &str) -> Vec<(String, u32)> {
    let inc: Vec<String> = rot.iter().filter(|k| matches!(k, Kind::Incursion { .. })).map(Kind::id).collect();
    let mine: Vec<&String> = inc.iter().filter(|i| tale.raids().contains(&i.as_str())).collect();
    let others: Vec<&String> = inc.iter().filter(|i| !tale.raids().contains(&i.as_str())).collect();
    let mut w: Vec<(String, u32)> = rot.iter().map(|k| (k.id(), BASE)).collect();
    if mine.is_empty() || others.is_empty() {
        return w;
    }
    let group = BASE * inc.len() as u32;
    let share = share_of(shares, act).max(mine.len() as f32 / inc.len() as f32);
    let ours = ((group as f32 * share).round() as u32).clamp(mine.len() as u32, group - others.len() as u32);
    for (ids, total) in [(&mine, ours), (&others, group - ours)] {
        for (id, n) in ids.iter().zip(spread(total, ids.len(), 1)) {
            if let Some(x) = w.iter_mut().find(|x| x.0 == **id) {
                x.1 = n;
            }
        }
    }
    w
}

/// The daily roll's weights ([`MarketEvent::DAILY`] order) for `tale`'s `act`: its event takes `act`'s share
/// (never below an even third), the others the rest, each at least 1.
pub fn market_weights(tale: TaleId, act: u8) -> [u32; 3] {
    market_weights_in(tale, act, &MARKET_SHARE.get())
}

/// [`market_weights`] with the shares given (`tale.market_share`'s format; the sims' sweeps).
pub fn market_weights_in(tale: TaleId, act: u8, shares: &str) -> [u32; 3] {
    const GROUP: u32 = 12;
    let Some(ev) = tale.event() else { return [1; 3] };
    let Some(i) = MarketEvent::DAILY.iter().position(|d| d.0 == ev) else { return [1; 3] };
    let ours = ((GROUP as f32 * share_of(shares, act).max(1.0 / 3.0)).round() as u32).clamp(GROUP / 3, GROUP - 2);
    let mut rest = spread(GROUP - ours, 2, 1).into_iter();
    let mut w = [0; 3];
    for (j, x) in w.iter_mut().enumerate() {
        *x = if j == i { ours } else { rest.next().unwrap_or(1) };
    }
    w
}

/// Act 3's heat floor (0 in the other acts), strictly below `lie_low_at`.
pub fn crackdown_floor(act: u8, lie_low_at: u32) -> u32 {
    if act == 3 { crate::contraband::floor_under_lie_low(CRACKDOWN_HEAT.get(), lie_low_at) } else { 0 }
}

/// The server's size: yesterday's active player-hours ÷ [`THREAT_HOURS`], within [`MIN_SCALE`]-[`MAX_SCALE`].
pub fn scale(yesterday_s: i64) -> f32 {
    let (lo, hi) = (MIN_SCALE.get(), MAX_SCALE.get().max(MIN_SCALE.get()));
    (yesterday_s.max(0) as f32 / 3600.0 / THREAT_HOURS.get().max(1.0)).clamp(lo, hi)
}

// ---------------------------------------------------------------------------
// Threat (pure)
// ---------------------------------------------------------------------------

/// One term's tale (`world_state` JSON).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Record {
    pub tale: String,
    pub threat: f32,
    /// Project goods (every house) already counted.
    #[serde(default)]
    pub goods_seen: u64,
    #[serde(default)]
    pub cleared: u32,
    #[serde(default)]
    pub uncleared: u32,
    /// The reckoning, once the term is over: held (`true`) or lost.
    #[serde(default)]
    pub held: Option<bool>,
}

impl Record {
    pub fn new(tale: TaleId, goods: u64) -> Record {
        Record { tale: tale.id().into(), threat: THREAT_START.get().clamp(0.0, MAX_THREAT), goods_seen: goods, cleared: 0, uncleared: 0, held: None }
    }

    /// Adds a realm's changes.
    pub fn apply(&mut self, d: &Delta) {
        let size = d.scale.max(0.01);
        self.threat += d.uncleared as f32 * RISE.get() - d.cleared as f32 * FALL.get() / size;
        if let Some(t) = d.goods
            && t > self.goods_seen
        {
            self.threat -= (t - self.goods_seen) as f32 / (PROJECT_GOODS.get().max(1.0) * size);
            self.goods_seen = t;
        }
        self.cleared += d.cleared;
        self.uncleared += d.uncleared;
        self.threat = self.threat.clamp(0.0, MAX_THREAT);
    }

    pub fn holding(&self) -> bool {
        self.threat < HOLD_BELOW.get()
    }
}

/// A realm's changes since its last write.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Delta {
    pub cleared: u32,
    pub uncleared: u32,
    /// The project goods given this term (every house), if seen.
    pub goods: Option<u64>,
    /// [`scale`] when they happened.
    pub scale: f32,
}

impl Delta {
    pub fn is_empty(&self) -> bool {
        self.cleared == 0 && self.uncleared == 0 && self.goods.is_none()
    }
}

/// The stored record after `d` (created for `tale` if absent: goods given before the tale began don't count).
pub fn apply_json(stored: Option<&str>, tale: TaleId, d: &Delta) -> Option<String> {
    let mut r = stored.and_then(|v| serde_json::from_str::<Record>(v).ok()).unwrap_or_else(|| Record::new(tale, d.goods.unwrap_or(0)));
    let before = r.clone();
    r.apply(d);
    (r != before || stored.is_none()).then(|| serde_json::to_string(&r).unwrap_or_default())
}

/// The term's reckoning, stored once.
pub fn settle_json(stored: Option<&str>) -> Option<String> {
    let mut r: Record = serde_json::from_str(stored?).ok()?;
    if r.held.is_some() {
        return None;
    }
    r.held = Some(r.holding());
    serde_json::to_string(&r).ok()
}

/// The paper's line for `act` of `tale` at `threat`.
pub fn line(tale: TaleId, act: u8, threat: f32, held: bool) -> String {
    let t = threat.round() as i32;
    match (tale, act) {
        (TaleId::Ranrok, 1) => format!("Rumours from the hills: Ranrok's loyalists are gathering again. Threat {t}."),
        (TaleId::Ranrok, 2) => format!("Goblin raiders struck on the roads this week. Threat {t}."),
        (TaleId::Rookwood, 1) => format!("Rumours in Hogsmeade: Rookwood's dark wizards are recruiting. Threat {t}."),
        (TaleId::Rookwood, 2) => format!("Ashwinders and poachers were busy in the Highlands this week. Threat {t}."),
        (TaleId::DragonPox, 1) => format!("Rumours of Dragon Pox in Hogsmeade. Threat {t}."),
        (TaleId::DragonPox, 2) => format!("New cases of Dragon Pox this week, and the Hospital Wing is short of Wiggenweld. Threat {t}."),
        (_, 3) => format!("The Ministry is cracking down: Aurors watch the roads and the Hog's Head alley. Threat {t}."),
        (_, _) if held => format!("The term's reckoning: the school is holding against {}. Threat {t}.", tale.title()),
        (TaleId::DragonPox, _) => format!("The term's reckoning: the Dragon Pox has the upper hand. Threat {t}."),
        (_, _) => format!("The term's reckoning: {} have the upper hand. Threat {t}.", tale.title()),
    }
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

// ---------------------------------------------------------------------------
// The realm's tale
// ---------------------------------------------------------------------------

/// The tale's own clock offset (console `/tale advance`; 0 on a live server).
static OFFSET_S: AtomicI64 = AtomicI64::new(0);
static CONSOLE: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn push_console(line: String) {
    CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).push(line);
}

/// The tale's now (Unix s).
pub fn tale_now() -> i64 {
    now() + OFFSET_S.load(Ordering::Relaxed)
}

type Rx = Mutex<mpsc::Receiver<anyhow::Result<Option<String>>>>;

#[derive(Resource, Default)]
pub struct Tale {
    pub term: i64,
    pub act: u8,
    pub tale: Option<TaleId>,
    /// The stored record as last read or written (memory only without a store or with a moved clock).
    pub record: Option<Record>,
    /// This realm's changes not yet written.
    pub pending: Delta,
    loading: Option<Rx>,
    /// The stored record was read (it may not exist yet).
    loaded: bool,
    writing: Option<Rx>,
    next_flush: f32,
    next: f32,
    /// The happening being watched: (its end time's bits, a raid, cleared).
    watching: Option<(u32, bool, bool)>,
    goods_last: Option<u64>,
    told: Option<(i64, u8)>,
    /// Raids this realm saw cleared / uncleared since start (logs, tests).
    pub cleared: u32,
    pub uncleared: u32,
    /// Weights in force (logs).
    pub weights: Vec<(String, u32)>,
    pub market: [u32; 3],
    pub floor: u32,
    off: bool,
    /// Tests: leave the process-wide heat floor alone (other tests read the heat).
    #[cfg(test)]
    pub keep_heat: bool,
}

impl Tale {
    /// The record with this realm's unwritten changes.
    pub fn view(&self) -> Option<Record> {
        let mut r = self.record.clone().or_else(|| self.tale.map(|t| Record::new(t, self.goods_last.unwrap_or(0))))?;
        r.apply(&self.pending);
        Some(r)
    }
    pub fn threat(&self) -> Option<f32> {
        self.view().map(|r| r.threat)
    }
    /// The Daily Prophet's line for the act in force.
    pub fn prophet_line(&self) -> Option<String> {
        let (tale, r) = (self.tale?, self.view()?);
        (enabled() && self.act > 0).then(|| line(tale, self.act, r.threat, r.holding()))
    }
    /// "What next?": the act, said with a happening.
    pub fn guide_line(&self) -> Option<String> {
        let tale = self.tale?;
        (enabled() && self.act > 0).then(|| format!("{}, week {}: {}. Threat {}", capital(tale.title()), self.act, act_name(self.act), self.threat().unwrap_or(0.0).round() as i32))
    }
}

fn poll(rx: &mut Option<Rx>) -> Option<anyhow::Result<Option<String>>> {
    let got = rx.as_ref()?.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected));
    match got {
        Err(mpsc::TryRecvError::Empty) => None,
        Ok(v) => {
            *rx = None;
            Some(v)
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            *rx = None;
            Some(Err(anyhow::anyhow!("store thread gone")))
        }
    }
}

/// Console: `/tale`, `/tale advance [days]`, `/tale reset`.
pub fn console(mut tl: ResMut<Tale>) {
    for line in std::mem::take(&mut *CONSOLE.lock().unwrap_or_else(|e| e.into_inner())) {
        let w: Vec<&str> = line.split_whitespace().collect();
        match w.get(1).copied() {
            Some("advance") => {
                let days: f64 = w.get(2).and_then(|d| d.parse().ok()).unwrap_or(7.0);
                OFFSET_S.fetch_add((days * 86_400.0) as i64, Ordering::Relaxed);
                tl.next = 0.0;
                println!("/tale: the tale's clock moved {days} day(s) (offset {} s; memory only)", OFFSET_S.load(Ordering::Relaxed));
            }
            Some("reset") => {
                OFFSET_S.store(0, Ordering::Relaxed);
                tl.next = 0.0;
                println!("/tale: the tale's clock follows the real one");
            }
            _ => {
                let r = tl.view();
                println!(
                    "/tale: {} | term {} act {} ({}) | Threat {} (held below {}) | record {:?} | pending {:?} | this realm: {} cleared, {} uncleared | weights {:?} | market {:?} | heat floor {}",
                    if enabled() { "on" } else { "off (OPENHL_TALE=0)" },
                    tl.term,
                    tl.act,
                    act_name(tl.act),
                    r.as_ref().map_or("-".into(), |r| format!("{:.1}", r.threat)),
                    HOLD_BELOW.get(),
                    tl.record,
                    tl.pending,
                    tl.cleared,
                    tl.uncleared,
                    tl.weights,
                    tl.market,
                    tl.floor
                );
                println!("usage: /tale [advance [days] | reset]");
            }
        }
    }
}

/// The tale: its term and act, the weights and floor they set, the Threat's changes and their writes.
pub fn tick(
    time: Res<Time<Real>>,
    store: Option<Res<Store>>,
    mut tl: ResMut<Tale>,
    mut happenings: Option<ResMut<Happenings>>,
    mut events: Option<ResMut<MarketEvents>>,
    projects: Option<Res<crate::school::house::Projects>>,
    board: Option<Res<crate::quests::commissions::Board>>,
    refresh: Option<Res<crate::realm_sync::Refresh>>,
    players: Query<&ServerPlayer>,
    mut links: Query<&mut MessageSender<QuestNotice>, With<ClientOf>>,
    mut seen: Local<u64>,
) {
    if !enabled() {
        if !tl.off {
            tl.off = true;
            info!("tale: off (OPENHL_TALE=0)");
        }
        return;
    }
    let t = time.elapsed_secs();
    let moved = OFFSET_S.load(Ordering::Relaxed) != 0;
    let store = store.as_deref().filter(|_| !moved);
    // Finished reads and writes.
    if let Some(got) = poll(&mut tl.loading) {
        match got {
            Ok(v) => {
                tl.record = v.as_deref().and_then(|v| serde_json::from_str(v).ok());
                tl.loaded = true;
            }
            Err(e) => error!("tale: the record didn't load ({e:#}); retrying"),
        }
    }
    if let Some(got) = poll(&mut tl.writing) {
        match got {
            Ok(v) => {
                let before = tl.record.as_ref().map(|r| r.threat);
                tl.record = v.as_deref().and_then(|v| serde_json::from_str(v).ok());
                if let Some(r) = tl.record.as_ref().filter(|r| before != Some(r.threat)) {
                    info!("tale: Threat {:.1} (term {}: {} cleared, {} uncleared, {} goods counted)", r.threat, tl.term, r.cleared, r.uncleared, r.goods_seen);
                }
            }
            Err(e) => error!("tale: Threat changes not stored ({e:#}); kept for the next write"),
        }
    }
    // Every raid's end, as it happens.
    let online = players.iter().count();
    if let Some(h) = happenings.as_deref() {
        let cur = h.current.as_ref().map(|r| (r.ends_at.to_bits(), r.kind.is_raid(), r.paid));
        match (tl.watching, cur) {
            (Some(w), Some(c)) if w.0 == c.0 => {
                if c.1 && c.2 && !w.2 {
                    tl.pending.cleared += 1;
                    tl.cleared += 1;
                    info!("tale: a raid was cleared (Threat falls)");
                }
                tl.watching = Some(c);
            }
            (Some(w), _) => {
                if w.1 && !w.2 && online > 0 {
                    tl.pending.uncleared += 1;
                    tl.uncleared += 1;
                    info!("tale: a raid ended uncleared with {online} online (Threat rises)");
                }
                tl.watching = cur;
            }
            (None, c) => tl.watching = c,
        }
    }
    if t < tl.next {
        return;
    }
    tl.next = t + 1.0;
    let unix = tale_now();
    let (term, act) = (term_of(unix), act_of(unix));
    // A new term: the old one's reckoning is stored, and the new tale starts.
    if tl.term != term {
        // (Only a term that is behind is over: `/tale reset` moving the clock back settles nothing.)
        if tl.term != 0 && term > tl.term {
            if let Some(r) = tl.view() {
                info!("tale: term {} is over: {} (Threat {:.1})", tl.term, if r.holding() { "held" } else { "lost" }, r.threat);
            }
            if let Some(store) = store {
                let k = key(tl.term);
                store.save("tale reckoning", move |r| r.update_world_state(&k, &mut settle_json, now()).map(|_| ()));
            }
        }
        let tale = tale_for(term);
        #[cfg(test)]
        let keep_heat = tl.keep_heat;
        *tl = Tale { term, tale: Some(tale), next: tl.next, told: tl.told, watching: tl.watching, ..default() };
        #[cfg(test)]
        {
            tl.keep_heat = keep_heat;
        }
        if store.is_none() {
            tl.record = Some(Record::new(tale, 0));
        }
    }
    let Some(tale) = tl.tale else { return };
    // The record: loaded once, and again when another realm changed the shared world state.
    let changed = refresh.as_deref().map(|r| r.generation(crate::store::realm::topic::WORLD)).is_some_and(|g| std::mem::replace(&mut *seen, g) != g);
    if let Some(store) = store
        && tl.loading.is_none()
        && tl.writing.is_none()
        && (!tl.loaded || changed)
    {
        let k = key(term);
        tl.loading = Some(Mutex::new(store.call(move |r| r.update_world_state(&k, &mut |_| None, now()))));
    }
    // The act's weights and floor.
    if let Some(h) = happenings.as_deref_mut() {
        let w = rotation_weights(tale, act, &Kind::rotation());
        if h.weights != w {
            h.weights = w.clone();
        }
        tl.weights = w;
    }
    let m = market_weights(tale, act);
    if let Some(e) = events.as_deref_mut()
        && e.weights != m
    {
        e.weights = m;
    }
    tl.market = m;
    let floor = crackdown_floor(act, crate::contraband::SMUGGLER.get().0.lie_low_at);
    #[cfg(test)]
    let keep = tl.keep_heat;
    #[cfg(not(test))]
    let keep = false;
    if !keep && (tl.floor != floor || crate::contraband::heat_floor() != floor) {
        crate::contraband::set_heat_floor(floor);
    }
    tl.floor = floor;
    // The project goods (every house), once this term's projects are loaded.
    if let Some(p) = projects.as_deref().filter(|p| p.loaded && p.term == term) {
        let total: u64 = p.houses.iter().map(|h| h.items.values().map(|&n| n as u64).sum::<u64>()).sum();
        if tl.goods_last != Some(total) {
            tl.goods_last = Some(total);
            tl.pending.goods = Some(total);
        }
    }
    // The act, told once (logged at start; told to everyone online when it turns).
    tl.act = act;
    if tl.told != Some((term, act)) {
        let first = tl.told.is_none();
        tl.told = Some((term, act));
        let threat = tl.threat().unwrap_or(THREAT_START.get());
        info!("tale: term {term} tells {} (act {act}: {}); Threat {threat:.1}; heat floor {floor}; weights {:?}; market {:?}", tale.title(), act_name(act), tl.weights, m);
        if !first && crate::worldloop::announce_enabled() {
            let text = line(tale, act, threat, threat < HOLD_BELOW.get());
            for sp in &players {
                if let Ok(mut tx) = links.get_mut(sp.link) {
                    tx.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Happening, header: Txt::en("The Term's Tale"), text: Txt::en(text.clone()), have: 0, need: 0, quest: None });
                }
            }
        }
    }
    // The realm's changes, written under the key's lock.
    if tl.pending.is_empty() || t < tl.next_flush || tl.writing.is_some() || tl.loading.is_some() || (store.is_some() && !tl.loaded) {
        return;
    }
    tl.next_flush = t + FLUSH_S;
    let mut d = std::mem::take(&mut tl.pending);
    d.scale = scale(board.as_deref().map_or(0, |b| b.yesterday_s));
    match store {
        Some(store) => {
            let k = key(term);
            tl.writing = Some(Mutex::new(store.call(move |r| r.update_world_state(&k, &mut |v| apply_json(v, tale, &d), now()))));
        }
        None => {
            let r = tl.record.get_or_insert_with(|| Record::new(tale, 0));
            r.apply(&d);
            info!("tale: Threat {:.1} (memory; {} cleared, {} uncleared)", r.threat, r.cleared, r.uncleared);
        }
    }
}

pub struct TalePlugin;

impl Plugin for TalePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Tale>().add_systems(Update, (console, tick).chain());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term_start(term: i64) -> i64 {
        term * TERM_S.get() - 3 * 86_400
    }

    #[test]
    fn four_acts_a_week_each() {
        let t0 = term_start(740);
        assert_eq!(term_of(t0), 740);
        let day = |d: f64| t0 + (d * 86_400.0) as i64;
        assert_eq!([act_of(day(0.0)), act_of(day(6.99)), act_of(day(7.0)), act_of(day(13.9)), act_of(day(14.0)), act_of(day(21.0)), act_of(day(27.99))], [1, 1, 2, 2, 3, 4, 4]);
        assert_eq!(act_of(day(28.0)), 1, "the next term starts again");
        assert_eq!(term_of(day(28.0)), 741);
        assert_eq!([act_name(1), act_name(2), act_name(3), act_name(4)], ["Rumours", "Incidents", "The Ministry's crackdown", "The reckoning"]);
    }

    #[test]
    fn the_tale_follows_the_project() {
        let projects = crate::school::house::parse_projects(&crate::school::house::PROJECTS.get());
        assert_eq!(projects.len(), 4);
        for term in 700..712 {
            let p = crate::school::house::project_for(term).unwrap().id;
            let want = match p.as_str() {
                "hospital" => TaleId::DragonPox,
                "loom" => TaleId::Ranrok,
                _ => TaleId::Rookwood,
            };
            assert_eq!(tale_for(term), want, "term {term} ({p})");
            assert_eq!(tale_for(term), tale_for(term), "deterministic");
            assert_ne!(tale_for(term), tale_for(term + 1), "no tale twice running");
        }
        assert!(TaleId::ALL.iter().all(|t| (700..704).any(|term| tale_for(term) == *t)), "every tale in a cycle of the projects");
        assert_eq!(TaleId::from_id("dragon_pox"), Some(TaleId::DragonPox));
    }

    /// Reweighted, never removed: every happening and market event keeps a slot in every act; the tale's
    /// raids come more often; the incursions' share (and so the raids a day) is unchanged.
    #[test]
    fn reweight_never_removes() {
        let rot = Kind::rotation();
        let plain = Kind::weighted(rot.clone(), &[]);
        assert_eq!(plain, rot, "no weights: the plain rotation");
        let inc_share = |r: &[Kind]| r.iter().filter(|k| matches!(k, Kind::Incursion { .. })).count() as f32 / r.len() as f32;
        for tale in TaleId::ALL {
            for act in 1..=4 {
                let w = rotation_weights(tale, act, &rot);
                assert_eq!(w.len(), rot.len());
                assert!(w.iter().all(|x| x.1 >= 1), "{tale:?} act {act}: {w:?}");
                let r = Kind::weighted(rot.clone(), &w);
                for k in &rot {
                    assert!(r.contains(k), "{tale:?} act {act}: {} removed", k.id());
                }
                assert!((inc_share(&r) - inc_share(&rot)).abs() < 1e-6, "{tale:?} act {act}: incursions {} vs {}", inc_share(&r), inc_share(&rot));
                let mine = |r: &[Kind]| r.iter().filter(|k| tale.raids().contains(&k.id().as_str())).count() as f32 / r.len() as f32;
                assert!(mine(&r) >= mine(&rot) - 1e-6, "{tale:?} act {act}: the tale's raids no rarer");
                let m = market_weights(tale, act);
                assert!(m.iter().all(|x| *x >= 1), "{tale:?} act {act}: {m:?}");
                // Every daily event still rolls on some day; whether a day rolls is unchanged.
                let days = 20_000..21_000;
                for (ev, _) in MarketEvent::DAILY {
                    assert!(days.clone().any(|d| MarketEvents::roll_weighted(d, 0.35, m).is_some_and(|x| x.0 == ev)), "{tale:?} act {act}: {ev:?} never rolls");
                }
                assert_eq!(days.clone().filter(|d| MarketEvents::roll_weighted(*d, 0.35, m).is_some()).count(), days.clone().filter(|d| MarketEvents::roll(*d, 0.35).is_some()).count());
            }
        }
        let w = rotation_weights(TaleId::Ranrok, 2, &rot);
        assert_eq!(w.iter().find(|x| x.0 == "incursion_goblin").unwrap().1, 12, "act 2: 0.6 of the incursions' 20");
        assert!(rotation_weights(TaleId::Ranrok, 2, &rot).iter().filter(|x| !x.0.starts_with("incursion_")).all(|x| x.1 == BASE));
        assert_eq!(market_weights(TaleId::DragonPox, 2), [6, 3, 3]);
        assert_eq!(market_weights_in(TaleId::DragonPox, 2, "0.6,0.6,0.6,0.6"), [7, 3, 2]);
        assert_eq!(market_weights_in(TaleId::Ranrok, 1, "0,0,0,0"), [4, 4, 4], "never below an even third");
        assert_eq!(market_weights(TaleId::Rookwood, 2), [1, 1, 1], "no day-long event of its own");
        // Equal weights roll as before.
        assert!((20_000..20_400).all(|d| MarketEvents::roll_weighted(d, 0.35, [1; 3]) == MarketEvents::roll(d, 0.35)));
        assert!((20_000..20_400).all(|d| MarketEvents::roll_weighted(d, 0.35, [0; 3]) == MarketEvents::roll(d, 0.35)), "0 counts as 1");
    }

    #[test]
    fn the_crackdown_floor_stays_under_lie_low() {
        let lie_low = crate::contraband::SMUGGLER.get().0.lie_low_at;
        assert_eq!(lie_low, 4);
        assert_eq!([1, 2, 3, 4].map(|a| crackdown_floor(a, lie_low)), [0, 0, CRACKDOWN_HEAT.get(), 0]);
        assert!(crackdown_floor(3, lie_low) > 0, "act 3 has a floor");
        for l in 0..10 {
            for a in 1..=4 {
                assert!(crackdown_floor(a, l) < l.max(1), "lie_low_at {l}, act {a}");
            }
        }
        assert_eq!(crate::contraband::floor_under_lie_low(10, 4), 3);
        assert_eq!(crate::contraband::floor_under_lie_low(10, 0), 0);
    }

    #[test]
    fn threat_rises_falls_and_scales() {
        let mut r = Record::new(TaleId::Ranrok, 0);
        assert_eq!(r.threat, THREAT_START.get());
        r.apply(&Delta { uncleared: 4, scale: 1.0, ..default() });
        assert_eq!(r.threat, THREAT_START.get() + 4.0 * RISE.get(), "uncleared raids raise it");
        r.apply(&Delta { cleared: 2, scale: 1.0, ..default() });
        assert_eq!(r.threat, THREAT_START.get() + 4.0 * RISE.get() - 2.0 * FALL.get());
        // A small server's clears and gifts count for more.
        let (mut small, mut big) = (Record::new(TaleId::Ranrok, 0), Record::new(TaleId::Ranrok, 0));
        small.apply(&Delta { cleared: 1, goods: Some(50), scale: 0.5, ..default() });
        big.apply(&Delta { cleared: 1, goods: Some(50), scale: 2.0, ..default() });
        assert_eq!(THREAT_START.get() - small.threat, 4.0 * (THREAT_START.get() - big.threat));
        // Goods are counted once: the same total again is nothing, a lower one (a realm behind) too.
        let t = small.threat;
        small.apply(&Delta { goods: Some(50), scale: 0.5, ..default() });
        small.apply(&Delta { goods: Some(20), scale: 0.5, ..default() });
        assert_eq!((small.threat, small.goods_seen), (t, 50));
        // Clamped to 0-100.
        r.apply(&Delta { uncleared: 10_000, scale: 1.0, ..default() });
        assert_eq!(r.threat, MAX_THREAT);
        assert!(!r.holding());
        r.apply(&Delta { cleared: 10_000, scale: 1.0, ..default() });
        assert_eq!(r.threat, 0.0);
        assert!(r.holding());
        // The size follows yesterday's active hours.
        assert_eq!(scale(120 * 3600), 1.0);
        assert_eq!(scale(0), MIN_SCALE.get());
        assert_eq!(scale(100_000 * 3600), MAX_SCALE.get());
    }

    /// 20 players can hold it: a day of the rotation's raids (34 with someone online), a few cleared, and a
    /// day's project goods.
    #[test]
    fn twenty_players_can_hold_a_week() {
        let hours = |players: i64| players * 4 * 3600;
        let day = |players: i64, cleared: u32, goods: u64, r: &mut Record, g: &mut u64| {
            *g += goods;
            r.apply(&Delta { cleared, uncleared: 34 - cleared, goods: Some(*g), scale: scale(hours(players)) });
        };
        let (mut held, mut g) = (Record::new(TaleId::Ranrok, 0), 0);
        for _ in 0..7 {
            day(20, 8, 60, &mut held, &mut g);
        }
        assert!(held.holding(), "20 players clearing 8 raids a day and giving 60 goods: {}", held.threat);
        let (mut idle, mut g) = (Record::new(TaleId::Ranrok, 0), 0);
        for _ in 0..7 {
            day(20, 0, 0, &mut idle, &mut g);
        }
        assert!(!idle.holding(), "nobody clears anything: lost ({})", idle.threat);
        let (mut busy, mut g) = (Record::new(TaleId::Ranrok, 0), 0);
        for _ in 0..7 {
            day(150, 8, 60, &mut busy, &mut g);
        }
        assert!(busy.threat > held.threat, "a big server needs more than a small one's effort");
    }

    #[test]
    fn the_paper_and_the_guide() {
        assert!(line(TaleId::Ranrok, 1, 40.2, true).ends_with("Threat 40."));
        assert!(line(TaleId::DragonPox, 3, 10.0, true).contains("cracking down"));
        assert!(line(TaleId::Rookwood, 4, 30.0, true).contains("holding against Rookwood's dark wizards"));
        assert!(line(TaleId::Ranrok, 4, 70.0, false).starts_with("The term's reckoning: Ranrok's loyalists have the upper hand"));
        assert!(line(TaleId::DragonPox, 4, 70.0, false).contains("the Dragon Pox has the upper hand"));
        let tl = Tale { term: 740, act: 2, tale: Some(TaleId::Ranrok), record: Some(Record::new(TaleId::Ranrok, 0)), ..default() };
        assert_eq!(tl.guide_line().as_deref(), Some("Ranrok's loyalists, week 2: Incidents. Threat 40"));
        assert!(tl.prophet_line().unwrap().starts_with("Goblin raiders"));
        for tale in TaleId::ALL {
            for act in 1..=4 {
                assert!(line(tale, act, 99.0, false).chars().count() <= 120, "one short line");
            }
        }
    }

    /// The record lives in the store, shared (realm ''), changed under the key's lock; the reckoning is
    /// stored once.
    #[test]
    fn the_record_lives_in_the_store() {
        use crate::store::Repo;
        let mut r = crate::store::sqlite::SqliteRepo::memory().unwrap();
        let k = key(740);
        assert!(!crate::store::realm::local_key(&k), "school-wide");
        let d = Delta { uncleared: 2, goods: Some(300), scale: 1.0, ..default() };
        let v = r.update_world_state(&k, &mut |v| apply_json(v, TaleId::Ranrok, &d), 1).unwrap();
        let rec: Record = serde_json::from_str(v.as_deref().unwrap()).unwrap();
        assert_eq!((rec.threat, rec.goods_seen, rec.uncleared), (THREAT_START.get() + 2.0 * RISE.get(), 300, 2), "goods before the tale began don't count");
        let d = Delta { cleared: 1, goods: Some(350), scale: 1.0, ..default() };
        let v = r.update_world_state(&k, &mut |v| apply_json(v, TaleId::Ranrok, &d), 2).unwrap();
        let rec: Record = serde_json::from_str(v.as_deref().unwrap()).unwrap();
        assert_eq!(rec.threat, THREAT_START.get() + 2.0 * RISE.get() - FALL.get() - 50.0 / PROJECT_GOODS.get());
        assert_eq!(r.update_world_state(&k, &mut |_| None, 3).unwrap(), v, "a read");
        let s = r.update_world_state(&k, &mut settle_json, 4).unwrap();
        let rec: Record = serde_json::from_str(s.as_deref().unwrap()).unwrap();
        assert_eq!(rec.held, Some(true));
        assert_eq!(r.update_world_state(&k, &mut settle_json, 5).unwrap(), s, "settled once");
        assert!(r.world_state().unwrap().iter().any(|(key, v)| *key == k && Some(v) == s.as_ref()));
    }

    #[test]
    fn tale_systems_initialise() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(tick);
        s.initialize(&mut w);
        let mut s = IntoSystem::into_system(console);
        s.initialize(&mut w);
    }

    /// The tale runs in an App with a real store: the act's weights reach the rotation and the roll, a raid
    /// that ends uncleared with a player online raises the stored Threat.
    #[test]
    fn the_tale_runs_in_an_app() {
        let (store, _thread) = Store::spawn(Box::new(crate::store::sqlite::SqliteRepo::memory().unwrap()));
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(store.clone()).init_resource::<Happenings>().init_resource::<MarketEvents>().add_plugins(TalePlugin);
        app.insert_resource(Tale { keep_heat: true, ..default() });
        let link = app.world_mut().spawn_empty().id();
        app.world_mut().spawn(ServerPlayer { link, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None });
        let wait = |app: &mut App, f: &dyn Fn(&Tale) -> bool| {
            let t0 = std::time::Instant::now();
            while !f(app.world().resource::<Tale>()) && t0.elapsed() < std::time::Duration::from_secs(5) {
                app.update();
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        app.update();
        let (term, act, tale) = { let tl = app.world().resource::<Tale>(); (tl.term, tl.act, tl.tale.unwrap()) };
        assert_eq!((term, act, tale), (term_of(now()), act_of(now()), tale_for(term_of(now()))));
        assert_eq!(app.world().resource::<Happenings>().weights, rotation_weights(tale, act, &Kind::rotation()));
        assert_eq!(app.world().resource::<MarketEvents>().weights, market_weights(tale, act));
        assert_eq!(app.world().resource::<Tale>().floor, crackdown_floor(act, crate::contraband::SMUGGLER.get().0.lie_low_at));
        // A goblin raid starts and ends with nobody clearing it.
        app.world_mut().resource_mut::<Happenings>().start(Kind::Incursion { family: "goblin", label: "Goblin Raid" }, 0.0, 600.0);
        app.update();
        app.world_mut().resource_mut::<Happenings>().current = None;
        app.update();
        assert_eq!(app.world().resource::<Tale>().uncleared, 1);
        wait(&mut app, &|tl| tl.record.as_ref().is_some_and(|r| r.uncleared == 1));
        let rec = app.world().resource::<Tale>().record.clone().expect("stored");
        assert_eq!(rec.threat, THREAT_START.get() + RISE.get());
        let k = key(term);
        let stored = store.call_blocking(move |r| r.world_state().unwrap().into_iter().find(|(x, _)| *x == k)).unwrap();
        assert!(stored.is_some_and(|(_, v)| v.contains("\"uncleared\":1")));
    }
}
