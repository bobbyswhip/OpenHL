//! Body foley beyond human footsteps (2026-10-15 audio gap pass), all HL's own Wwise events
//! (bank + event name, each confirmed in the retail banks with `hlassets --example event_where`):
//!
//! - [`mount_foley`]: the mount under any rider (local or remote): hippogriff / thestral /
//!   graphorn steps while ridden on the ground (HL's `Beast_<Kind>_Foley_Step*`, front and rear
//!   alternating on the hippogriff), wing flaps in the air (hover flaps when slow or climbing,
//!   none in a glide), take-off and landing flaps on the ground <-> air edges, and the creature's
//!   call as it is mounted. `OPENHL_SFX_MOUNT_FOLEY=0` turns it off.
//! - [`creature_foley`]: beasts and enemies (`Creature` avatars) get their own steps
//!   (`Troll_Foot_Impact`, `spider_one_step`, `wolf_walk`, `Beast_Mooncalf_Foley_Step_Play`...)
//!   by stride, and, now and then while idle, their own breath / call (combat cries stay with
//!   `net::combat`). `OPENHL_SFX_CREATURES=0` turns both off. Since 2026-10-21 also the ambient
//!   wildlife (cat, chicken, rabbit, rat, squirrel; owls, eagles and grouse call in the air),
//!   inferi and tomb protectors (`OPENHL_SFX_WILDLIFE=0`: those stay silent).
//! - [`swim_foley`]: water entry / exit (`Stu_Swim_Enter_Water` / `Stu_Swim_Exit_Water`) and
//!   surface strokes (`Stu_Swim_Surface_Slow` / `_Fast` / `_Idle`) for every swimmer; for the
//!   listener, the camera going under (`Hu_Swim_Dive`), the held-breath underwater bed
//!   (`Hu_Swim_Dive_Hold_Loop_Start`) and resurfacing (`Hu_Swim_Surface`).
//!   `OPENHL_SFX_SWIM=0` turns it off.
//!
//! Distance, occlusion and instance limits are the voice manager's ([`super`]); this module only
//! decides *when*. Everything is local presentation (no bandwidth).

use std::collections::HashMap;

use bevy::prelude::*;
use shared::{
    Locomotion,
    enemy::{Creature, CreatureState, Phase},
    flight::{MountKind, MoveMode, MovePhase},
};

use super::{LoopWant, Sfx, SfxEvent, SfxTarget, rules::fnv};
use crate::{net::creatures::CreatureVisual, play::CharacterVisual};

fn flag(cell: &'static std::sync::OnceLock<bool>, var: &str) -> bool {
    *cell.get_or_init(|| !std::env::var(var).is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_SFX_MOUNT_FOLEY=0`: mounts make no steps, flaps or calls.
pub fn mount_foley_enabled() -> bool {
    static C: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    flag(&C, "OPENHL_SFX_MOUNT_FOLEY")
}
/// `OPENHL_SFX_CREATURES=0`: beasts and enemies make no steps or idle calls.
pub fn creatures_enabled() -> bool {
    static C: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    flag(&C, "OPENHL_SFX_CREATURES")
}
/// `OPENHL_SFX_SWIM=0`: no swim / dive / underwater sounds.
pub fn swim_enabled() -> bool {
    static C: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    flag(&C, "OPENHL_SFX_SWIM")
}

/// An HL event (bank, event name) at a position: the plain one-shot path.
pub fn hl(bank: &'static str, name: &str, pos: Vec3) -> SfxEvent {
    SfxEvent::at(bank, SfxTarget::Id(fnv(name)), pos)
}

/// Bodies beyond this are not tracked (their bank curves have them inaudible well before).
const HEAR_M: f32 = 30.0;

// ---------------------------------------------------------------------------
// Mounts
// ---------------------------------------------------------------------------

/// One mount kind's HL events.
pub struct MountSounds {
    pub bank: &'static str,
    /// Ground steps (alternating when there are two).
    pub steps: [&'static str; 2],
    /// Stride between steps (m) at a walk.
    pub stride_m: f32,
    pub flap: Option<&'static str>,
    pub hover_flap: Option<&'static str>,
    pub takeoff: Option<&'static str>,
    pub landing: Option<&'static str>,
    pub call: &'static str,
}

pub fn mount_sounds(kind: MountKind) -> MountSounds {
    match kind {
        MountKind::Hippogriff => MountSounds {
            bank: "magicalcreatures_hippogriff_akb",
            steps: ["Beast_Hippogriff_Foley_StepFront_Play", "Beast_Hippogriff_Foley_StepRear_Play"],
            stride_m: 0.9,
            flap: Some("Beast_Hippogriff_Foley_WingFlap_Medium_Play"),
            hover_flap: Some("Beast_Hippogriff_Foley_WingFlap_Hover_Play"),
            takeoff: Some("Beast_Hippogriff_Foley_WingFlap_TakeOff_Play"),
            landing: Some("Beast_Hippogriff_Foley_WingFlap_Landing_Play"),
            call: "Beast_Hippogriff_Vox_Squawk_Small_Play",
        },
        MountKind::Thestral => MountSounds {
            bank: "magicalcreatures_thestral_akb",
            steps: ["Beast_Thestral_Foley_Step_Play", "Beast_Thestral_Foley_Step_Play"],
            stride_m: 0.9,
            flap: Some("Beast_Thestral_Foley_WingFlap_Medium_Play"),
            hover_flap: Some("Beast_Thestral_Foley_WingFlap_Medium_Play"),
            takeoff: Some("Beast_Thestral_Foley_WingFlap_TakeOff_Play"),
            landing: Some("Beast_Thestral_Foley_WingFlap_Landing_Play"),
            call: "Beast_Thestral_Vox_Snort_Play",
        },
        MountKind::Graphorn => MountSounds {
            bank: "magicalcreatures_graphorn_akb",
            steps: ["Beast_Graphorn_Foley_Step_Play", "Beast_Graphorn_Foley_Step_Play"],
            stride_m: 1.3,
            flap: None,
            hover_flap: None,
            takeoff: None,
            landing: None,
            call: "Beast_Graphorn_Vox_Intimidate_Short_Play",
        },
    }
}

/// Seconds between wing flaps: a hover (slow or climbing) beats faster than cruising; a glide
/// (fast and level or diving) makes none.
pub fn flap_interval(speed: f32, climb: f32) -> Option<f32> {
    if speed < 4.0 {
        Some(0.75)
    } else if climb > 1.0 {
        Some(0.9)
    } else if speed < 12.0 {
        Some(1.6)
    } else {
        None
    }
}

#[derive(Default)]
pub struct MountTrack {
    mode: Option<MoveMode>,
    phase: MovePhase,
    dist: f32,
    steps: u32,
    flap_t: f32,
}

pub fn mount_foley(
    time: Res<Time>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    bodies: Query<(Entity, &Locomotion, &GlobalTransform), (Without<ChildOf>, Without<CharacterVisual>)>,
    mut tracks: Local<HashMap<Entity, MountTrack>>,
    mut writer: MessageWriter<SfxEvent>,
) {
    if !mount_foley_enabled() {
        return;
    }
    let dt = time.delta_secs();
    let listener = cams.iter().next().map(GlobalTransform::translation);
    tracks.retain(|e, _| bodies.contains(*e));
    for (e, loc, tf) in &bodies {
        let mounted = matches!(loc.mode, MoveMode::MountGround | MoveMode::MountFly);
        if !mounted && !tracks.contains_key(&e) {
            continue;
        }
        let pos = tf.translation();
        let near = listener.is_none_or(|l| l.distance(pos) < HEAR_M * 2.0);
        let t = tracks.entry(e).or_default();
        let prev = t.mode.replace(loc.mode);
        let prev_phase = std::mem::replace(&mut t.phase, loc.phase);
        let s = mount_sounds(loc.mount_kind);
        let feet = pos - Vec3::Y * 0.9;
        if !mounted {
            tracks.remove(&e);
            continue;
        }
        if !near {
            continue;
        }
        // Mounting: the creature's call as the rider jumps on.
        if loc.phase == MovePhase::Mount && prev_phase != MovePhase::Mount {
            writer.write(hl(s.bank, s.call, pos));
        }
        match (prev, loc.mode) {
            (Some(MoveMode::MountGround), MoveMode::MountFly) => {
                if let Some(n) = s.takeoff {
                    writer.write(hl(s.bank, n, pos));
                }
                t.flap_t = 0.0;
            }
            (Some(MoveMode::MountFly), MoveMode::MountGround) => {
                if let Some(n) = s.landing {
                    writer.write(hl(s.bank, n, feet));
                }
                t.dist = 0.0;
            }
            _ => {}
        }
        match loc.mode {
            MoveMode::MountGround => {
                if !loc.grounded || loc.ground_speed < 0.3 {
                    continue;
                }
                t.dist += loc.ground_speed * dt;
                // A gallop covers more ground per footfall than a walk.
                let stride = s.stride_m * (1.0 + (loc.ground_speed / 6.0).clamp(0.0, 1.5));
                if t.dist >= stride {
                    t.dist = 0.0;
                    t.steps = t.steps.wrapping_add(1);
                    writer.write(hl(s.bank, s.steps[(t.steps % 2) as usize], feet).layered());
                }
            }
            MoveMode::MountFly => {
                t.flap_t -= dt;
                let speed = loc.velocity.length();
                if let Some(every) = flap_interval(speed, loc.velocity.y)
                    && t.flap_t <= 0.0
                {
                    t.flap_t = every;
                    let name = if speed < 4.0 { s.hover_flap } else { s.flap };
                    if let Some(n) = name {
                        writer.write(hl(s.bank, n, pos));
                    }
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Beasts and enemies
// ---------------------------------------------------------------------------

/// A creature kind's HL foley: (bank, step event, stride m, idle call, idle gap s).
pub fn creature_sounds(kind: &str) -> Option<(&'static str, &'static str, f32, Option<&'static str>, f32)> {
    Some(match kind {
        "troll" => ("enemies_troll_akb", "Troll_Foot_Impact", 2.2, Some("Troll_Idle_Scratch_Butt"), 25.0),
        "spider" | "acromantula" => ("enemies_spider_akb", "spider_one_step", 1.2, Some("spider_hiss_click_random"), 14.0),
        "spiderling" => ("enemies_spider_akb", "spider_one_step_squishy", 0.5, None, 0.0),
        "wolf" => ("ambientcreatures_wolf_akb", "wolf_walk", 1.0, Some("wolf_howl"), 70.0),
        "dugbog" => ("enemies_dugbog_akb", "Dugbog_foley", 1.0, Some("Dugbog_idle_rndm"), 16.0),
        "deer" => ("ambientcreatures_deer_akb", "deer_hooves", 1.0, None, 0.0),
        "sheep" => ("ambientcreatures_sheep_akb", "Beast_Sheep_Foley_step_Play", 0.6, None, 0.0),
        "cow" => ("ambientcreatures_cow_akb", "Beast_Cow_Foley_step_Play", 0.9, None, 0.0),
        "mooncalf" => ("magicalcreatures_mooncalf_akb", "Beast_Mooncalf_Foley_Step_Play", 0.6, Some("Beast_Mooncalf_Vox_Breath_Play"), 24.0),
        "puffskein" => ("magicalcreatures_puffskein_akb", "Beast_Puffskein_Foley_Step_Play", 0.3, Some("Beast_Puffskein_Vox_Purr_Play"), 20.0),
        "kneazle" => ("magicalcreatures_kneazle_akb", "Beast_Kneazle_Foley_Step_Play", 0.4, Some("Beast_Kneazle_Vox_Meow_Short_Play"), 30.0),
        "niffler" => ("magicalcreatures_niffler_akb", "Beast_Niffler_Foley_Step_Play", 0.3, Some("Beast_Niffler_Vox_Sniff_Play"), 18.0),
        "diricawl" => ("magicalcreatures_diricawl_akb", "Beast_Diricawl_Foley_Step_Play", 0.4, Some("Beast_Diricawl_Vox_Cluck_Play"), 20.0),
        "fwooper" => ("magicalcreatures_fwooper_akb", "Beast_Fwooper_Foley_Step_Play", 0.4, Some("Beast_Fwooper_Vox_Hoot_Medium_Play"), 26.0),
        "jobberknoll" => ("magicalcreatures_jobberknoll_akb", "Beast_Jobberknoll_Foley_Step_Play", 0.3, None, 0.0),
        "purpletoad" => ("magicalcreatures_giantpurpletoad_akb", "Beast_GiantPurpleToad_Foley_Step_Play", 0.6, Some("Beast_GiantPurpleToad_Vox_Croak_Medium_Play"), 18.0),
        "unicorn" => ("magicalcreatures_unicorn_akb", "Beast_Unicorn_Foley_Step_Play", 0.9, Some("Beast_Unicorn_Vox_Nicker_Play"), 30.0),
        "hippogriff" => ("magicalcreatures_hippogriff_akb", "Beast_Hippogriff_Foley_StepFront_Play", 0.9, Some("Beast_Hippogriff_Vox_Squawk_Small_Play"), 30.0),
        "thestral" => ("magicalcreatures_thestral_akb", "Beast_Thestral_Foley_Step_Play", 0.9, Some("Beast_Thestral_Vox_Breath_Play"), 30.0),
        "graphorn" => ("magicalcreatures_graphorn_akb", "Beast_Graphorn_Foley_Step_Play", 1.3, Some("Beast_Graphorn_Vox_Breath_Play"), 30.0),
        k => return wildlife_sounds(k),
    })
}

/// `OPENHL_SFX_WILDLIFE=0`: ambient wildlife (cats, chickens, rabbits, rats, squirrels, grouse,
/// owls, eagles), inferi and tomb protectors stay silent (before 2026-10-21).
pub fn wildlife_sfx_enabled() -> bool {
    static C: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    flag(&C, "OPENHL_SFX_WILDLIFE")
}

/// Stream W audio pass (2026-10-21): the rest of the creature roster's HL foley (each name and its
/// bank confirmed in the retail banks with `hlassets --example event_where`). An empty step is a
/// bird (no ground steps; its call still plays in the air, [`creature_foley`]).
fn wildlife_sounds(kind: &str) -> Option<(&'static str, &'static str, f32, Option<&'static str>, f32)> {
    if !wildlife_sfx_enabled() {
        return None;
    }
    Some(match kind {
        "cat" => ("ambientcreatures_cat_akb", "cat_steps", 0.4, Some("Greycat_meow"), 40.0),
        "chicken" => ("ambientcreatures_chicken_akb", "chicken_clucking", 0.6, Some("chicken_squak_rndm"), 14.0),
        "rabbit" => ("ambientcreatures_rabbit_akb", "rabbit_steps", 0.5, Some("rabbit_squeaks_rndm"), 45.0),
        "rat" => ("ambientcreatures_rat_akb", "rat_steps", 0.3, Some("rat_squeaks_rndm"), 20.0),
        "squirrel" => ("ambientcreatures_squirrel_akb", "Squirrel_steps", 0.4, Some("Squirrel_squeaks_rndm"), 30.0),
        "grouse" => ("ambientcreatures_grouse_akb", "", 0.0, Some("grouse_squak_rndm"), 25.0),
        "owl" => ("ambientcreatures_owl_akb", "", 0.0, Some("Owl_hoot"), 35.0),
        "eagle" => ("ambientcreatures_eagle_akb", "", 0.0, Some("eagle_call"), 45.0),
        "inferi" => ("enemies_inferi_akb", "Inferi_Foot_Impact", 0.9, None, 0.0),
        "tombprotector_minion" => ("enemies_tomb_protector_foley_akb", "Tomb_Protector_Minion_Foot_Impact", 1.0, Some("tomb_protector_creek_short_rndm"), 18.0),
        "tombprotector_grunt" | "tombprotector_boss" => ("enemies_tomb_protector_foley_akb", "tomb_protector_stone_impact", 2.0, Some("tomb_protector_creek_short_rndm"), 18.0),
        _ => return None,
    })
}

/// Creature steps admitted per second over all creatures (a spider nest is a patter, not a wall).
pub const CREATURE_STEPS_PER_S: f32 = 6.0;

#[derive(Default)]
pub struct CreatureTrack {
    last: Option<Vec3>,
    dist: f32,
    next_call: f32,
}

#[derive(Default)]
pub struct CreatureBudget {
    tokens: f32,
}

pub fn creature_foley(
    time: Res<Time>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    visuals: Query<(Entity, &CreatureVisual, &GlobalTransform)>,
    data: Query<(&Creature, Option<&CreatureState>)>,
    mut tracks: Local<HashMap<Entity, CreatureTrack>>,
    mut budget: Local<CreatureBudget>,
    mut writer: MessageWriter<SfxEvent>,
) {
    if !creatures_enabled() {
        return;
    }
    let dt = time.delta_secs();
    let now = time.elapsed_secs();
    budget.tokens = (budget.tokens + CREATURE_STEPS_PER_S * dt).min(CREATURE_STEPS_PER_S);
    let Some(cam) = cams.iter().next().map(GlobalTransform::translation) else { return };
    tracks.retain(|e, _| visuals.contains(*e));
    for (e, v, gt) in &visuals {
        let Ok((c, cs)) = data.get(v.data) else { continue };
        let Some((bank, step, stride, call, gap)) = creature_sounds(&c.kind) else { continue };
        let pos = gt.translation();
        let t = tracks.entry(e).or_default();
        let last = t.last.replace(pos);
        if pos.distance(cam) > HEAR_M {
            t.dist = 0.0;
            continue;
        }
        let defeated = cs.is_some_and(|s| s.phase == Phase::Defeated);
        let flying = cs.is_some_and(|s| s.flying);
        // A bird (no step event) keeps calling in the air; everything else is silent while flying.
        let bird = step.is_empty();
        if defeated || (flying && !bird) {
            t.dist = 0.0;
            continue;
        }
        // Steps by stride (a teleport / replication snap is not walking).
        if let Some(l) = last
            && !bird
            && !flying
        {
            let d = l.with_y(0.0).distance(pos.with_y(0.0));
            if d < 2.0 {
                t.dist += d;
            }
        }
        if !bird && t.dist >= stride {
            t.dist = 0.0;
            if budget.tokens >= 1.0 {
                budget.tokens -= 1.0;
                writer.write(hl(bank, step, pos).layered());
            }
        }
        // Idle calls, not mid-fight (combat cries are `net::combat`'s).
        if let Some(call) = call {
            if t.next_call == 0.0 {
                t.next_call = now + gap * (0.3 + 1.4 * jitter(e, 1));
            }
            let fighting = cs.is_some_and(CreatureState::in_combat);
            if now >= t.next_call {
                t.next_call = now + gap * (0.6 + 0.8 * jitter(e, now.to_bits()));
                if !fighting {
                    writer.write(hl(bank, call, pos));
                }
            }
        }
    }
}

fn jitter(e: Entity, salt: u32) -> f32 {
    let mut h = e.to_bits().wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(salt).wrapping_mul(0x2545_F491_4F6C_DD1D);
    h ^= h >> 31;
    ((h.wrapping_mul(0xBF58_476D_1CE4_E5B9) >> 40) as f32) / (1u64 << 24) as f32
}

// ---------------------------------------------------------------------------
// Swimming and underwater
// ---------------------------------------------------------------------------

pub const SWIM_BANK: &str = "foley_human_akb";

/// Seconds between surface strokes at `speed` (m/s); `None` = treading water (idle cadence).
pub fn stroke_interval(speed: f32) -> Option<f32> {
    if speed < 0.4 {
        None
    } else if speed < 2.6 {
        Some(1.1)
    } else {
        Some(0.75)
    }
}

#[derive(Default)]
pub struct SwimTrack {
    swimming: bool,
    stroke_t: f32,
}

pub fn swim_foley(
    sfx: Option<Res<Sfx>>,
    time: Res<Time>,
    cams: Query<(&GlobalTransform, Has<crate::water::UnderwaterFog>), With<Camera3d>>,
    bodies: Query<(Entity, &Locomotion, &GlobalTransform), (Without<ChildOf>, Without<CharacterVisual>)>,
    mut tracks: Local<HashMap<Entity, SwimTrack>>,
    mut under: Local<bool>,
    mut writer: MessageWriter<SfxEvent>,
) {
    if !swim_enabled() {
        return;
    }
    let dt = time.delta_secs();
    let Some((cam_tf, cam_under)) = cams.iter().next().map(|(t, u)| (t.translation(), u)) else { return };
    tracks.retain(|e, _| bodies.contains(*e));
    for (e, loc, tf) in &bodies {
        let swimming = loc.mode == MoveMode::Swim;
        if !swimming && !tracks.contains_key(&e) {
            continue;
        }
        let pos = tf.translation();
        let near = pos.distance(cam_tf) < HEAR_M;
        let t = tracks.entry(e).or_default();
        let was = std::mem::replace(&mut t.swimming, swimming);
        if near {
            if swimming && !was {
                writer.write(hl(SWIM_BANK, "Stu_Swim_Enter_Water", pos));
                t.stroke_t = 0.6;
            } else if !swimming && was {
                writer.write(hl(SWIM_BANK, "Stu_Swim_Exit_Water", pos));
            }
        }
        if !swimming {
            tracks.remove(&e);
            continue;
        }
        t.stroke_t -= dt;
        if t.stroke_t <= 0.0 {
            let (name, every) = match stroke_interval(loc.ground_speed) {
                Some(i) if i < 1.0 => ("Stu_Swim_Surface_Fast", i),
                Some(i) => ("Stu_Swim_Surface_Slow", i),
                None => ("Stu_Swim_Surface_Idle", 2.6),
            };
            t.stroke_t = every;
            if near {
                writer.write(hl(SWIM_BANK, name, pos).with_gain(-3.0));
            }
        }
    }
    // The listener's ears: under the surface.
    if cam_under != *under {
        *under = cam_under;
        // The submerged listener's low-pass (`OPENHL_SFX_UNDERWATER_LPF`).
        if let Some(sfx) = &sfx {
            sfx.set_underwater(cam_under);
        }
        writer.write(SfxEvent::ui(SWIM_BANK, SfxTarget::Id(fnv(if cam_under { "Hu_Swim_Dive" } else { "Hu_Swim_Surface" }))));
    }
    if let Some(sfx) = sfx {
        let want = cam_under.then(|| LoopWant { bank: SWIM_BANK, target: SfxTarget::Id(fnv("Hu_Swim_Dive_Hold_Loop_Start")), gain_db: -6.0, pos: cam_tf });
        super::set_loop(&sfx, "underwater", want);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flaps_beat_on_hover_and_climb_not_in_a_glide() {
        assert!(flap_interval(1.0, 0.0).is_some());
        assert!(flap_interval(20.0, 3.0).is_some());
        assert_eq!(flap_interval(25.0, -2.0), None);
        assert!(flap_interval(1.0, 0.0).unwrap() < flap_interval(8.0, 0.0).unwrap());
    }

    #[test]
    fn strokes_quicken_with_speed() {
        assert_eq!(stroke_interval(0.1), None);
        assert!(stroke_interval(4.0).unwrap() < stroke_interval(1.0).unwrap());
    }

    #[test]
    fn every_mount_and_listed_creature_has_hl_events() {
        for k in [MountKind::Hippogriff, MountKind::Graphorn, MountKind::Thestral] {
            let s = mount_sounds(k);
            assert!(s.bank.starts_with("magicalcreatures_") && s.bank.ends_with("_akb"));
            assert!(s.steps.iter().all(|n| n.contains("Step")));
        }
        assert!(mount_sounds(MountKind::Graphorn).flap.is_none(), "the graphorn never flies");
        for k in ["troll", "spider", "wolf", "mooncalf", "graphorn"] {
            assert!(creature_sounds(k).is_some(), "{k}");
        }
        assert!(creature_sounds("darkwizard").is_none(), "humanoids use human footsteps");
    }

    /// Stream W: the rest of the roster's banks are HL's ambient-creature / enemy banks; birds have
    /// no step but a call; the goblins (human-rigged) stay on human footsteps.
    #[test]
    fn wildlife_and_undead_have_hl_events() {
        if !wildlife_sfx_enabled() {
            return;
        }
        for k in ["cat", "chicken", "rabbit", "rat", "squirrel", "inferi", "tombprotector_minion", "tombprotector_grunt", "tombprotector_boss"] {
            let (bank, step, stride, ..) = creature_sounds(k).unwrap_or_else(|| panic!("{k}"));
            assert!((bank.starts_with("ambientcreatures_") || bank.starts_with("enemies_")) && bank.ends_with("_akb"), "{k}: {bank}");
            assert!(!step.is_empty() && stride > 0.0, "{k}");
        }
        for k in ["owl", "eagle", "grouse"] {
            let (_, step, _, call, gap) = creature_sounds(k).unwrap_or_else(|| panic!("{k}"));
            assert!(step.is_empty() && call.is_some() && gap > 0.0, "{k} is a bird: calls, no steps");
        }
        assert!(creature_sounds("goblin_melee").is_none());
    }

    #[test]
    fn foley_systems_initialise() {
        use bevy::ecs::system::IntoSystem;
        let mut w = World::new();
        w.init_resource::<Time>();
        w.init_resource::<Messages<SfxEvent>>();
        let mut a = IntoSystem::into_system(mount_foley);
        a.initialize(&mut w);
        let mut b = IntoSystem::into_system(creature_foley);
        b.initialize(&mut w);
        let mut c = IntoSystem::into_system(swim_foley);
        c.initialize(&mut w);
    }
}
