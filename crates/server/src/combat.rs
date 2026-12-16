//! M6 server combat (docs/design/M6-spells-pvp.md): the server decides every
//! outcome. Clients only ask (`CastSpell`, and the `protego` / `dodge` input
//! bits); everything else — mana, cooldowns, projectiles, hits, damage, crowd
//! control, KO and the infirmary respawn — happens here and is replicated
//! (`Vitals`, `CombatState`, `Cooldowns`, `Projectile`) or announced (`SpellFx`).
//!
//! Combat feel (docs/design/combat-feel.md) lives here too: HL's dodge i-frames, the perfect
//! Protego (reflect + Stupefy counter), the Basic Cast chain and finisher, category combos,
//! Ancient Magic throws / finishers from the meter, and Petrificus stealth takedowns.
//!
//! Hits are lag-compensated: a projectile tests its targets where they were
//! `rewind` ticks ago — the caster's view delay (the client says which server
//! tick it was drawing others at), bounded by `MAX_REWIND_SECS` — so what the
//! caster aimed at is what gets hit.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use avian3d::{prelude::*, schedule::PhysicsSystems};
use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use shared::{
    Character, PlayerInput,
    combat::*,
    enemy::{Creature, Faction, HitBody, LastAttacker},
    inventory::GearPower,
    movement::{CAPSULE_RADIUS, COLLIDER_HEIGHT, FLOAT_HEIGHT, TICK_HZ},
    net::{CombatChannel, PlayerName, gate_combat_input},
    worldcol::{CollisionFocus, WorldCollision},
};

use crate::{ClientInfo, ServerPlayer};

/// The hospital wing's fast-travel point (HL `FT_HW_HospitalWing`, UE
/// (357217, -449002, -77697) cm), in our space: where knocked-out players wake up.
pub const INFIRMARY_FEET: Vec3 = shared::combat::INFIRMARY_FEET;
const DT: f32 = 1.0 / TICK_HZ as f32;

/// A spell hit something that isn't a character: world interactivity's hook (backlog item 6,
/// docs/design/collectibles.md) — braziers (Incendio) and balloons (any spell). Local to this
/// server process, not replicated; `server::collectibles` reads it. `caster` is the `PlayerId` so
/// a balloon pop can credit the right player's per-player progress.
#[derive(Message, Clone, Copy, Debug)]
pub struct WorldSpellHit {
    pub spell: Spell,
    pub pos: Vec3,
    pub caster: u64,
    /// Travel direction at the impact (spell ↔ world interactions: the surface normal is found
    /// by a short ray along it; docs/design/spell-world-interactions.md).
    pub dir: Vec3,
}

/// An instant cone spell (Incendio) was cast: spell ↔ world interactions resolve which world
/// objects it reaches (docs/design/spell-world-interactions.md). Local to this server process.
#[derive(Message, Clone, Copy, Debug)]
pub struct WorldSpellCone {
    pub spell: Spell,
    pub origin: Vec3,
    pub dir: Vec3,
    pub range: f32,
    pub half_angle_deg: f32,
    pub caster: u64,
}

/// The projectile step (spell ↔ world interactions sweep bolts against world objects just
/// before it; docs/design/spell-world-interactions.md).
#[derive(SystemSet, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProjectileStep;

// ---- Propose → gate → apply (docs/design/plugins.md §17.2) ----
//
// Every hit on a body is first *proposed* (pushed into [`PendingHits`] by the producer: cones and
// takedowns in `receive_casts` and melee in `propose_melee`, both in Update; bolts and Confringo
// blasts in `step_projectiles`, in FixedPostUpdate). Then the [`HitGate`] set runs (the plugin host
// puts `plugins::hit_gate` there: native `pvp=deny` zones, then `entity.damage` subscribers), which
// may set `cancelled` or change `amount`. Then [`apply_hits`] applies the survivors in proposal
// order, re-evaluating live state (block/shield, combo, a target that is already KO'd is dropped)
// and using the gated amount only if the gate changed it. With an empty gate every number and
// effect is the pre-split one. The one documented difference: a second hit in the same tick picks
// its target (and a perfect block is judged) before the first hit is applied.

/// Proposed hits get pushed in this set; [`HitGate`] runs after it and [`HitApply`] after that.
#[derive(SystemSet, Clone, Debug, PartialEq, Eq, Hash)]
pub struct HitPropose;

/// Plugins' hit gate (`plugins::hit_gate`): configured in Update, FixedUpdate and FixedPostUpdate,
/// between [`HitPropose`] and [`HitApply`]. Systems here may cancel [`PendingHits`] or change their
/// `amount`.
#[derive(SystemSet, Clone, Debug, PartialEq, Eq, Hash)]
pub struct HitGate;

/// [`apply_hits`] drains [`PendingHits`] here.
#[derive(SystemSet, Clone, Debug, PartialEq, Eq, Hash)]
pub struct HitApply;

/// What a hit is, as plugins see it (WIT `damage-cause`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitCause {
    Spell,
    Combo,
    Finisher,
    Melee,
    Explosion,
    Takedown,
    Reflect,
}

/// One proposed hit (plugins.md §17.2). The gate may set `cancelled` or change `amount` (finite,
/// ≥ 0) or `effect`; nothing else it changes is read back.
#[derive(Clone, Debug)]
pub struct PendingHit {
    pub victim: Entity,
    /// The victim's `PlayerId.0` (the plugin API's entity id).
    pub victim_id: u64,
    pub victim_is_player: bool,
    /// Where the victim is now (zone checks).
    pub victim_pos: Vec3,
    pub attacker: Option<Entity>,
    pub attacker_id: Option<u64>,
    pub attacker_is_player: bool,
    pub attacker_pos: Option<Vec3>,
    pub cause: HitCause,
    pub spell: Option<Spell>,
    /// The hit's damage before combos, finishers and gear (melee: the strike's raw damage).
    pub base: f32,
    /// The hp damage this hit would do now (0 when the shield holds it).
    pub amount: f32,
    /// The crowd control / physical effect it would apply (`None`: none or held by the shield).
    pub effect: Option<Effect>,
    /// It hits a raised shield (it may still break through).
    pub blocked: bool,
    pub cancelled: bool,
    proposed: f32,
    proposed_effect: Option<Effect>,
    kind: HitKind,
}

#[cfg(test)]
impl PendingHit {
    /// Hit gate tests: a player's plain melee strike on another player.
    pub(crate) fn player_hit_for_test(attacker: Entity, victim: Entity) -> PendingHit {
        PendingHit {
            victim,
            victim_id: 2,
            victim_is_player: true,
            victim_pos: Vec3::ZERO,
            attacker: Some(attacker),
            attacker_id: Some(1),
            attacker_is_player: true,
            attacker_pos: Some(Vec3::ZERO),
            cause: HitCause::Melee,
            spell: None,
            base: 10.0,
            amount: 10.0,
            effect: None,
            blocked: false,
            cancelled: false,
            proposed: 10.0,
            proposed_effect: None,
            kind: HitKind::Melee { dir: Vec3::Z, raw: 10.0, unblockable: false, shove: 0.0, attacker_name: "a".into(), deferred: false },
        }
    }
}

/// The producer-specific data apply needs.
#[derive(Clone, Debug)]
enum HitKind {
    /// `normal`: protocol 002c, the struck body capsule's outward normal at `at` (`None` with
    /// `OPENHL_SPELL_IMPACT_NORMALS=0`).
    /// `own`: the bolt's [`BoltDamage`] (an enemy attack's HL damage).
    Bolt { flags: u8, origin: Vec3, dir: Vec3, at: Vec3, cast_id: u32, caster_name: String, off_mul: f32, normal: Option<Vec3>, own: Option<f32> },
    Cone { origin: Vec3, dir: Vec3, body: Vec3, cast_id: u32, caster_name: String, off_mul: f32 },
    Blast { dir: Vec3, cast_id: u32, caster_name: String },
    Takedown { dir: Vec3, cast_id: u32, caster_name: String },
    /// `deferred`: it waited the defender's view delay (`combat.melee_view_delay`), so its perfect
    /// Protego window is HL's bare `PerfectTime`.
    Melee { dir: Vec3, raw: f32, unblockable: bool, shove: f32, attacker_name: String, deferred: bool },
    /// A hit from outside combat.rs ([`WorldHits`]).
    /// `strike`: a Thunderbrew / plant strike (`gathering`): credits the attacker
    /// (`LastAttacker`) and sends a `Hit` FX of that spell along that direction.
    World { what: String, mark_hit: bool, ko_players_only: bool, force_ko: bool, strike: Option<(Spell, Vec3)> },
}

/// One side of a [`WorldHits`] hit.
#[derive(Clone, Copy, Debug)]
pub struct HitParty {
    pub entity: Entity,
    pub id: u64,
    pub is_player: bool,
    pub pos: Vec3,
}

/// Hits from outside combat.rs (gameplay v7): worldfx object blasts, thrown potions and the
/// `/ko` admin command push here from any system, in any order; `collect_world_hits` moves them
/// into [`PendingHits`] in the next [`HitPropose`] (Update or FixedPostUpdate), so they are
/// gated (`pvp=deny`, `entity.damage`) and applied like every other hit. WIT causes are frozen, so
/// these reuse existing [`HitCause`]s: blasts and thrown potions are `Explosion`, `/ko` is
/// `Takedown` (attacker `None`).
#[derive(Resource, Default)]
pub struct WorldHits(pub Vec<PendingHit>);

impl WorldHits {
    /// Proposes `amount` hp damage (and `effect`; only `Stun` applies) to `victim`. `what` names the
    /// source in the log. `mark_hit`: it counts as being hit (regen delay); `ko_players_only`: a
    /// creature at 0 hp isn't knocked out (the enemy AI handles it); `force_ko`: unless the gate
    /// changed the amount, it takes all the victim's hp at apply time (`/ko`).
    #[allow(clippy::too_many_arguments)]
    pub fn push(&mut self, victim: HitParty, attacker: Option<HitParty>, cause: HitCause, amount: f32, effect: Option<Effect>, what: impl Into<String>, mark_hit: bool, ko_players_only: bool, force_ko: bool) {
        self.0.push(PendingHit {
            victim: victim.entity,
            victim_id: victim.id,
            victim_is_player: victim.is_player,
            victim_pos: victim.pos,
            attacker: attacker.map(|a| a.entity),
            attacker_id: attacker.map(|a| a.id),
            attacker_is_player: attacker.is_some_and(|a| a.is_player),
            attacker_pos: attacker.map(|a| a.pos),
            cause,
            spell: None,
            base: amount,
            amount,
            effect,
            blocked: false,
            cancelled: false,
            proposed: amount,
            proposed_effect: effect,
            kind: HitKind::World { what: what.into(), mark_hit, ko_players_only, force_ko, strike: None },
        });
    }
}

impl WorldHits {
    /// A Thunderbrew storm's or a thrown plant's strike on a creature (`gathering`), as before
    /// v7: `damage` and a `stun` (s, 0 = none), no regen mark, no KO (the enemy AI handles 0 hp),
    /// credit to `owner`, a `Hit` FX of `spell` from `from`. Cause `Spell` (WIT is frozen).
    #[allow(clippy::too_many_arguments)]
    pub fn push_strike(&mut self, victim: HitParty, attacker: Option<HitParty>, owner: u64, damage: f32, stun: f32, spell: Spell, from: Vec3, what: impl Into<String>) {
        let effect = (stun > 0.0).then_some(Effect::Stun { secs: stun });
        self.push(victim, attacker, HitCause::Spell, damage, effect, what, false, true, false);
        let hit = self.0.last_mut().expect("just pushed");
        hit.attacker_id = Some(owner);
        hit.spell = Some(spell);
        if let HitKind::World { strike, .. } = &mut hit.kind {
            *strike = Some((spell, (victim.pos - from).normalize_or(Vec3::NEG_Z)));
        }
    }
}

fn hit_what(hit: &PendingHit) -> &str {
    match &hit.kind {
        HitKind::World { what, .. } => what,
        _ => "",
    }
}

/// [`apply_hits`] for a [`WorldHits`] hit: the pre-v7 inline numbers (stun, then damage, the
/// regen mark, the KO) with the gate's amount / effect when it changed them. The damage dealt.
fn apply_world_hit(hit: &PendingHit, tick: u32, vit: &mut Vitals, st: &mut CombatState) -> f32 {
    let HitKind::World { mark_hit, ko_players_only, force_ko, .. } = hit.kind else { return 0.0 };
    let dmg = match hit.gated_amount() {
        Some(g) => g,
        None if force_ko => vit.hp,
        None => hit.proposed,
    };
    if let Some(Effect::Stun { secs }) = hit.gated_effect().or(hit.proposed_effect) {
        st.stun_until = st.stun_until.max(tick + ticks(secs));
    }
    vit.hp = (vit.hp - dmg).max(0.0);
    if mark_hit {
        st.last_hit = tick;
    }
    if vit.hp <= 0.0 && (hit.victim_is_player || !ko_players_only) {
        st.ko_until = tick + ticks(KO_SECS.get());
        st.protego = false;
    }
    dmg
}

fn collect_world_hits(mut world: ResMut<WorldHits>, mut out: ResMut<PendingHits>) {
    if !world.0.is_empty() {
        out.0.append(&mut world.0);
    }
}

impl PendingHit {
    /// The amount to apply: the gate's when it changed it.
    fn gated_amount(&self) -> Option<f32> {
        (self.amount != self.proposed && self.amount.is_finite()).then_some(self.amount.max(0.0))
    }
    fn gated_effect(&self) -> Option<Effect> {
        (self.effect != self.proposed_effect).then_some(self.effect.unwrap_or(Effect::None))
    }
}

/// This tick's proposed hits (drained by [`apply_hits`]).
#[derive(Resource, Default)]
pub struct PendingHits(pub Vec<PendingHit>);

/// Polish pass: health this body can't be brought below, whatever hits it (a formal duellist's
/// yield line, set by `groups`). The hit gate clamps a duel hit's proposed amount, but a combo
/// judged live in [`apply_hits`], a blast or a damage-over-time tick could still go past it and
/// knock the duellist out; this is the backstop. `OPENHL_DUEL_HP_FLOOR=0`: no floor.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct HpFloor(pub f32);

pub fn hp_floor_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_DUEL_HP_FLOOR"))
}

/// Holds `vit.hp` at the floor (never raising it above where the hit found it) and undoes a
/// knock-out the hit just caused. True when it held.
pub fn hold_floor(floor: Option<&HpFloor>, hp_before: f32, ko_before: u32, vit: &mut Vitals, st: &mut CombatState) -> bool {
    let Some(f) = floor.filter(|f| f.0 > 0.0 && hp_floor_enabled()) else { return false };
    let line = f.0.min(hp_before);
    if vit.hp >= line {
        return false;
    }
    vit.hp = line;
    st.ko_until = ko_before;
    true
}

/// A body went down (any source), written once on the knock-out edge (in `combat_tick`, the
/// FixedUpdate tick after the hit). `killer` is set when a combat hit did it.
#[derive(Message, Clone, Copy, Debug)]
pub struct KnockedOut {
    pub victim: Entity,
    pub victim_id: u64,
    pub killer: Option<Entity>,
    pub killer_id: Option<u64>,
    pub pos: Vec3,
}

/// Who knocked a body out (set by [`apply_hits`], read on the KO edge).
#[derive(Resource, Default)]
struct KoCredit(std::collections::HashMap<Entity, (Option<Entity>, Option<u64>)>);

pub struct ServerCombatPlugin;

impl Plugin for ServerCombatPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(on_player_spawned)
            .add_message::<WorldSpellHit>()
            .add_message::<WorldSpellCone>()
            .add_message::<KnockedOut>()
            .init_resource::<CombatStats>()
            .init_resource::<ServerCasts>()
            .init_resource::<MeleeHits>()
            .init_resource::<PendingHits>()
            .init_resource::<WorldHits>()
            .init_resource::<KoCredit>()
            .insert_resource(RespawnPoint { feet: INFIRMARY_FEET, spots: vec![], grounded: false })
            .configure_sets(Update, (HitPropose, HitGate, HitApply).chain())
            .configure_sets(FixedUpdate, (HitPropose, HitGate, HitApply).chain())
            .configure_sets(FixedPostUpdate, (HitPropose, HitGate, HitApply).chain().after(PhysicsSystems::Last))
            .add_systems(Startup, warm_infirmary)
            .add_systems(Update, ((receive_casts, propose_melee, collect_world_hits).in_set(HitPropose), apply_hits.in_set(HitApply), log_stats, find_respawn_ground, receive_duel_flags))
            // PvP consent's backstop for hits from outside the bolt / cone / blast proposals (thrown
            // potions, world blasts credited to a player): every schedule hits are proposed in.
            .add_systems(Update, consent_gate.in_set(HitGate))
            .add_systems(FixedUpdate, consent_gate.in_set(HitGate))
            .add_systems(FixedPostUpdate, consent_gate.in_set(HitGate))
            .add_systems(FixedUpdate, combat_tick.after(gate_combat_input))
            // Protocol 0031: every body's shield change is stamped with its tick before it replicates.
            .add_systems(PostUpdate, stamp_protego.before(lightyear::prelude::ReplicationSystems::Send))
            .add_systems(FixedPostUpdate, ((record_history, steer_bolts, step_projectiles.in_set(ProjectileStep)).chain().in_set(HitPropose), collect_world_hits.in_set(HitPropose).after(ProjectileStep), apply_hits.in_set(HitApply)));
    }
}

/// PvP consent (protocol 0032): `SetDuelFlag` from a client. Opening is immediate; closing is
/// scheduled for `combat.pvp_flag_off_secs` after the player's last PvP hit (`combat_tick` lands it).
fn receive_duel_flags(
    timeline: Res<LocalTimeline>,
    mut links: Query<(&mut MessageReceiver<SetDuelFlag>, &ClientInfo), With<ClientOf>>,
    mut players: Query<(&PlayerName, &mut CombatState, &mut CombatPriv), With<ServerPlayer>>,
) {
    let tick = timeline.tick().0;
    for (mut rx, info) in &mut links {
        // The last request of a burst wins (a toggle spammed in one frame).
        let Some(req) = rx.receive().last() else { continue };
        let Some(Ok((name, mut st, mut pv))) = info.player.map(|p| players.get_mut(p)) else { continue };
        if req.open {
            pv.duel_close_at = 0;
            if !st.duel {
                st.duel = true;
                info!("combat: {} opens duelling", name.0);
            }
        } else if st.duel && pv.duel_close_at == 0 {
            let free_at = if pv.last_pvp == 0 { tick } else { (pv.last_pvp + ticks(PVP_FLAG_OFF_SECS.get())).max(tick) };
            pv.duel_close_at = free_at.max(1);
            info!("combat: {} asks to close duelling (in {:.1} s)", name.0, free_at.saturating_sub(tick) as f32 / TICK_HZ as f32);
        }
    }
}

/// PvP consent (`combat.pvp_consent`): cancels a player-on-player hit unless both are open to duels
/// or the victim is on Contested ground (a dungeon, or economy Stage B's Contested regions:
/// `gathering::ContestedGround`). Bolts, cones and blasts already skip spared players at proposal
/// (they pass through); this catches every other source.
fn consent_gate(mut pending: ResMut<PendingHits>, states: Query<(&CombatState, Option<&shared::net::PlayerWorld>, Has<crate::gathering::ContestedGround>)>) {
    // Economy integrity (`crate::conduct`): a player marked Dark may be attacked by anyone.
    if pending.0.is_empty() || !PVP_CONSENT.get() {
        return;
    }
    for hit in pending.0.iter_mut().filter(|h| h.victim_is_player && h.attacker_is_player && !h.cancelled) {
        let (Ok((v, world, ground)), Some(Ok((a, ..)))) = (states.get(hit.victim), hit.attacker.map(|a| states.get(a))) else { continue };
        let contested = ground || matches!(world, Some(shared::net::PlayerWorld::Dungeon(_))) || crate::conduct::dark_id(hit.victim_id);
        if !pvp_allowed(a, v, contested) {
            hit.cancelled = true;
            debug!("combat: a {:?} hit between players without duelling consent was cancelled", hit.cause);
        }
    }
}

/// Protocol 0031: stamps `CombatState::protego_tick` with the tick a body's shield went up or down
/// (whoever changed it: a player's input, a block, a break, a knock-out, the enemy AI), so clients
/// draw remote shields on their render timeline. `OPENHL_PROTEGO_TICK=0`: never stamped (clients
/// then show a shield the moment its state arrives, as before).
fn stamp_protego(timeline: Res<LocalTimeline>, mut q: Query<(Entity, &mut CombatState)>, mut was: Local<std::collections::HashMap<Entity, bool>>) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| !std::env::var("OPENHL_PROTEGO_TICK").is_ok_and(|v| v.trim() == "0")) {
        return;
    }
    let tick = timeline.tick().0;
    let mut seen = std::collections::HashSet::new();
    for (e, mut st) in &mut q {
        seen.insert(e);
        let up = st.protego;
        if was.insert(e, up).is_some_and(|w| w != up) || (up && st.protego_tick == 0) {
            st.protego_tick = tick.max(1);
        }
    }
    was.retain(|e, _| seen.contains(e));
}

/// Where knocked-out players wake: the infirmary fast-travel point, dropped onto
/// the first real surface below it once its collision is loaded (the world export
/// has the hospital wing's exterior only, so the ward's own floor may be missing).
#[derive(Resource)]
pub(crate) struct RespawnPoint {
    pub(crate) feet: Vec3,
    /// M03: every clear spot on the ward's floor, best first (`feet` is the first). Respawns
    /// take the first one nobody stands on ([`respawn_spot`]).
    spots: Vec<Vec3>,
    grounded: bool,
}

/// M03: where a body wakes: the first clear ward spot with no other body within 1.2 m. Two
/// players respawning onto one spot (a duel's mutual KOs) stacked one on the other's head on the
/// server, which the owner's prediction (remote bodies aren't solid there) never reproduced: a
/// ~10 s storm of rollbacks at 250 ms (gameplay v4 `v4wan/x250`).
fn respawn_spot(rp: &RespawnPoint, others: &[Vec3]) -> Vec3 {
    let free = |s: &Vec3| others.iter().all(|o| o.with_y(0.0).distance(s.with_y(0.0)) >= 1.2 || (o.y - FLOAT_HEIGHT - s.y).abs() > 2.0);
    rp.spots.iter().copied().find(free).unwrap_or(rp.feet)
}

/// Server tunables of the KO respawn (`combat.*`; docs/properties/combat.md).
pub mod tuning {
    shared::tunables! {
        prefix = "combat";
        /// The infirmary respawn spot is probed only once the hospital wing's own collision is in
        /// (`WorldCollision::ground_ready` at the fast-travel point). Off: the first surface found
        /// under the point wins even while the ward is still loading, which landed respawns 6-14 m
        /// under its floor on 4 of 9 boots (rc72 gate). `OPENHL_RESPAWN_GROUND_WAIT=0` turns it off at boot.
        #[prop(scope = Server)]
        pub static RESPAWN_GROUND_WAIT: bool = !std::env::var("OPENHL_RESPAWN_GROUND_WAIT").is_ok_and(|v| v.trim() == "0");
        /// rc127: the chance each of a kill's HL drops (`EnemyDefinition.Drop1..3`: Wolf hair, Spider Fang, Troll
        /// Mucus ...) reaches the killer's bag. 1: HL's, every kill.
        #[prop(min = 0.0, max = 1.0, scope = Server)]
        pub static BYPRODUCT_DROP_CHANCE: f32 = 1.0;
    }
}

/// rc127: whether a kill's drop is kept at `chance` ([`tuning::BYPRODUCT_DROP_CHANCE`]), rolled from `seed` (the
/// creature, the item and where it fell: the same kill always rolls the same). 1 or more keeps every drop, no roll.
pub(crate) fn keeps_drop(chance: f32, seed: u64) -> bool {
    if chance >= 1.0 {
        return true;
    }
    let h = (seed ^ 0x9E37_79B9_7F4A_7C15).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let h = (h ^ (h >> 31)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (((h ^ (h >> 29)) >> 40) as f32 / (1u64 << 24) as f32) < chance
}

/// Whether the infirmary's ground may be probed now: always without a streamed world (tests, an
/// empty install), otherwise only once every region under the point is in. Until then a respawn
/// uses the fast-travel point itself, where `transit` holds the body (frozen, behind the owner's
/// curtain) until the ward's ground is ready and drops it onto the first floor under it.
fn infirmary_ground_ready(wait: bool, wc: Option<&WorldCollision>) -> bool {
    !wait || wc.is_none_or(|wc| wc.ground_ready(INFIRMARY_FEET))
}

fn find_respawn_ground(
    time: Res<Time<Real>>,
    spatial: SpatialQuery,
    wc: Option<Res<WorldCollision>>,
    mut rp: ResMut<RespawnPoint>,
    characters: Query<Entity, With<Character>>,
    mut next_try: Local<f32>,
    mut tries: Local<u32>,
) {
    let now = time.elapsed_secs();
    if rp.grounded || now < *next_try {
        return;
    }
    *next_try = now + 1.0;
    *tries += 1;
    // rc72 gate: probed before the ward's colliders were in, the first surface under the point was
    // whatever region had loaded first (a roof or the courtyard 6-14 m down), kept for the whole run.
    if !infirmary_ground_ready(tuning::RESPAWN_GROUND_WAIT.get(), wc.as_deref()) {
        if *tries == 10 {
            let pending = wc.as_ref().map(|wc| wc.ground_pending(INFIRMARY_FEET).join(", ")).unwrap_or_default();
            warn!("combat: the infirmary's collision is not in yet (10 s; {pending}); respawns are held at the fast-travel point until it loads");
        }
        return;
    }
    let filter = SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>());
    // The point itself, then rings 1.5 / 3 / 4.5 m out; a capsule-wide probe
    // so a crack between floor pieces doesn't count as a hole.
    let mut probes = vec![Vec3::ZERO];
    for r in [1.5f32, 3.0, 4.5] {
        probes.extend((0..8).map(|i| {
            let a = i as f32 * std::f32::consts::FRAC_PI_4;
            Vec3::new(a.cos() * r, 0.0, a.sin() * r)
        }));
    }
    // Each probe's surface and whether a standing capsule fits there. The old rule ("the highest
    // surface") picked the top of a ward bed 4.5 m away: respawned bodies stood inside the bed's
    // frame, and the depenetration differed between server and prediction (a 20-rollbacks/s
    // storm under WAN lag, gameplay v2 `v2duel/wan2`). See [`pick_respawn`].
    let capsule = Collider::capsule(CAPSULE_RADIUS, COLLIDER_HEIGHT - 2.0 * CAPSULE_RADIUS);
    let found: Vec<(Vec3, bool)> = probes
        .into_iter()
        .filter_map(|off| {
            let from = INFIRMARY_FEET + off + Vec3::Y * 1.5;
            spatial
                .cast_shape(&Collider::sphere(0.3), from, Quat::IDENTITY, Dir3::NEG_Y, &ShapeCastConfig::from_max_distance(40.0), &filter)
                .map(|hit| from - Vec3::Y * (hit.distance + 0.3))
        })
        .map(|feet| (feet, spatial.shape_intersections(&capsule, feet + Vec3::Y * (FLOAT_HEIGHT + 0.1), Quat::IDENTITY, &filter).is_empty()))
        .collect();
    let best = pick_respawn(INFIRMARY_FEET, &found);
    if let Some(feet) = best {
        rp.feet = feet;
        // The other clear spots on the same floor, nearest the chosen one first.
        let mut spots: Vec<Vec3> = found.iter().filter(|(f, clear)| *clear && (f.y - feet.y).abs() < 0.3).map(|(f, _)| *f).collect();
        spots.sort_by(|a, b| a.distance(feet).total_cmp(&b.distance(feet)));
        if spots.first() != Some(&feet) {
            spots.insert(0, feet);
        }
        rp.spots = spots;
        rp.grounded = true;
        info!(
            "combat: infirmary respawn point on the ground at ({:.2}, {:.2}, {:.2}), {:.1} m below the fast-travel point (after {} probe(s))",
            rp.feet.x, rp.feet.y, rp.feet.z, INFIRMARY_FEET.y - rp.feet.y, *tries
        );
    } else if *tries == 10 {
        warn!("combat: no ground under the infirmary point yet (10 s); knocked-out players will fall until it loads");
    }
}

/// The infirmary respawn spot among probe hits `(feet, capsule fits)`: a clear spot first, then
/// the surface level nearest the fast-travel point's (its floor, not a bed top or the courtyard
/// below), then the nearest probe. Probes come centre-first, so ties keep the point itself.
fn pick_respawn(at: Vec3, found: &[(Vec3, bool)]) -> Option<Vec3> {
    found
        .iter()
        .min_by(|a, b| {
            let key = |(f, clear): &(Vec3, bool)| (!clear, ((f.y - at.y).abs() * 10.0).round() as i32, f.with_y(0.0).distance(at.with_y(0.0)));
            let (ka, kb) = (key(a), key(b));
            (ka.0, ka.1).cmp(&(kb.0, kb.1)).then(ka.2.total_cmp(&kb.2))
        })
        .map(|(f, _)| *f)
}

/// Totals for the periodic `combat:` stats line (the M6 verification numbers).
#[derive(Resource, Default)]
struct CombatStats {
    casts: u32,
    refused: u32,
    hits: u32,
    blocks: u32,
    misses: u32,
    kos: u32,
    respawns: u32,
    rewind_sum: u64,
    rewind_max: u32,
    perfect_blocks: u32,
    counters: u32,
    finishers: u32,
    combos: u32,
    perfect_dodges: u32,
    takedowns: u32,
    throws: u32,
    /// G03: bolts lost because their caster was stunned / disarmed / KO'd before `FireWand`.
    interrupts: u32,
    last_log: f32,
    logged_casts: u32,
}

fn log_stats(time: Res<Time<Real>>, mut s: ResMut<CombatStats>) {
    let now = time.elapsed_secs();
    if now - s.last_log < 10.0 || s.casts + s.refused == s.logged_casts {
        return;
    }
    s.last_log = now;
    s.logged_casts = s.casts + s.refused;
    let mean = if s.casts > 0 { s.rewind_sum as f32 / s.casts as f32 } else { 0.0 };
    info!(
        "combat stats: casts {} (refused {}) | hits {} blocked {} missed {} | KOs {} respawns {} | rewind mean {:.1} max {} ticks ({:.0} / {:.0} ms)",
        s.casts, s.refused, s.hits, s.blocks, s.misses, s.kos, s.respawns, mean, s.rewind_max,
        mean * 1000.0 / TICK_HZ as f32, s.rewind_max as f32 * 1000.0 / TICK_HZ as f32
    );
    info!(
        "combat feel: perfect blocks {} | counters {} | finishers {} | combos {} | perfect dodges {} | takedowns {} | throws {} | interrupts {}",
        s.perfect_blocks, s.counters, s.finishers, s.combos, s.perfect_dodges, s.takedowns, s.throws, s.interrupts
    );
}

/// Server-only per-player bookkeeping.
#[derive(Component, Default)]
struct CombatPriv {
    dodge_was_held: bool,
    /// Casts in the current one-second window.
    window_start: u32,
    casts_in_window: u32,
    /// Combat feel: the tick Protego last went up (the perfect-block window starts there).
    protego_since: u32,
    protego_was_up: bool,
    /// This player's client view delay in ticks (from its casts' `view_tick`), 0 = unknown:
    /// the perfect-block window is widened by it so the defender's reaction to the bolt they
    /// saw counts (bounded by `MAX_REWIND_SECS`).
    view_delay: u32,
    last_dodge: u32,
    dodge_chain: u8,
    /// Stealth came from casting Disillusionment: it drops on the next cast (progression.md
    /// §1A.2); the Invisibility potion's doesn't.
    stealth_from_spell: bool,
    /// AU01: knocked out on the previous tick (the `FxKind::KnockedOut` edge, whatever KO'd it).
    ko_was: bool,
    /// Spell gameplay: who keeps this body's Crucio curse / fire going (entity, `PlayerId`), for
    /// the knock-out credit, and the curse's damage per second.
    dot_from: (Option<Entity>, u64),
    curse_dps: f32,
    /// PvP consent: the tick this player last dealt or took a PvP hit, and when a requested close of
    /// duelling takes effect (0 = none pending).
    last_pvp: u32,
    duel_close_at: u32,
}

impl CombatPriv {
    fn perfect_window(&self) -> u32 {
        let lag = if self.view_delay == 0 { 7 } else { self.view_delay };
        ticks(PROTEGO_PERFECT_SECS.get()) + lag.min(ticks(MAX_REWIND_SECS.get()))
    }
}

/// G02: HL `EnemyDefenseParams.ProtegoConsecutiveDeflectLimit` (4; goblins 3; named bosses 2):
/// a coloured enemy shield gives way after this many bounces in a row. Server-only (enemies);
/// a landed hit restarts the count.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct ShieldDeflects {
    pub limit: u8,
    pub count: u8,
}

impl ShieldDeflects {
    /// Notes one resolved hit on the shielded body (`bounced`: it bounced off the coloured
    /// shield); true when that bounce was the shield's last.
    pub fn note(&mut self, bounced: bool) -> bool {
        if !bounced {
            self.count = 0;
            return false;
        }
        self.count = self.count.saturating_add(1);
        if self.limit > 0 && self.count >= self.limit {
            self.count = 0;
            return true;
        }
        false
    }
}

/// After [`resolve_gated`] on a coloured-shield body: counts the bounce and, on the deflect
/// limit, drops the shield (`protego` off; the enemy brain sees it fall without its say and
/// keeps it down for HL's `RecoverTimeInReaction`, as a break). No stagger: HL's shield just
/// gives. Returns whether it gave (the caller sends `FxKind::ShieldBroken`).
fn shield_gives(fx: &SpellFx, st: &mut CombatState, d: Option<&mut ShieldDeflects>) -> bool {
    let Some(d) = d else { return false };
    if st.shield == 0 || !d.note(fx.kind == FxKind::Blocked) {
        return false;
    }
    st.protego = false;
    true
}

/// M4b: the combat components of a server creature (an enemy body): the same ones a
/// player gets, so every rule above applies to it.
pub fn creature_combat(id: u64, max_hp: f32, shield: u8) -> impl Bundle {
    (
        PlayerId(id),
        Vitals { hp: max_hp, mana: MAX_MANA.get(), ancient: 0.0 },
        CombatState { shield, ..default() },
        Cooldowns::default(),
        PosHistory::default(),
        CombatPriv::default(),
    )
}

/// G30 (upgrade checklist; docs/design/progression.md §8.2): a player's level-dependent maximum
/// health, `shared::school::health_for(Combat Level)` (100 at CL 1 → 159 at CL 50). Server-only:
/// the owner derives the same number from `SchoolSync::combat_level`, so no protocol change.
/// Every player-health ceiling (regen, potions, respawn, restore clamp, PvP engagement, admin
/// god mode) reads it through [`max_hp`]; creatures keep `Creature::max_hp`.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct MaxHealth {
    pub max: f32,
    /// The Combat Level `max` was computed from.
    pub cl: u8,
    /// Set once the character's real level is known (`school` loaded the record); until then a
    /// level change is the load, not a level-up, and must not heal.
    pub primed: bool,
}

impl Default for MaxHealth {
    fn default() -> Self {
        Self { max: MAX_HEALTH.get(), cl: 1, primed: false }
    }
}

impl MaxHealth {
    /// Moves the ceiling to `cl`'s and adjusts `hp`: a real level-up (already primed, higher CL)
    /// adds the gained maximum to a conscious player's current health (HL's level-up keeps the
    /// missing amount the same); the first, loading retarget only clamps. `hp` never exceeds the
    /// new ceiling. Returns whether anything changed.
    pub fn retarget(&mut self, cl: u8, hp: &mut f32) -> bool {
        let max = shared::school::health_for(cl);
        let before = (*self, *hp);
        if self.primed && cl > self.cl && *hp > 0.0 {
            *hp += (max - self.max).max(0.0);
        }
        self.max = max;
        self.cl = cl;
        self.primed = true;
        *hp = hp.min(max);
        before != (*self, *hp)
    }
}

/// A player's health ceiling: its [`MaxHealth`], else HL's base [`MAX_HEALTH`].
pub fn max_hp(m: Option<&MaxHealth>) -> f32 {
    m.map_or(MAX_HEALTH.get(), |m| m.max)
}

fn on_player_spawned(add: On<Add, ServerPlayer>, mut commands: Commands, players: Query<&ServerPlayer>) {
    let Ok(sp) = players.get(add.entity) else { return };
    commands.entity(add.entity).insert((
        PlayerId(sp.peer.to_bits()),
        MaxHealth::default(),
        Vitals::default(),
        CombatState::default(),
        Cooldowns::default(),
        PosHistory::default(),
        CombatPriv::default(),
    ));
}

/// Keeps the infirmary's colliders loaded, so a respawn never lands in the void.
fn warm_infirmary(mut commands: Commands) {
    commands.spawn((Name::new("InfirmaryWarmup"), CollisionFocus, shared::worldcol::WarmFocus, Transform::from_translation(INFIRMARY_FEET)));
}

/// rc159 (test tooling, dungeon-clear measurement): `OPENHL_HEALTH_LEDGER=1`: per player, the health lost to damage,
/// the health natural regeneration gave back, the health anything else gave back (potions, a level-up) and the
/// knock-outs, cumulative since the player joined, logged as one `healthledger:` line on every knock-out and at most
/// every 5 s while something moved. Unset (every server): nothing is counted or logged.
fn health_ledger_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_HEALTH_LEDGER").is_ok_and(|v| v.trim() == "1"))
}

/// rc159: one player's [`health_ledger_on`] counts. `last`: health at the end of this system's previous pass over it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct HealthLedger {
    last: f32,
    taken: f32,
    regen: f32,
    other: f32,
    kos: u32,
    logged_at: u32,
    dirty: bool,
}

impl HealthLedger {
    /// What moved health since the last pass (outside this system): damage down, potions and the like up.
    fn observe(&mut self, hp: f32) {
        let d = hp - self.last;
        if d < -1e-4 {
            self.taken -= d;
            self.dirty = true;
        } else if d > 1e-4 {
            self.other += d;
            self.dirty = true;
        }
        self.last = hp;
    }

    fn line(&self, name: &str, max: f32) -> String {
        format!("healthledger: {name} hp {:.1}/{max:.0} taken {:.1} regen {:.1} other {:.1} kos {}", self.last, self.taken, self.regen, self.other, self.kos)
    }
}

/// Regen, Protego upkeep, dodge starts and the KO → infirmary respawn.
fn combat_tick(
    mut commands: Commands,
    time: Res<Time>,
    timeline: Res<LocalTimeline>,
    mut sender: ServerMultiMessageSender,
    server: Single<&Server>,
    mut stats: ResMut<CombatStats>,
    respawn: Res<RespawnPoint>,
    gate: Option<Res<crate::school::SpellGate>>,
    (mut credit, mut kos): (ResMut<KoCredit>, MessageWriter<KnockedOut>),
    mut q: Query<(
        Entity,
        &PlayerName,
        &PlayerId,
        &PlayerInput,
        &mut Vitals,
        &mut CombatState,
        &mut Cooldowns,
        &mut CombatPriv,
        &mut Position,
        &mut LinearVelocity,
        &mut Transform,
        Has<Creature>,
        Option<&MaxHealth>,
        Option<&HpFloor>,
        Option<&shared::net::PlayerWorld>,
    ), With<Character>>,
    mut ledgers: Local<std::collections::HashMap<Entity, HealthLedger>>,
) {
    let tick = timeline.tick().0;
    let ledger_on = health_ledger_on();
    // Body centres, for a free ward spot (`respawn_spot`).
    let mut bodies: Vec<Vec3> = q.iter().map(|r| r.8.0).collect();
    for (e, name, pid, input, mut vit, mut st, mut cd, mut pv, mut pos, mut vel, mut tf, creature, max_health, floor, world) in &mut q {
        let max_health = max_hp(max_health);
        // rc159 (`OPENHL_HEALTH_LEDGER`): what hit or healed this player since the last pass.
        let mut led = (ledger_on && !creature).then(|| ledgers.entry(e).or_insert_with(|| HealthLedger { last: vit.hp, ..default() }));
        if let Some(l) = led.as_deref_mut() {
            l.observe(vit.hp);
            if l.dirty && tick.saturating_sub(l.logged_at) >= ticks(5.0) {
                info!("{}", l.line(&name.0, max_health));
                l.logged_at = tick;
                l.dirty = false;
            }
        }
        // Wake up in the infirmary (M4b: a defeated creature is the enemy AI's business).
        if st.ko_until != 0 && st.ko_until <= tick && !creature {
            let feet = respawn_spot(&respawn, &bodies);
            pos.0 = feet + Vec3::Y * (FLOAT_HEIGHT + 0.1);
            bodies.push(pos.0);
            tf.translation = pos.0;
            vel.0 = Vec3::ZERO;
            *vit = Vitals { hp: max_health, ..Vitals::default() };
            if let Some(l) = led.as_deref_mut() {
                l.last = vit.hp;
            }
            // The duelling flag is the player's choice, not combat state: it survives the respawn.
            *st = CombatState { duel: st.duel, ..CombatState::default() };
            stats.respawns += 1;
            // A long jump like any other (docs/design/transitions.md): held there behind the
            // owner's loading screen until both sides have the ward loaded.
            crate::transit::begin(&mut commands, e, feet, shared::net::TransitKind::Respawn, time.elapsed_secs());
            info!("combat: {} respawned in the infirmary", name.0);
            let fx = SpellFx { kind: FxKind::Respawned, spell: Spell::BasicCast, caster: pid.0, cast_id: 0, target: Some(pid.0), pos: pos.0, dir: Vec3::ZERO, tick, amount: 0.0, normal: SpellFx::NO_NORMAL };
            let _ = sender.send::<SpellFx, CombatChannel>(&fx, &server, &crate::dungeon_world::fx_scope(&fx));
            continue;
        }
        // AU01: one `KnockedOut` event as a body goes down, from any source (a hit, melee, a
        // takedown, a blast): clients play its dying cry. Protocol unchanged (the kind existed).
        let ko = st.knocked_out(tick);
        if ko && !pv.ko_was {
            let fx = SpellFx { kind: FxKind::KnockedOut, spell: Spell::BasicCast, caster: 0, cast_id: 0, target: Some(pid.0), pos: pos.0, dir: Vec3::ZERO, tick, amount: 0.0, normal: SpellFx::NO_NORMAL };
            let _ = sender.send::<SpellFx, CombatChannel>(&fx, &server, &crate::dungeon_world::fx_scope(&fx));
            // Plugins' `entity.ko` (plugins.md §5.4): the killer when a combat hit did it.
            let (killer, killer_id) = credit.0.remove(&e).unwrap_or_default();
            kos.write(KnockedOut { victim: e, victim_id: pid.0, killer, killer_id, pos: pos.0 });
            if let Some(l) = led.as_deref_mut() {
                l.kos += 1;
                info!("{}", l.line(&name.0, max_health));
                l.logged_at = tick;
                l.dirty = false;
            }
        } else if !ko && !credit.0.is_empty() {
            credit.0.remove(&e);
        }
        pv.ko_was = ko;
        // PvP consent: a requested close of duelling lands once no PvP hit for `combat.pvp_flag_off_secs`.
        if pv.duel_close_at != 0 && tick >= pv.duel_close_at {
            let free_at = if pv.last_pvp == 0 { 0 } else { pv.last_pvp + ticks(PVP_FLAG_OFF_SECS.get()) };
            if tick >= free_at {
                pv.duel_close_at = 0;
                if st.duel {
                    st.duel = false;
                    info!("combat: {} closes duelling", name.0);
                }
            } else {
                pv.duel_close_at = free_at;
            }
        }
        if ko {
            continue;
        }
        // Spell gameplay verification (`OPENHL_SPELL_TRACE=1`, headless runs): every 0.25 s, each
        // body's statuses and its height above a Levioso lift point.
        static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *TRACE.get_or_init(|| std::env::var("OPENHL_SPELL_TRACE").is_ok_and(|v| v == "1")) && tick.is_multiple_of(15) {
            let set = st.statuses(tick);
            if !set.is_empty() {
                let list: Vec<Status> = set.iter().collect();
                info!("spelltrace: {} {:?} y {:.2} (above lift {:.2}) v ({:.1}, {:.1}, {:.1})", name.0, list, pos.0.y, pos.0.y - st.lift_y, vel.x, vel.y, vel.z);
            }
        }
        // Spell gameplay: Crucio's curse and burning (Incendio / Confringo on enemies) hurt over
        // time, in the name of whoever started them.
        let dot = if st.curse_until > tick { pv.curse_dps.max(0.0) } else { 0.0 } + if st.burn_until > tick { BURN_DPS.get() } else { 0.0 };
        if dot > 0.0 {
            let before = vit.hp;
            vit.hp = (vit.hp - dot * DT).max(0.0);
            st.last_hit = tick;
            // Polish pass: a duellist's floor holds against damage over time too.
            let ko = st.ko_until;
            hold_floor(floor, before, ko, &mut vit, &mut st);
            if let Some(l) = led.as_deref_mut() {
                l.taken += (before - vit.hp).max(0.0);
                l.last = vit.hp;
                l.dirty = true;
            }
            if vit.hp <= 0.0 {
                st.ko_until = tick + ticks(KO_SECS.get());
                st.protego = false;
                let (by, id) = pv.dot_from;
                credit.0.insert(e, (by, (id != 0).then_some(id)));
                info!("combat: {} succumbs to {}", name.0, if st.curse_until > tick { "the Cruciatus Curse" } else { "the flames" });
                continue;
            }
        }
        // Protego is up while held and paid for.
        // School life: Protego is taught in Year 1 Defence (`crate::school::SpellGate`).
        // G02: an enemy's coloured shield (HL `EnemyDefenseParams`) is not a mana-paid Protego:
        // it holds until a matching break, its deflect limit or the brain lowers it (before,
        // the drain emptied mana every few seconds and the brain read the drop as a break).
        let free_shield = creature && st.shield != 0;
        // Spell feel G2: HL's Protego is free (no mana): it needs mana only with `combat.mana_costs`.
        let mana_on = MANA_COSTS.get();
        let up = input.protego && !st.stunned(tick) && (!mana_on || vit.mana > 0.0 || free_shield) && gate.as_deref().is_none_or(|g| g.allows(e, shared::school::PROTEGO));
        if st.protego != up {
            st.protego = up;
        }
        if up && !pv.protego_was_up {
            pv.protego_since = tick;
        }
        pv.protego_was_up = up;
        let mut v = *vit;
        if up && !free_shield && mana_on {
            v.mana = (v.mana - PROTEGO_DRAIN.get() * DT).max(0.0);
        } else {
            v.mana = (v.mana + MANA_REGEN.get() * DT).min(MAX_MANA.get());
        }
        // (M4b creatures heal only when they give up a fight: the enemy AI's leash.)
        if !creature && tick.saturating_sub(st.last_hit) > ticks(HEALTH_REGEN_DELAY.get()) {
            // rc159 (`dungeon.health_regen`): inside a dungeon, that share of the natural regeneration.
            v.hp = (v.hp + HEALTH_REGEN.get() * crate::dungeon_loot::regen_share(world) * DT).min(max_health);
        }
        if let Some(l) = led.as_deref_mut() {
            if v.hp > l.last + 1e-6 {
                l.regen += v.hp - l.last;
                l.dirty = true;
            }
            l.last = v.hp;
        }
        // Only touch the replicated component when a value moved (on change only).
        if (v.mana - vit.mana).abs() > 1e-4 || (v.hp - vit.hp).abs() > 1e-4 {
            *vit = v;
        }
        // Dodge: a new press that the (already gated) input lets through.
        if input.dodge && !pv.dodge_was_held && cd.dodge_ready <= tick {
            // HL's roll i-frames, halved for a second roll in a row and gone for a third (PvP).
            pv.dodge_chain = if pv.last_dodge != 0 && tick.saturating_sub(pv.last_dodge) < ticks(DODGE_CHAIN_SECS.get()) { pv.dodge_chain.saturating_add(1) } else { 0 };
            pv.last_dodge = tick;
            let frac = match pv.dodge_chain {
                0 => 1.0,
                1 => 0.5,
                _ => 0.0,
            };
            if frac > 0.0 {
                st.iframes_until = tick + ticks(DODGE_IFRAME_SECS.get() * frac);
            }
            cd.dodge_ready = tick + ticks(DODGE_COOLDOWN.get());
        }
        pv.dodge_was_held = input.dodge;
    }
}

/// M4b: casts the server itself makes (enemy AI): the caster's entity and the cast
/// (`view_tick` is ignored: the server sees the present). Validated and paid exactly
/// like a client's, so an enemy is held to the same cooldowns, mana and crowd control.
#[derive(Resource, Default)]
///
/// `.1`: extra [`Projectile`] flags for a cast, keyed by (caster, `CastSpell::cast_id`): the enemy
/// AI marks HL's red attacks (`EnemyAttackData.UnblockableByPlayer`) [`Projectile::UNBLOCKABLE`]
/// when it pushes the cast (`ServerCasts::push_flagged`). Taken when the cast is accepted or
/// refused; stale ones are dropped.
///
/// `.2`: the HL damage of an enemy's spell attack (its `EnemyAttackData.DamageLevel`, group-scaled),
/// keyed the same way ([`ServerCasts::damage`]): it replaces the player spell table's damage on that
/// bolt ([`BoltDamage`]) while `combat.enemy_spell_hl_damage` is on.
pub struct ServerCasts(pub Vec<(Entity, CastSpell)>, pub std::collections::HashMap<(Entity, u32), u8>, pub std::collections::HashMap<(Entity, u32), f32>);

impl ServerCasts {
    /// Flags the cast `cast_id` of `caster` (pushed or about to be pushed) with `flags`.
    pub fn flag(&mut self, caster: Entity, cast_id: u32, flags: u8) {
        if flags != 0 {
            self.1.insert((caster, cast_id), flags);
        }
    }

    /// Gives the cast `cast_id` of `caster` its own damage (an enemy attack's HL damage).
    pub fn damage(&mut self, caster: Entity, cast_id: u32, damage: f32) {
        if damage.is_finite() && damage >= 0.0 {
            self.2.insert((caster, cast_id), damage);
        }
    }
}

/// Server-only: a bolt's own base damage (an enemy attack's HL damage, [`ServerCasts::damage`]) in
/// place of its spell's table damage. Not replicated: clients learn damage from `SpellFx::amount`.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct BoltDamage(pub f32);

/// Cone spells accepted but not yet at their `FireWand`: (fire tick, caster, aim, spell,
/// cast id, rewind, caster's faction).
#[derive(Default)]
struct PendingCones(Vec<(u32, u64, Vec3, Spell, u32, u32, Option<Faction>)>);

/// M4b: a creature's melee strike, proposed by `propose_melee` and applied by [`apply_hits`] (dodge i-frames, frontal
/// Protego unless unblockable, damage, a shove, KO).
pub struct MeleeHit {
    pub attacker: Entity,
    pub target: Entity,
    pub damage: f32,
    pub unblockable: bool,
    /// Shove (m/s) along the attacker → target direction, with a little lift.
    pub shove: f32,
    /// Where the strike comes from when that isn't the attacker's body (a thrown plant, a
    /// Thunderbrew storm): sets the shove and the Protego facing.
    pub origin: Option<Vec3>,
}

#[derive(Resource, Default)]
pub struct MeleeHits(pub Vec<MeleeHit>);

/// Casts from clients (and the server's own, [`ServerCasts`]): validate, pay, then spawn
/// the projectile (or resolve the cone).
fn receive_casts(
    mut commands: Commands,
    mut pending: Local<PendingCones>,
    timeline: Res<LocalTimeline>,
    mut sender: ServerMultiMessageSender,
    server: Single<&Server>,
    mut stats: ResMut<CombatStats>,
    mut server_casts: ResMut<ServerCasts>,
    mut links: Query<(Entity, &mut MessageReceiver<CastSpell>, &mut MessageSender<CastResult>, &ClientInfo), With<ClientOf>>,
    mut players: Query<(
        &PlayerName,
        &PlayerId,
        &Position,
        &Rotation,
        &PosHistory,
        &mut Vitals,
        &mut CombatState,
        &mut Cooldowns,
        &mut CombatPriv,
        &mut LinearVelocity,
        Option<&GearPower>,
        // School life (PvP combat XP): who last hurt a player (`school::xp`).
        Option<&mut LastAttacker>,
        Entity,
        Has<ServerPlayer>,
    ), With<Character>>,
    flying: Query<&shared::flight::Flight>,
    bodies: Query<(Option<&HitBody>, Option<&Faction>)>,
    factions: Query<(&PlayerId, &Faction)>,
    mut world_cones: MessageWriter<WorldSpellCone>,
    gate: Option<Res<crate::school::SpellGate>>,
    (loadouts, creatures, worlds, mut hits_out, sight, kinds): (
        Query<&crate::loadout::SpellLoadout>,
        Query<(&PlayerId, &Position, &shared::enemy::Creature, &shared::enemy::CreatureState)>,
        // Open-world dungeons (docs/design/dungeons-open-world.md): each body's world, and a
        // dungeon caster's room (its bolts replicate only inside that dungeon); economy Stage B:
        // standing in a Contested region.
        Query<(&PlayerId, &shared::net::PlayerWorld, Option<&Rooms>, Has<crate::gathering::ContestedGround>)>,
        // Proposed cone / takedown hits (applied by `apply_hits` after the `HitGate`).
        ResMut<PendingHits>,
        // M07: line of sight for cones and takedowns (the world's colliders, not bodies).
        (SpatialQuery, Query<(), With<Character>>, Query<(&PlayerId, &CollisionLayers)>),
        // Spell gameplay: victims' kinds (HL per-victim durations, size limits).
        BodyKinds,
    ),
) {
    if server_casts.1.len() > 256 {
        server_casts.1.clear();
    }
    if server_casts.2.len() > 256 {
        server_casts.2.clear();
    }
    let tick = timeline.tick().0;
    let world_of = |id: u64| worlds.iter().find(|w| w.0.0 == id).map(|w| w.1.clone()).unwrap_or_default();
    // M07: a wall of the caster's world between `from` and `to` (a cone or takedown can't reach
    // through it; bolts already stop at walls in `step_projectiles`).
    let (spatial, chars, layers) = &sight;
    let blocked = |caster: u64, from: Vec3, to: Vec3| -> bool {
        let seg = to - from;
        let Ok(dir) = Dir3::new(seg) else { return false };
        let mask = layers.iter().find(|l| l.0.0 == caster).map_or(CollisionLayers::default().memberships, |l| l.1.memberships);
        let filter = SpatialQueryFilter::from_mask(mask);
        spatial.cast_ray_predicate(from, dir, (seg.length() - 0.3).max(0.0), true, &filter, &|e| !chars.contains(e)).is_some()
    };
    // Stealth takedowns, resolved after the caster borrow ends: (caster, target, cast id, dir).
    let mut takedowns: Vec<(u64, u64, u32, Vec3)> = vec![];
    // Cone hits are resolved after the caster borrow ends.
    let mut cones: Vec<(u64, Vec3, Vec3, Spell, u32, u32, Option<Faction>)> = vec![];
    // Cones whose `FireWand` has come: from the caster's wand where they stand now.
    // G03: a caster stunned / disarmed / KO'd since the press loses the cone (like a bolt's
    // `interrupted`); everyone's pending flame is cancelled by the Fizzle.
    let mut cone_fizzles: Vec<SpellFx> = vec![];
    pending.0.retain(|&(at, caster, dir, spell, cast_id, rewind, faction)| {
        if at > tick {
            return true;
        }
        if let Some(t) = players.iter().find(|t| t.1.0 == caster) {
            let origin = cast_origin(t.2.0, dir);
            if t.6.can_cast(tick) {
                cones.push((caster, origin, dir, spell, cast_id, rewind, faction));
            } else {
                info!("combat: {}'s {} is interrupted before it leaves the wand", t.0.0, spell.def().name);
                cone_fizzles.push(SpellFx { kind: FxKind::Fizzle, spell, caster, cast_id, target: None, pos: origin, dir, tick, amount: 0.0, normal: SpellFx::NO_NORMAL });
            }
        }
        false
    });
    for fx in cone_fizzles {
        stats.interrupts += 1;
        let _ = sender.send::<SpellFx, CombatChannel>(&fx, &server, &crate::dungeon_world::fx_scope(&fx));
    }
    // (client link to reply on, caster, cast): clients' first, then the server's own.
    let mut todo: Vec<(Option<Entity>, Option<Entity>, CastSpell)> = vec![];
    for (link, mut rx, _, info) in &mut links {
        // M07: a bounded number per link per tick (the rest of a flood is dropped with the
        // drain; the 6/s rate below still applies to what's kept).
        for cast in rx.receive().take(4) {
            todo.push((Some(link), info.player, cast));
        }
    }
    todo.extend(server_casts.0.drain(..).map(|(e, c)| (None, Some(e), c)));
    for (link, player, cast) in todo {
        let mut reply = |ok: bool, reason: &str| {
            if let Some((_, _, mut tx, _)) = link.and_then(|l| links.get_mut(l).ok()) {
                tx.send::<CombatChannel>(CastResult { cast_id: cast.cast_id, ok, reason: reason.into() });
            }
        };
        {
            let Some(Ok((name, pid, pos, _, _, mut vit, mut st, mut cd, mut pv, vel, gp, _, _, _))) = player.map(|p| players.get_mut(p)) else {
                reply(false, "not in the world");
                continue;
            };
            let def = cast.spell.def();
            let dir = cast.aim_dir.normalize_or_zero();
            let faction = player.and_then(|p| bodies.get(p).ok()).and_then(|b| b.1.copied());
            // No casting off the ground — on a broom/mount, or swimming (water.md "no casting
            // while swimming"): same `Flight::mode != Ground` gate as the broom/mount refusal
            // already used, just worded per mode now that swimming shares it.
            let locomotion_mode = player.and_then(|p| flying.get(p).ok()).map(|f| f.mode);
            let on_broom = locomotion_mode.is_some_and(|m| m != shared::flight::MoveMode::Ground);
            let locomotion_reason = match locomotion_mode {
                Some(shared::flight::MoveMode::Swim) => "swimming",
                Some(shared::flight::MoveMode::Mantle) => "climbing",
                _ => "riding",
            };
            // Ancient Magic (finisher, throw) is paid from the meter, not mana: one section per
            // finisher (HL), half a section per throw (combat feel).
            let ancient_price = ancient_cost(cast.spell);
            let finisher = ancient_price > 0.0;
            // Combat feel: Stupefy while Protego is up or just after a block is HL's Protego
            // counter (`ABL_WandCast_ProtegoRetaliation`): no mana, no Stupefy cooldown.
            let counter = cast.spell == Spell::Stupefy && st.counter_open(tick);
            // Petrificus from Disillusionment on an unaware enemy in reach: HL's stealth takedown.
            let takedown = if cast.spell == Spell::Petrificus && st.stealthed(tick) {
                creatures
                    .iter()
                    .filter(|(id, cpos, c, cs)| {
                        let to = cpos.0 - pos.0;
                        id.0 != pid.0 && c.hostile && !cs.in_combat() && cs.phase != shared::enemy::Phase::Defeated && to.length() <= TAKEDOWN_RANGE.get() && to.normalize_or_zero().dot(dir) > 0.5 && !blocked(pid.0, pos.0, cpos.0)
                    })
                    .min_by(|a, b| a.1.0.distance(pos.0).total_cmp(&b.1.0.distance(pos.0)))
                    .map(|(id, ..)| id.0)
            } else {
                None
            };
            if cast.spell == Spell::Petrificus && st.stealthed(tick) && takedown.is_none()
                && let Some((_, cpos, _, cs)) = creatures.iter().filter(|c| c.0.0 != pid.0).min_by(|a, b| a.1.0.distance(pos.0).total_cmp(&b.1.0.distance(pos.0)))
            {
                info!("combat: {}'s stealth Petrificus has no takedown target (nearest enemy {:?} at {:.1} m)", name.0, cs.phase, cpos.0.distance(pos.0));
            }
            if cast.spell == Spell::Disillusionment {
                info!("combat: {} is disillusioned", name.0);
            }
            // HL's stealth takedown is Petrificus on the Protego key: it needs no slot.
            let unslotted = !counter
                && takedown.is_none()
                && shared::combat::slottable(cast.spell)
                && player.and_then(|p| loadouts.get(p).ok()).is_some_and(|l| l.ready() && !in_loadout(&l.sets, cast.spell));
            let ready = if counter || takedown.is_some() { cd.global_ready <= tick } else { cd.ready(cast.spell, tick) };
            // Dev only (`OPENHL_DEV_ANCIENT_FULL=1`, logged at startup): the meter is always
            // full, so test runs can capture the finisher.
            static DEV_FULL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            if finisher && *DEV_FULL.get_or_init(|| {
                let on = std::env::var("OPENHL_DEV_ANCIENT_FULL").is_ok_and(|v| v == "1");
                if on {
                    warn!("combat: OPENHL_DEV_ANCIENT_FULL=1 — Ancient Magic meter always full (dev only)");
                }
                on
            }) {
                vit.ancient = ANCIENT_MAX;
            }
            // School life (docs/design/progression.md §3): spells are learned in class; the
            // Unforgivables never (`crate::school::SpellGate`).
            // Spell gameplay: an unlocked Unforgivable (`combat.unforgivables_unlocked`) is never
            // taught, so it needs no learning; locked, `cut` refuses it below.
            let unlearned = !cast.spell.unforgivable() && player.is_some_and(|p| gate.as_deref().is_some_and(|g| !g.allows(p, shared::school::spell_key(cast.spell))));
            // Release cut (owner 2026-10-06): Ancient Magic is not a player spell; the Unforgivables
            // only with `combat.unforgivables_unlocked` (off: this project's servers never allow them).
            let cut = link.is_some() && !shared::combat::player_castable(cast.spell);
            // HL's Disillusionment is a toggle: cast again while it is on, it drops (no cost, no
            // cooldown); clients play its `EndMuzzleFX2` wand trail on the stealth's end.
            if cast.spell == Spell::Disillusionment && shared::combat::disillusion_toggle() && !cut && pv.stealth_from_spell && st.stealthed(tick) {
                pv.stealth_from_spell = false;
                st.stealth_until = tick;
                info!("combat: {} drops Disillusionment", name.0);
                reply(true, "");
                continue;
            }
            let why = if cut {
                warn!("combat: anti-cheat: {} sent a cut / locked spell ({}); refused", name.0, def.name);
                Some("not available")
            } else if cast.spell.utility().is_some() {
                // Slotted utility spells go through `UtilityCast` (`server::utility`).
                Some("utility spell")
            } else if unlearned {
                Some("not learned")
            } else if unslotted {
                Some("not in your spell sets")
            } else if on_broom {
                Some(locomotion_reason)
            } else if !st.can_cast(tick) {
                Some(if st.knocked_out(tick) { "knocked out" } else if st.stunned(tick) { "stunned" } else { "disarmed" })
            } else if !ready {
                Some("cooldown")
            } else if finisher && vit.ancient < ancient_price {
                Some("ancient magic not ready")
            } else if !finisher && !counter && takedown.is_none() && vit.mana < mana_cost(cast.spell) {
                Some("mana")
            } else if dir == Vec3::ZERO || !dir.is_finite() {
                Some("bad aim")
            } else {
                if tick.saturating_sub(pv.window_start) >= TICK_HZ as u32 {
                    pv.window_start = tick;
                    pv.casts_in_window = 0;
                }
                pv.casts_in_window += 1;
                (pv.casts_in_window > MAX_CASTS_PER_SEC.get()).then_some("rate")
            };
            // The enemy AI's flags for this cast (red attacks), taken either way.
            let extra_flags = if link.is_none() { player.and_then(|p| server_casts.1.remove(&(p, cast.cast_id))).unwrap_or(0) } else { 0 };
            // An enemy attack's own HL damage (`combat.enemy_spell_hl_damage`), taken either way.
            let own_damage = if link.is_none() { player.and_then(|p| server_casts.2.remove(&(p, cast.cast_id))).filter(|_| ENEMY_SPELL_HL_DAMAGE.get()) } else { None };
            if let Some(why) = why {
                stats.refused += 1;
                if link.is_some() { crate::cheats::note_cast(&name.0, why, def.name); }
                if spell_trace() {
                    info!("spelltrace: {}'s {} refused ({why}) mana {:.0}", name.0, def.name, vit.mana);
                }
                if unlearned {
                    info!("combat: {}'s {} refused: not learned yet (school, docs/design/progression.md §3)", name.0, def.name);
                }
                if link.is_none() {
                    debug!("combat: {}'s {} refused ({why})", name.0, def.name);
                }
                reply(false, why);
                continue;
            }
            let mut flags = extra_flags & Projectile::UNBLOCKABLE;
            if counter {
                // Free; the counter is spent (Stupefy's own cooldown is untouched).
                st.counter_until = 0;
                flags |= Projectile::COUNTER;
                stats.counters += 1;
            } else if takedown.is_some() {
                cd.spell_ready[cast.spell.index()] = tick + ticks(TAKEDOWN_COOLDOWN.get());
            } else {
                vit.mana = (vit.mana - mana_cost(cast.spell)).max(0.0);
                cd.spell_ready[cast.spell.index()] = tick + ticks(def.cooldown * gp.map_or(1.0, |g| g.cooldown_mul(cast.spell)));
            }
            vit.ancient = (vit.ancient - ancient_price).max(0.0);
            cd.global_ready = tick + ticks(GLOBAL_COOLDOWN.get());
            if spell_trace() {
                info!("spelltrace: {} casts {} (target {}) mana {:.0} (cost {:.0}), next in {:.1} s", name.0, def.name, cast.target, vit.mana, mana_cost(cast.spell), cd.spell_ready[cast.spell.index()].saturating_sub(tick) as f32 / TICK_HZ as f32);
            }
            if cast.spell == Spell::AncientThrow {
                stats.throws += 1;
            }
            // HL's light combo: the 4th Basic Cast in a chain is the finisher.
            let mut combo_step = 0;
            if cast.spell == Spell::BasicCast {
                let (step, next, until) = advance_combo(st.combo_step, st.combo_until, tick);
                combo_step = step;
                st.combo_step = next;
                st.combo_until = until;
                if step >= COMBO_FINISHER_STEP {
                    flags |= Projectile::FINISHER;
                    stats.finishers += 1;
                }
            }
            // Casting drops Disillusionment (the stealth opener above already used it).
            if cast.spell == Spell::Disillusionment {
                pv.stealth_from_spell = true;
            } else if pv.stealth_from_spell {
                pv.stealth_from_spell = false;
                st.stealth_until = st.stealth_until.min(tick);
            }
            // The server's own casts see the present: nothing to rewind.
            let rewind = if link.is_some() { tick.saturating_sub(cast.view_tick).min(ticks(MAX_REWIND_SECS.get())) } else { 0 };
            if link.is_some() {
                pv.view_delay = if pv.view_delay == 0 { rewind.max(1) } else { (pv.view_delay * 3 + rewind) / 4 };
            }
            stats.casts += 1;
            stats.rewind_sum += rewind as u64;
            stats.rewind_max = stats.rewind_max.max(rewind);
            // HL's `FireWand`: a player's spell leaves the wand this long into the cast animation
            // (the server's own casts — enemy AI — already time their wind-up themselves).
            let fire = if link.is_some() && takedown.is_none() { fire_ticks(cast.spell, combo_step) } else { 0 };
            let origin = fire_origin(pos.0, vel.0, dir, fire as f32 / TICK_HZ as f32);
            match def.delivery {
                Delivery::Projectile { .. } if takedown.is_some() => {
                    takedowns.push((pid.0, takedown.unwrap_or_default(), cast.cast_id, dir));
                }
                Delivery::Projectile { .. } => {
                    // Spell feel G7: the caster's lock / auto-target, which the bolt homes on
                    // (`steer_bolts`); never ourselves.
                    let target = if cast.target == pid.0 { 0 } else { cast.target };
                    let proj = Projectile { spell: cast.spell, caster: pid.0, cast_id: cast.cast_id, origin, dir, spawn_tick: tick + fire, rewind, flags, target };
                    let mut bolt = commands.spawn((Name::new(format!("{} {}", def.name, name.0)), proj, Replicate::to_clients(NetworkTarget::All)));
                    if let Some(path) = BoltPath::for_projectile(&proj) {
                        bolt.insert(path);
                    }
                    if let Some(d) = own_damage {
                        bolt.insert(BoltDamage(d));
                    }
                    // A bolt cast inside a dungeon is seen only there (its frame overlaps the
                    // castle's: Overland clients would see it fly through the castle).
                    if let Some(Ok((_, shared::net::PlayerWorld::Dungeon(_), Some(rooms), _))) = player.map(|p| worlds.get(p)) {
                        bolt.insert(rooms.clone());
                    }
                }
                Delivery::Cone { .. } if fire > 0 => pending.0.push((tick + fire, pid.0, dir, cast.spell, cast.cast_id, rewind, faction)),
                Delivery::Cone { .. } => cones.push((pid.0, origin, dir, cast.spell, cast.cast_id, rewind, faction)),
                // Disillusionment: applies to the caster at once, no target.
                Delivery::SelfBuff => {
                    if let Effect::Stealth { secs } = def.effect {
                        st.stealth_until = tick + ticks(secs);
                    }
                }
            }
            reply(true, "");
            let fx = SpellFx { kind: FxKind::Cast, spell: cast.spell, caster: pid.0, cast_id: cast.cast_id, target: None, pos: origin, dir, tick, amount: fire as f32 / TICK_HZ as f32, normal: SpellFx::NO_NORMAL };
            // (`amount` on a Cast = its `FireWand` delay in seconds: clients play cone effects then.)
            let _ = sender.send::<SpellFx, CombatChannel>(&fx, &server, &crate::dungeon_world::fx_scope(&fx));
            debug!("combat: {} casts {} (rewind {rewind})", name.0, def.name);
            // School life: a gated student's learned spell went off (the verification trail).
            if cast.spell != Spell::BasicCast
                && let (Some(p), Some(g)) = (player, gate.as_deref())
                && g.gated(p)
            {
                info!("combat: {} casts {} ({})", name.0, def.name, if g.practising(p, shared::school::spell_key(cast.spell)) { "lesson practice" } else { "learned" });
            }
        }
    }
    for (caster, origin, dir, spell, cast_id, rewind, faction) in cones {
        let def = spell.def();
        let Delivery::Cone { half_angle_deg } = def.delivery else { continue };
        world_cones.write(WorldSpellCone { spell, origin, dir, range: def.range, half_angle_deg, caster });
        let caster_row = players.iter().find(|t| t.1.0 == caster);
        let caster_name = caster_row.map(|t| t.0.0.clone()).unwrap_or_default();
        let off_mul = caster_row.map(|t| t.10.copied().unwrap_or_default().offence_for(spell, t.6.buff_offence_until > tick)).unwrap_or(1.0);
        let (caster_e, caster_player, caster_pos) = caster_row.map_or((None, false, None), |t| (Some(t.12), t.13, Some(t.2.0)));
        let caster_world = world_of(caster);
        let caster_imperio = caster_row.and_then(|t| t.6.imperio_master(tick));
        let caster_pvp = caster_row.filter(|t| t.13).map(|t| *t.6);
        let contested = matches!(caster_world, shared::net::PlayerWorld::Dungeon(_)) || worlds.iter().any(|w| w.0.0 == caster && w.3);
        for (_, tid, pos, rot, hist, tvit, st, _, _, _, gp, _, te, tplayer) in &players {
            if tid.0 == caster || tvit.hp <= 0.0 || st.invulnerable(tick) || friendly(faction, caster, caster_imperio, tid.0, tplayer, st.imperio_master(tick), &factions) || world_of(tid.0) != caster_world || pvp_spared(caster_pvp.as_ref(), tplayer, st, contested || crate::conduct::dark_id(tid.0)) {
                continue;
            }
            let body = hist.at(tick.saturating_sub(rewind)).unwrap_or(pos.0);
            if in_cone(origin, dir, def.range, half_angle_deg, body) && !blocked(caster, origin, body) {
                let blocked = blocks(st, rot, dir, def, 0);
                let def_mul = gp.copied().unwrap_or_default().defence_mul(st.buff_defence_until > tick);
                let n = hit_numbers(spell, 0, tick, blocked, off_mul, def_mul, st, &victim_info(&kinds, te, tvit.hp, caster));
                hits_out.0.push(PendingHit {
                    victim: te,
                    victim_id: tid.0,
                    victim_is_player: tplayer,
                    victim_pos: pos.0,
                    attacker: caster_e,
                    attacker_id: Some(caster),
                    attacker_is_player: caster_player,
                    attacker_pos: caster_pos,
                    cause: n.cause(0),
                    spell: Some(spell),
                    base: def.damage,
                    amount: n.damage,
                    effect: n.effect(),
                    blocked,
                    cancelled: false,
                    proposed: n.damage,
                    proposed_effect: n.effect(),
                    kind: HitKind::Cone { origin, dir, body, cast_id, caster_name: caster_name.clone(), off_mul },
                });
            }
        }
    }
    // Stealth takedowns: HL `StealthTakedown` (250 HL damage = 125 of ours at the 0.5 scale),
    // then Petrificus' bind on whatever survives (a troll does).
    for (caster, target, cast_id, dir) in takedowns {
        let caster_row = players.iter().find(|t| t.1.0 == caster);
        let caster_name = caster_row.map(|t| t.0.0.clone()).unwrap_or_default();
        let (caster_e, caster_player, caster_pos) = caster_row.map_or((None, false, None), |t| (Some(t.12), t.13, Some(t.2.0)));
        let Some(t) = players.iter().find(|t| t.1.0 == target) else { continue };
        let (tpos, amount) = (t.2, TAKEDOWN_DAMAGE.min(t.5.hp));
        let effect = Some(Spell::Petrificus.def().effect);
        hits_out.0.push(PendingHit {
            victim: t.12,
            victim_id: target,
            victim_is_player: t.13,
            victim_pos: tpos.0,
            attacker: caster_e,
            attacker_id: Some(caster),
            attacker_is_player: caster_player,
            attacker_pos: caster_pos,
            cause: HitCause::Takedown,
            spell: Some(Spell::Petrificus),
            base: TAKEDOWN_DAMAGE,
            amount,
            effect,
            blocked: false,
            cancelled: false,
            proposed: amount,
            proposed_effect: effect,
            kind: HitKind::Takedown { dir, cast_id, caster_name },
        });
    }
}

/// HL `SpellDefinition` `StealthTakedown.DamageCharacter` 250 at the M4b 0.5 damage scale.
const TAKEDOWN_DAMAGE: f32 = 125.0;

/// Would Protego stop `def` coming along `dir` at a target facing `rot`? (`flags`: the bolt's;
/// an enemy's red attack, [`Projectile::UNBLOCKABLE`], never is.)
fn blocks(st: &CombatState, rot: &Rotation, dir: Vec3, def: &SpellDef, flags: u8) -> bool {
    let facing = rot.0 * Vec3::NEG_Z;
    st.protego && def.blockable && flags & Projectile::UNBLOCKABLE == 0 && facing.dot(-dir) >= PROTEGO_HALF_ANGLE_DEG.get().to_radians().cos()
}

fn shield_name(shield: u8) -> &'static str {
    match shield {
        SHIELD_A => "yellow",
        SHIELD_B => "purple",
        SHIELD_C | SHIELD_D => "red",
        _ => "white",
    }
}

/// Who a hit lands on, beyond its combat state (spell gameplay 2026-10-15): HL's per-victim
/// durations ([`VictimClass`]), its size (`SpellDefinition.SizeLimit`), its health now (Avada
/// Kedavra) and the caster's id (Imperius' master).
#[derive(Clone, Copy, Debug)]
pub struct VictimInfo {
    pub class: VictimClass,
    pub size: SizeClass,
    pub hp: f32,
    pub caster_id: u64,
    /// The bolt's own base damage ([`BoltDamage`]: an enemy attack's HL damage), else the spell's.
    pub own_damage: Option<f32>,
}

impl Default for VictimInfo {
    fn default() -> Self {
        Self { class: VictimClass::Player, size: SizeClass::M, hp: MAX_HEALTH.get(), caster_id: 0, own_damage: None }
    }
}

/// A body's victim class and size from its components.
pub fn victim_kind(is_player: bool, faction: Option<&Faction>, creature: Option<&Creature>) -> (VictimClass, SizeClass) {
    if is_player {
        return (VictimClass::Player, SizeClass::M);
    }
    let class = match faction {
        Some(Faction::Beasts | Faction::Spiders | Faction::Trolls | Faction::Guardians) => VictimClass::Creature,
        _ => VictimClass::Character,
    };
    let size = size_of_kind(creature.map(|c| c.kind.as_str()), creature.is_some_and(|c| shared::enemy::large_from_def(&c.def)));
    (class, size)
}

/// Every body's kind, for [`victim_kind`] lookups by entity.
type BodyKinds<'w, 's> = Query<'w, 's, (Option<&'static Faction>, Option<&'static Creature>, Has<ServerPlayer>)>;

fn victim_info(kinds: &BodyKinds, e: Entity, hp: f32, caster_id: u64) -> VictimInfo {
    let (class, size) = kinds.get(e).map(|(f, c, p)| victim_kind(p, f, c)).unwrap_or((VictimClass::Player, SizeClass::M));
    VictimInfo { class, size, hp, caster_id, own_damage: None }
}

/// The largest body a spell lifts off the ground (Levioso's float): `XL` (troll, acromantula, the
/// tomb protector boss) stays on its feet.
const LIFT_SIZE_LIMIT: SizeClass = SizeClass::L;

/// `spell`'s effect on this victim: HL's per-victim hold length, a daze instead of a float for a
/// body too big to lift ([`LIFT_SIZE_LIMIT`]), nothing on a body over the
/// spell's `SizeLimit` (Transformation on a troll), nothing from Imperius on a player
/// (`BP_ImperiusSpell.bCanAffectPlayer` false).
fn effect_on(spell: Spell, effect: Effect, vi: &VictimInfo) -> Effect {
    if vi.size > size_limit(spell) {
        return Effect::None;
    }
    // Too big to lift (a troll): HL has no levitated pose for these rigs, only `Trl_Rct_Dazed_*`.
    // Lifted, the troll hung in the air playing its walk (trailer6, 2026-12-02); it is dazed where
    // it stands instead, for the same hold.
    if let Effect::Lift { secs, .. } = effect
        && vi.size > LIFT_SIZE_LIMIT
    {
        return Effect::Stun { secs: cc_secs(spell, vi.class, secs) };
    }
    if matches!(effect, Effect::Imperius { .. }) && vi.class == VictimClass::Player {
        return Effect::None;
    }
    match effect.secs() {
        Some(t) if !matches!(effect, Effect::Stealth { .. }) => effect.with_secs(cc_secs(spell, vi.class, t)),
        _ => effect,
    }
}

/// Applies one hit (or block) to a target; returns the FX to announce (without ids).
/// `off_mul` / `def_mul` are the caster's / target's gear + potion-buff damage scale
/// (roadmap item 7: `GearPower::offence_mul` / `defence_mul`, applied here so every call
/// site — projectile, cone, Confringo blast — treats it identically).
///
/// Combat feel: `flags` are the projectile's ([`Projectile::FINISHER`] doubles the damage and
/// knocks down, [`Projectile::REFLECTED`] caps it); a Force / Damage spell on a body held by a
/// Control spell is a category combo (returned as (name, bonus damage) and consuming the hold);
/// a Control spell that lands starts a hold.
/// (The pre-split entry point: [`resolve_gated`] with no gate changes; tests compare the two.)
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn resolve_hit(
    caster: &str,
    target: &str,
    spell: Spell,
    flags: u8,
    tick: u32,
    blocked: bool,
    from: Vec3,
    dir: Vec3,
    target_pos: Vec3,
    off_mul: f32,
    def_mul: f32,
    vit: &mut Vitals,
    st: &mut CombatState,
    vel: &mut LinearVelocity,
) -> (SpellFx, Option<(&'static str, f32)>) {
    let vi = VictimInfo { hp: vit.hp, ..default() };
    resolve_gated(caster, target, spell, flags, tick, blocked, from, dir, target_pos, off_mul, def_mul, None, None, &vi, vit, st, vel)
}

/// A hit's numbers for the state it lands on: [`resolve_gated`] applies them, and proposals show
/// them to the gate (so an ungated hit applies exactly what the gate saw, unless an earlier hit
/// in the same tick changed the state).
struct HitNumbers {
    /// The shield holds it (no hp damage, no effect).
    held: bool,
    combo: Option<ComboHit>,
    /// The spell's damage with gear, no combo/finisher.
    plain: f32,
    damage: f32,
    effect: Effect,
}

impl HitNumbers {
    fn cause(&self, flags: u8) -> HitCause {
        if flags & Projectile::REFLECTED != 0 {
            HitCause::Reflect
        } else if flags & Projectile::FINISHER != 0 {
            HitCause::Finisher
        } else if self.combo.is_some() {
            HitCause::Combo
        } else {
            HitCause::Spell
        }
    }
    fn effect(&self) -> Option<Effect> {
        (!self.held && self.effect != Effect::None).then_some(self.effect)
    }
}

#[allow(clippy::too_many_arguments)]
fn hit_numbers(spell: Spell, flags: u8, tick: u32, blocked: bool, off_mul: f32, def_mul: f32, st: &CombatState, vi: &VictimInfo) -> HitNumbers {
    let def = spell.def();
    let base = vi.own_damage.unwrap_or(def.damage);
    let plain = base * off_mul * def_mul;
    // An enemy's coloured shield (HL): only the matching category breaks it, the rest bounce;
    // an ordinary Protego is pierced by `breaks_protego` spells.
    let held = blocked && if st.shield != 0 { !shield_breaks(st.shield, spell) } else { !def.breaks_protego };
    if held {
        return HitNumbers { held, combo: None, plain, damage: 0.0, effect: Effect::None };
    }
    // HL's close-range follow-up on a body Accio just pulled in (spell gameplay).
    let combo = combo(spell, st.controlled_by(tick)).or_else(|| (spell == Spell::BasicCast && ACCIO_FOLLOWUP_SECS.get() > 0.0 && st.accio_follow_up(tick)).then(accio_follow_up_combo));
    let (mut mul, mut flat, mut effect) = (1.0, 0.0, effect_on(spell, def.effect, vi));
    if flags & Projectile::FINISHER != 0 {
        mul *= FINISHER_DAMAGE_MUL.get();
        effect = FINISHER_EFFECT;
    }
    if let Some(c) = combo {
        mul *= c.damage_mul;
        flat += c.flat;
        if let Some(e) = c.effect {
            effect = e;
        }
    }
    let mut damage = (base * mul + flat) * off_mul * def_mul;
    // HL `AvadaKedavra.DamageCharacter` 10,000,000: every hit point (a named boss survives it).
    if effect == Effect::Kill {
        damage = if st.shield == SHIELD_BOSS { AVADA_BOSS_DAMAGE.get() } else { vi.hp.max(0.0) };
    }
    if flags & Projectile::REFLECTED != 0 {
        damage = damage.min(REFLECT_MAX_DAMAGE.get());
    }
    HitNumbers { held, combo, plain, damage, effect }
}

/// The longest a Force spell's push keeps a body in flight (motor off, speed caps raised).
const KNOCK_FLIGHT_MAX_SECS: f32 = 0.9;

/// Starts a body reaction (what the target's animation shows; see [`CombatState::react_spell`]).
fn react(st: &mut CombatState, spell: Spell, tick: u32, until: u32) {
    st.react_spell = spell as u8;
    st.react_since = tick;
    st.react_until = until.max(tick + 1);
}

/// Applies one hit (or block) with the gate's changes: `amount` / `effect` replace the computed ones.
#[allow(clippy::too_many_arguments)]
fn resolve_gated(
    caster: &str,
    target: &str,
    spell: Spell,
    flags: u8,
    tick: u32,
    blocked: bool,
    from: Vec3,
    dir: Vec3,
    target_pos: Vec3,
    off_mul: f32,
    def_mul: f32,
    amount: Option<f32>,
    gated_effect: Option<Effect>,
    vi: &VictimInfo,
    vit: &mut Vitals,
    st: &mut CombatState,
    vel: &mut LinearVelocity,
) -> (SpellFx, Option<(&'static str, f32)>) {
    let def = spell.def();
    let n = hit_numbers(spell, flags, tick, blocked, off_mul, def_mul, st, &VictimInfo { hp: vit.hp, ..*vi });
    let plain = n.plain;
    let base = SpellFx { kind: FxKind::Hit, spell, caster: 0, cast_id: 0, target: None, pos: target_pos, dir, tick, amount: 0.0, normal: SpellFx::NO_NORMAL };
    if n.held {
        if st.shield != 0 {
            info!("combat: {target}'s {} shield bounces {caster}'s {}", shield_name(st.shield), def.name);
            return (SpellFx { kind: FxKind::Blocked, ..base }, None);
        }
        if MANA_COSTS.get() {
            vit.mana = (vit.mana - plain * 0.5).max(0.0);
        }
        st.counter_until = tick + ticks(COUNTER_WINDOW_SECS.get());
        info!("combat: {target}'s Protego blocks {caster}'s {}", def.name);
        return (SpellFx { kind: FxKind::Blocked, ..base }, None);
    }
    let combo = n.combo;
    let was_lifted = st.lifted(tick);
    if let Some(c) = combo {
        // A combo spends the hold, except a Damage spell on a floating body: HL's float only ends
        // on a `TerminatePreviousEffects` spell (juggling).
        if !(was_lifted && !ends_levitation(spell)) {
            st.control_until = 0;
        }
        if c.name.starts_with("Accio") {
            // The follow-up spends the pull.
            st.react_until = st.react_until.min(tick);
            st.react_spell = 0;
        }
        info!("combat: {caster}'s {} on {target} is a combo ({})", def.name, c.name);
    }
    // HL `TerminatePreviousEffects`: a Force spell, Expelliarmus, Glacius or Transformation ends
    // a Levioso float. Anything else lands on a levitated body and leaves it up (juggling), adding
    // `combat.juggle_extend_secs` (HL: 0) up to `combat.juggle_max_secs`.
    if was_lifted && st.lifted(tick) {
        if ends_levitation(spell) {
            st.control_until = 0;
        } else if spell != Spell::Levioso && JUGGLE_EXTEND_SECS.get() > 0.0 {
            let cap = st.control_since + ticks(JUGGLE_MAX_SECS.get());
            st.control_until = st.control_until.max(tick + ticks(JUGGLE_EXTEND_SECS.get())).min(cap.max(st.control_until));
            st.lift_y += JUGGLE_BUMP_M.get().min((LEVIOSO_HEIGHT.get() * 2.0 - (target_pos.y - st.lift_y)).max(0.0));
        }
    }
    let damage = amount.unwrap_or(n.damage);
    let effect = gated_effect.unwrap_or(n.effect);
    if blocked {
        st.protego = false;
        if st.shield != 0 {
            st.stun_until = st.stun_until.max(tick + ticks(SHIELD_BREAK_STUN_SECS.get()));
            info!("combat: {caster}'s {} breaks {target}'s {} shield", def.name, shield_name(st.shield));
        } else {
            info!("combat: {caster}'s {} breaks {target}'s Protego", def.name);
        }
    }
    vit.hp = (vit.hp - damage).max(0.0);
    vit.ancient = (vit.ancient + ANCIENT_GAIN_TAKEN).min(ANCIENT_MAX);
    st.last_hit = tick;
    let flat = |v: Vec3| Vec3::new(v.x, 0.0, v.z).normalize_or_zero();
    match effect {
        Effect::None | Effect::Explode { .. } | Effect::Stealth { .. } => {}
        Effect::Stun { secs } => {
            st.stun_until = st.stun_until.max(tick + ticks(secs));
            // Petrificus' bind, Glacius' ice, Stupefy's knockdown: the body's reaction.
            react(st, spell, tick, tick + ticks(secs));
        }
        Effect::Disarm { secs } => {
            st.disarm_until = st.disarm_until.max(tick + ticks(secs));
            // HL `DW_Rct_Stumble_Bwd_Disarmed` (1.07 s).
            react(st, spell, tick, tick + ticks(1.067));
        }
        Effect::Slow { secs } => {
            // G03: Arresto *Momentum* stops the body where it is (a Depulso'd or falling target
            // hangs mid-air for the hold, see `CombatState::arrested`), then slows its walking.
            st.slow_until = st.slow_until.max(tick + ticks(secs));
            vel.0 *= ARRESTO_KEEP.get();
            st.knock_until = 0;
            // HL `CharacterTimeDilation` 0.02: the arrested body all but stops in time.
            if ARRESTO_FREEZES.get() {
                st.stun_until = st.stun_until.max(tick + ticks(secs));
                react(st, spell, tick, tick + ticks(secs));
            }
        }
        Effect::Lift { up, secs } => {
            st.stun_until = st.stun_until.max(tick + ticks(secs));
            if LEVIOSO_FLOAT.get() {
                // HL `ABL_Levitated_Start` (gravity x0): the float is measured from where the body
                // was hit; a re-cast on a floating body only refreshes the hold.
                if !was_lifted || st.control_spell != Spell::Levioso as u8 {
                    st.lift_y = target_pos.y;
                    st.control_since = tick;
                }
                vel.0 = Vec3::new(vel.x * 0.2, vel.y.max(0.0), vel.z * 0.2);
                st.knock_until = 0;
            } else {
                vel.0 = Vec3::new(vel.x * 0.2, up, vel.z * 0.2);
                st.knock_until = tick + ticks(secs);
            }
            react(st, spell, tick, tick + ticks(secs));
        }
        Effect::Pull { speed, up, secs } => {
            let to = flat(from - target_pos);
            let stop = ACCIO_STOP_M.get();
            let accio = spell == Spell::Accio || combo.is_some_and(|c| c.name.contains("Accio"));
            let (v, flight) = if stop > 0.0 && accio {
                // HL `BP_AccioSpell`: yanked all the way in (`EndThreshold` 200 cm from the caster)
                // at up to `MaxVelocity` 2500 cm/s.
                let dist = (from - target_pos).with_y(0.0).length();
                let travel = (dist - stop).max(0.0);
                let v = (travel / 0.7).clamp(speed, KNOCK_MAX_SPEED.get().max(speed));
                (v, travel / v)
            } else {
                (speed, secs)
            };
            vel.0 = to * v + Vec3::Y * up;
            let until = tick + ticks(flight.max(0.1));
            st.knock_until = until;
            st.stun_until = st.stun_until.max(until).max(tick + ticks(secs));
            react(st, Spell::Accio, tick, until.max(tick + ticks(secs)));
        }
        Effect::Push { speed, up, secs } => {
            // Descendo's slam-down is a negative `up`: no horizontal pop, mostly down.
            let grounded = !was_lifted && vel.0.y.abs() < 1.0;
            vel.0 = flat(dir) * speed + Vec3::Y * up;
            // HL `BP_DescendoSpell.UpwardVelocity`: a grounded body pops up first; the slam follows
            // after `combat.descendo_pop_secs` (`shared::net::descendo_step`).
            if spell == Spell::Descendo && up < 0.0 && grounded && DESCENDO_POP_SECS.get() > 0.0 {
                vel.0.y = DESCENDO_POP_SPEED.get();
            }
            st.stun_until = st.stun_until.max(tick + ticks(secs));
            // The flight is at most the table's push (0.9 s): HL's longer per-victim holds (Descendo's
            // 2 s on the ground) are the stun, not a frictionless slide (the motor is off in flight).
            st.knock_until = tick + ticks(secs.min(KNOCK_FLIGHT_MAX_SECS));
            // The reaction follows what threw it: Descendo slams, Flipendo flips, the rest send.
            let shown = if flags & Projectile::FINISHER != 0 { Spell::BasicCast } else { spell };
            react(st, shown, tick, tick + ticks(secs));
        }
        Effect::Transform { secs } => {
            // HL `ABL_Transform_*`: an object for the hold (it can't move, cast or strike).
            st.transformed_until = st.transformed_until.max(tick + ticks(secs));
            st.stun_until = st.stun_until.max(tick + ticks(secs));
            st.protego = false;
            vel.0 = Vec3::new(0.0, vel.y.min(0.0), 0.0);
            react(st, spell, tick, tick + ticks(secs));
        }
        Effect::Curse { secs, writhe, .. } => {
            // Crucio: writhes (`Hu_Rct_Ragdoll_Writhe_Loop`) then stays cursed (damage over time in
            // `combat_tick`).
            st.curse_until = st.curse_until.max(tick + ticks(secs));
            st.stun_until = st.stun_until.max(tick + ticks(writhe));
            st.protego = false;
            react(st, spell, tick, tick + ticks(writhe));
        }
        Effect::Imperius { secs } => {
            st.imperio_until = tick + ticks(secs);
            st.imperio_master = vi.caster_id;
            st.protego = false;
        }
        Effect::Kill => {
            react(st, spell, tick, tick + ticks(KO_SECS.get()));
        }
    }
    // HL Incendio / Confringo set humanoids and creatures alight (`DurationCharacter` /
    // `DurationCreature` 5 s; players don't burn).
    if matches!(spell, Spell::Incendio | Spell::Confringo) && vi.class != VictimClass::Player && BURN_DPS.get() > 0.0 {
        st.burn_until = st.burn_until.max(tick + ticks(5.0));
    }
    // A Control spell holds its target (the combo window; Levioso's float; Glacius' ice). Not a
    // Levioso that could not lift its target: a Levioso hold is a float (`CombatState::lifted`).
    if category(spell) == SpellCategory::Control
        && !(spell == Spell::Levioso && !matches!(effect, Effect::Lift { .. }))
        && let Effect::Lift { secs, .. } | Effect::Slow { secs } | Effect::Stun { secs } | Effect::Transform { secs } = effect
    {
        let keep_since = matches!(effect, Effect::Lift { .. }) && was_lifted && st.control_spell == spell as u8;
        if !keep_since && (st.control_until <= tick || st.control_spell != spell as u8) {
            st.control_since = tick;
        }
        st.control_until = st.control_until.max(tick + ticks(secs));
        st.control_spell = spell as u8;
    }
    info!("combat: {caster}'s {} hits {target} for {:.0} (hp {:.0})", def.name, damage, vit.hp);
    if vit.hp <= 0.0 {
        st.ko_until = tick + ticks(KO_SECS.get());
        st.protego = false;
        st.control_until = st.control_until.min(tick);
        info!("combat: {target} is knocked out by {caster} ({:.0} s to the infirmary)", KO_SECS.get());
    }
    (SpellFx { amount: damage, ..base }, combo.map(|c| (c.name, (damage - plain).max(0.0))))
}

impl CombatStats {
    fn count(&mut self, fx: &SpellFx, st: &CombatState, tick: u32) {
        match fx.kind {
            FxKind::Blocked => self.blocks += 1,
            FxKind::ShieldBroken | FxKind::Combo | FxKind::PerfectDodge | FxKind::Takedown => {}
            FxKind::PerfectBlock => self.blocks += 1,
            _ => {
                self.hits += 1;
                if st.ko_until > tick && st.ko_until == tick + ticks(KO_SECS.get()) {
                    self.kos += 1;
                }
            }
        }
    }
}

fn record_history(timeline: Res<LocalTimeline>, mut q: Query<(&Position, &mut PosHistory)>) {
    let tick = timeline.tick().0;
    for (p, mut h) in &mut q {
        h.push(tick, p.0);
    }
}

/// Everything a projectile / blast can hit: players and (M4b) enemies.
type Targets<'w, 's> = Query<
    'w,
    's,
    (
        &'static PlayerName,
        &'static PlayerId,
        &'static Position,
        &'static Rotation,
        &'static PosHistory,
        &'static mut Vitals,
        &'static mut CombatState,
        &'static mut LinearVelocity,
        Option<&'static HitBody>,
        Option<&'static mut LastAttacker>,
        Option<&'static GearPower>,
        Option<&'static CombatPriv>,
        Entity,
        Has<ServerPlayer>,
    ),
>;

/// Roadmap item 7: Ancient Magic meter gain (dealing or taking a hit), by `PlayerId`. A
/// best-effort lookup (misses silently if `id` isn't in `targets` right now, e.g. it just
/// despawned) — never worth failing a hit over.
fn gain_ancient(targets: &mut Targets, id: u64, amount: f32) {
    if let Some((_, _, _, _, _, mut vit, ..)) = targets.iter_mut().find(|t| t.1.0 == id) {
        vit.ancient = (vit.ancient + amount).min(ANCIENT_MAX);
    }
}

/// M4b: is the body with id `target` on the same side as a caster of `faction`?
/// Players have no faction (PvP stays on); creatures never hurt their own faction.
fn same_side(faction: Option<Faction>, target: u64, factions: &Query<(&PlayerId, &Faction)>) -> bool {
    faction.is_some_and(|f| factions.iter().any(|(id, tf)| id.0 == target && *tf == f))
}

/// Spell gameplay: is `target` spared by a spell from `caster` (of `faction`)? An imperiused caster
/// (`caster_imperio` = its master) spares its master, players and the master's other thralls and
/// hits anything else, its own faction included (HL Imperius); a body imperiused by `caster` is
/// spared by it; creatures may hit a body another player imperiused; otherwise [`same_side`].
fn friendly(faction: Option<Faction>, caster: u64, caster_imperio: Option<u64>, target: u64, target_player: bool, target_imperio: Option<u64>, factions: &Query<(&PlayerId, &Faction)>) -> bool {
    if let Some(master) = caster_imperio {
        return target == master || target_player || target_imperio == Some(master);
    }
    if target_imperio == Some(caster) {
        return true;
    }
    if target_imperio.is_some() && faction.is_some() {
        return false;
    }
    same_side(faction, target, factions)
}

/// PvP consent (`combat.pvp_consent`): is a player target spared by a player caster (`caster`: the
/// caster's state when it is a player)? Never for creature casters or targets; never in a dungeon
/// (`contested`).
fn pvp_spared(caster: Option<&CombatState>, target_player: bool, target: &CombatState, contested: bool) -> bool {
    target_player && caster.is_some_and(|c| !pvp_allowed(c, target, contested))
}

/// The attacker side of a proposal: (entity, is a player, where it stands).
fn attacker_of(targets: &Targets, id: u64) -> (Option<Entity>, bool, Option<Vec3>) {
    targets.iter().find(|t| t.1.0 == id).map_or((None, false, None), |t| (Some(t.12), t.13, Some(t.2.0)))
}

/// Moves every projectile one tick along its line and proposes what it touched first (applied by
/// [`apply_hits`] after the [`HitGate`]). Perfect blocks, dodges, wall impacts and fizzles are
/// not damage and resolve here.
/// `OPENHL_SPELL_TRACE=1` (headless verification runs): casts, refusals and every targeted bolt's
/// flight (homing or, the default, straight) are logged (`spelltrace:` lines).
fn spell_trace() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPELL_TRACE").is_ok_and(|v| v == "1"))
}

/// Spell feel G1/G7: integrates every homing bolt's path up to this tick, steering toward its
/// target where the caster saw it (`rewind` ticks ago: the frame its hits are swept against, so
/// lag compensation and homing agree) at HL's homing acceleration (`shared::combat::BoltPath`). A
/// target that rolls (dodge i-frames) loses it for good; one knocked out or gone isn't steered at.
fn steer_bolts(
    timeline: Res<LocalTimeline>,
    mut bolts: Query<(&Projectile, &mut BoltPath)>,
    bodies: Query<(&PlayerId, &Position, &PosHistory, &CombatState, Option<&Creature>)>,
    straight: Query<&Projectile, Without<BoltPath>>,
) {
    let tick = timeline.tick().0;
    if spell_trace() {
        // Owner 2026-10-20 (no homing by default): a targeted bolt without a path flies its cast
        // line; the trace shows the target moving off it.
        for p in &straight {
            if p.target == 0 || tick <= p.spawn_tick {
                continue;
            }
            let b = p.pos_at(tick as f32);
            let a = bodies.iter().find(|b| b.0.0 == p.target).map_or(Vec3::NAN, |(_, pos, _, _, c)| aim_point(pos.0, c.map(|c| c.kind.as_str())));
            let off = (a - b) - p.dir.normalize_or_zero() * (a - b).dot(p.dir.normalize_or_zero());
            info!(
                "spelltrace: bolt {} #{} t{} at ({:.2}, {:.2}, {:.2}) straight | target ({:.2}, {:.2}, {:.2}) {:.2} m, {:.2} m off the cast line | homing false",
                p.spell.name(), p.cast_id, tick - p.spawn_tick, b.x, b.y, b.z, a.x, a.y, a.z, b.distance(a), off.length()
            );
        }
    }
    for (p, mut path) in &mut bolts {
        if tick <= p.spawn_tick || path.last_tick(p) >= tick {
            continue;
        }
        let body = bodies.iter().find(|b| b.0.0 == p.target);
        let mut aim = None;
        path.advance_to(p, tick, |t| match body {
            Some((_, pos, hist, st, c)) if !st.knocked_out(tick) => {
                let at = aim_point(hist.at(t.saturating_sub(p.rewind)).unwrap_or(pos.0), c.map(|c| c.kind.as_str()));
                aim = Some(at);
                (Some(at), st.iframes_until > tick)
            }
            _ => (None, false),
        });
        if spell_trace() {
            let (b, line) = (path.pos_at(p, tick as f32), p.pos_at(tick as f32));
            let a = aim.unwrap_or(Vec3::NAN);
            info!(
                "spelltrace: bolt {} #{} t{} at ({:.2}, {:.2}, {:.2}) straight ({:.2}, {:.2}, {:.2}) off-line {:.2} m | target ({:.2}, {:.2}, {:.2}) {:.2} m | homing {}",
                p.spell.name(), p.cast_id, tick - p.spawn_tick, b.x, b.y, b.z, line.x, line.y, line.z, b.distance(line), a.x, a.y, a.z, b.distance(a), path.homing()
            );
        }
    }
}

fn step_projectiles(
    mut commands: Commands,
    timeline: Res<LocalTimeline>,
    spatial: SpatialQuery,
    mut sender: ServerMultiMessageSender,
    server: Single<&Server>,
    mut stats: ResMut<CombatStats>,
    projectiles: Query<(Entity, &Projectile, Option<&BoltPath>, Option<&BoltDamage>)>,
    characters: Query<Entity, With<Character>>,
    mut targets: Targets,
    (factions, kinds, npcs): (Query<(&PlayerId, &Faction)>, BodyKinds, Query<(&Position, &shared::net::Npc), Without<PlayerId>>),
    mut world_hits: MessageWriter<WorldSpellHit>,
    mut dodged: Local<std::collections::HashSet<(Entity, u64)>>,
    mut reflect_ids: Local<u32>,
    // Open-world dungeons: a bolt meets only the walls and bodies of its caster's world.
    // Economy Stage B: and whether it stands in a Contested region (PvP consent).
    worlds: Query<(&PlayerId, &shared::net::PlayerWorld, Option<&CollisionLayers>, Has<crate::gathering::ContestedGround>)>,
    mut hits_out: ResMut<PendingHits>,
) {
    let tick = timeline.tick().0;
    if dodged.len() > 1024 {
        dodged.clear();
    }
    let bodies: Vec<Entity> = characters.iter().collect();
    let all_filter = SpatialQueryFilter::from_excluded_entities(bodies);
    let world_of: std::collections::HashMap<u64, (shared::net::PlayerWorld, LayerMask)> =
        worlds.iter().map(|(id, w, l, _)| (id.0, (w.clone(), l.map_or(CollisionLayers::default().memberships, |l| l.memberships)))).collect();
    let on_contested_ground: std::collections::HashSet<u64> = worlds.iter().filter(|w| w.3).map(|w| w.0.0).collect();
    let overland = (shared::net::PlayerWorld::Overland, CollisionLayers::default().memberships);
    for (e, p, path, own) in &projectiles {
        let own = own.map(|d| d.0);
        let (caster_world, caster_mask) = world_of.get(&p.caster).unwrap_or(&overland).clone();
        let same_world = |id: u64| world_of.get(&id).map_or(&overland.0, |w| &w.0) == &caster_world;
        let world_filter = all_filter.clone().with_mask(caster_mask);
        let def = p.spell.def();
        let Delivery::Projectile { radius, .. } = def.delivery else { continue };
        // Combat feel: not out of the wand before its `FireWand` tick.
        if tick <= p.spawn_tick {
            continue;
        }
        // G03: a cast interrupted in its wind-up (HL: the hit reaction cancels the cast ability).
        // A caster stunned, disarmed or knocked out between the press and `FireWand` loses the
        // spell (mana and cooldown stay spent); the Fizzle ends everyone's drawn bolt.
        if interrupted(p, tick, targets.iter().find(|t| t.1.0 == p.caster).map(|t| t.6)) {
            stats.interrupts += 1;
            let who = targets.iter().find(|t| t.1.0 == p.caster).map(|t| t.0.0.clone()).unwrap_or_default();
            info!("combat: {who}'s {} is interrupted before it leaves the wand", def.name);
            let fx = SpellFx { kind: FxKind::Fizzle, spell: p.spell, caster: p.caster, cast_id: p.cast_id, target: None, pos: p.origin, dir: p.dir, tick, amount: 0.0, normal: SpellFx::NO_NORMAL };
            let _ = sender.send::<SpellFx, CombatChannel>(&fx, &server, &crate::dungeon_world::fx_target(p.caster));
            commands.entity(e).try_despawn();
            continue;
        }
        // Spell feel G1: a homing bolt's segment is on its path (`steer_bolts`); the sweep is the
        // same capsule sweep per tick, so at HL's 80-120 m/s (1.3-2 m a tick) nothing tunnels.
        let (a, mut b) = (bolt_pos(p, path, tick as f32 - 1.0), bolt_pos(p, path, tick as f32));
        // The way it is flying now (the hit reaction's side, a push's direction, Protego's facing).
        let fdir = path.map_or(p.dir, |b| b.dir_at(p, tick as f32));
        let seg = b - a;
        // World first: the segment ends at the wall.
        let mut wall = None;
        // Protocol 002c: and the wall's surface normal (HL spawns impacts along `Hit.Normal`).
        let mut wall_normal = None;
        if let Ok(d) = Dir3::new(seg)
            && let Some(hit) = spatial.cast_ray(a, d, seg.length(), true, &world_filter)
        {
            b = a + seg.normalize() * hit.distance;
            wall = Some(b);
            wall_normal = impact_normals_enabled().then_some(hit.normal);
        }
        let faction = factions.iter().find(|(id, _)| id.0 == p.caster).map(|(_, f)| *f);
        // Players / enemies, where they were `rewind` ticks ago.
        let caster_row = targets.iter().find(|t| t.1.0 == p.caster);
        let caster_name = caster_row.map(|t| t.0.0.clone()).unwrap_or_default();
        let off_mul = caster_row.map(|t| t.10.copied().unwrap_or_default().offence_for(p.spell, t.6.buff_offence_until > tick)).unwrap_or(1.0);
        let caster_imperio = caster_row.and_then(|t| t.6.imperio_master(tick));
        // PvP consent: a player caster's state, and whether this is a Contested dungeon.
        let caster_pvp = caster_row.filter(|t| t.13).map(|t| *t.6);
        let contested = matches!(caster_world, shared::net::PlayerWorld::Dungeon(_)) || on_contested_ground.contains(&p.caster);
        // (sweep fraction, victim, the rewound body and its capsule: protocol 002c's body normal)
        let mut best: Option<(f32, u64, Vec3, f32, f32)> = None;
        let mut evaded: Vec<(u64, Vec3)> = vec![];
        for (_, tid, pos, _, hist, _, st, _, hb, _, _, _, _, tplayer) in &targets {
            if tid.0 == p.caster || st.knocked_out(tick) || friendly(faction, p.caster, caster_imperio, tid.0, tplayer, st.imperio_master(tick), &factions) || !same_world(tid.0) || pvp_spared(caster_pvp.as_ref(), tplayer, st, contested || crate::conduct::dark_id(tid.0)) {
                continue;
            }
            let body = hist.at(tick.saturating_sub(p.rewind)).unwrap_or(pos.0);
            let hb = hb.copied().unwrap_or_default();
            let Some(s) = sweep_hits_body(a, b, radius, body, hb.radius, hb.height) else { continue };
            if st.invulnerable(tick) {
                // HL's perfect dodge: it went through the roll's i-frames.
                evaded.push((tid.0, body));
                continue;
            }
            if best.is_none_or(|(bs, ..)| s < bs) {
                best = Some((s, tid.0, body, hb.radius, hb.height));
            }
        }
        for (tid, body) in evaded {
            if dodged.insert((e, tid)) {
                stats.perfect_dodges += 1;
                info!("combat: perfect dodge through {}'s {}", caster_name, def.name);
                let fx = SpellFx { kind: FxKind::PerfectDodge, spell: p.spell, caster: p.caster, cast_id: p.cast_id, target: Some(tid), pos: body, dir: fdir, tick, amount: 0.0, normal: SpellFx::NO_NORMAL };
                let _ = sender.send::<SpellFx, CombatChannel>(&fx, &server, &crate::dungeon_world::fx_scope(&fx));
            }
        }
        let ids = |fx: SpellFx| SpellFx { caster: p.caster, cast_id: p.cast_id, ..fx };
        // Spell gameplay: a friendly NPC (the school population, Overland only) in the way stops the
        // bolt and flinches (HL `Hu_Rct_SpellFlinch_Stand_*`): no damage, no crowd control.
        if NPC_SPELL_REACTIONS.get()
            && caster_world == shared::net::PlayerWorld::Overland
            && let Some((s_n, npc)) = npcs.iter().filter_map(|(np, n)| sweep_hits_character(a, b, radius, np.0).map(|s| (s, n))).min_by(|x, y| x.0.total_cmp(&y.0))
            && best.is_none_or(|(bs, ..)| s_n < bs)
        {
            let at = a + (b - a) * s_n;
            stats.misses += 1;
            info!("combat: {caster_name}'s {} hits {} (a student / staff member: a flinch, no harm)", def.name, npc.character);
            let fx = SpellFx { kind: FxKind::Hit, spell: p.spell, caster: 0, cast_id: 0, target: Some(npc_fx_id(&npc.character)), pos: at, dir: fdir, tick, amount: 0.0, normal: SpellFx::NO_NORMAL };
            let _ = sender.send::<SpellFx, CombatChannel>(&ids(fx), &server, &crate::dungeon_world::fx_target(p.caster));
            commands.entity(e).despawn();
            continue;
        }
        if let Some((s, tid, body, body_r, body_h)) = best {
            let at = a + (b - a) * s;
            let normal = if impact_normals_enabled() { body_hit_normal(at, fdir, body, body_r, body_h) } else { None };
            let (caster_e, caster_player, caster_pos) = attacker_of(&targets, p.caster);
            let mut proposed = false;
            if let Some((name, _, tpos, rot, _, tvit, mut st, _, _, _, gp, tpv, te, tplayer)) = targets.iter_mut().find(|t| t.1.0 == tid) {
                let blocked = blocks(&st, rot, fdir, def, p.flags);
                // HL's perfect Protego: the shield went up just before the hit (window widened by
                // the defender's view delay). No mana cost, the bolt flies back at its caster.
                // Players only (HL's perfect Protego is the player's; an enemy's shield just blocks, and a
                // coloured one must still break to its colour however fresh it is).
                let perfect = blocked && !def.breaks_protego && (tplayer || enemy_perfect_block()) && tpv.is_some_and(|pv| tick.saturating_sub(pv.protego_since) <= pv.perfect_window());
                if perfect {
                    st.counter_until = tick + ticks(COUNTER_WINDOW_SECS.get());
                    stats.perfect_blocks += 1;
                    info!("combat: {} perfectly blocks {}'s {} and sends it back", name.0, caster_name, def.name);
                    let _ = sender.send::<SpellFx, CombatChannel>(&ids(SpellFx { kind: FxKind::PerfectBlock, spell: p.spell, caster: 0, cast_id: 0, target: Some(tid), pos: at, dir: fdir, tick, amount: 0.0, normal: SpellFx::NO_NORMAL }.with_normal(normal)), &server, &crate::dungeon_world::fx_target(p.caster));
                    if let Some(cp) = caster_pos {
                        let dir = (cp + Vec3::Y * 0.35 - at).normalize_or(-fdir);
                        *reflect_ids = reflect_ids.wrapping_add(1);
                        // HL `PerfectBounceBackPercent`: it goes back at (and homes on) its caster.
                        let back = Projectile { spell: p.spell, caster: tid, cast_id: 0x8000_0000 | (*reflect_ids & 0x7fff_ffff), origin: at + dir * 0.6, dir, spawn_tick: tick, rewind: 0, flags: p.flags | Projectile::REFLECTED, target: p.caster };
                        let mut ent = commands.spawn((Name::new(format!("{} reflected by {}", def.name, name.0)), back, Replicate::to_clients(NetworkTarget::All)));
                        if let Some(path) = BoltPath::for_projectile(&back) {
                            ent.insert(path);
                        }
                    }
                } else {
                    let def_mul = gp.copied().unwrap_or_default().defence_mul(st.buff_defence_until > tick);
                    let n = hit_numbers(p.spell, p.flags, tick, blocked, off_mul, def_mul, &st, &VictimInfo { own_damage: own, ..victim_info(&kinds, te, tvit.hp, p.caster) });
                    proposed = true;
                    hits_out.0.push(PendingHit {
                        victim: te,
                        victim_id: tid,
                        victim_is_player: tplayer,
                        victim_pos: tpos.0,
                        attacker: caster_e,
                        attacker_id: Some(p.caster),
                        attacker_is_player: caster_player,
                        attacker_pos: caster_pos,
                        cause: n.cause(p.flags),
                        spell: Some(p.spell),
                        base: own.unwrap_or(def.damage),
                        amount: n.damage,
                        effect: n.effect(),
                        blocked,
                        cancelled: false,
                        proposed: n.damage,
                        proposed_effect: n.effect(),
                        kind: HitKind::Bolt { flags: p.flags, origin: p.origin, dir: fdir, at, cast_id: p.cast_id, caster_name: caster_name.clone(), off_mul, normal, own },
                    });
                }
            }
            if !proposed {
                // A perfect block still counts as a hit dealt (the pre-split rule); a proposed
                // bolt hit gains in `apply_hits`.
                gain_ancient(&mut targets, p.caster, ANCIENT_GAIN_DEALT);
            }
            if let Effect::Explode { radius } = def.effect {
                propose_blast(&caster_name, p, own, at, radius, tick, Some(tid), faction, &targets, &factions, &same_world, contested, &mut hits_out);
            }
            commands.entity(e).despawn();
            continue;
        }
        if let Some(w) = wall {
            stats.misses += 1;
            let fx = SpellFx { kind: FxKind::Impact, spell: p.spell, caster: 0, cast_id: 0, target: None, pos: w, dir: fdir, tick, amount: 0.0, normal: SpellFx::NO_NORMAL }.with_normal(wall_normal);
            let _ = sender.send::<SpellFx, CombatChannel>(&ids(fx), &server, &crate::dungeon_world::fx_target(p.caster));
            world_hits.write(WorldSpellHit { spell: p.spell, pos: w, caster: p.caster, dir: fdir });
            if let Effect::Explode { radius } = def.effect {
                propose_blast(&caster_name, p, own, w, radius, tick, None, faction, &targets, &factions, &same_world, contested, &mut hits_out);
            }
            commands.entity(e).despawn();
            continue;
        }
        if p.expired(tick) {
            stats.misses += 1;
            let fx = SpellFx { kind: FxKind::Fizzle, spell: p.spell, caster: 0, cast_id: 0, target: None, pos: b, dir: fdir, tick, amount: 0.0, normal: SpellFx::NO_NORMAL };
            let _ = sender.send::<SpellFx, CombatChannel>(&ids(fx), &server, &crate::dungeon_world::fx_target(p.caster));
            commands.entity(e).despawn();
        }
    }
}

/// `OPENHL_ENEMY_PERFECT_BLOCK=1`: enemies' freshly raised shields perfect-block (reflect) bolts as a
/// player's do (before 2026-10-30; a new coloured shield then reflected even the spell of its colour).
fn enemy_perfect_block() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_ENEMY_PERFECT_BLOCK").is_ok_and(|v| v.trim() == "1"))
}

/// G03: should this bolt fizzle on its first step out of the wand? Only a player cast has a
/// wind-up (enemy AI and reflected bolts fire at once), and a caster who could cast when the press
/// was accepted but can't now was stunned / disarmed / KO'd during it.
fn interrupted(p: &Projectile, tick: u32, caster: Option<&CombatState>) -> bool {
    tick == p.spawn_tick + 1 && p.flags & Projectile::REFLECTED == 0 && caster.is_some_and(|st| !st.can_cast(tick))
}

/// Confringo: everyone near the blast (except the one already hit) takes 50–100 % damage.
/// Proposed here, applied by [`apply_hits`].
fn propose_blast(
    caster_name: &str,
    p: &Projectile,
    own: Option<f32>,
    at: Vec3,
    radius: f32,
    tick: u32,
    skip: Option<u64>,
    faction: Option<Faction>,
    targets: &Targets,
    factions: &Query<(&PlayerId, &Faction)>,
    same_world: &dyn Fn(u64) -> bool,
    contested: bool,
    out: &mut PendingHits,
) {
    let def = p.spell.def();
    let off_mul = targets.iter().find(|t| t.1.0 == p.caster).map(|t| t.10.copied().unwrap_or_default().offence_for(p.spell, t.6.buff_offence_until > tick)).unwrap_or(1.0);
    let (caster_e, caster_player, caster_pos) = attacker_of(targets, p.caster);
    let caster_pvp = targets.iter().find(|t| t.1.0 == p.caster && t.13).map(|t| *t.6);
    for (_, tid, pos, _, _, _, st, _, _, _, gp, _, te, tplayer) in targets.iter() {
        // Never the caster (HL: your own Confringo doesn't hurt you), nor its own side.
        let caster_imperio = targets.iter().find(|t| t.1.0 == p.caster).and_then(|t| t.6.imperio_master(tick));
        if Some(tid.0) == skip || tid.0 == p.caster || st.invulnerable(tick) || st.knocked_out(tick) || friendly(faction, p.caster, caster_imperio, tid.0, tplayer, st.imperio_master(tick), factions) || !same_world(tid.0) || pvp_spared(caster_pvp.as_ref(), tplayer, st, contested || crate::conduct::dark_id(tid.0)) {
            continue;
        }
        let d = (pos.0 - at).length();
        if d > radius {
            continue;
        }
        let def_mul = gp.copied().unwrap_or_default().defence_mul(st.buff_defence_until > tick);
        let dmg = own.unwrap_or(def.damage) * (1.0 - 0.5 * d / radius) * off_mul * def_mul;
        out.0.push(PendingHit {
            victim: te,
            victim_id: tid.0,
            victim_is_player: tplayer,
            victim_pos: pos.0,
            attacker: caster_e,
            attacker_id: Some(p.caster),
            attacker_is_player: caster_player,
            attacker_pos: caster_pos,
            cause: HitCause::Explosion,
            spell: Some(p.spell),
            base: own.unwrap_or(def.damage),
            amount: dmg,
            effect: None,
            blocked: false,
            cancelled: false,
            proposed: dmg,
            proposed_effect: None,
            kind: HitKind::Blast { dir: p.dir, cast_id: p.cast_id, caster_name: caster_name.to_owned() },
        });
    }
}

/// M4b: creatures' melee strikes (queued by the enemy AI at each attack's hit frame), proposed.
/// Dodge i-frames evade it here; [`apply_hits`] does the frontal Protego (costing mana) unless
/// the attack is unblockable (HL `EnemyAttackData.UnblockableByPlayer`), otherwise damage, a
/// shove and, at 0 hp, the usual knock-out.
fn propose_melee(
    timeline: Res<LocalTimeline>,
    mut melee: ResMut<MeleeHits>,
    mut stats: ResMut<CombatStats>,
    mut out: ResMut<PendingHits>,
    attackers: Query<(&PlayerName, &PlayerId, &Position, Has<ServerPlayer>)>,
    targets: Query<(&PlayerName, &PlayerId, &Position, &Rotation, &CombatState, Option<&GearPower>, Has<ServerPlayer>)>,
    privs: Query<&CombatPriv>,
    mut deferred: Local<Vec<(u32, MeleeHit)>>,
) {
    if melee.0.is_empty() && deferred.is_empty() {
        return;
    }
    let tick = timeline.tick().0;
    // Latency fairness (`combat.melee_view_delay`): a strike on a player waits that player's view
    // delay, so it is judged when the swing they see lands (their dodge / Protego, pressed on their
    // predicted timeline, reaches the server by then).
    let mut now: Vec<(MeleeHit, bool)> = vec![];
    for m in std::mem::take(&mut melee.0) {
        let delay = if MELEE_VIEW_DELAY.get() && targets.get(m.target).is_ok_and(|t| t.6) { privs.get(m.target).map_or(0, melee_delay) } else { 0 };
        if delay > 0 {
            deferred.push((tick + delay, m));
        } else {
            now.push((m, false));
        }
    }
    let mut i = 0;
    while i < deferred.len() {
        if deferred[i].0 <= tick {
            now.push((deferred.swap_remove(i).1, true));
        } else {
            i += 1;
        }
    }
    for (m, was_deferred) in now {
        let Ok((aname, aid, apos, aplayer)) = attackers.get(m.attacker) else { continue };
        let Ok((tname, tid, tpos, rot, st, gp, tplayer)) = targets.get(m.target) else { continue };
        if st.knocked_out(tick) {
            continue;
        }
        if st.invulnerable(tick) {
            info!("combat: {} dodges {}'s attack", tname.0, aname.0);
            stats.misses += 1;
            continue;
        }
        // HL creatures have no gear/potion state of their own: only the target's (a player's)
        // defence applies here, same as everywhere else (roadmap item 7).
        let damage = m.damage * gp.copied().unwrap_or_default().defence_mul(st.buff_defence_until > tick);
        let dir = (tpos.0 - m.origin.unwrap_or(apos.0)).with_y(0.0).normalize_or(Vec3::NEG_Z);
        let blocked = melee_blocked(st, rot, dir, m.unblockable);
        let amount = if blocked { 0.0 } else { damage };
        out.0.push(PendingHit {
            victim: m.target,
            victim_id: tid.0,
            victim_is_player: tplayer,
            victim_pos: tpos.0,
            attacker: Some(m.attacker),
            attacker_id: Some(aid.0),
            attacker_is_player: aplayer,
            attacker_pos: Some(apos.0),
            cause: HitCause::Melee,
            spell: None,
            base: m.damage,
            amount,
            effect: None,
            blocked,
            cancelled: false,
            proposed: amount,
            proposed_effect: None,
            kind: HitKind::Melee { dir, raw: m.damage, unblockable: m.unblockable, shove: m.shove, attacker_name: aname.0.clone(), deferred: was_deferred },
        });
    }
}

/// How long a melee strike on this player waits (`combat.melee_view_delay`): its view delay (7 ticks
/// before its first cast tells us), capped at `combat.max_rewind_secs`.
fn melee_delay(pv: &CombatPriv) -> u32 {
    let lag = if pv.view_delay == 0 { 7 } else { pv.view_delay };
    lag.min(ticks(MAX_REWIND_SECS.get()))
}

/// A frontal Protego stops a blockable melee strike coming along `dir`.
fn melee_blocked(st: &CombatState, rot: &Rotation, dir: Vec3, unblockable: bool) -> bool {
    let facing = rot.0 * Vec3::NEG_Z;
    st.protego && !unblockable && facing.dot(-dir) >= PROTEGO_HALF_ANGLE_DEG.get().to_radians().cos()
}

/// Bodies a hit applies to (players and creatures).
type Victims<'w, 's> = Query<
    'w,
    's,
    (
        &'static PlayerName,
        &'static Position,
        &'static Rotation,
        &'static mut Vitals,
        &'static mut CombatState,
        &'static mut LinearVelocity,
        Option<&'static mut LastAttacker>,
        Option<&'static GearPower>,
        Option<&'static mut ShieldDeflects>,
    ),
>;

/// Applies the gated [`PendingHits`] in proposal order (plugins.md §17.2), re-evaluating live
/// state: a target knocked out by an earlier hit is dropped, block / shield / combo are judged
/// now, and the gate's amount or effect is used only when the gate changed it.
fn apply_hits(
    timeline: Res<LocalTimeline>,
    mut pending: ResMut<PendingHits>,
    mut sender: ServerMultiMessageSender,
    server: Single<&Server>,
    mut stats: ResMut<CombatStats>,
    mut credit: ResMut<KoCredit>,
    mut victims: Victims,
    // Spell gameplay: victims' kinds (HL per-victim durations) and who keeps a curse / fire going.
    // Polish pass: formal duellists' health floors.
    (kinds, mut privs, floors): (BodyKinds, Query<&mut CombatPriv>, Query<&HpFloor>),
) {
    if pending.0.is_empty() {
        return;
    }
    let tick = timeline.tick().0;
    // (caster, cast id, kind) that already got this tick's meter gain: once per bolt, cone and
    // blast, as before the split.
    let mut gained: Vec<(u64, u32, u8)> = vec![];
    // Perfect melee parries: (attacker, stagger ticks), applied after the loop.
    let mut staggers: Vec<(Entity, u32)> = vec![];
    for hit in std::mem::take(&mut pending.0) {
        let attacker = hit.attacker_id.unwrap_or(0);
        if hit.cancelled {
            debug!("combat: a {:?} hit on {} was cancelled by the hit gate", hit.cause, hit.victim_id);
            // The bolt is spent on the body: a puff where it struck.
            if let (HitKind::Bolt { at, dir, cast_id, normal, .. }, Some(spell)) = (&hit.kind, hit.spell) {
                let fx = SpellFx { kind: FxKind::Impact, spell, caster: attacker, cast_id: *cast_id, target: None, pos: *at, dir: *dir, tick, amount: 0.0, normal: SpellFx::NO_NORMAL }.with_normal(*normal);
                let _ = sender.send::<SpellFx, CombatChannel>(&fx, &server, &crate::dungeon_world::fx_target(attacker));
            }
            continue;
        }
        let gated = hit.gated_amount();
        let gated_effect = hit.gated_effect();
        let Ok((tname, tpos, rot, mut vit, mut st, mut vel, la, gp, deflect)) = victims.get_mut(hit.victim) else { continue };
        if st.knocked_out(tick) {
            continue;
        }
        let tname = tname.0.clone();
        let (hp_before, ko_before) = (vit.hp, st.ko_until);
        let def_mul = gp.copied().unwrap_or_default().defence_mul(st.buff_defence_until > tick);
        let mut gain: Option<(u8, u32)> = None;
        match &hit.kind {
            HitKind::Bolt { origin, dir, at, cast_id, caster_name, off_mul, .. } | HitKind::Cone { origin, dir, body: at, cast_id, caster_name, off_mul } => {
                let (flags, bolt, normal, own) = match &hit.kind {
                    HitKind::Bolt { flags, normal, own, .. } => (*flags, true, *normal, *own),
                    _ => (0, false, None, None),
                };
                let Some(spell) = hit.spell else { continue };
                let def = spell.def();
                if let Some(mut la) = la {
                    la.0 = attacker;
                }
                let blocked = blocks(&st, rot, *dir, def, flags);
                let vi = VictimInfo { own_damage: own, ..victim_info(&kinds, hit.victim, vit.hp, attacker) };
                let (curse_before, burn_before) = (st.curse_until, st.burn_until);
                let (fx, combo) = resolve_gated(caster_name, &tname, spell, flags, tick, blocked, *origin, *dir, tpos.0, *off_mul, def_mul, gated, gated_effect, &vi, &mut vit, &mut st, &mut vel);
                // A new curse / fire is kept going in the caster's name (`combat_tick`'s damage over time).
                if (st.curse_until > curse_before || st.burn_until > burn_before)
                    && let Ok(mut pv) = privs.get_mut(hit.victim)
                {
                    pv.dot_from = (hit.attacker, attacker);
                    if let Effect::Curse { dps, .. } = spell.def().effect {
                        pv.curse_dps = dps;
                    }
                }
                stats.count(&fx, &st, tick);
                let fx = SpellFx { caster: attacker, cast_id: *cast_id, target: Some(hit.victim_id), pos: *at, ..fx }.with_normal(normal);
                let scope = if bolt { crate::dungeon_world::fx_target(attacker) } else { crate::dungeon_world::fx_scope(&fx) };
                let _ = sender.send::<SpellFx, CombatChannel>(&fx, &server, &scope);
                // (Pre-split FX order kept: cones send the combo before the shield, bolts after.)
                if !bolt && let Some((_, bonus)) = combo {
                    stats.combos += 1;
                    let _ = sender.send::<SpellFx, CombatChannel>(&SpellFx { kind: FxKind::Combo, amount: bonus, ..fx }, &server, &scope);
                }
                let gave = shield_gives(&fx, &mut st, deflect.map(|d| d.into_inner()));
                if gave {
                    info!("combat: {tname}'s {} shield gives after its deflect limit", shield_name(st.shield));
                }
                if (blocked && fx.kind == FxKind::Hit) || gave {
                    let _ = sender.send::<SpellFx, CombatChannel>(&SpellFx { kind: FxKind::ShieldBroken, amount: 0.0, ..fx }, &server, &scope);
                }
                if bolt && let Some((_, bonus)) = combo {
                    stats.combos += 1;
                    let _ = sender.send::<SpellFx, CombatChannel>(&SpellFx { kind: FxKind::Combo, amount: bonus, ..fx }, &server, &scope);
                }
                gain = Some((if bolt { 0 } else { 1 }, *cast_id));
            }
            HitKind::Blast { dir, cast_id, caster_name } => {
                let Some(spell) = hit.spell else { continue };
                let dmg = gated.unwrap_or(hit.proposed);
                if let Some(mut la) = la {
                    la.0 = attacker;
                }
                vit.hp = (vit.hp - dmg).max(0.0);
                vit.ancient = (vit.ancient + ANCIENT_GAIN_TAKEN).min(ANCIENT_MAX);
                st.last_hit = tick;
                info!("combat: {caster_name}'s {} blast catches {tname} for {dmg:.0} (hp {:.0})", spell.def().name, vit.hp);
                if vit.hp <= 0.0 {
                    st.ko_until = tick + ticks(KO_SECS.get());
                    st.protego = false;
                    info!("combat: {tname} is knocked out by {caster_name}");
                }
                let fx = SpellFx { kind: FxKind::Hit, spell, caster: attacker, cast_id: *cast_id, target: Some(hit.victim_id), pos: tpos.0, dir: *dir, tick, amount: dmg, normal: SpellFx::NO_NORMAL };
                let _ = sender.send::<SpellFx, CombatChannel>(&fx, &server, &crate::dungeon_world::fx_scope(&fx));
                gain = Some((2, *cast_id));
            }
            HitKind::Takedown { dir, cast_id, caster_name } => {
                if let Some(mut la) = la {
                    la.0 = attacker;
                }
                let dmg = gated.unwrap_or(TAKEDOWN_DAMAGE).min(vit.hp);
                vit.hp -= dmg;
                st.last_hit = tick;
                if let Effect::Stun { secs } = gated_effect.unwrap_or(Spell::Petrificus.def().effect) {
                    // HL's per-victim Petrificus hold (a troll that survives is bound 5 s).
                    let secs = if gated_effect.is_some() { secs } else { cc_secs(Spell::Petrificus, victim_info(&kinds, hit.victim, vit.hp, attacker).class, secs) };
                    st.stun_until = st.stun_until.max(tick + ticks(secs));
                    // Spell gameplay: the bind shows (HL `ABL_HitPetrificus`).
                    let until = st.stun_until;
                    react(&mut st, Spell::Petrificus, tick, until);
                }
                if vit.hp <= 0.0 {
                    st.ko_until = tick + ticks(KO_SECS.get());
                    st.protego = false;
                }
                stats.takedowns += 1;
                stats.hits += 1;
                info!("combat: {caster_name} takes down {tname} from stealth for {dmg:.0} (hp {:.0})", vit.hp);
                let fx = SpellFx { kind: FxKind::Takedown, spell: Spell::Petrificus, caster: attacker, cast_id: *cast_id, target: Some(hit.victim_id), pos: tpos.0, dir: *dir, tick, amount: dmg, normal: SpellFx::NO_NORMAL };
                let _ = sender.send::<SpellFx, CombatChannel>(&fx, &server, &crate::dungeon_world::fx_scope(&fx));
                let _ = sender.send::<SpellFx, CombatChannel>(&SpellFx { kind: FxKind::Hit, ..fx }, &server, &crate::dungeon_world::fx_scope(&fx));
            }
            HitKind::Melee { dir, raw, unblockable, shove, attacker_name, deferred } => {
                // Spell gameplay: a strike on a body Accio just pulled in is HL's close-range
                // follow-up (a combo: x`combat.combo_damage_mul`, the pull spent).
                let follow_up = ACCIO_FOLLOWUP_SECS.get() > 0.0 && st.accio_follow_up(tick) && !melee_blocked(&st, rot, *dir, *unblockable);
                let damage = gated.unwrap_or(raw * def_mul * if follow_up { COMBO_DAMAGE_MUL.get() } else { 1.0 });
                if follow_up {
                    st.react_spell = 0;
                    st.react_until = st.react_until.min(tick);
                    stats.combos += 1;
                    info!("combat: {attacker_name}'s strike on {tname} is a combo (Accio → close-range follow-up)");
                    let fx = SpellFx { kind: FxKind::Combo, spell: Spell::Accio, caster: attacker, cast_id: 0, target: Some(hit.victim_id), pos: tpos.0, dir: *dir, tick, amount: damage - raw * def_mul, normal: SpellFx::NO_NORMAL };
                    let _ = sender.send::<SpellFx, CombatChannel>(&fx, &server, &crate::dungeon_world::fx_scope(&fx));
                }
                let base = SpellFx { kind: FxKind::Melee, spell: Spell::BasicCast, caster: attacker, cast_id: 0, target: Some(hit.victim_id), pos: tpos.0, dir: *dir, tick, amount: 0.0, normal: SpellFx::NO_NORMAL };
                if melee_blocked(&st, rot, *dir, *unblockable) {
                    if MANA_COSTS.get() {
                        vit.mana = (vit.mana - raw * def_mul * 0.5).max(0.0);
                    }
                    stats.blocks += 1;
                    // HL's Protego retaliation: a blocked strike opens the Stupefy counter, and a
                    // perfectly timed one (`PerfectTime`) staggers the attacker.
                    let parry = MELEE_PARRY_STAGGER_SECS.get();
                    let perfect = parry > 0.0
                        && privs.get(hit.victim).is_ok_and(|pv| {
                            let window = if *deferred { ticks(PROTEGO_PERFECT_SECS.get()) } else { pv.perfect_window() };
                            tick.saturating_sub(pv.protego_since) <= window
                        });
                    if parry > 0.0 {
                        st.counter_until = tick + ticks(COUNTER_WINDOW_SECS.get());
                    }
                    if perfect {
                        stats.perfect_blocks += 1;
                        info!("combat: {tname}'s Protego parries {attacker_name}'s attack (perfect): {attacker_name} staggers");
                        if let Some(a) = hit.attacker {
                            staggers.push((a, ticks(parry)));
                        }
                        let _ = sender.send::<SpellFx, CombatChannel>(&SpellFx { kind: FxKind::PerfectBlock, ..base }, &server, &crate::dungeon_world::fx_scope(&base));
                    } else {
                        info!("combat: {tname}'s Protego blocks {attacker_name}'s attack");
                        let _ = sender.send::<SpellFx, CombatChannel>(&SpellFx { kind: FxKind::Blocked, ..base }, &server, &crate::dungeon_world::fx_scope(&base));
                    }
                    continue;
                }
                vit.hp = (vit.hp - damage).max(0.0);
                vit.ancient = (vit.ancient + ANCIENT_GAIN_TAKEN).min(ANCIENT_MAX);
                st.last_hit = tick;
                if let Some(mut la) = la {
                    la.0 = attacker;
                }
                if *shove > 0.0 {
                    vel.0 = *dir * *shove + Vec3::Y * (*shove * 0.3);
                    st.knock_until = tick + ticks(0.4);
                    st.stun_until = st.stun_until.max(tick + ticks(0.4));
                }
                stats.hits += 1;
                info!("combat: {attacker_name}'s attack hits {tname} for {:.0} (hp {:.0})", damage, vit.hp);
                if vit.hp <= 0.0 {
                    st.ko_until = tick + ticks(KO_SECS.get());
                    st.protego = false;
                    stats.kos += 1;
                    info!("combat: {tname} is knocked out by {attacker_name}");
                }
                let _ = sender.send::<SpellFx, CombatChannel>(&SpellFx { amount: damage, ..base }, &server, &crate::dungeon_world::fx_scope(&base));
            }
            HitKind::World { strike, .. } => {
                let dmg = apply_world_hit(&hit, tick, &mut vit, &mut st);
                if let Some((spell, dir)) = strike {
                    if let Some(mut la) = la {
                        la.0 = attacker;
                    }
                    let fx = SpellFx { kind: FxKind::Hit, spell: *spell, caster: attacker, cast_id: 0, target: Some(hit.victim_id), pos: tpos.0, dir: *dir, tick, amount: dmg, normal: SpellFx::NO_NORMAL };
                    let _ = sender.send::<SpellFx, CombatChannel>(&fx, &server, &NetworkTarget::All);
                }
                info!("combat: {} catches {tname} for {dmg:.0} (hp {:.0}){}", hit_what(&hit), vit.hp, if st.ko_until > tick { ", knocked out" } else { "" });
            }
        }
        if hold_floor(floors.get(hit.victim).ok(), hp_before, ko_before, &mut vit, &mut st) {
            debug!("combat: {tname} held at the duel's yield line");
        }
        if st.ko_until > tick && vit.hp <= 0.0 {
            credit.0.insert(hit.victim, (hit.attacker, hit.attacker_id));
        }
        // PvP consent: both sides of a landed PvP hit are "in a fight" (closing duelling waits).
        if hit.victim_is_player && hit.attacker_is_player {
            for e in [Some(hit.victim), hit.attacker].into_iter().flatten() {
                if let Ok(mut pv) = privs.get_mut(e) {
                    pv.last_pvp = tick;
                }
            }
        }
        if let (Some((tag, cast_id)), Some(a)) = (gain, hit.attacker)
            && !gained.contains(&(attacker, cast_id, tag))
        {
            gained.push((attacker, cast_id, tag));
            if let Ok((_, _, _, mut avit, ..)) = victims.get_mut(a) {
                avit.ancient = (avit.ancient + ANCIENT_GAIN_DEALT).min(ANCIENT_MAX);
            }
        }
    }
    for (a, t) in staggers {
        if let Ok((_, _, _, _, mut st, mut vel, ..)) = victims.get_mut(a) {
            st.stun_until = st.stun_until.max(tick + t);
            vel.0 = Vec3::new(0.0, vel.y.min(0.0), 0.0);
        }
    }
}

/// Tests that depend on `combat.pvp_consent` run one at a time with it set (the property is
/// process-wide); the guard keeps it until dropped.
#[cfg(test)]
pub(crate) fn consent_mode(on: bool) -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    shared::combat::tuning::register();
    crate::props_cfg::with_layers(|l| l.set_console("combat.pvp_consent", &shared::props::PropValue::Bool(on))).expect("combat.pvp_consent");
    g
}

/// In-process integration tests: the plugin's real systems with scripted bots (1 v 3 poachers,
/// a 1 v 1 duel), no network, no client.
#[cfg(test)]
#[path = "combat_sim.rs"]
mod sim;

#[cfg(test)]
mod tests {
    //! Combat feel rules on the server's hit path (docs/design/combat-feel.md).
    use super::*;

    /// rc159 (`OPENHL_HEALTH_LEDGER`): a drop is damage, a rise outside the regen step is "other" (a potion), and the
    /// line carries the cumulative counts.
    #[test]
    fn health_ledger_splits_damage_and_heals() {
        let mut l = HealthLedger { last: 100.0, ..default() };
        l.observe(72.0);
        l.observe(122.0);
        l.observe(122.0);
        assert_eq!((l.taken, l.other, l.regen, l.last), (28.0, 50.0, 0.0, 122.0));
        assert!(l.dirty);
        assert_eq!(l.line("Tia", 111.0), "healthledger: Tia hp 122.0/111 taken 28.0 regen 0.0 other 50.0 kos 0");
    }

    fn hit(spell: Spell, flags: u8, blocked: bool, st: &mut CombatState) -> (SpellFx, Option<(&'static str, f32)>, Vitals) {
        let mut vit = Vitals::default();
        let mut vel = LinearVelocity::default();
        let (fx, combo) = resolve_hit("a", "b", spell, flags, 1000, blocked, Vec3::ZERO, Vec3::NEG_Z, Vec3::new(0.0, 1.0, -5.0), 1.0, 1.0, &mut vit, st, &mut vel);
        (fx, combo, vit)
    }

    /// G02: HL's `ProtegoConsecutiveDeflectLimit` — a purple shield takes N bounces in a row,
    /// then gives (protego off, no damage, no stagger); a landed hit restarts the count.
    /// Polish pass: a duellist's floor holds a combo past the gate (and its knock-out) at the yield
    /// line, never heals, and without a floor nothing changes.
    #[test]
    fn hp_floor_holds_a_duellist_at_the_yield_line() {
        let floor = HpFloor(15.0);
        let (mut vit, mut st) = (Vitals { hp: 0.0, ..Vitals::default() }, CombatState { ko_until: 9_999, ..CombatState::default() });
        assert!(hold_floor(Some(&floor), 40.0, 0, &mut vit, &mut st));
        assert_eq!((vit.hp, st.ko_until), (15.0, 0), "held at 15, the knock-out undone");
        // Already below the line (a hit before the duel): kept where it was, not healed.
        let mut vit = Vitals { hp: 2.0, ..Vitals::default() };
        assert!(hold_floor(Some(&floor), 10.0, 0, &mut vit, &mut st));
        assert_eq!(vit.hp, 10.0);
        // Above the line, or no floor: untouched.
        let mut vit = Vitals { hp: 30.0, ..Vitals::default() };
        assert!(!hold_floor(Some(&floor), 40.0, 0, &mut vit, &mut st));
        let (mut vit, mut st) = (Vitals { hp: 0.0, ..Vitals::default() }, CombatState { ko_until: 9_999, ..CombatState::default() });
        assert!(!hold_floor(None, 40.0, 0, &mut vit, &mut st));
        assert_eq!((vit.hp, st.ko_until), (0.0, 9_999));
    }

    #[test]
    fn coloured_shield_gives_after_its_deflect_limit() {
        let mut st = CombatState { shield: shared::combat::SHIELD_B, protego: true, ..default() };
        let mut d = ShieldDeflects { limit: 3, count: 0 };
        for k in 1..=2 {
            let (fx, _, vit) = hit(Spell::Stupefy, 0, true, &mut st);
            assert_eq!(fx.kind, FxKind::Blocked);
            assert!(!shield_gives(&fx, &mut st, Some(&mut d)), "bounce {k} holds");
            assert!(st.protego && vit.hp == Vitals::default().hp);
        }
        // A landed hit (here: a body with the shield down) restarts the run.
        let landed = SpellFx { kind: FxKind::Hit, ..hit(Spell::Stupefy, 0, false, &mut CombatState { shield: shared::combat::SHIELD_B, ..default() }).0 };
        assert!(!shield_gives(&landed, &mut st, Some(&mut d)));
        assert_eq!(d.count, 0);
        for _ in 0..2 {
            let (fx, ..) = hit(Spell::Stupefy, 0, true, &mut st);
            assert!(!shield_gives(&fx, &mut st, Some(&mut d)));
        }
        let stun_before = st.stun_until;
        let (fx, ..) = hit(Spell::Stupefy, 0, true, &mut st);
        assert!(shield_gives(&fx, &mut st, Some(&mut d)), "the third bounce in a row gives");
        assert!(!st.protego);
        assert_eq!(st.stun_until, stun_before, "no stagger");
        // Bodies without a coloured shield (players) never count.
        let mut plain = CombatState { protego: true, ..default() };
        let (fx, ..) = hit(Spell::BasicCast, 0, true, &mut plain);
        assert!(!shield_gives(&fx, &mut plain, Some(&mut ShieldDeflects { limit: 1, count: 0 })));
        assert!(!shield_gives(&fx, &mut st, None));
    }

    /// Protocol 0031: the shield-change stamp initialises (B0001).
    #[test]
    fn stamp_protego_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(stamp_protego);
        s.initialize(&mut w);
    }

    /// rc73: the infirmary probe (now reading `WorldCollision`) initialises.
    #[test]
    fn find_respawn_ground_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(find_respawn_ground);
        s.initialize(&mut w);
    }

    /// A world whose one region covers the infirmary point and is never loaded (no streaming
    /// plugin): its ground is not ready.
    fn ward_still_loading() -> WorldCollision {
        use shared::worldcol::{CollisionSettings, Region, WorldIndex};
        let b = (INFIRMARY_FEET - Vec3::splat(20.0), INFIRMARY_FEET + Vec3::splat(20.0));
        let region = Region { key: "hwi_hospitalwing_int".into(), kind: "interior".into(), always_loaded: false, bounds: Some(b), detail: Some("hwi_hospitalwing_int/detail".into()) };
        let index = WorldIndex { dir: Default::default(), regions: vec![region], player_start: None, origin_ue_cm: [0.0; 3] };
        WorldCollision::new(index, CollisionSettings { loader_threads: 1, ..Default::default() })
    }

    /// rc73: the "ground not loaded yet" rule, pure: with the wait on, a world whose ward is still
    /// loading holds the probe; no streamed world (tests) or the escape off probes at once.
    #[test]
    fn infirmary_probe_waits_for_the_ward() {
        let wc = ward_still_loading();
        assert!(!wc.ground_ready(INFIRMARY_FEET));
        assert!(!infirmary_ground_ready(true, Some(&wc)), "held while the ward loads");
        assert!(infirmary_ground_ready(false, Some(&wc)), "OPENHL_RESPAWN_GROUND_WAIT=0: probes at once (before)");
        assert!(infirmary_ground_ready(true, None), "no streamed world: probes at once");
    }

    /// rc73 regression (rc72 gate: respawns 6-14 m under the ward's floor): while only a lower
    /// floor is in (the courtyard 8.7 m down, as on rc69's arrival run), the respawn point stays the
    /// fast-travel point; once the ward is in, it lands on the ward's floor, not on the courtyard.
    #[test]
    fn respawn_point_waits_for_the_ward_floor() {
        use std::time::Duration;

        use bevy::time::TimeUpdateStrategy;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(0.25)))
            .insert_resource(RespawnPoint { feet: INFIRMARY_FEET, spots: vec![], grounded: false })
            .insert_resource(ward_still_loading())
            .add_systems(Update, find_respawn_ground);
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        let slab = |y: f32| (RigidBody::Static, Collider::cuboid(30.0, 1.0, 30.0), Transform::from_translation(INFIRMARY_FEET.with_y(y - 0.5)));
        let courtyard = INFIRMARY_FEET.y - 8.7;
        app.world_mut().spawn(slab(courtyard));
        for _ in 0..20 {
            app.update();
        }
        let rp = app.world().resource::<RespawnPoint>();
        assert!(!rp.grounded && rp.feet == INFIRMARY_FEET, "held at the fast-travel point while the ward loads: {:?}", rp.feet);
        // The ward comes in: its floor at the point, and the world reports its ground ready.
        app.world_mut().spawn(slab(INFIRMARY_FEET.y));
        app.world_mut().remove_resource::<WorldCollision>();
        for _ in 0..20 {
            app.update();
        }
        let rp = app.world().resource::<RespawnPoint>();
        assert!(rp.grounded, "grounded once the ward is in");
        assert!((rp.feet.y - INFIRMARY_FEET.y).abs() < 0.05, "on the ward floor, not the courtyard: {:?}", rp.feet);
        assert!(rp.spots.iter().all(|s| (s.y - INFIRMARY_FEET.y).abs() < 0.3), "every spot on the ward floor");
    }

    /// AU01: combat_tick (now sending the `KnockedOut` edge) initialises.
    #[test]
    fn combat_tick_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(combat_tick);
        s.initialize(&mut w);
    }

    /// B0001 / G02: the systems that now also query `ShieldDeflects` initialise.
    #[test]
    fn deflect_systems_initialise() {
        let mut w = World::new();
        let mut a = IntoSystem::into_system(receive_casts);
        a.initialize(&mut w);
        let mut b = IntoSystem::into_system(step_projectiles);
        b.initialize(&mut w);
    }

    /// Spell feel G1/G7: the homing step (its own `Projectile` / `BoltPath` / bodies queries)
    /// initialises next to the projectile step.
    #[test]
    fn steer_bolts_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(steer_bolts);
        s.initialize(&mut w);
        let mut b = IntoSystem::into_system(step_projectiles);
        b.initialize(&mut w);
    }

    /// Gameplay v7: world hits (worldfx blasts, thrown potions, `/ko`) go through the gate. Ungated
    /// they apply the pre-v7 inline numbers; cancelled ones never reach apply; a gated amount wins;
    /// `/ko` takes all hp unless the gate changed it; a creature isn't KO'd by a thrown potion.
    #[test]
    fn world_hits_are_gated_and_apply_like_before() {
        let body = |is_player| HitParty { entity: Entity::PLACEHOLDER, id: 7, is_player, pos: Vec3::ZERO };
        let mut w = WorldHits::default();
        // A thrown Mandrake: stun 3 s, 30 damage, players-only KO.
        w.push(body(true), Some(body(true)), HitCause::Explosion, 30.0, Some(Effect::Stun { secs: 3.0 }), "potion", false, true, false);
        let (mut vit, mut st) = (Vitals { hp: 100.0, ..default() }, CombatState::default());
        assert_eq!(apply_world_hit(&w.0[0], 1000, &mut vit, &mut st), 30.0);
        assert_eq!((vit.hp, st.stun_until, st.last_hit), (70.0, 1000 + ticks(3.0), 0));
        // The gate halves it and drops the stun.
        let mut h = w.0[0].clone();
        h.amount = 15.0;
        h.effect = None;
        let (mut vit, mut st) = (Vitals { hp: 100.0, ..default() }, CombatState::default());
        apply_world_hit(&h, 1000, &mut vit, &mut st);
        assert_eq!((vit.hp, st.stun_until), (85.0, 0));
        // A creature at 0 hp from a potion isn't KO'd; from a barrel blast it is.
        let mut c = w.0[0].clone();
        c.victim_is_player = false;
        let (mut vit, mut st) = (Vitals { hp: 10.0, ..default() }, CombatState::default());
        apply_world_hit(&c, 1000, &mut vit, &mut st);
        assert!(vit.hp == 0.0 && st.ko_until == 0);
        w.0.clear();
        w.push(body(false), None, HitCause::Explosion, 40.0, None, "barrel", true, false, false);
        let (mut vit, mut st) = (Vitals { hp: 10.0, ..default() }, CombatState { protego: true, ..default() });
        apply_world_hit(&w.0[0], 1000, &mut vit, &mut st);
        assert!(vit.hp == 0.0 && st.ko_until > 1000 && !st.protego && st.last_hit == 1000);
        // /ko: all hp at apply time, even if it regenerated since the proposal.
        w.0.clear();
        w.push(body(true), None, HitCause::Takedown, 50.0, None, "/ko", true, false, true);
        let (mut vit, mut st) = (Vitals { hp: 55.0, ..default() }, CombatState::default());
        assert_eq!(apply_world_hit(&w.0[0], 1000, &mut vit, &mut st), 55.0);
        assert!(st.knocked_out(1001));
        // A Thunderbrew strike on a creature: stun + damage, no regen mark, no KO, credited.
        let mut t = WorldHits::default();
        t.push_strike(body(false), None, 42, 20.0, 1.0, Spell::Stupefy, Vec3::new(0.0, 0.0, 5.0), "storm");
        let h = &t.0[0];
        assert_eq!((h.cause, h.spell, h.attacker_id, h.effect), (HitCause::Spell, Some(Spell::Stupefy), Some(42), Some(Effect::Stun { secs: 1.0 })));
        let (mut vit, mut st) = (Vitals { hp: 15.0, ..default() }, CombatState::default());
        assert_eq!(apply_world_hit(h, 1000, &mut vit, &mut st), 20.0);
        assert!(vit.hp == 0.0 && st.ko_until == 0 && st.last_hit == 0 && st.stun_until == 1000 + ticks(1.0));
        // collect moves them into PendingHits (where the gate runs).
        let mut world = World::new();
        world.insert_resource(w);
        world.init_resource::<PendingHits>();
        let mut sys = IntoSystem::into_system(collect_world_hits);
        sys.initialize(&mut world);
        sys.run((), &mut world).unwrap();
        assert_eq!(world.resource::<PendingHits>().0.len(), 1);
        assert!(world.resource::<WorldHits>().0.is_empty());
    }

    /// HitGate (plugins.md §17.2): the split systems initialise.
    #[test]
    fn hit_pipeline_systems_initialise() {
        let mut w = World::new();
        let mut a = IntoSystem::into_system(propose_melee);
        a.initialize(&mut w);
        let mut b = IntoSystem::into_system(apply_hits);
        b.initialize(&mut w);
    }

    /// HitGate identity: what a proposal shows the gate ([`hit_numbers`]) is exactly what the
    /// ungated apply does, over every spell × projectile flag × target state; and a gate that
    /// changes nothing changes nothing.
    #[test]
    fn proposal_matches_ungated_apply() {
        let held_by = |s: Spell| CombatState { control_until: 2000, control_spell: s as u8, ..default() };
        let states = [
            CombatState::default(),
            CombatState { protego: true, ..default() },
            CombatState { protego: true, shield: shared::combat::SHIELD_B, ..default() },
            CombatState { shield: shared::combat::SHIELD_A, ..default() },
            held_by(Spell::Levioso),
            held_by(Spell::Glacius),
            held_by(Spell::ArrestoMomentum),
        ];
        let mut n_cases = 0;
        for spell in Spell::ALL.iter().copied() {
            for flags in [0, Projectile::FINISHER, Projectile::REFLECTED, Projectile::FINISHER | Projectile::REFLECTED] {
                for (i, st0) in states.iter().enumerate() {
                    for blocked in [false, true] {
                        for (off, dm) in [(1.0, 1.0), (1.3, 0.8)] {
                            let n = hit_numbers(spell, flags, 1000, blocked, off, dm, st0, &VictimInfo::default());
                            let run = |amount: Option<f32>, eff: Option<Effect>| {
                                let (mut st, mut vit, mut vel) = (*st0, Vitals::default(), LinearVelocity(Vec3::new(1.0, 0.0, 2.0)));
                                let r = resolve_gated("a", "b", spell, flags, 1000, blocked, Vec3::ZERO, Vec3::NEG_Z, Vec3::new(0.0, 1.0, -5.0), off, dm, amount, eff, &VictimInfo::default(), &mut vit, &mut st, &mut vel);
                                (r.0, r.1, st, vit, vel.0)
                            };
                            let (fx, combo, st, vit, vel) = run(None, None);
                            let ctx = format!("{spell:?} flags {flags} state {i} blocked {blocked} off {off}");
                            if n.held {
                                assert_eq!(fx.kind, FxKind::Blocked, "{ctx}");
                                assert_eq!(vit.hp, Vitals::default().hp, "{ctx}");
                            } else {
                                assert_eq!(fx.amount, n.damage, "{ctx}");
                                assert!((Vitals::default().hp - vit.hp - n.damage.min(Vitals::default().hp)).abs() < 1e-3, "{ctx}");
                                assert_eq!(combo.is_some(), n.combo.is_some(), "{ctx}");
                            }
                            // The pre-split entry point is the ungated apply.
                            let (mut st2, mut vit2, mut vel2) = (*st0, Vitals::default(), LinearVelocity(Vec3::new(1.0, 0.0, 2.0)));
                            let (fx2, _) = resolve_hit("a", "b", spell, flags, 1000, blocked, Vec3::ZERO, Vec3::NEG_Z, Vec3::new(0.0, 1.0, -5.0), off, dm, &mut vit2, &mut st2, &mut vel2);
                            assert_eq!((fx2.kind, fx2.amount, st2, vit2, vel2.0), (fx.kind, fx.amount, st, vit, vel), "{ctx}");
                            // A gate that hands back the proposal's own numbers changes nothing.
                            let mut h = test_hit(n.damage, n.effect());
                            assert_eq!((h.gated_amount(), h.gated_effect()), (None, None), "{ctx}");
                            // A gate that halves the damage: that amount, the same effect.
                            if !n.held && n.damage > 0.0 {
                                h.amount = n.damage * 0.5;
                                let (fx3, _, st3, vit3, vel3) = run(h.gated_amount(), h.gated_effect());
                                assert_eq!(fx3.amount, n.damage * 0.5, "{ctx}");
                                assert!((Vitals::default().hp - vit3.hp - (n.damage * 0.5).min(Vitals::default().hp)).abs() < 1e-3, "{ctx}");
                                assert_eq!((st3.stun_until, st3.knock_until, vel3), (st.stun_until, st.knock_until, vel), "{ctx}");
                            }
                            n_cases += 1;
                        }
                    }
                }
            }
        }
        assert!(n_cases > 500, "{n_cases}");
    }

    fn test_hit(amount: f32, effect: Option<Effect>) -> PendingHit {
        PendingHit {
            victim: Entity::PLACEHOLDER,
            victim_id: 2,
            victim_is_player: true,
            victim_pos: Vec3::ZERO,
            attacker: None,
            attacker_id: Some(1),
            attacker_is_player: true,
            attacker_pos: None,
            cause: HitCause::Spell,
            spell: Some(Spell::Stupefy),
            base: amount,
            amount,
            effect,
            blocked: false,
            cancelled: false,
            proposed: amount,
            proposed_effect: effect,
            kind: HitKind::Melee { dir: Vec3::NEG_Z, raw: amount, unblockable: false, shove: 0.0, attacker_name: String::new(), deferred: false },
        }
    }

    /// The proposal's cause: reflect > finisher > combo > plain spell.
    #[test]
    fn hit_cause_from_flags_and_combo() {
        let held = CombatState { control_until: 2000, control_spell: Spell::Levioso as u8, ..default() };
        assert_eq!(hit_numbers(Spell::Depulso, 0, 1000, false, 1.0, 1.0, &held, &VictimInfo::default()).cause(0), HitCause::Combo);
        assert_eq!(hit_numbers(Spell::Depulso, 0, 1000, false, 1.0, 1.0, &CombatState::default(), &VictimInfo::default()).cause(0), HitCause::Spell);
        assert_eq!(hit_numbers(Spell::BasicCast, Projectile::FINISHER, 1000, false, 1.0, 1.0, &held, &VictimInfo::default()).cause(Projectile::FINISHER), HitCause::Finisher);
        assert_eq!(hit_numbers(Spell::Stupefy, Projectile::REFLECTED, 1000, false, 1.0, 1.0, &held, &VictimInfo::default()).cause(Projectile::REFLECTED), HitCause::Reflect);
    }

    #[test]
    fn finisher_doubles_and_reflect_caps() {
        let (fx, ..) = hit(Spell::BasicCast, Projectile::FINISHER, false, &mut CombatState::default());
        assert_eq!(fx.amount, Spell::BasicCast.def().damage * FINISHER_DAMAGE_MUL.get());
        let (fx, ..) = hit(Spell::Confringo, Projectile::REFLECTED, false, &mut CombatState::default());
        assert_eq!(fx.amount, REFLECT_MAX_DAMAGE.get());
    }

    #[test]
    fn control_then_combo() {
        let mut st = CombatState::default();
        let _ = hit(Spell::Levioso, 0, false, &mut st);
        assert!(st.lifted(1001), "Levioso holds its target");
        let (fx, combo, _) = hit(Spell::Descendo, 0, false, &mut st);
        let (name, bonus) = combo.expect("Levioso → Descendo is a combo");
        assert!(name.contains("Descendo") && bonus > 0.0 && fx.amount > Spell::Descendo.def().damage);
        assert!(st.controlled_by(1001).is_none(), "the combo spends the hold");
        // No hold, no combo.
        assert!(hit(Spell::Descendo, 0, false, &mut CombatState::default()).1.is_none());
    }

    #[test]
    fn arresto_stops_a_flying_body() {
        // G03: a Depulso'd body caught by Arresto Momentum stops and hangs for the hold.
        let mut st = CombatState::default();
        let (mut vit, mut vel) = (Vitals::default(), LinearVelocity(Vec3::new(0.0, 3.5, -11.0)));
        st.knock_until = 1040;
        let _ = resolve_hit("a", "b", Spell::ArrestoMomentum, 0, 1000, false, Vec3::ZERO, Vec3::NEG_Z, Vec3::new(0.0, 1.0, -5.0), 1.0, 1.0, &mut vit, &mut st, &mut vel);
        assert!(vel.0.length() < 1.2, "momentum arrested: {:?}", vel.0);
        assert!(!st.knocked_back(1001) && st.slowed(1001) && st.arrested(1001));
        assert!(!st.arrested(1000 + ticks(3.0) + 1), "the hold ends with the slow");
    }

    #[test]
    fn stun_in_the_wind_up_interrupts() {
        let p = Projectile { spell: Spell::Confringo, caster: 7, cast_id: 1, origin: Vec3::ZERO, dir: Vec3::NEG_Z, spawn_tick: 1020, rewind: 0, flags: 0, target: 0 };
        let stunned = CombatState { stun_until: 1100, ..default() };
        assert!(interrupted(&p, 1021, Some(&stunned)), "stunned before FireWand: fizzles");
        assert!(!interrupted(&p, 1022, Some(&stunned)), "only on the first step: a bolt in flight stays");
        assert!(!interrupted(&p, 1021, Some(&CombatState::default())));
        assert!(!interrupted(&Projectile { flags: Projectile::REFLECTED, ..p }, 1021, Some(&stunned)));
        assert!(interrupted(&p, 1021, Some(&CombatState { disarm_until: 1100, ..default() })), "Expelliarmus in the wind-up");
    }

    #[test]
    fn respawn_spot_skips_an_occupied_spot() {
        let (a, b) = (Vec3::new(0.0, 10.0, 0.0), Vec3::new(1.5, 10.0, 0.0));
        let rp = RespawnPoint { feet: a, spots: vec![a, b], grounded: true };
        assert_eq!(respawn_spot(&rp, &[]), a);
        // Someone stands on the first spot (body centre FLOAT_HEIGHT above the feet): the next one.
        assert_eq!(respawn_spot(&rp, &[a + Vec3::Y * FLOAT_HEIGHT]), b);
        // Someone on the floor below doesn't count.
        assert_eq!(respawn_spot(&rp, &[a - Vec3::Y * 5.0]), a);
        // Every spot taken: the point itself.
        assert_eq!(respawn_spot(&rp, &[a + Vec3::Y * FLOAT_HEIGHT, b + Vec3::Y * FLOAT_HEIGHT]), a);
    }

    #[test]
    fn respawn_prefers_clear_floor_over_bed_tops() {
        let at = INFIRMARY_FEET;
        let floor = at.with_y(53.0);
        let bed = at + Vec3::new(0.0, 1.2, -4.5);
        let courtyard = at.with_y(40.0);
        // The old "highest" rule chose the bed.
        assert_eq!(pick_respawn(at, &[(bed, true), (floor, true), (courtyard, true)]), Some(floor));
        // A floor spot where the capsule doesn't fit loses to a clear one further out.
        let clear = floor + Vec3::new(1.5, 0.0, 0.0);
        assert_eq!(pick_respawn(at, &[(floor, false), (bed, true), (clear, true)]), Some(clear));
        assert_eq!(pick_respawn(at, &[]), None);
    }

    #[test]
    fn block_opens_counter() {
        let mut st = CombatState { protego: true, ..default() };
        let (fx, _, vit) = hit(Spell::Stupefy, 0, true, &mut st);
        assert_eq!(fx.kind, FxKind::Blocked);
        assert!(st.counter_until > 1000 && vit.hp == MAX_HEALTH.get());
    }

    #[test]
    fn perfect_window_grows_with_view_delay() {
        let base = CombatPriv::default().perfect_window();
        let lagged = CombatPriv { view_delay: 12, ..default() }.perfect_window();
        assert_eq!(base, ticks(PROTEGO_PERFECT_SECS.get()) + 7);
        assert_eq!(lagged, ticks(PROTEGO_PERFECT_SECS.get()) + 12);
        assert_eq!(CombatPriv { view_delay: 99, ..default() }.perfect_window(), ticks(PROTEGO_PERFECT_SECS.get()) + ticks(MAX_REWIND_SECS.get()));
    }

    /// Spell gameplay: one hit on a victim of `class` (`hp` 100) from a caster at the origin.
    fn hit_on(spell: Spell, class: VictimClass, size: SizeClass, st: &mut CombatState, target: Vec3) -> (SpellFx, Option<(&'static str, f32)>, Vitals, LinearVelocity) {
        let mut vit = Vitals::default();
        let mut vel = LinearVelocity::default();
        let vi = VictimInfo { class, size, hp: vit.hp, caster_id: 77, ..default() };
        let (fx, combo) = resolve_gated("a", "b", spell, 0, 1000, false, Vec3::ZERO, (target - Vec3::ZERO).normalize_or(Vec3::NEG_Z), target, 1.0, 1.0, None, None, &vi, &mut vit, st, &mut vel);
        (fx, combo, vit, vel)
    }

    /// HL Levioso: the target floats for HL's per-victim hold (player 3 s, humanoid 8 s, creature
    /// 3.5 s), measured from where it was hit; Basic Casts land without ending it (juggling); a
    /// Force spell ends it (Descendo slams it down as a combo).
    #[test]
    fn levioso_floats_for_hl_durations_and_juggles() {
        let at = Vec3::new(0.0, 1.0, -10.0);
        for (class, secs) in [(VictimClass::Player, 3.0), (VictimClass::Character, 8.0), (VictimClass::Creature, 3.5)] {
            let mut st = CombatState::default();
            let _ = hit_on(Spell::Levioso, class, SizeClass::M, &mut st, at);
            assert!(st.lifted(1001) && st.lifted(1000 + ticks(secs) - 1) && !st.lifted(1000 + ticks(secs)), "{class:?}");
            assert_eq!((st.lift_y, st.control_since), (1.0, 1000));
            assert!(st.has(Status::Levitated, 1001) && st.incapacitated(1001));
        }
        // Juggling: a Basic Cast and a Damage spell land, the body stays up.
        let mut st = CombatState::default();
        let _ = hit_on(Spell::Levioso, VictimClass::Character, SizeClass::M, &mut st, at);
        let (fx, ..) = hit_on(Spell::BasicCast, VictimClass::Character, SizeClass::M, &mut st, at + Vec3::Y);
        assert_eq!(fx.kind, FxKind::Hit);
        let _ = hit_on(Spell::Incendio, VictimClass::Character, SizeClass::M, &mut st, at + Vec3::Y);
        assert!(st.lifted(1001), "juggled, still floating");
        assert!(st.burn_until > 1000, "a humanoid catches fire (HL DurationCharacter 5)");
        // Levioso -> Descendo: the combo slam ends the float.
        let (fx, combo, ..) = hit_on(Spell::Descendo, VictimClass::Character, SizeClass::M, &mut st, at + Vec3::Y);
        assert!(combo.is_some_and(|c| c.0.contains("Descendo")) && fx.amount > Spell::Descendo.def().damage);
        assert!(!st.lifted(1001) && st.has(Status::Slammed, 1001));
        // A Force spell without a combo window still ends a float (HL TerminatePreviousEffects).
        let mut st = CombatState::default();
        let _ = hit_on(Spell::Levioso, VictimClass::Player, SizeClass::M, &mut st, at);
        let _ = hit_on(Spell::Expelliarmus, VictimClass::Player, SizeClass::M, &mut st, at);
        assert!(!st.lifted(1001));
    }

    /// trailer6's troll walked in the air: Levioso lifted it. A body too big to lift (`XL`) is dazed
    /// on its feet for the creature hold instead: stunned, reacting to Levioso, never floating, and
    /// no Levioso hold (that hold is the float).
    #[test]
    fn levioso_dazes_a_troll_on_the_ground() {
        let at = Vec3::new(0.0, 1.0, -10.0);
        let mut st = CombatState::default();
        let (_, _, _, vel) = hit_on(Spell::Levioso, VictimClass::Creature, SizeClass::XL, &mut st, at);
        assert!(!st.lifted(1001) && !st.has(Status::Levitated, 1001), "a troll never floats");
        assert!(st.stunned(1001) && st.stunned(1000 + ticks(3.5) - 1) && !st.stunned(1000 + ticks(3.5)), "dazed for HL's creature hold");
        assert_eq!(st.reacting_to(1001), Some(Spell::Levioso));
        assert!(vel.0.y <= 0.0, "not pushed up");
        // Juggling has nothing to keep up: a Basic Cast and a Force spell are plain hits.
        let (_, combo, ..) = hit_on(Spell::Depulso, VictimClass::Creature, SizeClass::XL, &mut st, at);
        assert!(combo.is_none());
        // Large (a dugbog) still floats.
        let mut st = CombatState::default();
        let _ = hit_on(Spell::Levioso, VictimClass::Creature, SizeClass::L, &mut st, at);
        assert!(st.lifted(1001));
    }

    /// HL Descendo on a grounded target pops it up (`UpwardVelocity` 10 m/s), then the shared
    /// step slams it down after `combat.descendo_pop_secs`; a levitated target is slammed at once.
    #[test]
    fn descendo_pops_grounded_targets_then_slams() {
        let at = Vec3::new(0.0, 1.0, -10.0);
        let mut st = CombatState::default();
        let (.., vel) = hit_on(Spell::Descendo, VictimClass::Character, SizeClass::M, &mut st, at);
        let slam = match Spell::Descendo.def().effect {
            Effect::Push { up, .. } => up,
            _ => unreachable!(),
        };
        if DESCENDO_POP_SECS.get() > 0.0 {
            assert!((vel.0.y - DESCENDO_POP_SPEED.get()).abs() < 1e-4, "popped up: {:?}", vel.0);
            assert_eq!(shared::net::descendo_step(&st, 1001, vel.0.y), vel.0.y, "still rising in the pop");
            let after = 1000 + ticks(DESCENDO_POP_SECS.get()) + 1;
            assert!(st.knocked_back(after), "the slam is inside the knock-back");
            assert_eq!(shared::net::descendo_step(&st, after, 4.0), slam, "then slammed");
        }
        // Levitated first: the combo slams at once (no pop).
        let mut st = CombatState::default();
        let _ = hit_on(Spell::Levioso, VictimClass::Character, SizeClass::M, &mut st, at);
        let (.., vel) = hit_on(Spell::Descendo, VictimClass::Character, SizeClass::M, &mut st, at + Vec3::Y);
        assert!(vel.0.y < 0.0, "{:?}", vel.0);
        // Not Descendo: untouched.
        assert_eq!(shared::net::descendo_step(&CombatState::default(), 5, 3.0), 3.0);
    }

    /// The float holds the body on HL's curve: rises to LEVIOSO_HEIGHT and stays there.
    #[test]
    fn levitation_controller_tracks_the_float() {
        let st = CombatState { control_spell: Spell::Levioso as u8, control_since: 1000, control_until: 1000 + 480, lift_y: 2.0, stun_until: 1480, ..default() };
        let mut y = 2.0;
        let mut v = Vec3::new(3.0, 0.0, 0.0);
        for t in 1000..1300 {
            v = shared::net::levitate_step(&st, t, y, v);
            y += v.y / TICK_HZ as f32;
        }
        assert!((y - (2.0 + LEVIOSO_HEIGHT.get())).abs() < 0.15, "floats at {y}");
        assert!(v.x.abs() < 0.1, "held in place");
    }

    /// HL Accio: yanked all the way in (to `EndThreshold` 2 m from the caster), then a Basic Cast
    /// on the pulled body is the close-range follow-up combo.
    #[test]
    fn accio_pulls_in_and_opens_the_follow_up() {
        let mut st = CombatState::default();
        let at = Vec3::new(0.0, 1.0, -20.0);
        let (_, _, _, vel) = hit_on(Spell::Accio, VictimClass::Character, SizeClass::M, &mut st, at);
        assert!(vel.0.z > 0.0, "toward the caster: {:?}", vel.0);
        let flight = (st.knock_until - 1000) as f32 / TICK_HZ as f32;
        let travelled = vel.0.with_y(0.0).length() * flight;
        assert!((travelled - 18.0).abs() < 1.0, "18 m of 20 (stops 2 m short): {travelled}");
        assert!(vel.0.with_y(0.0).length() <= KNOCK_MAX_SPEED.get() + 1e-3);
        assert!(st.has(Status::Pulled, 1001));
        let (fx, combo, ..) = hit_on(Spell::BasicCast, VictimClass::Character, SizeClass::M, &mut st, Vec3::new(0.0, 1.0, -2.0));
        assert!(combo.is_some_and(|c| c.0.starts_with("Accio")), "close-range follow-up");
        assert!(fx.amount > Spell::BasicCast.def().damage);
        assert!(!st.accio_follow_up(1001), "spent");
    }

    /// The Unforgivables' gameplay (castable only when unlocked; that gate is `receive_casts`).
    #[test]
    fn unforgivable_effects() {
        // Avada Kedavra: every hit point, through Protego; a named boss survives.
        let mut st = CombatState { protego: true, ..default() };
        let (fx, _, vit, _) = hit_on(Spell::AvadaKedavra, VictimClass::Player, SizeClass::M, &mut st, Vec3::NEG_Z * 5.0);
        assert_eq!((fx.amount, vit.hp), (MAX_HEALTH.get(), 0.0));
        assert!(st.knocked_out(1001));
        assert!(!blocks(&CombatState { protego: true, ..default() }, &Rotation::default(), Vec3::Z, Spell::AvadaKedavra.def(), 0), "Protego can't stop it");
        let mut boss = CombatState { shield: SHIELD_BOSS, ..default() };
        let (fx, ..) = hit_on(Spell::AvadaKedavra, VictimClass::Character, SizeClass::M, &mut boss, Vec3::NEG_Z * 5.0);
        assert_eq!(fx.amount, AVADA_BOSS_DAMAGE.get());
        // Crucio: writhes, then cursed for 20 s.
        let mut st = CombatState::default();
        let _ = hit_on(Spell::Crucio, VictimClass::Character, SizeClass::M, &mut st, Vec3::NEG_Z * 5.0);
        assert!(st.has(Status::Tortured, 1001) && st.has(Status::Cursed, 1000 + ticks(19.0)) && !st.has(Status::Tortured, 1000 + ticks(5.0)));
        // Imperius: an enemy changes sides; a player can't be imperiused (HL bCanAffectPlayer false).
        let mut st = CombatState::default();
        let _ = hit_on(Spell::Imperio, VictimClass::Character, SizeClass::M, &mut st, Vec3::NEG_Z * 5.0);
        assert_eq!(st.imperio_master(1001), Some(77));
        assert_eq!(st.imperio_master(1000 + ticks(20.0)), None, "HL DurationCharacter 20 s");
        let mut p = CombatState::default();
        let _ = hit_on(Spell::Imperio, VictimClass::Player, SizeClass::M, &mut p, Vec3::NEG_Z * 5.0);
        assert_eq!(p.imperio_master(1001), None);
    }

    /// HL TransformationOverland: `SizeLimit` M (a troll is too big), HL's per-victim length.
    #[test]
    fn transformation_size_limit() {
        let mut st = CombatState::default();
        let _ = hit_on(Spell::Transformation, VictimClass::Character, SizeClass::M, &mut st, Vec3::NEG_Z * 5.0);
        assert!(st.transformed(1000 + ticks(14.0)) && !st.transformed(1000 + ticks(15.0)) && st.incapacitated(1001));
        let mut troll = CombatState::default();
        let _ = hit_on(Spell::Transformation, VictimClass::Creature, SizeClass::XL, &mut troll, Vec3::NEG_Z * 5.0);
        assert!(!troll.transformed(1001));
    }

    /// The enemy AI's red attacks: Protego doesn't stop a bolt flagged UNBLOCKABLE.
    #[test]
    fn unblockable_flag_skips_protego() {
        let st = CombatState { protego: true, ..default() };
        let rot = Rotation::default();
        assert!(blocks(&st, &rot, Vec3::Z, Spell::Stupefy.def(), 0));
        assert!(!blocks(&st, &rot, Vec3::Z, Spell::Stupefy.def(), Projectile::UNBLOCKABLE));
    }

    /// Arresto Momentum: HL `CharacterTimeDilation` 0.02, the arrested body can't act for the hold.
    #[test]
    fn arresto_stops_in_time() {
        let mut st = CombatState::default();
        let _ = hit_on(Spell::ArrestoMomentum, VictimClass::Character, SizeClass::M, &mut st, Vec3::NEG_Z * 5.0);
        assert!(st.stunned(1000 + ticks(14.0)) && st.has(Status::Arrested, 1001), "HL DurationCharacter 15 s");
    }

    #[test]
    fn victim_kinds() {
        assert_eq!(victim_kind(true, None, None), (VictimClass::Player, SizeClass::M));
        assert_eq!(victim_kind(false, Some(&Faction::DarkWizards), None).0, VictimClass::Character);
        assert_eq!(victim_kind(false, Some(&Faction::Trolls), None).0, VictimClass::Creature);
    }

    /// HL `SpellDefinition` (`*_Base` rows, cache 20773316): cooldowns are HL's own, the Damage
    /// (red) spells deal `DamageCharacter` x 0.5 (the 200 → 100 hp scale, rounded down), and the
    /// per-victim holds are `DurationPlayer` / `DurationCharacter` / `DurationCreature`.
    #[test]
    fn spell_table_matches_hl_spell_definition() {
        let cd = |s: Spell| s.def().cooldown;
        for (s, hl) in [
            (Spell::Accio, 8.0),
            (Spell::ArrestoMomentum, 15.0),
            (Spell::Confringo, 10.0),
            (Spell::Depulso, 10.0),
            (Spell::Descendo, 10.0),
            (Spell::Diffindo, 15.0),
            (Spell::Expelliarmus, 10.0),
            (Spell::Bombarda, 15.0),
            (Spell::Flipendo, 5.0),
            (Spell::Glacius, 10.0),
            (Spell::Incendio, 8.0),
            (Spell::Levioso, 8.0),
            (Spell::Petrificus, 10.0),
            (Spell::Transformation, 20.0),
        ] {
            assert_eq!(cd(s), hl, "{s:?} CooldownTime");
        }
        // HL DamageCharacter: Incendio 50, Diffindo 45, Expulso 35, Expelliarmus 20, Descendo 11.
        for (s, hl) in [(Spell::Incendio, 50.0), (Spell::Diffindo, 45.0), (Spell::Bombarda, 35.0), (Spell::Expelliarmus, 20.0), (Spell::Descendo, 11.0)] {
            assert!((s.def().damage - hl * 0.5).abs() <= 0.5, "{s:?}: {} vs HL {hl} x 0.5", s.def().damage);
        }
        // Holds per victim class (HL Duration* columns).
        for (s, p, c, k) in [(Spell::Levioso, 3.0, 8.0, 3.5), (Spell::ArrestoMomentum, 3.0, 15.0, 5.0), (Spell::Glacius, 3.0, 10.0, 5.0), (Spell::Petrificus, 4.867, 30.0, 5.0), (Spell::Transformation, 3.0, 15.0, 20.0)] {
            let t = s.def().effect.secs().unwrap_or(0.0);
            assert_eq!((cc_secs(s, VictimClass::Player, t), cc_secs(s, VictimClass::Character, t), cc_secs(s, VictimClass::Creature, t)), (p, c, k), "{s:?}");
        }
        // Applied through the hit path: the hold on a humanoid enemy is HL's DurationCharacter.
        let mut st = CombatState::default();
        let (mut vit, mut vel) = (Vitals::default(), LinearVelocity::default());
        let vi = VictimInfo { class: VictimClass::Character, ..default() };
        resolve_gated("a", "b", Spell::Petrificus, 0, 1000, false, Vec3::ZERO, Vec3::NEG_Z, Vec3::new(0.0, 1.0, -5.0), 1.0, 1.0, None, None, &vi, &mut vit, &mut st, &mut vel);
        assert_eq!(st.stun_until, 1000 + ticks(30.0));
        assert!(st.has(Status::Petrified, 1000 + ticks(29.9)) && !st.has(Status::Petrified, 1000 + ticks(30.0)));
    }

    /// Combat 2026-10-30: an enemy bolt deals its attack's HL damage ([`BoltDamage`]), combos and the
    /// defender's gear still apply, and a blast from it splashes with that damage too.
    #[test]
    fn enemy_bolt_uses_its_own_damage() {
        let st = CombatState::default();
        let vi = VictimInfo { own_damage: Some(17.5), ..default() };
        assert_eq!(hit_numbers(Spell::BasicCast, 0, 1000, false, 1.0, 1.0, &st, &vi).damage, 17.5);
        assert_eq!(hit_numbers(Spell::BasicCast, 0, 1000, false, 1.0, 0.8, &st, &vi).damage, 17.5 * 0.8);
        let held = CombatState { control_until: 2000, control_spell: Spell::Glacius as u8, ..default() };
        assert_eq!(hit_numbers(Spell::Confringo, 0, 1000, false, 1.0, 1.0, &held, &VictimInfo { own_damage: Some(27.5), ..default() }).damage, 55.0, "Glacius shatter on HL damage");
        assert_eq!(hit_numbers(Spell::BasicCast, 0, 1000, false, 1.0, 1.0, &st, &VictimInfo::default()).damage, Spell::BasicCast.def().damage, "players keep the table");
    }

    /// Latency fairness (`combat.melee_view_delay`): a melee strike waits the defender's view delay,
    /// 7 ticks before its first cast is measured, never more than `combat.max_rewind_secs`.
    #[test]
    fn melee_waits_the_defenders_view_delay() {
        let pv = |d: u32| CombatPriv { view_delay: d, ..default() };
        assert_eq!(melee_delay(&pv(0)), 7);
        assert_eq!(melee_delay(&pv(9)), 9);
        assert_eq!(melee_delay(&pv(60)), ticks(MAX_REWIND_SECS.get()));
    }

    /// Parry windows: the perfect-Protego window against a bolt is HL's `PerfectTime` plus the
    /// defender's view delay (capped); against a deferred melee strike it is the bare `PerfectTime`.
    #[test]
    fn parry_windows() {
        let perfect = ticks(PROTEGO_PERFECT_SECS.get());
        assert_eq!(perfect, 6, "HL PerfectTime 0.1 s");
        assert_eq!(CombatPriv { view_delay: 0, ..default() }.perfect_window(), perfect + 7);
        assert_eq!(CombatPriv { view_delay: 10, ..default() }.perfect_window(), perfect + 10);
        assert_eq!(CombatPriv { view_delay: 99, ..default() }.perfect_window(), perfect + ticks(MAX_REWIND_SECS.get()));
        // Dodge i-frames (HL `ABL_DodgeRoll`): 0.744 s, re-usable after 0.733 s.
        assert_eq!((DODGE_IFRAME_SECS.get(), DODGE_COOLDOWN.get()), (0.744, 0.733));
    }

    /// PvP consent: off (the default) everything is allowed; on, both open or a Contested dungeon;
    /// never asked for creatures.
    #[test]
    fn pvp_consent_rule() {
        let (open, closed) = (CombatState { duel: true, ..default() }, CombatState::default());
        {
            let _g = consent_mode(false);
            assert!(pvp_allowed(&closed, &closed, false) && pvp_allowed(&open, &closed, false), "unrestricted PvP");
            assert!(!pvp_spared(Some(&closed), true, &closed, false));
        }
        let _g = consent_mode(true);
        assert!(pvp_allowed(&open, &open, false));
        assert!(!pvp_allowed(&open, &closed, false) && !pvp_allowed(&closed, &open, false) && !pvp_allowed(&closed, &closed, false));
        assert!(pvp_allowed(&closed, &closed, true), "dungeons are Contested");
        assert!(pvp_spared(Some(&open), true, &closed, false));
        assert!(!pvp_spared(None, true, &closed, false), "creature casters never ask");
        assert!(!pvp_spared(Some(&closed), false, &closed, false), "creature targets never ask");
        drop(_g);
        drop(consent_mode(false));
    }

    /// The shipped default is unrestricted PvP (owner 2026-10-06): consent is an opt-in server setting.
    #[test]
    fn consent_is_opt_in() {
        let d = shared::props::decl("combat.pvp_consent").or_else(|| {
            shared::combat::tuning::register();
            shared::props::decl("combat.pvp_consent")
        });
        assert!(d.is_some());
        if std::env::var_os("OPENHL_PVP_CONSENT").is_none() {
            assert_eq!(shared::combat::tuning::PVP_CONSENT.default_value(), false);
        }
    }

    /// The new systems initialise in a World (B0001).
    #[test]
    fn consent_and_duel_systems_initialise() {
        let mut w = World::new();
        let mut a = IntoSystem::into_system(consent_gate);
        a.initialize(&mut w);
        let mut b = IntoSystem::into_system(receive_duel_flags);
        b.initialize(&mut w);
        let mut c = IntoSystem::into_system(propose_melee);
        c.initialize(&mut w);
    }

    /// rc167: rolled gear reaches the damage path: the caster's worn damage % scales what it deals, the target's worn
    /// defence % what it takes; a poor roll of the same pieces does less, and the sums stop at `gear.*_cap`.
    #[test]
    fn rolled_gear_scales_damage_dealt_and_taken() {
        use shared::{appearance::GearSlot, inventory::Rarity};
        let cat = crate::inventory::GearCatalog::for_test(&[
            ("Hand_001_Rare", GearSlot::Hand, Rarity::Rare),
            ("Back_001_Legendary", GearSlot::Back, Rarity::Legendary),
            ("Outfit_001_Legendary", GearSlot::Outfit, Rarity::Legendary),
            ("Face_001_Legendary", GearSlot::Face, Rarity::Legendary),
            ("Head_001_Legendary", GearSlot::Head, Rarity::Legendary),
            ("Neck_001_Legendary", GearSlot::Neck, Rarity::Legendary),
        ]);
        let wear = |ids: &[(GearSlot, &str)]| {
            let mut inv = crate::inventory::Inventory::default();
            for (s, id) in ids {
                inv.equipped[*s as usize] = Some((*id).to_owned());
            }
            let mut gp = GearPower::default();
            crate::inventory::recompute_power(&cat, &inv, &mut gp);
            gp
        };
        let good = wear(&[(GearSlot::Hand, "Hand_001_Rare~4.3"), (GearSlot::Back, "Back_001_Legendary~10.9")]);
        let poor = wear(&[(GearSlot::Hand, "Hand_001_Rare~1.1"), (GearSlot::Back, "Back_001_Legendary~4.4")]);
        let plain = wear(&[(GearSlot::Hand, "Hand_001_Rare"), (GearSlot::Back, "Back_001_Legendary")]);
        assert_eq!((good.defence_pct, good.offence_pct), (14.0, 12.0));
        assert_eq!((poor.defence_pct, poor.offence_pct), (5.0, 5.0));
        assert_eq!((plain.defence_pct, plain.offence_pct), (8.0, 8.0), "pieces from before rolls: Rare 2/2 + Legendary 6/6");
        let took = |off: &GearPower, def: &GearPower| {
            let (mut vit, mut st, mut vel) = (Vitals::default(), CombatState::default(), LinearVelocity::default());
            let (fx, _) = resolve_hit("a", "b", Spell::BasicCast, 0, 1000, false, Vec3::ZERO, Vec3::NEG_Z, Vec3::new(0.0, 1.0, -5.0), off.offence_mul(false), def.defence_mul(false), &mut vit, &mut st, &mut vel);
            fx.amount
        };
        let none = GearPower::default();
        let base = took(&none, &none);
        assert!(base > 0.0);
        assert!((took(&good, &none) - base * 1.12).abs() < 1e-3, "12 % more dealt");
        assert!((took(&none, &good) - base * 0.86).abs() < 1e-3, "14 % less taken");
        assert!(took(&poor, &none) < took(&good, &none) && took(&none, &poor) > took(&none, &good), "a poor roll of the same pieces does less");
        // Six top rolls add to 60 / 60: held at the caps.
        let all: Vec<(GearSlot, String)> = [GearSlot::Head, GearSlot::Face, GearSlot::Neck, GearSlot::Back, GearSlot::Outfit]
            .into_iter()
            .map(|s| (s, format!("{}_001_Legendary~10.10", s.key())))
            .chain([(GearSlot::Hand, "Hand_001_Rare~10.10".to_owned())])
            .collect();
        let refs: Vec<(GearSlot, &str)> = all.iter().map(|(s, i)| (*s, i.as_str())).collect();
        let capped = wear(&refs);
        assert_eq!((capped.defence_pct, capped.offence_pct), (crate::gear::DEFENCE_CAP.get(), crate::gear::DAMAGE_CAP.get()));
    }
}
