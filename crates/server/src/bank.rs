//! Stream G (2026-10-21): Gringotts, a per-account vault kept by a goblin banker (`shared::bank`).
//!
//! - **The banker**: HL's `PrivateGoblinBanker` with his own look (`/Game/Data/CC/GoblinCharacter/
//!   DA_PrivateGoblinBanker`, read like every named NPC's, `population::load_named_looks`), an ordinary
//!   replicated shopkeeper body (`NpcKind::Vendor`, so the client's existing E prompt finds him) standing
//!   at a counter from HL's `Locations` table: [`BANKER_LOCATION`] (default `HM_HoneydukesCounter`, HL's
//!   own counter station in the Honeydukes interior, a streamed and walkable Hogsmeade room). HL's
//!   Gringotts exists only as its intro level, which our world export does not include.
//! - **The vault** ([`Vault`]): one per account, loaded from the store on the first `Open`
//!   (`Repo::load_bank`) and kept on the player's body (one session per account: `persist::advance_joins`
//!   kicks the older one). Every deposit / withdrawal is checked here ([`apply`]) and written in one
//!   transaction with the character's inventory and audit rows (`Repo::commit_bank`; the inventory's
//!   audit baseline moves with it, as `commit_craft` does), so nothing is duplicated or lost by a crash.
//! - Trading rules as a shop's: in reach of the counter ([`INTERACT_M`]), in the Overland, not barred
//!   from Hogsmeade (`school::hogsmeade`).
//!
//! - **Lore** (lore-loop §1, fun-review §3.2): he is "Gringotts' Hogsmeade agent" ([`BANKER_NAME`]), and a
//!   player's first vault visit each session says where he sits ([`DESK_LINE`]).
//!
//! Env escape: `OPENHL_BANK=0` (no banker; every request refused). Properties: `bank.*`.

use std::sync::{Mutex, mpsc};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use shared::{
    ambient::{NpcKind, NpcTask},
    appearance::Appearance,
    bank::{BANKER_ID, BankRequest, BankSync},
    inventory::{InventorySync, ItemStack},
    movement::FLOAT_HEIGHT,
    net::{Npc, NetLoco, PlayerName, PlayerWorld, ReliableChannel},
    quests::{NoticeKind, QuestNotice, Txt},
    social::env_on,
};

use crate::{
    CellRooms, ClientInfo, ServerPlayer, ServerSettings,
    inventory::Inventory,
    persist::Persisted,
    store::{AuditEntry, Store, bank::BankSnapshot, now},
};

/// `bank.*` properties (docs/properties/bank.md).
pub mod tuning {
    shared::tunables! {
        prefix = "bank";
        /// HL `Locations` row the goblin banker stands at (a counter in a walkable, streamed room).
        #[prop(reload = Restart)]
        pub static BANKER_LOCATION: String = "HM_HoneydukesCounter".to_owned();
        /// How close to the banker's counter a player must be to use the vault.
        #[prop(unit = "m", min = 0.0, max = 50.0)]
        pub static INTERACT_M: f32 = 6.0;
        /// Most different items one vault holds (stacks are unlimited in size).
        #[prop(min = 1.0, max = 10000.0)]
        pub static MAX_STACKS: u32 = 120;
        /// The banker's nameplate (lore-loop §1; before: "Gringotts Goblin").
        #[prop(reload = Restart)]
        pub static BANKER_NAME: String = "Gringotts' Hogsmeade agent".to_owned();
        /// Said once a session on a player's first vault visit (lore-loop §1). Empty: nothing (before).
        #[prop()]
        pub static DESK_LINE: String = "Gringotts keeps an agent at a desk behind Honeydukes' counter.".to_owned();
        /// rc76 (launch audit A12, economy.md §1.4): the goblins' handling charge on gold withdrawn, in
        /// percent (at least 1 g a withdrawal; deposits are free). 0 = none (rc75). A sink (`bank_fee`).
        #[prop(min = 0.0, max = 100.0)]
        pub static WITHDRAW_FEE_PCT: f32 = 1.0;
    }
}

/// rc76 (A12): the fee on withdrawing `n` galleons (`OPENHL_BANK_FEE=0`: none).
pub fn withdraw_fee(n: u32) -> u32 {
    let pct = WITHDRAW_FEE_PCT.get();
    if n == 0 || pct <= 0.0 || !shared::social::env_on("OPENHL_BANK_FEE") {
        return 0;
    }
    ((n as f32 * pct / 100.0).floor() as u32).max(1).min(n)
}
pub use tuning::*;

/// rc77: what a gold withdrawal with a fee tells the player.
pub fn fee_line(req: &BankRequest) -> Option<String> {
    let BankRequest::WithdrawGold(n) = req else { return None };
    let fee = withdraw_fee(*n);
    (fee > 0).then(|| format!("You withdraw {n} g. The goblins keep {fee} g ({}%, at least 1 g) for handling.", WITHDRAW_FEE_PCT.get()))
}

/// Requests handled per link per frame (a flood's rest is dropped).
const MAX_REQUESTS_PER_FRAME: usize = 8;

/// Where the counter is (feet, world frame) and the banker's body, if one could be dressed.
#[derive(Resource, Clone, Debug, Default)]
pub struct Banker {
    pub counter: Option<Vec3>,
    pub yaw_deg: f32,
    pub entity: Option<Entity>,
}

/// On a player: their account's vault, once loaded.
#[derive(Component, Clone, Debug, Default, PartialEq, Eq)]
pub struct Vault(pub BankSnapshot);

/// On a player while the vault loads.
#[derive(Component)]
struct VaultLoading(Mutex<mpsc::Receiver<anyhow::Result<BankSnapshot>>>);

/// One request's effect on the carried inventory and the vault. `Ok(audit)`: the vault side's audit rows.
pub fn apply(req: &BankRequest, inv: &mut Inventory, vault: &mut BankSnapshot, max_stacks: usize) -> Result<Vec<AuditEntry>, &'static str> {
    let row = |kind: &str, item: Option<&str>, qty: i64, gold: i64, detail: String| AuditEntry { kind: kind.into(), item_id: item.map(str::to_owned), qty_delta: qty, gold_delta: gold, detail };
    match req {
        BankRequest::Open => Ok(vec![]),
        BankRequest::Deposit { item, qty } => {
            let qty = (*qty).max(1);
            if inv.qty(item) < qty {
                return Err("not carried");
            }
            // Economy Stage A (owner decision §11.1 #10): Floo Powder stays with its character.
            if crate::economy::untradeable(item, crate::economy::Switches::env()) {
                return Err("Floo Powder can't be stored");
            }
            let have = vault.items.iter().position(|(i, _)| i == item);
            if have.is_none() && vault.items.len() >= max_stacks {
                return Err("your vault is full");
            }
            let taken = inv.take(item, qty);
            match have {
                Some(i) => vault.items[i].1 = vault.items[i].1.saturating_add(taken),
                None => vault.items.push((item.clone(), taken)),
            }
            vault.items.sort();
            Ok(vec![row("bank_deposit", Some(item), taken as i64, 0, String::new())])
        }
        BankRequest::Withdraw { item, qty } => {
            let qty = (*qty).max(1);
            let Some(i) = vault.items.iter().position(|(id, q)| id == item && *q >= qty) else { return Err("not in your vault") };
            vault.items[i].1 -= qty;
            vault.items.retain(|(_, q)| *q > 0);
            inv.add(item, qty);
            Ok(vec![row("bank_withdraw", Some(item), -(qty as i64), 0, String::new())])
        }
        BankRequest::DepositGold(n) => {
            if *n == 0 || !crate::economy::debit(inv, *n, crate::economy::Reason::Bank) {
                return Err("not enough galleons");
            }
            vault.gold = vault.gold.saturating_add(*n);
            Ok(vec![row("bank_deposit", None, 0, *n as i64, format!("vault {}", vault.gold))])
        }
        BankRequest::WithdrawGold(n) => {
            if *n == 0 || vault.gold < *n {
                return Err("not enough galleons in your vault");
            }
            vault.gold -= n;
            crate::economy::credit(inv, *n, crate::economy::Reason::Bank);
            // rc76 (A12): the handling charge, destroyed (a sink).
            let fee = withdraw_fee(*n);
            if fee > 0 {
                crate::economy::debit(inv, fee, crate::economy::Reason::Kind("bank_fee"));
            }
            Ok(vec![row("bank_withdraw", None, 0, -(*n as i64), if fee > 0 { format!("vault {}, fee {fee} g", vault.gold) } else { format!("vault {}", vault.gold) })])
        }
    }
}

/// [`DESK_LINE`], the first time this session `player` reaches the counter (`told` remembers).
fn desk_line(told: &mut std::collections::HashSet<Entity>, player: Entity) -> Option<String> {
    let line = DESK_LINE.get();
    (!line.trim().is_empty() && told.insert(player)).then_some(line)
}

fn sync_of(v: &BankSnapshot, ok: bool, reason: &str) -> BankSync {
    BankSync { ok, reason: reason.to_owned(), gold: v.gold, items: v.items.iter().map(|(id, qty)| ItemStack { id: id.clone(), qty: *qty }).collect() }
}

/// Is `feet` (Overland) in reach of the counter? (rc78: `sinks`' `/vault expand` asks too.)
pub(crate) fn in_reach(banker: &Banker, feet: Option<Vec3>) -> bool {
    matches!((banker.counter, feet), (Some(c), Some(f)) if c.distance(f) <= INTERACT_M.get())
}

#[allow(clippy::type_complexity)]
fn handle_requests(
    mut commands: Commands,
    store: Option<Res<Store>>,
    banker: Res<Banker>,
    barred: Option<Res<crate::school::hogsmeade::HogsmeadeBarred>>,
    mut links: Query<(Entity, &mut MessageReceiver<BankRequest>, &ClientInfo, &mut MessageSender<BankSync>, &mut MessageSender<InventorySync>), With<ClientOf>>,
    mut players: Query<(&mut Inventory, &Position, Option<&PlayerWorld>, Option<&mut Persisted>, Option<&mut Vault>, Has<VaultLoading>)>,
    (mut notices, mut told): (Query<&mut MessageSender<QuestNotice>, With<ClientOf>>, Local<std::collections::HashSet<Entity>>),
) {
    let enabled = env_on("OPENHL_BANK");
    for (link, mut rx, info, mut tx, mut inv_tx) in &mut links {
        for req in rx.receive().take(MAX_REQUESTS_PER_FRAME).collect::<Vec<_>>() {
            let Some(player) = info.player else { continue };
            let who = info.name.as_deref().unwrap_or("?");
            let refuse = |tx: &mut MessageSender<BankSync>, vault: Option<&BankSnapshot>, why: &str| {
                info!("bank: {who}'s {req:?} refused ({why})");
                tx.send::<ReliableChannel>(sync_of(vault.unwrap_or(&BankSnapshot::default()), false, why));
            };
            if !enabled {
                refuse(&mut tx, None, "Gringotts is closed");
                continue;
            }
            // Shared store phase 6a: no money moves while the database is unreachable.
            if store.as_deref().is_some_and(|s| s.ledgers_closed()) {
                refuse(&mut tx, None, crate::store::LEDGERS_CLOSED);
                continue;
            }
            if let Some(why) = barred.as_deref().and_then(|b| b.permission_refusal(player)) {
                refuse(&mut tx, None, &why);
                continue;
            }
            let Ok((mut inv, pos, world, persisted, vault, loading)) = players.get_mut(player) else { continue };
            let feet = crate::wardrobe::overland_feet(Some(pos), world);
            if !in_reach(&banker, feet) {
                crate::cheats::note(who, crate::cheats::Check::BankFar, "");
                refuse(&mut tx, vault.as_deref().map(|v| &v.0), "too far away");
                continue;
            }
            if let Some(line) = desk_line(&mut told, player)
                && let Ok(mut n) = notices.get_mut(link)
            {
                n.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Progress, header: Txt::en("Gringotts"), text: Txt::en(line), have: 0, need: 0, quest: None });
            }
            let Some(mut vault) = vault else {
                // First open this session: load the account's vault (or start an empty one without a store).
                match (persisted.as_deref(), store.as_deref()) {
                    (Some(p), Some(store)) => {
                        if !loading {
                            let account = p.account_id;
                            let rx = store.call(move |r| r.load_bank(account));
                            commands.entity(player).try_insert(VaultLoading(Mutex::new(rx)));
                        }
                        if req != BankRequest::Open {
                            refuse(&mut tx, None, "the goblin is fetching your vault");
                        }
                    }
                    _ => {
                        commands.entity(player).try_insert(Vault::default());
                        tx.send::<ReliableChannel>(sync_of(&BankSnapshot::default(), req == BankRequest::Open, if req == BankRequest::Open { "" } else { "the goblin is fetching your vault" }));
                    }
                }
                continue;
            };
            if req == BankRequest::Open {
                tx.send::<ReliableChannel>(sync_of(&vault.0, true, ""));
                continue;
            }
            if persisted.as_deref().is_some_and(|p| !p.ready_for_craft()) {
                refuse(&mut tx, Some(&vault.0), "your belongings are still being fetched");
                continue;
            }
            let mut next = vault.0.clone();
            // rc78: the room the account's vault tier gives (`sinks`; `OPENHL_VAULT_TIERS=0`: `bank.max_stacks`).
            let room = persisted.as_deref().map_or(MAX_STACKS.get() as usize, |p| crate::sinks::vault_room_of(p.account_id));
            match apply(&req, &mut inv, &mut next, room) {
                Ok(bank_audit) => {
                    vault.0 = next.clone();
                    if let (Some(mut p), Some(store)) = (persisted, store.as_deref()) {
                        let change = crate::persist::take_inventory_change(&mut p, &inv, "bank");
                        let (a, c) = (p.account_id, p.character_id);
                        store.exec(move |r| {
                            if let Err(e) = r.commit_bank(a, c, change.as_ref().map(|(s, au)| (s, au.as_slice())), &next, &bank_audit, now()) {
                                error!("store: bank commit failed: {e:#}");
                            }
                        });
                    }
                    info!("bank: {who} {req:?} ok (vault {} g, {} stacks)", vault.0.gold, vault.0.items.len());
                    tx.send::<ReliableChannel>(sync_of(&vault.0, true, ""));
                    // rc77: the vault screen shows only refusals, so the fee is said where the desk line is.
                    if let Some(line) = fee_line(&req)
                        && let Ok(mut n) = notices.get_mut(link)
                    {
                        info!("bank: {who}: {line}");
                        n.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Progress, header: Txt::en("Gringotts"), text: Txt::en(line), have: 0, need: 0, quest: None });
                    }
                    inv_tx.send::<ReliableChannel>(inv.sync());
                }
                Err(why) => {
                    refuse(&mut tx, Some(&vault.0), why);
                    // rc78: a full vault says how to enlarge it (`sinks`).
                    if why == "your vault is full"
                        && crate::sinks::vault_tiers_enabled()
                        && let Ok(mut n) = notices.get_mut(link)
                    {
                        n.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Progress, header: Txt::en("Gringotts"), text: Txt::en(format!("Your vault holds {room} kinds of item. /vault expand makes room for more.")), have: 0, need: 0, quest: None });
                    }
                }
            }
        }
    }
}

/// A loaded vault goes on the body and to its owner.
fn finish_loads(mut commands: Commands, players: Query<(Entity, &VaultLoading, &ServerPlayer)>, mut links: Query<&mut MessageSender<BankSync>, With<ClientOf>>) {
    for (e, loading, sp) in &players {
        let got = loading.0.lock().map(|rx| rx.try_recv());
        let snap = match got {
            Ok(Ok(Ok(s))) => s,
            Ok(Err(mpsc::TryRecvError::Empty)) => continue,
            Ok(Ok(Err(err))) => {
                error!("bank: loading a vault failed: {err:#}");
                commands.entity(e).try_remove::<VaultLoading>();
                continue;
            }
            _ => {
                commands.entity(e).try_remove::<VaultLoading>();
                continue;
            }
        };
        if let Ok(mut tx) = links.get_mut(sp.link) {
            tx.send::<ReliableChannel>(sync_of(&snap, true, ""));
        }
        commands.entity(e).try_remove::<VaultLoading>().try_insert(Vault(snap));
    }
}

/// The banker's body at the counter (needs his HL look; without the install he is not drawn, the
/// counter still serves).
/// RC50 gate: the banker's facing from HL's `Locations.ZRot` (degrees), the same conversion
/// `population` uses for every NPC at an HL location (the plain negated yaw turned him 90 degrees).
fn banker_rot(zrot_deg: f32) -> Quat {
    let th = zrot_deg.to_radians();
    Quat::from_rotation_y(f32::atan2(-th.cos(), -th.sin()))
}

fn spawn_banker(mut commands: Commands, mut banker: ResMut<Banker>, look: Option<Res<BankerLook>>, settings: Res<ServerSettings>, rooms: Res<CellRooms>, timeline: Option<Res<LocalTimeline>>) {
    let (Some(feet), Some(look)) = (banker.counter, look) else { return };
    let rot = banker_rot(banker.yaw_deg);
    // RC50 gate: a non-zero tick, or clients treat him as never placed (`capture_snapshots` skips
    // tick 0) and never draw him. Standing crowd NPCs are stamped the same way, once.
    let tick = timeline.map_or(1, |t| t.tick().0.max(1));
    let body = feet + Vec3::Y * (FLOAT_HEIGHT + 0.05);
    let cell = settings.world.as_ref().and_then(|w| w.cell_at(body));
    let e = commands
        .spawn((
            Name::new("Goblin banker"),
            PlayerName(BANKER_NAME.get()),
            Npc { character: BANKER_ID.into(), activity: "Bank".into(), kind: NpcKind::Vendor, task: NpcTask::Idle, look: Some(look.0.clone()) },
            Appearance::default(),
            Transform::from_translation(body).with_rotation(rot),
            Position(body),
            Rotation(rot),
            LinearVelocity::ZERO,
            NetLoco { tick, grounded: true, ..default() },
            rooms.player_rooms(cell),
            Replicate::to_clients(NetworkTarget::All),
        ))
        .id();
    banker.entity = Some(e);
    info!("bank: the goblin banker stands at {} ({:.1}, {:.1}, {:.1})", BANKER_LOCATION.get(), feet.x, feet.y, feet.z);
}

/// The banker's HL look (`hlassets::export::cc` wire string).
#[derive(Resource)]
struct BankerLook(String);

pub struct BankPlugin {
    pub db: Option<std::path::PathBuf>,
    pub origin: [f32; 3],
    pub provider: Option<std::sync::Arc<hlassets::provider::Provider>>,
}

impl Plugin for BankPlugin {
    fn build(&self, app: &mut App) {
        let mut banker = Banker::default();
        if env_on("OPENHL_BANK") {
            let loc = BANKER_LOCATION.get();
            match self.db.as_deref().and_then(|db| rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()).and_then(|c| crate::wardrobe::hl_location(&c, &loc, self.origin)) {
                Some((at, yaw)) => (banker.counter, banker.yaw_deg) = (Some(at), yaw),
                None => warn!("bank: no HL location {loc}: the vault has no counter"),
            }
            if let Some(p) = &self.provider {
                match crate::population::load_named_looks(p, &[BANKER_ID.to_owned()]).remove(BANKER_ID) {
                    Some(l) => {
                        app.insert_resource(BankerLook(l));
                    }
                    None => warn!("bank: no HL look for {BANKER_ID}; the counter serves without a banker"),
                }
            }
        } else {
            info!("bank: off (OPENHL_BANK=0)");
        }
        app.insert_resource(banker).add_systems(Startup, spawn_banker).add_systems(Update, (handle_requests, finish_loads).chain());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banker_faces_like_population_npcs() {
        // population: yaw = atan2(-cos, -sin) of ZRot; ZRot 0 -> -90 degrees about +Y.
        let f = banker_rot(0.0) * Vec3::NEG_Z;
        assert!((f - Quat::from_rotation_y(-std::f32::consts::FRAC_PI_2) * Vec3::NEG_Z).length() < 1e-5, "{f}");
        let g = banker_rot(90.0) * Vec3::NEG_Z;
        assert!((g - Quat::from_rotation_y(std::f32::consts::PI) * Vec3::NEG_Z).length() < 1e-5, "{g}");
    }

    fn bag(money: u32, items: &[(&str, u32)]) -> Inventory {
        Inventory { money, items: items.iter().map(|(i, q)| ItemStack { id: (*i).to_owned(), qty: *q }).collect(), ..default() }
    }

    #[test]
    fn deposits_and_withdrawals_move_never_copy() {
        let mut inv = bag(500, &[("Wiggenweld", 3), ("BroomHouse", 1)]);
        let mut v = BankSnapshot::default();
        let a = apply(&BankRequest::Deposit { item: "Wiggenweld".into(), qty: 2 }, &mut inv, &mut v, 10).unwrap();
        assert_eq!((inv.qty("Wiggenweld"), v.items.clone()), (1, vec![("Wiggenweld".to_owned(), 2)]));
        assert_eq!((a[0].kind.as_str(), a[0].qty_delta), ("bank_deposit", 2));
        assert_eq!(apply(&BankRequest::Deposit { item: "Wiggenweld".into(), qty: 5 }, &mut inv, &mut v, 10), Err("not carried"));
        apply(&BankRequest::DepositGold(200), &mut inv, &mut v, 10).unwrap();
        assert_eq!((inv.money, v.gold), (300, 200));
        assert_eq!(apply(&BankRequest::DepositGold(301), &mut inv, &mut v, 10), Err("not enough galleons"));
        assert_eq!(apply(&BankRequest::WithdrawGold(201), &mut inv, &mut v, 10), Err("not enough galleons in your vault"));
        apply(&BankRequest::WithdrawGold(50), &mut inv, &mut v, 10).unwrap();
        // rc76 (A12): 1 % handling, at least 1 g, destroyed.
        let fee = withdraw_fee(50);
        assert_eq!(fee, if shared::social::env_on("OPENHL_BANK_FEE") { 1 } else { 0 });
        assert_eq!((inv.money, v.gold), (350 - fee, 150));
        apply(&BankRequest::Withdraw { item: "Wiggenweld".into(), qty: 2 }, &mut inv, &mut v, 10).unwrap();
        assert_eq!((inv.qty("Wiggenweld"), v.items.len()), (3, 0));
        assert_eq!(apply(&BankRequest::Withdraw { item: "Wiggenweld".into(), qty: 1 }, &mut inv, &mut v, 10), Err("not in your vault"));
        // A full vault takes more of what it holds, but no new item.
        apply(&BankRequest::Deposit { item: "Wiggenweld".into(), qty: 1 }, &mut inv, &mut v, 1).unwrap();
        assert_eq!(apply(&BankRequest::Deposit { item: "BroomHouse".into(), qty: 1 }, &mut inv, &mut v, 1), Err("your vault is full"));
        apply(&BankRequest::Deposit { item: "Wiggenweld".into(), qty: 1 }, &mut inv, &mut v, 1).unwrap();
        assert_eq!(v.items, vec![("Wiggenweld".to_owned(), 2)]);
        // Conservation: carried + banked is unchanged by any sequence.
        assert_eq!(inv.qty("Wiggenweld") + v.items[0].1, 3);
        assert_eq!(inv.money + v.gold + fee, 500);
        assert_eq!(withdraw_fee(1_000), if fee > 0 { 10 } else { 0 });
        // rc77: a fee is told (the vault screen shows only refusals); deposits and fee-free moves say nothing.
        if fee > 0 {
            assert_eq!(fee_line(&BankRequest::WithdrawGold(250)).as_deref(), Some("You withdraw 250 g. The goblins keep 2 g (1%, at least 1 g) for handling."));
        }
        assert!(fee_line(&BankRequest::DepositGold(250)).is_none());
    }

    #[test]
    fn reach_needs_a_counter_and_the_overland() {
        let b = Banker { counter: Some(Vec3::new(10.0, 0.0, 0.0)), ..default() };
        assert!(in_reach(&b, Some(Vec3::new(12.0, 0.0, 0.0))));
        assert!(!in_reach(&b, Some(Vec3::new(30.0, 0.0, 0.0))));
        assert!(!in_reach(&b, None));
        assert!(!in_reach(&Banker::default(), Some(Vec3::ZERO)));
    }

    /// Lore-loop §1: the agent's nameplate, and the desk line once a session.
    #[test]
    fn the_agent_says_where_his_desk_is_once() {
        assert_eq!(BANKER_NAME.get(), "Gringotts' Hogsmeade agent");
        let mut told = std::collections::HashSet::new();
        let (a, b) = (Entity::from_bits(7), Entity::from_bits(8));
        assert!(desk_line(&mut told, a).is_some_and(|l| l.contains("Honeydukes")));
        assert_eq!(desk_line(&mut told, a), None, "once a session");
        assert!(desk_line(&mut told, b).is_some());
    }

    #[test]
    fn bank_systems_initialise() {
        let mut app = App::new();
        app.insert_resource(Banker::default()).add_systems(Update, (handle_requests, finish_loads).chain());
        app.update();
    }

    fn default<T: Default>() -> T {
        T::default()
    }
}
