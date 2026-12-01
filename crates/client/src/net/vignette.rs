//! World-event vignettes on the client (docs/design/polish-ledger.md "World life"): plays the solved SceneRig timeline
//! (`hlassets::export::scenerig::Timeline`, file `scenerigs.json`, written by the server on first start) on the
//! replicated actors the server spawned for one run (`shared::vignette::VignetteActor`).
//!
//! Everything is a pure function of `(timeline, render tick - start tick)`, so every player sees the same moment and a
//! late joiner drops straight into the running scene (animation clips restart from their beginning, see ledger):
//! - the actor's animation actions, by start time, become `AnimOverlay::hold` of the generated animset (`a<i>`, see
//!   `scenerig_probe --emit`),
//! - `Hide` / fade-out spans scale the visual to nothing, `Transform` curves offset it from the replicated root.

use std::collections::HashMap;

use bevy::prelude::*;
use hlassets::export::scenerig::{Action, Key, Timeline};
use shared::{movement::TICK_HZ, vignette::VignetteActor};

use super::{RenderTick, creatures::CreatureVisual};
use crate::{
    anim::{AnimOverlay, OverlaySeek},
    sfx::{SfxEvent, SfxTarget},
    spellvfx::{Library, StopEffect, play_system},
};

/// Wwise ambience of the Blueprint half of an event (not in the SceneRig): (table event, bank, search keyword, event, seconds
/// after the rig's start). `AVM_*` in a rig is HL's music stinger and is skipped.
const EVENT_AUDIO: &[(&str, &str, &str, &str, f32)] = &[("WE_DUGBOG_VS_DEER", "world_events_dugbog_eat_deer_akb", "dugbog_eat_deer", "Dugbog_Eat_Deer", 1.77)];

/// Niagara systems the solved timelines play (loaded with the spell library via `worldfx`'s `EXTRA_SYSTEMS` hook).
/// The engine's smoke / steam (`VFX_NS_HogwartsExpress`), followed along on each Express engine.
const EXPRESS_SMOKE: &str = "/Game/VFX/World_Events/Hogwarts_Express/VFX_NS_HogwartsExpress";

pub fn fx_systems() -> Vec<String> {
    let load = || -> Option<Vec<Timeline>> {
        let install = hlassets::locate::find_install().ok()?;
        let rt = hlassets::export::world::rt_dir(&hlassets::locate::cache_dir(&install.build_id).ok()?).ok()?;
        hlassets::export::scenerig::load_cached(&rt.join("scenerigs.json"))
    };
    let mut v: Vec<String> = load()
        .unwrap_or_default()
        .iter()
        .flat_map(|t| t.actors.iter().flat_map(|a| a.actions.iter()))
        .filter_map(|a| match a {
            Action::Fx { system, .. } if !system.is_empty() => Some(system.clone()),
            _ => None,
        })
        .collect();
    v.push(EXPRESS_SMOKE.to_owned());
    v.sort();
    v.dedup();
    v
}

/// Per actor: which Fx actions have fired (by index in the actor's action list) and their effect entities.
#[derive(Default)]
struct FxState {
    fired: HashMap<(Entity, usize), Vec<Entity>>,
    audio: HashMap<Entity, bool>,
}

#[derive(Resource, Default)]
pub(super) struct Rigs {
    pub(super) rigs: Option<Vec<Timeline>>,
    next_try: f32,
}

#[derive(Component)]
struct VignetteBase(Vec3);

pub struct VignettePlugin;

impl Plugin for VignettePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Rigs>().add_systems(Update, (load_rigs, play_vignettes, play_npc_vignettes, train_audio, train_smoke).chain().in_set(super::NetSet));
    }
}

/// Reads `scenerigs.json` (the server writes it next to the other runtime caches) once vignettes exist.
fn load_rigs(time: Res<Time>, mut rigs: ResMut<Rigs>, actors: Query<(), With<VignetteActor>>) {
    if rigs.rigs.is_some() || actors.is_empty() || time.elapsed_secs() < rigs.next_try {
        return;
    }
    rigs.next_try = time.elapsed_secs() + 3.0;
    let load = || -> Option<Vec<Timeline>> {
        let install = hlassets::locate::find_install().ok()?;
        let rt = hlassets::export::world::rt_dir(&hlassets::locate::cache_dir(&install.build_id).ok()?).ok()?;
        hlassets::export::scenerig::load_cached(&rt.join("scenerigs.json"))
    };
    match load() {
        Some(v) => {
            info!("vignettes: {} solved scene rigs loaded", v.len());
            rigs.rigs = Some(v);
        }
        None => warn!("vignettes: scenerigs.json not available yet"),
    }
}

/// Value of one axis curve at `t` seconds into its action (clamped to the keys; linear / cubic as linear).
fn sample(keys: &[Key], t: f32, default: f32) -> f32 {
    let (Some(first), Some(last)) = (keys.first(), keys.last()) else { return default };
    if t <= first.0 {
        return first.1;
    }
    if t >= last.0 {
        return last.1;
    }
    let i = keys.partition_point(|k| k.0 <= t).saturating_sub(1);
    let (a, b) = (keys[i], keys[(i + 1).min(keys.len() - 1)]);
    if a.2 == 0 || b.0 <= a.0 {
        return a.1;
    }
    a.1 + (b.1 - a.1) * ((t - a.0) / (b.0 - a.0))
}

fn play_vignettes(
    mut commands: Commands,
    rigs: Res<Rigs>,
    tick: Res<RenderTick>,
    data: Query<&VignetteActor>,
    mut visuals: Query<(Entity, &CreatureVisual, &mut Transform, Option<&VignetteBase>, Option<&mut AnimOverlay>)>,
    mut last: Local<HashMap<Entity, Option<usize>>>,
    mut fxs: Local<FxState>,
    lib: Option<Res<Library>>,
    children: Query<&Children>,
    names: Query<&Name>,
    gts: Query<&GlobalTransform>,
    mut sfx: MessageWriter<SfxEvent>,
    time: Res<Time>,
    mut next_log: Local<f32>,
) {
    let Some(rigs) = &rigs.rigs else { return };
    let log_now = time.elapsed_secs() >= *next_log;
    if log_now {
        *next_log = time.elapsed_secs() + 2.0;
    }
    for (e, v, mut tf, base, overlay) in &mut visuals {
        let Ok(va) = data.get(v.data) else { continue };
        let Some(tl) = rigs.get(va.rig as usize) else { continue };
        let Some(actor) = tl.actors.get(va.actor as usize) else { continue };
        let Some(base) = base else {
            commands.entity(e).try_insert(VignetteBase(tf.translation));
            continue;
        };
        let t = ((tick.0 - va.start_tick as f32) / TICK_HZ as f32).max(0.0);
        // Animation: the latest action (by start time) that has begun.
        let mut anims: Vec<(f32, f32)> = actor
            .actions
            .iter()
            .filter_map(|a| match a {
                Action::Animation { start, end, .. } => Some((*start, *end)),
                _ => None,
            })
            .collect();
        anims.sort_by(|a, b| a.0.total_cmp(&b.0));
        let want = anims.iter().rposition(|(s, _)| *s <= t);
        if last.get(&e) != Some(&want) {
            let first = !last.contains_key(&e);
            last.insert(e, want);
            let hold = want.map(|i| format!("a{i}"));
            // Late joiner (first sight mid-clip): start the clip where the scene is.
            if first && let Some(i) = want {
                commands.entity(e).try_insert(OverlaySeek((t - anims[i].0).max(0.0)));
            }
            match overlay {
                Some(mut o) => o.hold = hold,
                None => {
                    commands.entity(e).try_insert(AnimOverlay { play: None, hold });
                }
            }
        }
        // FX: Niagara systems at the actor's bones for their span (started when their start passes, stopped at their end).
        if let Some(lib) = lib.as_deref().filter(|l| l.ready()) {
            for (ai, a) in actor.actions.iter().enumerate() {
                let Action::Fx { system, bone, start, end, .. } = a else { continue };
                if system.is_empty() {
                    continue;
                }
                let key = (e, ai);
                let running = t >= *start && t < *end;
                match (running, fxs.fired.contains_key(&key)) {
                    (true, false) => {
                        let bone_e = children.iter_descendants(e).find(|d| names.get(*d).is_ok_and(|n| n.as_str() == bone.as_str()));
                        let pos = bone_e.and_then(|b| gts.get(b).ok()).map_or(tf.translation, |g| g.translation());
                        let played = play_system(&mut commands, lib, system, pos, Vec3::Y, bone_e);
                        fxs.fired.insert(key, played.effects);
                    }
                    (false, true) if t >= *end => {
                        if let Some(list) = fxs.fired.get_mut(&key) {
                            for fx in list.drain(..) {
                                commands.entity(fx).try_insert(StopEffect);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        // Ambience of the event (once, at its time; the first actor carries it).
        if va.actor == 0 && !fxs.audio.get(&e).copied().unwrap_or(false) {
            for (ev, bank, kw, name, at) in EVENT_AUDIO.iter().filter(|x| x.0 == tl.event) {
                let _ = ev;
                if t >= *at && t < *at + 3.0 {
                    let pos = gts.get(e).map_or(tf.translation, |g| g.translation());
                    sfx.write(SfxEvent::at(*bank, SfxTarget::Named { keyword: *kw, name: *name }, pos));
                    fxs.audio.insert(e, true);
                }
            }
        }
        // Visibility and placement.
        let mut hidden = t >= tl.duration;
        let mut off = Vec3::ZERO;
        let mut best_start = f32::NEG_INFINITY;
        for a in &actor.actions {
            match a {
                Action::Hide { start, end } if t >= *start && t < *end => hidden = true,
                Action::FadeOut { end, .. } if t >= *end => hidden = true,
                Action::Transform { start, translate, .. } if t >= *start && *start >= best_start => {
                    best_start = *start;
                    let lt = t - start;
                    let ue = Vec3::new(sample(&translate[0], lt, 0.0), sample(&translate[1], lt, 0.0), sample(&translate[2], lt, 0.0));
                    // UE rig frame (x forward, y right, z up, cm) -> Bevy rig frame -> the avatar's local frame.
                    off = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2) * (Vec3::new(ue.x, ue.z, ue.y) * 0.01);
                }
                _ => {}
            }
        }
        tf.translation = base.0 + off;
        if log_now {
            info!("vignette: {} actor {} ({}) t={t:.1} hidden={hidden} offset=({:.1}, {:.1}, {:.1}) m scale={:.2} at {:?}", tl.event, va.actor, actor.name, off.x, off.y, off.z, tf.scale.x, gts.get(e).map(|g| g.translation()).unwrap_or(Vec3::ZERO));
        }
        let want_scale = if hidden { Vec3::splat(0.0001) } else { Vec3::splat(if actor.scale > 0.0 { actor.scale } else { 1.0 }) };
        if tf.scale != want_scale {
            tf.scale = want_scale;
        }
    }
}

/// The latest animation action (by start time) of `actor` that has begun at `t`: (index in start order, seconds into it).
fn current_anim(actor: &hlassets::export::scenerig::Actor, t: f32) -> Option<(usize, f32)> {
    let mut starts: Vec<f32> = actor
        .actions
        .iter()
        .filter_map(|a| match a {
            Action::Animation { start, .. } => Some(*start),
            _ => None,
        })
        .collect();
    starts.sort_by(|a, b| a.total_cmp(b));
    let i = starts.iter().rposition(|s| *s <= t)?;
    Some((i, t - starts[i]))
}

/// Vignette actors that are NPC bodies (ghosts of the Deathday party / ghost duel): the same clip-by-time overlay as
/// creatures, on the NPC rig that `npcs::npc_animset` put on the rig's generated `we_*` animset.
fn play_npc_vignettes(
    mut commands: Commands,
    rigs: Res<Rigs>,
    tick: Res<RenderTick>,
    data: Query<&VignetteActor, With<shared::net::Npc>>,
    avatars: Query<(Entity, &super::avatar::RemoteAvatar)>,
    children: Query<&Children>,
    sets: Query<&crate::anim::AnimSet, With<crate::anim::AnimSm>>,
    mut overlays: Query<&mut AnimOverlay>,
    mut last: Local<HashMap<Entity, Option<usize>>>,
    gts: Query<&GlobalTransform>,
    mut seen: Local<std::collections::HashSet<Entity>>,
) {
    let Some(rigs) = &rigs.rigs else { return };
    for (av, a) in &avatars {
        let Ok(va) = data.get(a.data) else { continue };
        let Some(actor) = rigs.get(va.rig as usize).and_then(|tl| tl.actors.get(va.actor as usize)) else { continue };
        let t = ((tick.0 - va.start_tick as f32) / TICK_HZ as f32).max(0.0);
        if seen.insert(av) {
            info!("vignette: NPC actor {} ({}) of {} appeared at {:?}", va.actor, actor.name, rigs[va.rig as usize].event, gts.get(av).map(|g| g.translation()).unwrap_or(Vec3::ZERO));
        }
        let cur = current_anim(actor, t);
        let want = cur.map(|c| c.0);
        if last.get(&av) == Some(&want) {
            continue;
        }
        let Some(target) = children.iter_descendants(av).find(|d| sets.get(*d).is_ok_and(|s| s.0.starts_with("we_"))) else { continue };
        let first = !last.contains_key(&av);
        last.insert(av, want);
        let hold = want.map(|i| format!("a{i}"));
        if first && let Some((_, into)) = cur {
            commands.entity(target).try_insert(OverlaySeek(into));
        }
        match overlays.get_mut(target) {
            Ok(mut o) => o.hold = hold,
            Err(_) => {
                commands.entity(target).try_insert(AnimOverlay { play: None, hold });
            }
        }
    }
}

/// Smoke on every Express engine as it appears (the effect follows the engine; stopped when the engine despawns).
fn train_smoke(
    mut commands: Commands,
    lib: Option<Res<Library>>,
    visuals: Query<(Entity, &CreatureVisual, &GlobalTransform)>,
    creatures: Query<&shared::enemy::Creature>,
    mut done: Local<HashMap<Entity, Vec<Entity>>>,
    mut seen: Local<std::collections::HashSet<Entity>>,
) {
    for (e, v, gt) in &visuals {
        if creatures.get(v.data).is_ok_and(|c| c.kind.starts_with("train_")) && seen.insert(e) {
            info!("train: {} visual appeared at {:?}", creatures.get(v.data).map(|c| c.kind.as_str()).unwrap_or("?"), gt.translation());
        }
    }
    let Some(lib) = lib.filter(|l| l.ready()) else { return };
    let mut alive = vec![];
    for (e, v, gt) in &visuals {
        if creatures.get(v.data).is_ok_and(|c| c.kind == "train_engine") {
            alive.push(e);
            if !done.contains_key(&e) {
                let played = play_system(&mut commands, &lib, EXPRESS_SMOKE, gt.translation(), Vec3::Y, Some(e));
                done.insert(e, played.effects);
            }
        }
    }
    done.retain(|e, fx| {
        let keep = alive.contains(e);
        if !keep {
            for f in fx.drain(..) {
                commands.entity(f).try_insert(StopEffect);
            }
        }
        keep
    });
}

const EXPRESS_BANK: &str = "world_events_hogwartsexpress_akb";

/// The Hogwarts Express's loops (HL's `WE_HogwartsExpress_{Engine,Car}_Lp_Start`) at the nearest engine / carriage within
/// earshot, and its whistle once as it comes into range.
fn train_audio(
    sfx: Option<Res<crate::sfx::Sfx>>,
    mut writer: MessageWriter<SfxEvent>,
    visuals: Query<(Entity, &CreatureVisual, &GlobalTransform)>,
    creatures: Query<&shared::enemy::Creature>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    mut whistled: Local<Option<Entity>>,
) {
    let Some(sfx) = sfx else { return };
    let Some(cam) = cams.iter().next().map(|t| t.translation()) else { return };
    let (mut engine, mut cart): (Option<(Entity, Vec3, f32)>, Option<(Vec3, f32)>) = (None, None);
    for (e, v, gt) in &visuals {
        let Ok(c) = creatures.get(v.data) else { continue };
        let p = gt.translation();
        let d = p.distance(cam);
        match c.kind.as_str() {
            "train_engine" if engine.is_none_or(|x| d < x.2) => engine = Some((e, p, d)),
            "train_cart" | "train_coal" if cart.is_none_or(|x| d < x.1) => cart = Some((p, d)),
            _ => {}
        }
    }
    let want = |name: &'static str, at: Option<(Vec3, f32)>, gain: f32| {
        at.filter(|(_, d)| *d < 260.0).map(|(pos, _)| crate::sfx::LoopWant { bank: EXPRESS_BANK, target: SfxTarget::Named { keyword: "hogwartsexpress", name }, gain_db: gain, pos })
    };
    crate::sfx::set_loop(&sfx, "express_engine", want("WE_HogwartsExpress_Engine_Lp_Start", engine.map(|x| (x.1, x.2)), -4.0));
    crate::sfx::set_loop(&sfx, "express_car", want("WE_HogwartsExpress_Car_Lp_Start", cart, -6.0));
    match engine {
        Some((e, p, d)) if d < 200.0 && *whistled != Some(e) => {
            *whistled = Some(e);
            writer.write(SfxEvent::at(EXPRESS_BANK, SfxTarget::Named { keyword: "hogwartsexpress", name: "WE_HogwartsExpress_Whistle_Lp_Start" }, p));
        }
        None => *whistled = None,
        _ => {}
    }
}

#[cfg(test)]
mod access_tests {
    use super::*;

    /// The vignette systems (and the NPC ones that skip / feed them) initialise without a query access conflict.
    #[test]
    fn vignette_systems_have_no_access_conflict() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems((load_rigs, play_vignettes, play_npc_vignettes, train_audio, train_smoke).chain());
        schedule.initialize(&mut world).expect("vignette systems initialise");
    }
}
