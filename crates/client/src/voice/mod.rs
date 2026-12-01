//! M4c voices (docs/design/M4c-voices.md): HL's own lines — barks, eavesdrop conversations, the
//! player's own dialogue — played on our characters. `Speak{speaker, line_id}` is the whole client-side
//! API: look it up in [`index::VoiceIndex`] (built by `hlconv vo`), play the Ogg positionally (kira
//! spatial, reusing the M5b decode stack), layer the lip-sync clip additively over body animation
//! (masked to the face bones the `anim` module reserves for it, [`anim::FACE_MASK_GROUP`]) and show a
//! subtitle. Who speaks what and when is a **server** decision (bark cooldowns/proximity, eavesdrop
//! scheduling with the M4a population agent) — out of scope here per the M4c brief; this module only
//! plays whatever `Speak` it's given, exactly like the movement/combat event model.
//!
//! Debug: `openhl voice --line <id> [--character <file>]` (wraps the `view` viewer, `viewer.rs`).

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments)]

pub mod index;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Instant,
};

use bevy::{animation::AnimationTargetId, gltf::GltfNode, prelude::*};
use kira::{
    AudioManager, AudioManagerSettings, Decibels, DefaultBackend, Tween,
    listener::{ListenerHandle, ListenerId},
    sound::{FromFileError, streaming::{StreamingSoundData, StreamingSoundHandle}},
    track::{SpatialTrackBuilder, SpatialTrackHandle},
};

use crate::anim::{AnimLibrary, AnimSet, AnimSm, retarget};
use index::VoiceIndex;

/// Registers the `voiceclip://` asset source at `dir` (the `hlconv vo` output dir: lip-sync glbs are
/// loaded from it by relative path, see [`index::VoiceLine::lipsync`]). Bevy requires asset sources to
/// be registered before `DefaultPlugins`, so call this where `anim::register_sources` /
/// `hlmaterial::register_sources` are called (before `app.add_plugins(DefaultPlugins)`), then add
/// [`VoicePlugin`] after them like any other plugin.
pub fn register_source(app: &mut App, dir: &Path) {
    // Phase 3: lip-sync clips decoded natively (skel_native), hlconv's as the rig fallback.
    app.register_asset_source("voiceclip", crate::skel_native::overlay_source(dir));
}

/// `Speak{speaker, line_id}`: fired by gameplay/network code (server-driven from M4a onward; the debug
/// `voice` viewer fires it locally) whenever `speaker` should say an HL line. `speaker` needs a
/// `GlobalTransform` for positional audio and an `anim::AnimSet`-driven rig with `face_bones` in its
/// `.ron` for the lip-sync layer; audio still plays without either (lip-sync just doesn't animate).
#[derive(Message, Clone, Debug)]
pub struct Speak {
    pub speaker: Entity,
    pub line_id: String,
    /// World geometry between the camera and the speaker (`sfx::occluded`): played through the SFX
    /// module's occlusion low-pass at [`crate::sfx::OCCLUDED_DB`].
    pub occluded: bool,
}

#[derive(Resource, Clone, Debug)]
pub struct VoiceSettings {
    /// Folder with vo_index.json (default `<cache>\<build>\vo`).
    pub dir: Option<PathBuf>,
    /// Locale folder name (informational here; the index is built for one locale at a time).
    #[allow(dead_code)] // read once multi-locale cache selection lands (M4c "Later")
    pub language: String,
    pub volume_db: f32,
    pub muted: bool,
    pub subtitles: bool,
    /// false = schedule lip-sync and log without opening an audio device (headless/dry).
    pub audio: bool,
    /// Lines come from the install at runtime (`net::voices`), not an `hlconv vo` index.
    pub native: bool,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            dir: None,
            language: "en-us".into(),
            volume_db: std::env::var("OPENHL_VOICE_VOLUME_DB").ok().and_then(|v| v.parse().ok()).unwrap_or(0.0),
            muted: std::env::var_os("OPENHL_VOICE_MUTE").is_some(),
            subtitles: true,
            audio: true,
            native: false,
        }
    }
}

// `parse_flag`/`USAGE` mirror `audio::MusicSettings`'s pattern exactly so `play.rs` can wire them in
// alongside `--music-*` the same way once a server sends real `Speak` events (M4a); not called yet.
#[allow(dead_code)]
impl VoiceSettings {
    /// Consumes a voice CLI flag (`--no-voice`, `--voice-dry`, `--voice-dir`, `--voice-volume <dB>`,
    /// `--voice-mute`, `--no-subtitles`, `--language <locale>`). `Ok(false)` if `arg` isn't one.
    pub fn parse_flag(&mut self, arg: &str, enabled: &mut bool, mut val: impl FnMut() -> anyhow::Result<String>) -> anyhow::Result<bool> {
        match arg {
            "--no-voice" => *enabled = false,
            "--voice-dry" => self.audio = false,
            "--voice-mute" => self.muted = true,
            "--voice-dir" => self.dir = Some(val()?.into()),
            "--voice-volume" => self.volume_db = val()?.parse().map_err(|e| anyhow::anyhow!("--voice-volume: {e}"))?,
            "--no-subtitles" => self.subtitles = false,
            "--language" => self.language = val()?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub const USAGE: &'static str = "  --no-voice / --voice-dry (no audio device) / --voice-mute / --no-subtitles
  --voice-volume <dB>   voice volume (env OPENHL_VOICE_VOLUME_DB)   --voice-dir <dir>   --language <locale>";
}

pub struct VoicePlugin(pub VoiceSettings);

impl Plugin for VoicePlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(self.0.clone())
            .add_message::<Speak>()
            .init_resource::<LipNodeCache>()
            .init_resource::<SubtitleNow>()
            .add_systems(Startup, (setup_voice, spawn_subtitle_ui))
            .add_systems(Update, (handle_speak, promote_pending_lipsync, drive_morphs, drive_active, update_listener, subtitle_ui).chain());
    }
}

/// One in-flight lip-sync load (glTF still loading).
struct PendingLip {
    entity: Entity,
    handle: Handle<Gltf>,
}

struct ActiveVoice {
    speaker: Entity,
    line_id: String,
    subtitle: Option<String>,
    duration_s: f32,
    start: Instant,
    /// Kept alive for the duration of the line (dropping either removes the spatial track or stops the
    /// sound); `None` in a dry run or when this line's audio didn't resolve (`hlconv vo`'s duration-match
    /// heuristic can leave a line without a `.ogg` — see VoiceExport.cs).
    _track: Option<SpatialTrackHandle>,
    _sound: Option<StreamingSoundHandle<FromFileError>>,
    lip: Option<AnimationNodeIndex>,
    /// HL's real facial performance: the clip's FACS morph-target curves (`hlconv` sidecar `curves`,
    /// sampled per frame), applied to the speaker's head `MorphWeights` by name ([`drive_morphs`]).
    morphs: Option<std::sync::Arc<LipCurves>>,
}

/// A lip-sync clip's float curves: `name -> value per frame` at `frame_rate`.
struct LipCurves {
    frame_rate: f32,
    curves: HashMap<String, Vec<f32>>,
}

impl LipCurves {
    /// From the lip-sync glb's hlconv sidecar (`<clip>.json`: `frame_rate` + `curves`).
    fn load(path: &Path) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        let frame_rate = v.get("frame_rate")?.as_f64()? as f32;
        let curves: HashMap<String, Vec<f32>> = v
            .get("curves")?
            .as_object()?
            .iter()
            .filter_map(|(k, a)| Some((k.clone(), a.as_array()?.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect())))
            .collect();
        (!curves.is_empty()).then_some(Self { frame_rate, curves })
    }

    /// Adds the FACS curves the clip's viseme `Pose_*` curves stand for (HL's pose table, read by
    /// `crate::face`). Lip-sync clips of the tier-3 ambient voices and a share of the adult archetype
    /// lines (shopkeepers among them) carry only pose curves: without this they move no morph.
    fn expand_poses(&mut self, poses: &hlassets::export::facepose::FacePoses) -> bool {
        crate::face::clips::expand_poses(&mut self.curves, poses)
    }

    /// Curve value at `t` seconds (linear between frames; 0 past the ends).
    fn sample(&self, name: &str, t: f32) -> f32 {
        let Some(c) = self.curves.get(name) else { return 0.0 };
        if c.is_empty() {
            return 0.0;
        }
        let x = (t * self.frame_rate).max(0.0);
        let i = (x as usize).min(c.len() - 1);
        let j = (i + 1).min(c.len() - 1);
        let u = (x - i as f32).clamp(0.0, 1.0);
        c[i] + (c[j] - c[i]) * u
    }
}

/// `(anim set index, line id) -> node` — a lip-sync clip is added to a SET's shared `AnimationGraph`
/// once and reused by every character that speaks that line after, exactly like the body's own clip
/// nodes (`anim::runtime`'s `Compiled.graph` is one graph per set, not per character).
#[derive(Resource, Default)]
struct LipNodeCache(HashMap<(usize, String), AnimationNodeIndex>);

#[derive(Resource)]
struct Voice {
    manager: AudioManager<DefaultBackend>,
    listener: ListenerHandle,
    listener_id: ListenerId,
    pending: Vec<PendingLip>,
    active: Vec<ActiveVoice>,
}

fn setup_voice(mut commands: Commands, settings: Res<VoiceSettings>) {
    let dir = match settings.dir.clone().map(Ok).unwrap_or_else(VoiceIndex::default_dir) {
        Ok(d) => d,
        Err(e) => {
            warn!("voice: off ({e:#})");
            return;
        }
    };
    let index = match VoiceIndex::load(&dir) {
        Ok(i) => i,
        // Online play resolves lines natively from the install as NPCs speak (`net::voices`).
        Err(_) if settings.native => VoiceIndex::empty(&dir),
        Err(e) => {
            warn!("voice: off - {e:#}; run `hlconv vo --out {}`", dir.display());
            return;
        }
    };
    info!("voice: {} lines from {}", index.len(), dir.display());
    commands.insert_resource(index);

    if !settings.audio {
        info!("voice: dry run (no audio device)");
        return;
    }
    let mut manager = match AudioManager::<DefaultBackend>::new(AudioManagerSettings::default()) {
        Ok(m) => m,
        Err(e) => {
            warn!("voice: no audio output ({e}); lip-sync/subtitles still work");
            return;
        }
    };
    crate::audio::apply_test_volume(&mut manager);
    let identity_rot = mint::Quaternion { v: mint::Vector3 { x: 0.0, y: 0.0, z: 0.0 }, s: 1.0 };
    let listener = match manager.add_listener(to_mint(Vec3::ZERO), identity_rot) {
        Ok(l) => l,
        Err(e) => {
            warn!("voice: cannot add a spatial listener ({e}); voice lines will be silent");
            return;
        }
    };
    let listener_id = listener.id();
    commands.insert_resource(Voice { manager, listener, listener_id, pending: vec![], active: vec![] });
}

#[derive(Component)]
struct SubtitleText;

fn spawn_subtitle_ui(mut commands: Commands) {
    commands.spawn((
        SubtitleText,
        Text::new(""),
        TextFont { font_size: 22.0.into(), ..default() },
        TextColor(Color::WHITE),
        TextLayout::justify(Justify::Center),
        Node {
            position_type: PositionType::Absolute,
            bottom: px(90),
            left: px(0),
            right: px(0),
            justify_self: JustifySelf::Center,
            max_width: px(900),
            ..default()
        },
    ));
}

/// Position + orientation the listener should track (the local camera).
fn update_listener(voice: Option<ResMut<Voice>>, cams: Query<&GlobalTransform, With<Camera3d>>) {
    let Some(mut voice) = voice else { return };
    let Some(tf) = cams.iter().next() else { return };
    let (_, rot, pos) = tf.to_scale_rotation_translation();
    voice.listener.set_position(to_mint(pos), Tween::default());
    voice.listener.set_orientation(mint::Quaternion { v: mint::Vector3 { x: rot.x, y: rot.y, z: rot.z }, s: rot.w }, Tween::default());
}

fn to_mint(v: Vec3) -> mint::Vector3<f32> {
    mint::Vector3 { x: v.x, y: v.y, z: v.z }
}

/// Starts audio immediately (kira decode is synchronous to start) and kicks off the lip-sync glTF load;
/// [`promote_pending_lipsync`] finishes wiring the lip-sync layer once it lands.
fn handle_speak(
    mut events: MessageReader<Speak>,
    voice: Option<ResMut<Voice>>,
    index: Option<Res<VoiceIndex>>,
    settings: Res<VoiceSettings>,
    assets: Res<AssetServer>,
    transforms: Query<&GlobalTransform>,
    face: Option<Res<crate::face::clips::FaceLibrary>>,
) {
    let (Some(mut voice), Some(index)) = (voice, index) else {
        for e in events.read() {
            warn!("voice: cannot speak {} on {:?} (voice module is off)", e.line_id, e.speaker);
        }
        return;
    };
    for e in events.read() {
        let Some(line) = index.line(&e.line_id) else {
            warn!("voice: unknown line {}", e.line_id);
            continue;
        };
        info!(
            "voice: {:?} speaks {} ({}{})",
            e.speaker,
            e.line_id,
            line.speaker,
            line.subtitle.as_deref().map(|s| format!(": \"{s}\"")).unwrap_or_default()
        );
        let pos = transforms.get(e.speaker).map(GlobalTransform::translation).unwrap_or(Vec3::ZERO);
        // Behind world geometry (decided by the sender, `net::voices`): muffled and quieter, like
        // every other occluded sound.
        let occluded = e.occluded;
        let (mut track_h, mut sound_h) = (None, None);
        if let Some(ogg) = &line.ogg {
            let occ_db = if occluded { crate::sfx::OCCLUDED_DB } else { 0.0 };
            let vol = if settings.muted { Decibels::SILENCE } else { Decibels(settings.volume_db + occ_db) };
            let listener_id = voice.listener_id;
            let mut tb = SpatialTrackBuilder::new().volume(vol);
            if occluded {
                tb = tb.with_effect(kira::effect::filter::FilterBuilder::new().mode(kira::effect::filter::FilterMode::LowPass).cutoff(crate::sfx::OCCLUDED_CUTOFF_HZ));
            }
            match voice.manager.add_spatial_sub_track(listener_id, to_mint(pos), tb) {
                Ok(mut t) => match StreamingSoundData::from_file(ogg) {
                    Ok(data) => match t.play(data) {
                        Ok(h) => {
                            sound_h = Some(h);
                            track_h = Some(t);
                        }
                        Err(e) => warn!("voice: cannot play {}: {e}", ogg.display()),
                    },
                    Err(e) => warn!("voice: cannot open {}: {e}", ogg.display()),
                },
                Err(e) => warn!("voice: no spatial track slots left ({e}); this line will be silent"),
            }
        }
        voice.active.push(ActiveVoice {
            speaker: e.speaker,
            line_id: e.line_id.clone(),
            subtitle: line.subtitle.clone(),
            duration_s: line.duration_s,
            start: Instant::now(),
            _track: track_h,
            _sound: sound_h,
            lip: None,
            morphs: line
                .lipsync
                .as_ref()
                .and_then(|rel| {
                    // The curves come from the sidecar of the clip that is actually loaded.
                    let glb = index.dir.join(rel);
                    let side = match crate::skel_native::resolve(&glb) {
                        crate::skel_native::Resolved::Native(p) => p.with_extension("json"),
                        _ => glb.with_extension("json"),
                    };
                    let mut c = LipCurves::load(&side)?;
                    let poses = face.as_ref().and_then(|f| f.poses.as_deref());
                    if let Some(fp) = poses
                        && c.expand_poses(fp)
                    {
                        debug!("voice: {} lip-sync is viseme poses; expanded through HL's pose table", e.line_id);
                    } else if poses.is_none() && c.curves.keys().all(|k| k.starts_with("Pose_")) {
                        warn!("voice: {} lip-sync has only viseme pose curves and no pose table is loaded: the face stays still", e.line_id);
                    }
                    Some(c)
                })
                .map(std::sync::Arc::new),
        });
        if let Some(rel) = &line.lipsync {
            voice.pending.push(PendingLip { entity: e.speaker, handle: assets.load(format!("voiceclip://{rel}")) });
        }
    }
}

/// Once a lip-sync glb (and its `GltfNode`s) finish loading: retarget its curves, keep only the face
/// bones (a lip-sync `AnimSequence` is additive-baked over the WHOLE skeleton by CUE4Parse's ACL
/// decoder, so most of its 260 tracks are just the identity ref-pose — dropping everything but the
/// face's ~36 named bones is what makes it safe to add unmasked: it then has nothing else to override),
/// add it to the speaker's animset's shared graph (cached per line so repeats are free) and hand the
/// node to the matching `ActiveVoice`.
fn promote_pending_lipsync(
    voice: Option<ResMut<Voice>>,
    server: Res<AssetServer>,
    gltfs: Res<Assets<Gltf>>,
    nodes: Res<Assets<GltfNode>>,
    mut clips: ResMut<Assets<AnimationClip>>,
    mut graphs: ResMut<Assets<AnimationGraph>>,
    mut cache: ResMut<LipNodeCache>,
    lib: Res<AnimLibrary>,
    sets: Query<(&AnimSet, &AnimSm)>,
) {
    let Some(mut voice) = voice else { return };
    let mut i = 0;
    while i < voice.pending.len() {
        let p = &voice.pending[i];
        if server.load_state(&p.handle).is_failed() {
            warn!("voice: lip-sync failed to load for {:?}", p.entity);
            voice.pending.swap_remove(i);
            continue;
        }
        if !server.is_loaded_with_dependencies(&p.handle) {
            i += 1;
            continue;
        }
        let PendingLip { entity, handle } = voice.pending.swap_remove(i);

        let Ok((_, sm)) = sets.get(entity) else {
            continue; // no AnimSet on the speaker: audio-only (no rig to layer onto)
        };
        let set_ix = sm.set_index();
        let Some(compiled) = lib.compiled(set_ix) else { continue };
        if compiled.face_bones.is_empty() {
            continue; // this animset has no face rig configured
        }
        let Some(av) = voice.active.iter_mut().rev().find(|a| a.speaker == entity && a.lip.is_none()) else { continue };
        let key = (set_ix, av.line_id.clone());
        if let Some(&node) = cache.0.get(&key) {
            av.lip = Some(node);
            continue;
        }
        let Some(gltf) = gltfs.get(&handle) else { continue };
        let Some(clip_handle) = gltf.animations.first() else {
            warn!("voice: lip-sync glb for {} has no animation", av.line_id);
            continue;
        };
        let map = retarget::target_names(gltf, &nodes);
        let face_ids: HashSet<AnimationTargetId> = compiled.face_bones.iter().map(|n| retarget::bone_id(n)).collect();
        let Some(mut clip) = clips.get_mut(clip_handle) else { continue };
        let old = std::mem::take(clip.curves_mut());
        let mut kept = 0;
        for (id, curves) in old {
            let Some(bone) = map.get(&id) else { continue };
            let bid = retarget::bone_id(bone);
            if face_ids.contains(&bid) {
                clip.curves_mut().entry(bid).or_default().extend(curves);
                kept += 1;
            }
        }
        if kept == 0 {
            warn!("voice: lip-sync clip for {} has no tracks on this set's face bones", av.line_id);
        }
        let Some(mut graph) = graphs.get_mut(&compiled.graph) else { continue };
        // Weight starts at 0 (silent pose until spoken); mask 0 is safe since only face curves remain.
        let root = graph.root;
        let node = graph.add_clip_with_mask(clip_handle.clone(), 0, 0.0, root);
        cache.0.insert(key, node);
        av.lip = Some(node);
        info!("voice: lip-sync node {node:?} ready for {} ({kept} face-bone tracks kept)", av.line_id);
    }
}

/// Drives head morph targets from the active lines' FACS curves (docs/design/M4c-voices.md "Known gap"):
/// every `MorphWeights` under the speaker, or under the nearest ancestor that has any (an M4 avatar
/// speaks through its rig, the head is a sibling part), gets per morph target the curve of the same
/// name. Only the `voice` debug viewer (not `native`) falls back to every head when none is found
/// (its parts are separate roots); in the game that fallback made one NPC's line move every face.
///
/// With the face arbiter on (`crate::face`) the curves go to the head's [`crate::face::FaceLayers`]
/// lip-sync layer (fading in over 80 ms and out over 200 ms) and the arbiter composes them over the
/// idle / expression layers; otherwise they are written to the weights directly (0 when the line has
/// no curve for a morph, and 0 again once the line ends).
fn drive_morphs(
    voice: Option<Res<Voice>>,
    settings: Res<VoiceSettings>,
    children: Query<&Children>,
    parents: Query<&ChildOf>,
    mut weights: Query<(Entity, &mut bevy::mesh::morph::MorphWeights)>,
    mut layers: Query<&mut crate::face::FaceLayers>,
    meshes: Query<&Mesh3d>,
    mesh_assets: Res<Assets<Mesh>>,
    mut names_cache: Local<HashMap<Entity, Vec<String>>>,
    mut touched: Local<HashSet<Entity>>,
) {
    let Some(voice) = voice else { return };
    let mut now: HashSet<Entity> = HashSet::new();
    for a in &voice.active {
        let Some(curves) = &a.morphs else { continue };
        let t = a.start.elapsed().as_secs_f32();
        let done = t > a.duration_s + 0.15;
        let alpha = lip_alpha(t, a.duration_s);
        let under = |root: Entity| children.iter_descendants(root).filter(|e| weights.contains(*e)).collect::<Vec<_>>();
        let mut targets = under(a.speaker);
        let mut up = a.speaker;
        for _ in 0..6 {
            if !targets.is_empty() {
                break;
            }
            let Ok(p) = parents.get(up) else { break };
            up = p.parent();
            targets = under(up);
        }
        if targets.is_empty() && !settings.native {
            targets = weights.iter().map(|(e, _)| e).collect();
        }
        for e in targets {
            // Morph target names come from the node's first primitive mesh.
            let names = names_cache.entry(e).or_insert_with(|| crate::face::morph_names(e, &children, &meshes, &mesh_assets));
            if let Ok(mut l) = layers.get_mut(e) {
                if done {
                    continue;
                }
                l.lip.resize(names.len(), f32::NAN);
                for (x, n) in l.lip.iter_mut().zip(names.iter()) {
                    *x = if curves.curves.contains_key(n) { curves.sample(n, t) } else { f32::NAN };
                }
                l.lip_alpha = alpha;
                // A viseme-pose line's jaw opening (`face::clips::JAW_CURVE`, HL's pose table).
                if curves.curves.contains_key(crate::face::clips::JAW_CURVE) {
                    l.jaw = curves.sample(crate::face::clips::JAW_CURVE, t) * alpha;
                }
                continue;
            }
            let Ok((_, mut w)) = weights.get_mut(e) else { continue };
            for (i, n) in names.iter().enumerate() {
                if let Some(x) = w.weights_mut().get_mut(i) {
                    *x = if done { 0.0 } else { curves.sample(n, t) };
                }
            }
            now.insert(e);
        }
    }
    // Lines that ended since last frame: leave the face at rest.
    for e in touched.difference(&now) {
        if let Ok((_, mut w)) = weights.get_mut(*e) {
            w.weights_mut().iter_mut().for_each(|x| *x = 0.0);
        }
    }
    *touched = now;
    if names_cache.len() > 512 {
        names_cache.retain(|e, _| weights.contains(*e));
    }
}

/// The lip-sync layer's blend `t` s into a line of `duration_s`: in over 80 ms, out over the
/// 200 ms around its end (the line is dropped 150 ms after it).
fn lip_alpha(t: f32, duration_s: f32) -> f32 {
    let fade_in = (t / 0.08).clamp(0.0, 1.0);
    let fade_out = ((duration_s + 0.15 - t) / 0.2).clamp(0.0, 1.0);
    fade_in.min(fade_out)
}

/// Sets each active voice's lip-sync node weight/seek (playing from wall-clock elapsed time since the
/// line started — close enough to the audio's own position for a lip-sync read, and far simpler than
/// polling kira's playback position every frame), stops it when the line ends, and drops finished voices.
fn drive_active(voice: Option<ResMut<Voice>>, mut players: Query<&mut AnimationPlayer>) {
    let Some(mut voice) = voice else { return };
    voice.active.retain_mut(|a| {
        let elapsed = a.start.elapsed().as_secs_f32();
        let done = elapsed > a.duration_s + 0.15;
        if let Some(node) = a.lip
            && let Ok(mut player) = players.get_mut(a.speaker)
        {
            let weight = if done { 0.0 } else { 1.0 };
            let t = elapsed.clamp(0.0, a.duration_s.max(0.01));
            match player.animation_mut(node) {
                Some(anim) => {
                    anim.set_weight(weight).set_seek_time(t);
                }
                None if !done => {
                    player.start(node).pause().set_weight(weight).set_seek_time(t);
                }
                None => {}
            }
        }
        !done
    });
}

/// The line being spoken now (the newest), for HL's subtitle widget (`crate::hlui::subtitles`):
/// its `LineID` (HL's string key for the subtitle) and speaker folder (a name key).
#[derive(Resource, Default, Clone, PartialEq, Debug)]
pub struct SubtitleNow {
    pub line_id: Option<String>,
    pub speaker: String,
}

fn subtitle_ui(settings: Res<VoiceSettings>, voice: Option<Res<Voice>>, index: Option<Res<VoiceIndex>>, mut now: ResMut<SubtitleNow>, mut text: Single<&mut Text, With<SubtitleText>>) {
    let newest = voice.as_ref().filter(|_| settings.subtitles).and_then(|v| v.active.iter().max_by_key(|a| a.start));
    let want = SubtitleNow {
        line_id: newest.map(|a| a.line_id.clone()),
        speaker: newest.and_then(|a| index.as_ref().and_then(|i| i.line(&a.line_id)).map(|l| l.speaker.clone())).unwrap_or_default(),
    };
    if *now != want {
        *now = want;
    }
    // HL's own subtitle widget draws them (`crate::hlui::subtitles`) unless `OPENHL_HLUI=0`.
    if crate::hlui::enabled() {
        if !text.0.is_empty() {
            text.0.clear();
        }
        return;
    }
    let s = match (&voice, settings.subtitles) {
        (_, false) | (None, true) => String::new(),
        (Some(v), true) => v
            .active
            .iter()
            .filter(|a| a.subtitle.is_some())
            .max_by_key(|a| a.start)
            .and_then(|a| a.subtitle.clone())
            .unwrap_or_default(),
    };
    if text.0 != s {
        text.0 = s;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lip_alpha_fades_in_and_out() {
        assert_eq!(lip_alpha(0.0, 2.0), 0.0);
        assert_eq!(lip_alpha(0.04, 2.0), 0.5);
        assert_eq!(lip_alpha(1.0, 2.0), 1.0);
        assert!((lip_alpha(2.05, 2.0) - 0.5).abs() < 1e-5);
        assert_eq!(lip_alpha(2.2, 2.0), 0.0);
    }

    #[test]
    fn pose_only_lipsync_expands_to_facs() {
        let fp = hlassets::export::facepose::FacePoses { path: String::new(), additive: true, poses: vec![("Pose_AON".into(), vec![("jaw_drop_mid".into(), 0.4)])], jaw_deg: vec![("Pose_AON".into(), -3.65)], ..Default::default() };
        let mut c = LipCurves { frame_rate: 30.0, curves: [("Pose_AON".to_string(), vec![0.0, 1.0])].into_iter().collect() };
        assert!(c.expand_poses(&fp));
        assert!((c.sample("jaw_drop_mid", 1.0 / 30.0) - 0.4).abs() < 1e-5);
    }

    /// `drive_morphs` (lip-sync into the face arbiter's layer) and `handle_speak` (pose expansion)
    /// initialise in a World.
    #[test]
    fn systems_initialise() {
        let mut w = World::new();
        IntoSystem::into_system(drive_morphs).initialize(&mut w);
        IntoSystem::into_system(handle_speak).initialize(&mut w);
    }
}
