//! M8 persistence (docs/design/M8-persistence-accounts.md): the server's durable store.
//!
//! - [`Repo`]: the repository trait every durable read/write goes through (accounts, sessions,
//!   characters and their state, inventory, progress, shared world state, the audit log,
//!   backups). [`sqlite::SqliteRepo`] is today's only implementation (one SQLite file per
//!   server, WAL, versioned migrations); a Postgres one can slot in behind the same trait.
//! - [`Store`]: the **single writer**. One dedicated thread owns the repository; everything
//!   else sends it boxed jobs over a channel, FIFO. The 60 Hz simulation only ever enqueues
//!   ([`Store::exec`]) or polls a reply ([`Store::call`] + `try_recv`), so it never waits on
//!   disk; the auth endpoints' threads block on their reply (with a timeout). FIFO order is
//!   what makes "save the kicked session, then load the new one" correct without locks.

// Stream G: the Gringotts vault.
pub mod bank;
// Server hardening: `openhl-server db check` (a read-only health report).
pub mod check;
// Shared store: portable SQL over SQLite or Postgres (docs/design/shared-store.md).
pub mod db;
// Economy Stage F (migration 15): gear instances, craft skills, house projects (migration 21: their sized-for members).
pub mod crafts;
// Economy Stage E: the Gringotts Exchange, the shops' living stock, the commission board.
pub mod exchange;
// Character and account deletion (no schema change: delete, or clear who a row was about).
pub mod erase;
// Shared store: `openhl-server db export` (a portable SQLite copy of any store).
pub mod export;
// Economy Stage A: today's per-account book and the `/economy` reports.
pub mod economy;
// Economy Stage B: shared gathering nodes and multi-character inventory writes (`crate::gathering`).
pub mod nodes;
pub mod quests;
pub mod school;
// Social pass (migration 17): mentoring pacts, mentors' credit, the Crossed Wands standings.
pub mod social;
// Room of Requirement decorating (migration 18): conjured decor, learned recipes, guest rules.
pub mod ror;
// RC61 follow-ups (migration 19): rule B's night goods and the Vivarium's shed counts survive a restart.
pub mod night;
// Shared store phase 1: the Postgres backend (`PgRepo`).
pub mod pg;
// Shared store phase 3 (migration 20): the account lease, shared pots, the change feed, realm-local rows.
pub mod realm;
// Migration 22: an account's OpenHL account id (join tickets) and a session's bound address.
pub mod openhl;
pub mod sqlite;
// Economy Stage D: the trade window's and the Owl Post's rows (`crate::trade`, `crate::owlpost`).
pub mod trade;

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use bevy::prelude::*;
use serde::{Deserialize, Serialize};
use shared::appearance::Appearance;

/// Most characters a *dev* account may own (tests, offline play).
pub const MAX_CHARACTERS_PER_ACCOUNT: usize = 8;

/// Character slots of an account: 2 free, plus the membership slots (placeholder flag, 0..=3 —
/// payments come later); dev accounts keep the old test cap.
pub fn slot_limit(dev: bool, membership: u8) -> usize {
    if dev { MAX_CHARACTERS_PER_ACCOUNT } else { (shared::account::FREE_CHARACTER_SLOTS + membership.min(shared::account::MAX_MEMBERSHIP_SLOTS)) as usize }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountRow {
    pub id: i64,
    pub username: String,
    /// PHC string (`$argon2id$...`); `!` for dev accounts (never matches a password).
    pub pass_hash: String,
    pub imported: bool,
    pub dev: bool,
    /// The OpenHL account (a join ticket's `sub`) this account is bound to, if any (migration 22).
    pub sub: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRow {
    pub id: i64,
    pub account_id: i64,
    pub expires: i64,
    pub revoked: bool,
    /// The peer address a ticket session was issued to (its tokens work only from there; migration 22).
    pub bind_ip: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CharacterRow {
    pub id: i64,
    pub account_id: i64,
    pub name: String,
    pub appearance: Appearance,
}

/// Position / vitals / meter / playtime (saved every ~30 s, on logout, world change and
/// shutdown). `feet` is in the frame of `world` (`"overland"` or `"dungeon:<key>"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CharState {
    pub world: String,
    pub feet: [f32; 3],
    pub yaw: f32,
    pub hp: f32,
    pub mana: f32,
    pub ancient: f32,
    pub playtime_s: f64,
}

/// Gold + carried stacks + equipped `GearID`s (per `GearSlot::ALL`) + gear instances (economy
/// Stage F: `gear_instances`, written with the stacks by every inventory writer).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct InvSnapshot {
    pub money: u32,
    pub items: Vec<(String, u32)>,
    pub equipped: [Option<String>; 6],
    #[serde(default)]
    pub gear: Vec<shared::inventory::GearInst>,
}

impl InvSnapshot {
    /// Every item's total count, carried + worn (equipping moves, it doesn't create).
    pub fn totals(&self) -> std::collections::BTreeMap<String, i64> {
        let mut m = std::collections::BTreeMap::new();
        for (id, q) in &self.items {
            *m.entry(id.clone()).or_insert(0) += *q as i64;
        }
        for id in self.equipped.iter().flatten() {
            *m.entry(id.clone()).or_insert(0) += 1;
        }
        // Economy Stage F: a carried instance is one more of its `GearID` (a worn one is in `equipped`),
        // so binding or upgrading a piece moves it without creating or destroying anything.
        for g in self.gear.iter().filter(|g| !g.worn) {
            *m.entry(g.id.clone()).or_insert(0) += 1;
        }
        m
    }
}

/// One audit row (item/gold movements; anti-dupe forensics).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditEntry {
    pub kind: String,
    pub item_id: Option<String>,
    pub qty_delta: i64,
    pub gold_delta: i64,
    pub detail: String,
}

/// One character of an account's play summary. `placed`: it has a saved position in the world
/// (`character_state` with coordinates: written only once it has been in the world); `updated`
/// is that row's last save (Unix s).
#[derive(Clone, Debug, PartialEq)]
pub struct CharSummaryRow {
    pub name: String,
    pub house: Option<String>,
    pub year: Option<i64>,
    pub combat_level: Option<i64>,
    pub gold: Option<i64>,
    pub playtime_s: f64,
    pub updated: Option<i64>,
    pub placed: bool,
}

impl CharSummaryRow {
    /// Has played here: has been in the world (a saved position) for at least a second of play time.
    pub fn played(&self) -> bool {
        self.placed && self.playtime_s >= 1.0
    }
}

/// Everything a joining character needs.
#[derive(Clone, Debug)]
pub struct CharacterSave {
    pub row: CharacterRow,
    /// `None`: never placed in the world yet (spawn at the start).
    pub state: Option<CharState>,
    /// `None`: never saved (the game's starting purse applies).
    pub inventory: Option<InvSnapshot>,
    /// (object id, kind, display name).
    pub collectibles: Vec<(String, String, Option<String>)>,
    pub floo: Vec<String>,
    /// (chest id, rolled items).
    pub chests: Vec<(String, Vec<String>)>,
    /// Economy integrity: the account was paid a starting purse already (`economy::START_CLAIM`).
    pub start_paid: bool,
}

/// The durable store's operations (see the module doc). `Err` = a storage failure; a
/// user-facing refusal (name taken...) is an inner `Err(String)`.
pub trait Repo: Send {
    // -- accounts & sessions --
    fn create_account(&mut self, username: &str, pass_hash: &str, now: i64) -> anyhow::Result<Result<AccountRow, String>>;
    fn account_by_name(&mut self, username: &str) -> anyhow::Result<Option<AccountRow>>;
    fn account_by_id(&mut self, id: i64) -> anyhow::Result<Option<AccountRow>>;
    /// The passwordless account a dev-mode (`--auth dev`) name plays under.
    fn dev_account(&mut self, name: &str, now: i64) -> anyhow::Result<AccountRow>;
    fn touch_login(&mut self, account: i64, now: i64) -> anyhow::Result<()>;
    /// Marks the account imported; `false` if it already was.
    fn mark_imported(&mut self, account: i64) -> anyhow::Result<bool>;
    fn create_session(&mut self, account: i64, refresh_hash: &[u8; 32], now: i64, expires: i64) -> anyhow::Result<i64> {
        self.create_session_bound(account, refresh_hash, now, expires, None)
    }
    /// A session whose tokens work only from `bind_ip` (a join-ticket sign-in; `None`: anywhere).
    fn create_session_bound(&mut self, account: i64, refresh_hash: &[u8; 32], now: i64, expires: i64, bind_ip: Option<&str>) -> anyhow::Result<i64>;
    /// The account bound to OpenHL account `sub` (migration 22).
    fn account_by_sub(&mut self, sub: &str) -> anyhow::Result<Option<AccountRow>>;
    /// The rewards address the account's last join ticket carried (migration 23; `auth::wallet`).
    fn account_wallet(&mut self, account: i64) -> anyhow::Result<Option<String>>;
    /// Stores (or with `None` clears) that address.
    fn set_account_wallet(&mut self, account: i64, wallet: Option<&str>) -> anyhow::Result<()>;
    /// A new account bound to OpenHL account `sub` under `username`, with no password. `Ok(Err(why))`: the
    /// name (or the sub) is taken.
    fn create_linked_account(&mut self, username: &str, sub: &str, now: i64) -> anyhow::Result<Result<AccountRow, String>>;
    /// Binds the existing local `account` to OpenHL account `sub` (a claim): its password and recovery code
    /// are cleared, its sessions end, and it is renamed to `rename` when that name is free. `Ok(Err(why))`:
    /// already bound, a dev account, or `sub` already has an account here.
    fn link_account(&mut self, account: i64, sub: &str, rename: Option<&str>) -> anyhow::Result<Result<(), String>>;
    fn session_by_refresh(&mut self, refresh_hash: &[u8; 32]) -> anyhow::Result<Option<SessionRow>>;
    fn session(&mut self, id: i64) -> anyhow::Result<Option<SessionRow>>;
    fn revoke_session(&mut self, id: i64) -> anyhow::Result<()>;
    fn revoke_all_sessions(&mut self, account: i64) -> anyhow::Result<()>;
    /// M11: a new password hash (the caller revokes the sessions).
    fn set_password(&mut self, account: i64, pass_hash: &str) -> anyhow::Result<()>;
    /// M11: the argon2 hash of the account's recovery code, if it has one.
    fn recovery_hash(&mut self, account: i64) -> anyhow::Result<Option<String>>;
    fn set_recovery_hash(&mut self, account: i64, hash: &str) -> anyhow::Result<()>;
    /// Deletes the account, its sessions and characters and everything keyed by them ([`erase`]). With
    /// `keep_name` (a banned account) the account row stays, locked, holding only its username. `None`: no such account.
    fn delete_account(&mut self, account: i64, keep_name: bool) -> anyhow::Result<Option<erase::Erased>>;

    // -- characters --
    fn list_characters(&mut self, account: i64) -> anyhow::Result<Vec<CharacterRow>>;
    fn character(&mut self, id: i64) -> anyhow::Result<Option<CharacterRow>>;
    /// Creates `name` (or, if this account already owns it, replaces its appearance).
    fn save_character(&mut self, account: i64, name: &str, appearance: &Appearance, now: i64) -> anyhow::Result<Result<i64, String>>;
    /// Deletes the account's character `name` (and, by cascade, all its state; its letters, item and gold
    /// record and trades lose who it was, [`erase`]); `false` if it has none.
    fn delete_character(&mut self, account: i64, name: &str) -> anyhow::Result<bool>;
    /// M11: renames the account's character `name` to `new_name`, unless its id is in `online`.
    /// `Ok(Err(why))` for a refusal (no such character, online, invalid or taken name).
    fn rename_character(&mut self, account: i64, name: &str, new_name: &str, online: &std::collections::HashSet<i64>) -> anyhow::Result<Result<(), String>>;
    /// Extra character slots a membership unlocked (placeholder flag, default 0).
    fn membership_slots(&mut self, account: i64) -> anyhow::Result<u8>;
    fn set_appearance(&mut self, character: i64, appearance: &Appearance) -> anyhow::Result<()>;
    fn load_character(&mut self, character: i64) -> anyhow::Result<Option<CharacterSave>>;
    /// The account's characters as `GET /v1/me/summary` shows them (read only: touches nothing).
    fn account_summary(&mut self, account: i64) -> anyhow::Result<Vec<CharSummaryRow>>;

    // -- per-character state --
    fn save_state(&mut self, character: i64, state: &CharState, now: i64) -> anyhow::Result<()>;
    /// Replaces the inventory and writes the audit rows, in one transaction.
    fn save_inventory(&mut self, account: i64, character: i64, inv: &InvSnapshot, audit: &[AuditEntry], now: i64) -> anyhow::Result<()>;
    fn add_collectible(&mut self, character: i64, id: &str, kind: &str, name: Option<&str>, now: i64) -> anyhow::Result<()>;
    fn add_floo(&mut self, character: i64, names: &[String], now: i64) -> anyhow::Result<()>;
    /// Records a chest's per-player roll (+ an audit row); `false` if already claimed.
    fn add_chest_claim(&mut self, account: i64, character: i64, chest: &str, items: &[String], now: i64) -> anyhow::Result<bool>;

    // -- shared world, audit, maintenance --
    fn world_state(&mut self) -> anyhow::Result<Vec<(String, String)>>;
    fn set_world_state(&mut self, key: &str, value: Option<&str>, now: i64) -> anyhow::Result<()>;
    /// Lore-loop §4-5: a character's inventory and audit rows and one `world_state` row, in one transaction
    /// (a Relief Fund gift and its pot; a Market Day crowd sale and the day's crowd book).
    fn commit_with_state(&mut self, account: i64, character: i64, inv: (&InvSnapshot, &[AuditEntry]), key: &str, value: &str, now: i64) -> anyhow::Result<()>;
    /// Shared store phase 3: a character's inventory and one `world_state` row changed by `f` under the key's
    /// lock, in one transaction (read-modify-write safe across realms): `f` gets the stored value and returns
    /// the value to store and any letters to send with it (a refund of what the row had no room for).
    /// Returns the value stored.
    fn update_with_state(&mut self, account: i64, character: i64, inv: (&InvSnapshot, &[AuditEntry]), key: &str, f: &mut dyn FnMut(Option<&str>) -> (String, Vec<trade::MailRow>), now: i64) -> anyhow::Result<String>;
    /// Lore-loop §7: one `world_state` row changed by `f` under the key's lock (read-modify-write safe across
    /// realms): `f` gets the stored value and returns the value to store, or `None` to leave it. Returns the
    /// value stored afterwards.
    fn update_world_state(&mut self, key: &str, f: &mut dyn FnMut(Option<&str>) -> Option<String>, now: i64) -> anyhow::Result<Option<String>>;
    /// Shared store phase 3: these `meta` rows written only where absent, under one lock (two realms booting
    /// on an empty store agree on one session key and one TLS pair); returns the rows as stored.
    fn meta_once(&mut self, rows: &[(&str, Vec<u8>)]) -> anyhow::Result<Vec<Vec<u8>>>;
    /// A random secret of `len` bytes, created on first use and kept in the store.
    fn secret(&mut self, key: &str, len: usize) -> anyhow::Result<Vec<u8>>;
    fn meta(&mut self, key: &str) -> anyhow::Result<Option<Vec<u8>>>;
    fn set_meta(&mut self, key: &str, value: &[u8]) -> anyhow::Result<()>;
    /// A consistent online copy of the whole store at `path` (WAL-safe).
    fn backup_to(&mut self, path: &Path) -> anyhow::Result<()>;
    /// Folds the WAL back into the main file (clean shutdown).
    fn checkpoint(&mut self) -> anyhow::Result<()>;

    // -- potions, gathering & beasts (docs/design/potions-gathering.md) --
    /// A character's timed jobs and captured beasts.
    fn load_crafting(&mut self, character: i64) -> anyhow::Result<CraftSave>;
    /// One transaction: the inventory (if given) + its audit rows + the job / beast changes, so
    /// ingredients are never spent without the brew existing (or a brew collected twice).
    /// Returns the ids of beasts added by [`CraftOp::AddBeast`], in order.
    fn commit_craft(&mut self, account: i64, character: i64, inv: Option<&InvSnapshot>, audit: &[AuditEntry], ops: &[CraftOp], now: i64) -> anyhow::Result<Vec<i64>>;

    // -- school life (docs/design/progression.md, `store::school`) --
    /// A character's school record (counters as of `now`); touches its "active" stamp.
    fn load_school(&mut self, character: i64, now: i64) -> anyhow::Result<school::SchoolSave>;
    /// One transaction: the inventory (if given, with its audit rows) + every school op. Returns
    /// the ids of the discipline / detention rows inserted, in order.
    fn commit_school(&mut self, account: i64, character: i64, inv: Option<(&InvSnapshot, &[AuditEntry])>, ops: &[school::SchoolOp], now: i64) -> anyhow::Result<Vec<i64>>;
    /// The House Cup of `term`: (house, counted points, active members).
    fn house_totals(&mut self, term: i64) -> anyhow::Result<school::HouseTotals>;
    /// Lore-loop §7: each character's counted house points of `term` (the prefects' pick).
    fn term_points(&mut self, term: i64, characters: &[i64]) -> anyhow::Result<Vec<(i64, i64)>>;

    // -- quests, achievements, collections (docs/design/rp-loop.md, `store::quests`) --
    /// A character's quest rows, counters, tracked quest and title, plus the backfill counts.
    fn load_quests(&mut self, character: i64) -> anyhow::Result<quests::QuestSave>;
    /// One transaction of quest ops (idempotent upserts).
    fn commit_quests(&mut self, character: i64, ops: &[quests::QuestOp], now: i64) -> anyhow::Result<()>;

    // -- combat feel (docs/design/combat-feel.md) --
    /// A character's spell loadout: (active set, the 16 comma-separated spell keys).
    fn load_loadout(&mut self, character: i64) -> anyhow::Result<Option<(u8, String)>>;
    fn save_loadout(&mut self, character: i64, active: u8, slots: &str, now: i64) -> anyhow::Result<()>;

    // -- stream G: the Gringotts vault (`store::bank`, `crate::bank`) --
    /// An account's vault (empty if it never used one).
    fn load_bank(&mut self, account: i64) -> anyhow::Result<bank::BankSnapshot>;
    /// One transaction: the character's inventory (if given, with its audit rows) + the whole vault +
    /// the vault's audit rows.
    fn commit_bank(&mut self, account: i64, character: i64, inv: Option<(&InvSnapshot, &[AuditEntry])>, bank: &bank::BankSnapshot, bank_audit: &[AuditEntry], now: i64) -> anyhow::Result<()>;

    // -- economy Stage A (`store::economy`, `crate::economy`) --
    /// Every account's book for UTC day `day` (`economy_daily`).
    fn load_economy_day(&mut self, day: i64) -> anyhow::Result<Vec<(i64, crate::economy::DayRow)>>;
    /// Upserts one account's book for `day` (and drops books older than a week).
    fn save_economy_day(&mut self, account: i64, day: i64, buyback_g: u32, purse: &str) -> anyhow::Result<()>;
    /// Every chest claim id of the account's characters (chest coin once per account).
    fn account_chest_ids(&mut self, account: i64) -> anyhow::Result<Vec<String>>;
    /// Economy integrity (migration 16): records a one-time claim of the account; `false` if it had it.
    fn claim_account(&mut self, account: i64, claim: &str, now: i64) -> anyhow::Result<bool>;
    /// `/economy report`: gold by audit kind and by Year since `since`.
    fn economy_report(&mut self, since: i64) -> anyhow::Result<economy::EconReport>;
    /// `/economy player <name>`: every character of that name, its gold by kind since `since` and
    /// its account's book for `day`.
    fn economy_player(&mut self, name: &str, since: i64, day: i64) -> anyhow::Result<economy::PlayerEcon>;

    // -- economy Stage D: trade window and Owl Post (`store::trade`, `crate::trade`, `crate::owlpost`) --
    /// One transaction: the `trades` row (its id is the idempotency key: a repeat fails and writes
    /// nothing) + both characters' inventories and audit rows.
    fn commit_trade(&mut self, trade: &trade::TradeCommit, now: i64) -> anyhow::Result<()>;
    /// A character by name (case-insensitive) and how many letters wait for it.
    fn mail_recipient(&mut self, name: &str) -> anyhow::Result<Option<trade::Recipient>>;
    /// One transaction: a mail op + the character's inventory (if given, with its audit rows).
    /// `Ok(false)`: the letter wasn't there to collect / return; nothing was written.
    fn commit_mail(&mut self, account: i64, character: i64, inv: Option<(&InvSnapshot, &[AuditEntry])>, op: &trade::MailOp, now: i64) -> anyhow::Result<bool>;
    /// A character's delivered, uncollected letters.
    fn load_inbox(&mut self, character: i64, now: i64) -> anyhow::Result<Vec<trade::MailRow>>;
    /// Newly arrived letters for these characters, (recipient, sender name); marks them announced.
    fn mail_due(&mut self, characters: &[i64], now: i64) -> anyhow::Result<Vec<(i64, String)>>;
    /// Returns every expired letter to its sender (arriving at `deliver_at`) and prunes old
    /// collected rows; the number returned.
    fn expire_mail(&mut self, deliver_at: i64, now: i64, prune_before: i64) -> anyhow::Result<u32>;
    /// The Owl Post's escrow (uncollected letters' galleons and items).
    fn mail_escrow(&mut self) -> anyhow::Result<trade::Escrow>;

    // -- economy Stage B: shared gathering nodes (`store::nodes`, `crate::gathering`) --
    /// Every shared node that isn't full: (node id, stock, next regrowth Unix s).
    fn load_node_state(&mut self) -> anyhow::Result<Vec<(u64, u8, i64)>>;
    /// One transaction: upserts each `Some((stock, next_regrow_at))`, deletes each `None` (full).
    fn save_node_state(&mut self, rows: &[(u64, Option<(u8, i64)>)]) -> anyhow::Result<()>;
    /// One transaction: several characters' inventories with their audit rows (a Contested
    /// knock-out's purse and material share move between two characters).
    fn commit_inventories(&mut self, sides: &[nodes::InvCommit], now: i64) -> anyhow::Result<()>;

    // -- economy Stage E (`store::exchange`, `crate::economy::exchange`, `crate::economy::stock`, `crate::quests::commissions`) --
    /// One transaction: an order placed (with the placer's inventory), the resting orders it matched,
    /// the fills, the Owl Post deliveries and the tax rows; or a cancel / expiry (no inventory). With an
    /// intent (shared store phase 3) the matching is worked out against the stored book; `Ok(false)`: it
    /// differed from the realm's guess (its cached book is stale).
    fn commit_exchange(&mut self, c: &exchange::ExchangeCommit, now: i64) -> anyhow::Result<bool>;
    /// Every open order (the book at startup).
    fn load_open_orders(&mut self) -> anyhow::Result<Vec<exchange::OrderRow>>;
    /// Fills since this Unix time (the price history at startup).
    fn load_fills_since(&mut self, since: i64) -> anyhow::Result<Vec<exchange::FillRow>>;
    /// The Exchange's escrow (open orders) and the galleons it destroyed (fees, taxes).
    fn exchange_escrow(&mut self) -> anyhow::Result<exchange::Escrow>;
    /// Drops closed orders and fills older than this.
    fn prune_exchange(&mut self, before: i64) -> anyhow::Result<()>;
    /// An item's daily trading since this UTC day.
    fn price_history(&mut self, item: &str, since_day: i64) -> anyhow::Result<Vec<exchange::HistoryRow>>;
    fn load_vendor_stock(&mut self) -> anyhow::Result<Vec<exchange::StockRow>>;
    /// One transaction: upserts each shop line's stock.
    fn save_vendor_stock(&mut self, rows: &[exchange::StockRow]) -> anyhow::Result<()>;
    /// Shared store phase 3: one transaction: each line's trades merged into its stored stock (`exchange::sync_stock`);
    /// returns the lines other realms wrote since `since`.
    fn sync_vendor_stock(&mut self, changes: &[exchange::StockDelta], since: i64, now: i64) -> anyhow::Result<Vec<exchange::StockRow>>;
    /// The day's commission board, its book (and yesterday's), and each account's deliveries.
    fn load_commissions(&mut self, day: i64) -> anyhow::Result<exchange::Board>;
    /// Posts a day's board and budget (existing rows are kept).
    fn post_commissions(&mut self, day: &exchange::CommissionDay, rows: &[exchange::CommissionRow]) -> anyhow::Result<()>;
    /// Adds active player-seconds to a day's book.
    fn add_active_time(&mut self, day: i64, secs: i64) -> anyhow::Result<()>;
    /// One transaction: a delivery to a commission (`false`: the order is full or the budget spent).
    fn deliver_commission(&mut self, d: &exchange::Delivery, now: i64) -> anyhow::Result<bool>;
    /// Shared store phase 3: a delivery's units and galleons reserved on the stored board before the realm pays
    /// (`false`: no room, nothing written); `undo`: a reservation given back. The inventory is not written.
    fn reserve_commission(&mut self, d: &exchange::Delivery, undo: bool) -> anyhow::Result<bool>;

    // -- economy Stage F (`store::crafts`, `crate::school::house` projects) --
    /// Every house's project row of a term.
    fn load_projects(&mut self, term: i64) -> anyhow::Result<Vec<crafts::ProjectRow>>;
    /// rc130: one transaction: each house's project of the term started with its active members counted now
    /// (`crafts::start_projects`; existing rows kept), then every row of the term.
    fn start_projects(&mut self, term: i64, project: &str, since: i64, houses: &[(String, i64)]) -> anyhow::Result<Vec<crafts::ProjectRow>>;
    /// One transaction: a donation with the donor's inventory (`Some(contributors)`: it completed
    /// the project and their titles are written).
    fn donate_project(&mut self, d: &crafts::Donation, now: i64) -> anyhow::Result<Option<Vec<i64>>>;

    // -- social pass (`store::social`, `crate::groups`) --
    /// Every mentoring pact, mentor's credit, paid mentee milestone and Crossed Wands row.
    fn load_social(&mut self) -> anyhow::Result<social::SocialSave>;
    /// One transaction of social ops.
    fn commit_social(&mut self, ops: &[social::SocialOp], now: i64) -> anyhow::Result<()>;

    // -- Room of Requirement decorating (`store::ror`, `crate::ror`) --
    /// A character's Room: its decor, learned recipes and guest rule.
    fn load_decor(&mut self, character: i64) -> anyhow::Result<ror::DecorSave>;
    /// One transaction: the inventory (if given, with its audit rows) + every decor op.
    fn commit_decor(&mut self, account: i64, character: i64, inv: Option<(&InvSnapshot, &[AuditEntry])>, ops: &[ror::DecorOp], now: i64) -> anyhow::Result<()>;

    // -- RC61 follow-ups (`store::night`, `crate::contraband`) --
    /// Every character's tracked night goods (tonight's haul, the smuggler's goods): (character, kind,
    /// item, units). Written by [`school::SchoolOp::NightGoods`] / [`CraftOp::NightGoods`].
    fn load_night_goods(&mut self) -> anyhow::Result<Vec<night::NightRow>>;
    /// The curfew ended: forgets every character's night goods.
    fn clear_night_goods(&mut self) -> anyhow::Result<()>;

    // -- shared store, phase 3 (`store::realm`, docs/design/shared-store.md) --
    /// The realm this store speaks for (`""`: a store of one realm).
    fn realm(&self) -> String;
    /// Registers this realm on a shared store; its slot (1..=255) keeps the ids it mints apart.
    fn register_realm(&mut self, now: i64) -> anyhow::Result<u32>;
    /// A join takes the account's lease for this realm (`Ok(Err("<name> is in <realm>"))`: another holds it).
    fn take_lease(&mut self, account: i64, character: i64, now: i64) -> anyhow::Result<Result<(), String>>;
    /// Renews these accounts' leases; returns those another realm holds now.
    fn renew_leases(&mut self, accounts: &[i64], now: i64) -> anyhow::Result<Vec<i64>>;
    /// A logout gives the account's lease back.
    fn release_lease(&mut self, account: i64) -> anyhow::Result<()>;
    /// A clean stop (or a start after a crash) gives back every lease this realm holds.
    fn release_realm_leases(&mut self) -> anyhow::Result<usize>;
    /// "<name> is in <realm>" while another realm holds the account.
    fn lease_holder(&mut self, account: i64, now: i64) -> anyhow::Result<Option<String>>;
    /// One atomic draw on a shared pot (see `realm::draw`): the pot's total and the account's share after it,
    /// or `None` (nothing written) past a cap.
    fn draw_pot(&mut self, key: &str, account: i64, amount: i64, cap_total: i64, cap_account: i64) -> anyhow::Result<Option<(i64, i64)>>;
    /// A pot's rows: (account, paid), the total under account 0.
    fn load_pot(&mut self, key: &str) -> anyhow::Result<Vec<(i64, i64)>>;
    /// Every other realm's change counters: (topic, realm, seq).
    fn changes(&mut self) -> anyhow::Result<Vec<(String, String, i64)>>;

    // -- shared store, phase 6a (outages; `Store`'s writer) --
    /// The database connection is gone (never, for a local file).
    fn lost(&self) -> bool {
        false
    }
    /// A statement of the work in hand failed because the connection went away.
    fn dropped(&self) -> bool {
        false
    }
    /// A fresh connection in place of a lost one.
    fn reconnect(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
    /// After a reconnect: whether the COMMIT the drop cut off landed (`None`: nothing was in doubt).
    fn in_doubt(&mut self) -> anyhow::Result<Option<bool>> {
        Ok(None)
    }
    /// Renews this realm's leases first when one may be near its end (`realm::guard`); how many were lost.
    fn lease_guard(&mut self, _now: i64) -> anyhow::Result<usize> {
        Ok(0)
    }
    /// Tests: this connection's Postgres backend (to terminate it).
    #[cfg(test)]
    fn backend_pid(&mut self) -> anyhow::Result<i64> {
        anyhow::bail!("not a Postgres store")
    }
}

/// One timed job row (`craft_jobs`): a brew (`brew:<station>`), a pot (`pot:<station>`) or a
/// harvest node regrowing for this character (`node:<id>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobRow {
    pub slot: String,
    /// `brew`, `grow`, `node`; economy Stage C: `gen` (a generator), `breed` (an offspring).
    pub kind: String,
    pub item: String,
    pub qty: u32,
    pub started: i64,
    pub ready_at: i64,
    /// Economy Stage C (migration 13): harvests a pot gives after this one (-1: no limit).
    pub left: i32,
    /// Economy Stage C: Fertiliser spread on this cycle.
    pub fertilised: bool,
}

impl Default for JobRow {
    fn default() -> Self {
        JobRow { slot: String::new(), kind: String::new(), item: String::new(), qty: 0, started: 0, ready_at: 0, left: -1, fertilised: false }
    }
}

/// One captured beast (`beasts`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct BeastRow {
    pub id: i64,
    pub species: String,
    pub variant: u8,
    pub captured_at: i64,
    pub byproduct_at: i64,
    /// Economy Stage C (migration 13): fed for the cycle ending at this time.
    pub fed_until: i64,
    /// Economy Stage C: brushed recently enough until this time.
    pub brushed_until: i64,
    /// RC61 follow-ups (migration 19): shed hair collections on UTC day `shed_day` (`crate::vivarium`).
    pub shed_day: i64,
    pub shed_count: u32,
}

/// Economy Stage C (migration 13): a character's Vivarium book.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct VivRow {
    pub licence: bool,
    /// Dung from collections, waiting for the Composter.
    pub dung: u32,
    /// Pen expansions bought, `<biome>:<n>` comma-separated.
    pub pens: String,
}

/// Everything [`Repo::load_crafting`] returns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CraftSave {
    pub jobs: Vec<JobRow>,
    pub beasts: Vec<BeastRow>,
    /// Economy Stage C: the Room of Requirement plot (tier, rent paid until).
    pub plot: Option<(u8, i64)>,
    /// Economy Stage C: the generators conjured (HL ids).
    pub generators: Vec<String>,
    pub vivarium: VivRow,
    /// Economy Stage F (migration 15): craft skills and mastery.
    pub skills: Vec<crafts::SkillRow>,
}

/// A change inside [`Repo::commit_craft`]'s transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CraftOp {
    PutJob(JobRow),
    DeleteJob(String),
    /// Prune this kind's rows that ended by `before` (expired node regrowth).
    DeleteExpired { kind: String, before: i64 },
    /// `id` is minted by the caller (Unix time + a counter), so no round trip is needed.
    AddBeast { id: i64, species: String, variant: u8, captured_at: i64, byproduct_at: i64 },
    BeastByproductAt { id: i64, at: i64 },
    // -- economy Stage C (migration 13) --
    /// A beast's production timer and needs.
    BeastNeeds { id: i64, byproduct_at: i64, fed_until: i64, brushed_until: i64 },
    /// The Room of Requirement plot's tier and rent.
    SetPlot { tier: u8, paid_until: i64 },
    /// A generator conjured (HL id).
    AddGenerator(String),
    /// The Vivarium book (licence, dung, pens).
    SetVivarium(VivRow),
    // -- economy Stage F (migration 15) --
    /// A craft skill's points and mastery.
    Skill(crafts::SkillRow),
    // -- RC61 follow-ups (migration 19, `store::night`) --
    /// Units of `item` noted as a character's night goods (`kind` 'haul': a moonlit pick).
    NightGoods { kind: String, item: String, qty: u32 },
    /// A shedding beast's collections on UTC day `day`.
    BeastShed { id: i64, day: i64, count: u32 },
    /// rc124: a beast let go (`/room release`): its row, and so its pen, is gone.
    DeleteBeast { id: i64 },
}

/// What a job hands back after a run: its answer, delivered only once the run counts (phase 6a: a run the
/// database dropped is run again after the reconnect and its first answer thrown away).
type Deliver = Box<dyn FnOnce() + Send>;
/// A queued job's body: runs (again, when `retry`) and hands back its delivery.
type Run = Box<dyn FnMut(&mut dyn Repo) -> Deliver + Send>;

struct Job {
    /// Names the job in outage logs ("character state", "inventory", ...).
    what: &'static str,
    run: Run,
    /// Run again after a reconnect when the database dropped during it (every queued job but the blocking
    /// calls, whose callers have their own timeout).
    retry: bool,
}

enum Msg {
    Run(Job),
    Stop,
}

/// Phase 6a: what a money action answers while the database is unreachable.
pub const LEDGERS_CLOSED: &str = "The ledgers are closed for a moment. Try again shortly.";

/// `OPENHL_STORE_OUTAGE=0`: no reconnect, retry, boot wait, closed ledgers or outage stop (phase 5's behaviour:
/// a job the database drops fails, and so does every later one).
pub fn outage_handling() -> bool {
    shared::social::env_on("OPENHL_STORE_OUTAGE")
}

/// A job running longer than this on a shared store counts as the database being unreachable (a network that
/// went silent: the keepalives need a few more seconds to say so).
const STALL: Duration = Duration::from_secs(10);

/// Phase 6a: the store's health, shared by the writer thread and every handle.
#[derive(Default)]
pub struct Health {
    /// Since when the writer can't reach the database (`None`: it can).
    down_since: Mutex<Option<Instant>>,
    /// Since when the job running now has been running.
    busy_since: Mutex<Option<Instant>>,
    /// Jobs queued on the writer and not finished.
    queued: AtomicUsize,
    /// While the database is unreachable the writer stops waiting for it at this instant (a stop's flush).
    give_up_at: Mutex<Option<Instant>>,
    /// Jobs never written (the database didn't come back before the give-up).
    dropped: AtomicUsize,
    /// Times the database went away.
    outages: AtomicUsize,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Health {
    /// The database just went (or still is) away: since when.
    fn mark_down(&self) -> Instant {
        let mut d = lock(&self.down_since);
        *d.get_or_insert_with(|| {
            self.outages.fetch_add(1, Ordering::Relaxed);
            warn!("store: the database is unreachable; holding {} queued job(s) in order and reconnecting", self.queued.load(Ordering::Relaxed));
            Instant::now()
        })
    }

    fn mark_up(&self) {
        *lock(&self.down_since) = None;
    }

    fn busy(&self, on: bool) {
        *lock(&self.busy_since) = on.then(Instant::now);
    }

    fn given_up(&self) -> bool {
        lock(&self.give_up_at).is_some_and(|g| Instant::now() >= g)
    }
}

/// Handle to the single writer thread (cheap to clone; see the module doc).
#[derive(Resource, Clone)]
pub struct Store {
    tx: mpsc::Sender<Msg>,
    /// Shared store: the auth endpoints' own lane (a second connection and thread), so logins never
    /// queue behind a burst of saves. Only a Postgres store has one; SQLite keeps its single writer.
    auth: Option<mpsc::Sender<Msg>>,
    health: Arc<Health>,
}

/// The writer thread's join handle (`main` keeps it to flush on shutdown), and the auth lane's.
#[derive(Resource)]
pub struct StoreThread {
    writer: Option<(JoinHandle<()>, mpsc::Sender<Msg>)>,
    auth: Option<(JoinHandle<()>, mpsc::Sender<Msg>)>,
    health: Arc<Health>,
}

impl Store {
    /// Opens (creating/migrating) the store at `path` and starts its writer thread: a SQLite file, or
    /// a Postgres database when `path` is a `postgres://` URL (shared store, docs/design/shared-store.md).
    /// Phase 6a: a Postgres store that can't be reached yet is waited for (retrying with backoff, logged), so a
    /// realm started while the database is down starts once it is back; a refusal (bad password, schema,
    /// certificate) still fails at once.
    pub fn open(path: &Path) -> anyhow::Result<(Store, StoreThread)> {
        let loc = path.to_string_lossy();
        if pg::is_url(&loc) {
            // Shared store phase 3: a Postgres store speaks for one realm (its lease, its channel's rows, its ids).
            let realm = realm::configured_id().ok_or_else(|| anyhow::anyhow!("a Postgres store is shared by realms: set OPENHL_REALM_ID (or OPENHL_SERVER_NAME) to this realm's name"))?;
            let (repo, auth) = until_reachable("opening the shared store", || {
                let mut repo = pg::PgRepo::connect(&loc)?;
                repo.set_realm(&realm)?;
                let slot = repo.register_realm(now())?;
                realm::set_slot(slot);
                // Leases this realm still holds are a crash's: nobody is in this realm yet.
                let freed = repo.release_realm_leases()?;
                bevy::log::info!("store: realm \"{realm}\" (slot {slot}) on the shared store{}", if freed > 0 { format!("; {freed} stale lease(s) given back") } else { String::new() });
                let mut auth = pg::PgRepo::connect(&loc)?;
                auth.set_realm(&realm)?;
                Ok((repo, auth))
            })?;
            return Ok(Self::spawn_with_auth(Box::new(repo), Some(Box::new(auth))));
        }
        Ok(Self::spawn(Box::new(sqlite::SqliteRepo::open(path)?)))
    }

    /// Shared store: other realms write this store too (a Postgres store), so caches refresh from it.
    pub fn shared(&self) -> bool {
        self.auth.is_some()
    }

    pub fn spawn(repo: Box<dyn Repo>) -> (Store, StoreThread) {
        Self::spawn_with_auth(repo, None)
    }

    /// The writer, and (with `auth`) the auth endpoints' lane on its own connection.
    pub fn spawn_with_auth(repo: Box<dyn Repo>, auth: Option<Box<dyn Repo>>) -> (Store, StoreThread) {
        let health = Arc::new(Health::default());
        let writer = Self::lane("store-writer", repo, Some(health.clone()));
        let auth = auth.map(|a| Self::lane("store-auth", a, None));
        (
            Store { tx: writer.1.clone(), auth: auth.as_ref().map(|a| a.1.clone()), health: health.clone() },
            StoreThread { writer: Some(writer), auth, health },
        )
    }

    /// A lane: the writer (`health`: it waits out outages and retries) or the auth lane (none: it reconnects
    /// once per job and answers nothing while the database is away, so a login hears 503 at once).
    fn lane(name: &str, mut repo: Box<dyn Repo>, health: Option<Arc<Health>>) -> (JoinHandle<()>, mpsc::Sender<Msg>) {
        let (tx, rx) = mpsc::channel::<Msg>();
        let join = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let mut dropped = std::collections::BTreeMap::<&'static str, usize>::new();
                for msg in rx {
                    match msg {
                        Msg::Run(job) => match &health {
                            Some(h) => {
                                run_job(repo.as_mut(), job, h, &mut dropped);
                                h.queued.fetch_sub(1, Ordering::Relaxed);
                            }
                            None => run_auth(repo.as_mut(), job),
                        },
                        Msg::Stop => break,
                    }
                }
                if !dropped.is_empty() {
                    let list: Vec<String> = dropped.iter().map(|(w, n)| format!("{w} x{n}")).collect();
                    error!("store: {} queued job(s) were never written (the database didn't come back in time): {}", dropped.values().sum::<usize>(), list.join(", "));
                }
                if repo.lost() {
                    return;
                }
                if let Err(e) = repo.checkpoint() {
                    warn!("store: final checkpoint failed: {e:#}");
                }
            })
            .expect("spawn store thread");
        (join, tx)
    }

    fn push(&self, job: Job) {
        self.health.queued.fetch_add(1, Ordering::Relaxed);
        if self.tx.send(Msg::Run(job)).is_err() {
            self.health.queued.fetch_sub(1, Ordering::Relaxed);
            error!("store: writer is gone; a write was dropped");
        }
    }

    /// Fire-and-forget (errors are logged by the job itself, see [`Store::save`]). Phase 6a: `f` may run again
    /// when the database dropped during it (so it borrows what it writes rather than moving it out).
    pub fn exec(&self, mut f: impl FnMut(&mut dyn Repo) + Send + 'static) {
        self.push(Job {
            what: "write",
            run: Box::new(move |r| {
                f(r);
                Box::new(|| {})
            }),
            retry: true,
        });
    }

    /// A write whose failure is only logged (`what` names it).
    pub fn save(&self, what: &'static str, mut f: impl FnMut(&mut dyn Repo) -> anyhow::Result<()> + Send + 'static) {
        self.push(Job {
            what,
            run: Box::new(move |r| {
                let res = f(r);
                Box::new(move || {
                    if let Err(e) = res {
                        error!("store: {what} failed: {e:#}");
                    }
                })
            }),
            retry: true,
        });
    }

    /// Runs `f` on the writer; the answer arrives on the returned receiver (the answer of the run that counted).
    pub fn call<R: Send + 'static>(&self, mut f: impl FnMut(&mut dyn Repo) -> R + Send + 'static) -> mpsc::Receiver<R> {
        let (tx, rx) = mpsc::channel();
        self.push(Job {
            what: "call",
            run: Box::new(move |r| {
                let out = f(r);
                let tx = tx.clone();
                Box::new(move || {
                    let _ = tx.send(out);
                })
            }),
            retry: true,
        });
        rx
    }

    /// [`Store::call`] and wait (auth threads only — never the simulation). Runs once: a run the database
    /// dropped answers its error.
    pub fn call_blocking<R: Send + 'static>(&self, f: impl FnOnce(&mut dyn Repo) -> R + Send + 'static) -> anyhow::Result<R> {
        let (tx, rx) = mpsc::channel();
        self.push(once(f, tx));
        rx.recv_timeout(Duration::from_secs(15)).map_err(|_| anyhow::anyhow!("store did not answer"))
    }

    /// [`Store::call_blocking`] on the auth lane when the store has one (Postgres), else on the writer. Phase 6a:
    /// `f` may run a second time when the lane's connection turns out dead (an idle connection the database
    /// dropped during an outage is only found out by the next statement).
    pub fn auth_blocking<R: Send + 'static>(&self, mut f: impl FnMut(&mut dyn Repo) -> R + Send + 'static) -> anyhow::Result<R> {
        let Some(lane) = &self.auth else { return self.call_blocking(f) };
        let (tx, rx) = mpsc::channel();
        let job = Job {
            what: "auth",
            run: Box::new(move |r| {
                let out = f(r);
                let tx = tx.clone();
                Box::new(move || {
                    let _ = tx.send(out);
                })
            }),
            retry: true,
        };
        if lane.send(Msg::Run(job)).is_err() {
            anyhow::bail!("the store's auth lane is gone");
        }
        rx.recv_timeout(Duration::from_secs(15)).map_err(|_| anyhow::anyhow!("store did not answer"))
    }

    /// Phase 6a: how long the database has been unreachable (`None`: it is reachable). A shared store's job
    /// stuck for [`STALL`] counts too.
    pub fn down_for(&self) -> Option<Duration> {
        if !outage_handling() {
            return None;
        }
        if let Some(d) = *lock(&self.health.down_since) {
            return Some(d.elapsed());
        }
        lock(&self.health.busy_since).filter(|_| self.shared()).map(|b| b.elapsed()).filter(|e| *e >= STALL)
    }

    /// Phase 6a: money actions wait while the database is unreachable ([`LEDGERS_CLOSED`]).
    pub fn ledgers_closed(&self) -> bool {
        self.down_for().is_some()
    }

    /// Jobs queued on the writer and not finished.
    pub fn queued(&self) -> usize {
        self.health.queued.load(Ordering::Relaxed)
    }

    /// Times the database went away since the start (tests, logs).
    pub fn outages(&self) -> usize {
        self.health.outages.load(Ordering::Relaxed)
    }

    /// Jobs never written because the database didn't come back before a stop gave up on it.
    pub fn dropped(&self) -> usize {
        self.health.dropped.load(Ordering::Relaxed)
    }
}

/// A job that runs once (`f` is consumed) and answers on `tx`.
fn once<R: Send + 'static>(f: impl FnOnce(&mut dyn Repo) -> R + Send + 'static, tx: mpsc::Sender<R>) -> Job {
    let mut f = Some(f);
    Job {
        what: "call",
        run: Box::new(move |r| {
            let out = f.take().map(|f| f(r));
            let tx = tx.clone();
            Box::new(move || {
                if let Some(o) = out {
                    let _ = tx.send(o);
                }
            })
        }),
        retry: false,
    }
}

/// Phase 6a: `f` until it works or fails for a reason other than the database being unreachable (waits with
/// backoff, 1 s doubling to 10 s, logging now and then). `OPENHL_STORE_OUTAGE=0`: once.
fn until_reachable<T>(what: &str, mut f: impl FnMut() -> anyhow::Result<T>) -> anyhow::Result<T> {
    let (started, mut delay, mut tries) = (Instant::now(), Duration::from_secs(1), 0u32);
    loop {
        match f() {
            Ok(v) => {
                if tries > 0 {
                    info!("store: the database answered after {:.0} s; starting", started.elapsed().as_secs_f32());
                }
                return Ok(v);
            }
            Err(e) if outage_handling() && db::unreachable(&e) => {
                tries += 1;
                if tries == 1 || tries.is_multiple_of(10) {
                    warn!("store: {what}: the database is unreachable ({e:#}); waiting for it (attempt {tries}, {:.0} s so far)", started.elapsed().as_secs_f32());
                }
                std::thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_secs(10));
            }
            Err(e) => return Err(e),
        }
    }
}

/// The writer's side of one job (phase 6a): waits for the database, renews leases that may be near their end,
/// runs the job and delivers its answer; when the database dropped during the run, reconnects, asks whether a
/// cut-off COMMIT landed (then the job is done), and otherwise runs it again — before any later job, so
/// nothing is lost or reordered. While the database is away, every later job waits in the queue behind it.
fn run_job(repo: &mut dyn Repo, mut job: Job, h: &Health, dropped: &mut std::collections::BTreeMap<&'static str, usize>) {
    if !outage_handling() {
        if let Ok(deliver) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (job.run)(repo))) {
            deliver();
        } else {
            error!("store: a job panicked (skipped)");
        }
        return;
    }
    let mut after_drop = false;
    loop {
        if !wait_up(repo, h) {
            *dropped.entry(job.what).or_default() += 1;
            h.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if after_drop {
            match repo.in_doubt() {
                Ok(Some(true)) => {
                    info!("store: {}: the database dropped as it committed, and has it", job.what);
                    return;
                }
                Ok(_) => {}
                Err(_) if repo.lost() => continue,
                Err(e) => warn!("store: {}: couldn't learn whether the cut-off commit landed ({e:#})", job.what),
            }
            after_drop = false;
            info!("store: {}: running again after the reconnect", job.what);
        }
        if let Err(e) = repo.lease_guard(now()) {
            if repo.lost() {
                continue;
            }
            warn!("store: renewing this realm's leases before a write failed: {e:#}");
        }
        h.busy(true);
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (job.run)(repo)));
        h.busy(false);
        let Ok(deliver) = out else {
            error!("store: a job panicked (skipped)");
            return;
        };
        // Only a run whose statements hit the drop is in question; one that finished before it counts.
        if !repo.dropped() {
            deliver();
            return;
        }
        h.mark_down();
        if !job.retry {
            deliver();
            return;
        }
        after_drop = true;
    }
}

/// Reconnects (backoff 250 ms doubling to 5 s) until the database answers; false once a stop gave up on it.
fn wait_up(repo: &mut dyn Repo, h: &Health) -> bool {
    if !repo.lost() {
        return true;
    }
    let since = h.mark_down();
    let (mut delay, mut tries) = (Duration::from_millis(250), 0u32);
    loop {
        if h.given_up() {
            return false;
        }
        match repo.reconnect() {
            Ok(()) => {
                h.mark_up();
                info!("store: the database is back after {:.1} s; {} queued job(s) resume in order", since.elapsed().as_secs_f32(), h.queued.load(Ordering::Relaxed));
                return true;
            }
            Err(e) => {
                tries += 1;
                if tries.is_multiple_of(20) {
                    warn!("store: still no database after {:.0} s ({e:#}); {} job(s) held", since.elapsed().as_secs_f32(), h.queued.load(Ordering::Relaxed));
                }
            }
        }
        let left = lock(&h.give_up_at).map(|g| g.saturating_duration_since(Instant::now()));
        std::thread::sleep(left.map_or(delay, |l| l.min(delay)));
        delay = (delay * 2).min(Duration::from_secs(5));
    }
}

/// The auth lane's side of one job: a lost connection is reconnected once; while the database is away the job
/// is dropped unanswered, so the waiting endpoint answers 503 at once instead of after its timeout.
fn run_auth(repo: &mut dyn Repo, mut job: Job) {
    if outage_handling()
        && repo.lost()
        && let Err(e) = repo.reconnect()
    {
        warn!("store: auth lane: the database is unreachable ({e:#})");
        return;
    }
    for attempt in 0..2 {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (job.run)(repo))) {
            // A dead connection found by this job: once more on a fresh one (a dropped COMMIT is never retried:
            // the endpoint answers its error).
            Ok(deliver) if attempt == 0 && job.retry && outage_handling() && repo.dropped() && repo.reconnect().is_ok() && repo.in_doubt().ok().flatten().is_none() => drop(deliver),
            Ok(deliver) => return deliver(),
            Err(_) => return error!("store: a job panicked (skipped)"),
        }
    }
}

impl StoreThread {
    /// Finishes every queued job, checkpoints and joins (graceful shutdown). Phase 6a: while the database is
    /// unreachable the writer waits for it `realm.outage_flush_s` more; what is still queued then is logged
    /// (by kind) and dropped.
    pub fn shutdown(&mut self) {
        self.shutdown_within(Duration::from_secs_f32(realm::tuning::OUTAGE_FLUSH_S.get().max(0.0)));
    }

    /// [`StoreThread::shutdown`] with an explicit last wait for an unreachable database.
    pub fn shutdown_within(&mut self, flush: Duration) {
        if self.writer.is_some() {
            *lock(&self.health.give_up_at) = Some(Instant::now() + flush);
        }
        if let Some((j, tx)) = self.auth.take() {
            let _ = tx.send(Msg::Stop);
            let _ = j.join();
        }
        if let Some((j, tx)) = self.writer.take() {
            let _ = tx.send(Msg::Stop);
            let _ = j.join();
            info!("store: flushed and closed");
        }
    }
}

impl Drop for StoreThread {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Seconds since the Unix epoch (plus [`clock_offset`], 0 unless a test sets it).
pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64) + clock_offset()
}

/// rc155, test only: `OPENHL_TEST_CLOCK_OFFSET_S=<s>` shifts the server's wall clock ([`now`]: the board's UTC day and
/// hour, letters, the Exchange, the audit rows) so a throwaway server can play another day's board or its midnight
/// roll-over. Unset or unparseable: 0 (the real clock).
pub fn clock_offset() -> i64 {
    static OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        let o = parse_clock_offset(std::env::var("OPENHL_TEST_CLOCK_OFFSET_S").ok().as_deref());
        if o != 0 {
            warn!("store: OPENHL_TEST_CLOCK_OFFSET_S: the server's clock runs {o} s off the real one (test only)");
        }
        o
    })
}

fn parse_clock_offset(v: Option<&str>) -> i64 {
    v.and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0)
}

#[cfg(test)]
mod clock_tests {
    #[test]
    fn the_test_clock_offset_parses_or_is_zero() {
        assert_eq!(super::parse_clock_offset(None), 0);
        assert_eq!(super::parse_clock_offset(Some("")), 0);
        assert_eq!(super::parse_clock_offset(Some("abc")), 0);
        assert_eq!(super::parse_clock_offset(Some(" 691200 ")), 691_200);
        assert_eq!(super::parse_clock_offset(Some("-60")), -60);
    }
}

/// An id minted by this server for a row other realms may also mint (Exchange orders, fills and letters,
/// trades, owl letters): Unix seconds and `counter`. On a shared store the realm's slot sits between them
/// (`(now << 20) | slot << 12 | counter & 0xFFF`), so two realms never mint the same id; alone, as before
/// (`(now << 20) | counter & 0xFFFFF`).
pub fn mint_id(counter: u32) -> i64 {
    match realm::slot() {
        0 => (now() << 20) | (counter & 0xF_FFFF) as i64,
        slot => (now() << 20) | (((slot & 0xFF) as i64) << 12) | (counter & 0xFFF) as i64,
    }
}

/// The local file crash reports and backups sit beside: the SQLite store itself, or for a Postgres store
/// the default SQLite location (`<OpenHL home>/server/openhl.db`).
pub fn file_anchor(path: &Path) -> PathBuf {
    if !pg::is_url(&path.to_string_lossy()) {
        return path.to_path_buf();
    }
    shared::paths::openhl_home().map(|d| d.join("server").join("openhl.db")).unwrap_or_else(|| PathBuf::from("openhl.db"))
}

/// Where the store is, for logs and status pages (a Postgres URL's password hidden).
pub fn location(path: &Path) -> String {
    db::redact(&path.to_string_lossy())
}

/// `%LOCALAPPDATA%\OpenHL\server\openhl.db` (or `OPENHL_SERVER_DB`).
pub fn default_path() -> PathBuf {
    if let Some(p) = std::env::var_os("OPENHL_SERVER_DB") {
        return PathBuf::from(p);
    }
    shared::paths::openhl_home()
        .map(|d| d.join("server").join("openhl.db"))
        .unwrap_or_else(|| PathBuf::from("openhl.db"))
}

/// Character names: 2..=24 chars, letters/digits/space/`'`/`-`/`_`, trimmed, no double spaces.
/// Shared with the creator (`shared::account::valid_character_name`, used by
/// `appearance::creator` to validate as the player types) so the two never drift.
pub use shared::account::valid_character_name;

#[cfg(test)]
pub(crate) mod tests;
