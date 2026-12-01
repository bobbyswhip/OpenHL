//! rc78 (launch economy): repeatable gold sinks that don't need the Room of Requirement, server only, from chat.
//!
//! - **Vanity titles** (`/titles`, `/titles buy <n>`): a short curated list ([`TITLES`]), lettered by the
//!   scribe at Tomes and Scrolls ([`TITLE_VENDOR`], in reach of the shopkeeper, Hogsmeade rules as a shop's).
//!   A title bought joins the character's titles (`achievements`, the existing title path: worn from the
//!   journal, shown on the nameplate) and is worn at once if none is. Gold destroyed: audit kind
//!   [`TITLE_KIND`]. Once per character per title.
//! - **Vault tiers** (`/vault`, `/vault expand` at Gringotts' agent): a vault holds [`VAULT_FREE_STACKS`]
//!   kinds of item, each tier of [`VAULT_TIERS`] adds more for a rising price (economy.md §1.4: 40 free, +20
//!   a tier, up to `bank.max_stacks`). Per account (the vault is), kept in `world_state` [`WS_TIERS`] (shared
//!   by every realm) in the same transaction as the gold. A vault already fuller than its room keeps
//!   everything; only new kinds of item are refused. Audit kind [`VAULT_KIND`].
//! - **House banners** (`/banner <n>g` at the Owlery or the Post Office, `/banner` for the week): a gift to
//!   your house's common-room banner, named in the next Daily Prophet with the house's total. The galleons are
//!   destroyed ([`BANNER_KIND`]) and tallied on the house's week ([`WS_BANNER`]`<week>`, shared by every realm);
//!   one account gives at most [`BANNER_WEEK_CAP`] a UTC week. Never house points (economy.md §11.1 #7).
//!
//! Escapes: `OPENHL_TITLE_SHOP=0`, `OPENHL_VAULT_TIERS=0` (every vault holds `bank.max_stacks`, rc77),
//! `OPENHL_HOUSE_BANNER=0`. Properties `sinks.*`.

#![allow(clippy::type_complexity, clippy::too_many_arguments)]

use std::collections::BTreeMap;
use std::sync::{Mutex, RwLock, mpsc};

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use serde::{Deserialize, Serialize};
use shared::{
    appearance::House,
    inventory::InventorySync,
    net::{PlayerName, PlayerWorld, ReliableChannel},
    quests::{NoticeKind, QuestNotice, Txt},
};

use crate::{
    ClientInfo, ServerPlayer,
    economy::Reason,
    inventory::Inventory,
    persist::Persisted,
    store::{AuditEntry, InvSnapshot, Store, now},
};

pub mod tuning {
    shared::tunables! {
        prefix = "sinks";
        /// rc78: the vanity titles Tomes and Scrolls letters, `Title:galleons` comma-separated, cheapest first.
        /// Priced against the launch world's spendable gold (`economy::sim_launch`): a few hours of play for the
        /// first, about a hundred for the last.
        #[prop()]
        pub static TITLES: String = "Village Regular:300,Lover of Lore:300,Keeper of Quills:750,Patron of the Arts:750,Gentle Scholar:1500,Collector of Curios:1500,Benefactor of Hogsmeade:3000,Illustrious Patron:6000".to_owned();
        /// rc78: the shopkeeper (HL `NPC_ID`) who letters them.
        #[prop()]
        pub static TITLE_VENDOR: String = "ThomasBrown".to_owned();
        /// rc78: kinds of item a vault holds before any tier (economy.md §1.4).
        #[prop(min = 1.0, max = 10000.0)]
        pub static VAULT_FREE_STACKS: u32 = 40;
        /// rc78: the vault tiers in order, `stacks added:galleons` comma-separated (never past `bank.max_stacks`).
        #[prop()]
        pub static VAULT_TIERS: String = "20:150,20:300,20:600,20:1200".to_owned();
        /// rc78: the most one account gives to its house banner in a UTC week.
        #[prop(unit = "g", min = 0.0)]
        pub static BANNER_WEEK_CAP: u32 = 500;
        /// rc78: the smallest banner gift.
        #[prop(unit = "g", min = 1.0)]
        pub static BANNER_MIN: u32 = 10;
    }
}
pub use tuning::*;

pub const TITLE_KIND: &str = "title_shop";
pub const VAULT_KIND: &str = "vault_tier";
pub const BANNER_KIND: &str = "house_banner";
/// `world_state` keys (shared by every realm).
pub const WS_TIERS: &str = "bank:tiers";
pub const WS_BANNER: &str = "banner:";

pub fn titles_enabled() -> bool {
    shared::social::env_on("OPENHL_TITLE_SHOP")
}
pub fn vault_tiers_enabled() -> bool {
    shared::social::env_on("OPENHL_VAULT_TIERS")
}
pub fn banner_enabled() -> bool {
    shared::social::env_on("OPENHL_HOUSE_BANNER")
}

/// [`TITLES`] parsed: (title, price), in order.
pub fn titles() -> Vec<(String, u32)> {
    TITLES.get().split(',').filter_map(|e| e.trim().rsplit_once(':')).filter_map(|(t, p)| Some((t.trim().to_owned(), p.trim().parse().ok()?))).filter(|(t, _)| !t.is_empty()).collect()
}

/// The titles' prices, cheapest first (the econ sim's ladder).
pub fn title_prices() -> Vec<u32> {
    let mut v: Vec<u32> = titles().into_iter().map(|t| t.1).collect();
    v.sort_unstable();
    v
}

/// [`VAULT_TIERS`] parsed: (stacks added, price).
pub fn vault_tiers() -> Vec<(u32, u32)> {
    VAULT_TIERS.get().split(',').filter_map(|e| e.trim().split_once(':')).filter_map(|(s, p)| Some((s.trim().parse().ok()?, p.trim().parse().ok()?))).collect()
}

pub fn vault_tier_prices() -> Vec<u32> {
    vault_tiers().into_iter().map(|t| t.1).collect()
}

/// The kinds of item a vault of `tier` holds (`OPENHL_VAULT_TIERS=0`: `bank.max_stacks`).
pub fn vault_room(tier: u32) -> usize {
    let max = crate::bank::MAX_STACKS.get() as usize;
    if !vault_tiers_enabled() {
        return max;
    }
    let add: u32 = vault_tiers().iter().take(tier as usize).map(|t| t.0).sum();
    ((VAULT_FREE_STACKS.get() + add) as usize).min(max)
}

/// Account -> vault tier (loaded from [`WS_TIERS`]; `None` until loaded).
static TIERS: RwLock<Option<BTreeMap<i64, u32>>> = RwLock::new(None);

/// The room `account`'s vault has now (`bank` asks on a deposit). Until the tiers load, `bank.max_stacks`.
pub fn vault_room_of(account: i64) -> usize {
    match TIERS.read().ok().and_then(|t| t.as_ref().map(|m| m.get(&account).copied().unwrap_or(0))) {
        Some(tier) => vault_room(tier),
        None => crate::bank::MAX_STACKS.get() as usize,
    }
}

fn tier_of(account: i64) -> Option<u32> {
    TIERS.read().ok().and_then(|t| t.as_ref().map(|m| m.get(&account).copied().unwrap_or(0)))
}

fn set_tiers(m: BTreeMap<i64, u32>) {
    if let Ok(mut t) = TIERS.write() {
        *t = Some(m);
    }
}

/// One week of house banners (`world_state` `banner:<utc week>`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct BannerWeek {
    /// Galleons given, by `House` index.
    pub houses: [u32; 4],
    /// Account -> galleons it gave this week.
    pub accounts: BTreeMap<i64, u32>,
    /// (house index, giver's name, galleons), first gift first, one entry per giver.
    pub givers: Vec<(u8, String, u32)>,
}

impl BannerWeek {
    /// A gift of at most `want` by `account` (`name`, of `house`): what is taken (within the account's weekly cap).
    pub fn give(&mut self, account: i64, name: &str, house: House, want: u32) -> u32 {
        let mine = self.accounts.get(&account).copied().unwrap_or(0);
        let take = want.min(BANNER_WEEK_CAP.get().saturating_sub(mine));
        if take == 0 {
            return 0;
        }
        *self.accounts.entry(account).or_default() += take;
        self.houses[house as usize] += take;
        match self.givers.iter_mut().find(|g| g.0 == house as u8 && g.1 == name) {
            Some(g) => g.2 += take,
            None => self.givers.push((house as u8, name.to_owned(), take)),
        }
        take
    }
}

pub fn banner_key(week: i64) -> String {
    format!("{WS_BANNER}{week}")
}

/// `/banner 50`, `/banner 50g`: `Some(None)` the status, `Some(Some(n))` a gift (0: unreadable).
fn parse_amount(rest: &str) -> Option<u32> {
    let a = rest.trim().trim_end_matches(['g', 'G']).trim();
    if a.is_empty() {
        return None;
    }
    Some(a.parse::<u32>().unwrap_or(0))
}

/// The commands this module takes.
pub fn is_command(line: &str) -> bool {
    let cmd = line.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    match cmd.as_str() {
        "/titles" => titles_enabled(),
        "/vault" => vault_tiers_enabled(),
        "/banner" => banner_enabled(),
        _ => false,
    }
}

static QUEUE: Mutex<Vec<(Entity, String)>> = Mutex::new(Vec::new());

/// A chat line from `link` (`plugins`' chat route): `true` = taken.
pub fn intercept(link: Entity, line: &str) -> bool {
    if !is_command(line) {
        return false;
    }
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push((link, line.to_owned()));
    true
}

static CONSOLE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Console `/sink <name> <line>` (operators and tests): `<line>` (`/titles ...`, `/vault ...`, `/banner ...`)
/// as if `<name>` had typed it (same reach, gold and store rules).
pub fn push_console(line: String) {
    CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).push(line);
}

fn console(players: Query<(&PlayerName, &ServerPlayer)>) {
    for line in std::mem::take(&mut *CONSOLE.lock().unwrap_or_else(|e| e.into_inner())) {
        let rest = line.trim().strip_prefix("/sink").unwrap_or("").trim();
        let Some((name, cmd)) = rest.split_once(char::is_whitespace) else {
            println!("usage: /sink <name> </titles ...|/vault ...|/banner ...>");
            continue;
        };
        match players.iter().find(|(p, _)| p.0.eq_ignore_ascii_case(name)) {
            Some((_, sp)) if intercept(sp.link, cmd.trim()) => println!("/sink: {name}: {}", cmd.trim()),
            Some(_) => println!("/sink: not a sink command (or switched off): {}", cmd.trim()),
            None => println!("/sink: no player named {name}"),
        }
    }
}

/// The shared rows as this realm last read or wrote them.
#[derive(Resource, Default)]
pub struct Sinks {
    pub loaded: bool,
    loading: Option<Mutex<mpsc::Receiver<anyhow::Result<Vec<(String, String)>>>>>,
    /// This week's banners.
    pub banner: BannerWeek,
    pub week: i64,
    /// Writes in flight: (key, the value stored after them).
    stored: Vec<Mutex<mpsc::Receiver<anyhow::Result<(String, String)>>>>,
}

fn load(store: Option<Res<Store>>, mut sk: ResMut<Sinks>, refresh: Option<Res<crate::realm_sync::Refresh>>, mut seen: Local<u64>) {
    let week = shared::school::utc_week(now());
    for rx in std::mem::take(&mut sk.stored) {
        match rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected)) {
            Err(mpsc::TryRecvError::Empty) => sk.stored.push(rx),
            Ok(Ok((k, v))) => {
                if k == WS_TIERS {
                    set_tiers(serde_json::from_str(&v).unwrap_or_default());
                } else if k == banner_key(sk.week) {
                    sk.banner = serde_json::from_str(&v).unwrap_or_default();
                }
            }
            other => error!("sinks: a purchase was not stored ({:?})", other.err()),
        }
    }
    let changed = refresh.as_deref().map(|r| r.generation(crate::store::realm::topic::WORLD)).is_some_and(|g| std::mem::replace(&mut *seen, g) != g);
    if sk.loaded && !changed && sk.loading.is_none() && sk.week == week {
        return;
    }
    let Some(store) = store.as_deref() else {
        if TIERS.read().is_ok_and(|t| t.is_none()) {
            set_tiers(BTreeMap::new());
        }
        if sk.week != week {
            sk.banner = BannerWeek::default();
        }
        sk.week = week;
        sk.loaded = true;
        return;
    };
    match sk.loading.take() {
        None => sk.loading = Some(Mutex::new(store.call(|r| r.world_state()))),
        Some(rx) => match rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected)) {
            Err(mpsc::TryRecvError::Empty) => sk.loading = Some(rx),
            Ok(Ok(rows)) => {
                let get = |k: &str| rows.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
                set_tiers(get(WS_TIERS).and_then(|v| serde_json::from_str(v).ok()).unwrap_or_default());
                sk.banner = get(&banner_key(week)).and_then(|v| serde_json::from_str(v).ok()).unwrap_or_default();
                sk.week = week;
                if !sk.loaded {
                    info!("sinks: titles {}, vault tiers {}, house banners {} (this week {} g)", on(titles_enabled()), on(vault_tiers_enabled()), on(banner_enabled()), sk.banner.houses.iter().sum::<u32>());
                }
                sk.loaded = true;
            }
            other => error!("sinks: loading world_state failed ({:?}); purchases wait", other.err()),
        },
    }
}

fn on(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

/// A player as a purchase reads it.
#[derive(bevy::ecs::query::QueryData)]
#[query_data(mutable)]
pub struct Buyer {
    entity: Entity,
    name: &'static PlayerName,
    inv: &'static mut Inventory,
    pos: &'static Position,
    world: Option<&'static PlayerWorld>,
    persisted: Option<&'static mut Persisted>,
    student: Option<&'static mut crate::school::Student>,
    quester: Option<&'static mut crate::quests::Quester>,
    vault: Option<&'static crate::bank::Vault>,
}

/// The inventory change of a debit of `gold` (`kind`): the snapshot and audit rows, earlier changes booked
/// under their own kinds first.
fn debit_change(p: &mut Persisted, inv: &mut Inventory, gold: u32, kind: &'static str, detail: String) -> Option<(InvSnapshot, Vec<AuditEntry>)> {
    let pre = crate::persist::take_inventory_change_as(p, inv, None);
    crate::economy::debit(inv, gold, Reason::Kind(kind));
    let change = crate::persist::take_inventory_change(p, inv, kind);
    let mut audit = pre.as_ref().map(|c| c.1.clone()).unwrap_or_default();
    if let Some((_, rows)) = &change {
        audit.extend(rows.iter().cloned().map(|mut r| {
            r.detail = detail.clone();
            r
        }));
    }
    let snap = change.map(|c| c.0).or_else(|| pre.map(|c| c.0)).unwrap_or_else(|| crate::persist::inv_snapshot(inv));
    Some((snap, audit))
}

/// The titles list as `/titles` shows it (`owned`: the character's titles).
pub fn titles_text(owned: &[String]) -> String {
    let mut out = "Tomes and Scrolls letters these titles for your nameplate (/titles buy <number> at the counter):".to_owned();
    for (i, (t, p)) in titles().iter().enumerate() {
        out.push_str(&format!("\n  {}. {t} — {}", i + 1, if owned.contains(t) { "yours".to_owned() } else { format!("{p} g") }));
    }
    out
}

/// Which title `/titles buy <arg>` names: its number or its name.
pub fn pick_title(arg: &str) -> Option<(String, u32)> {
    let all = titles();
    if let Ok(n) = arg.trim().parse::<usize>() {
        return all.get(n.checked_sub(1)?).cloned();
    }
    all.into_iter().find(|(t, _)| t.eq_ignore_ascii_case(arg.trim()))
}

/// rc79: the title refusal out of the scribe's reach: where to go, or (the shopkeeper away from his counter,
/// `population::Population::shop_hours`) that the shop is closed and when it opens.
pub fn away_text(shop: &str, keeper: Option<(String, bool, Option<(u16, u16)>)>) -> String {
    match keeper {
        Some((name, false, hours)) => match hours {
            Some((a, b)) => format!("{shop} is closed: {name} keeps the counter {:02}:{:02}-{:02}:{:02}.", a / 100, a % 100, b / 100, b % 100),
            None => format!("{shop} is closed: come back when {name} is at the counter."),
        },
        _ => format!("Titles are lettered at {shop}, in Hogsmeade."),
    }
}

fn handle(
    store: Option<Res<Store>>,
    mut sk: ResMut<Sinks>,
    banker: Option<Res<crate::bank::Banker>>,
    offices: Option<Res<crate::owlpost::PostOffices>>,
    barred: Option<Res<crate::school::hogsmeade::HogsmeadeBarred>>,
    pop: Option<Res<crate::population::Population>>,
    infos: Query<&ClientInfo>,
    npcs: Query<(&shared::net::Npc, &Position)>,
    mut players: Query<Buyer>,
    mut links: Query<(&mut MessageSender<QuestNotice>, &mut MessageSender<InventorySync>), With<ClientOf>>,
    mut said: Local<bool>,
) {
    // Where the sinks are taken (operators, tests): once, when the counter and the offices are known.
    if !*said && sk.loaded {
        *said = true;
        info!("sinks: Gringotts' counter at {:?}; banner gifts at {:?}", banker.as_deref().and_then(|b| b.counter), offices.as_deref().map(|o| o.0.clone()).unwrap_or_default());
    }
    let reqs = std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner()));
    for (link, line) in reqs {
        let (cmd, rest) = line.trim().split_once(char::is_whitespace).unwrap_or((line.trim(), ""));
        let cmd = cmd.to_ascii_lowercase();
        let header = match cmd.as_str() {
            "/titles" => "Tomes and Scrolls",
            "/vault" => "Gringotts",
            _ => "House banner",
        };
        let tell = |links: &mut Query<(&mut MessageSender<QuestNotice>, &mut MessageSender<InventorySync>), With<ClientOf>>, text: String| {
            info!("sinks: {header}: {text}");
            if let Ok((mut tx, _)) = links.get_mut(link) {
                for l in text.lines().take(12) {
                    tx.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Progress, header: Txt::en(header), text: Txt::en(l), have: 0, need: 0, quest: None });
                }
            }
        };
        let Some(player) = infos.get(link).ok().and_then(|i| i.player) else { continue };
        let Ok(mut b) = players.get_mut(player) else { continue };
        if !sk.loaded {
            tell(&mut links, "The ledgers are still being fetched.".into());
            continue;
        }
        let feet = crate::wardrobe::overland_feet(Some(b.pos), b.world);
        let rest = rest.trim();
        let money_closed = store.as_deref().is_some_and(|s| s.ledgers_closed());
        match cmd.as_str() {
            "/titles" => {
                let owned: Vec<String> = b.student.as_deref().map(|s| s.titles.clone()).unwrap_or_default();
                let Some(arg) = rest.strip_prefix("buy").map(str::trim) else {
                    tell(&mut links, titles_text(&owned));
                    continue;
                };
                let Some((title, price)) = pick_title(arg) else {
                    tell(&mut links, "Which one? /titles lists them: /titles buy <number>".into());
                    continue;
                };
                if owned.contains(&title) {
                    tell(&mut links, format!("\"{title}\" is yours already: wear it from your journal."));
                    continue;
                }
                if money_closed {
                    tell(&mut links, crate::store::LEDGERS_CLOSED.into());
                    continue;
                }
                let vendor = TITLE_VENDOR.get();
                let at = feet.map(|f| f + Vec3::Y * shared::movement::FLOAT_HEIGHT);
                if !(crate::inventory::vendor_dev_override() || crate::inventory::shop_in_reach(&vendor, at, npcs.iter().map(|(n, p)| (n, p.0)), pop.as_deref())) {
                    tell(&mut links, away_text(crate::quests::commissions::shop(&vendor).0, pop.as_deref().and_then(|p| p.shop_hours(&vendor))));
                    continue;
                }
                if let Some(why) = barred.as_deref().and_then(|x| x.refusal(b.entity)) {
                    tell(&mut links, why);
                    continue;
                }
                if b.inv.money < price {
                    tell(&mut links, format!("\"{title}\" costs {price} g; you carry {} g.", b.inv.money));
                    continue;
                }
                let Some(mut st) = b.student.filter(|s| s.loaded) else {
                    tell(&mut links, "Your school record is still being fetched.".into());
                    continue;
                };
                let Some(p) = b.persisted.as_deref_mut().filter(|p| p.ready_for_craft()) else {
                    tell(&mut links, "Your belongings are still being fetched.".into());
                    continue;
                };
                let change = debit_change(p, &mut b.inv, price, TITLE_KIND, format!("title {title}"));
                st.titles.push(title.clone());
                st.dirty = true;
                let ops = vec![
                    crate::store::school::SchoolOp::Title { id: title.clone() },
                    crate::store::school::SchoolOp::Ledger { track: "title".into(), delta: 1, source_kind: TITLE_KIND.into(), source_ref: title.clone(), idem: format!("{TITLE_KIND}:{}:{title}", p.character_id) },
                ];
                crate::school::commit(store.as_deref(), &st, change, ops);
                let worn = match b.quester.as_deref_mut().filter(|q| q.loaded) {
                    Some(q) if q.book.title.is_none() => {
                        q.wear_role_title(&title, true);
                        true
                    }
                    _ => false,
                };
                if let Ok((_, mut inv_tx)) = links.get_mut(link) {
                    inv_tx.send::<ReliableChannel>(b.inv.sync());
                }
                info!("sinks: {} bought the title \"{title}\" for {price} g", b.name.0);
                tell(&mut links, format!("The scribe letters \"{title}\" for {price} g.{}", if worn { " You wear it now." } else { " Wear it from your journal." }));
            }
            "/vault" => {
                let Some(account) = b.persisted.as_deref().map(|p| p.account_id) else { continue };
                let Some(tier) = tier_of(account) else {
                    tell(&mut links, "The goblins are still counting the vaults.".into());
                    continue;
                };
                let room = vault_room(tier);
                let used = b.vault.map(|v| v.0.items.len());
                let next = vault_tiers().get(tier as usize).copied().filter(|_| vault_room(tier + 1) > room);
                let status = format!(
                    "Your vault holds {}{room} kinds of item.{}",
                    used.map_or(String::new(), |u| format!("{u} of ")),
                    match next {
                        Some((add, price)) => format!(" /vault expand: {add} more for {price} g, at Gringotts' agent."),
                        None => " It is as large as Gringotts makes them.".to_owned(),
                    }
                );
                if !rest.eq_ignore_ascii_case("expand") {
                    tell(&mut links, status);
                    continue;
                }
                let Some((add, price)) = next else {
                    tell(&mut links, status);
                    continue;
                };
                if money_closed {
                    tell(&mut links, crate::store::LEDGERS_CLOSED.into());
                    continue;
                }
                if !banker.as_deref().is_some_and(|bk| crate::bank::in_reach(bk, feet)) {
                    tell(&mut links, "Vaults are enlarged at Gringotts' agent, behind Honeydukes' counter.".into());
                    continue;
                }
                if let Some(why) = barred.as_deref().and_then(|x| x.permission_refusal(b.entity)) {
                    tell(&mut links, why);
                    continue;
                }
                if b.inv.money < price {
                    tell(&mut links, format!("{add} more kinds of item cost {price} g; you carry {} g.", b.inv.money));
                    continue;
                }
                let Some(p) = b.persisted.as_deref_mut().filter(|p| p.ready_for_craft()) else {
                    tell(&mut links, "Your belongings are still being fetched.".into());
                    continue;
                };
                let (a, c) = (p.account_id, p.character_id);
                let Some((snap, audit)) = debit_change(p, &mut b.inv, price, VAULT_KIND, format!("vault tier {}", tier + 1)) else { continue };
                let mut m = TIERS.read().ok().and_then(|t| t.clone()).unwrap_or_default();
                m.insert(a, tier + 1);
                set_tiers(m);
                if let Some(s) = store.as_deref() {
                    let new = tier + 1;
                    let rx = s.call(move |r| {
                        let mut f = |v: Option<&str>| {
                            let mut m: BTreeMap<i64, u32> = v.and_then(|v| serde_json::from_str(v).ok()).unwrap_or_default();
                            let t = m.entry(a).or_default();
                            *t = (*t).max(new);
                            (serde_json::to_string(&m).unwrap_or_default(), vec![])
                        };
                        r.update_with_state(a, c, (&snap, &audit), WS_TIERS, &mut f, now()).map(|v| (WS_TIERS.to_owned(), v))
                    });
                    sk.stored.push(Mutex::new(rx));
                }
                if let Ok((_, mut inv_tx)) = links.get_mut(link) {
                    inv_tx.send::<ReliableChannel>(b.inv.sync());
                }
                info!("sinks: {} enlarged their vault to tier {} ({} kinds) for {price} g", b.name.0, tier + 1, vault_room(tier + 1));
                tell(&mut links, format!("The goblins enlarge your vault for {price} g: it holds {} kinds of item now.", vault_room(tier + 1)));
            }
            _ => {
                let house = b.student.as_deref().filter(|s| s.loaded).map(|s| s.house);
                let Some(house) = house else {
                    tell(&mut links, "Only students give to a house banner.".into());
                    continue;
                };
                let hn = crate::school::data::house_name(house);
                let account = b.persisted.as_deref().map(|p| p.account_id).unwrap_or(0);
                let mine = sk.banner.accounts.get(&account).copied().unwrap_or(0);
                let cap = BANNER_WEEK_CAP.get();
                let Some(want) = parse_amount(rest) else {
                    tell(&mut links, format!("{hn}'s banner this week: {} g. You gave {mine} of {cap} g. Give at the Owlery or the Post Office: /banner <n>g", sk.banner.houses[house as usize]));
                    continue;
                };
                if want < BANNER_MIN.get() {
                    tell(&mut links, format!("Write /banner <n>g, at least {} g.", BANNER_MIN.get()));
                    continue;
                }
                let amount = want.min(cap.saturating_sub(mine));
                if amount == 0 {
                    tell(&mut links, format!("You've given {cap} g to {hn}'s banner this week, the most one student may."));
                    continue;
                }
                if money_closed {
                    tell(&mut links, crate::store::LEDGERS_CLOSED.into());
                    continue;
                }
                if !offices.as_deref().is_some_and(|o| o.at(feet)) {
                    tell(&mut links, "Banner gifts go by owl: at the Owlery or the Post Office.".into());
                    continue;
                }
                if b.inv.money < amount {
                    tell(&mut links, format!("You don't have {amount} galleons."));
                    continue;
                }
                let Some(p) = b.persisted.as_deref_mut().filter(|p| p.ready_for_craft()) else {
                    tell(&mut links, "Your belongings are still being fetched.".into());
                    continue;
                };
                let (a, c) = (p.account_id, p.character_id);
                let week = sk.week;
                let Some((snap, audit)) = debit_change(p, &mut b.inv, amount, BANNER_KIND, format!("house banner {hn} week {week}")) else { continue };
                let who = b.name.0.clone();
                sk.banner.give(a, &who, house, amount);
                if let Some(s) = store.as_deref() {
                    // Under the week's lock: what another realm's gifts left of the cap; the rest back by owl.
                    let key = banner_key(week);
                    let rx = s.call(move |r| {
                        let mut f = |v: Option<&str>| {
                            let mut w: BannerWeek = v.and_then(|v| serde_json::from_str(v).ok()).unwrap_or_default();
                            let back = amount - w.give(a, &who, house, amount);
                            let letters = if back > 0 { vec![refund(c, back)] } else { vec![] };
                            (serde_json::to_string(&w).unwrap_or_default(), letters)
                        };
                        r.update_with_state(a, c, (&snap, &audit), &key, &mut f, now()).map(|v| (key.clone(), v))
                    });
                    sk.stored.push(Mutex::new(rx));
                }
                crate::prophet::note_banner(house, &b.name.0, amount);
                if let Ok((_, mut inv_tx)) = links.get_mut(link) {
                    inv_tx.send::<ReliableChannel>(b.inv.sync());
                }
                info!("sinks: {} gave {amount} g to {hn}'s banner (week {week}: {} g)", b.name.0, sk.banner.houses[house as usize]);
                tell(&mut links, format!("You gave {amount} g to {hn}'s common-room banner ({} g this week). The Daily Prophet will name you.", sk.banner.houses[house as usize]));
            }
        }
    }
}

/// A gift past the week's cap (another realm's gifts came first), back by owl.
fn refund(character: i64, gold: u32) -> crate::store::trade::MailRow {
    crate::store::trade::MailRow {
        id: crate::economy::exchange::mint_id(),
        sender_name: "Your Head of House".into(),
        recipient_id: character,
        kind: "returned".into(),
        text: format!("You've given all a student may to the banner this week: here are the {gold} Galleons back."),
        gold,
        sent_at: now(),
        deliver_at: now(),
        ..Default::default()
    }
}

pub struct SinksPlugin;

impl Plugin for SinksPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Sinks>().add_systems(Update, (load, console, handle).chain());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sink_rules() {
        let t = titles();
        assert!(t.len() >= 6 && t.windows(2).all(|w| w[0].1 <= w[1].1), "cheapest first: {t:?}");
        assert_eq!(pick_title("1"), t.first().cloned());
        assert_eq!(pick_title(&t[2].0.to_uppercase()), Some(t[2].clone()));
        assert_eq!(pick_title("0"), None);
        assert_eq!(pick_title("99"), None);
        assert!(titles_text(&[t[0].0.clone()]).contains(&format!("1. {} — yours", t[0].0)));
        if vault_tiers_enabled() {
            assert_eq!(vault_room(0), 40);
            assert_eq!(vault_room(2), 80);
            assert_eq!(vault_room(4), 120, "never past bank.max_stacks");
            assert_eq!(vault_room(9), 120);
        }
        assert_eq!(vault_tier_prices(), vec![150, 300, 600, 1200]);
        let mut w = BannerWeek::default();
        assert_eq!(w.give(1, "Ada", House::Gryffindor, 300), 300);
        assert_eq!(w.give(1, "Ada", House::Gryffindor, 300), BANNER_WEEK_CAP.get() - 300, "the weekly cap");
        assert_eq!(w.give(1, "Ada", House::Gryffindor, 10), 0);
        assert_eq!(w.give(2, "Bea", House::Slytherin, 50), 50);
        assert_eq!(w.houses[House::Gryffindor as usize], BANNER_WEEK_CAP.get());
        assert_eq!(w.givers.len(), 2);
        assert_eq!(parse_amount(""), None);
        assert_eq!(parse_amount("50g"), Some(50));
        assert_eq!(parse_amount("lots"), Some(0));
        assert!(intercept(Entity::from_bits(5), "/titles") == titles_enabled());
        assert!(!intercept(Entity::from_bits(5), "/titlesx"));
        assert!(!intercept(Entity::from_bits(5), "/fund 5"));
    }

    /// rc79 (headless with the real population): at the counter at night the reply said "Titles are lettered
    /// at Tomes and Scrolls's counter." It now says the shop is closed and when it opens, else where to go.
    #[test]
    fn title_refusal_says_where_and_when() {
        let tb = |open, hours| Some(("Thomas Brown".to_owned(), open, hours));
        assert_eq!(away_text("Tomes and Scrolls", tb(false, Some((800, 2000)))), "Tomes and Scrolls is closed: Thomas Brown keeps the counter 08:00-20:00.");
        assert_eq!(away_text("Tomes and Scrolls", tb(false, None)), "Tomes and Scrolls is closed: come back when Thomas Brown is at the counter.");
        assert_eq!(away_text("Tomes and Scrolls", tb(true, Some((800, 2000)))), "Titles are lettered at Tomes and Scrolls, in Hogsmeade.");
        assert_eq!(away_text("Tomes and Scrolls", None), "Titles are lettered at Tomes and Scrolls, in Hogsmeade.", "no population (--npcs 0)");
    }

    /// The module's systems initialise in a World and load with no store.
    #[test]
    fn sinks_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(SinksPlugin);
        app.update();
        app.update();
        assert!(app.world().resource::<Sinks>().loaded);
        assert_eq!(vault_room_of(12345), vault_room(0));
    }
}
