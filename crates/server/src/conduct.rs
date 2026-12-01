//! The Ministry's view of a player (fun review 2026-10-31, backlog #6 and the respawn finding): what
//! the **Dark** flag does, the PvP rule that sets it, and the Hospital Wing's spawn grace. Server
//! only; no wire change.
//!
//! - [`DarkFlag`] (progression.md §5.2), set by a fence patrol catch (`vivarium`) or by knocking out
//!   a player [`DARK_KO_LEVELS`] Combat Levels below you ([`ko_rules`]; not in a duel both opened,
//!   never for knocking out someone already Dark). It lasts [`DARK_KO_S`] and survives a relog
//!   (`world_state` `conduct:dark:<character>`). While it lasts:
//!   - shopkeepers, commissions and Market stalls refuse you (`HogsmeadeBarred::refusal`; the
//!     Gringotts goblins still deal);
//!   - curfew watchers catch you on sight, as professors do (`school::curfew`);
//!   - with `combat.pvp_consent` on, anyone may attack you ([`dark_id`] in `combat`);
//!   - the first player to knock you out earns their house [`BOUNTY_HOUSE_POINTS`].
//!
//!   You are told on an HL toast, and players within [`WARN_RADIUS_M`] hear of it. A nameplate
//!   marker needs a replicated component (a wire change): hand-off.
//! - [`SpawnGrace`]: from waking in the Hospital Wing until [`SPAWN_GRACE_S`] after the end of
//!   the respawn's loading hold, player hits on you are cancelled ([`grace_gate`] in the
//!   `HitGate`); it ends early the moment you attack a player.
//!
//! Escapes: `OPENHL_DARK_SHOPS`, `OPENHL_DARK_CURFEW`, `OPENHL_DARK_PVP`, `OPENHL_DARK_KO_RULE`,
//! `OPENHL_DARK_BOUNTY`, `OPENHL_DARK_PERSIST`, `OPENHL_SPAWN_GRACE`, `OPENHL_SPAWN_GRACE_AT_WAKE` (`=0`: that
//! rule is off).

#![allow(clippy::type_complexity, clippy::too_many_arguments)]

use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, RwLock, mpsc},
};

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{
    combat::{CombatState, PlayerId},
    net::{PlayerName, ReliableChannel},
    quests::{NoticeKind, QuestNotice, Txt},
};

use crate::{ServerPlayer, persist::Persisted, store::Store};

pub mod tuning {
    shared::tunables! {
        prefix = "conduct";
        /// Knocking out a player this many Combat Levels below you marks you Dark (progression.md
        /// §5.2; 0 = never).
        #[prop(min = 0.0, max = 50.0)]
        pub static DARK_KO_LEVELS: u8 = 8;
        /// How long that Dark flag lasts (s).
        #[prop(unit = "s", min = 0.0)]
        pub static DARK_KO_S: i64 = 1_800;
        /// House points the knock-out that sets Dark costs the attacker's house.
        #[prop(min = 0.0)]
        pub static DARK_KO_HOUSE_POINTS: i32 = 10;
        /// House points for the first player who knocks a Dark player out (once per flag).
        #[prop(min = 0.0)]
        pub static BOUNTY_HOUSE_POINTS: i32 = 5;
        /// Players within this distance hear that someone was marked Dark (m).
        #[prop(unit = "m", min = 0.0)]
        pub static WARN_RADIUS_M: f32 = 40.0;
        /// After a Hospital Wing respawn, other players' hits are cancelled this long (s; 0 = none).
        #[prop(unit = "s", min = 0.0, max = 120.0)]
        pub static SPAWN_GRACE_S: f32 = 12.0;
    }
}
pub use tuning::*;

/// The escapes, read once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    pub shops: bool,
    pub curfew: bool,
    pub pvp: bool,
    pub ko_rule: bool,
    pub bounty: bool,
    pub persist: bool,
    pub grace: bool,
}

impl Rules {
    pub const ON: Rules = Rules { shops: true, curfew: true, pvp: true, ko_rule: true, bounty: true, persist: true, grace: true };
}

pub fn rules() -> Rules {
    static R: std::sync::OnceLock<Rules> = std::sync::OnceLock::new();
    *R.get_or_init(|| {
        let on = shared::social::env_on;
        let r = Rules {
            shops: on("OPENHL_DARK_SHOPS"),
            curfew: on("OPENHL_DARK_CURFEW"),
            pvp: on("OPENHL_DARK_PVP"),
            ko_rule: on("OPENHL_DARK_KO_RULE"),
            bounty: on("OPENHL_DARK_BOUNTY"),
            persist: on("OPENHL_DARK_PERSIST"),
            grace: on("OPENHL_SPAWN_GRACE"),
        };
        if r != Rules::ON {
            warn!("conduct: escapes set: {r:?}");
        }
        r
    })
}

// ---------------------------------------------------------------------------
// The Dark flag
// ---------------------------------------------------------------------------

/// A Dark flag (progression.md §5.2): a mark of a crime until `until` (Unix seconds).
#[derive(Component, Clone, Copy, Debug)]
pub struct DarkFlag {
    pub until: i64,
}

/// The first player to knock this Dark player out was paid (one bounty per flag).
#[derive(Component, Clone, Copy, Debug)]
pub struct BountyPaid;

/// The Dark players this frame (curfew watchers, shops).
#[derive(Resource, Default, Debug)]
pub struct DarkSet(pub HashSet<Entity>);

/// The Dark players' ids, for `combat`'s consent checks (which see ids, not entities).
static DARK_IDS: RwLock<Option<HashSet<u64>>> = RwLock::new(None);

/// With `combat.pvp_consent` on: may anyone attack this player (it is Dark)?
pub fn dark_id(id: u64) -> bool {
    DARK_IDS.read().ok().is_some_and(|s| s.as_ref().is_some_and(|s| s.contains(&id)))
}

/// Marks a player Dark until `until` (the announcement follows in [`follow_dark`]) and saves it.
pub fn mark_dark(commands: &mut Commands, e: Entity, until: i64, character: Option<i64>, store: Option<&Store>) {
    commands.entity(e).try_insert(DarkFlag { until }).try_remove::<BountyPaid>();
    if let (true, Some(c), Some(s)) = (rules().persist, character, store) {
        let (k, v) = (key(c), until.to_string());
        s.save("dark flag", move |r| r.set_world_state(&k, Some(&v), crate::store::now()));
    }
}

fn key(character: i64) -> String {
    format!("conduct:dark:{character}")
}

/// The pure knock-out rule: does this knock-out mark the attacker Dark?
pub fn ko_marks_dark(attacker_cl: u8, victim_cl: u8, mutual_duel: bool, victim_dark: bool, levels: u8) -> bool {
    levels > 0 && !mutual_duel && !victim_dark && attacker_cl >= victim_cl.saturating_add(levels)
}

type StateLoad = Mutex<mpsc::Receiver<anyhow::Result<Vec<(String, String)>>>>;

/// Saved flags loaded at startup: character → until.
#[derive(Resource, Default)]
pub struct SavedDark {
    pub by_character: HashMap<i64, i64>,
    pub loaded: bool,
    loading: Option<StateLoad>,
}

fn start_load(store: Option<Res<Store>>, mut saved: ResMut<SavedDark>) {
    match store.as_deref() {
        Some(s) if rules().persist => saved.loading = Some(Mutex::new(s.call(|r| r.world_state()))),
        _ => saved.loaded = true,
    }
}

/// Shared store phase 3: another realm changed the shared world state (a Dark flag set there follows its
/// character here): the saved flags are loaded again.
fn reload_on_change(store: Option<Res<Store>>, refresh: Option<Res<crate::realm_sync::Refresh>>, mut seen: Local<u64>, mut saved: ResMut<SavedDark>) {
    let Some(g) = refresh.as_deref().map(|r| r.generation(crate::store::realm::topic::WORLD)) else { return };
    if g == *seen || saved.loading.is_some() || !rules().persist {
        return;
    }
    *seen = g;
    if let Some(s) = store.as_deref() {
        saved.loading = Some(Mutex::new(s.call(|r| r.world_state())));
    }
}

fn poll_load(mut saved: ResMut<SavedDark>) {
    let Some(rx) = saved.loading.take() else { return };
    let got = rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected));
    match got {
        Err(mpsc::TryRecvError::Empty) => saved.loading = Some(rx),
        Ok(Ok(rows)) => {
            let now = crate::store::now();
            saved.by_character = rows
                .iter()
                .filter_map(|(k, v)| Some((k.strip_prefix("conduct:dark:")?.parse::<i64>().ok()?, v.parse::<i64>().ok()?)))
                .filter(|(_, until)| *until > now)
                .collect();
            saved.loaded = true;
            info!("conduct: {} Dark flag(s) still running", saved.by_character.len());
        }
        _ => saved.loaded = true,
    }
}

/// A joining character that is still Dark gets its flag back (once the saved flags are loaded).
fn restore_dark(mut commands: Commands, saved: Res<SavedDark>, joined: Query<Entity, Added<Persisted>>, all: Query<&Persisted, Without<DarkFlag>>, mut pending: Local<Vec<Entity>>) {
    pending.extend(joined.iter());
    if !saved.loaded || pending.is_empty() {
        return;
    }
    let now = crate::store::now();
    for e in std::mem::take(&mut *pending) {
        let Ok(p) = all.get(e) else { continue };
        if let Some(&until) = saved.by_character.get(&p.character_id).filter(|u| **u > now) {
            commands.entity(e).try_insert(DarkFlag { until });
        }
    }
}

type Links<'w, 's> = Query<'w, 's, &'static mut MessageSender<QuestNotice>, With<ClientOf>>;

fn toast(links: &mut Links, link: Entity, text: String) {
    if let Ok(mut tx) = links.get_mut(link) {
        tx.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Happening, header: Txt::en("Dark"), text: Txt::en(text), have: 0, need: 0, quest: None });
    }
}

/// Every frame: the Dark set for curfew, shops and combat; flags that ran out come off (and out of
/// the store); a new flag is announced to its holder and the players near them.
fn follow_dark(
    mut commands: Commands,
    store: Option<Res<Store>>,
    mut set: ResMut<DarkSet>,
    mut barred: Option<ResMut<crate::school::hogsmeade::HogsmeadeBarred>>,
    flagged: Query<(Entity, &DarkFlag, &PlayerId, Option<&Persisted>)>,
    changed: Query<(Entity, &DarkFlag, &PlayerName, &ServerPlayer, &Position), Changed<DarkFlag>>,
    players: Query<(Entity, &ServerPlayer, &Position)>,
    mut links: Links,
) {
    let now = crate::store::now();
    let r = rules();
    let mut ids = HashSet::new();
    set.0.clear();
    for (e, f, pid, p) in &flagged {
        if f.until <= now {
            commands.entity(e).try_remove::<(DarkFlag, BountyPaid)>();
            if let (true, Some(p), Some(s)) = (r.persist, p, store.as_deref()) {
                let k = key(p.character_id);
                s.save("dark flag", move |r| r.set_world_state(&k, None, crate::store::now()));
            }
            continue;
        }
        set.0.insert(e);
        ids.insert(pid.0);
    }
    if let Ok(mut g) = DARK_IDS.write() {
        *g = (r.pvp && !ids.is_empty()).then_some(ids);
    }
    if let Some(b) = barred.as_deref_mut() {
        b.1 = if r.shops { set.0.clone() } else { HashSet::new() };
    }
    for (e, f, name, sp, pos) in &changed {
        if f.until <= now {
            continue;
        }
        let mins = ((f.until - now) as f32 / 60.0).ceil() as i64;
        let mut what = vec![];
        if r.shops {
            what.push("shopkeepers won't serve you");
        }
        if r.curfew {
            what.push("curfew watchers know your face");
        }
        if r.pvp && shared::combat::PVP_CONSENT.get() {
            what.push("anyone may duel you");
        }
        let tail = if what.is_empty() { String::new() } else { format!(": {}", what.join(", ")) };
        toast(&mut links, sp.link, format!("The Ministry marks you Dark for {mins} min{tail}."));
        let radius = WARN_RADIUS_M.get();
        for (o, osp, opos) in &players {
            if o != e && opos.0.distance(pos.0) <= radius {
                toast(&mut links, osp.link, format!("The Ministry marks {} Dark.", name.0));
            }
        }
        info!("conduct: {} is Dark for {mins} min", name.0);
    }
}

/// Knock-outs between players: the ≥ [`DARK_KO_LEVELS`] rule and the bounty on a Dark player.
fn ko_rules(
    mut commands: Commands,
    mut kos: MessageReader<crate::combat::KnockedOut>,
    store: Option<Res<Store>>,
    mut ledger: Option<ResMut<crate::school::house::HouseLedger>>,
    mut players: Query<(&PlayerName, &ServerPlayer, &CombatState, Option<&mut crate::school::Student>, Option<&DarkFlag>, Has<BountyPaid>, Option<&Persisted>)>,
    mut links: Links,
) {
    let r = rules();
    for ko in kos.read() {
        let Some(killer) = ko.killer.filter(|k| *k != ko.victim) else { continue };
        let Ok([(kname, ksp, kst, mut kstu, kdark, _, kp), (vname, _, vst, vstu, vdark, bounty_paid, _)]) = players.get_many_mut([killer, ko.victim]) else { continue };
        let now = crate::store::now();
        let victim_dark = vdark.is_some_and(|f| f.until > now);
        let (kcl, vcl) = (kstu.as_deref().map_or(1, |s| s.cl), vstu.as_deref().map_or(1, |s| s.cl));
        if r.bounty && victim_dark && !bounty_paid {
            commands.entity(ko.victim).try_insert(BountyPaid);
            let pts = BOUNTY_HOUSE_POINTS.get();
            if pts > 0
                && let (Some(st), Some(l)) = (kstu.as_deref_mut(), ledger.as_deref_mut())
            {
                let cid = st.ids.map_or(0, |i| i.1);
                let op = l.award(st, pts, "brought a Dark wizard down", &vname.0, format!("bounty:{cid}:{}:{now}", ko.victim_id));
                crate::school::commit(store.as_deref(), st, None, vec![op]);
                toast(&mut links, ksp.link, format!("You brought {} down: {pts:+} house points.", vname.0));
            }
            info!("conduct: {} knocked out the Dark {}: bounty", kname.0, vname.0);
            continue;
        }
        let mutual = kst.duel && vst.duel;
        if !r.ko_rule || !ko_marks_dark(kcl, vcl, mutual, victim_dark, DARK_KO_LEVELS.get()) {
            continue;
        }
        let until = kdark.map_or(now, |f| f.until.max(now)) + DARK_KO_S.get();
        mark_dark(&mut commands, killer, until, kp.map(|p| p.character_id), store.as_deref());
        let hp = DARK_KO_HOUSE_POINTS.get();
        if hp > 0
            && let (Some(st), Some(l)) = (kstu.as_deref_mut(), ledger.as_deref_mut())
        {
            let cid = st.ids.map_or(0, |i| i.1);
            let op = l.award(st, -hp, "knocked out a much younger student", &vname.0, format!("darkko:{cid}:{}:{now}", ko.victim_id));
            crate::school::commit(store.as_deref(), st, None, vec![op]);
        }
        info!("conduct: {} (CL {kcl}) knocked out {} (CL {vcl}): marked Dark, -{hp} house points", kname.0, vname.0);
    }
}

// ---------------------------------------------------------------------------
// Spawn grace
// ---------------------------------------------------------------------------

/// Knocked out: waiting to wake in the Hospital Wing (the grace starts when the body wakes and the
/// respawn's loading hold ends).
#[derive(Component, Clone, Copy, Debug)]
pub struct AwaitingWake;

/// Player hits on this body are cancelled until `until` (`Time<Real>` seconds) or its first attack
/// on a player.
#[derive(Component, Clone, Copy, Debug)]
pub struct SpawnGrace {
    pub until: f32,
}

fn note_kos(mut commands: Commands, mut kos: MessageReader<crate::combat::KnockedOut>, players: Query<(), With<ServerPlayer>>) {
    if !rules().grace || SPAWN_GRACE_S.get() <= 0.0 {
        kos.clear();
        return;
    }
    for ko in kos.read() {
        if players.contains(ko.victim) {
            commands.entity(ko.victim).try_insert(AwaitingWake).try_remove::<SpawnGrace>();
        }
    }
}

/// UI-fix pass (RC59 gate defect): the grace covers the body from the moment it wakes, through the
/// respawn's loading hold, until [`SPAWN_GRACE_S`] after the hold ends. RC59 started it only when the
/// hold ended, so a hit could land in the ~0.2 s between waking and the hold release.
/// `OPENHL_SPAWN_GRACE_AT_WAKE=0`: the RC59 start (hold end only).
pub fn grace_at_wake() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_SPAWN_GRACE_AT_WAKE"))
}

/// The body woke: the grace starts (and is held at its full length while the respawn hold lasts);
/// the hold ended: the grace runs its [`SPAWN_GRACE_S`].
fn start_grace(mut commands: Commands, time: Res<Time<Real>>, timeline: Res<lightyear::prelude::LocalTimeline>, q: Query<(Entity, &CombatState, Has<crate::transit::TpHold>), With<AwaitingWake>>) {
    let tick = timeline.tick().0;
    let until = time.elapsed_secs() + SPAWN_GRACE_S.get();
    for (e, st, held) in &q {
        if st.knocked_out(tick) {
            continue;
        }
        if held {
            if grace_at_wake() {
                commands.entity(e).try_insert(SpawnGrace { until });
            }
            continue;
        }
        commands.entity(e).try_remove::<AwaitingWake>().try_insert(SpawnGrace { until });
    }
}

/// Cancels player hits on a body in its grace; the body's own attack on a player ends it.
pub fn grace_gate(mut commands: Commands, time: Res<Time<Real>>, mut pending: ResMut<crate::combat::PendingHits>, grace: Query<&SpawnGrace>) {
    if pending.0.is_empty() || grace.is_empty() {
        return;
    }
    let now = time.elapsed_secs();
    for hit in pending.0.iter_mut().filter(|h| h.victim_is_player && h.attacker_is_player && !h.cancelled) {
        if let Some(a) = hit.attacker
            && a != hit.victim
            && grace.contains(a)
        {
            commands.entity(a).try_remove::<SpawnGrace>();
            continue;
        }
        if grace.get(hit.victim).is_ok_and(|g| g.until > now) {
            hit.cancelled = true;
        }
    }
}

/// rc166-walk: a player still pinned in a jump (`TpHold` / `FlooHold` / `DungeonHold`: behind the client's travel
/// curtain, unable to see or act) takes no hits from creatures: a newcomer arriving at the fight marker was knocked out
/// by Woodlouse Spiders before the curtain lifted, twice. Player hits there are `grace_gate`'s. `OPENHL_TRANSIT_SAFE=0`:
/// as before.
pub fn transit_gate(
    mut commands: Commands,
    mut pending: ResMut<crate::combat::PendingHits>,
    held: Query<(), Or<(With<crate::transit::TpHold>, With<crate::floo::FlooHold>, With<crate::dungeons::DungeonHold>, With<JoinHold>)>>,
    joining: Query<(), With<JoinHold>>,
) {
    if pending.0.is_empty() || held.is_empty() {
        return;
    }
    // rc169-accept: a player who attacks is playing: the login hold ends.
    for hit in pending.0.iter().filter(|h| h.attacker_is_player && !h.cancelled) {
        if let Some(a) = hit.attacker
            && joining.contains(a)
        {
            commands.entity(a).try_remove::<JoinHold>();
        }
    }
    for hit in pending.0.iter_mut().filter(|h| h.victim_is_player && !h.attacker_is_player && h.attacker.is_some() && !h.cancelled) {
        if held.contains(hit.victim) {
            hit.cancelled = true;
        }
    }
}

/// rc169-accept (defect A): a character that logged out near enemies was knocked out behind the login loading screen
/// (the join has no `Transit`, so no hold). The restored body carries this until its player acts: it moves
/// [`JOIN_HOLD_MOVE_M`] off the spot it joined at, or attacks; at most [`JOIN_HOLD_MAX_S`] (the client's own cap
/// before it starts play regardless). Creature hits on it are cancelled by [`transit_gate`]. `OPENHL_JOIN_SAFE=0`: none.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct JoinHold {
    /// `Time<Real>` seconds and feet when first seen (set by [`end_join_hold`]).
    pub since: Option<f32>,
    pub at: Option<Vec3>,
}

/// The login hold's longest life (real s).
pub const JOIN_HOLD_MAX_S: f32 = 60.0;
/// Moving this far (horizontally) from the join spot ends the login hold (m).
pub const JOIN_HOLD_MOVE_M: f32 = 1.5;

/// rc169-accept: `OPENHL_JOIN_SAFE` (on).
pub fn join_safe() -> bool {
    shared::social::env_on("OPENHL_JOIN_SAFE") && transit_safe()
}

/// Whether a login hold seen `since` at `at` is over at `now` with the body at `pos`.
pub fn join_hold_over(since: f32, at: Vec3, now: f32, pos: Vec3) -> bool {
    now - since >= JOIN_HOLD_MAX_S || at.with_y(0.0).distance(pos.with_y(0.0)) > JOIN_HOLD_MOVE_M
}

/// Stamps a new login hold and ends it once its player acts or it runs out.
pub fn end_join_hold(mut commands: Commands, time: Res<Time<Real>>, mut q: Query<(Entity, &mut JoinHold, &Position)>) {
    let now = time.elapsed_secs();
    for (e, mut h, pos) in &mut q {
        match (h.since, h.at) {
            (Some(since), Some(at)) => {
                if join_hold_over(since, at, now, pos.0) {
                    commands.entity(e).try_remove::<JoinHold>();
                }
            }
            _ => {
                h.since = Some(now);
                h.at = Some(pos.0);
            }
        }
    }
}

/// rc166-walk: `OPENHL_TRANSIT_SAFE` (on).
pub fn transit_safe() -> bool {
    shared::social::env_on("OPENHL_TRANSIT_SAFE")
}

/// rc76 (launch audit A2): cancels player hits on a student who is in a lesson, so one griefer can't
/// knock a classroom out of its lesson (`OPENHL_LESSON_PROTECT=0`: lessons are open season, rc75).
/// rc170: and creature hits (a catch-up lesson can be started anywhere, among spiders too).
pub fn lesson_gate(mut pending: ResMut<crate::combat::PendingHits>, students: Query<&crate::school::Student>) {
    if pending.0.is_empty() {
        return;
    }
    let creatures = lesson_creature_safe();
    for hit in pending.0.iter_mut().filter(|h| h.victim_is_player && (h.attacker_is_player || (creatures && h.attacker.is_some())) && !h.cancelled && h.attacker != Some(h.victim)) {
        if students.get(hit.victim).is_ok_and(|s| s.in_lesson.is_some()) {
            hit.cancelled = true;
        }
    }
}

/// rc76 (A2): `OPENHL_LESSON_PROTECT` (on).
pub fn lesson_protect() -> bool {
    shared::social::env_on("OPENHL_LESSON_PROTECT")
}

/// rc170: `OPENHL_LESSON_CREATURE_SAFE` (on): creature hits on a student in a lesson are cancelled too.
pub fn lesson_creature_safe() -> bool {
    shared::social::env_on("OPENHL_LESSON_CREATURE_SAFE")
}

fn end_grace(mut commands: Commands, time: Res<Time<Real>>, q: Query<(Entity, &SpawnGrace)>) {
    let now = time.elapsed_secs();
    for (e, g) in &q {
        if g.until <= now {
            commands.entity(e).try_remove::<SpawnGrace>();
        }
    }
}

pub struct ConductPlugin;

impl Plugin for ConductPlugin {
    fn build(&self, app: &mut App) {
        let r = rules();
        info!(
            "conduct: Dark flag (shops {}, curfew {}, PvP {}, KO rule {} at {} CL, bounty {}), spawn grace {} s",
            r.shops,
            r.curfew,
            r.pvp,
            r.ko_rule,
            DARK_KO_LEVELS.get(),
            r.bounty,
            if r.grace { SPAWN_GRACE_S.get() } else { 0.0 }
        );
        app.init_resource::<DarkSet>()
            .init_resource::<SavedDark>()
            .add_systems(Startup, start_load)
            .add_systems(Update, (reload_on_change, poll_load, restore_dark, ko_rules, follow_dark).chain())
            .add_systems(Update, (note_kos, start_grace, end_grace).chain());
        if lesson_protect() {
            app.add_systems(Update, lesson_gate.in_set(crate::combat::HitGate))
                .add_systems(FixedUpdate, lesson_gate.in_set(crate::combat::HitGate))
                .add_systems(FixedPostUpdate, lesson_gate.in_set(crate::combat::HitGate));
        }
        if join_safe() {
            app.add_systems(Update, end_join_hold);
        }
        if transit_safe() {
            app.add_systems(Update, transit_gate.in_set(crate::combat::HitGate))
                .add_systems(FixedUpdate, transit_gate.in_set(crate::combat::HitGate))
                .add_systems(FixedPostUpdate, transit_gate.in_set(crate::combat::HitGate));
        }
        if r.grace {
            app.add_systems(Update, grace_gate.in_set(crate::combat::HitGate))
                .add_systems(FixedUpdate, grace_gate.in_set(crate::combat::HitGate))
                .add_systems(FixedPostUpdate, grace_gate.in_set(crate::combat::HitGate));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc166-walk: a creature's hit on a player still pinned in a jump is cancelled; on a free player it lands; a
    /// player's hit is left to `grace_gate`.
    #[test]
    fn a_player_behind_the_travel_curtain_takes_no_creature_hits() {
        use crate::combat::{HitCause, HitParty, PendingHits, WorldHits};
        let mut w = World::new();
        let held = w.spawn(crate::transit::TpHold { feet: Vec3::ZERO, since: 0.0 }).id();
        let free = w.spawn_empty().id();
        let spider = w.spawn_empty().id();
        let rival = w.spawn_empty().id();
        let party = |entity, is_player| HitParty { entity, id: entity.to_bits(), is_player, pos: Vec3::ZERO };
        let mut hits = WorldHits::default();
        hits.push(party(held, true), Some(party(spider, false)), HitCause::Melee, 28.0, None, "spider", true, false, false);
        hits.push(party(free, true), Some(party(spider, false)), HitCause::Melee, 28.0, None, "spider", true, false, false);
        hits.push(party(held, true), Some(party(rival, true)), HitCause::Melee, 10.0, None, "rival", true, false, false);
        w.insert_resource(PendingHits(hits.0));
        let mut s = Schedule::default();
        s.add_systems(transit_gate);
        s.run(&mut w);
        let c: Vec<bool> = w.resource::<PendingHits>().0.iter().map(|h| h.cancelled).collect();
        assert_eq!(c, [true, false, false]);
        assert!(transit_safe());
    }

    /// rc169-accept (defect A): a body just restored at login (no `Transit`, so no other hold) takes no creature hits
    /// until its player acts; attacking ends the hold; so do moving off the join spot and the time cap.
    #[test]
    fn a_player_still_logging_in_takes_no_creature_hits() {
        use crate::combat::{HitCause, HitParty, PendingHits, WorldHits};
        let mut w = World::new();
        let joining = w.spawn(JoinHold::default()).id();
        let acting = w.spawn(JoinHold::default()).id();
        let spider = w.spawn_empty().id();
        let party = |entity, is_player| HitParty { entity, id: entity.to_bits(), is_player, pos: Vec3::ZERO };
        let mut hits = WorldHits::default();
        hits.push(party(joining, true), Some(party(spider, false)), HitCause::Melee, 28.0, None, "spider", true, false, false);
        hits.push(party(spider, false), Some(party(acting, true)), HitCause::Melee, 5.0, None, "Basic Cast", true, false, false);
        w.insert_resource(PendingHits(hits.0));
        let mut s = Schedule::default();
        s.add_systems(transit_gate);
        s.run(&mut w);
        let c: Vec<bool> = w.resource::<PendingHits>().0.iter().map(|h| h.cancelled).collect();
        assert_eq!(c, [true, false], "the creature's hit on the loading body is cancelled; the player's own hit lands");
        assert!(w.get::<JoinHold>(joining).is_some(), "still loading: held");
        assert!(w.get::<JoinHold>(acting).is_none(), "attacked: playing, the hold ends");
        let at = Vec3::new(14.0, -49.0, 629.0);
        assert!(!join_hold_over(0.0, at, 30.0, at + Vec3::new(1.0, -3.0, 0.0)), "standing (a small slide, a drop onto the ground)");
        assert!(join_hold_over(0.0, at, 30.0, at + Vec3::new(2.0, 0.0, 0.0)), "walked off");
        assert!(join_hold_over(0.0, at, JOIN_HOLD_MAX_S, at), "the cap");
        assert!(join_safe());
    }

    #[test]
    fn ko_rule() {
        assert!(ko_marks_dark(12, 4, false, false, 8), "8 levels down");
        assert!(!ko_marks_dark(11, 4, false, false, 8), "7 levels down");
        assert!(!ko_marks_dark(12, 4, true, false, 8), "a duel both opened");
        assert!(!ko_marks_dark(12, 4, false, true, 8), "the victim was Dark already");
        assert!(!ko_marks_dark(30, 1, false, false, 0), "0: never");
    }

    /// The systems initialise in a World (B0001).
    #[test]
    fn conduct_systems_initialise() {
        let mut w = World::new();
        let mut a = IntoSystem::into_system(follow_dark);
        a.initialize(&mut w);
        let mut b = IntoSystem::into_system(ko_rules);
        b.initialize(&mut w);
        let mut c = IntoSystem::into_system(restore_dark);
        c.initialize(&mut w);
        // Shared store phase 3.
        let mut reload = IntoSystem::into_system(reload_on_change);
        reload.initialize(&mut w);
        let mut d = IntoSystem::into_system(note_kos);
        d.initialize(&mut w);
        let mut e = IntoSystem::into_system(start_grace);
        e.initialize(&mut w);
        let mut f = IntoSystem::into_system(grace_gate);
        f.initialize(&mut w);
        let mut g = IntoSystem::into_system(end_grace);
        g.initialize(&mut w);
    }

    /// rc76 (A2): a player's hit on a student in a lesson is cancelled; out of a lesson it lands.
    #[test]
    fn lessons_are_protected() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<crate::combat::PendingHits>().add_systems(Update, lesson_gate);
        let attacker = app.world_mut().spawn_empty().id();
        let mut st = crate::school::Student::new(shared::appearance::House::Gryffindor, true, None);
        st.in_lesson = Some(3);
        let in_class = app.world_mut().spawn(st).id();
        let free = app.world_mut().spawn(crate::school::Student::new(shared::appearance::House::Gryffindor, true, None)).id();
        app.world_mut().resource_mut::<crate::combat::PendingHits>().0 = vec![crate::combat::PendingHit::player_hit_for_test(attacker, in_class), crate::combat::PendingHit::player_hit_for_test(attacker, free)];
        app.update();
        let c: Vec<bool> = app.world().resource::<crate::combat::PendingHits>().0.iter().map(|h| h.cancelled).collect();
        assert_eq!(c, vec![true, false]);
    }

    /// rc170: a creature's hit on a student in a lesson (a catch-up among spiders) is cancelled; out of a lesson it lands.
    #[test]
    fn a_student_in_a_lesson_takes_no_creature_hits() {
        use crate::combat::{HitCause, HitParty, PendingHits, WorldHits};
        let mut w = World::new();
        let mut st = crate::school::Student::new(shared::appearance::House::Gryffindor, true, None);
        st.in_lesson = Some(3);
        let in_class = w.spawn(st).id();
        let free = w.spawn(crate::school::Student::new(shared::appearance::House::Gryffindor, true, None)).id();
        let spider = w.spawn_empty().id();
        let party = |entity, is_player| HitParty { entity, id: entity.to_bits(), is_player, pos: Vec3::ZERO };
        let mut hits = WorldHits::default();
        hits.push(party(in_class, true), Some(party(spider, false)), HitCause::Melee, 28.0, None, "spider", true, false, false);
        hits.push(party(free, true), Some(party(spider, false)), HitCause::Melee, 28.0, None, "spider", true, false, false);
        w.insert_resource(PendingHits(hits.0));
        let mut s = Schedule::default();
        s.add_systems(lesson_gate);
        s.run(&mut w);
        let c: Vec<bool> = w.resource::<PendingHits>().0.iter().map(|h| h.cancelled).collect();
        assert_eq!(c, [lesson_creature_safe(), false]);
    }

    /// UI-fix pass: a body that woke but is still in its respawn hold is already in its grace (the
    /// RC59 gap), and keeps it once the hold ends.
    #[test]
    fn grace_starts_at_wake_not_hold_end() {
        let mut w = World::new();
        w.insert_resource(Time::<Real>::default());
        w.insert_resource(lightyear::prelude::LocalTimeline::default());
        let held = w.spawn((AwaitingWake, CombatState::default(), crate::transit::TpHold { feet: Vec3::ZERO, since: 0.0 })).id();
        let mut sched = Schedule::default();
        sched.add_systems(start_grace);
        sched.run(&mut w);
        assert!(w.get::<SpawnGrace>(held).is_some(), "woke, still held: in grace");
        assert!(w.get::<AwaitingWake>(held).is_some(), "the grace's full length still waits for the hold's end");
        w.entity_mut(held).remove::<crate::transit::TpHold>();
        sched.run(&mut w);
        assert!(w.get::<SpawnGrace>(held).is_some());
        assert!(w.get::<AwaitingWake>(held).is_none());
    }
}
