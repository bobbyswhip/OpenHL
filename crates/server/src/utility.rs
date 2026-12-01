//! Utility spells (rules and HL numbers in `shared::utility`; design in
//! docs/design/spell-world-interactions.md "Lumos" / "Revelio").
//!
//! - **Lumos**: `UtilityCast { on }` toggles the caster's replicated `LumosLit`. While lit, HL's
//!   light-followers near them come along: moths (`BP_Moth`, after `MinDurationInLight` in the
//!   light, within `MaxDistanceCheck`, at `Interp Speed`) and Merlin glowbugs
//!   (`BP_Sphinx_Puzzle_A_GlowBugs`). A moth brought to its picture frame (`BP_MothPictureFrame`)
//!   dissolves the frame; glowbugs brought into a crystal's sphere (`BP_Sphinx_Puzzle_A_Crystal`,
//!   2 m at +1.5 m) light it, and the trial's last crystal solves the trial
//!   (`collectibles::WorldObjects::solve_shared`, persisted). Unled followers drift home after
//!   their delay (glowbugs: HL `RetreatDelay` 20 s at `RetreatSpeed`). Frames and unsolved
//!   crystals reset after `worldfx`'s respawn rule (5 min, nobody within 12 m).
//! - **Revelio**: a pulse broadcast to everyone (`UtilityFx`); clients draw it and the caster's
//!   client highlights what is in range.
//!
//! Everything is server-tick state: followers are replicated entities (`WorldObjectId` +
//! `Follower`), frames and crystals `InteractState` (open = dissolved / lit).

// Bevy systems take their queries as parameters.
#![allow(clippy::type_complexity)]

use std::collections::{HashMap, HashSet};

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use serde_json::Value;
use shared::{
    combat::PlayerId,
    net::{InteractState, PlayerName, ReliableChannel, WorldObjectId},
    utility::{FOLLOW_GAP_M, FollowMode, Follower, FollowerKind, LumosLit, UtilityCast, UtilityFx, UtilitySpell, follow_offset},
    worldfx::{RESPAWN_CLEAR_M, RESPAWN_SECS},
};

use crate::{CellRooms, ClientInfo, ServerSettings, collectibles::WorldObjects};

/// This module's tunables as `utility.*` properties (docs/properties/utility.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "utility";
        /// Regions within this of a player have their Lumos pieces loaded (m).
        #[prop(unit = "m", min = 0.0)]
        pub static LOAD_RADIUS: f32 = 60.0;
        /// Followers step at this rate (Hz).
        #[prop(unit = "Hz", min = 1.0, max = 60.0)]
        pub static STEP_HZ: f32 = 20.0;
        /// Glowbugs: how far a lit wand pulls them (m) and their follow speed (m/s). HL keeps these in
        /// the glowbugs' state machine, not as Blueprint numbers.
        #[prop(unit = "m", min = 0.0)]
        pub static GLOWBUG_ATTRACT_M: f32 = 8.0;
        /// Glowbugs' follow speed (m/s).
        #[prop(min = 0.0)]
        pub static GLOWBUG_SPEED: f32 = 4.5;
        /// A moth with no light for this long heads home (s).
        #[prop(unit = "s", min = 0.0)]
        pub static MOTH_RETURN_S: f32 = 3.0;
        /// A moth within this of its frame is delivered (m).
        #[prop(unit = "m", min = 0.0)]
        pub static FRAME_REACH_M: f32 = 1.8;
        /// HL `BP_Sphinx_Puzzle_A_Crystal.OverlapSphere` radius (m).
        #[prop(unit = "m", min = 0.0)]
        pub static CRYSTAL_REACH_M: f32 = 2.0;
        /// Pieces belong to the trial within this (m).
        #[prop(unit = "m", min = 0.0)]
        pub static TRIAL_RADIUS_M: f32 = 60.0;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// A Revelio pulse went off here (read by `crate::spelldoors`: hidden ways within HL's
/// `HiddenObjectRange` are revealed). Local to this server process.
#[derive(Message, Clone, Copy, Debug)]
pub struct RevelioPulse {
    pub pos: Vec3,
    /// The caster's `PlayerId` (open-world dungeons: a pulse only counts in its caster's world —
    /// `crate::dungeon_world`; the Overland's `spelldoors` skips casters inside a dungeon).
    pub caster: u64,
}

/// Lumos trials whose crystals are loaded: solved by glowbugs, not an E press (read by
/// `collectibles`).
#[derive(Resource, Default)]
pub struct LumosTrials(pub HashSet<String>);

struct FollowerDef {
    id: String,
    kind: FollowerKind,
    home: Vec3,
    cell: Option<usize>,
    attract_m: f32,
    speed: f32,
    min_light_s: f32,
    return_delay_s: f32,
    return_speed: f32,
}

struct FollowerRt {
    entity: Option<Entity>,
    state: Follower,
    /// Light seen continuously since (s), and last lit (s).
    lit_since: Option<f32>,
    last_lit: f32,
    /// Delivered to this frame / crystal.
    placed_at: Option<String>,
    dirty: bool,
}

struct Target {
    id: String,
    /// Moth frame or crystal.
    kind: FollowerKind,
    pos: Vec3,
    cell: Option<usize>,
    /// Crystal: its trial.
    trial: Option<String>,
}

struct TargetRt {
    entity: Option<Entity>,
    done: bool,
    done_at: f32,
}

#[derive(Resource, Default)]
pub struct Lumos {
    loaded: HashSet<usize>,
    followers: Vec<(FollowerDef, FollowerRt)>,
    targets: Vec<(Target, TargetRt)>,
    next_step: f32,
    delivered: u32,
}

pub struct UtilityPlugin;

impl Plugin for UtilityPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<RevelioPulse>().init_resource::<Lumos>().init_resource::<LumosTrials>().add_systems(Update, (load_pieces, casts, step_followers, replicate).chain());
    }
}

fn v3(t: &[Value]) -> Option<Vec3> {
    let f = |i: usize| t.get(i).and_then(Value::as_f64).map(|x| x as f32);
    Some(Vec3::new(f(0)?, f(1)?, f(2)?))
}

fn load_pieces(time: Res<Time<Real>>, mut next: Local<f32>, settings: Res<ServerSettings>, mut lumos: ResMut<Lumos>, mut trials: ResMut<LumosTrials>, objects: Res<WorldObjects>, players: Query<&Position, With<PlayerId>>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let Some(w) = &settings.world else { return };
    let eyes: Vec<Vec3> = players.iter().map(|p| p.0).collect();
    for (i, r) in w.regions.iter().enumerate() {
        if lumos.loaded.contains(&i) {
            continue;
        }
        let (Some(b), Some(dir)) = (r.bounds, &r.detail) else { continue };
        if !eyes.iter().any(|e| shared::worldcol::aabb_dist(*e, b) < LOAD_RADIUS.get()) || !dir.join("level.json").is_file() || !crate::objcache::ready(dir) {
            continue;
        }
        lumos.loaded.insert(i);
        // Parsed once, off the main thread, shared by every module (`crate::objcache`).
        let Some(v) = crate::objcache::get(dir) else { continue };
        let (mut nf, mut nt) = (0, 0);
        for o in v.get("objects").and_then(Value::as_array).into_iter().flatten() {
            let Some(l) = o.pointer("/params/lumos") else { continue };
            let (Some(id), Some(pos)) = (o.get("id").and_then(Value::as_str), o.get("t").and_then(Value::as_array).and_then(|t| v3(t))) else { continue };
            let f = |k: &str, d: f32| l.get(k).and_then(Value::as_f64).map_or(d, |x| x as f32);
            let cell = w.cell_at(pos);
            match l.get("role").and_then(Value::as_str) {
                Some(role @ ("moth" | "glowbugs")) => {
                    let moth = role == "moth";
                    let kind = if moth { FollowerKind::Moth } else { FollowerKind::GlowBugs };
                    let def = FollowerDef {
                        id: id.to_owned(),
                        kind,
                        home: pos,
                        cell,
                        attract_m: if moth { f("attract_cm", 1500.0) * 0.01 } else { GLOWBUG_ATTRACT_M.get() },
                        speed: if moth { f("speed_cm_s", 700.0) * 0.01 } else { GLOWBUG_SPEED.get() },
                        min_light_s: if moth { f("min_light_s", 2.0) } else { 0.3 },
                        return_delay_s: if moth { MOTH_RETURN_S.get() } else { f("retreat_delay_s", 20.0) },
                        return_speed: if moth { f("speed_cm_s", 700.0) * 0.01 } else { f("retreat_cm_s", 400.0) * 0.01 },
                    };
                    let state = Follower { kind, mode: FollowMode::Home, pos, leader: 0 };
                    lumos.followers.push((def, FollowerRt { entity: None, state, lit_since: None, last_lit: -1e9, placed_at: None, dirty: true }));
                    nf += 1;
                }
                Some("frame") => {
                    lumos.targets.push((Target { id: id.to_owned(), kind: FollowerKind::Moth, pos: pos + Vec3::Y * 0.3, cell, trial: None }, TargetRt { entity: None, done: false, done_at: 0.0 }));
                    nt += 1;
                }
                Some("crystal") => {
                    let at = pos + Vec3::Y * f("height_cm", 150.0) * 0.01;
                    let trial = objects.lumos_trial_near(pos, TRIAL_RADIUS_M.get());
                    if let Some((t, ..)) = &trial {
                        trials.0.insert(t.clone());
                    }
                    let solved = trial.as_ref().is_some_and(|t| t.2);
                    lumos.targets.push((Target { id: id.to_owned(), kind: FollowerKind::GlowBugs, pos: at, cell, trial: trial.map(|t| t.0) }, TargetRt { entity: None, done: solved, done_at: 0.0 }));
                    nt += 1;
                }
                _ => {}
            }
        }
        if nf + nt > 0 {
            info!("utility: Lumos pieces in {}: {nf} follower(s), {nt} frame(s) / crystal(s)", r.key);
        }
    }
}

/// `UtilityCast`: Lumos on / off (the caster's `LumosLit`), Revelio pulses; both broadcast as
/// `UtilityFx` for everyone's effects. Cooldowns are HL's.
fn casts(
    mut commands: Commands,
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    mut links: Query<(&mut MessageReceiver<UtilityCast>, &ClientInfo), With<ClientOf>>,
    mut players: Query<(&PlayerId, &PlayerName, &Position, Option<&mut LumosLit>)>,
    mut fx: ServerMultiMessageSender,
    server: Single<&Server>,
    mut last: Local<HashMap<(u64, u8), f32>>,
    mut react: ResMut<crate::worldfx::ReactWorld>,
    mut pulses: MessageWriter<RevelioPulse>,
    (gate, presence): (Option<Res<crate::school::SpellGate>>, Option<Res<crate::dungeon_world::DungeonPresence>>),
    // Spell gameplay: Wingardium's drop finds the ground below the carried object.
    (spatial, characters): (SpatialQuery, Query<Entity, With<shared::Character>>),
) {
    let now = time.elapsed_secs();
    let tick = timeline.tick().0;
    for (mut rx, info) in &mut links {
        // M07: a bounded number per frame (the rest of a flood is dropped with the drain).
        for mut c in rx.receive().take(4) {
            let Some(pe) = info.player else { continue };
            // M07: the aim point is broadcast to every client in scope: never a non-finite one.
            if !c.aim.is_finite() {
                warn!("utility: anti-cheat: {} sent a non-finite aim; refused", info.name.as_deref().unwrap_or("?"));
                crate::cheats::note(info.name.as_deref().unwrap_or("?"), crate::cheats::Check::UtilityAim, "");
                continue;
            }
            // School life: Lumos / Reparo (Year 1 Charms) and Revelio (Year 3) are learned in class;
            // putting a light out (Nox) is always allowed.
            let turning_off = c.spell == UtilitySpell::Lumos && !c.on;
            // Spell gameplay: letting go of a Wingardium-held object is always allowed too.
            let letting_go = c.spell == UtilitySpell::Wingardium && !c.on;
            if !turning_off && !letting_go && gate.as_deref().is_some_and(|g| !g.allows(pe, c.spell.key())) {
                debug!("utility: {} refused (not learned)", c.spell.name());
                continue;
            }
            let Ok((pid, name, pos, lit)) = players.get_mut(pe) else { continue };
            let key = (pid.0, c.spell as u8);
            // Wingardium streams its aim while held (10 Hz) and its release always counts.
            let carrying = c.spell == UtilitySpell::Wingardium && react.carrying(pid.0);
            let wait = if carrying || letting_go { 0.09 } else { c.spell.cooldown() * 0.9 };
            if last.get(&key).is_some_and(|t| now - t < wait) && !letting_go {
                continue;
            }
            last.insert(key, now);
            // M07: the aim point stays within a utility spell's reach of the caster.
            const AIM_REACH_M: f32 = 40.0;
            let off = c.aim - pos.0;
            if off.length() > AIM_REACH_M {
                c.aim = pos.0 + off.normalize_or_zero() * AIM_REACH_M;
            }
            let mut out = UtilityFx { spell: c.spell, caster: pid.0, pos: pos.0, dir: (c.aim - pos.0).normalize_or(Vec3::Z), on: c.on, target: None, at: c.aim, tick };
            match c.spell {
                UtilitySpell::Lumos => {
                    match lit {
                        Some(mut l) if l.0 != c.on => l.0 = c.on,
                        Some(_) => continue,
                        None => {
                            commands.entity(pe).insert(LumosLit(c.on));
                        }
                    }
                    info!("utility: {} Lumos {}", name.0, if c.on { "on" } else { "off" });
                }
                UtilitySpell::Revelio => {
                    out.on = true;
                    pulses.write(RevelioPulse { pos: pos.0, caster: pid.0 });
                    info!("utility: {} cast Revelio at ({:.1}, {:.1}, {:.1})", name.0, pos.0.x, pos.0.y, pos.0.z);
                }
                // M07 (gameplay v7) / dungeon-interact pass: reactive objects belong to one world
                // (a dungeon's local frame overlaps the castle's coordinates), so these only find
                // objects of the caster's own world. `OPENHL_DUNGEON_WORLDFX=0`: none in dungeons.
                UtilitySpell::Wingardium => {
                    let world = presence.as_ref().and_then(|d| d.0.get(&pid.0)).cloned();
                    let filter = react.world_filter(world.as_deref(), characters.iter().collect::<Vec<_>>());
                    let ground = crate::worldfx::probe(&spatial, &filter);
                    let wand = shared::combat::cast_origin(pos.0, c.aim - pos.0);
                    let feet_y = pos.0.y - shared::movement::FLOAT_HEIGHT;
                    let was = react.carrying(pid.0);
                    match react.wingardium(world.as_deref(), pid.0, wand, c.aim, feet_y, c.on, tick, &ground) {
                        Some((id, at)) => {
                            if !was || !c.on {
                                info!("utility: {} {} {id} with Wingardium Leviosa", name.0, if c.on { "picked up" } else { "let go of" });
                            }
                            out.target = Some(id);
                            out.at = at;
                            // Carry updates replicate through the object's `WorldReact`; only the
                            // grab and the release are announced.
                            if was && c.on {
                                continue;
                            }
                        }
                        None => {
                            if c.on && !was {
                                info!("utility: {}'s Wingardium Leviosa found nothing movable at ({:.1}, {:.1}, {:.1})", name.0, c.aim.x, c.aim.y, c.aim.z);
                            }
                            continue;
                        }
                    }
                }
                UtilitySpell::Evanesco => match react.vanish(presence.as_ref().and_then(|d| d.0.get(&pid.0)).map(String::as_str), pos.0, c.aim, tick) {
                    Some((id, at)) => {
                        info!("utility: {} vanished {id} with Evanesco", name.0);
                        out.target = Some(id);
                        out.at = at;
                    }
                    None => {
                        info!("utility: {}'s Evanesco found nothing to vanish at ({:.1}, {:.1}, {:.1})", name.0, c.aim.x, c.aim.y, c.aim.z);
                        continue;
                    }
                },
                // HL allows Conjuration only in the Room of Requirement and the Vivarium (their
                // conjuration spots); this world has neither yet, so the cast plays its effect only.
                UtilitySpell::Conjuration => {
                    info!("utility: {} cast Conjuration (HL: Room of Requirement only; nothing conjured here)", name.0);
                }
                UtilitySpell::Reparo => match react.mend(presence.as_ref().and_then(|d| d.0.get(&pid.0)).map(String::as_str), pos.0, c.aim, tick) {
                    Some((id, at)) => {
                        info!("utility: {} mended {id} with Reparo", name.0);
                        out.target = Some(id);
                        out.at = at;
                    }
                    None => {
                        info!("utility: {}'s Reparo found nothing broken at ({:.1}, {:.1}, {:.1})", name.0, c.aim.x, c.aim.y, c.aim.z);
                        continue;
                    }
                },
            }
            let _ = fx.send::<UtilityFx, ReliableChannel>(&out, &server, &crate::dungeon_world::fx_target(out.caster));
        }
    }
}

fn step_followers(
    time: Res<Time<Real>>,
    mut lumos: ResMut<Lumos>,
    mut objects: ResMut<WorldObjects>,
    mut trials: ResMut<LumosTrials>,
    mut states: Query<&mut InteractState>,
    players: Query<(&PlayerId, &PlayerName, &Position, &Rotation, Option<&LumosLit>)>,
) {
    let now = time.elapsed_secs();
    if now < lumos.next_step {
        return;
    }
    let dt = 1.0 / STEP_HZ.get();
    lumos.next_step = now + dt;
    let lit: Vec<(u64, String, Vec3, Vec3)> = players
        .iter()
        .filter(|p| p.4.is_some_and(|l| l.0))
        .map(|(id, n, p, r, _)| (id.0, n.0.clone(), p.0, (r.0 * Vec3::NEG_Z).with_y(0.0).normalize_or(Vec3::NEG_Z)))
        .collect();
    let bodies: Vec<Vec3> = players.iter().map(|p| p.2.0).collect();
    let Lumos { followers, targets, delivered, .. } = &mut *lumos;
    for (def, rt) in followers.iter_mut() {
        if rt.state.mode == FollowMode::Placed {
            continue;
        }
        // The nearest lit wand in reach (the current leader keeps it a little further).
        let reach = |id: u64| if id == rt.state.leader { def.attract_m * 1.5 } else { def.attract_m };
        let lead = lit.iter().filter(|(id, _, p, _)| p.distance(rt.state.pos) <= reach(*id)).min_by(|a, b| a.2.distance(rt.state.pos).total_cmp(&b.2.distance(rt.state.pos)));
        let before = rt.state;
        match lead {
            Some((id, _, p, fwd)) => {
                rt.last_lit = now;
                let since = *rt.lit_since.get_or_insert(now);
                if now - since >= def.min_light_s {
                    rt.state.mode = FollowMode::Following;
                    rt.state.leader = *id;
                    // Hover above and a little ahead of the wand, never on it.
                    let want = *p + follow_offset(def.kind) + *fwd * 0.6;
                    let to = want - rt.state.pos;
                    let d = to.length();
                    if d > FOLLOW_GAP_M * 0.5 {
                        rt.state.pos += to / d * (def.speed * dt).min(d - FOLLOW_GAP_M * 0.4);
                    }
                }
            }
            None => {
                rt.lit_since = None;
                if rt.state.mode == FollowMode::Following && now - rt.last_lit > def.return_delay_s {
                    rt.state.mode = FollowMode::Returning;
                    rt.state.leader = 0;
                }
            }
        }
        if rt.state.mode == FollowMode::Returning {
            let to = def.home - rt.state.pos;
            let d = to.length();
            if d < 0.05 {
                rt.state.pos = def.home;
                rt.state.mode = FollowMode::Home;
            } else {
                rt.state.pos += to / d * (def.return_speed * dt).min(d);
            }
        }
        // Delivered: a moth onto its frame, glowbugs into a crystal — the follower inside the
        // target's sphere, or its leader standing at the target (a crystal's stone keeps the
        // player, and so the swarm hovering at their wand, just outside HL's 2 m sphere).
        let leader_at = lit.iter().find(|l| l.0 == rt.state.leader).map(|l| l.2);
        let reaches = |t: &Target| {
            let r = if t.kind == FollowerKind::Moth { FRAME_REACH_M.get() } else { CRYSTAL_REACH_M.get() };
            t.pos.distance(rt.state.pos) <= r || leader_at.is_some_and(|p| p.with_y(0.0).distance(t.pos.with_y(0.0)) <= r + 1.0 && (p.y - t.pos.y).abs() < 3.0)
        };
        if rt.state.mode == FollowMode::Following
            && let Some((t, trt)) = targets.iter_mut().find(|(t, trt)| t.kind == def.kind && !trt.done && reaches(t))
        {
            let who = lit.iter().find(|l| l.0 == rt.state.leader).map_or("?".to_owned(), |l| l.1.clone());
            rt.state.mode = FollowMode::Placed;
            rt.state.pos = t.pos;
            rt.placed_at = Some(t.id.clone());
            trt.done = true;
            trt.done_at = now;
            *delivered += 1;
            if let Some(e) = trt.entity
                && let Ok(mut st) = states.get_mut(e)
            {
                st.open = true;
            }
            match def.kind {
                FollowerKind::Moth => info!("utility: {who} led {} to {}: the frame dissolves", def.id, t.id),
                FollowerKind::GlowBugs => info!("utility: {who} led {} into crystal {}", def.id, t.id),
            }
        }
        rt.dirty |= rt.state != before;
    }
    // Crystals loaded before `collectibles` had their trial find it now.
    for (t, trt) in targets.iter_mut().filter(|(t, _)| t.kind == FollowerKind::GlowBugs && t.trial.is_none()) {
        if let Some((id, _, solved)) = objects.lumos_trial_near(t.pos, TRIAL_RADIUS_M.get()) {
            trials.0.insert(id.clone());
            trt.done |= solved;
            t.trial = Some(id);
        }
    }
    // A trial whose crystals are all lit is solved.
    let mut solved: HashSet<String> = HashSet::new();
    for trial in targets.iter().filter_map(|(t, _)| t.trial.clone()).collect::<HashSet<_>>() {
        if targets.iter().filter(|(t, _)| t.trial.as_deref() == Some(&trial)).all(|(_, r)| r.done) {
            solved.insert(trial);
        }
    }
    for trial in solved {
        if objects.solve_shared(&trial, &mut states) {
            info!("utility: Merlin Trial {trial} solved (all its Lumos crystals lit)");
        }
    }
    // Reset: dissolved frames (and their moths) and unsolved crystals come back once left alone.
    for (t, trt) in targets.iter_mut() {
        let unsolved_crystal = t.trial.as_ref().is_some_and(|id| !objects.lumos_trial_near(t.pos, TRIAL_RADIUS_M.get()).is_some_and(|(i, _, s)| &i == id && s));
        if !trt.done || (t.kind == FollowerKind::GlowBugs && !unsolved_crystal) || now - trt.done_at < RESPAWN_SECS || bodies.iter().any(|b| b.distance(t.pos) < RESPAWN_CLEAR_M) {
            continue;
        }
        trt.done = false;
        if let Some(e) = trt.entity
            && let Ok(mut st) = states.get_mut(e)
        {
            st.open = false;
        }
        for (def, rt) in followers.iter_mut().filter(|(_, rt)| rt.placed_at.as_deref() == Some(t.id.as_str())) {
            rt.placed_at = None;
            rt.state = Follower { kind: def.kind, mode: FollowMode::Home, pos: def.home, leader: 0 };
            rt.dirty = true;
        }
        info!("utility: {} reset", t.id);
    }
}

/// Spawn-on-first-change replication (the `doors` pattern): followers once they move, frames and
/// crystals once done; through their region's room so only nearby clients receive them.
fn replicate(mut commands: Commands, rooms: Res<CellRooms>, mut lumos: ResMut<Lumos>, mut followers: Query<&mut Follower>, mut states: Query<&mut InteractState>) {
    for (def, rt) in lumos.followers.iter_mut() {
        if !rt.dirty {
            continue;
        }
        rt.dirty = false;
        match rt.entity {
            Some(e) => match followers.get_mut(e) {
                Ok(mut f) => *f = rt.state,
                Err(_) => {
                    commands.entity(e).insert(rt.state);
                }
            },
            None if rt.state.mode == FollowMode::Home && rt.state.pos == def.home => {}
            None => {
                rt.entity = Some(commands.spawn((Name::new(format!("Lumos follower {}", def.id)), WorldObjectId(def.id.clone()), rt.state, rooms.player_rooms(def.cell), Replicate::to_clients(NetworkTarget::All))).id());
            }
        }
    }
    for (t, trt) in lumos.targets.iter_mut() {
        if trt.entity.is_none() && trt.done {
            trt.entity = Some(
                commands
                    .spawn((Name::new(format!("Lumos target {}", t.id)), WorldObjectId(t.id.clone()), InteractState { open: true, looted: false, progress: 0.0 }, rooms.player_rooms(t.cell), Replicate::to_clients(NetworkTarget::All)))
                    .id(),
            );
        } else if let Some(e) = trt.entity
            && let Ok(mut st) = states.get_mut(e)
            && st.open != trt.done
        {
            st.open = trt.done;
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// M07 (gameplay v7): `casts` (now reading `DungeonPresence` for Reparo) initialises.
    #[test]
    fn casts_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(casts);
        s.initialize(&mut w);
    }
}
