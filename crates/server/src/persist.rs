//! M8 persistence in the running game (docs/design/M8-persistence-accounts.md): the server is
//! the source of truth for every character's position/world, vitals, gold, inventory and
//! equipment, collectibles, Floo discoveries and chest claims; clients only cache it.
//!
//! - **Join**: `main::receive_hello` identifies the link ([`identify`]: an account-bound
//!   connect token, a dev name, or nothing to persist) and parks a [`PendingJoin`] on it.
//!   [`advance_joins`] kicks an older session of the same account (saving its state *first* —
//!   the store's FIFO order makes the new load see it), then loads the character on the store
//!   thread; `main::spawn_joins` spawns the player from the record, and [`apply_restore`] puts
//!   the saved inventory/vitals in place (after the plugins' default-inserting observers) and
//!   sends the owner its [`InventorySync`] + [`ProgressSync`].
//! - **Saves** (all enqueued on the single writer, never awaited): inventory on every change
//!   (one transaction with its audit rows), collectibles / chest claims / Floo discoveries as
//!   they happen, appearance on change, position + vitals every `--save-interval` s, on a world
//!   change, on logout (the player's despawn) and on shutdown (then the writer is flushed).
//! - **Backups**: a nightly WAL-safe `VACUUM INTO` copy (`--backup-hour`, UTC), `/backup` on demand.

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Mutex, mpsc},
};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{
    appearance::Appearance,
    combat::Vitals,
    inventory::{GearPower, InventorySync, ItemStack},
    movement::FLOAT_HEIGHT,
    net::{ChestLooted, CollectibleFound, Hello, PlayerName, PlayerWorld, ProgressSync, ReliableChannel, ServerNotice, TokenBinding},
};

use crate::{
    ClientInfo, ServerPlayer,
    auth::{AuthMode, IssuedTokens},
    store::{AuditEntry, CharState, CharacterSave, InvSnapshot, Store, StoreThread, now},
};

// ---------------------------------------------------------------------------
// Config & identity
// ---------------------------------------------------------------------------

/// Save cadence and backups (`persist.*`; docs/properties/persist.md). The `--save-interval`,
/// `--backup-hour` and `--backup-keep` flags override them for one run.
pub mod tuning {
    shared::tunables! {
        prefix = "persist";
        /// How often each online character's state (position, vitals, progression) is written to the
        /// database. Inventory changes and logouts save at once regardless.
        #[prop(unit = "s", min = 5.0, max = 3600.0, reload = Restart)]
        pub static SAVE_INTERVAL_S: f32 = 30.0;
        /// The daily online database backup runs at or after this hour (UTC).
        #[prop(unit = "h", min = 0.0, max = 23.0, reload = Restart)]
        pub static BACKUP_HOUR: u32 = 4;
        /// Daily backups kept in the backup folder; older ones are deleted.
        #[prop(min = 1.0, max = 365.0, reload = Restart)]
        pub static BACKUP_KEEP: u32 = 7;
        /// Take a backup (`openhl-start-<stamp>.db`, newest 3 kept, apart from the daily ones) each
        /// time the server starts (`OPENHL_BACKUP_ON_START=0`: none).
        #[prop(reload = Restart)]
        pub static BACKUP_ON_START: bool = true;
        /// Seconds between write-ahead-log checkpoints, so a long-running server's `-wal` file
        /// stays small (0: only SQLite's own automatic checkpoints; `OPENHL_WAL_CHECKPOINT=0`: same).
        #[prop(unit = "s", min = 0.0, max = 86400.0)]
        pub static CHECKPOINT_S: f32 = 300.0;
        /// How a Postgres store is backed up, said once at start and in `/status`. A Postgres store
        /// takes no file backups (start-up, nightly or `/backup`); SQLite stores ignore this.
        #[prop(reload = Restart)]
        pub static DB_BACKUPS: String = "RDS snapshots/PITR".to_owned();
    }
}

/// Start-up backups kept (`openhl-start-*.db`), apart from the daily ones.
pub const START_BACKUPS_KEPT: usize = 3;

/// Server hardening: a backup at start (`persist.backup_on_start`, `OPENHL_BACKUP_ON_START=0`: none),
/// taken on the writer thread before any player's save is queued.
pub fn backup_on_start(store: &Store, dir: PathBuf) {
    if !tuning::BACKUP_ON_START.get() || std::env::var("OPENHL_BACKUP_ON_START").is_ok_and(|v| v.trim() == "0") {
        return;
    }
    store.exec(move |r| {
        let path = dir.join(format!("openhl-start-{}", &backup_name(now())["openhl-".len()..]));
        match r.backup_to(&path) {
            Ok(()) => {
                info!("persist: start-up backup written to {}", path.display());
                prune_named(&dir, "openhl-start-", START_BACKUPS_KEPT);
            }
            Err(e) => warn!("persist: start-up backup to {} failed: {e:#}", path.display()),
        }
    });
}

/// Server hardening: a WAL checkpoint every `persist.checkpoint_s` (on the writer, between jobs).
pub fn checkpoint_wal(time: Res<Time<Real>>, mut next: Local<f32>, store: Option<Res<Store>>) {
    let Some(store) = store.as_deref() else { return };
    let every = tuning::CHECKPOINT_S.get();
    if every <= 0.0 || std::env::var("OPENHL_WAL_CHECKPOINT").is_ok_and(|v| v.trim() == "0") {
        return;
    }
    let now_s = time.elapsed_secs();
    if *next == 0.0 {
        *next = now_s + every;
    }
    if now_s < *next {
        return;
    }
    *next = now_s + every;
    store.save("wal checkpoint", |r| r.checkpoint());
}

/// M06: which shared world state survives a server restart (docs/design/M8-persistence-accounts.md
/// "M06 policy"). Each kind is `durable` (kept in the store's `world_state`) or `reset` (its rows
/// are cleared when the server starts, so the world starts fresh). Read once at startup. Character
/// state (inventory, school, collectibles found, chest claims) is always durable; dungeon
/// state resets on its own cycle (`dungeon.reset_secs`, `dungeons.unload_after_s`); padlocked
/// doors relock and unlooted unlocked chests are per session.
pub mod world_policy {
    shared::tunables! {
        prefix = "persist.world";
        /// Lit braziers, solved trials and other world-wide puzzle objects (`obj:` rows).
        #[prop(choices = &["durable", "reset"], reload = Restart)]
        pub static SHARED_PUZZLES: String = "durable".to_owned();
        /// Destructible props marked persistent once destroyed (`react:` rows).
        #[prop(choices = &["durable", "reset"], reload = Restart)]
        pub static BROKEN_PROPS: String = "durable".to_owned();
        /// Past House Cup winners (`school:cup:<term>` rows).
        #[prop(choices = &["durable", "reset"], reload = Restart)]
        pub static HOUSE_CUP: String = "durable".to_owned();
    }

    /// The `world_state` key prefixes each kind owns, with its property.
    pub fn kinds() -> [(&'static str, &'static str, String); 3] {
        [("shared_puzzles", "obj:", SHARED_PUZZLES.get()), ("broken_props", "react:", BROKEN_PROPS.get()), ("house_cup", "school:cup:", HOUSE_CUP.get())]
    }

    /// Is `kind` (`shared_puzzles`...) kept across restarts?
    pub fn durable(kind: &str) -> bool {
        kinds().iter().find(|k| k.0 == kind).is_none_or(|k| k.2 != "reset")
    }

    /// The `world_state` keys a startup with this policy clears.
    pub fn to_clear<'a>(keys: impl Iterator<Item = &'a str>) -> Vec<String> {
        let kinds = kinds();
        keys.filter(|k| kinds.iter().any(|(_, prefix, v)| v == "reset" && k.starts_with(prefix))).map(str::to_owned).collect()
    }
}

/// M06: applies [`world_policy`] to the store at startup (before anything loads world state):
/// clears every row of a `reset` kind. Returns how many were cleared.
pub fn apply_world_policy(store: &Store) -> anyhow::Result<usize> {
    store.call_blocking(|r| -> anyhow::Result<usize> {
        let rows = r.world_state()?;
        let clear = world_policy::to_clear(rows.iter().map(|(k, _)| k.as_str()));
        for k in &clear {
            r.set_world_state(k, None, now())?;
        }
        Ok(clear.len())
    })?
}

#[derive(Resource, Clone)]
pub struct PersistConfig {
    pub mode: AuthMode,
    pub save_every_s: f32,
    pub backup_dir: PathBuf,
    pub backup_hour_utc: u32,
    pub backup_keep: usize,
    /// `Some(how)`: the database backs itself up (a Postgres store), so no file backups are taken.
    pub db_backups: Option<String>,
}

impl PersistConfig {
    /// The `persist.db_backups` note for a Postgres store at `db`; `None` for SQLite (file backups).
    pub fn db_backups_for(db: &std::path::Path) -> Option<String> {
        crate::store::pg::is_url(&db.to_string_lossy()).then(|| tuning::DB_BACKUPS.get())
    }
}

/// Who a joining link plays as.
#[derive(Clone, Debug, PartialEq)]
pub enum Identity {
    /// An account server's connect token (`TokenBinding`).
    Account { account_id: i64, character_id: i64 },
    /// `--auth dev`: `Hello.name` is the (passwordless) account and character.
    Dev { name: String },
    /// Not persisted (bots, a dev name already online, `--no-db`).
    Ephemeral,
}

/// Classifies a `Hello` (see the module doc). `Err` = refuse the join with that reason.
/// `peer`: the UDP link's remote address (a connect token from a join-ticket session joins only from the
/// address that session belongs to: `auth::IssuedTokens::consume_from`).
pub fn identify(mode: AuthMode, store: bool, client_id: Option<u64>, user_data: Option<&[u8; 256]>, hello: &Hello, issued: Option<&IssuedTokens>, peer: Option<std::net::IpAddr>) -> Result<Identity, String> {
    if let Some(b) = user_data.and_then(TokenBinding::decode) {
        let ok = match (client_id, issued) {
            (Some(id), Some(issued)) => issued.consume_from(id, &b, peer),
            _ => false,
        };
        if !ok || !store {
            return Err("this connect token was already used or is unknown - log in again".into());
        }
        return Ok(Identity::Account { account_id: b.account_id, character_id: b.character_id });
    }
    match mode {
        AuthMode::Accounts => Err("this server needs an account login".into()),
        AuthMode::Dev if !store || hello.bot => Ok(Identity::Ephemeral),
        AuthMode::Dev => match crate::store::valid_character_name(&hello.name) {
            Ok(name) => Ok(Identity::Dev { name }),
            Err(_) => Ok(Identity::Ephemeral),
        },
    }
}

/// On a link between its `Hello` and its player's spawn.
#[derive(Component)]
pub struct PendingJoin {
    pub hello: Hello,
    pub identity: Identity,
    stage: Stage,
}

enum Stage {
    New,
    Loading(Mutex<mpsc::Receiver<Result<Option<CharacterSave>, String>>>),
    Ready(Option<Box<CharacterSave>>),
    Failed(String),
}

impl PendingJoin {
    pub fn new(hello: Hello, identity: Identity) -> Self {
        PendingJoin { hello, identity, stage: Stage::New }
    }

    /// `Some(record)` once loaded (the record is `None` for an ephemeral join).
    pub fn take_ready(&mut self) -> Option<Option<Box<CharacterSave>>> {
        match std::mem::replace(&mut self.stage, Stage::New) {
            Stage::Ready(r) => Some(r),
            other => {
                self.stage = other;
                None
            }
        }
    }

    pub fn failed(&self) -> Option<&str> {
        match &self.stage {
            Stage::Failed(e) => Some(e),
            _ => None,
        }
    }
}

/// On a persisted player.
#[derive(Component)]
pub struct Persisted {
    pub account_id: i64,
    pub character_id: i64,
    /// Kicked by a newer session of the same account: nothing more is saved from this body.
    pub frozen: bool,
    joined_at: f32,
    base_playtime: f64,
    /// The last inventory written (the audit baseline); `None` until restored.
    last_inv: Option<InvSnapshot>,
    last_floo: HashSet<String>,
    next_state_save: f32,
    /// Set by an admin command: the next inventory change's audit kind.
    pub pending_reason: Option<&'static str>,
    /// rc89 (fall-through recovery): while the body is somewhere unsafe — falling, below the
    /// world's kill plane, held by a rescue — the fall guard puts its last safe footing here and
    /// saves write that instead of the body's position, so a player who quits (or drops) mid-fall
    /// comes back on the ground (`transit::fall_guard`). `None`: the body's own position. rc149: with the world the
    /// footing is in; a save in another world (the frame a world change is saved in) ignores it.
    pub save_feet: Option<(Vec3, PlayerWorld)>,
}

impl Persisted {
    /// [`commit_craft`] would write (restored and not frozen): check before changing anything.
    pub(crate) fn ready_for_craft(&self) -> bool {
        self.last_inv.is_some() && !self.frozen
    }

    pub fn new(account_id: i64, character_id: i64, now: f32, save: Option<&CharacterSave>, save_every: f32) -> Self {
        Persisted {
            account_id,
            character_id,
            frozen: false,
            joined_at: now,
            base_playtime: save.and_then(|s| s.state.as_ref()).map_or(0.0, |s| s.playtime_s),
            last_inv: None,
            last_floo: save.map(|s| s.floo.iter().cloned().collect()).unwrap_or_default(),
            next_state_save: now + save_every,
            pending_reason: None,
            save_feet: None,
        }
    }
}

#[cfg(test)]
impl Persisted {
    /// Tests: as if `inv` had just been restored from the store (the audit baseline).
    pub(crate) fn test_restored(&mut self, inv: &crate::inventory::Inventory) {
        self.last_inv = Some(inv_snapshot(inv));
    }
}

/// On a just-spawned persisted player until [`apply_restore`] ran.
#[derive(Component)]
pub struct Restore(pub Box<CharacterSave>);

/// Logged out inside a dungeon: once placed at its entrance, go back in (see `dungeons::resume_inside`).
#[derive(Component)]
pub struct ResumeDungeon {
    pub key: String,
    pub feet: Vec3,
    pub yaw: f32,
}

/// Where a loaded character appears: its saved Overland spot, or (saved inside a dungeon) that
/// dungeon's Overland entrance plus a [`ResumeDungeon`]; `None` = never placed (the start).
///
/// G35: a character saved knocked out (it logged out, or the server stopped, before the KO timer
/// woke it) comes back in the Hospital Wing (`infirmary`), from any world, like the KO would have
/// sent it; [`apply_restore`] gives it full health.
pub fn spawn_point(save: Option<&CharacterSave>, dungeon_points: &[crate::dungeons::DungeonMarker], infirmary: Option<Vec3>) -> Option<(Vec3, f32, Option<ResumeDungeon>)> {
    let st = save?.state.as_ref()?;
    let feet = Vec3::from_array(st.feet);
    if !feet.is_finite() {
        return None;
    }
    if st.hp <= 0.0
        && let Some(ward) = infirmary
    {
        return Some((ward, st.yaw, None));
    }
    match st.world.strip_prefix("dungeon:") {
        None => Some((feet, st.yaw, None)),
        Some(key) => {
            let (pos, yaw) = crate::dungeons::overland_exit(dungeon_points, key)?;
            Some((pos, yaw, Some(ResumeDungeon { key: key.to_owned(), feet, yaw: st.yaw })))
        }
    }
}

/// Collectibles / balloons found (written by `collectibles.rs`).
#[derive(Message, Clone, Debug)]
pub struct CollectibleClaimed {
    pub player: Entity,
    pub id: String,
    pub kind: String,
    pub name: Option<String>,
}

/// A chest's per-player loot roll (written by `collectibles.rs`).
#[derive(Message, Clone, Debug)]
pub struct ChestClaimed {
    pub player: Entity,
    pub id: String,
    pub items: Vec<String>,
    /// rc167: the source tier its gear is settled at (`gear::settle`: ceiling and roll); 0 = not a drop (goods
    /// moved, not found): its gear is granted as it is.
    pub tier: u8,
}

/// Admin console lines for this module (`/save`, `/backup`, `/give`, `/gold`).
#[derive(Resource, Default)]
pub struct PersistCommands(pub Vec<String>);

// ---------------------------------------------------------------------------
// Snapshots
// ---------------------------------------------------------------------------

fn world_key(w: &PlayerWorld) -> String {
    match w {
        PlayerWorld::Overland => "overland".into(),
        PlayerWorld::Dungeon(k) => format!("dungeon:{k}"),
    }
}

/// `OPENHL_SAVE_FOOTING_WORLD=0`: a save writes the fall guard's footing whatever world it was recorded in (rc148).
fn save_world_check() -> bool {
    shared::social::env_on("OPENHL_SAVE_FOOTING_WORLD")
}

fn state_of(p: &Persisted, pos: &Position, rot: &Rotation, world: &PlayerWorld, vit: &Vitals, now: f32) -> CharState {
    let feet = p.save_feet.as_ref().filter(|(f, w)| f.is_finite() && (w == world || !save_world_check())).map_or(pos.0 - Vec3::Y * FLOAT_HEIGHT, |(f, _)| *f);
    let (yaw, _, _) = rot.0.to_euler(EulerRot::YXZ);
    CharState {
        world: world_key(world),
        feet: feet.to_array(),
        yaw,
        hp: vit.hp,
        mana: vit.mana,
        ancient: vit.ancient,
        playtime_s: p.base_playtime + (now - p.joined_at).max(0.0) as f64,
    }
}

pub fn inv_snapshot(inv: &crate::inventory::Inventory) -> InvSnapshot {
    InvSnapshot { money: inv.money, items: inv.items.iter().map(|s| (s.id.clone(), s.qty)).collect(), equipped: inv.equipped.clone(), gear: inv.gear.clone() }
}

/// Audit rows for `old -> new` (gold and every item whose carried+worn total changed), without a
/// gold ledger (tests; the server uses [`audit_diff_ledger`]).
#[cfg(test)]
pub fn audit_diff(old: &InvSnapshot, new: &InvSnapshot, reason: Option<&str>) -> Vec<AuditEntry> {
    audit_diff_ledger(old, new, reason, &[])
}

/// [`audit_diff`] with the inventory's gold ledger (economy Stage A, `crate::economy::ledger`):
/// one gold row per reason recorded since the last baseline, so `audit_log.kind` names the exact
/// faucet or sink; whatever the ledger doesn't explain keeps the inferred (or pushed) kind.
pub fn audit_diff_ledger(old: &InvSnapshot, new: &InvSnapshot, reason: Option<&str>, ledger: &[(String, i64)]) -> Vec<AuditEntry> {
    let gold = new.money as i64 - old.money as i64;
    let (o, n) = (old.totals(), new.totals());
    let mut deltas: Vec<(String, i64)> = vec![];
    for id in o.keys().chain(n.keys()).collect::<std::collections::BTreeSet<_>>() {
        let d = n.get(id).copied().unwrap_or(0) - o.get(id).copied().unwrap_or(0);
        if d != 0 {
            deltas.push((id.clone(), d));
        }
    }
    let (gained, lost) = (deltas.iter().any(|d| d.1 > 0), deltas.iter().any(|d| d.1 < 0));
    let inferred = match (gold.signum(), gained, lost) {
        (-1, true, _) => "buy",
        (1, _, true) => "sell",
        (0, false, true) => "use",
        (0, true, false) => "loot",
        (_, false, false) => "gold",
        _ => "change",
    };
    let use_ledger = crate::economy::ledger::enabled();
    let mut out = crate::economy::ledger::gold_rows(gold, new.money, ledger, reason.unwrap_or(inferred), use_ledger);
    let kind = crate::economy::ledger::item_kind(reason, ledger, inferred, use_ledger);
    for (id, d) in deltas {
        out.push(AuditEntry { kind: kind.into(), item_id: Some(id), qty_delta: d, gold_delta: 0, detail: String::new() });
    }
    out
}

// ---------------------------------------------------------------------------
// Join
// ---------------------------------------------------------------------------

/// Kicks older sessions of an account (saving them first), then starts each pending load.
pub fn advance_joins(
    time: Res<Time>,
    store: Option<Res<Store>>,
    mut commands: Commands,
    quiet: Option<Res<crate::session::QuietLinks>>,
    mut pending: Query<(Entity, &mut PendingJoin)>,
    mut links: Query<(&mut ClientInfo, &mut MessageSender<ServerNotice>), With<ClientOf>>,
    mut players: Query<(Entity, &mut Persisted, &ServerPlayer, &PlayerName, &Position, &Rotation, &PlayerWorld, &Vitals, Option<&crate::inventory::Inventory>, Has<crate::session::Parked>)>,
) {
    let resume = crate::session::resume_enabled();
    let now_s = time.elapsed_secs();
    for (link, mut pj) in &mut pending {
        match &pj.stage {
            Stage::New => {}
            Stage::Loading(rx) => {
                let got = rx.lock().unwrap_or_else(|e| e.into_inner()).try_recv();
                match got {
                    Ok(Ok(rec)) => pj.stage = Stage::Ready(rec.map(Box::new)),
                    Ok(Err(e)) => pj.stage = Stage::Failed(e),
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => pj.stage = Stage::Failed("the store is unavailable".into()),
                }
                continue;
            }
            Stage::Ready(_) | Stage::Failed(_) => continue,
        }
        let Some(store) = store.as_deref() else {
            pj.stage = Stage::Ready(None);
            continue;
        };
        // Shared store phase 6a: nobody new joins while the database is unreachable (a join would wait unanswered).
        if store.down_for().is_some() && !matches!(pj.identity, Identity::Ephemeral) {
            pj.stage = Stage::Failed(crate::auth::RECORDS_UNREACHABLE.into());
            continue;
        }
        match pj.identity.clone() {
            Identity::Ephemeral => pj.stage = Stage::Ready(None),
            Identity::Account { account_id, character_id } => {
                // Duplicate login: the older session is saved (enqueued before our load), frozen and kicked.
                // Server hardening: a parked body of the account (a dropped link) is taken back the same way.
                for (e, mut p, sp, name, pos, rot, world, vit, inv, parked) in &mut players {
                    if p.account_id != account_id || p.frozen {
                        continue;
                    }
                    save_everything(store, &mut p, pos, rot, world, vit, inv, now_s);
                    p.frozen = true;
                    if let Ok((mut info, mut tx)) = links.get_mut(sp.link) {
                        tx.send::<ReliableChannel>(ServerNotice { text: "logged in from another location".into(), kicked: true });
                        info.kick_at = Some(now_s + 0.3);
                        // Its requests are ignored from here on (no trades on a frozen body).
                        info.player = None;
                    }
                    // A Persistent body doesn't go with its link (`session`): remove it now (already saved).
                    if resume {
                        commands.entity(e).try_despawn();
                    }
                    if parked {
                        info!("session: \"{}\" is back; the parked body is saved and handed over", name.0);
                    } else {
                        info!("persist: \"{}\" logged in again; the older session is saved and kicked", name.0);
                    }
                }
                // Shared store phase 3: the account's lease for this realm first ("<name> is in <realm>" while
                // another realm holds it), then the load.
                let rx = store.call(move |r| {
                    r.take_lease(account_id, character_id, now()).map_err(|e| format!("{e:#}"))??;
                    r.load_character(character_id).map_err(|e| format!("{e:#}")).and_then(|c| match c {
                        Some(c) if c.row.account_id == account_id => Ok(Some(c)),
                        _ => Err("that character no longer exists".to_owned()),
                    })
                });
                pj.stage = Stage::Loading(Mutex::new(rx));
            }
            Identity::Dev { name } => {
                // Server hardening: a dev name whose body is parked (or whose link went quiet) takes it
                // back: saved, removed, then loaded below (FIFO: the save lands first).
                if resume && let Some(quiet) = quiet.as_deref() {
                    for (e, mut p, sp, n, pos, rot, world, vit, inv, parked) in &mut players {
                        if p.frozen || !n.0.eq_ignore_ascii_case(&name) || !crate::session::takeable(parked, sp.link, quiet) {
                            continue;
                        }
                        save_everything(store, &mut p, pos, rot, world, vit, inv, now_s);
                        p.frozen = true;
                        if let Ok((mut info, mut tx)) = links.get_mut(sp.link) {
                            tx.send::<ReliableChannel>(ServerNotice { text: "logged in from another location".into(), kicked: true });
                            info.kick_at = Some(now_s + 0.3);
                            info.player = None;
                        }
                        commands.entity(e).try_despawn();
                        info!("session: \"{}\" is back; the {} body is saved and handed over", n.0, if parked { "parked" } else { "quiet" });
                    }
                }
                // A dev name already online plays unpersisted ("name#2"), never clobbering it.
                let online = players.iter().any(|(_, p, _, n, ..)| !p.frozen && n.0.eq_ignore_ascii_case(&name));
                if online {
                    pj.identity = Identity::Ephemeral;
                    pj.stage = Stage::Ready(None);
                    continue;
                }
                let mut look = pj.hello.appearance.clone();
                let rx = store.call(move |r| -> Result<Option<CharacterSave>, String> {
                    let t = now();
                    let acct = r.dev_account(&name, t).map_err(|e| format!("{e:#}"))?;
                    // RC50 (stream G follow-up): the wand, broom and broom tier are the server's
                    // (bought, used, or made at Ollivanders; `wardrobe`), and a dev client's Hello
                    // carries its saved character file, which never has them. An existing dev
                    // character keeps its stored ones, so a relog doesn't strip them.
                    if let Some(prev) = r.list_characters(acct.id).map_err(|e| format!("{e:#}"))?.into_iter().find(|c| c.name == name) {
                        keep_server_wardrobe(&mut look, &prev.appearance);
                    }
                    let id = r.save_character(acct.id, &name, &look, t).map_err(|e| format!("{e:#}"))??;
                    r.take_lease(acct.id, id, t).map_err(|e| format!("{e:#}"))??;
                    r.load_character(id).map_err(|e| format!("{e:#}"))
                });
                pj.stage = Stage::Loading(Mutex::new(rx));
            }
        }
        let _ = link;
    }
}

/// RC50: a dev join's Hello look with the stored character's server-owned wardrobe (wand, broom,
/// broom tier) put back; everything else is the client's saved look, as before.
fn keep_server_wardrobe(look: &mut Appearance, stored: &Appearance) {
    look.wand = stored.wand;
    look.broom = stored.broom;
    look.broom_tier = stored.broom_tier;
}

/// Saves state (+ inventory if it changed since the last write) of one player now.
fn save_everything(store: &Store, p: &mut Persisted, pos: &Position, rot: &Rotation, world: &PlayerWorld, vit: &Vitals, inv: Option<&crate::inventory::Inventory>, now_s: f32) {
    let st = state_of(p, pos, rot, world, vit, now_s);
    let id = p.character_id;
    store.save("character state", move |r| r.save_state(id, &st, now()));
    if let Some(inv) = inv {
        save_inventory_if_changed(store, p, inv);
    }
}

fn save_inventory_if_changed(store: &Store, p: &mut Persisted, inv: &crate::inventory::Inventory) {
    let Some(last) = &p.last_inv else { return };
    let snap = inv_snapshot(inv);
    if *last == snap {
        return;
    }
    let audit = audit_diff_ledger(last, &snap, p.pending_reason.take(), &inv.ledger.take());
    let (a, c) = (p.account_id, p.character_id);
    p.last_inv = Some(snap.clone());
    store.save("inventory", move |r| r.save_inventory(a, c, &snap, &audit, now()));
}

/// Potions, gathering & beasts (docs/design/potions-gathering.md): an inventory change and the
/// crafting rows that go with it (a brew started, collected, a seed planted...) written in ONE
/// transaction, with the inventory diff audited as `reason`. Moves the audit baseline so
/// [`save_changes`] doesn't write the same change again. `false` (nothing written, the caller
/// refuses the action) until the character's saved inventory has been restored, or once the
/// body is frozen by a newer login.
pub(crate) fn commit_craft(store: &Store, p: &mut Persisted, inv: &crate::inventory::Inventory, reason: &'static str, ops: Vec<crate::store::CraftOp>, on_done: impl FnOnce(Vec<i64>) + Send + 'static) -> bool {
    let Some(last) = &p.last_inv else { return false };
    if p.frozen {
        return false;
    }
    let snap = inv_snapshot(inv);
    let changed = *last != snap;
    let audit = if changed { audit_diff_ledger(last, &snap, Some(reason), &inv.ledger.take()) } else { vec![] };
    p.last_inv = Some(snap.clone());
    let (a, c) = (p.account_id, p.character_id);
    // Shared store phase 6a: the job may run again after a dropped connection; `on_done` runs once, on success.
    let mut on_done = Some(on_done);
    store.exec(move |r| match r.commit_craft(a, c, changed.then_some(&snap), &audit, &ops, now()) {
        Ok(ids) => {
            if let Some(f) = on_done.take() {
                f(ids);
            }
        }
        Err(e) => error!("store: {reason} commit failed: {e:#}"),
    });
    true
}

/// School life (`crate::school`, docs/design/progression.md §1A.3): an inventory change (a curfew
/// fine, a confiscation or its return) for the caller to write inside its own transaction
/// (`Repo::commit_school`), audited as `reason`. Moves the audit baseline like [`commit_craft`],
/// so [`save_changes`] doesn't write it again. `None` when nothing changed, or when the body
/// can't write (check [`Persisted::ready_for_craft`] before changing the inventory).
pub(crate) fn take_inventory_change(p: &mut Persisted, inv: &crate::inventory::Inventory, reason: &'static str) -> Option<(InvSnapshot, Vec<AuditEntry>)> {
    take_inventory_change_as(p, inv, Some(reason))
}

/// Economy Stage D: [`take_inventory_change`] with an optional reason (`None`: the 30 s diff's inferred
/// kinds), so a trade or a letter first books whatever changed before it under its own kinds.
pub(crate) fn take_inventory_change_as(p: &mut Persisted, inv: &crate::inventory::Inventory, reason: Option<&'static str>) -> Option<(InvSnapshot, Vec<AuditEntry>)> {
    let last = p.last_inv.as_ref()?;
    if p.frozen {
        return None;
    }
    let snap = inv_snapshot(inv);
    if *last == snap {
        return None;
    }
    let audit = audit_diff_ledger(last, &snap, reason, &inv.ledger.take());
    p.last_inv = Some(snap.clone());
    Some((snap, audit))
}

impl Persisted {
    /// Economy Stage D: seconds this character has played (saved playtime + this session).
    pub(crate) fn playtime_s(&self, now: f32) -> f64 {
        self.base_playtime + (now - self.joined_at).max(0.0) as f64
    }
}

/// Applies a loaded record once the plugins' own defaults are on the body, then tells the owner.
pub fn apply_restore(
    mut commands: Commands,
    cat: Option<Res<crate::inventory::GearCatalog>>,
    store: Option<Res<Store>>,
    mut players: Query<(Entity, &Restore, &ServerPlayer, &mut Persisted, &mut Vitals, Option<&mut crate::inventory::Inventory>, Option<&mut GearPower>, &mut Appearance, Option<&crate::floo::Discovered>)>,
    mut links: Query<(&mut MessageSender<InventorySync>, &mut MessageSender<ProgressSync>), With<ClientOf>>,
) {
    for (e, Restore(save), sp, mut p, mut vit, inv, gp, mut look, disc) in &mut players {
        if let Some(st) = &save.state {
            // G30: the saved hp may exceed the base 100 at a higher Combat Level; clamp to the highest
            // possible ceiling here and let `school::sync_max_health` clamp to the real one once the
            // record (and so the level) is loaded.
            // G35: saved knocked out = wakes in the Hospital Wing (`spawn_point`) at full health.
            let hp = if st.hp <= 0.0 { f32::MAX } else { st.hp };
            *vit = Vitals { hp: hp.clamp(1.0, shared::school::health_for(shared::school::MAX_COMBAT_LEVEL)), mana: st.mana.clamp(0.0, shared::combat::MAX_MANA.get()), ancient: st.ancient.clamp(0.0, shared::combat::ANCIENT_MAX) };
        }
        if let Some(mut inv) = inv {
            match &save.inventory {
                Some(s) => {
                    inv.money = s.money;
                    inv.items = s.items.iter().filter(|(_, q)| *q > 0).map(|(id, qty)| ItemStack { id: id.clone(), qty: *qty }).collect();
                    inv.equipped = s.equipped.clone();
                    // Economy Stage F: gear instances (Loom upgrades, bound pieces).
                    inv.gear = s.gear.clone();
                    // Economy Stage A: nothing before the restore belongs to the restored purse.
                    inv.ledger.clear();
                    p.last_inv = Some(s.clone());
                }
                // A brand-new character: its starting purse is audited as such and written now.
                None => {
                    // Economy integrity: the starting purse once per account (a re-roll starts with
                    // `economy.reroll_start_money`); the claim is recorded for the account.
                    let sw = crate::economy::Switches::env();
                    inv.money = crate::economy::starting_money(save.start_paid, sw);
                    // rc76: every new student starts in HL's school uniform and robe (Basic, bound).
                    if let Some(cat) = cat.as_deref() {
                        let kit = crate::inventory::starter_kit(cat, &mut inv);
                        if !kit.is_empty() {
                            info!("persist: \"{}\" starts in {}", save.row.name, kit.join(" + "));
                        }
                    }
                    if sw.account_once
                        && let Some(store) = &store
                    {
                        let a = p.account_id;
                        store.save("start purse claim", move |r| r.claim_account(a, crate::economy::START_CLAIM, now()).map(|_| ()));
                    }
                    let snap = inv_snapshot(&inv);
                    let audit = audit_diff_ledger(&InvSnapshot::default(), &snap, Some("start"), &inv.ledger.take());
                    let (a, c) = (p.account_id, p.character_id);
                    if let Some(store) = &store {
                        let s2 = snap.clone();
                        store.save("starting inventory", move |r| r.save_inventory(a, c, &s2, &audit, now()));
                    }
                    p.last_inv = Some(snap);
                }
            }
            if let (Some(cat), Some(mut gp)) = (cat.as_deref(), gp) {
                crate::inventory::reapply_equipped(cat, &inv, &mut gp, &mut look);
            }
            if let Ok((mut inv_tx, _)) = links.get_mut(sp.link) {
                inv_tx.send::<ReliableChannel>(inv.sync());
            }
        }
        if let Ok((_, mut prog_tx)) = links.get_mut(sp.link) {
            prog_tx.send::<ReliableChannel>(ProgressSync {
                // What the player knows now (the join may have seeded the starting flames:
                // `floo::starting_discovered`), not just the saved rows.
                floo: disc.map_or_else(|| save.floo.clone(), |d| {
                    let mut v: Vec<String> = d.0.iter().cloned().collect();
                    v.sort();
                    v
                }),
                found: save.collectibles.iter().map(|(id, kind, name)| CollectibleFound { id: id.clone(), kind: kind.clone(), name: name.clone() }).collect(),
                looted: save.chests.iter().map(|(id, items)| ChestLooted { id: id.clone(), items: items.clone() }).collect(),
            });
        }
        info!(
            "persist: restored \"{}\"{} ({} item stack(s), {} gold, {} collectible(s), {} Floo point(s), {} chest(s), {:.0} min played)",
            save.row.name,
            if save.inventory.is_none() { " (new character: starting purse)" } else { "" },
            save.inventory.as_ref().map_or(0, |i| i.items.len()),
            save.inventory.as_ref().map_or(0, |i| i.money),
            save.collectibles.len(),
            save.floo.len(),
            save.chests.len(),
            save.state.as_ref().map_or(0.0, |s| s.playtime_s / 60.0)
        );
        commands.entity(e).remove::<Restore>();
        // rc169-accept (defect A): safe from creatures until the player acts (`conduct::JoinHold`).
        if crate::conduct::join_safe() {
            commands.entity(e).try_insert(crate::conduct::JoinHold::default());
        }
    }
}

/// Back into the dungeon a character logged out in, once it stands at the entrance.
pub fn resume_dungeons(
    mut commands: Commands,
    time: Res<Time>,
    factory: Option<Res<crate::dungeons::DungeonFactory>>,
    mut instances: ResMut<crate::dungeons::DungeonInstances>,
    mut q: Query<(Entity, &ResumeDungeon, &ServerPlayer, &Position, &mut shared::net::DungeonFx), (Without<crate::TpHold>, Without<crate::floo::FlooHold>)>,
) {
    for (e, r, sp, pos, mut fx) in &mut q {
        if !sp.placed {
            continue;
        }
        if let Some(f) = factory.as_deref() {
            let here = pos.0 - Vec3::Y * FLOAT_HEIGHT;
            crate::dungeons::resume_inside(&mut commands, &mut instances, f, e, here, &r.key, r.feet, r.yaw, time.elapsed_secs(), &mut fx);
        }
        commands.entity(e).remove::<ResumeDungeon>();
    }
}

// ---------------------------------------------------------------------------
// Saves
// ---------------------------------------------------------------------------

/// Inventory on change; Floo on growth; appearance on change; state periodically / on a world change.
pub fn save_changes(
    time: Res<Time>,
    cfg: Res<PersistConfig>,
    store: Option<Res<Store>>,
    // (Optional: a server without the game DB has no inventory, and its players' periodic
    // state saves must still run; M05 hard-kill run, gameplay v5.)
    mut players: Query<(
        Option<Ref<crate::inventory::Inventory>>,
        &mut Persisted,
        Ref<crate::floo::Discovered>,
        Ref<Appearance>,
        Ref<PlayerWorld>,
        &Position,
        &Rotation,
        &Vitals,
    ), Without<Restore>>,
) {
    let Some(store) = store.as_deref() else { return };
    let now_s = time.elapsed_secs();
    for (inv, mut p, disc, look, world, pos, rot, vit) in &mut players {
        if p.frozen {
            continue;
        }
        if let Some(inv) = inv.filter(|i| i.is_changed()) {
            save_inventory_if_changed(store, &mut p, &inv);
        }
        if disc.is_changed() && disc.0.len() != p.last_floo.len() {
            let new: Vec<String> = disc.0.difference(&p.last_floo).cloned().collect();
            if !new.is_empty() {
                p.last_floo.extend(new.iter().cloned());
                let c = p.character_id;
                store.save("floo discoveries", move |r| r.add_floo(c, &new, now()));
            }
        }
        if look.is_changed() && !look.is_added() {
            let (c, a) = (p.character_id, Appearance::clone(&look));
            store.save("appearance", move |r| r.set_appearance(c, &a));
        }
        let world_changed = world.is_changed() && !world.is_added();
        if world_changed || now_s >= p.next_state_save {
            p.next_state_save = now_s + cfg.save_every_s;
            let st = state_of(&p, pos, rot, &world, vit, now_s);
            let c = p.character_id;
            store.save("character state", move |r| r.save_state(c, &st, now()));
        }
    }
}

/// Collectibles and chest claims as `collectibles.rs` reports them.
pub fn save_claims(store: Option<Res<Store>>, mut found: MessageReader<CollectibleClaimed>, mut chests: MessageReader<ChestClaimed>, players: Query<&Persisted>) {
    for f in found.read() {
        let (Some(store), Ok(p)) = (store.as_deref(), players.get(f.player)) else { continue };
        if p.frozen {
            continue;
        }
        let (c, f) = (p.character_id, f.clone());
        store.save("collectible", move |r| r.add_collectible(c, &f.id, &f.kind, f.name.as_deref(), now()));
    }
    for ch in chests.read() {
        let (Some(store), Ok(p)) = (store.as_deref(), players.get(ch.player)) else { continue };
        if p.frozen {
            continue;
        }
        let (a, c, ch) = (p.account_id, p.character_id, ch.clone());
        store.save("chest claim", move |r| r.add_chest_claim(a, c, &ch.id, &ch.items, now()).map(|_| ()));
    }
}

/// Logout: the player's body is despawned with its link; save it on the way out.
pub fn on_player_removed(
    trigger: On<Remove, Persisted>,
    time: Res<Time>,
    store: Option<Res<Store>>,
    mut q: Query<(&mut Persisted, &PlayerName, &Position, &Rotation, &PlayerWorld, &Vitals, Option<&crate::inventory::Inventory>)>,
) {
    let Some(store) = store.as_deref() else { return };
    let Ok((mut p, name, pos, rot, world, vit, inv)) = q.get_mut(trigger.entity) else { return };
    if p.frozen {
        return;
    }
    save_everything(store, &mut p, pos, rot, world, vit, inv, time.elapsed_secs());
    // Shared store phase 3: the account may join another realm now (after the save: FIFO).
    let a = p.account_id;
    store.save("lease", move |r| r.release_lease(a));
    info!("persist: saved \"{}\" on logout", name.0);
}

/// Graceful shutdown (`/quit`, Ctrl+C): save every player, then flush and close the store.
pub fn flush_on_exit(
    mut exits: MessageReader<AppExit>,
    time: Res<Time>,
    store: Option<Res<Store>>,
    thread: Option<ResMut<StoreThread>>,
    mut q: Query<(&mut Persisted, &Position, &Rotation, &PlayerWorld, &Vitals, Option<&crate::inventory::Inventory>)>,
) {
    if exits.read().next().is_none() {
        return;
    }
    let (Some(store), Some(mut thread)) = (store, thread) else { return };
    let mut n = 0;
    for (mut p, pos, rot, world, vit, inv) in &mut q {
        if !p.frozen {
            save_everything(&store, &mut p, pos, rot, world, vit, inv, time.elapsed_secs());
            p.frozen = true;
            n += 1;
        }
    }
    info!("persist: shutting down; saved {n} player(s), flushing the store");
    // Shared store phase 3: everyone here may join another realm at once.
    store.save("leases", |r| r.release_realm_leases().map(|_| ()));
    thread.shutdown();
    // Shared store phase 6a: a stop while the database stayed away loses what it couldn't write (the store
    // logged which jobs, by kind).
    if store.dropped() > 0 {
        error!("persist: {} store job(s) were not written before the stop", store.dropped());
    }
}

// ---------------------------------------------------------------------------
// Backups & admin
// ---------------------------------------------------------------------------

/// `days since 1970-01-01` -> (year, month, day) (proleptic Gregorian, Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `openhl-YYYYMMDD-HHMMSS.db` for Unix time `t` (UTC).
pub fn backup_name(t: i64) -> String {
    let (y, m, d) = civil(t.div_euclid(86_400));
    let s = t.rem_euclid(86_400);
    format!("openhl-{y:04}{m:02}{d:02}-{:02}{:02}{:02}.db", s / 3600, s / 60 % 60, s % 60)
}

/// Starts a backup on the writer thread; prunes to the newest `keep` afterwards.
pub fn start_backup(store: &Store, dir: PathBuf, keep: usize) {
    store.exec(move |r| {
        let t = now();
        let path = dir.join(backup_name(t));
        match r.backup_to(&path) {
            Ok(()) => {
                let _ = r.set_meta("last_backup_day", &(t.div_euclid(86_400)).to_le_bytes());
                info!("persist: backup written to {}", path.display());
                prune_backups(&dir, keep);
            }
            Err(e) => error!("persist: backup to {} failed: {e:#}", path.display()),
        }
    });
}

/// Deletes all but the newest `keep` `<prefix>*.db` files in `dir` (start-up backups).
fn prune_named(dir: &std::path::Path, prefix: &str, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_file() && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(prefix) && n.ends_with(".db"))).collect();
    files.sort();
    let extra = files.len().saturating_sub(keep.max(1));
    for f in files.into_iter().take(extra) {
        if let Err(e) = std::fs::remove_file(&f) {
            warn!("persist: couldn't prune {}: {e}", f.display());
        }
    }
}

/// Deletes all but the newest `keep` `openhl-*.db` backups in `dir` (only files this module names).
fn prune_backups(dir: &std::path::Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("openhl-") && n.ends_with(".db") && n.len() == "openhl-YYYYMMDD-HHMMSS.db".len()))
        .collect();
    files.sort();
    let extra = files.len().saturating_sub(keep.max(1));
    for f in files.into_iter().take(extra) {
        match std::fs::remove_file(&f) {
            Ok(()) => info!("persist: pruned old backup {}", f.display()),
            Err(e) => warn!("persist: couldn't prune {}: {e}", f.display()),
        }
    }
}

/// Once a day at `--backup-hour` (UTC): the nightly backup (checked every minute).
pub fn nightly_backup(time: Res<Time<Real>>, mut next: Local<f32>, mut pending: Local<Option<mpsc::Receiver<i64>>>, cfg: Res<PersistConfig>, store: Option<Res<Store>>) {
    let Some(store) = store.as_deref().filter(|_| cfg.db_backups.is_none()) else { return };
    if let Some(rx) = pending.as_ref() {
        if let Ok(last_day) = rx.try_recv() {
            *pending = None;
            let t = now();
            let (day, hour) = (t.div_euclid(86_400), (t.rem_euclid(86_400) / 3600) as u32);
            if day > last_day && hour >= cfg.backup_hour_utc {
                start_backup(store, cfg.backup_dir.clone(), cfg.backup_keep);
            }
        }
        return;
    }
    if time.elapsed_secs() < *next {
        return;
    }
    *next = time.elapsed_secs() + 60.0;
    *pending = Some(store.call(|r| r.meta("last_backup_day").ok().flatten().and_then(|v| v.try_into().ok()).map_or(i64::MIN, i64::from_le_bytes)));
}

/// `/save`, `/backup`, `/give <name> <item> [qty]`, `/gold <name> <+-n>`.
pub fn admin_commands(
    mut cmds: ResMut<PersistCommands>,
    time: Res<Time>,
    cfg: Res<PersistConfig>,
    store: Option<Res<Store>>,
    mut players: Query<(&PlayerName, &ServerPlayer, Option<&mut Persisted>, Option<&mut crate::inventory::Inventory>, &Position, &Rotation, &PlayerWorld, &Vitals)>,
    mut links: Query<&mut MessageSender<InventorySync>, With<ClientOf>>,
    catalog: Option<Res<crate::inventory::ItemCatalog>>,
) {
    for line in std::mem::take(&mut cmds.0) {
        let w: Vec<&str> = line.split_whitespace().collect();
        let Some(store) = store.as_deref() else {
            println!("persistence is off (--no-db)");
            continue;
        };
        match w.first().copied() {
            Some("/save") => {
                let mut n = 0;
                for (_, _, p, inv, pos, rot, world, vit) in &mut players {
                    if let Some(mut p) = p.filter(|p| !p.frozen) {
                        save_everything(store, &mut p, pos, rot, world, vit, inv.as_deref(), time.elapsed_secs());
                        n += 1;
                    }
                }
                println!("saving {n} player(s)");
            }
            // M11 operator recovery (an account without a recovery code, or one that lost it): a
            // temporary password, printed here only; every session of the account ends. The
            // player logs in with it and changes it (`/v1/password`).
            Some("/resetpassword") => {
                let Some(user) = w.get(1).map(|u| u.to_string()) else {
                    println!("usage: /resetpassword <account>");
                    continue;
                };
                let temp = match crate::auth::new_recovery_code() {
                    Ok(c) => crate::auth::normalize_recovery(&c)[..16].to_owned(),
                    Err(e) => {
                        println!("/resetpassword: {e:#}");
                        continue;
                    }
                };
                let hash = match crate::auth::hash_password(&temp) {
                    Ok(h) => h,
                    Err(e) => {
                        println!("/resetpassword: {e:#}");
                        continue;
                    }
                };
                store.save("reset password", move |r| {
                    match r.account_by_name(&user)? {
                        Some(a) if !a.dev => {
                            r.set_password(a.id, &hash)?;
                            r.revoke_all_sessions(a.id)?;
                            println!("/resetpassword: \"{user}\" can now log in with the temporary password {temp} (all sessions ended); ask them to change it");
                            info!("persist: operator reset the password of \"{user}\"");
                        }
                        _ => println!("/resetpassword: no registered account \"{user}\""),
                    }
                    Ok(())
                });
            }
            // rc76 (owner ruling 3): `/admin claim` makes the reserved `admin` account once (it can't be
            // registered over HTTP), with a random password nobody sees; then `/resetpassword admin` prints a
            // temporary password here, to log in with and change.
            Some("/admin") if w.get(1).copied() == Some("claim") => {
                let pw = match crate::auth::new_recovery_code() {
                    Ok(c) => c,
                    Err(e) => {
                        println!("/admin claim: {e:#}");
                        continue;
                    }
                };
                let hash = match crate::auth::hash_password(&pw) {
                    Ok(h) => h,
                    Err(e) => {
                        println!("/admin claim: {e:#}");
                        continue;
                    }
                };
                store.save("admin claim", move |r| {
                    match r.create_account(crate::auth::names::ADMIN, &hash, now())? {
                        Ok(a) => {
                            println!("/admin claim: account \"admin\" made (id {}); run /resetpassword admin for a temporary password", a.id);
                            info!("persist: operator made the admin account");
                        }
                        Err(e) => println!("/admin claim: {e} (it exists already: /resetpassword admin)"),
                    }
                    Ok(())
                });
            }
            Some("/admin") => println!("usage: /admin claim"),
            Some("/backup") if cfg.db_backups.is_some() => println!("backups: {}", cfg.db_backups.as_deref().unwrap_or_default()),
            Some("/backup") => {
                start_backup(store, cfg.backup_dir.clone(), cfg.backup_keep);
                println!("backup started (into {})", cfg.backup_dir.display());
            }
            Some(cmd @ ("/give" | "/gold")) => {
                let Some((_, sp, p, inv, ..)) = w.get(1).and_then(|n| players.iter_mut().find(|q| q.0.0.eq_ignore_ascii_case(n))) else {
                    println!("usage: /give <name> <item> [qty] | /gold <name> <+-amount>");
                    continue;
                };
                let Some(mut inv) = inv else {
                    println!("inventory is off on this server");
                    continue;
                };
                // Server hardening: a frozen body (an older session on its way out) is never written again.
                if p.as_ref().is_some_and(|p| p.frozen) {
                    println!("{cmd}: that session is logging out; try again once they rejoin");
                    continue;
                }
                if cmd == "/give" {
                    let (Some(item), qty) = (w.get(2), w.get(3).and_then(|q| q.parse::<u32>().ok()).unwrap_or(1)) else {
                        println!("usage: /give <name> <item> [qty]");
                        continue;
                    };
                    match inv.items.iter_mut().find(|s| s.id == *item) {
                        Some(s) => s.qty += qty,
                        None => inv.items.push(ItemStack { id: (*item).to_owned(), qty }),
                    }
                    println!("gave {qty} x {item}");
                    // A typo or display name (`Wiggenweld` for `WoundCleaning`) is given as typed, but drawn as an unknown item.
                    if catalog.as_deref().is_some_and(|c| !c.known(item)) && shared::inventory::consumable(item).is_none() {
                        println!("/give: {item} is not an HL item id; it shows as an unknown item");
                    }
                } else {
                    let Some(d) = w.get(2).and_then(|d| d.parse::<i64>().ok()) else {
                        println!("usage: /gold <name> <+-amount>");
                        continue;
                    };
                    crate::economy::adjust(&mut inv, d, crate::economy::Reason::Admin);
                    println!("gold now {}", inv.money);
                }
                if let Some(mut p) = p {
                    p.pending_reason = Some("admin");
                }
                if let Ok(mut tx) = links.get_mut(sp.link) {
                    tx.send::<ReliableChannel>(inv.sync());
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc89: while the fall guard marks the body unsafe its saves write the last safe footing; a
    /// body on safe ground (or a non-finite override) saves where it stands.
    #[test]
    fn unsafe_bodies_save_their_last_safe_footing() {
        let mut p = Persisted::new(1, 2, 0.0, None, 30.0);
        let body = Position(Vec3::new(-75.8, -150.0 + FLOAT_HEIGHT, -266.3));
        let (rot, world, vit) = (Rotation::default(), PlayerWorld::Overland, Vitals::default());
        let feet = |p: &Persisted| Vec3::from_array(state_of(p, &body, &rot, &world, &vit, 1.0).feet);
        assert!(feet(&p).distance(Vec3::new(-75.8, -150.0, -266.3)) < 1e-3);
        p.save_feet = Some((Vec3::new(-75.8, -33.6, -266.3), PlayerWorld::Overland));
        assert_eq!(feet(&p), Vec3::new(-75.8, -33.6, -266.3));
        p.save_feet = Some((Vec3::NAN, PlayerWorld::Overland));
        assert!(feet(&p).distance(Vec3::new(-75.8, -150.0, -266.3)) < 1e-3, "a non-finite override is ignored");
        // rc149: a dungeon's footing is never written as an Overland spot (a world change saved before the guard ran).
        p.save_feet = Some((Vec3::new(139.0, -75.4, -86.0), PlayerWorld::Dungeon("OneEyedWitch_Dungeon".into())));
        assert!(feet(&p).distance(Vec3::new(-75.8, -150.0, -266.3)) < 1e-3, "another world's footing is ignored");
        let inside = PlayerWorld::Dungeon("OneEyedWitch_Dungeon".into());
        assert_eq!(Vec3::from_array(state_of(&p, &body, &rot, &inside, &vit, 1.0).feet), Vec3::new(139.0, -75.4, -86.0));
    }

    #[test]
    fn dev_relog_keeps_server_wardrobe() {
        let stored = Appearance { wand: shared::wands::WandLook { tip: 4, handle: 1, wood: 7, ..Default::default() }, broom: 6, broom_tier: 2, hair_style: 3, ..Default::default() };
        let mut hello = Appearance { hair_style: 9, ..Default::default() };
        keep_server_wardrobe(&mut hello, &stored);
        assert_eq!((hello.wand, hello.broom, hello.broom_tier, hello.hair_style), (stored.wand, 6, 2, 9));
    }

    #[test]
    fn audit_kinds() {
        let a = InvSnapshot { money: 100, items: vec![("Potion".into(), 2)], ..Default::default() };
        let buy = InvSnapshot { money: 80, items: vec![("Potion".into(), 3)], ..a.clone() };
        let e = audit_diff(&a, &buy, None);
        assert_eq!(e.len(), 2);
        assert!(e.iter().all(|e| e.kind == "buy"));
        assert_eq!(e[0].gold_delta, -20);
        assert_eq!(e[1].qty_delta, 1);
        // Equipping moves an item, it doesn't create one: no audit.
        let mut worn = a.clone();
        worn.items[0].1 = 1;
        worn.equipped[0] = Some("Potion".into());
        assert!(audit_diff(&a, &worn, None).is_empty());
        let used = InvSnapshot { items: vec![("Potion".into(), 1)], ..a.clone() };
        assert_eq!(audit_diff(&a, &used, None)[0].kind, "use");
        assert_eq!(audit_diff(&a, &used, Some("admin"))[0].kind, "admin");
    }

    /// G35: a character saved knocked out (in any world) comes back in the Hospital Wing, not
    /// where it fell; a living one comes back where it left.
    #[test]
    fn knocked_out_save_wakes_in_the_ward() {
        let save = |world: &str, hp: f32| CharacterSave {
            row: crate::store::CharacterRow { id: 1, account_id: 1, name: "Ada".into(), appearance: Appearance::default() },
            state: Some(crate::store::CharState { world: world.into(), feet: [5.0, 1.0, 5.0], yaw: 0.5, hp, mana: 0.0, ancient: 0.0, playtime_s: 0.0 }),
            inventory: None,
            collectibles: vec![],
            floo: vec![],
            chests: vec![],
            start_paid: false,
        };
        let ward = Vec3::new(100.0, 20.0, 100.0);
        for world in ["overland", "dungeon:SomeDungeon"] {
            let (feet, _, resume) = spawn_point(Some(&save(world, 0.0)), &[], Some(ward)).expect("a spawn");
            assert_eq!(feet, ward, "{world}: KO'd save wakes in the ward");
            assert!(resume.is_none(), "{world}: not taken back into the dungeon");
        }
        let (feet, _, _) = spawn_point(Some(&save("overland", 40.0)), &[], Some(ward)).unwrap();
        assert_eq!(feet, Vec3::new(5.0, 1.0, 5.0));
    }

    /// M06: `persist.world.*` decides which world-state rows a startup clears; the defaults keep
    /// everything, and a reset kind clears only its own prefix. Plus the startup purge on a store.
    #[test]
    fn world_policy_clears_only_reset_kinds() {
        world_policy::register();
        let keys = ["obj:Brazier_1", "react:Barrel_2", "school:cup:7", "plugin-kv:x", "objective"];
        assert!(world_policy::to_clear(keys.iter().copied()).is_empty(), "defaults: all durable");
        let mut l = shared::props::Layers::default();
        l.set_console("persist.world.shared_puzzles", &shared::props::PropValue::Str("reset".into())).unwrap();
        assert_eq!(world_policy::to_clear(keys.iter().copied()), vec!["obj:Brazier_1".to_owned()]);
        assert!(!world_policy::durable("shared_puzzles") && world_policy::durable("broken_props"));
        assert!(l.set_console("persist.world.house_cup", &shared::props::PropValue::Str("sometimes".into())).is_err(), "choices are enforced");
        let dir = crate::store::tests::scratch("m06");
        std::fs::create_dir_all(&dir).unwrap();
        let (store, thread) = Store::open(&dir.join("store.db")).unwrap();
        store.call_blocking(|r| {
            for k in ["obj:Brazier_1", "react:Barrel_2"] {
                r.set_world_state(k, Some("x"), 1).unwrap();
            }
        })
        .unwrap();
        assert_eq!(apply_world_policy(&store).unwrap(), 1);
        let left = store.call_blocking(|r| r.world_state().unwrap()).unwrap();
        assert_eq!(left.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), vec!["react:Barrel_2"]);
        l.reset_console("persist.world.shared_puzzles").unwrap();
        drop((store, thread));
    }

    #[test]
    fn backup_names() {
        assert_eq!(backup_name(0), "openhl-19700101-000000.db");
        assert_eq!(backup_name(1_790_000_000), "openhl-20260921-141320.db");
        assert_eq!(civil(20_000), (2024, 10, 4));
    }

    #[test]
    fn a_postgres_store_takes_no_file_backups() {
        assert_eq!(PersistConfig::db_backups_for(std::path::Path::new("postgres://openhl@db.example:5432/openhl?sslmode=verify-full")).as_deref(), Some("RDS snapshots/PITR"));
        assert_eq!(PersistConfig::db_backups_for(std::path::Path::new("C:/OpenHL/server/openhl.db")), None);
    }

    #[test]
    fn identify_rules() {
        let hello = Hello { name: "Ada".into(), version: "x".into(), bot: false, appearance: Default::default() };
        assert_eq!(identify(AuthMode::Dev, true, Some(5), None, &hello, None, None), Ok(Identity::Dev { name: "Ada".into() }));
        assert_eq!(identify(AuthMode::Dev, false, Some(5), None, &hello, None, None), Ok(Identity::Ephemeral));
        assert!(identify(AuthMode::Accounts, true, Some(5), None, &hello, None, None).is_err());
        let bot = Hello { bot: true, ..hello.clone() };
        assert_eq!(identify(AuthMode::Dev, true, Some(5), None, &bot, None, None), Ok(Identity::Ephemeral));
        // A token binding counts only once, and only for the client id it was issued to.
        let issued = IssuedTokens::default();
        let b = TokenBinding { account_id: 3, character_id: 9 };
        issued.issue(77, b);
        let ud = b.encode();
        assert!(identify(AuthMode::Accounts, true, Some(78), Some(&ud), &hello, Some(&issued), None).is_err());
        assert_eq!(identify(AuthMode::Accounts, true, Some(77), Some(&ud), &hello, Some(&issued), None), Ok(Identity::Account { account_id: 3, character_id: 9 }));
        assert!(identify(AuthMode::Accounts, true, Some(77), Some(&ud), &hello, Some(&issued), None).is_err());
        // A join-ticket session's token joins only from that session's address (IPv4-mapped counts as IPv4).
        let home: std::net::IpAddr = "203.0.113.7".parse().unwrap();
        issued.issue_bound(80, b, Some(home));
        assert!(identify(AuthMode::Accounts, true, Some(80), Some(&ud), &hello, Some(&issued), Some("198.51.100.1".parse().unwrap())).is_err(), "another address");
        assert!(identify(AuthMode::Accounts, true, Some(80), Some(&ud), &hello, Some(&issued), Some(home)).is_err(), "spent by the refused try");
        issued.issue_bound(81, b, Some(home));
        assert!(identify(AuthMode::Accounts, true, Some(81), Some(&ud), &hello, Some(&issued), None).is_err(), "no address known: refused");
        issued.issue_bound(82, b, Some(home));
        assert!(identify(AuthMode::Accounts, true, Some(82), Some(&ud), &hello, Some(&issued), Some("::ffff:203.0.113.7".parse().unwrap())).is_ok());
    }
}
