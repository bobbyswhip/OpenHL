//! Footsteps (docs/design/sfx.md item 1): player, remote players and NPCs alike — one system,
//! keyed off the **body** entity's `Locomotion` (the root `LocalPlayer` / `RemoteAvatar`).
//!
//! **RC22 root cause.** The old query took *every* entity with a `Locomotion`. Each character has
//! three: the body, its `CharacterVisual` child and (NPCs) the look rig, all kept in sync by
//! `net::avatar::sync_avatar_visuals` / `net::npcs::sync_look_rig` — so every step fired two or
//! three identical, phase-locked voices at one point (the owner's "thousands of footsteps at once
//! with no variance"), the local player's included. Bodies are the roots (`Without<ChildOf>`),
//! so that is the filter now. Beasts (`Creature` avatars) and mounts get no human `Foot_Impact`.
//!
//! **Timing**: HL fires its footsteps from `AnimNotify`s on the locomotion clips. `AnimExport.cs`
//! does not export notifies yet, but the same information is in the pose: a foot *plants* when it
//! stops moving through the world while the body keeps going (stance), and *swings* when it
//! overtakes the body. [`FootPlant`] watches each foot bone's world speed against the body's and
//! fires on the swing->plant edge — the heel strike of the real HL clip, at the real foot's
//! position, on the real surface under it. Rigs that have not spawned yet (or have no
//! `LeftFoot`/`RightFoot`) fall back to distance stepping, and a plant detector that goes quiet for
//! [`FALLBACK_M`] of travel gets a distance step too, so nobody walks silently.
//!
//! **Surface**: HL's single `Foot_Impact` event, played with the switch groups HL sets
//! ([`rules`]): `Surface_Types` from the physical material of the ground (terrain: the dominant
//! landscape layer's `PhysMaterial`, via [`crate::terrain::Terrains::surface_layer_at`]; anywhere
//! else Stone, the castle/street default; Water_Shallow while wading; the `_Wet` variant in rain),
//! the gait (walk / jog / sprint), the actor's gender and sub-type (Player / Student / Professor /
//! default) and the season. The event's layers (shoe + cloth) play together. Distance attenuation,
//! occlusion, the room reverb and the per-event instance limit are the voice manager's
//! ([`super`]), from the bank's own `Attenuation` object.
//!
//! **Crowds (RC23 gate, render-132 part 3).** 36 bodies walking into the Great Hall at dinner
//! made 1296 voice starts in 30 s: real heel strikes (2 a second each, all within 25 m), queued
//! up to 4 *per frame*, each start evicting the step before it. Three rules now bound it:
//! - a body that has just appeared or just jumped (teleport, a replication snap) *settles* for
//!   [`SETTLE_S`] with its plant detectors reset ([`FootstepTracker::observe`]), and a foot that
//!   moves impossibly fast in one frame ([`SNAP_SPEED`]) or has only just been seen
//!   ([`WARMUP_S`]) cannot strike — rigs popping into pose are not steps;
//! - other characters' steps within [`CLOSE_M`] are always heard (the people beside you); beyond
//!   that only the [`NEAREST_WALKERS`] nearest walking bodies are candidates ([`hear_cutoff`]),
//!   sharing a [`StepBudget`] of [`OTHERS_PER_S`] a second — the crowd is a steady murmur of the
//!   closest feet rather than a wall of every foot in the room;
//! - nothing is queued into a full voice bucket ([`super::SfxInner::bucket_full`]): the limits
//!   apply before a voice exists, so there is no start-then-evict churn.

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use shared::{Locomotion, enemy::Creature, flight::MoveMode, movement, movement::FLOAT_HEIGHT, net::Npc};

use super::{Sfx, SfxEvent, SfxTarget, rules};
use crate::{camera::LocalPlayer, net::avatar::RemoteAvatar, play::CharacterVisual, terrain::Terrains};

/// Roughly a walking stride; the fallback when no foot bones are known.
const STEP_EVERY_M: f32 = 0.42;
/// A plant detector that fires nothing over this much travel gets a distance step (an animation
/// that slides, a far rig at a low tick rate).
const FALLBACK_M: f32 = 1.4;
/// Other characters' steps are only tracked within this distance of the listener (the bank's own
/// curve, applied by the voice manager, has them inaudible well before this).
const HEAR_M: f32 = 25.0;
/// Hard ceiling on other characters' steps queued in one frame (close ones included).
const MAX_PER_FRAME: u32 = 4;
/// Other characters' steps within this distance are always heard; farther ones share [`StepBudget`].
pub const CLOSE_M: f32 = 4.0;
/// Farther steps admitted per second (nearest first), and the burst that can bank up: a crowd of
/// a hundred gives a steady ~60 starts per 30 s on top of your own steps.
pub const OTHERS_PER_S: f32 = 2.0;
pub const OTHERS_BURST: f32 = 4.0;
/// A body that has just appeared, or just jumped, makes no steps for this long: its rig is still
/// settling into pose and its first replicated frames may still snap.
pub const SETTLE_S: f32 = 0.8;
/// A body moving this far in one frame did not walk there (a sprint covers 0.1 m a frame, 0.3 m
/// across a 50 ms hitch): a teleport or a replication snap.
pub const SNAP_M: f32 = 1.5;
/// A foot moving this fast (m/s) in one frame popped into pose rather than swung: no strike from it.
pub const SNAP_SPEED: f32 = 20.0;
/// A foot has to have been watched this long since it was (re)found before it can strike.
pub const WARMUP_S: f32 = 0.12;
/// Below this ground speed, no steps (standing/strafing jitter).
const MIN_SPEED: f32 = 0.15;
/// The same foot cannot strike twice within this; two feet of one body not within [`MIN_ANY_S`].
const MIN_FOOT_INTERVAL_S: f32 = 0.16;
const MIN_ANY_S: f32 = 0.08;
/// How often an unfound rig is searched for its foot bones (they spawn seconds after the body).
const FEET_RETRY_S: f32 = 2.0;

/// Stance/swing detector for one foot. Pure: fed the foot's world speed against the body's.
#[derive(Clone, Copy, Debug)]
pub struct FootPlant {
    prev: Option<Vec3>,
    swinging: bool,
    since_plant: f32,
    /// Time watched since the last reset / snap ([`WARMUP_S`]).
    warm: f32,
}

impl Default for FootPlant {
    fn default() -> Self {
        // "Long ago": the first strike is never swallowed as a bounce.
        Self { prev: None, swinging: false, since_plant: 10.0, warm: 0.0 }
    }
}

impl FootPlant {
    /// This frame's foot world position: `true` on the heel strike (swing -> stance edge).
    pub fn update(&mut self, pos: Vec3, body_speed: f32, dt: f32) -> bool {
        let prev = self.prev.replace(pos);
        let Some(prev) = prev else {
            self.since_plant += dt;
            return false;
        };
        if dt <= 1e-4 {
            return false;
        }
        self.advance(prev.distance(pos) / dt, body_speed, dt)
    }

    /// The testable core: foot world speed (m/s) vs. the body's ground speed over `dt`.
    /// Stance = the foot (nearly) still in the world while the body moves; swing = the foot
    /// overtaking the body. Hysteresis between the two keeps a sliding stance foot from
    /// re-triggering. A foot that jumps ([`SNAP_SPEED`]) was snapped, not swung: it starts
    /// over, and strikes only after [`WARMUP_S`] of being watched.
    pub fn advance(&mut self, foot_speed: f32, body_speed: f32, dt: f32) -> bool {
        if foot_speed > SNAP_SPEED {
            self.swinging = false;
            self.warm = 0.0;
            return false;
        }
        self.since_plant += dt;
        self.warm += dt;
        let plant_below = 0.35 * body_speed + 0.2;
        let swing_above = 0.8 * body_speed + 0.4;
        if self.swinging {
            if foot_speed < plant_below {
                self.swinging = false;
                if self.since_plant >= MIN_FOOT_INTERVAL_S && self.warm >= WARMUP_S {
                    self.since_plant = 0.0;
                    return true;
                }
            }
        } else if foot_speed > swing_above {
            self.swinging = true;
        }
        false
    }

    /// Forget the last position (the character stopped, teleported or left hearing range).
    pub fn reset(&mut self) {
        self.prev = None;
        self.swinging = false;
        self.warm = 0.0;
    }
}

/// Per-body footstep state (player, remote players, NPCs — anything with a body `Locomotion`).
#[derive(Component, Default)]
pub struct FootstepTracker {
    /// Travel since the last step (the fallback stepper and the plant watchdog).
    dist: f32,
    /// `LeftFoot` / `RightFoot` of the animated rig, once found.
    feet: Option<[Entity; 2]>,
    /// `Time::elapsed_secs` of the last bone search.
    feet_searched: f32,
    plants: [FootPlant; 2],
    since_any: f32,
    steps: u32,
    /// The body's position last frame (snap detection).
    prev_pos: Option<Vec3>,
    /// `Time::elapsed_secs` until which the body settles (no steps).
    settle_until: f32,
}

impl FootstepTracker {
    /// A body first seen moving at `now`: others settle for [`SETTLE_S`] (they may have just
    /// spawned in), your own body does not (its first steps are not spawn noise).
    pub fn new_at(now: f32, settle: bool) -> Self {
        Self { settle_until: if settle { now + SETTLE_S } else { 0.0 }, ..Self::default() }
    }

    /// The body's position this frame. A jump of [`SNAP_M`] or more since the last frame is not
    /// walking (teleport, replication snap): travel and the plant detectors reset and the body
    /// settles again. Returns whether it is settling (make no step this frame).
    pub fn observe(&mut self, pos: Vec3, now: f32) -> bool {
        if self.prev_pos.is_some_and(|p| p.distance(pos) >= SNAP_M) {
            self.quiet();
            self.settle_until = now + SETTLE_S;
        }
        self.prev_pos = Some(pos);
        now < self.settle_until
    }

    /// Not stepping this frame (standing, airborne, out of hearing): forget the stride in progress
    /// but keep following the body, so a walker coming back into range is not a "snap".
    pub fn quiet_at(&mut self, pos: Vec3) {
        self.quiet();
        self.prev_pos = Some(pos);
    }

    fn quiet(&mut self) {
        self.dist = 0.0;
        for p in &mut self.plants {
            p.reset();
        }
    }
}

/// Beyond [`CLOSE_M`], only the steps of this many nearest walking characters are candidates at
/// all (the rest of a crowd is a murmur the bank's curve already keeps quiet).
pub const NEAREST_WALKERS: usize = 3;

/// The distance of the [`NEAREST_WALKERS`]-th nearest walking character (`f32::INFINITY` when
/// there are fewer): steps from farther bodies are not heard. `dists` is reordered.
pub fn hear_cutoff(dists: &mut [f32]) -> f32 {
    if dists.len() <= NEAREST_WALKERS {
        return f32::INFINITY;
    }
    let (_, kth, _) = dists.select_nth_unstable_by(NEAREST_WALKERS - 1, f32::total_cmp);
    *kth
}

/// Admission for other characters' steps beyond [`CLOSE_M`]: a token bucket refilled at
/// [`OTHERS_PER_S`], holding at most [`OTHERS_BURST`]. Steps are offered nearest first.
#[derive(Clone, Copy, Debug)]
pub struct StepBudget {
    tokens: f32,
}

impl Default for StepBudget {
    fn default() -> Self {
        Self { tokens: OTHERS_BURST }
    }
}

impl StepBudget {
    pub fn refill(&mut self, dt: f32) {
        self.tokens = (self.tokens + OTHERS_PER_S * dt).min(OTHERS_BURST);
    }

    /// Whether another character's step `dist_m` away is heard: always when close; else only
    /// from one of the nearest walkers (`cutoff`, see [`hear_cutoff`]) and while a token is left.
    pub fn admit(&mut self, dist_m: f32, cutoff: f32) -> bool {
        if dist_m <= CLOSE_M {
            return true;
        }
        if dist_m <= cutoff && self.tokens >= 1.0 {
            self.tokens -= 1.0;
            return true;
        }
        false
    }
}

/// One heel strike found this frame, before admission.
struct Strike {
    entity: Entity,
    pos: Vec3,
    dist: f32,
    local: bool,
    speed: f32,
    wading: f32,
    female: bool,
    subtype: &'static str,
    step: u32,
}

/// What the bank offers and what each terrain layer sounds like (resolved lazily, once per layer).
#[derive(Default)]
pub struct StepTables {
    /// `Foot_Impact`'s event id and the surface values its containers know; `None` = unusable.
    event: Option<Option<(u32, HashSet<u32>)>>,
    /// Layer info path -> physical material short name (`Dirt`).
    layers: HashMap<String, Option<String>>,
    /// Floor material name -> physical material.
    floors: HashMap<String, Option<String>>,
}

/// `LeftFoot` and `RightFoot` under `body` (first match each, as `footik` does).
fn find_feet(body: Entity, children: &Query<&Children>, names: &Query<&Name>) -> Option<[Entity; 2]> {
    let mut found: [Option<Entity>; 2] = [None, None];
    for e in children.iter_descendants(body) {
        let Ok(n) = names.get(e) else { continue };
        for (i, want) in ["leftfoot", "rightfoot"].iter().enumerate() {
            if found[i].is_none() && n.as_str().eq_ignore_ascii_case(want) {
                found[i] = Some(e);
            }
        }
        if found[0].is_some() && found[1].is_some() {
            break;
        }
    }
    Some([found[0]?, found[1]?])
}

/// A character name that reads female (`T3StudentSlytherinFemale3`, `...PrefectGirl#2`), for NPCs
/// whose `Appearance` has not replicated.
pub fn name_reads_female(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.contains("female") || l.contains("girl") || l.contains("woman")
}

/// -2..0 dB per step from a cheap hash: HL's random containers vary the sample, this varies the
/// level a little as well so two characters in step do not sound like one louder one.
fn step_jitter_db(entity: Entity, step: u32) -> f32 {
    let mut x = (entity.to_bits() ^ (u64::from(step) << 48) ^ u64::from(step)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 29;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    -2.0 * ((x >> 40) as f32 / (1u64 << 24) as f32)
}

pub fn footsteps(
    sfx: Option<Res<Sfx>>,
    terrains: Option<Res<Terrains>>,
    weather: Option<Res<crate::weather::Weather>>,
    time: Res<Time>,
    mut commands: Commands,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    // Bodies only: the roots. Visual children and look rigs carry a copy of the same `Locomotion`.
    mut walkers: Query<(Entity, &Locomotion, &GlobalTransform, Option<&mut FootstepTracker>, Option<&RemoteAvatar>, Option<&shared::appearance::Appearance>, Has<LocalPlayer>), (Without<ChildOf>, Without<CharacterVisual>)>,
    data: Query<(Option<&Npc>, Has<Creature>, Option<&shared::appearance::Appearance>)>,
    children: Query<&Children>,
    names: Query<&Name>,
    globals: Query<&GlobalTransform>,
    mut writer: MessageWriter<SfxEvent>,
    mut tables: Local<StepTables>,
    mut budget: Local<StepBudget>,
) {
    let Some(sfx) = sfx else { return };
    let dt = time.delta_secs();
    let now = time.elapsed_secs();
    let StepTables { event: step_event, layers: step_layers, floors: step_floors } = &mut *tables;
    let listener = cams.iter().next().map(GlobalTransform::translation);
    budget.refill(dt);
    // Pass 1: every heel strike this frame (the per-body bookkeeping happens whether or not it is
    // heard), and how far away each other walking body is (the nearest few are the ones heard).
    let mut strikes: Vec<Strike> = vec![];
    let mut walking: Vec<f32> = vec![];
    for (e, loc, tf, tracker, avatar, look, is_local) in &mut walkers {
        // Replicated bodies that are neither players nor human NPCs (beasts) make no human steps.
        let remote = avatar.and_then(|a| data.get(a.data).ok());
        if remote.is_some_and(|(_, beast, _)| beast) {
            continue;
        }
        let body = tf.translation();
        let dist = listener.map_or(0.0, |l| l.distance(body));
        if !is_local && dist > HEAR_M {
            if let Some(mut t) = tracker {
                t.quiet_at(body);
            }
            continue;
        }
        let grounded_mode = matches!(loc.mode, MoveMode::Ground | MoveMode::MountGround);
        if !grounded_mode || !loc.grounded || loc.seated || loc.ground_speed < MIN_SPEED {
            if let Some(mut t) = tracker {
                t.quiet_at(body);
            }
            continue;
        }
        if !is_local {
            walking.push(dist);
        }
        let Some(mut t) = tracker else {
            commands.entity(e).try_insert(FootstepTracker::new_at(now, !is_local));
            continue;
        };
        // A body that just appeared or just jumped settles first (its rig is still finding its pose).
        if t.observe(body, now) {
            continue;
        }
        // Foot bones: searched every FEET_RETRY_S until found (rigs spawn well after the body).
        if t.feet.is_none() && (t.feet_searched == 0.0 || now - t.feet_searched > FEET_RETRY_S) {
            t.feet_searched = now;
            t.feet = find_feet(e, &children, &names);
        }
        t.dist += loc.ground_speed * dt;
        t.since_any += dt;
        // Which foot struck (its world position), or a fallback distance step at the feet point.
        let mut strike: Option<Vec3> = None;
        if let Some(feet) = t.feet {
            for (i, foot) in feet.iter().enumerate() {
                let Ok(g) = globals.get(*foot) else {
                    t.feet = None; // the rig was despawned (a look swap): search again later
                    break;
                };
                let p = g.translation();
                if t.plants[i].update(p, loc.ground_speed, dt) && strike.is_none() && t.since_any >= MIN_ANY_S {
                    strike = Some(p);
                }
            }
        }
        if strike.is_none() {
            let limit = if t.feet.is_some() { FALLBACK_M } else { STEP_EVERY_M };
            if t.dist >= limit {
                strike = Some(body - Vec3::Y * FLOAT_HEIGHT);
            }
        }
        let Some(pos) = strike else { continue };
        t.dist = 0.0;
        t.since_any = 0.0;
        t.steps = t.steps.wrapping_add(1);
        let (npc, remote_look) = remote.map_or((None, None), |(n, _, a)| (n, a));
        let female = look
            .or(remote_look)
            .map(|a| a.gender == shared::appearance::Gender::Female)
            .unwrap_or_else(|| npc.is_some_and(|n| name_reads_female(&n.character)));
        let subtype = match npc {
            None => "Player",
            Some(n) => match n.kind {
                shared::ambient::NpcKind::Student => "Student",
                shared::ambient::NpcKind::Staff => "Professor",
                _ => "default",
            },
        };
        strikes.push(Strike { entity: e, pos, dist, local: is_local, speed: loc.ground_speed, wading: loc.wading, female, subtype, step: t.steps });
    }
    if strikes.is_empty() {
        return;
    }
    // The event and its valid surfaces are read once from the bank.
    // rc93: the bank parses off the main thread (`SfxInner::bank_now`); no steps until it is in.
    if step_event.is_none() && sfx.bank_now(rules::FOOTSTEP_BANK).is_none() {
        return;
    }
    let ev = step_event.get_or_insert_with(|| {
        let loaded = sfx.bank_now(rules::FOOTSTEP_BANK)?;
        let id = rules::fnv(rules::FOOTSTEP_EVENT);
        let vals = rules::surface_values(&loaded);
        if loaded.bank.objects.contains_key(&id) && !vals.is_empty() {
            info!("sfx: footsteps use {} ({} surfaces) of {}", rules::FOOTSTEP_EVENT, vals.len(), rules::FOOTSTEP_BANK);
            Some((id, vals))
        } else {
            warn!("sfx: {} missing from {}: footsteps stay silent", rules::FOOTSTEP_EVENT, rules::FOOTSTEP_BANK);
            None
        }
    });
    let Some((event_id, valid)) = ev.as_ref() else { return };
    let key: super::VoiceKey = (rules::FOOTSTEP_BANK, *event_id);
    // Pass 2: admission, your own steps first, then others nearest first.
    strikes.sort_by(|a, b| b.local.cmp(&a.local).then(a.dist.total_cmp(&b.dist)));
    let cutoff = hear_cutoff(&mut walking);
    let mut per_frame = MAX_PER_FRAME;
    let (rain, snow) = weather.as_deref().map_or((0.0, 0.0), |w| (crate::weather::liquid_rain(&w.0), w.0.snow));
    for Strike { entity: e, pos, dist, local, speed, wading, female, subtype, step } in strikes {
        if !local {
            // Nothing is queued into a full bucket: the limit applies before a voice exists.
            if per_frame == 0 || !budget.admit(dist, cutoff) || sfx.bucket_full(key) {
                sfx.stats.refused.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                continue;
            }
            per_frame -= 1;
        }
        // Surface: wading > floor material under the foot > terrain layer's material > stone.
        let floor_phys: Option<String> = if wading > 0.05 {
            None
        } else {
            crate::world::floors::floor_material_at(pos).and_then(|m| {
                step_floors
                    .entry(m.clone())
                    .or_insert_with(|| {
                        let p = sfx.provider.as_ref()?;
                        let idx = sfx.names.as_ref()?;
                        let r = hlassets::physmat::material_physmat(p, idx, &m);
                        debug!("sfx: floor material {m} -> physical material {r:?}");
                        r
                    })
                    .clone()
            })
        };
        let name: String = if wading > 0.05 {
            "Water_Shallow".into()
        } else if let Some(f) = floor_phys {
            f
        } else {
            match terrains.as_deref().and_then(|t| t.surface_layer_at(pos)) {
                Some(layer) => {
                    let mat = step_layers.entry(layer.to_owned()).or_insert_with(|| {
                        let m = sfx.provider.as_ref().and_then(|p| hlassets::export::terrain::layer_physmat(p, layer));
                        debug!("sfx: terrain layer {layer} -> physical material {m:?}");
                        m
                    });
                    mat.clone().unwrap_or_else(|| "Dirt".into())
                }
                None => "Stone".into(),
            }
        };
        let surface = rules::surface_value(&name, rain > 0.35, valid).or_else(|| rules::surface_value("Stone", false, valid));
        let gait = if speed < (movement::WALK_SPEED + movement::JOG_SPEED) * 0.5 {
            "Walk"
        } else if speed < (movement::JOG_SPEED + movement::SPRINT_SPEED) * 0.5 {
            "RUN"
        } else {
            "sprint"
        };
        let mut states = vec![
            (rules::GROUP_GAIT, rules::fnv(gait)),
            (rules::fnv(rules::GROUP_GENDER), rules::fnv(if female { "Female" } else { "male" })),
            (rules::fnv(rules::GROUP_SUBTYPE), rules::fnv(subtype)),
            (rules::fnv(rules::GROUP_SEASON), rules::fnv(if snow > 0.1 { "Winter" } else { "Fall" })),
        ];
        if let Some(s) = surface {
            states.push((rules::fnv(rules::GROUP_SURFACE), s));
        }
        writer.write(SfxEvent::at(rules::FOOTSTEP_BANK, SfxTarget::Id(*event_id), pos).with_states(states).with_gain(-3.0 + step_jitter_db(e, step)).layered());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A walk cycle fed as foot speeds: stance (~0), swing (~2x body), stance ... fires exactly
    /// one strike per swing->stance edge, never on the stance->swing edge or within a stance.
    #[test]
    fn plant_detector_fires_once_per_heel_strike() {
        let mut p = FootPlant::default();
        let body = 1.5;
        let dt = 1.0 / 60.0;
        let mut strikes = 0;
        for cycle in 0..6 {
            for _ in 0..20 {
                assert!(!p.advance(0.15, body, dt), "cycle {cycle}: no strike inside a stance");
            }
            for _ in 0..18 {
                assert!(!p.advance(3.2, body, dt), "cycle {cycle}: no strike while swinging");
            }
            // The foot comes down: speed drops through the plant threshold.
            if p.advance(0.3, body, dt) {
                strikes += 1;
            }
            for _ in 0..3 {
                assert!(!p.advance(0.1, body, dt), "cycle {cycle}: no double strike");
            }
        }
        assert_eq!(strikes, 6);
    }

    /// A stance foot that slides a little (root motion mismatch) does not re-trigger, and a
    /// sprint's thresholds scale with the body speed.
    #[test]
    fn plant_detector_hysteresis_scales_with_speed() {
        let mut p = FootPlant::default();
        let dt = 1.0 / 60.0;
        // Sprint at 6 m/s: swing foot ~12 m/s, stance foot slides at 1 m/s.
        for _ in 0..12 {
            assert!(!p.advance(12.0, 6.0, dt));
        }
        assert!(p.advance(1.0, 6.0, dt));
        for _ in 0..12 {
            assert!(!p.advance(1.0, 6.0, dt));
            assert!(!p.advance(1.8, 6.0, dt)); // jitter below the swing threshold (5.2)
        }
        // Too soon after the last strike: a bounce is swallowed. (8 swing frames: the foot has
        // been watched past WARMUP_S by the time it lands.)
        let mut q = FootPlant::default();
        for _ in 0..8 {
            q.advance(3.0, 1.5, dt);
        }
        assert!(q.advance(0.0, 1.5, dt));
        for _ in 0..3 {
            q.advance(3.0, 1.5, dt);
        }
        assert!(!q.advance(0.0, 1.5, dt), "a second strike {MIN_FOOT_INTERVAL_S} s after the first is a bounce");
    }

    /// A rig popping into pose is not a step: a foot that jumps SNAP_SPEED in one frame starts
    /// over, and a foot only just (re)found cannot strike before WARMUP_S.
    #[test]
    fn plant_detector_ignores_rig_snaps_and_warms_up() {
        let dt = 1.0 / 60.0;
        // A freshly found foot: bind pose -> animated pose (10 m in a frame = 600 m/s), then still.
        let mut p = FootPlant::default();
        assert!(!p.update(Vec3::ZERO, 1.5, dt));
        assert!(!p.update(Vec3::new(10.0, 0.0, 0.0), 1.5, dt), "the snap itself");
        assert!(!p.update(Vec3::new(10.0, 0.0, 0.0), 1.5, dt), "landing after a snap is no strike");
        // A real swing right after: the warm-up (0.12 s = 7 frames) swallows a strike inside it.
        let mut q = FootPlant::default();
        q.advance(600.0, 1.5, dt);
        for _ in 0..3 {
            assert!(!q.advance(3.0, 1.5, dt));
        }
        assert!(!q.advance(0.0, 1.5, dt), "a plant 4 frames after a snap is still pose settling");
        // Watched long enough, the next real swing -> plant counts.
        for _ in 0..10 {
            q.advance(3.0, 1.5, dt);
        }
        assert!(q.advance(0.0, 1.5, dt));
        // reset() also restarts the warm-up.
        q.reset();
        for _ in 0..3 {
            q.update(Vec3::new(0.05 * 3.0, 0.0, 0.0), 1.5, dt);
        }
        assert!(!q.update(Vec3::new(0.05 * 3.0, 0.0, 0.0), 1.5, dt));
    }

    /// A body that just appeared, or just jumped, settles for SETTLE_S: no steps, and its stride
    /// state is forgotten. Walking (even a 50 ms hitch at a sprint) is never a jump, and a body
    /// followed while quiet (out of range, standing) does not "jump" when it is heard again.
    #[test]
    fn new_and_teleported_bodies_settle() {
        let mut t = FootstepTracker::new_at(10.0, true);
        assert!(t.observe(Vec3::ZERO, 10.0), "settling right after it appeared");
        assert!(t.observe(Vec3::new(0.1, 0.0, 0.0), 10.0 + SETTLE_S - 0.05));
        assert!(!t.observe(Vec3::new(0.2, 0.0, 0.0), 10.0 + SETTLE_S + 0.01), "settled");
        // Your own body does not settle on its first steps.
        let mut me = FootstepTracker::new_at(10.0, false);
        assert!(!me.observe(Vec3::ZERO, 10.0));
        // A sprint across a hitch (0.3 m) is walking; a 1.5 m jump is a teleport / snap.
        assert!(!me.observe(Vec3::new(0.3, 0.0, 0.0), 10.05));
        me.dist = 0.9;
        me.plants[0].swinging = true;
        assert!(me.observe(Vec3::new(0.3 + SNAP_M, 0.0, 0.0), 10.1), "a snap settles the body");
        assert_eq!(me.dist, 0.0);
        assert!(!me.plants[0].swinging && me.plants[0].prev.is_none(), "the stride in progress is forgotten");
        assert!(me.observe(Vec3::new(1.9, 0.0, 0.0), 10.1 + SETTLE_S - 0.1));
        assert!(!me.observe(Vec3::new(2.0, 0.0, 0.0), 10.1 + SETTLE_S + 0.1));
        // Followed while quiet: the position moves on without a snap.
        me.quiet_at(Vec3::new(20.0, 0.0, 0.0));
        assert!(!me.observe(Vec3::new(20.1, 0.0, 0.0), 12.0), "coming back into hearing is not a jump");
    }

    /// Render-132 part 3: 40 walkers 5-25 m away, 2 steps a second each for 30 s (2400 real
    /// heel strikes), come through as a steady trickle under 100 — from the nearest few only —
    /// while anyone within CLOSE_M is always heard.
    #[test]
    fn crowd_steps_are_budgeted_nearest_first() {
        let dt = 1.0 / 60.0;
        let mut b = StepBudget::default();
        let walkers: Vec<f32> = (0..40).map(|i| 5.0 + i as f32 * 0.5).collect();
        let cutoff = hear_cutoff(&mut walkers.clone());
        assert_eq!(cutoff, 6.0, "the 3rd nearest of 5.0, 5.5, 6.0, ...");
        let (mut admitted, mut far_admitted) = (0u32, 0u32);
        let mut farthest_admitted = 0.0f32;
        for frame in 0..(30 * 60) {
            b.refill(dt);
            // Each walker strikes twice a second, staggered; offered nearest first as the system does.
            let mut due: Vec<f32> = walkers.iter().enumerate().filter(|(i, _)| (frame + i) % 30 == 0).map(|(_, d)| *d).collect();
            due.sort_by(f32::total_cmp);
            for d in due {
                if b.admit(d, cutoff) {
                    admitted += 1;
                    if d > CLOSE_M {
                        far_admitted += 1;
                        farthest_admitted = farthest_admitted.max(d);
                    }
                }
            }
        }
        let ceiling = (OTHERS_BURST + OTHERS_PER_S * 30.0) as u32;
        assert!(admitted <= ceiling, "{admitted} > {ceiling}");
        assert!(admitted >= ceiling - 4, "the budget is spent, not hoarded: {admitted}");
        assert_eq!(admitted, far_admitted);
        assert!(farthest_admitted <= cutoff, "nearest only: farthest heard was {farthest_admitted} m");
        // Fewer walkers than the cutoff rank: everyone is a candidate.
        assert_eq!(hear_cutoff(&mut [12.0, 3.0]), f32::INFINITY);
        assert_eq!(hear_cutoff(&mut []), f32::INFINITY);
        // Close steps bypass the budget even when it is empty; beyond the cutoff nothing is heard.
        let mut empty = StepBudget { tokens: 0.0 };
        assert!(empty.admit(CLOSE_M - 0.1, 2.0));
        assert!(!empty.admit(CLOSE_M + 0.1, 20.0));
        empty.refill(1.0 / OTHERS_PER_S);
        assert!(!empty.admit(10.0, 8.0), "not one of the nearest walkers");
        assert!(empty.admit(7.0, 8.0));
        assert!(!empty.admit(7.0, 8.0), "the token is spent");
    }

    /// World positions drive the same detector: a foot held in place while the body walks, then
    /// carried forward, then held again.
    #[test]
    fn plant_detector_from_positions() {
        let mut p = FootPlant::default();
        let dt = 1.0 / 60.0;
        let mut x = 0.0f32;
        let mut strikes = 0;
        for _ in 0..3 {
            for _ in 0..20 {
                if p.update(Vec3::new(x, 0.0, 0.0), 1.5, dt) {
                    strikes += 1;
                }
            }
            for _ in 0..20 {
                x += 3.0 * dt;
                if p.update(Vec3::new(x, 0.08, 0.0), 1.5, dt) {
                    strikes += 1;
                }
            }
        }
        // Each carry ends with the foot held: one strike per cycle (the first hold has no prior swing).
        assert_eq!(strikes, 2);
        p.reset();
        assert!(!p.update(Vec3::new(99.0, 0.0, 0.0), 1.5, dt), "the first sample after a reset is never a strike");
    }

    #[test]
    fn female_names() {
        assert!(name_reads_female("T3StudentSlytherinFemale3"));
        assert!(name_reads_female("GenericSlytherinPrefectGirl#2"));
        assert!(!name_reads_female("GenericSlytherinPrefectBoy#2"));
        assert!(!name_reads_female("T3StudentHufflepuffMale1"));
    }

    #[test]
    fn step_jitter_is_small_and_varies() {
        let e = World::new().spawn_empty().id();
        let mut seen = HashSet::new();
        for s in 0..32 {
            let j = step_jitter_db(e, s);
            assert!((-2.0..=0.0).contains(&j), "{j}");
            seen.insert((j * 100.0) as i32);
        }
        assert!(seen.len() > 8);
    }

    /// Overlapping-queries rule: the system initialises in a world (bodies vs. their visual
    /// children, remote data, bones).
    #[test]
    fn footsteps_initialises() {
        use bevy::ecs::system::IntoSystem;
        let mut w = World::new();
        w.init_resource::<Messages<SfxEvent>>();
        w.init_resource::<Time>();
        let mut s = IntoSystem::into_system(footsteps);
        s.initialize(&mut w);
    }

    /// Only roots are walkers: a body with a `CharacterVisual` child carrying the same `Locomotion`
    /// yields one tracker, not two.
    #[test]
    fn one_tracker_per_body() {
        let mut world = World::new();
        let w = &mut world;
        let body = w.spawn((LocalPlayer, Locomotion { grounded: true, ground_speed: 1.5, ..Locomotion::IDLE }, Transform::default(), Visibility::default())).id();
        let visual = w.spawn((CharacterVisual, Locomotion { grounded: true, ground_speed: 1.5, ..Locomotion::IDLE }, Transform::default(), Visibility::default(), ChildOf(body))).id();
        let rig = w.spawn((Locomotion { grounded: true, ground_speed: 1.5, ..Locomotion::IDLE }, Transform::default(), Visibility::default(), ChildOf(visual))).id();
        w.spawn((Camera3d::default(), Transform::default()));
        // No `Sfx` resource: the system returns before touching anything, so insert trackers by
        // running the filter logic the same way the system does.
        let mut q = w.query_filtered::<Entity, (With<Locomotion>, Without<ChildOf>, Without<CharacterVisual>)>();
        let roots: Vec<Entity> = q.iter(w).collect();
        assert_eq!(roots, vec![body]);
        assert!(!roots.contains(&visual) && !roots.contains(&rig));
    }
}
