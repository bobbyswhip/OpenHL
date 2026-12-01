//! HL's `MultiFX2` stage lifetimes (spell-fidelity pass, 2026-10-15).
//!
//! HL plays a spell stage (`PrepMuzzleFX2`, `MuzzleFX2`, `ProjectileFiredFX2`, `HitActorFX2`,
//! `AffectTargetFX2`, ...) as one *activation* of its bundles, and deactivates it when the stage
//! ends: the next stage starts, the tool ends, the bolt lands, the target's status ends. Bundles
//! marked `bIgnoreDeactivate` play out on their own. The rest are deactivated: their emitters stop
//! spawning and finish, after `MultiFX2End_Fadeout` when they have one, and
//! `MultiFX2End_NiagraVfx` plays its system where they ended. Their looping sounds stop.
//!
//! Before this, we never deactivated an attached stage. HL's looping bundles then rode the caster
//! for the 30 s follow cap: Levioso's `PrepRibbon_V3`, Accio's `ReelInBeam`, Levioso's
//! `SpellBeamV2`, and `AccioTarget` on the victim. The two beams also drew from the wand to the
//! world origin, because nothing set their `User.TargetLOC` (HL's `FXUpdate_BeamTargetAttach`).
//!
//! - [`StageRun`]: one activation (spell, stage, anchor), with its member [`Effect`]s ([`InRun`]).
//! - [`StageCmd`]: what [`super::play_impl`] asks of the runs. `EndPrep` ends the caster's prep
//!   when it fires, and `LinkBolt` ties the caster's `Muzzle` / `ProjectileFired` to the bolt.
//! - [`SpellStatusFx`]: the gameplay hook that starts or stops a spell's status on a target.
//!
//! `OPENHL_SPELLVFX_STAGE_LIFETIME=0` turns all of it off (the old behaviour).

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use shared::combat::Spell;

use super::{Effect, LoadedSystem, Library, Stage, from_ue, to_ue};

/// `OPENHL_SPELLVFX_STAGE_LIFETIME=0` disables stage runs (no prep / tool-end deactivation, no
/// beam targets, no status runs).
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_STAGE_LIFETIME").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_SPELLVFX_OWNER_END=0` keeps a run (and the shield VFX in `net::combat`) going after
/// its owner's body is gone; on by default (render-149 orphaned shield / status).
pub fn owner_end_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_OWNER_END").is_ok_and(|v| v.trim() == "0"))
}

/// A prep that never fired (an interrupted cast) ends this long after it started (s).
pub const PREP_MAX_S: f32 = 1.5;
/// A fire ends the prep at once, but never before this (s): a remote cast plays its prep and
/// muzzle on the same frame, and a prep deactivated at spawn would never be seen.
pub const PREP_MIN_S: f32 = 0.25;
/// The tool ends this long after a stage that is not tied to a bolt (s).
pub const TOOL_END_S: f32 = 1.5;
/// A bolt-linked stage (`Muzzle`, `ProjectileFired` beam) with no bolt yet ends this late (s).
pub const UNLINKED_END_S: f32 = 4.0;
/// A status with no end time is cut here at the latest (s).
pub const STATUS_CAP_S: f32 = 30.0;
/// A hit status on a body (an attached `HitActor` bundle) for spells without an effect duration.
pub const HIT_STATUS_S: f32 = 3.0;
/// A `LinkBolt` looks for its runs this long before it gives up (s).
const LINK_WAIT_S: f32 = 0.5;
/// How close the bolt's origin must be to the run's anchor (m).
const LINK_REACH_M: f32 = 3.0;
/// A hit counts as "the bolt hit something" within this distance (m) and time (s) of its end.
const HIT_NEAR_M: f32 = 3.0;
const HIT_RECENT_S: f32 = 0.6;
/// HL's actor-extents read (`NiagaraPropertyActorExtents`, `User.TargetSizeWS`) for a human
/// body, UE cm (full extent).
pub const BODY_EXTENT_CM: [f32; 3] = [70.0, 70.0, 180.0];

/// How long a hit or status keeps `spell`'s effects on a body (s): its gameplay effect's
/// duration, else [`HIT_STATUS_S`].
pub fn status_secs(spell: Spell) -> f32 {
    use shared::combat::Effect as E;
    let s = match spell.def().effect {
        E::Stun { secs } | E::Disarm { secs } | E::Lift { secs, .. } | E::Pull { secs, .. } | E::Push { secs, .. } | E::Slow { secs } | E::Stealth { secs } => secs,
        _ => HIT_STATUS_S,
    };
    s.clamp(0.3, STATUS_CAP_S)
}

/// When a stage's run deactivates on its own (age, s), before anything ends it.
pub fn default_deactivate(stage: Stage, spell: Option<Spell>) -> Option<f32> {
    match stage {
        Stage::PrepMuzzle => Some(PREP_MAX_S),
        // Accio's reel-in hold lasts the pull (its target's `Pulled`).
        Stage::ChargingMuzzle => Some(spell.map_or(PREP_MAX_S, status_secs)),
        // Bolt-linked until a bolt claims them (`LinkBolt`); a cone or self cast never has one.
        Stage::Muzzle | Stage::ProjectileFired => Some(if spell.is_some_and(|s| matches!(s.def().delivery, shared::combat::Delivery::Projectile { .. })) { UNLINKED_END_S } else { TOOL_END_S }),
        Stage::Flame | Stage::Hit | Stage::EndMuzzle => Some(TOOL_END_S),
        // Ended by `FreezeFor` / its own animation.
        Stage::Frozen | Stage::BreakoutFrozen => None,
        // Protego is held by its own code (`ProtegoOf`, `Sustain`).
        Stage::ProtegoActivate | Stage::ProtegoNormal | Stage::ProtegoFailed | Stage::ProtegoPerfect | Stage::ProtegoMuzzle => None,
        Stage::HitActor | Stage::HitTerrain | Stage::HitBlocked | Stage::HitDeflected | Stage::FizzleOut | Stage::Explosion | Stage::DestroyedPiece => Some(spell.map_or(HIT_STATUS_S, status_secs)),
        Stage::AffectTarget | Stage::Status => Some(STATUS_CAP_S),
        Stage::Projectile => None,
    }
}

/// One HL stage activation.
#[derive(Component, Debug, Clone)]
pub struct StageRun {
    /// Spell chain key ([`super::spell_key`]).
    pub key: String,
    pub spell: Option<Spell>,
    pub stage: Stage,
    /// The caster's wand / the body it plays on.
    pub anchor: Option<Entity>,
    /// Wwise game object of its sounds ([`crate::sfx::SfxEvent::obj`]).
    pub obj: u64,
    /// Its sounds (event ids): looping ones stop when it deactivates.
    pub events: Vec<u32>,
    pub age: f32,
    pub deactivate_at: Option<f32>,
    pub deactivated: bool,
    /// The bolt its beam / muzzle is tied to.
    pub bolt: Option<Entity>,
    /// Where a beam ends (world, m): the bolt, then the body it hit.
    pub beam_end: Option<Vec3>,
    /// The body a beam holds on after its bolt hit.
    pub held_on: Option<Entity>,
    /// Started by [`SpellStatusFx`].
    pub status: bool,
}

impl StageRun {
    pub fn new(key: &str, spell: Option<Spell>, stage: Stage, anchor: Option<Entity>, obj: u64, events: Vec<u32>) -> Self {
        StageRun { key: key.to_owned(), spell, stage, anchor, obj, events, age: 0.0, deactivate_at: default_deactivate(stage, spell), deactivated: false, bolt: None, beam_end: None, held_on: None, status: false }
    }
}

/// An effect of a [`StageRun`] with its bundle's end rules.
#[derive(Component, Clone)]
pub struct InRun {
    pub run: Entity,
    pub ignore_deactivate: bool,
    pub fade_out: Option<f32>,
    pub end_system: Option<Arc<LoadedSystem>>,
}

/// An effect fading out (HL `MultiFX2End_Fadeout`): deactivated at `stop_at` (its age).
#[derive(Component, Clone, Copy, Debug)]
pub struct Ending {
    pub start: f32,
    pub stop_at: f32,
}

/// What [`super::play_impl`] asks of the live runs (one-shot command entities).
#[derive(Component, Clone, Debug)]
pub enum StageCmd {
    /// The caster fired: its prep ends (HL deactivates `PrepMuzzleFX2`).
    EndPrep { key: String, anchor: Entity },
    /// A bolt of `key` left from `origin`: the caster's newest unlinked `Muzzle` /
    /// `ProjectileFired` runs end with it.
    LinkBolt { key: String, bolt: Entity, origin: Vec3, waited: f32 },
}

/// A spell hit on a body (for beams that hold on their target).
#[derive(Component, Clone, Debug)]
pub struct HitMark {
    pub key: String,
    pub pos: Vec3,
    pub body: Option<Entity>,
    pub age: f32,
}

/// Gameplay hook (docs in `scratch/research/spell-interfaces.md`): start (`on`) or stop a spell's
/// status VFX + sounds on `target` (a body entity). `secs` ends it on its own.
#[derive(Message, Clone, Copy, Debug, PartialEq)]
pub struct SpellStatusFx {
    pub target: Entity,
    pub spell: Spell,
    pub on: bool,
    pub secs: Option<f32>,
    /// Multiplayer parity: the status's shared seed ([`super::status_seed`]: the body, the spell and
    /// the tick it began, the same on every client); `None`: random.
    pub seed: Option<u64>,
    /// How long the status has already been on (s): a late joiner's view of a body that was lifted
    /// a while ago starts at that point of the stage ([`super::PlayScope::elapsed`]), not its intro.
    pub elapsed: f32,
}

impl SpellStatusFx {
    /// A start (`secs` left) with no shared seed or elapsed time.
    pub fn start(target: Entity, spell: Spell, secs: Option<f32>) -> Self {
        SpellStatusFx { target, spell, on: true, secs, seed: None, elapsed: 0.0 }
    }
    /// A stop.
    pub fn stop(target: Entity, spell: Spell) -> Self {
        SpellStatusFx { target, spell, on: false, secs: None, seed: None, elapsed: 0.0 }
    }
}

pub(super) fn build(app: &mut App) {
    app.add_message::<SpellStatusFx>().add_systems(Update, status_fx);
}

/// Niagara's `true` (`FNiagaraBool::True` = -1).
const NIAGARA_TRUE: [u8; 4] = (-1i32).to_le_bytes();

fn has_user(fx: &Effect, name: &str) -> bool {
    fx.sys.compiled.system.user.offset(name).is_some()
}

fn f32s(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

/// Begins ending one member effect (HL deactivating its bundle).
fn end_effect(commands: &mut Commands, e: Entity, fx: &mut Effect, inr: &InRun, lib: Option<&Library>) {
    if inr.ignore_deactivate || fx.stopping {
        return;
    }
    // The systems' own fade switches (`User.FadeOut` + `User.FadeDuration`: Accio's reel-in beam,
    // Levioso's beams), else the bundle's fade on `User.Alpha`.
    if has_user(fx, "User.FadeOut") {
        fx.user_set.push(("User.FadeOut".into(), NIAGARA_TRUE.to_vec()));
        if let Some(f) = inr.fade_out.filter(|_| has_user(fx, "User.FadeDuration")) {
            fx.user_set.push(("User.FadeDuration".into(), f32s(&[f])));
        }
    }
    match inr.fade_out.filter(|f| *f > 0.0) {
        Some(f) => {
            commands.entity(e).try_insert(Ending { start: fx.age, stop_at: fx.age + f });
        }
        None => fx.stopping = true,
    }
    if let (Some(end), Some(lib)) = (&inr.end_system, lib) {
        super::spawn_world_system(commands, lib, end, from_ue(fx.owner.position), Vec3::Y);
    }
}

/// Runs [`StageCmd`]s, ties beams to bolts, ends runs when due, fades ending effects, and
/// cleans up. In `PostUpdate` before the effects step (they read what this sets).
#[allow(clippy::type_complexity)]
pub(super) fn stage_runs(
    mut commands: Commands,
    time: Res<Time>,
    lib: Option<Res<Library>>,
    mut runs: Query<(Entity, &mut StageRun)>,
    mut cmds: Query<(Entity, &mut StageCmd)>,
    mut hits: Query<(Entity, &mut HitMark)>,
    mut effects: Query<(Entity, &mut Effect, &InRun, Option<&Ending>)>,
    gts: Query<&GlobalTransform>,
    mut stops: MessageWriter<crate::sfx::SfxStop>,
) {
    let dt = time.delta_secs();
    let lib = lib.as_deref().filter(|l| l.ready());
    // Hit marks age out.
    for (e, mut h) in &mut hits {
        h.age += dt;
        if h.age > HIT_RECENT_S {
            commands.entity(e).try_despawn();
        }
    }
    // 1. Commands.
    for (ce, mut cmd) in &mut cmds {
        match &mut *cmd {
            StageCmd::EndPrep { key, anchor } => {
                for (_, mut r) in &mut runs {
                    if r.stage == Stage::PrepMuzzle && !r.deactivated && r.anchor == Some(*anchor) && r.key == *key {
                        let at = r.age.max(PREP_MIN_S);
                        r.deactivate_at = Some(r.deactivate_at.map_or(at, |d| d.min(at)));
                    }
                }
                commands.entity(ce).try_despawn();
            }
            StageCmd::LinkBolt { key, bolt, origin, waited } => {
                let mut linked = 0;
                // The nearest caster's runs (one anchor), newest first.
                let near: Option<Entity> = runs
                    .iter()
                    .filter(|(_, r)| matches!(r.stage, Stage::Muzzle | Stage::ProjectileFired) && r.bolt.is_none() && !r.deactivated && r.age < 1.5 && r.key == *key)
                    .filter_map(|(_, r)| r.anchor.and_then(|a| gts.get(a).ok()).map(|g| (r.anchor, g.translation().distance(*origin))))
                    .filter(|(_, d)| *d <= LINK_REACH_M)
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                    .and_then(|(a, _)| a);
                if let Some(anchor) = near {
                    for (_, mut r) in &mut runs {
                        if matches!(r.stage, Stage::Muzzle | Stage::ProjectileFired) && r.bolt.is_none() && !r.deactivated && r.age < 1.5 && r.key == *key && r.anchor == Some(anchor) {
                            r.bolt = Some(*bolt);
                            r.deactivate_at = None;
                            linked += 1;
                        }
                    }
                }
                *waited += dt;
                if linked > 0 || *waited > LINK_WAIT_S {
                    commands.entity(ce).try_despawn();
                }
            }
        }
    }
    // 2. Bolts, beams, deactivation.
    let mut beam_ends: HashMap<Entity, Vec3> = HashMap::new();
    let mut ending_runs: Vec<Entity> = vec![];
    for (re, mut r) in &mut runs {
        r.age += dt;
        if let Some(b) = r.bolt {
            match gts.get(b) {
                Ok(g) => r.beam_end = Some(g.translation()),
                Err(_) => {
                    // The bolt ended. A hit near its end holds the stage on the body for the
                    // spell's effect time (Accio's pull, Levioso's lift); else it ends now.
                    r.bolt = None;
                    let end = r.beam_end;
                    let hit = end.and_then(|p| hits.iter().filter(|(_, h)| h.key == r.key && h.pos.distance(p) <= HIT_NEAR_M).min_by(|a, b| a.1.age.total_cmp(&b.1.age)).map(|(_, h)| h.body));
                    match hit {
                        Some(body) => {
                            r.held_on = body;
                            let hold = r.spell.map_or(0.0, status_secs);
                            r.deactivate_at = Some(r.age + hold);
                        }
                        None => r.deactivate_at = Some(r.age),
                    }
                }
            }
        }
        if let Some(b) = r.held_on {
            match gts.get(b) {
                Ok(g) => r.beam_end = Some(g.translation()),
                Err(_) => r.held_on = None,
            }
        }
        if let Some(p) = r.beam_end {
            beam_ends.insert(re, p);
        }
        // A run whose owner is gone (despawned, out of interest range, removed by `/killenemies`)
        // ends now: its status / hit effects and looping sounds never outlive the body (render-149:
        // a status run otherwise waited out STATUS_CAP_S). `OPENHL_SPELLVFX_OWNER_END=0`: old rule.
        if !r.deactivated && owner_end_enabled() && r.anchor.is_some_and(|a| gts.get(a).is_err()) {
            r.deactivate_at = Some(r.age);
        }
        if !r.deactivated && r.deactivate_at.is_some_and(|d| r.age >= d) {
            r.deactivated = true;
            ending_runs.push(re);
            // Its looping sounds stop (HL's tool end posts the stop events; `bIgnoreDeactivate`
            // one-shots keep their tails).
            if !r.events.is_empty() {
                stops.write(crate::sfx::SfxStop { obj: r.obj, events: r.events.clone(), loops_only: true, fade_ms: 300 });
            }
        }
    }
    // 3. Members: beam targets, deactivation, fades.
    let mut alive: HashMap<Entity, usize> = HashMap::new();
    for (e, mut fx, inr, ending) in &mut effects {
        *alive.entry(inr.run).or_default() += 1;
        if let Some(p) = beam_ends.get(&inr.run) {
            let ue = to_ue(*p);
            for n in ["User.TargetLOC", "User.TargetLoc"] {
                if has_user(&fx, n) {
                    fx.user_set.push((n.into(), f32s(&ue)));
                }
            }
        }
        let run_gone = runs.get(inr.run).is_err();
        if ending_runs.contains(&inr.run) || (run_gone && !fx.stopping && ending.is_none()) {
            end_effect(&mut commands, e, &mut fx, inr, lib);
        }
        if let Some(en) = ending {
            let span = (en.stop_at - en.start).max(1e-3);
            if has_user(&fx, "User.Alpha") && !has_user(&fx, "User.FadeOut") {
                let a = (1.0 - (fx.age - en.start) / span).clamp(0.0, 1.0);
                fx.user_set.push(("User.Alpha".into(), f32s(&[a])));
            }
            if fx.age >= en.stop_at {
                fx.stopping = true;
                commands.entity(e).try_remove::<Ending>();
            }
        }
    }
    // 4. Runs with nothing left to end.
    for (re, r) in &runs {
        let members = alive.get(&re).copied().unwrap_or(0);
        // A world object's status (Levioso's 60 s float) may run past the body cap.
        let cap = r.deactivate_at.unwrap_or(0.0).max(STATUS_CAP_S).min(super::OBJECT_MAX_AGE);
        if (r.deactivated && members == 0) || r.age > cap + 5.0 {
            commands.entity(re).try_despawn();
        }
    }
}

/// `OPENHL_STATUS_FX_HOLD=0`: statuses that arrive before the spell library is ready are dropped.
fn status_hold_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_STATUS_FX_HOLD").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_STATUS_FX_REFRESH=0`: a status start always plays a new copy of its stages, even over a
/// live one of the same spell on the same body (before 2026-10-19).
fn refresh_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_STATUS_FX_REFRESH").is_ok_and(|v| v.trim() == "0"))
}

/// Statuses held while the library loads: a stop cancels the held start of the same spell on the
/// same body (nothing to play), at most [`STATUS_HOLD_MAX`] kept.
const STATUS_HOLD_MAX: usize = 256;

fn hold_status(pending: &mut Vec<SpellStatusFx>, new: impl Iterator<Item = SpellStatusFx>) {
    for m in new {
        if !m.on
            && let Some(i) = pending.iter().rposition(|p| p.on && p.target == m.target && p.spell == m.spell)
        {
            pending.remove(i);
            continue;
        }
        if pending.len() < STATUS_HOLD_MAX {
            pending.push(m);
        }
    }
}

/// [`SpellStatusFx`]: plays / ends a spell's status stages on a body.
fn status_fx(
    mut commands: Commands,
    mut msgs: MessageReader<SpellStatusFx>,
    lib: Option<Res<Library>>,
    gts: Query<&GlobalTransform>,
    mut runs: Query<&mut StageRun>,
    mut freezes: Query<(&super::OnBody, &mut super::FreezeFor)>,
    mut sfx: MessageWriter<crate::sfx::SfxEvent>,
    mut pending: Local<Vec<SpellStatusFx>>,
    classes: Query<&crate::net::status::HitClass>,
) {
    let Some(lib) = lib.filter(|l| l.ready()) else {
        // The library loads on first use, so a status that starts before it is ready (the first
        // Disillusionment of a session, a first Glacius) was dropped for good and its body never
        // got its effect (sfxfix run A, 2026-10-15). Keep it until the library is ready; a status
        // that ends meanwhile cancels its start. `OPENHL_STATUS_FX_HOLD=0`: drop them (the RC path).
        if status_hold_enabled() {
            hold_status(&mut pending, msgs.read().copied());
        } else {
            msgs.clear();
        }
        return;
    };
    let held = std::mem::take(&mut *pending);
    // (body, chain key, stage) started this frame: their runs are not queryable until the commands apply.
    let mut started: Vec<(Entity, &'static str, Stage)> = vec![];
    for m in held.iter().chain(msgs.read()) {
        let key = super::spell_key(m.spell);
        // Every client plays it from the same seed, as far in as it already is.
        let _scope = super::scope(m.seed, m.elapsed, None);
        if m.on {
            let Ok(t) = gts.get(m.target) else { continue };
            let pos = t.translation();
            let fwd = t.forward().as_vec3();
            // HL's per-class systems (Glacius' ice per enemy kind, `FXFilter_IsValidClass`).
            let ctx = classes.get(m.target).ok().map(super::TargetCtx::of);
            if m.spell == Spell::Glacius {
                for e in super::play_on_body_ctx(&mut commands, &lib, Some(m.spell), Stage::Frozen, pos, fwd, m.target, ctx, Some(&mut sfx), true).effects {
                    // `FreezeFor` counts the effect's age, which starts `elapsed` in when it catches up.
                    let ahead = if super::catchup_enabled() { m.elapsed.min(super::CATCHUP_MAX_S) } else { 0.0 };
                    commands.entity(e).try_insert(super::FreezeFor { spell: m.spell, secs: m.secs.unwrap_or(STATUS_CAP_S) + ahead });
                }
                continue;
            }
            for stage in [Stage::Status, Stage::AffectTarget] {
                // HL re-applying a condition refreshes it: a live status run of the same spell
                // stage on this body is extended instead of a second copy being played (a hit's
                // Confringo attachment, then its burning status).
                if refresh_enabled() {
                    if started.contains(&(m.target, key, stage)) {
                        continue;
                    }
                    if let Some(mut r) = runs.iter_mut().find(|r| r.anchor == Some(m.target) && r.key == key && r.stage == stage && r.status && !r.deactivated) {
                        let until = r.age + m.secs.unwrap_or(STATUS_CAP_S).min(STATUS_CAP_S);
                        r.deactivate_at = Some(r.deactivate_at.map_or(until, |d| d.max(until)));
                        continue;
                    }
                }
                super::play_status(&mut commands, &lib, m.spell, stage, pos, fwd, m.target, m.secs, ctx.clone(), &mut sfx);
                started.push((m.target, key, stage));
            }
        } else {
            for mut r in &mut runs {
                if r.anchor == Some(m.target) && r.key == key && !r.deactivated && (r.status || matches!(r.stage, Stage::HitActor | Stage::Frozen)) {
                    r.deactivate_at = Some(r.age);
                }
            }
            if m.spell == Spell::Glacius {
                for (b, mut f) in &mut freezes {
                    if b.0 == m.target {
                        f.secs = 0.0;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every stage gets an end rule: preps end on their own after [`PREP_MAX_S`], projectile
    /// muzzles wait for a bolt, cones end with the tool, body hits last the spell's effect.
    #[test]
    fn default_deactivation_per_stage() {
        assert_eq!(default_deactivate(Stage::PrepMuzzle, Some(Spell::Levioso)), Some(PREP_MAX_S));
        assert_eq!(default_deactivate(Stage::ProjectileFired, Some(Spell::Accio)), Some(UNLINKED_END_S));
        assert_eq!(default_deactivate(Stage::Muzzle, Some(Spell::Incendio)), Some(TOOL_END_S), "a cone has no bolt");
        assert_eq!(default_deactivate(Stage::Flame, Some(Spell::Incendio)), Some(TOOL_END_S));
        assert_eq!(default_deactivate(Stage::Frozen, Some(Spell::Glacius)), None, "FreezeFor ends it");
        assert_eq!(default_deactivate(Stage::HitActor, Some(Spell::Accio)), Some(status_secs(Spell::Accio)));
        assert_eq!(default_deactivate(Stage::HitActor, Some(Spell::Stupefy)), Some(status_secs(Spell::Stupefy)));
        assert_eq!(default_deactivate(Stage::AffectTarget, None), Some(STATUS_CAP_S));
        assert!(status_secs(Spell::BasicCast) > 0.0 && status_secs(Spell::BasicCast) <= STATUS_CAP_S);
    }

    /// Statuses that arrive before the library is ready are held; a stop cancels the held start
    /// of the same spell on the same body, other bodies and spells are kept.
    #[test]
    fn holds_statuses_until_the_library_is_ready() {
        let (a, b) = (Entity::from_bits(1 << 32 | 7), Entity::from_bits(1 << 32 | 9));
        let fx = |target, spell, on| if on { SpellStatusFx::start(target, spell, None) } else { SpellStatusFx::stop(target, spell) };
        let mut held = Vec::new();
        hold_status(&mut held, [fx(a, Spell::Disillusionment, true), fx(b, Spell::Glacius, true)].into_iter());
        assert_eq!(held.len(), 2);
        hold_status(&mut held, [fx(b, Spell::Glacius, false)].into_iter());
        assert_eq!(held, vec![fx(a, Spell::Disillusionment, true)], "the ended freeze is not replayed");
        hold_status(&mut held, [fx(a, Spell::Glacius, false)].into_iter());
        assert_eq!(held.len(), 2, "a stop with no held start is kept");
        hold_status(&mut held, (0..STATUS_HOLD_MAX + 10).map(|_| fx(b, Spell::Levioso, true)));
        assert_eq!(held.len(), STATUS_HOLD_MAX);
    }

    /// The run systems initialise next to the effect step (B0001 query conflicts).
    #[test]
    fn stage_runs_initialise_in_a_world() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_message::<crate::sfx::SfxStop>().add_message::<crate::sfx::SfxEvent>().add_message::<SpellStatusFx>();
        app.init_resource::<super::super::SimStats>();
        app.add_systems(PostUpdate, (stage_runs, super::super::step_effects).chain()).add_systems(Update, status_fx);
        app.world_mut().spawn(StageCmd::EndPrep { key: "Levioso".into(), anchor: Entity::PLACEHOLDER });
        app.world_mut().spawn(StageRun::new("Levioso", Some(Spell::Levioso), Stage::PrepMuzzle, Some(Entity::PLACEHOLDER), 1, vec![]));
        app.update();
        app.update();
    }

    /// A prep run ends when its caster fires (never before [`PREP_MIN_S`]); another caster's
    /// prep is untouched; a run with no members is cleaned up once deactivated.
    #[test]
    fn end_prep_deactivates_only_that_casters_prep() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_message::<crate::sfx::SfxStop>();
        app.add_systems(Update, stage_runs);
        let wand = app.world_mut().spawn(GlobalTransform::default()).id();
        let other = app.world_mut().spawn(GlobalTransform::default()).id();
        let mine = app.world_mut().spawn(StageRun::new("Levioso", Some(Spell::Levioso), Stage::PrepMuzzle, Some(wand), 1, vec![7])).id();
        let theirs = app.world_mut().spawn(StageRun::new("Levioso", Some(Spell::Levioso), Stage::PrepMuzzle, Some(other), 2, vec![])).id();
        app.world_mut().spawn(StageCmd::EndPrep { key: "Levioso".into(), anchor: wand });
        app.update();
        let r = app.world().get::<StageRun>(mine).expect("mine");
        assert_eq!(r.deactivate_at, Some(PREP_MIN_S), "a fresh prep is held to PREP_MIN_S");
        assert_eq!(app.world().get::<StageRun>(theirs).expect("theirs").deactivate_at, Some(PREP_MAX_S));
        // Past PREP_MIN_S it deactivates, stops its loops, and (no members) is despawned.
        app.world_mut().get_mut::<StageRun>(mine).unwrap().age = PREP_MIN_S + 0.01;
        app.update();
        app.update();
        assert!(app.world().get::<StageRun>(mine).is_none(), "ended and cleaned up");
        assert!(app.world().get::<StageRun>(theirs).is_some());
    }

    /// render-149: a status run on a body that is despawned (`/killenemies`) ends at once and
    /// stops its loops; a run on a live body keeps its own end time.
    #[test]
    fn run_ends_when_its_body_is_gone() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_message::<crate::sfx::SfxStop>();
        app.add_systems(Update, stage_runs);
        let body = app.world_mut().spawn(GlobalTransform::default()).id();
        let live = app.world_mut().spawn(GlobalTransform::default()).id();
        let gone = app.world_mut().spawn(StageRun::new("Levioso", Some(Spell::Levioso), Stage::AffectTarget, Some(body), 1, vec![9])).id();
        let kept = app.world_mut().spawn(StageRun::new("Levioso", Some(Spell::Levioso), Stage::AffectTarget, Some(live), 2, vec![9])).id();
        app.update();
        assert!(!app.world().get::<StageRun>(gone).unwrap().deactivated);
        app.world_mut().despawn(body);
        app.update();
        if owner_end_enabled() {
            // Deactivated (then, with no members, cleaned up).
            assert!(app.world().get::<StageRun>(gone).is_none_or(|r| r.deactivated), "the run ends with its body");
        }
        let k = app.world().get::<StageRun>(kept).unwrap();
        assert!(!k.deactivated && k.deactivate_at == Some(STATUS_CAP_S), "a live body's run is untouched");
    }

    /// A bolt claims the nearest caster's muzzle / beam runs; when the bolt is gone with a hit
    /// near its end, the beam holds on the body for the spell's effect time.
    #[test]
    fn bolt_links_and_holds_on_a_hit() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_message::<crate::sfx::SfxStop>();
        app.add_systems(Update, stage_runs);
        let wand = app.world_mut().spawn(GlobalTransform::from_xyz(0.0, 1.5, 0.0)).id();
        let far_wand = app.world_mut().spawn(GlobalTransform::from_xyz(30.0, 1.5, 0.0)).id();
        let bolt = app.world_mut().spawn(GlobalTransform::from_xyz(0.5, 1.5, -2.0)).id();
        let body = app.world_mut().spawn(GlobalTransform::from_xyz(0.5, 1.0, -10.0)).id();
        let beam = app.world_mut().spawn(StageRun::new("Accio", Some(Spell::Accio), Stage::ProjectileFired, Some(wand), 1, vec![])).id();
        let other = app.world_mut().spawn(StageRun::new("Accio", Some(Spell::Accio), Stage::ProjectileFired, Some(far_wand), 2, vec![])).id();
        app.world_mut().spawn(StageCmd::LinkBolt { key: "Accio".into(), bolt, origin: Vec3::new(0.2, 1.5, 0.0), waited: 0.0 });
        app.update();
        let r = app.world().get::<StageRun>(beam).unwrap();
        assert_eq!(r.bolt, Some(bolt));
        assert_eq!(r.deactivate_at, None, "lives as long as the bolt");
        assert!(app.world().get::<StageRun>(other).unwrap().bolt.is_none(), "the far caster's beam is not claimed");
        app.update();
        assert!(app.world().get::<StageRun>(beam).unwrap().beam_end.is_some_and(|p| p.distance(Vec3::new(0.5, 1.5, -2.0)) < 1e-4), "beam end on the bolt");
        // The bolt lands on the body.
        app.world_mut().entity_mut(bolt).insert(GlobalTransform::from_xyz(0.5, 1.2, -9.5));
        app.update();
        app.world_mut().spawn(HitMark { key: "Accio".into(), pos: Vec3::new(0.5, 1.2, -9.6), body: Some(body), age: 0.0 });
        app.world_mut().despawn(bolt);
        app.update();
        let r = app.world().get::<StageRun>(beam).unwrap();
        assert_eq!(r.held_on, Some(body));
        assert!(r.deactivate_at.is_some_and(|d| (d - r.age - status_secs(Spell::Accio)).abs() < 0.05), "{:?} at {}", r.deactivate_at, r.age);
        app.update();
        assert!(app.world().get::<StageRun>(beam).unwrap().beam_end.is_some_and(|p| p.distance(Vec3::new(0.5, 1.0, -10.0)) < 1e-4), "beam end on the body");
    }
}
