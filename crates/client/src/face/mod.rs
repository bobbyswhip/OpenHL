//! HL-faithful facial animation (research: scratch/research/facial-anim.md). One arbiter per head
//! owns the head's `MorphWeights` and composes its layers each frame, bottom to top:
//!
//! 1. **Base**: HL's looping `Hu_Facial_Idle_anm` (each head at its own phase).
//! 2. **Expression**: one of HL's state or emotion clips (`Hu_Facial_Pain_Low/High`, `_Exertion`,
//!    `_Cmbt`, `_Shock`, `_Death`, `_Flight`, `_Swim`, `_Determination`, `Facial_<Emotion>_01`), picked
//!    from replicated combat / emote / movement state ([`expr`]) and cross-faded over the base
//!    (state clips blend over it, emotion clips add to it).
//! 3. **Lip-sync**: a speaking line's own performance (`voice::drive_morphs` fills
//!    [`FaceLayers::lip`]), blended over everything below.
//! 4. **Voice chat**: a talking player's mouth (`voicechat::mouth` fills [`FaceLayers::talk`]): HL's
//!    generic talking performance (`anim_facial_poses_talking_Noeyes`) scaled by the voice level.
//! 5. **Eyes**: blinks (`eyes` fills [`FaceLayers::blink`]) close the lids over whatever is below,
//!    and [`saccade`] gives the eyeballs HL's idle micro-looks.
//!
//! The same layers also carry HL's face BONES (2026-10-27, [`bones`]): the clips' eye, upper-lid and
//! jaw-pair tracks compose into [`FaceHead::bones`] (a speaking line or talker owns the mouth bones;
//! a viseme-pose line opens the jaw pair through HL's pose table, [`FaceLayers::jaw`]), and
//! [`saccade`] writes them with the eye aim (`OPENHL_FACE_BONES`, `OPENHL_EYE_AIM`).
//!
//! LOD: faces farther than [`LOD_M`] from the camera stop animating and hold the base pose (idle
//! frame 0); only a speaking line or a talking player still moves their mouth, up to [`SPEECH_M`].
//! The heads that hold still cost one distance test a frame.
//!
//! `OPENHL_FACE_ANIM=0` turns all of this off: no arbiter, and `voice`, `eyes` and
//! `voicechat::mouth` write the morph weights themselves again (the pre-2026-10-18 behaviour).

pub mod bones;
pub mod clips;
pub mod expr;
pub mod saccade;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, mpsc},
};

use bevy::{mesh::morph::MorphWeights, prelude::*};
use lightyear::prelude::LocalTimeline;
use shared::combat::{CombatState, Vitals};

use crate::camera::LocalPlayer;
use clips::{ClipId, FaceLibrary};

/// Faces farther than this (m) hold the base pose.
pub const LOD_M: f32 = 15.0;
/// Lip-sync and voice-chat mouths still move up to this far (m).
pub const SPEECH_M: f32 = 35.0;
/// Morph weight changes smaller than this aren't written.
const EPS: f32 = 1e-3;
/// Voice chat: share of the talking performance at full level, and of the plain jaw opening.
const TALK_GAIN: f32 = 1.0;
const TALK_JAW: f32 = 0.35;

/// Is the layered face on (`OPENHL_FACE_ANIM`, default on)?
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_FACE_ANIM").map_or(true, |v| v.trim() != "0"))
}

#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub enum FaceSet {
    /// Layer producers (`eyes`, `voicechat::mouth`) run before this; it writes `MorphWeights`.
    Compose,
    /// Eye bones (after every head/eye turn: `lookat`, `net::npcs::npc_look_at`).
    Eyes,
}

/// What the other face modules contribute this frame (on the head's `MorphWeights` entity). The
/// arbiter reads it and clears it every frame: a producer that stops writing drops out.
#[derive(Component, Debug, Default, Clone, PartialEq)]
pub struct FaceLayers {
    /// Lip-sync weights by morph index (`NaN`: the line has no curve for that morph).
    pub lip: Vec<f32>,
    /// Lip-sync blend (0 = no line).
    pub lip_alpha: f32,
    /// Lid closure 0..1 (a blink).
    pub blink: f32,
    /// Voice-chat mouth openness 0..1.
    pub talk: f32,
    /// Lip-sync jaw opening (degrees about the jaw pair's UE X axis, HL's sign) from a line's viseme
    /// pose curves (`clips::JAW_CURVE`), already scaled by `lip_alpha`.
    pub jaw: f32,
}

impl FaceLayers {
    fn speaking(&self) -> bool {
        self.lip_alpha > 0.0 || self.talk > 0.0
    }
}

/// The arbiter's per-head state.
#[derive(Component, Debug)]
pub struct FaceHead {
    pub names: Arc<Vec<String>>,
    /// The entity carrying the replicated state (`RemoteAvatar::data`, or the local player).
    pub owner: Option<Entity>,
    /// The character root (its `Locomotion`, its skeleton).
    pub body: Entity,
    pub local: bool,
    maps: HashMap<ClipId, Vec<(u16, u16)>>,
    lids: Vec<usize>,
    jaw: Option<usize>,
    phase: f32,
    pub slot: expr::Slot,
    /// Holding the base pose (beyond [`LOD_M`]).
    pub frozen: bool,
    scratch: Vec<f32>,
    /// The face bones' local deltas from the bind pose this frame ([`clips::FACE_BONES`] order), from
    /// HL's clip bone tracks and the jaw layers; [`saccade`] writes them (with the eye aim) to the rig.
    pub bones: [Quat; clips::FACE_BONES.len()],
}

impl FaceHead {
    pub fn new(names: Vec<String>, owner: Option<Entity>, body: Entity, local: bool, seed: u32) -> Self {
        let lids = names.iter().enumerate().filter(|(_, n)| *n == "eye_blink_l" || *n == "eye_blink_r").map(|(i, _)| i).collect();
        let jaw = names.iter().position(|n| n == "jaw_drop_mid");
        let n = names.len();
        Self {
            names: Arc::new(names),
            owner,
            body,
            local,
            maps: HashMap::new(),
            lids,
            jaw,
            phase: (seed.wrapping_mul(2_654_435_761) >> 8) as f32 / (1u32 << 24) as f32 * 10.0,
            slot: expr::Slot::default(),
            frozen: false,
            scratch: vec![0.0; n],
            bones: [Quat::IDENTITY; clips::FACE_BONES.len()],
        }
    }

    fn map(&mut self, lib: &FaceLibrary, id: ClipId) -> Option<(Arc<clips::FaceClip>, &[(u16, u16)])> {
        let clip = lib.clips.get(&id)?.clone();
        let names = self.names.clone();
        let m = self.maps.entry(id).or_insert_with(|| clip.map_to(&names));
        Some((clip, m.as_slice()))
    }

    /// Composes every layer into `scratch`. `t` = local seconds; `animate` false = base pose only.
    fn compose(&mut self, lib: Option<&FaceLibrary>, layers: &FaceLayers, t: f32, animate: bool) {
        let mut out = std::mem::take(&mut self.scratch);
        let phase = self.phase;
        let use_bones = bones::enabled();
        let mut bo = [Quat::IDENTITY; clips::FACE_BONES.len()];
        let mut jaw_deg = 0.0;
        out.clear();
        out.resize(self.names.len(), 0.0);
        if let Some(lib) = lib {
            // 1. Base: HL's idle face.
            if let Some((clip, map)) = self.map(lib, ClipId::Idle) {
                let f = if animate { clip.frame_at(t + phase, false) } else { 0.0 };
                for &(mi, ci) in map {
                    out[mi as usize] = clip.value(ci as usize, f);
                }
                if use_bones && animate {
                    for (k, (fi, _)) in clip.bones.iter().enumerate() {
                        bo[*fi] = clip.bone(k, f);
                    }
                }
            }
            // 2. Expression (older track under the newer one).
            if animate {
                let tracks: Vec<expr::Track> = [self.slot.prev, self.slot.cur].into_iter().flatten().filter(|tr| tr.w > 0.0).collect();
                for tr in tracks {
                    let Some((clip, map)) = self.map(lib, tr.clip) else { continue };
                    let f = clip.frame_at(t - tr.start, tr.clip.holds());
                    let add = tr.clip.emotion();
                    for &(mi, ci) in map {
                        let v = clip.value(ci as usize, f);
                        let o = &mut out[mi as usize];
                        *o = if add { *o + tr.w * v } else { *o + (v - *o) * tr.w };
                    }
                    if use_bones {
                        for (k, (fi, _)) in clip.bones.iter().enumerate() {
                            let v = clip.bone(k, f);
                            let b = &mut bo[*fi];
                            *b = if add { *b * Quat::IDENTITY.slerp(v, tr.w) } else { b.slerp(v, tr.w) };
                        }
                    }
                }
            }
        }
        // 3. Lip-sync.
        if layers.lip_alpha > 0.0 {
            let a = layers.lip_alpha.min(1.0);
            for (o, &v) in out.iter_mut().zip(&layers.lip) {
                if !v.is_nan() {
                    *o += (v - *o) * a;
                }
            }
        }
        // 4. Voice chat: HL's talking performance at the voice's level, plus a plain jaw opening.
        if layers.talk > 0.0 {
            let k = layers.talk.min(1.0);
            if let Some(lib) = lib
                && let Some((clip, map)) = self.map(lib, ClipId::Talking)
            {
                let f = clip.frame_at(t, false);
                for &(mi, ci) in map {
                    let o = &mut out[mi as usize];
                    *o = o.max(clip.value(ci as usize, f) * k * TALK_GAIN);
                }
                // Its viseme poses open the jaw pair too (HL's pose table, `clips::expand_poses`).
                if let Some(ci) = clip.jaw_curve() {
                    jaw_deg += clip.value(ci, f) * k * TALK_GAIN;
                }
            }
            if let Some(j) = self.jaw {
                out[j] = out[j].max(k * TALK_JAW);
            }
        }
        // 5. Blinks close the lids over everything.
        if layers.blink > 0.0 {
            for &i in &self.lids {
                out[i] = out[i].max(layers.blink);
            }
        }
        for o in &mut out {
            *o = o.clamp(0.0, 1.0);
        }
        self.scratch = out;
        // Face bones: a speaking line or a talker owns the mouth (the lip-sync clip's own bone layer
        // or the pose jaw below); the clips keep the eyes, lids and brows.
        if use_bones {
            if layers.speaking() {
                for (i, b) in bo.iter_mut().enumerate() {
                    if clips::is_mouth(i) {
                        *b = Quat::IDENTITY;
                    }
                }
            }
            jaw_deg += layers.jaw;
            if jaw_deg.abs() > 0.01 {
                let j = clips::jaw_rot(jaw_deg);
                for i in clips::JAW_PAIR {
                    bo[i] = bo[i] * j;
                }
            }
        }
        self.bones = bo;
    }
}

pub fn plugin(app: &mut App) {
    if !enabled() {
        info!("face: OPENHL_FACE_ANIM=0, layered facial animation off");
        return;
    }
    app.init_resource::<FaceLoader>()
        .init_resource::<saccade::Gazes>()
        .configure_sets(
            PostUpdate,
            (FaceSet::Compose, FaceSet::Eyes).chain().after(bevy::app::AnimationSystems).before(bevy::transform::TransformSystems::Propagate),
        )
        .add_systems(Update, receive_library)
        .add_systems(PostUpdate, (attach_faces, compose).chain().in_set(FaceSet::Compose))
        .add_systems(PostUpdate, saccade::saccades.in_set(FaceSet::Eyes));
}

/// The background read of [`FaceLibrary`].
#[derive(Resource, Default)]
struct FaceLoader {
    rx: Option<Mutex<mpsc::Receiver<FaceLibrary>>>,
    started: bool,
}

fn receive_library(mut commands: Commands, mut loader: ResMut<FaceLoader>) {
    if !loader.started {
        loader.started = true;
        let (tx, rx) = mpsc::channel();
        loader.rx = Some(Mutex::new(rx));
        let spawned = std::thread::Builder::new().name("face-clips".into()).spawn(move || {
            let Some(p) = crate::world::direct::provider().map_or_else(|| crate::world::direct::shared_provider().ok(), Some) else {
                warn!("face: cannot open the game install; faces keep only blinks and lip-sync");
                return;
            };
            let t = std::time::Instant::now();
            let lib = clips::load(&p);
            info!(
                "face: {} of {} HL facial clips, pose table {} ({:.0} ms)",
                lib.clips.len(),
                ClipId::ALL.len(),
                lib.poses.as_ref().map_or("missing".to_string(), |p| format!("{} poses", p.poses.len())),
                t.elapsed().as_secs_f32() * 1000.0
            );
            let _ = tx.send(lib);
        });
        if let Err(e) = spawned {
            warn!("face: loader thread: {e}");
        }
        return;
    }
    let got = loader.rx.as_ref().and_then(|rx| rx.lock().ok()?.try_recv().ok());
    if let Some(lib) = got {
        commands.insert_resource(lib);
        loader.rx = None;
    }
}

/// The morph target names of `e`'s mesh (its own, or its first descendant mesh's).
pub fn morph_names(e: Entity, children: &Query<&Children>, meshes: &Query<&Mesh3d>, mesh_assets: &Assets<Mesh>) -> Vec<String> {
    std::iter::once(e)
        .chain(children.iter_descendants(e))
        .filter_map(|c| meshes.get(c).ok())
        .find_map(|m| mesh_assets.get(&m.0).and_then(|m| m.try_morph_target_names().ok().flatten().map(<[String]>::to_vec)))
        .unwrap_or_default()
}

/// A head the arbiter drives: HL's FACS set (lids or jaw), not a creature's or a prop's morphs.
pub fn is_face(names: &[String]) -> bool {
    names.iter().any(|n| n == "jaw_drop_mid" || n == "eye_blink_l")
}

/// Gives every new face head its [`FaceHead`] and [`FaceLayers`] (meshes still loading are retried).
#[allow(clippy::too_many_arguments)]
fn attach_faces(
    mut commands: Commands,
    time: Res<Time>,
    new: Query<Entity, (With<MorphWeights>, Without<FaceHead>)>,
    children: Query<&Children>,
    parents: Query<&ChildOf>,
    meshes: Query<&Mesh3d>,
    mesh_assets: Res<Assets<Mesh>>,
    avatars: Query<&crate::net::avatar::RemoteAvatar>,
    local: Query<(), With<LocalPlayer>>,
    mut retry: Local<HashMap<Entity, f32>>,
) {
    let now = time.elapsed_secs();
    for e in &new {
        if retry.get(&e).is_some_and(|t| now < *t) {
            continue;
        }
        let names = morph_names(e, &children, &meshes, &mesh_assets);
        if !is_face(&names) {
            retry.insert(e, now + if names.is_empty() { 0.5 } else { 30.0 });
            continue;
        }
        retry.remove(&e);
        let (owner, body, is_local) = owner_of(e, &parents, &avatars, &local);
        let n = names.len();
        commands.entity(e).try_insert((FaceHead::new(names, owner, body, is_local, e.to_bits() as u32), FaceLayers { lip: vec![f32::NAN; n], ..default() }));
    }
    if retry.len() > 4096 {
        retry.retain(|e, _| new.contains(*e));
    }
}

/// The character a head belongs to: `(state entity, body root, is the local player)`.
fn owner_of(head: Entity, parents: &Query<&ChildOf>, avatars: &Query<&crate::net::avatar::RemoteAvatar>, local: &Query<(), With<LocalPlayer>>) -> (Option<Entity>, Entity, bool) {
    let mut e = head;
    for _ in 0..16 {
        if let Ok(a) = avatars.get(e) {
            return (Some(a.data), e, false);
        }
        if local.contains(e) {
            return (Some(e), e, true);
        }
        match parents.get(e) {
            Ok(p) => e = p.parent(),
            Err(_) => break,
        }
    }
    (None, e, false)
}

/// The server tick to read replicated state at (`net::voices` uses the same pair).
#[derive(bevy::ecs::system::SystemParam)]
pub struct Ticks<'w> {
    render: Option<Res<'w, crate::net::RenderTick>>,
    timeline: Option<Res<'w, LocalTimeline>>,
}

impl Ticks<'_> {
    fn now(&self, local: bool) -> u32 {
        let tl = self.timeline.as_ref().map_or(0, |t| t.tick().0 as u32);
        match &self.render {
            Some(r) if !local && r.0 > 0.0 => r.0 as u32,
            _ => tl,
        }
    }
}

/// The arbiter: composes each head's layers and writes its `MorphWeights` (only when they change).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn compose(
    time: Res<Time>,
    lib: Option<Res<FaceLibrary>>,
    cams: Query<&GlobalTransform, (With<Camera3d>, Without<FaceHead>)>,
    mut heads: Query<(&GlobalTransform, &mut FaceHead, &mut FaceLayers, &mut MorphWeights)>,
    owners: Query<(Option<&CombatState>, Option<&Vitals>, Option<&shared::social::Social>)>,
    bodies: Query<&shared::Locomotion>,
    ticks: Ticks,
    mut tracks: Local<HashMap<Entity, expr::OwnerTrack>>,
    mut sweep: Local<u32>,
) {
    let Some(cam) = cams.iter().next().map(GlobalTransform::translation) else { return };
    let (now, dt) = (time.elapsed_secs(), time.delta_secs().min(0.1));
    let lib = lib.as_deref();
    for (tf, mut head, mut layers, mut weights) in &mut heads {
        let d2 = tf.translation().distance_squared(cam);
        let near = d2 < LOD_M * LOD_M;
        let speaking = layers.speaking() && d2 < SPEECH_M * SPEECH_M;
        if !near && !speaking && head.frozen {
            clear(&mut layers);
            continue;
        }
        if near {
            // What the character is doing: its expression.
            let want = head.owner.and_then(|o| {
                let (cs, vit, social) = owners.get(o).ok()?;
                let mode = bodies.get(head.body).ok().map(|l| l.mode);
                let tr = tracks.entry(o).or_default();
                expr::desire(&expr::observe(tr, now, ticks.now(head.local), cs, vit, social, mode))
            });
            head.slot.update(want, now, dt);
        } else {
            head.slot = expr::Slot::default();
        }
        // Far heads hold the base pose (and still blink nothing: nobody sees it).
        if !near {
            layers.blink = 0.0;
        }
        head.compose(lib, &layers, now, near);
        head.frozen = !near && !layers.speaking();
        let cur = weights.weights();
        let changed = cur.len() != head.scratch.len() || cur.iter().zip(&head.scratch).any(|(a, b)| (a - b).abs() > EPS);
        if changed {
            let w = weights.weights_mut();
            for (a, b) in w.iter_mut().zip(&head.scratch) {
                *a = *b;
            }
        }
        clear(&mut layers);
    }
    *sweep += 1;
    if (*sweep).is_multiple_of(900) {
        tracks.retain(|e, _| owners.contains(*e));
    }
}

/// The producers write their layer every frame they want it.
fn clear(l: &mut FaceLayers) {
    if l.lip_alpha != 0.0 {
        l.lip_alpha = 0.0;
    }
    l.blink = 0.0;
    l.talk = 0.0;
    l.jaw = 0.0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use clips::FaceClip;

    fn names() -> Vec<String> {
        ["jaw_drop_mid", "eye_blink_l", "eye_blink_r", "smile_l", "brows_squez_l"].iter().map(|s| s.to_string()).collect()
    }

    fn lib() -> FaceLibrary {
        let mut clips = HashMap::new();
        clips.insert(ClipId::Idle, Arc::new(FaceClip { frames: 2, curves: vec![("brows_squez_l".into(), vec![0.2, 0.2])], window: (0.0, 1.0 / 30.0), bones: vec![] }));
        clips.insert(ClipId::PainLow, Arc::new(FaceClip { frames: 2, curves: vec![("brows_squez_l".into(), vec![1.0, 1.0])], window: (0.0, 1.0 / 30.0), bones: vec![] }));
        clips.insert(ClipId::Happy, Arc::new(FaceClip { frames: 2, curves: vec![("smile_l".into(), vec![0.5, 0.5])], window: (0.0, 1.0 / 30.0), bones: vec![] }));
        FaceLibrary { clips, poses: None }
    }

    #[test]
    fn layers_compose_in_order() {
        let mut h = FaceHead::new(names(), None, Entity::PLACEHOLDER, false, 1);
        let lib = lib();
        let mut l = FaceLayers { lip: vec![f32::NAN; 5], ..default() };
        h.compose(Some(&lib), &l, 0.0, true);
        assert!((h.scratch[4] - 0.2).abs() < 1e-5, "idle base");
        h.slot.cur = Some(expr::Track { clip: ClipId::PainLow, key: 0, start: 0.0, w: 0.5 });
        h.slot.prev = Some(expr::Track { clip: ClipId::Happy, key: 0, start: 0.0, w: 1.0 });
        h.compose(Some(&lib), &l, 0.0, true);
        assert!((h.scratch[4] - 0.6).abs() < 1e-5, "pain blends half over the base: {}", h.scratch[4]);
        assert!((h.scratch[3] - 0.5).abs() < 1e-5, "emotion adds");
        l.lip[0] = 0.8;
        l.lip_alpha = 1.0;
        l.blink = 1.0;
        h.compose(Some(&lib), &l, 0.0, true);
        assert_eq!(h.scratch[0], 0.8, "lip-sync on top");
        assert_eq!(h.scratch[1], 1.0, "blink closes the lids");
        assert!((h.scratch[4] - 0.6).abs() < 1e-5, "lip-sync leaves curves it has none of");
        h.compose(Some(&lib), &l, 0.0, false);
        assert!((h.scratch[4] - 0.2).abs() < 1e-5, "far: base pose only");
    }

    #[test]
    fn talk_opens_the_jaw_without_clips() {
        let mut h = FaceHead::new(names(), None, Entity::PLACEHOLDER, false, 1);
        let l = FaceLayers { lip: vec![f32::NAN; 5], talk: 1.0, ..default() };
        h.compose(None, &l, 0.0, true);
        assert!((h.scratch[0] - TALK_JAW).abs() < 1e-5);
    }

    #[test]
    fn is_face_needs_hl_facs() {
        assert!(is_face(&names()));
        assert!(!is_face(&["wing_fold".to_string()]));
    }

    /// The arbiter's systems initialise in a World (their queries don't conflict).
    #[test]
    fn systems_initialise() {
        let mut w = World::new();
        IntoSystem::into_system(attach_faces).initialize(&mut w);
        IntoSystem::into_system(compose).initialize(&mut w);
        IntoSystem::into_system(receive_library).initialize(&mut w);
        IntoSystem::into_system(saccade::saccades).initialize(&mut w);
    }

    /// End to end in an App: a head with a mesh and a hurt owner gets the pain face written.
    #[test]
    fn compose_writes_weights_for_a_near_head() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(bevy::time::TimeUpdateStrategy::ManualDuration(std::time::Duration::from_millis(16)))
            .init_resource::<Assets<Mesh>>().insert_resource(lib()).add_systems(Update, compose);
        let owner = app.world_mut().spawn((CombatState::default(), Vitals::default())).id();
        app.world_mut().spawn((Camera3d::default(), GlobalTransform::from_translation(Vec3::new(0.0, 0.0, 2.0))));
        let mut head = FaceHead::new(names(), Some(owner), Entity::PLACEHOLDER, true, 3);
        head.phase = 0.0;
        let head = app.world_mut().spawn((GlobalTransform::IDENTITY, head, FaceLayers { lip: vec![f32::NAN; 5], ..default() }, MorphWeights::new(vec![0.0; 5], None).unwrap())).id();
        app.update();
        let w = app.world().get::<MorphWeights>(head).unwrap().weights().to_vec();
        assert!((w[4] - 0.2).abs() < 1e-4, "idle base written: {w:?}");
        app.world_mut().get_mut::<CombatState>(owner).unwrap().last_hit = 99;
        for _ in 0..30 {
            app.update();
        }
        let w = app.world().get::<MorphWeights>(head).unwrap().weights().to_vec();
        assert!(w[4] > 0.3, "pain face fades in: {w:?}");
    }
}
