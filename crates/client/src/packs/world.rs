//! Content packs in the game (docs/design/content-packs.md §3.4, §5, §6).
//!
//! - **Binding**: the first `PackSync` must match the manifest this client downloaded; a mismatch,
//!   or a second `PackSync` with another hash, ends pack use for the session (fallbacks only).
//! - **Assets** come from the cache only, through `packs::load_canonical` on a loader thread, and
//!   are built from our decoded data: images from RGBA rows (client-made mips), meshes and
//!   `StandardMaterial`s from the canonical model (no custom shaders), sounds as PCM, music as the
//!   canonical Ogg stream. Never Bevy's image, glTF or audio loaders.
//! - **Props** (`PackProp`, replicated): the transform is checked on arrival; the collision box comes
//!   from the replicated bounds (the server's box, with or without the pack); without the model (no
//!   pack, not loaded yet, over budget) a plain grey box of the same bounds shows.
//! - **Budgets** (every 250 ms, deterministic: by distance, then entity): props drawn, pack
//!   triangles, draw primitives, texture memory (`render::vram::pack_texture_budget_mib`), resident
//!   models; the farthest degrade to untextured, then to boxes.
//! - **Audio**: pack sounds on the SFX bus (16 voices, oldest-farthest stops first), pack music in
//!   place of HL's music under the music volume. Pack content never reaches launcher or system UI.

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, mpsc},
};

use avian3d::prelude::{Collider, RigidBody};
use bevy::{
    asset::RenderAssetUsages,
    image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor},
    mesh::{Indices, PrimitiveTopology},
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
};
use lightyear::prelude::MessageReceiver;
use packs::{Kind, Limits, Loaded, model};
use shared::packs::{MAX_VOICES, PackAudio, PackProp, PackSync};

use super::fetch::AssetState;

/// §6 budgets.
pub const PROPS_MAX: usize = 1024;
pub const TRIS_MAX: u64 = 1_500_000;
pub const PRIMITIVES_MAX: usize = 2048;
pub const MODELS_MAX: usize = 256;
pub const MESH_BYTES_MAX: u64 = 192 << 20;
pub const PCM_BYTES_MAX: u64 = 256 << 20;
const BUDGET_EVERY_S: f32 = 0.25;
/// Already-admitted props keep their place up to this much over a budget (hysteresis).
const HYSTERESIS: f32 = 1.1;
/// A sound waiting for its asset to load is dropped after this long (a late sound is wrong).
const SOUND_LOAD_WAIT_S: f32 = 1.0;

pub struct PacksWorldPlugin;

impl Plugin for PacksWorldPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<PackWorld>()
            .init_resource::<PackImages>()
            .add_observer(on_prop_removed)
            .add_systems(Update, (receive_sync, pump_loads, receive_audio, props, budgets, audio_tick).chain().in_set(crate::net::NetSet));
    }
}

/// A loaded model's GPU-side parts, shared by every prop of it.
struct ModelRes {
    parts: Vec<(Handle<Mesh>, Handle<StandardMaterial>, Handle<StandardMaterial>)>,
    tris: u64,
    tex_bytes: u64,
    mesh_bytes: u64,
    last_used: f32,
}

/// What a prop shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Show {
    Model,
    /// The model without textures (texture budget).
    Plain,
    Box,
}

/// Per prop: its collider, its visual children and what they show.
#[derive(Component)]
pub struct PropView {
    collider: Option<Entity>,
    visual: Vec<Entity>,
    showing: Option<Show>,
    want: Show,
    prop: PackProp,
}

struct Voice {
    handle: u32,
    track: kira::track::SpatialTrackHandle,
    sound: kira::sound::static_sound::StaticSoundHandle,
    started: f32,
    at: Option<Vec3>,
    follow: Option<u64>,
}

struct Waiting {
    msg: PackAudio,
    since: f32,
}

/// The session's pack state.
#[derive(Resource, Default)]
pub struct PackWorld {
    /// `None` until `PackSync`; `Some(false)`: fallbacks for the rest of the session.
    pub bound: Option<bool>,
    sync: Option<[u8; 32]>,
    loader: Option<Loader>,
    requested: HashSet<u16>,
    failed: HashSet<u16>,
    models: HashMap<u16, ModelRes>,
    sounds: HashMap<u16, (kira::sound::static_sound::StaticSoundData, f32)>,
    music: HashMap<u16, Vec<u8>>,
    /// kira's handles are not `Sync`: behind a lock.
    voices: Mutex<Vec<Voice>>,
    waiting: Vec<Waiting>,
    /// The track wanted (`Some`) and whether it is playing.
    music_want: Option<(Option<u16>, u32, bool)>,
    music_playing: Option<u16>,
    next_budget: f32,
    grey: Option<(Handle<Mesh>, Handle<StandardMaterial>)>,
}

/// Pack images for item-cell icons (`hlui::plugin`).
#[derive(Resource, Default)]
pub struct PackImages {
    ready: HashMap<u16, Handle<Image>>,
    want: Mutex<HashSet<u16>>,
    /// Bumped when an image becomes ready (the window redraws).
    pub rev: u64,
}

impl PackImages {
    pub fn get(&self, index: u16) -> Option<Handle<Image>> {
        self.ready.get(&index).cloned()
    }

    /// Asks for an image to be loaded (if the pack has it).
    pub fn want(&self, index: u16) {
        if let Ok(mut w) = self.want.lock() {
            w.insert(index);
        }
    }
}

/// The loader thread: cache read + `load_canonical` under the panic guard, one asset at a time.
struct Loader {
    tx: mpsc::Sender<(u16, Kind, [u8; 32])>,
    rx: Mutex<mpsc::Receiver<(u16, Result<Loaded, String>)>>,
}

impl Loader {
    fn start() -> Option<Loader> {
        let cache = super::shared_cache()?;
        let (tx, jobs) = mpsc::channel::<(u16, Kind, [u8; 32])>();
        let (done, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("pack-load".into())
            .spawn(move || {
                crate::hw::threads::lower_current_thread_priority();
                let limits = Limits::DEFAULT;
                for (i, kind, sha) in jobs {
                    let record = cache.lock().ok().and_then(|mut c| c.load(kind, &sha));
                    let r = match record {
                        None => Err("not in the cache".to_owned()),
                        Some(bytes) => packs::validate_with_panic_guard(|| packs::load_canonical(kind, &bytes, &limits)).map_err(|e| {
                            if let Ok(mut c) = cache.lock() {
                                c.forget_original(kind, &sha);
                            }
                            e.to_string()
                        }),
                    };
                    if done.send((i, r)).is_err() {
                        return;
                    }
                }
            })
            .ok()?;
        Some(Loader { tx, rx: Mutex::new(rx) })
    }
}

impl PackWorld {
    /// The asset at `index` if this session may use it: bound, known kind `kind`, ready in the cache.
    fn usable(&self, index: u16, kind: Kind) -> Option<(Arc<super::Active>, [u8; 32])> {
        if self.bound != Some(true) || self.failed.contains(&index) {
            return None;
        }
        let a = super::active()?;
        let e = a.manifest.entries.get(usize::from(index))?;
        (e.kind.known() == Some(kind) && a.job.state(usize::from(index)) == AssetState::Ready).then(|| (a.clone(), e.sha256))
    }

    fn request(&mut self, index: u16, kind: Kind) {
        if self.requested.contains(&index) {
            return;
        }
        let Some((_, sha)) = self.usable(index, kind) else { return };
        if self.loader.is_none() {
            self.loader = Loader::start();
        }
        if let Some(l) = &self.loader
            && l.tx.send((index, kind, sha)).is_ok()
        {
            self.requested.insert(index);
        }
    }
}

/// `PackSync`: binds the session to the downloaded manifest (§3.4).
fn receive_sync(mut st: ResMut<PackWorld>, mut rx: Query<&mut MessageReceiver<PackSync>, With<crate::net::NetClient>>) {
    let Ok(mut rx) = rx.single_mut() else { return };
    for m in rx.receive() {
        let ours = super::active().map(|a| a.sha256);
        st.bind(m.sha256, ours);
    }
}

impl PackWorld {
    /// One `PackSync` (`ours`: the manifest this client downloaded). The first binds the session
    /// if it matches; a mismatch, or any later one with another hash, means fallbacks for good.
    pub fn bind(&mut self, theirs: [u8; 32], ours: Option<[u8; 32]>) {
        match self.sync {
            Some(h) if h != theirs => {
                warn!("packs: the server sent a second, different content manifest; using fallbacks for the rest of the session");
                self.bound = Some(false);
            }
            Some(_) => {}
            None => {
                self.sync = Some(theirs);
                self.bound = Some(ours == Some(theirs));
                match ours {
                    Some(o) if o != theirs => warn!("packs: the server's content manifest is not the one downloaded; using fallbacks"),
                    None => info!("packs: the server has custom content; playing without it"),
                    _ => info!("packs: server content bound to this session"),
                }
            }
        }
    }
}

/// Bevy image from decoded RGBA8 rows, with client-made box-filtered mips.
pub fn image_from(img: &packs::image::Rgba8, srgb: bool, sampler: Option<model::Sampler>) -> Image {
    let (mut w, mut h) = (img.width, img.height);
    let mut all = img.pixels.clone();
    let mut cur = img.pixels.clone();
    let mut levels = 1u32;
    while w > 1 || h > 1 {
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let mut next = vec![0u8; (nw * nh * 4) as usize];
        for y in 0..nh {
            for x in 0..nw {
                for c in 0..4 {
                    let mut sum = 0u32;
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let sx = (x * 2 + dx).min(w - 1);
                        let sy = (y * 2 + dy).min(h - 1);
                        sum += u32::from(cur[((sy * w + sx) * 4 + c) as usize]);
                    }
                    next[((y * nw + x) * 4 + c) as usize] = (sum / 4) as u8;
                }
            }
        }
        all.extend_from_slice(&next);
        cur = next;
        (w, h) = (nw, nh);
        levels += 1;
    }
    let mut out = Image::new_uninit(Extent3d { width: img.width, height: img.height, depth_or_array_layers: 1 }, TextureDimension::D2, if srgb { TextureFormat::Rgba8UnormSrgb } else { TextureFormat::Rgba8Unorm }, RenderAssetUsages::RENDER_WORLD);
    out.data = Some(all);
    out.texture_descriptor.mip_level_count = levels;
    let s = sampler.unwrap_or_default();
    let wrap = |w: model::Wrap| match w {
        model::Wrap::Repeat => ImageAddressMode::Repeat,
        model::Wrap::ClampToEdge => ImageAddressMode::ClampToEdge,
        model::Wrap::MirroredRepeat => ImageAddressMode::MirrorRepeat,
    };
    let near_mag = matches!(s.mag, model::MagFilter::Nearest);
    let near_min = matches!(s.min, model::MinFilter::Nearest | model::MinFilter::NearestMipmapNearest | model::MinFilter::NearestMipmapLinear);
    let near_mip = matches!(s.min, model::MinFilter::NearestMipmapNearest | model::MinFilter::LinearMipmapNearest);
    let f = |n: bool| if n { ImageFilterMode::Nearest } else { ImageFilterMode::Linear };
    out.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor { address_mode_u: wrap(s.wrap_s), address_mode_v: wrap(s.wrap_t), mag_filter: f(near_mag), min_filter: f(near_min), mipmap_filter: f(near_mip), anisotropy_clamp: 4, ..default() });
    out
}

/// Bytes an image takes on the GPU with its mips.
fn image_bytes(img: &packs::image::Rgba8) -> u64 {
    u64::from(img.width) * u64::from(img.height) * 4 * 4 / 3
}

/// kira sound data from canonical PCM (no decoder runs at play time).
pub fn static_sound(p: &packs::audio::Pcm) -> kira::sound::static_sound::StaticSoundData {
    let ch = usize::from(p.channels.max(1));
    let k = 1.0 / 32768.0;
    let frames: Arc<[kira::Frame]> = p
        .samples
        .chunks_exact(ch)
        .map(|s| if ch == 1 { kira::Frame::from_mono(f32::from(s[0]) * k) } else { kira::Frame { left: f32::from(s[0]) * k, right: f32::from(s[1]) * k } })
        .collect();
    kira::sound::static_sound::StaticSoundData { sample_rate: p.rate, frames, settings: Default::default(), slice: None }
}

/// The model's meshes and materials (textured and plain), built from the canonical model.
fn build_model(m: &model::Model, meshes: &mut Assets<Mesh>, mats: &mut Assets<StandardMaterial>, images: &mut Assets<Image>) -> ModelRes {
    // Each image once; base colour / emissive in sRGB, the rest linear (by first use).
    let mut srgb = vec![true; m.images.len()];
    for mat in &m.materials {
        for t in [mat.metallic_roughness_texture, mat.normal_texture, mat.occlusion_texture].into_iter().flatten() {
            if let Some(s) = srgb.get_mut(t.image as usize) {
                *s = false;
            }
        }
    }
    let mut handles: HashMap<(u32, model::Sampler), Handle<Image>> = HashMap::new();
    let mut tex_bytes = 0;
    let mut tex = |t: Option<model::TextureRef>| -> Option<Handle<Image>> {
        let t = t?;
        let img = m.images.get(t.image as usize)?;
        Some(
            handles
                .entry((t.image, t.sampler))
                .or_insert_with(|| {
                    tex_bytes += image_bytes(img);
                    images.add(image_from(img, srgb[t.image as usize], Some(t.sampler)))
                })
                .clone(),
        )
    };
    let mut built: Vec<(Handle<StandardMaterial>, Handle<StandardMaterial>, bool)> = vec![];
    for mat in &m.materials {
        let alpha_mode = match mat.alpha_mode {
            model::AlphaMode::Opaque => AlphaMode::Opaque,
            model::AlphaMode::Mask => AlphaMode::Mask(mat.alpha_cutoff),
            model::AlphaMode::Blend => AlphaMode::Blend,
        };
        let [r, g, b, a] = mat.base_color;
        let plain = StandardMaterial {
            base_color: Color::LinearRgba(LinearRgba::new(r, g, b, a)),
            metallic: mat.metallic,
            perceptual_roughness: mat.roughness,
            emissive: LinearRgba::new(mat.emissive[0], mat.emissive[1], mat.emissive[2], 1.0) * mat.emissive_strength,
            alpha_mode,
            double_sided: mat.double_sided,
            cull_mode: if mat.double_sided { None } else { Some(bevy::render::render_resource::Face::Back) },
            unlit: mat.unlit,
            ..default()
        };
        let textured = StandardMaterial {
            base_color_texture: tex(mat.base_color_texture),
            metallic_roughness_texture: tex(mat.metallic_roughness_texture),
            normal_map_texture: tex(mat.normal_texture),
            occlusion_texture: tex(mat.occlusion_texture),
            emissive_texture: tex(mat.emissive_texture),
            ..plain.clone()
        };
        let has_normal = textured.normal_map_texture.is_some();
        built.push((mats.add(textured), mats.add(plain), has_normal));
    }
    let default_mat = (mats.add(StandardMaterial { base_color: Color::srgb(0.8, 0.8, 0.8), ..default() }), None::<()>);
    let mut parts = vec![];
    let mut tris = 0;
    let mut mesh_bytes = 0;
    for p in &m.primitives {
        // Kept in the main world too: several systems read vertex data of any drawn mesh (texture
        // streaming, picking), and a render-world-only mesh panics there. Pack meshes are small.
        let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, p.positions.clone());
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, p.normals.clone());
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, p.uvs.clone());
        mesh.insert_indices(Indices::U32(p.indices.clone()));
        let mat = p.material.and_then(|i| built.get(i as usize));
        if mat.is_some_and(|m| m.2) {
            let _ = mesh.generate_tangents();
        }
        tris += p.indices.len() as u64 / 3;
        mesh_bytes += p.positions.len() as u64 * 32 + p.indices.len() as u64 * 4;
        let (t, pl) = mat.map_or((default_mat.0.clone(), default_mat.0.clone()), |m| (m.0.clone(), m.1.clone()));
        parts.push((meshes.add(mesh), t, pl));
    }
    ModelRes { parts, tris, tex_bytes, mesh_bytes, last_used: 0.0 }
}

/// Finished loads → engine assets.
fn pump_loads(mut st: ResMut<PackWorld>, mut meshes: ResMut<Assets<Mesh>>, mut mats: ResMut<Assets<StandardMaterial>>, mut images: ResMut<Assets<Image>>, mut icons: ResMut<PackImages>, time: Res<Time<Real>>) {
    // Icon requests from plugin windows.
    let wanted: Vec<u16> = icons.want.lock().map(|mut w| w.drain().collect()).unwrap_or_default();
    for i in wanted {
        if !icons.ready.contains_key(&i) {
            st.request(i, Kind::Image);
        }
    }
    let done: Vec<(u16, Result<Loaded, String>)> = match &st.loader {
        Some(l) => l.rx.lock().map(|r| r.try_iter().take(4).collect()).unwrap_or_default(),
        None => return,
    };
    let now = time.elapsed_secs();
    for (i, r) in done {
        st.requested.remove(&i);
        match r {
            Err(why) => {
                warn!("packs: asset {i} unusable: {why}");
                st.failed.insert(i);
            }
            Ok(Loaded::Image(img)) => {
                icons.ready.insert(i, images.add(image_from(&img, true, None)));
                icons.rev += 1;
            }
            Ok(Loaded::Sound(pcm)) => {
                st.sounds.insert(i, (static_sound(&pcm), now));
            }
            Ok(Loaded::Music(m)) => {
                st.music.insert(i, m.ogg);
            }
            Ok(Loaded::Model(m)) => {
                let mut res = build_model(&m, &mut meshes, &mut mats, &mut images);
                res.last_used = now;
                st.models.insert(i, res);
            }
        }
    }
    // Decoded PCM over its budget: least recently used goes (replay reloads it from the cache).
    let mut pcm: u64 = st.sounds.values().map(|(s, _)| s.frames.len() as u64 * 8).sum();
    while pcm > PCM_BYTES_MAX {
        let Some(oldest) = st.sounds.iter().min_by(|a, b| a.1.1.total_cmp(&b.1.1)).map(|(k, _)| *k) else { break };
        if let Some((s, _)) = st.sounds.remove(&oldest) {
            pcm = pcm.saturating_sub(s.frames.len() as u64 * 8);
        }
    }
}

/// New or changed props: checked, transformed, given their collider and a visual.
fn props(mut commands: Commands, mut st: ResMut<PackWorld>, mut meshes: ResMut<Assets<Mesh>>, mut mats: ResMut<Assets<StandardMaterial>>, changed: Query<(Entity, &PackProp, Option<&PropView>), Changed<PackProp>>) {
    let grey = st
        .grey
        .get_or_insert_with(|| (meshes.add(Cuboid::new(1.0, 1.0, 1.0)), mats.add(StandardMaterial { base_color: Color::srgb(0.55, 0.55, 0.55), perceptual_roughness: 0.9, ..default() })))
        .clone();
    for (e, raw, view) in changed {
        let old_collider = view.as_ref().and_then(|v| v.collider);
        let old_visual: Vec<Entity> = view.as_ref().map(|v| v.visual.clone()).unwrap_or_default();
        if let Some(c) = old_collider {
            commands.entity(c).try_despawn();
        }
        for v in old_visual {
            commands.entity(v).try_despawn();
        }
        let Some(p) = raw.cleaned() else {
            warn!("packs: a prop with out-of-range numbers was ignored");
            commands.entity(e).try_remove::<PropView>();
            continue;
        };
        // The same box the server collides with, from the replicated bounds (never our mesh copy).
        let collider = p.collide.then(|| {
            let (c, half, rot) = p.world_box();
            commands.spawn((Name::new("pack prop collider"), RigidBody::Static, Collider::cuboid(half.x * 2.0, half.y * 2.0, half.z * 2.0), Transform::from_translation(c).with_rotation(rot))).id()
        });
        let visual = vec![spawn_box(&mut commands, e, &p, &grey)];
        commands.entity(e).insert((p.transform(), Visibility::default(), PropView { collider, visual, showing: Some(Show::Box), want: Show::Box, prop: p.clone() }));
        st.request(p.model, Kind::Model);
    }
}

/// The grey stand-in: a box of the prop's bounds (child of the prop, in model space).
fn spawn_box(commands: &mut Commands, parent: Entity, p: &PackProp, grey: &(Handle<Mesh>, Handle<StandardMaterial>)) -> Entity {
    let (lo, hi) = p.bounds;
    let size = (hi - lo).max(Vec3::splat(0.01));
    commands.spawn((Name::new("pack prop box"), Mesh3d(grey.0.clone()), MeshMaterial3d(grey.1.clone()), Transform::from_translation((lo + hi) * 0.5).with_scale(size), ChildOf(parent))).id()
}

fn on_prop_removed(trigger: On<Remove, PackProp>, mut commands: Commands, views: Query<&PropView>) {
    if let Ok(v) = views.get(trigger.entity)
        && let Some(c) = v.collider
    {
        commands.entity(c).try_despawn();
    }
}

/// Admission under the budgets (§6); the farthest degrade first.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Budget {
    pub props: usize,
    pub tris: u64,
    pub primitives: usize,
    pub tex_bytes: u64,
    pub mesh_bytes: u64,
}

/// One prop for [`admit`]: distance, entity bits (ties), its model's cost (`None`: not loaded),
/// and whether it was admitted last time.
#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    pub dist: f32,
    pub id: u64,
    pub cost: Option<(u64, usize, u64, u64)>,
    pub was: Show,
}

/// Deterministic admission: sorted by distance then id; each prop is admitted as a model while
/// every budget holds (props already showing get [`HYSTERESIS`] headroom), as an untextured model
/// while all but the texture budget hold, else a box.
pub fn admit(cands: &mut [Candidate], limits: &Budget) -> Vec<Show> {
    let mut order: Vec<usize> = (0..cands.len()).collect();
    order.sort_by(|&a, &b| cands[a].dist.total_cmp(&cands[b].dist).then(cands[a].id.cmp(&cands[b].id)));
    let mut used = Budget::default();
    let mut tex_seen = 0u64;
    let mut out = vec![Show::Box; cands.len()];
    for i in order {
        let c = cands[i];
        let Some((tris, prims, tex, mesh)) = c.cost else { continue };
        let k = if c.was == Show::Box { 1.0 } else { HYSTERESIS };
        let fits = |n: f64, max: f64| n <= max * f64::from(k);
        let geo_ok = fits((used.props + 1) as f64, limits.props as f64) && fits((used.tris + tris) as f64, limits.tris as f64) && fits((used.primitives + prims) as f64, limits.primitives as f64) && fits((used.mesh_bytes + mesh) as f64, limits.mesh_bytes as f64);
        if !geo_ok {
            continue;
        }
        used.props += 1;
        used.tris += tris;
        used.primitives += prims;
        used.mesh_bytes += mesh;
        // Textures are shared by every prop of a model: counted once per model (approximated by
        // counting a model's textures the first time its cost appears at this size).
        out[i] = if fits((tex_seen + tex) as f64, limits.tex_bytes as f64) {
            tex_seen += tex;
            Show::Model
        } else {
            Show::Plain
        };
    }
    out
}

fn budgets(
    mut commands: Commands,
    mut st: ResMut<PackWorld>,
    time: Res<Time<Real>>,
    tex_settings: Option<Res<crate::texstream::TexStreamSettings>>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    mut views: Query<(Entity, &mut PropView)>,
) {
    let now = time.elapsed_secs();
    if now < st.next_budget {
        return;
    }
    st.next_budget = now + BUDGET_EVERY_S;
    let cam = cams.iter().next().map_or(Vec3::ZERO, |g| g.translation());
    let base_pool = tex_settings.map_or(3000.0, |t| t.pool_mib);
    let limits = Budget { props: PROPS_MAX, tris: TRIS_MAX, primitives: PRIMITIVES_MAX, tex_bytes: (crate::render::vram::pack_texture_budget_mib(base_pool) * 1048576.0) as u64, mesh_bytes: MESH_BYTES_MAX };
    let mut ents = vec![];
    let mut cands = vec![];
    // Distinct models' textures count once: a model's texture cost goes to its nearest prop only.
    let mut tex_counted: HashSet<u16> = HashSet::new();
    let mut list: Vec<(Entity, f32, u16, Show)> = views.iter().map(|(e, v)| (e, v.prop.pos.distance(cam), v.prop.model, v.showing.unwrap_or(Show::Box))).collect();
    list.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.to_bits().cmp(&b.0.to_bits())));
    for (e, dist, model, was) in list {
        let cost = st.models.get(&model).map(|m| {
            let first = tex_counted.insert(model);
            (m.tris, m.parts.len(), if first { m.tex_bytes } else { 0 }, if first { m.mesh_bytes } else { 0 })
        });
        if cost.is_none() && st.bound == Some(true) {
            st.request(model, Kind::Model);
        }
        ents.push((e, model));
        cands.push(Candidate { dist, id: e.to_bits(), cost, was });
    }
    let shows = admit(&mut cands, &limits);
    let grey = st.grey.clone();
    let mut tex_live = 0u64;
    let mut used_models: HashSet<u16> = HashSet::new();
    for ((e, model), show) in ents.into_iter().zip(shows) {
        let Ok((_, mut v)) = views.get_mut(e) else { continue };
        v.want = show;
        if show != Show::Box {
            used_models.insert(model);
        }
        if v.showing == Some(show) {
            continue;
        }
        for c in v.visual.drain(..) {
            commands.entity(c).try_despawn();
        }
        match (show, st.models.get(&model), &grey) {
            (Show::Model | Show::Plain, Some(m), _) => {
                for (mesh, textured, plain) in &m.parts {
                    let mat = if show == Show::Model { textured.clone() } else { plain.clone() };
                    let c = commands.spawn((Name::new("pack prop part"), Mesh3d(mesh.clone()), MeshMaterial3d(mat), Transform::IDENTITY, ChildOf(e))).id();
                    v.visual.push(c);
                }
            }
            (_, _, Some(g)) => {
                let p = v.prop.clone();
                let c = spawn_box(&mut commands, e, &p, g);
                v.visual.push(c);
            }
            _ => {}
        }
        v.showing = Some(show);
    }
    for (i, m) in st.models.iter_mut() {
        if used_models.contains(i) {
            m.last_used = now;
            tex_live += m.tex_bytes;
        }
    }
    // Resident models past the cap: the least recently used with no admitted prop unload.
    while st.models.len() > MODELS_MAX {
        let Some(victim) = st.models.iter().filter(|(i, _)| !used_models.contains(i)).min_by(|a, b| a.1.last_used.total_cmp(&b.1.last_used)).map(|(i, _)| *i) else { break };
        st.models.remove(&victim);
    }
    crate::render::vram::PACK_TEXTURE_BYTES.store(tex_live, std::sync::atomic::Ordering::Relaxed);
    crate::render::vram::PACK_MESH_BYTES.store(st.models.values().map(|m| m.mesh_bytes).sum(), std::sync::atomic::Ordering::Relaxed);
}

/// The voice to stop for a new one: the farthest from the listener, then the oldest.
pub fn steal(voices: &[(f32, f32)]) -> Option<usize> {
    (0..voices.len()).max_by(|&a, &b| voices[a].0.total_cmp(&voices[b].0).then(voices[b].1.total_cmp(&voices[a].1)))
}

fn receive_audio(
    mut st: ResMut<PackWorld>,
    time: Res<Time<Real>>,
    sfx: Option<Res<crate::sfx::Sfx>>,
    music: Option<Res<crate::audio::Music>>,
    players: Query<(&shared::combat::PlayerId, &GlobalTransform)>,
    mut rx: Query<&mut MessageReceiver<PackAudio>, With<crate::net::NetClient>>,
) {
    let now = time.elapsed_secs();
    let mut msgs: Vec<PackAudio> = std::mem::take(&mut st.waiting).into_iter().filter(|w| now - w.since < SOUND_LOAD_WAIT_S).map(|w| w.msg).collect();
    if let Ok(mut rx) = rx.single_mut() {
        // At most a frame's worth: a flood can't stall the frame.
        msgs.extend(rx.receive().take(64).filter_map(PackAudio::cleaned));
    }
    for m in msgs {
        match m {
            PackAudio::Play { handle, sound, at, follow, volume_db, pitch, max_distance, looped } => {
                if st.usable(sound, Kind::Sound).is_none() {
                    continue;
                }
                let Some((data, _)) = st.sounds.get(&sound).cloned() else {
                    st.request(sound, Kind::Sound);
                    st.waiting.push(Waiting { msg: PackAudio::Play { handle, sound, at, follow, volume_db, pitch, max_distance, looped }, since: now });
                    continue;
                };
                st.sounds.insert(sound, (data.clone(), now));
                let Some(sfx) = sfx.as_deref() else { continue };
                let listener = sfx.listener_pos().unwrap_or(Vec3::ZERO);
                let pos = match follow {
                    Some(pid) => match players.iter().find(|(p, _)| p.0 == pid) {
                        Some((_, g)) => Some(g.translation()),
                        None => continue,
                    },
                    None => at,
                };
                let mut voices = st.voices.lock().unwrap_or_else(|e| e.into_inner());
                if voices.len() >= MAX_VOICES {
                    let scores: Vec<(f32, f32)> = voices.iter().map(|v| (v.at.map_or(0.0, |p| p.distance(listener)), v.started)).collect();
                    if let Some(i) = steal(&scores) {
                        let mut v = voices.remove(i);
                        v.sound.stop(kira::Tween::default());
                    }
                }
                drop(voices);
                let mut data = data.playback_rate(kira::PlaybackRate(f64::from(pitch)));
                if looped {
                    data = data.loop_region(..);
                }
                if let Some((track, sound)) = sfx.play_pack(data, pos, volume_db, max_distance) {
                    st.voices.lock().unwrap_or_else(|e| e.into_inner()).push(Voice { handle, track, sound, started: now, at: pos, follow });
                }
            }
            PackAudio::Stop { handle, fade_ms } => {
                for v in st.voices.lock().unwrap_or_else(|e| e.into_inner()).iter_mut().filter(|v| v.handle == handle) {
                    v.sound.stop(kira::Tween { duration: std::time::Duration::from_millis(u64::from(fade_ms)), ..Default::default() });
                }
            }
            PackAudio::Music { track, fade_ms, looped } => {
                st.music_want = Some((track, fade_ms, looped));
            }
        }
    }
    // Music: a usable track replaces HL's; anything else gives it back.
    if let Some((track, fade_ms, looped)) = st.music_want {
        let fade_s = f64::from(fade_ms) / 1000.0;
        let usable = track.filter(|t| st.usable(*t, Kind::Music).is_some());
        match usable {
            Some(t) if st.music_playing != Some(t) => match st.music.get(&t).cloned() {
                Some(ogg) => {
                    if let Some(m) = music.as_deref()
                        && m.engine().play_pack(ogg, fade_s, looped)
                    {
                        st.music_playing = Some(t);
                    }
                    st.music_want = None;
                }
                None => st.request(t, Kind::Music),
            },
            Some(_) => st.music_want = None,
            None => {
                if st.music_playing.take().is_some()
                    && let Some(m) = music.as_deref()
                {
                    m.engine().stop_pack(fade_s);
                }
                st.music_want = None;
            }
        }
    }
}

/// Followed voices move with their player; finished voices are dropped.
fn audio_tick(st: Res<PackWorld>, players: Query<(&shared::combat::PlayerId, &GlobalTransform)>, sfx: Option<Res<crate::sfx::Sfx>>) {
    let listener = sfx.as_deref().and_then(|s| s.listener_pos());
    let mut voices = st.voices.lock().unwrap_or_else(|e| e.into_inner());
    voices.retain(|v| v.sound.state() != kira::sound::PlaybackState::Stopped);
    for v in voices.iter_mut() {
        let pos = match (v.follow, v.at) {
            (Some(pid), _) => players.iter().find(|(p, _)| p.0 == pid).map(|(_, g)| g.translation()),
            (None, None) => listener,
            (None, Some(_)) => None,
        };
        if let Some(p) = pos {
            crate::sfx::SfxInner::move_pack(&mut v.track, p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(dist: f32, id: u64, tris: u64, tex: u64, was: Show) -> Candidate {
        Candidate { dist, id, cost: Some((tris, 1, tex, 1000)), was }
    }

    #[test]
    fn admission_is_by_distance_and_degrades_the_farthest() {
        let limits = Budget { props: 3, tris: 300, primitives: 100, tex_bytes: 100, mesh_bytes: u64::MAX };
        let mut c = vec![cand(30.0, 3, 100, 0, Show::Box), cand(10.0, 1, 100, 60, Show::Box), cand(20.0, 2, 100, 60, Show::Box), cand(40.0, 4, 100, 0, Show::Box), Candidate { dist: 1.0, id: 9, cost: None, was: Show::Box }];
        let s = admit(&mut c, &limits);
        assert_eq!(s, vec![Show::Model, Show::Model, Show::Plain, Show::Box, Show::Box]);
        // Same input, same answer; ties break by id.
        let mut d = vec![cand(5.0, 2, 200, 0, Show::Box), cand(5.0, 1, 200, 0, Show::Box)];
        assert_eq!(admit(&mut d, &limits), vec![Show::Box, Show::Model]);
        // Hysteresis: an admitted prop keeps its place up to 10 % over.
        let mut h = vec![cand(1.0, 1, 200, 0, Show::Box), cand(2.0, 2, 120, 0, Show::Model)];
        assert_eq!(admit(&mut h, &limits), vec![Show::Model, Show::Model]);
        let mut h2 = vec![cand(1.0, 1, 200, 0, Show::Box), cand(2.0, 2, 120, 0, Show::Box)];
        assert_eq!(admit(&mut h2, &limits), vec![Show::Model, Show::Box]);
    }

    #[test]
    fn a_flood_of_props_stays_inside_the_budget() {
        let limits = Budget { props: PROPS_MAX, tris: TRIS_MAX, primitives: PRIMITIVES_MAX, tex_bytes: 512 << 20, mesh_bytes: MESH_BYTES_MAX };
        let mut c: Vec<Candidate> = (0..20_000).map(|i| cand(i as f32, i, 5_000, 0, Show::Box)).collect();
        let s = admit(&mut c, &limits);
        let models = s.iter().filter(|s| **s != Show::Box).count();
        assert!(models <= PROPS_MAX && models as u64 * 5_000 <= TRIS_MAX, "{models}");
        assert_eq!(models, 300, "1.5 M triangles / 5000");
    }

    #[test]
    fn the_farthest_then_oldest_voice_is_stolen() {
        assert_eq!(steal(&[(5.0, 1.0), (50.0, 3.0), (50.0, 2.0), (1.0, 0.0)]), Some(2));
        assert_eq!(steal(&[]), None);
    }

    #[test]
    fn images_get_a_full_mip_chain_from_our_pixels() {
        let img = packs::image::Rgba8 { width: 8, height: 4, pixels: vec![200; 8 * 4 * 4] };
        let i = image_from(&img, true, None);
        assert_eq!(i.texture_descriptor.mip_level_count, 4);
        assert_eq!(i.data.as_ref().unwrap().len(), (32 + 8 + 2 + 1) * 4);
        assert_eq!(i.texture_descriptor.format, TextureFormat::Rgba8UnormSrgb);
    }

    #[test]
    fn the_sample_cube_builds_meshes_and_materials() {
        let limits = Limits::DEFAULT;
        let c = packs::disarm(Kind::Model, &packs::testkit::cube_glb(), &limits, &packs::Deadline::none()).unwrap();
        let Loaded::Model(m) = packs::load_canonical(Kind::Model, &c.bytes, &limits).unwrap() else { panic!() };
        let (mut meshes, mut mats, mut images) = (Assets::<Mesh>::default(), Assets::<StandardMaterial>::default(), Assets::<Image>::default());
        let r = build_model(&m, &mut meshes, &mut mats, &mut images);
        assert_eq!((r.tris, r.parts.len()), (12, 1));
        assert!(r.tex_bytes > 0 && images.len() == 1);
        let textured = mats.get(&r.parts[0].1).unwrap();
        let plain = mats.get(&r.parts[0].2).unwrap();
        assert!(textured.base_color_texture.is_some() && plain.base_color_texture.is_none());
        let mesh = meshes.get(&r.parts[0].0).unwrap();
        assert_eq!(mesh.count_vertices(), 24);
    }

    #[test]
    fn unbound_sessions_use_nothing_from_the_pack() {
        super::super::set_active(None);
        let mut st = PackWorld::default();
        assert!(st.usable(0, Kind::Model).is_none());
        st.bound = Some(true);
        assert!(st.usable(0, Kind::Model).is_none(), "no active pack");
        st.request(0, Kind::Model);
        assert!(st.requested.is_empty() && st.loader.is_none());
    }

    /// The plugin's systems initialise in a World and a prop without the pack becomes a grey box
    /// with the server's collision box; a hostile prop gets nothing.
    #[test]
    fn props_without_the_pack_get_a_box_and_its_collider() {
        super::super::set_active(None);
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default())).init_asset::<Mesh>().init_asset::<StandardMaterial>().init_asset::<Image>().add_plugins(PacksWorldPlugin);
        let p = PackProp { model: 3, texture: None, pos: Vec3::new(4.0, 1.0, 2.0), rot: Quat::IDENTITY, scale: 2.0, bounds: (Vec3::splat(-0.5), Vec3::splat(0.5)), collide: true };
        let ok = app.world_mut().spawn(p.clone()).id();
        let bad = app.world_mut().spawn(PackProp { pos: Vec3::splat(f32::NAN), ..p.clone() }).id();
        app.update();
        let v = app.world().get::<PropView>(ok).expect("view");
        assert_eq!(v.showing, Some(Show::Box));
        let col = v.collider.expect("collider");
        let t = app.world().get::<Transform>(col).unwrap();
        assert!((t.translation - p.pos).length() < 1e-5);
        assert!(app.world().get::<Collider>(col).is_some());
        assert_eq!(app.world().get::<Transform>(ok).unwrap().scale, Vec3::splat(2.0));
        assert!(app.world().get::<PropView>(bad).is_none(), "a non-finite prop shows nothing");
        // Despawning the prop takes its collider with it.
        app.world_mut().despawn(ok);
        app.update();
        assert!(app.world().get_entity(col).is_err());
    }

    /// §3.4: a mismatching manifest, or a mid-session swap, ends pack use for the session.
    #[test]
    fn pack_sync_binds_once_and_a_swap_unbinds_for_good() {
        let (a, b) = ([1u8; 32], [2u8; 32]);
        let mut st = PackWorld::default();
        st.bind(a, Some(a));
        assert_eq!(st.bound, Some(true));
        st.bind(a, Some(a));
        assert_eq!(st.bound, Some(true), "the same hash again is fine");
        st.bind(b, Some(b));
        assert_eq!(st.bound, Some(false), "a different hash mid-session");
        st.bind(a, Some(a));
        assert_eq!(st.bound, Some(false), "and it stays off");
        let mut other = PackWorld::default();
        other.bind(b, Some(a));
        assert_eq!(other.bound, Some(false), "not the manifest we downloaded");
        let mut declined = PackWorld::default();
        declined.bind(a, None);
        assert_eq!(declined.bound, Some(false), "declined: fallbacks");
    }

    /// A flood of pack audio for a session without the pack plays nothing and queues nothing.
    #[test]
    fn audio_for_an_unbound_session_is_dropped() {
        super::super::set_active(None);
        let mut st = PackWorld::default();
        st.bind([3u8; 32], None);
        for i in 0..10_000u16 {
            assert!(st.usable(i, Kind::Sound).is_none());
        }
        assert!(st.waiting.is_empty() && st.requested.is_empty());
    }

    #[test]
    fn mono_and_stereo_pcm_become_kira_frames() {
        let mono = packs::audio::Pcm { rate: 22050, channels: 1, frames: 2, samples: vec![16384, -32768] };
        let s = static_sound(&mono);
        assert_eq!(s.frames.len(), 2);
        assert!((s.frames[0].left - 0.5).abs() < 1e-6 && s.frames[0].left == s.frames[0].right);
        let st = packs::audio::Pcm { rate: 48000, channels: 2, frames: 1, samples: vec![0, 16384] };
        assert!((static_sound(&st).frames[0].right - 0.5).abs() < 1e-6);
    }
}
