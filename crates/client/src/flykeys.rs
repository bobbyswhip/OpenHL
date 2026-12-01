//! Flying Keys (HL quest `COM_19` "The Daedalian Keys"; rules in `shared::flykeys`, authority in
//! `server::flykeys`): the presentation of the server's shared keys and the claimer's slap.
//!
//! The objects layer already draws HL's own placed actors: each castle level's
//! `BP_FlyingKeySplineFollower` (`SK_HW_TreasureCabinet_Wall_Key`) and `BP_HW_FlyingKey_Cabinet`
//! (`SK_HW_FlyingKey_Cabinet_Master`). This module moves that key object where the server's
//! [`FlyingKey`] says (eased between 20 Hz updates; the idle hover and the slap sweep run on this
//! client's own clock, so they are smooth), and plays HL's clips on both skeletal parts
//! (`/Game/Animation/Environment/Hogwarts/FlyingKeyCabinet/`, decoded natively through `props://`):
//! `FlyingKey_Key_Flutter_Loop_anm` while the key is alive, a `FlyingKey_Key_Splat_<side>_<A|B>_anm`
//! on each missed slap, and `FlyingKey_Cabinet_Open_Loot_anm` / `_Open_XP_anm` when it is caught
//! (`_Closed_anm` when the cabinet shuts again). Sounds are HL's `puzzles_bp_hw_flyingkey_cabinet_akb`
//! events, effects HL's `VFX_NS_KeySparkle_*` / `VFX_NS_FlyingKey_Splat` (through the spell
//! library's Niagara runtime).
//!
//! The slap: while this player is the claimer and the key is at its cabinet, HL's legend bar shows
//! "{Interact} Slap the key" (`hlui::hints`), and the Interact key sends [`FlyingKeySlap`] with this
//! client's sweep clock (the server decides). Scripted clients (`--bot`) slap on their own: one
//! deliberate miss, then a hit.
//!
//! The deposit (`shared::flykeys`, COM_19's house chests): near this player's own house chest
//! (`BP_HouseChest_C`) with House Tokens in the bag, the legend bar shows "{Interact} Deposit House
//! Tokens" and the Interact key sends [`TokenDeposit`] (scripted clients deposit on their own). The
//! server's [`HouseChestSync`] poses every chest from this player's own count with HL's
//! `ABP_House_Chests_Collectibles` clips (`/Game/Animation/Environment/Hogwarts/HouseChests/`:
//! `HouseChest_Empty_anm`, `HouseChest_Token_01..16_anm`, `HouseChest_Open_anm`) and plays HL's
//! `interactiveobjects_bp_housechest_akb` token-drop / open events (everyone near hears a deposit).
//!
//! `OPENHL_FLYING_KEYS=0`: off (the placed keys stay where HL put them, as before).

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;

use bevy::{animation::AnimatedBy, gltf::GltfNode, prelude::*};
use lightyear::prelude::{Connected, MessageSender, client::Remote};
use shared::{
    combat::PlayerId,
    flykeys::{self as fk, FlyingKey, FlyingKeySlap, HouseChestSync, KeyPhase, Opened, TokenDeposit},
    net::ReliableChannel,
};

use crate::{
    anim::retarget,
    camera::{InputBlocked, InputSource, LocalPlayer},
    net::NetClient,
    objects::{SkeletalPart, WorldObject},
};

const ANIM_DIR: &str = "/Game/Animation/Environment/Hogwarts/FlyingKeyCabinet/";
/// Key clips: the flutter loop, then the four splats (Left A, Left B, Right A, Right B).
const KEY_CLIPS: [&str; 5] = ["FlyingKey_Key_Flutter_Loop_anm", "FlyingKey_Key_Splat_Left_A_anm", "FlyingKey_Key_Splat_Left_B_anm", "FlyingKey_Key_Splat_Right_A_anm", "FlyingKey_Key_Splat_Right_B_anm"];
/// Cabinet clips: closed, open with loot, open with XP.
const CABINET_CLIPS: [&str; 3] = ["FlyingKey_Cabinet_Closed_anm", "FlyingKey_Cabinet_Open_Loot_anm", "FlyingKey_Cabinet_Open_XP_anm"];
const KEY_CLASS: &str = "BP_FlyingKeySplineFollower_C";
const CABINET_CLASS: &str = "BP_HW_FlyingKey_Cabinet_C";

/// HL's Niagara for the key (loaded with the spell library: `worldfx`'s `EXTRA_SYSTEMS` hook).
pub const TRAIL_FX: &str = "/Game/VFX/Niagara/Interactables/VFX_NS_KeySparkle_Trail_Light";
pub const BURST_LIGHT_FX: &str = "/Game/VFX/Niagara/Interactables/VFX_NS_KeySparkle_Burst_Light";
pub const BURST_HEAVY_FX: &str = "/Game/VFX/Niagara/Interactables/VFX_NS_KeySparkle_Burst_Heavy";
pub const SPLAT_FX: &str = "/Game/VFX/Niagara/Interactables/VFX_NS_FlyingKey_Splat";
pub const FX_SYSTEMS: [&str; 4] = [TRAIL_FX, BURST_LIGHT_FX, BURST_HEAVY_FX, SPLAT_FX];

/// `OPENHL_FLYING_KEYS=0`: off.
pub fn enabled() -> bool {
    std::env::var("OPENHL_FLYING_KEYS").as_deref() != Ok("0")
}

/// HL's legend bar shows "Slap the key" while this is true (read by `hlui::hints`).
#[derive(Resource, Default)]
pub struct SlapPrompt(pub bool);

/// HL's legend bar shows "Deposit House Tokens" while this is true (read by `hlui::hints`).
#[derive(Resource, Default)]
pub struct DepositPrompt(pub bool);

/// rc171-play (bots only): a scripted client slaps as a person does instead of on the window (the bot's
/// `flykey` step sets it): it starts [`HUMAN_REACT_S`] after the prompt, aims each press at the key crossing
/// the keyhole with a timing error of `OPENHL_BOT_SLAP_SD` s (default [`HUMAN_SLAP_SD`]), and presses at most
/// every [`HUMAN_GAP_S`].
#[derive(Resource, Default)]
pub struct BotHumanSlap(pub bool);

/// rc171-play: a person reads the prompt before the first press (s).
pub const HUMAN_REACT_S: f32 = 1.2;
/// rc171-play: the least time between a person's presses (s).
pub const HUMAN_GAP_S: f32 = 0.45;
/// rc171-play: a person's timing error on a key swinging past at a steady beat (s, one standard deviation).
pub const HUMAN_SLAP_SD: f32 = 0.12;

/// rc171-play: the sweep time a person presses at next, from sweep time `from`: the first centre crossing at or
/// after `from`, plus `err` s.
pub fn human_press_at(from: f32, d: fk::Difficulty, err: f32) -> f32 {
    let half = std::f32::consts::PI / d.speed();
    (from / half).ceil() * half + err
}

/// Guidance pass (fun-review backlog 3): standing at your own house chest with no House Tokens to
/// deposit; the Interact key then opens the house project (`hlui::project`).
#[derive(Resource, Default)]
pub struct NearHouseChest(pub bool);

const CHEST_ANIM_DIR: &str = "/Game/Animation/Environment/Hogwarts/HouseChests/";

/// The chest clips in [`fk::chest_clip`] order: empty, 1..16 tokens, open.
fn chest_clip_names() -> Vec<String> {
    let mut v = vec!["HouseChest_Empty_anm".to_owned()];
    v.extend((1..=fk::TOKENS_FOR_CHEST).map(|n| format!("HouseChest_Token_{n:02}_anm")));
    v.push("HouseChest_Open_anm".into());
    v
}

/// This player's house chest progress and the chests' presentation.
#[derive(Resource, Default)]
struct Chests {
    deposited: u8,
    opened: bool,
    /// The server has told us (a login sync or a deposit).
    known: bool,
    /// Object id → root entity of every placed `BP_HouseChest_C`.
    objects: HashMap<String, Entity>,
    glbs: Vec<Handle<Gltf>>,
    clips: Option<ClipSet>,
    requested: bool,
    failed: bool,
    /// The bot's last deposit attempt.
    bot_last: f32,
}

/// On a chest's skeletal part: the clip it shows.
#[derive(Component)]
struct ChestAnim {
    playing: Option<usize>,
}

/// One clip set, retargeted once: (graph, nodes, durations).
#[derive(Clone)]
struct ClipSet {
    graph: Handle<AnimationGraph>,
    nodes: Vec<AnimationNodeIndex>,
    durations: Vec<f32>,
}

#[derive(Resource, Default)]
struct Clips {
    key_glbs: Vec<Handle<Gltf>>,
    cab_glbs: Vec<Handle<Gltf>>,
    key: Option<ClipSet>,
    cabinet: Option<ClipSet>,
    requested: bool,
    failed: bool,
}

/// This client's view of each key: its clock, what it last saw, its effects.
#[derive(Default)]
struct View {
    /// Local phase clock (s), resynced to the server's `t`.
    t: f32,
    last_t: f32,
    phase: Option<KeyPhase>,
    splats: u8,
    trail: Vec<Entity>,
    next_flutter: f32,
}

#[derive(Resource, Default)]
struct Views {
    keys: HashMap<String, View>,
    /// Object id → root entity (keys and cabinets the objects layer has spawned).
    objects: HashMap<String, Entity>,
    /// The bot's slaps this round: (cabinet, misses sent, last slap at).
    bot: Option<(String, u8, f32)>,
    /// rc171-play [`BotHumanSlap`]: (cabinet, sweep time of the next press) and the timing error's generator.
    human: Option<(String, f32)>,
    rng: u64,
}

/// rc171-play: a normal draw (Box-Muller on xorshift64*), sd 1.
fn gauss(rng: &mut u64) -> f32 {
    let mut u = || {
        if *rng == 0 {
            *rng = 0x9E37_79B9_7F4A_7C15;
        }
        *rng ^= *rng >> 12;
        *rng ^= *rng << 25;
        *rng ^= *rng >> 27;
        ((rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    };
    let (a, b) = (u(), u());
    (-2.0 * a.ln()).sqrt() * (std::f32::consts::TAU * b).cos()
}

fn human_sd() -> f32 {
    std::env::var("OPENHL_BOT_SLAP_SD").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(HUMAN_SLAP_SD)
}

/// On a skeletal part's scene entity this module animates.
#[derive(Component)]
struct FkAnim {
    key: bool,
    /// The clip playing, and when a splat hands back to the flutter loop.
    playing: Option<usize>,
    back_at: f32,
}

pub struct FlyingKeysClientPlugin;

impl Plugin for FlyingKeysClientPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SlapPrompt>().init_resource::<DepositPrompt>().init_resource::<NearHouseChest>().init_resource::<BotHumanSlap>();
        if !enabled() {
            info!("flykeys: off (OPENHL_FLYING_KEYS=0)");
            return;
        }
        app.init_resource::<Clips>()
            .init_resource::<Views>()
            .init_resource::<Chests>()
            .add_systems(Update, (load_clips, index_objects, drive_keys, slap_input, bind_anims, drive_anims).chain().in_set(crate::net::NetSet))
            .add_systems(Update, (receive_chest_sync, deposit_input, load_chest_clips, bind_chest_anims, drive_chest_anims).chain().in_set(crate::net::NetSet));
    }
}

fn anim_package(name: &str) -> String {
    format!("{ANIM_DIR}{name}")
}

/// Loads HL's key / cabinet clips (decoded on first use) once a key has been replicated, and
/// retargets them by bone name once loaded.
fn load_clips(
    mut clips: ResMut<Clips>,
    keys: Query<(), (With<FlyingKey>, With<Remote>)>,
    server: Res<AssetServer>,
    gltfs: Res<Assets<Gltf>>,
    nodes: Res<Assets<GltfNode>>,
    mut anim_clips: ResMut<Assets<AnimationClip>>,
    mut graphs: ResMut<Assets<AnimationGraph>>,
) {
    if clips.failed || (clips.key.is_some() && clips.cabinet.is_some()) {
        return;
    }
    if !clips.requested {
        if keys.is_empty() {
            return;
        }
        clips.requested = true;
        let load = |n: &&str| crate::skel_native::prop(&anim_package(n)).map(|p| server.load::<Gltf>(p));
        let k: Option<Vec<Handle<Gltf>>> = KEY_CLIPS.iter().map(load).collect();
        let c: Option<Vec<Handle<Gltf>>> = CABINET_CLIPS.iter().map(load).collect();
        match (k, c) {
            (Some(k), Some(c)) => {
                clips.key_glbs = k;
                clips.cab_glbs = c;
            }
            _ => {
                warn!("flykeys: no game install for HL's key clips; keys move without animation");
                clips.failed = true;
            }
        }
        return;
    }
    let mut build = |glbs: &[Handle<Gltf>]| -> Option<Option<ClipSet>> {
        if glbs.iter().any(|h| server.load_state(h).is_failed()) {
            return Some(None);
        }
        if !glbs.iter().all(|h| server.is_loaded_with_dependencies(h)) {
            return None;
        }
        let mut graph = AnimationGraph::new();
        let root = graph.root;
        let (mut out_nodes, mut durations) = (vec![], vec![]);
        for h in glbs {
            let g = gltfs.get(h)?;
            let clip_h = g.animations.first()?.clone();
            let map = retarget::target_names(g, &nodes);
            let mut clip = anim_clips.get_mut(&clip_h)?;
            retarget::retarget_clip(&mut clip, &map);
            durations.push(clip.duration().max(1e-3));
            out_nodes.push(graph.add_clip(clip_h, 1.0, root));
        }
        Some(Some(ClipSet { graph: graphs.add(graph), nodes: out_nodes, durations }))
    };
    if clips.key.is_none() {
        let glbs = clips.key_glbs.clone();
        match build(&glbs) {
            Some(Some(s)) => {
                info!("flykeys: HL key clips ready ({:?} s)", s.durations);
                clips.key = Some(s);
            }
            Some(None) => {
                warn!("flykeys: HL's key clips failed to load");
                clips.failed = true;
            }
            None => {}
        }
    }
    if clips.cabinet.is_none() && !clips.failed {
        let glbs = clips.cab_glbs.clone();
        match build(&glbs) {
            Some(Some(s)) => {
                info!("flykeys: HL cabinet clips ready ({:?} s)", s.durations);
                clips.cabinet = Some(s);
            }
            Some(None) => {
                warn!("flykeys: HL's cabinet clips failed to load");
                clips.failed = true;
            }
            None => {}
        }
    }
}

/// Keeps the id → entity index of the placed keys and cabinets (they stream in and out).
fn index_objects(mut views: ResMut<Views>, added: Query<(Entity, &WorldObject), Added<WorldObject>>, all: Query<(Entity, &WorldObject)>, mut removed: RemovedComponents<WorldObject>) {
    for (e, o) in &added {
        if o.class == KEY_CLASS || o.class == CABINET_CLASS {
            views.objects.insert(o.id.clone(), e);
        }
    }
    if removed.read().next().is_some() {
        let live: std::collections::HashSet<Entity> = all.iter().map(|(e, _)| e).collect();
        views.objects.retain(|_, e| live.contains(e));
    }
}

/// Where this client draws the key now (`t`: its local phase clock).
fn draw_pos(k: &FlyingKey, t: f32) -> Vec3 {
    match k.phase {
        KeyPhase::Idle => fk::idle_pos(k.pos, t),
        KeyPhase::Slap => k.slap_at(t),
        _ => k.pos,
    }
}

/// The server's keys move the placed key objects; phase edges play HL's sounds and effects.
fn drive_keys(
    mut commands: Commands,
    time: Res<Time>,
    mut views: ResMut<Views>,
    keys: Query<Ref<FlyingKey>, With<Remote>>,
    mut objects: Query<(&mut Transform, &mut Visibility), With<WorldObject>>,
    mut sfx: MessageWriter<crate::sfx::SfxEvent>,
    lib: Option<Res<crate::spellvfx::Library>>,
    me: Query<&PlayerId, With<LocalPlayer>>,
    mut prompt: ResMut<SlapPrompt>,
    mut effects: Query<&mut crate::spellvfx::Effect>,
) {
    let dt = time.delta_secs();
    let now = time.elapsed_secs();
    let mine = me.single().ok().map(|p| p.0);
    let mut want_prompt = false;
    let views = &mut *views;
    for k in &keys {
        let v = views.keys.entry(k.cabinet.clone()).or_default();
        // The phase clock: run locally, snap to the server's on a phase change or drift.
        let edge = v.phase != Some(k.phase);
        if edge || (k.is_changed() && (k.t - v.last_t).abs() > 1e-4 && (v.t - k.t).abs() > 0.25) {
            v.t = k.t;
        } else {
            v.t += dt;
        }
        v.last_t = k.t;
        let pos = draw_pos(&k, v.t);
        // Phase edges: HL's sounds and effects (not on first sight: a late join or stream-in).
        if edge && let Some(was) = v.phase {
            let fx = |commands: &mut Commands, path: &str, at: Vec3, follow: Option<Entity>| lib.as_deref().filter(|l| l.ready()).map(|l| crate::spellvfx::play_system(commands, l, path, at, Vec3::Y, follow).effects).unwrap_or_default();
            match k.phase {
                KeyPhase::Fleeing => {
                    sfx.write(crate::sfx::foley::hl(fk::BANK, fk::SFX_FLY_BURST, pos));
                    fx(&mut commands, BURST_LIGHT_FX, pos, None);
                    let follow = views.objects.get(&k.key).copied();
                    v.trail = fx(&mut commands, TRAIL_FX, pos, follow);
                }
                KeyPhase::Slap => {
                    sfx.write(crate::sfx::foley::hl(fk::BANK, fk::SFX_ENTER, pos));
                }
                KeyPhase::Open => {
                    sfx.write(crate::sfx::foley::hl(fk::BANK, fk::SFX_SOLVE, k.anchor));
                    fx(&mut commands, BURST_HEAVY_FX, k.anchor, None);
                }
                _ => {}
            }
            if was == KeyPhase::Fleeing || k.phase == KeyPhase::Idle {
                for e in v.trail.drain(..) {
                    if let Ok(mut f) = effects.get_mut(e) {
                        f.max_age = 0.0;
                    }
                    commands.entity(e).try_insert(crate::spellvfx::StopEffect);
                }
            }
        }
        if k.splats != v.splats {
            if k.splats > v.splats && k.phase == KeyPhase::Slap {
                let n = k.splats as usize;
                sfx.write(crate::sfx::foley::hl(fk::BANK, fk::SFX_SMASH[n % fk::SFX_SMASH.len()], pos));
                if let Some(l) = lib.as_deref().filter(|l| l.ready()) {
                    crate::spellvfx::play_system(&mut commands, l, SPLAT_FX, pos, Vec3::Y, None);
                }
            }
            v.splats = k.splats;
        }
        if matches!(k.phase, KeyPhase::Fleeing | KeyPhase::Slap) && now >= v.next_flutter {
            sfx.write(crate::sfx::foley::hl(fk::BANK, fk::SFX_FLUTTER, pos));
            v.next_flutter = now + 2.0;
        }
        v.phase = Some(k.phase);
        if k.phase == KeyPhase::Slap && mine == Some(k.claimer) {
            want_prompt = true;
        }
        // Move the placed key (eased toward the server's 20 Hz path; the idle hover and the sweep
        // are already smooth).
        let Some(&e) = views.objects.get(&k.key) else { continue };
        let Ok((mut tf, mut vis)) = objects.get_mut(e) else { continue };
        let show = if k.phase.key_visible() { Visibility::Inherited } else { Visibility::Hidden };
        if *vis != show {
            *vis = show;
        }
        let ease = if k.phase == KeyPhase::Fleeing { 1.0 - (-dt * 12.0).exp() } else { 1.0 };
        let step = (pos - tf.translation) * ease;
        tf.translation += step;
        // Facing: along its flight; at the cabinet, into the keyhole.
        let face = if k.phase == KeyPhase::Slap { -k.axis.cross(Vec3::Y) } else { step.with_y(0.0) };
        if face.length_squared() > 1e-6 {
            let want = Transform::IDENTITY.looking_to(face.normalize(), Vec3::Y).rotation;
            tf.rotation = tf.rotation.slerp(want, 1.0 - (-dt * 8.0).exp());
        }
    }
    if prompt.0 != want_prompt {
        prompt.0 = want_prompt;
    }
}

/// The claimer's slap: the Interact key (scripted clients slap on their own), with this client's
/// sweep clock.
fn slap_input(
    time: Res<Time>,
    keys_in: Option<Res<ButtonInput<KeyCode>>>,
    blocked: Option<Res<InputBlocked>>,
    source: Option<Res<InputSource>>,
    human: Res<BotHumanSlap>,
    mut views: ResMut<Views>,
    keys: Query<&FlyingKey, With<Remote>>,
    me: Query<&PlayerId, With<LocalPlayer>>,
    mut tx: Query<&mut MessageSender<FlyingKeySlap>, (With<NetClient>, With<Connected>)>,
    mut sfx: MessageWriter<crate::sfx::SfxEvent>,
) {
    let Ok(mine) = me.single().map(|p| p.0) else { return };
    let Some(k) = keys.iter().find(|k| k.phase == KeyPhase::Slap && k.claimer == mine) else {
        views.bot = None;
        views.human = None;
        return;
    };
    let Some(t) = views.keys.get(&k.cabinet).map(|v| v.t) else { return };
    let now = time.elapsed_secs();
    let scripted = source.as_deref() == Some(&InputSource::Scripted);
    let press = if scripted && human.0 {
        // rc171-play: a person's press: read the prompt, then aim at each pass of the keyhole, off by a little.
        let sd = human_sd();
        let d = k.difficulty;
        let fresh = views.human.as_ref().is_none_or(|h| h.0 != k.cabinet);
        if fresh {
            let err = gauss(&mut views.rng) * sd;
            views.human = Some((k.cabinet.clone(), human_press_at(t + HUMAN_REACT_S, d, err)));
        }
        let due = views.human.as_ref().is_some_and(|h| t >= h.1);
        if due {
            let err = gauss(&mut views.rng) * sd;
            views.human = Some((k.cabinet.clone(), human_press_at(t + HUMAN_GAP_S, d, err)));
        }
        due
    } else if scripted {
        // One deliberate miss (at the sweep's edge), then a hit, ~half a second apart.
        let (cab, misses, last) = views.bot.get_or_insert_with(|| (k.cabinet.clone(), 0, now));
        if *cab != k.cabinet {
            *cab = k.cabinet.clone();
            *misses = 0;
        }
        let ready = now - *last > 0.8;
        let hit = fk::slap_hits(t, k.difficulty);
        let edge = fk::slap_offset_m(t, k.difficulty).abs() > fk::SWEEP_CM * 0.009;
        let go = ready && if *misses == 0 { edge && !hit } else { hit };
        if go {
            *last = now;
            *misses = misses.saturating_add(1);
        }
        go
    } else {
        !blocked.is_some_and(|b| b.0) && keys_in.is_some_and(|k| k.just_pressed(crate::bindings::key(crate::bindings::Act::Interact)))
    };
    if !press {
        return;
    }
    let Ok(mut tx) = tx.single_mut() else { return };
    tx.send::<ReliableChannel>(FlyingKeySlap { cabinet: k.cabinet.clone(), t });
    sfx.write(crate::sfx::foley::hl(fk::BANK, fk::SFX_SLAP, k.slap_at(t)));
    info!("flykeys: slap at t {t:.2} (offset {:.0} cm, window {:.0} cm)", fk::slap_offset_m(t, k.difficulty) * 100.0, k.difficulty.radius_cm());
}

/// HL's clips onto the placed key's and cabinet's skeletal parts (once each scene has spawned).
fn bind_anims(
    mut commands: Commands,
    clips: Res<Clips>,
    views: Res<Views>,
    objects: Query<&WorldObject>,
    children: Query<&Children>,
    parts: Query<(Entity, &SkeletalPart), Without<FkAnim>>,
    names: Query<&Name>,
) {
    for (id, &root) in &views.objects {
        let Ok(o) = objects.get(root) else { continue };
        let is_key = o.class == KEY_CLASS;
        let Some(set) = (if is_key { clips.key.as_ref() } else { clips.cabinet.as_ref() }) else { continue };
        for d in children.iter_descendants(root) {
            let Ok((scene, sk)) = parts.get(d) else { continue };
            if !sk.ready || !sk.bound {
                continue;
            }
            for b in children.iter_descendants(scene) {
                if let Ok(n) = names.get(b) {
                    commands.entity(b).insert((retarget::bone_id(n.as_str()), AnimatedBy(scene)));
                }
            }
            commands.entity(scene).insert((AnimationPlayer::default(), AnimationGraphHandle(set.graph.clone()), FkAnim { key: is_key, playing: None, back_at: 0.0 }));
            debug!("flykeys: HL clips bound on {id}");
        }
    }
}

/// Which clip each part plays: the key flutters (a splat on each miss), the cabinet opens on a
/// catch and closes when the server shuts it.
fn drive_anims(
    time: Res<Time>,
    clips: Res<Clips>,
    views: Res<Views>,
    keys: Query<&FlyingKey, With<Remote>>,
    parents: Query<&ChildOf>,
    objects: Query<&WorldObject>,
    mut anims: Query<(Entity, &mut FkAnim, &mut AnimationPlayer)>,
    mut seen: Local<HashMap<Entity, (KeyPhase, u8)>>,
) {
    let now = time.elapsed_secs();
    let by_obj: HashMap<&str, &FlyingKey> = keys.iter().flat_map(|k| [(k.key.as_str(), k), (k.cabinet.as_str(), k)]).collect();
    for (e, mut a, mut player) in &mut anims {
        // The object this part belongs to (its root carries `WorldObject`).
        let Some(id) = parents.iter_ancestors(e).find_map(|p| objects.get(p).ok()).map(|o| o.id.as_str()) else { continue };
        let Some(k) = by_obj.get(id) else { continue };
        let Some(set) = (if a.key { clips.key.as_ref() } else { clips.cabinet.as_ref() }) else { continue };
        let last = seen.insert(e, (k.phase, k.splats));
        let first = last.is_none();
        let (was_phase, was_splats) = last.unwrap_or((k.phase, k.splats));
        let local_t = views.keys.get(&k.cabinet).map_or(k.t, |v| v.t);
        let play = |a: &mut FkAnim, player: &mut AnimationPlayer, i: usize, looped: bool, seek: f32| {
            player.stop_all();
            let act = player.play(set.nodes[i]);
            if looped {
                act.repeat();
            }
            act.seek_to(seek.min(set.durations[i]));
            a.playing = Some(i);
        };
        if a.key {
            if k.splats != was_splats && k.phase == KeyPhase::Slap {
                // HL's splat toward the side the key was on: Left / Right, A / B alternating.
                let left = fk::slap_offset_m(local_t, k.difficulty) < 0.0;
                let i = 1 + if left { 0 } else { 2 } + (k.splats as usize % 2);
                play(&mut a, &mut player, i, false, 0.0);
                a.back_at = now + set.durations[i];
            } else if a.playing.is_none() || (a.playing != Some(0) && now >= a.back_at) {
                play(&mut a, &mut player, 0, true, 0.0);
            }
        } else {
            let want = match (k.phase, k.opened) {
                (KeyPhase::Open, Opened::Xp) => Some(2),
                (KeyPhase::Open, _) => Some(1),
                (KeyPhase::Cooling, _) if was_phase == KeyPhase::Open && !first => Some(0),
                _ => None,
            };
            if let Some(i) = want
                && a.playing != Some(i)
            {
                // Streamed in (or joined) mid-way: the pose it has reached by now.
                let seek = if first { local_t } else { 0.0 };
                play(&mut a, &mut player, i, false, seek);
                info!("flykeys: cabinet {id}: {}", CABINET_CLIPS[i]);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// House chests: the token deposit
// ---------------------------------------------------------------------------

/// The server's [`HouseChestSync`]: this player's count (login / own deposits) and everyone's
/// deposits' sounds.
fn receive_chest_sync(
    mut chests: ResMut<Chests>,
    mut rx: Query<&mut lightyear::prelude::MessageReceiver<HouseChestSync>, With<NetClient>>,
    me: Query<&PlayerId, With<LocalPlayer>>,
    objects: Query<&GlobalTransform, With<WorldObject>>,
    mut sfx: MessageWriter<crate::sfx::SfxEvent>,
) {
    let mine = me.single().ok().map(|p| p.0);
    let Ok(mut rx) = rx.single_mut() else { return };
    for ev in rx.receive() {
        let at = chests.objects.get(&ev.chest).and_then(|e| objects.get(*e).ok()).map(|g| g.translation());
        if Some(ev.player) == mine || ev.chest.is_empty() {
            chests.deposited = ev.deposited;
            chests.opened = ev.opened;
            chests.known = true;
            info!("flykeys: house chest {}: {} token(s){}{}", if ev.chest.is_empty() { "(login)" } else { ev.chest.as_str() }, ev.deposited, if ev.opened { ", open" } else { "" }, if ev.reward.is_empty() { String::new() } else { format!(", reward {:?}", ev.reward) });
        }
        if ev.added > 0
            && let Some(at) = at
        {
            sfx.write(crate::sfx::foley::hl(fk::CHEST_BANK, fk::SFX_TOKEN_DROP, at));
            if ev.opened && ev.deposited >= fk::TOKENS_FOR_CHEST && Some(ev.player) == mine {
                sfx.write(crate::sfx::foley::hl(fk::CHEST_BANK, fk::SFX_CHEST_OPEN, at));
            }
        }
    }
}

/// The nearest of this player's house chests within reach, if a deposit could go ahead.
fn deposit_target<'a>(chests: &'a Chests, at: Vec3, house: Option<shared::appearance::House>, held: u32, objects: &Query<(&GlobalTransform, &WorldObject)>) -> Option<&'a str> {
    if held == 0 || chests.deposited >= fk::TOKENS_FOR_CHEST {
        return None;
    }
    chests
        .objects
        .iter()
        .filter_map(|(id, e)| {
            let (g, o) = objects.get(*e).ok()?;
            let house_ok = house.is_none_or(|h| fk::chest_house(o_house(o)) == h);
            let d = g.translation().distance(at);
            (house_ok && d <= fk::CHEST_REACH_M - 0.2).then_some((id.as_str(), d))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(id, _)| id)
}

/// Guidance pass: one of this player's own house chests is within reach (tokens or not).
fn own_chest_near(chests: &Chests, at: Vec3, house: Option<shared::appearance::House>, objects: &Query<(&GlobalTransform, &WorldObject)>) -> bool {
    chests.objects.values().filter_map(|e| objects.get(*e).ok()).any(|(g, o)| house.is_none_or(|h| fk::chest_house(o_house(o)) == h) && g.translation().distance(at) <= fk::CHEST_REACH_M - 0.2)
}

/// A placed chest's `House` (the objects layer keeps only the id and class here: the house is in
/// the id's level, `SUB_HufflepuffBasement_Tech:BP_HouseChest4_2`).
fn o_house(o: &WorldObject) -> Option<&'static str> {
    let l = o.id.to_ascii_lowercase();
    Some(if l.contains("hufflepuff") {
        "HOUSE_HUFFLEPUFF"
    } else if l.contains("ravenclaw") {
        "HOUSE_RAVENCLAW"
    } else if l.contains("slytherin") {
        "HOUSE_SLYTHERIN"
    } else {
        "HOUSE_GRYFFINDOR"
    })
}

/// Near this player's own chest with tokens: the prompt, and the Interact key deposits (scripted
/// clients deposit on their own).
fn deposit_input(
    time: Res<Time>,
    keys_in: Option<Res<ButtonInput<KeyCode>>>,
    blocked: Option<Res<InputBlocked>>,
    source: Option<Res<InputSource>>,
    mut chests: ResMut<Chests>,
    added: Query<(Entity, &WorldObject), Added<WorldObject>>,
    objects: Query<(&GlobalTransform, &WorldObject)>,
    me: Query<(&GlobalTransform, Option<&shared::appearance::Appearance>), With<LocalPlayer>>,
    inv: Option<Res<crate::inventory::PlayerInventory>>,
    mut tx: Query<&mut MessageSender<TokenDeposit>, (With<NetClient>, With<Connected>)>,
    mut prompt: ResMut<DepositPrompt>,
    mut near_chest: Option<ResMut<NearHouseChest>>,
) {
    for (e, o) in &added {
        if o.class == fk::CHEST_CLASS {
            chests.objects.insert(o.id.clone(), e);
        }
    }
    chests.objects.retain(|_, e| objects.contains(*e));
    let held = inv.as_deref().map_or(0, |i| i.items.iter().filter(|s| s.id == fk::TOKEN_ITEM).map(|s| s.qty).sum());
    let target = me.single().ok().and_then(|(g, look)| deposit_target(&chests, g.translation(), look.map(|l| l.house), held, &objects)).map(str::to_owned);
    if prompt.0 != target.is_some() {
        prompt.0 = target.is_some();
    }
    // Guidance pass: nothing to deposit, but at your own chest: Interact opens the house project.
    let at_chest = target.is_none()
        && crate::hlui::project::interact_enabled()
        && me.single().ok().is_some_and(|(g, look)| own_chest_near(&chests, g.translation(), look.map(|l| l.house), &objects));
    if let Some(n) = near_chest.as_deref_mut()
        && n.0 != at_chest
    {
        n.0 = at_chest;
    }
    if at_chest && source.as_deref() != Some(&InputSource::Scripted) && !blocked.as_ref().is_some_and(|b| b.0) && keys_in.as_ref().is_some_and(|k| k.just_pressed(crate::bindings::key(crate::bindings::Act::Interact))) {
        info!("flykeys: house chest: opening the house project");
        crate::hlui::project::open();
    }
    let Some(chest) = target else { return };
    let now = time.elapsed_secs();
    let press = if source.as_deref() == Some(&InputSource::Scripted) {
        let go = now - chests.bot_last > 2.0;
        if go {
            chests.bot_last = now;
        }
        go
    } else {
        !blocked.is_some_and(|b| b.0) && keys_in.is_some_and(|k| k.just_pressed(crate::bindings::key(crate::bindings::Act::Interact)))
    };
    if !press {
        return;
    }
    let Ok(mut tx) = tx.single_mut() else { return };
    info!("flykeys: deposit {held} House Token(s) at {chest}");
    tx.send::<ReliableChannel>(TokenDeposit { chest });
}

/// HL's chest clips, once a chest is placed nearby.
fn load_chest_clips(mut chests: ResMut<Chests>, server: Res<AssetServer>, gltfs: Res<Assets<Gltf>>, nodes: Res<Assets<GltfNode>>, mut anim_clips: ResMut<Assets<AnimationClip>>, mut graphs: ResMut<Assets<AnimationGraph>>) {
    if chests.failed || chests.clips.is_some() || chests.objects.is_empty() {
        return;
    }
    if !chests.requested {
        chests.requested = true;
        let all: Option<Vec<Handle<Gltf>>> = chest_clip_names().iter().map(|n| crate::skel_native::prop(&format!("{CHEST_ANIM_DIR}{n}")).map(|p| server.load::<Gltf>(p))).collect();
        match all {
            Some(v) => chests.glbs = v,
            None => {
                warn!("flykeys: no game install for HL's house chest clips");
                chests.failed = true;
            }
        }
        return;
    }
    if chests.glbs.iter().any(|h| server.load_state(h).is_failed()) {
        warn!("flykeys: HL's house chest clips failed to load");
        chests.failed = true;
        return;
    }
    if !chests.glbs.iter().all(|h| server.is_loaded_with_dependencies(h)) {
        return;
    }
    let mut graph = AnimationGraph::new();
    let root = graph.root;
    let (mut out_nodes, mut durations) = (vec![], vec![]);
    for h in &chests.glbs {
        let Some(g) = gltfs.get(h) else { return };
        let Some(clip_h) = g.animations.first().cloned() else {
            chests.failed = true;
            return;
        };
        let map = retarget::target_names(g, &nodes);
        let Some(mut clip) = anim_clips.get_mut(&clip_h) else { return };
        retarget::retarget_clip(&mut clip, &map);
        durations.push(clip.duration().max(1e-3));
        out_nodes.push(graph.add_clip(clip_h, 1.0, root));
    }
    info!("flykeys: HL house chest clips ready ({} clips)", out_nodes.len());
    chests.clips = Some(ClipSet { graph: graphs.add(graph), nodes: out_nodes, durations });
}

/// The chest clips onto each placed chest's skeletal part.
fn bind_chest_anims(mut commands: Commands, chests: Res<Chests>, children: Query<&Children>, parts: Query<(Entity, &SkeletalPart), (Without<ChestAnim>, Without<FkAnim>)>, names: Query<&Name>) {
    let Some(set) = chests.clips.as_ref() else { return };
    for &root in chests.objects.values() {
        for d in children.iter_descendants(root) {
            let Ok((scene, sk)) = parts.get(d) else { continue };
            if !sk.ready || !sk.bound {
                continue;
            }
            for b in children.iter_descendants(scene) {
                if let Ok(n) = names.get(b) {
                    commands.entity(b).insert((retarget::bone_id(n.as_str()), AnimatedBy(scene)));
                }
            }
            commands.entity(scene).insert((AnimationPlayer::default(), AnimationGraphHandle(set.graph.clone()), ChestAnim { playing: None }));
        }
    }
}

/// Every chest shows this player's count: a new count plays its token clip from the start (the
/// token drops in), a streamed-in chest jumps to the end of its pose.
fn drive_chest_anims(chests: Res<Chests>, mut anims: Query<(&mut ChestAnim, &mut AnimationPlayer)>) {
    let Some(set) = chests.clips.as_ref() else { return };
    if !chests.known {
        return;
    }
    let want = fk::chest_clip(chests.deposited, chests.opened);
    for (mut a, mut player) in &mut anims {
        if a.playing == Some(want) {
            continue;
        }
        let first = a.playing.is_none();
        player.stop_all();
        let act = player.play(set.nodes[want]);
        if first {
            act.seek_to(set.durations[want]);
        }
        a.playing = Some(want);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems((load_clips, index_objects, drive_keys, slap_input, bind_anims, drive_anims).chain());
        schedule.add_systems((receive_chest_sync, deposit_input, load_chest_clips, bind_chest_anims, drive_chest_anims).chain());
        schedule.initialize(&mut world).expect("flying key client systems initialise");
    }

    #[test]
    fn draw_positions() {
        let k = FlyingKey {
            cabinet: "c".into(),
            key: "k".into(),
            phase: KeyPhase::Slap,
            pos: Vec3::ZERO,
            claimer: 1,
            t: 0.0,
            splats: 0,
            opened: Opened::No,
            difficulty: fk::Difficulty::Medium,
            anchor: Vec3::new(1.0, 2.0, 3.0),
            axis: Vec3::X,
        };
        assert!(draw_pos(&k, 0.0).distance(k.anchor) < 1e-5, "sweep centre at t = 0");
        let edge = std::f32::consts::FRAC_PI_2 / k.difficulty.speed();
        assert!((draw_pos(&k, edge) - k.anchor).x > 0.47, "a full StoryRadius out at the edge");
        let idle = FlyingKey { phase: KeyPhase::Idle, ..k.clone() };
        assert!(draw_pos(&idle, 3.0).distance(idle.pos) <= fk::JITTER_M * 1.6, "hover stays near its point");
        assert_eq!(KEY_CLIPS.len(), 5);
        assert_eq!(CABINET_CLIPS.len(), 3);
        let chest = chest_clip_names();
        assert_eq!(chest.len(), 18);
        assert_eq!((chest[0].as_str(), chest[16].as_str(), chest[17].as_str()), ("HouseChest_Empty_anm", "HouseChest_Token_16_anm", "HouseChest_Open_anm"));
        let o = |id: &str| WorldObject { id: id.into(), class: fk::CHEST_CLASS.into(), family: "animated".into(), layer: 0 };
        assert_eq!(o_house(&o("SUB_HufflepuffBasement_Tech:BP_HouseChest4_2")), Some("HOUSE_HUFFLEPUFF"));
        assert_eq!(o_house(&o("SUB_GryffindorCommonRoom_TECH:BP_HouseChest3_2")), Some("HOUSE_GRYFFINDOR"));
        assert_eq!(o_house(&o("SUB_SlytherinSpiral_TECH:BP_HouseChest2")), Some("HOUSE_SLYTHERIN"));
    }

    /// rc171-play: the bot's person-timed slap aims at the keyhole crossings; with the default timing error most
    /// presses land at Medium (window +-0.16 s around each crossing), none land when it aims at the sweep's edge.
    #[test]
    fn human_slap_timing() {
        let d = fk::Difficulty::Medium;
        let half = std::f32::consts::PI / d.speed();
        assert!((human_press_at(0.1, d, 0.0) - half).abs() < 1e-5);
        assert!((human_press_at(half, d, 0.0) - half).abs() < 1e-5, "already on a crossing");
        assert!(fk::slap_hits(human_press_at(2.0, d, 0.0), d));
        assert!(!fk::slap_hits(human_press_at(2.0, d, half * 0.5), d), "half a beat late is the sweep's edge");
        let mut rng = 7;
        let hits = (0..2000).filter(|_| fk::slap_hits(human_press_at(5.0, d, gauss(&mut rng) * HUMAN_SLAP_SD), d)).count();
        assert!((1400..1900).contains(&hits), "{hits} of 2000");
    }
}
