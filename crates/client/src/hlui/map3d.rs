//! HL's real map: the 3D papercraft map scenes HL films with its map camera
//! (`/Game/Levels/UI/Map/Levels/UI_MapOverland` / `UI_MapHogwarts` / `UI_MapHogsmeade`: watercolour
//! terrain sections `SM_Map_Overland_{N,M,MS,S,E,W}` painted with 4K `T_Map_Overland_*_D`, the
//! papercraft castle `SM_Map_OL_*`, villages `SM_UI_Map_Overland_*`, paper trees, water), framed
//! by HL's own camera parameters (`/Game/UI/Map/DT_MCP_*`: pitch / yaw / radius defaults and
//! limits, drag speed, flick deceleration). docs/research/hl-ui-catalog.md, "Map".
//!
//! Rendering: the scene's meshes and textures are decoded from the install on a background thread
//! (hlassets level gather + static mesh + material decoders, BCn passthrough textures), then drawn
//! on their own render layer ([`MAP_LAYER`]) by a second `Camera3d` into an image the map screen
//! shows full-screen (`hlui::map`). Materials are drawn unlit from their painted base colour with a
//! soft baked relief (HL's map materials are hand-painted watercolour; its lighting is a gentle
//! key light). Nothing is cached to disk.
//!
//! Opening the full map plays HL's paper transition ([`PaperExt`], `mappaper.wgsl`): the painted
//! scene spreads out from the focus over blank paper along `C_PaperTransitionCurve_*`.
//!
//! Static opaque / masked instances are baked into a few stage-space meshes per (material, 40 m
//! cell) on the loader thread ([`merge_instances`]; the Overland scene's 5,192 instance parts
//! become ~100 entities), so the throttled minimap's returns and stage re-poses stay cheap.
//!
//! The HUD minimap films the same scene ([`Map3d::mini`]): while the full map is closed, the one
//! map camera films a near top-down view into its own third-resolution target ([`Map3d::mini_target`], no MSAA),
//! around the player, turned so the player's camera forward is up, re-rendered at
//! [`MINI_HZ`] rather than every frame (the minimap moves slowly; the scene is the expensive
//! part). The full map always wins the camera; HL hides the HUD under its map anyway.
//!
//! Many systems pick "the first / active `Camera3d`" for streaming, audio and culling. So that a
//! second camera can never move the world's focus, the map camera always sits exactly on the main
//! camera's transform and the *scene* is placed in front of it ([`place_stage`]): the scene's root
//! = main camera × inverse(virtual map camera). Everything world-facing sees the same camera pose
//! whichever camera it picks; the map scene is invisible to the main camera (its own layer), casts
//! and receives no shadows, and has no colliders.

use std::collections::HashMap;
use std::sync::{Mutex, mpsc};

use anyhow::{Context, Result};
use bevy::{
    asset::RenderAssetUsages,
    camera::{CameraProjection, ClearColorConfig, RenderTarget, visibility::RenderLayers},
    core_pipeline::tonemapping::Tonemapping,
    image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor},
    light::{NotShadowCaster, NotShadowReceiver},
    mesh::{Indices, PrimitiveTopology},
    prelude::*,
    render::render_resource::TextureFormat,
    window::PrimaryWindow,
};
use hlassets::decode::{
    level, material,
    math::{D3, gl},
    staticmesh,
};
use hlassets::provider::Provider;

use crate::ui_theme::TexData;

/// Render layer of the map scenes (nothing else uses it; clouds use 7).
pub const MAP_LAYER: usize = 23;
/// Beyond the papercraft terrain: a parchment tone like the map's own paper edge (HL's
/// `T_Map_OverlandPaper_D`), not the dark void ui-10 saw as a wedge at the top right.
pub const MAP_PAPER: Color = Color::srgb(0.62, 0.55, 0.42);
/// HL's paper transition (`MF_MapPaperTransition` / `MP_MapPaperTransition`), over the map
/// scene's own materials. See `mappaper.wgsl`.
pub type MapMaterial = bevy::pbr::ExtendedMaterial<StandardMaterial, PaperExt>;

const PAPER_SHADER: Handle<bevy::shader::Shader> = bevy::asset::uuid_handle!("6e2b1f0a-93c4-4d7e-8b15-2c7a9e4d0f61");
/// HL's transition noise (`VFX_T_Noise12_D`, sampled in the map plane).
const PAPER_NOISE: &str = "/Game/VFX/Textures/Noises/VFX_T_Noise12_D";
/// `MP_MapPaperTransition` defaults (UE cm → m where it is a distance).
const PAPER_MAX_RADIUS_M: f32 = 467.678;
const PAPER_HARDNESS: f32 = 0.713;
const PAPER_NOISE_TILING_M: f32 = 14.998;
const PAPER_NOISE_STRENGTH_M: f32 = -0.102;
const PAPER_EROSION_ALPHA: f32 = 0.5;
const PAPER_EROSION_SHARPEN: f32 = 1.0;
/// `MapTransition_ColorAdd` / `MapTransition_ColorMul` (`MF_MapPaperTransition`).
const PAPER_ADD: Vec4 = Vec4::new(0.144, 0.144, 0.144, 1.0);
const PAPER_MUL: Vec4 = Vec4::new(0.759, 0.553907, 0.330165, 1.0);

#[derive(Clone, Copy, Debug, Default, bevy::render::render_resource::ShaderType)]
pub struct PaperParams {
    pub origin: Vec4,
    pub p: Vec4,
    pub q: Vec4,
    pub color_add: Vec4,
    pub color_mul: Vec4,
}

impl PaperParams {
    /// Finished (the shader skips the transition).
    fn done() -> Self {
        Self { p: Vec4::new(PAPER_HARDNESS, 1.0, PAPER_EROSION_ALPHA, PAPER_NOISE_STRENGTH_M), q: Vec4::new(PAPER_NOISE_TILING_M, PAPER_EROSION_SHARPEN, 0.0, 0.0), color_add: PAPER_ADD, color_mul: PAPER_MUL, ..default() }
    }
}

#[derive(Asset, TypePath, bevy::render::render_resource::AsBindGroup, Debug, Clone)]
pub struct PaperExt {
    #[uniform(100)]
    pub params: PaperParams,
    #[texture(101)]
    #[sampler(102)]
    pub noise: Handle<Image>,
}

impl bevy::pbr::MaterialExtension for PaperExt {
    fn fragment_shader() -> bevy::shader::ShaderRef {
        bevy::shader::ShaderRef::Handle(PAPER_SHADER)
    }
}

/// HL's `C_PaperTransitionCurve_Overland` / `_Hogwarts` (cubic keys: time, value, tangent), the
/// transition alpha over seconds since the map opened.
fn paper_curve(scene: MapScene) -> &'static [(f32, f32, f32)] {
    match scene {
        MapScene::Overland => &[(-0.047619, 0.019048, 0.0), (1.0, 0.152381, 0.264944), (1.765728, 1.0, 2.3778677)],
        // Hogsmeade has no curve of its own in the kit; it shares the castle's.
        MapScene::Hogwarts | MapScene::Hogsmeade => &[(-0.2, 0.019048, 0.027443748), (1.0, 0.178571, 0.25188106), (2.227974, 1.0, 0.94788253)],
    }
}

/// UE `FRichCurve` cubic (Hermite) evaluation of [`paper_curve`] at `t`.
pub fn paper_alpha(scene: MapScene, t: f32) -> f32 {
    let k = paper_curve(scene);
    if t <= k[0].0 {
        return k[0].1;
    }
    for w in k.windows(2) {
        let ((t0, v0, m0), (t1, v1, m1)) = (w[0], w[1]);
        if t <= t1 {
            let dt = t1 - t0;
            let u = (t - t0) / dt;
            let (u2, u3) = (u * u, u * u * u);
            return (2.0 * u3 - 3.0 * u2 + 1.0) * v0 + (u3 - 2.0 * u2 + u) * dt * m0 + (-2.0 * u3 + 3.0 * u2) * v1 + (u3 - u2) * dt * m1;
        }
    }
    1.0
}

/// HUD minimap refresh rate. In minimap mode the map camera carries the main camera's own
/// projection and a target whose logical size is the window's: it is active during play, and the many systems that
/// pick "the (first active) `Camera3d`" then get the same transform, projection and viewport
/// whichever camera they find (world labels, decals, culling...).
pub const MINI_HZ: f32 = 10.0;
/// The minimap renders at 1/MINI_DIV of the window's pixels, without MSAA. Its target's scale
/// factor is divided too, so its logical viewport still equals the window's (other systems'
/// `world_to_viewport` from either camera agree).
const MINI_DIV: u32 = 3;
/// The minimap camera's pitch (degrees; near top-down, a little of the papercraft relief shows).
const MINI_PITCH: f32 = 72.0;

/// What the HUD minimap wants filmed (set every frame by `hlui::hud`; `None` = no minimap).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MiniView {
    pub scene: MapScene,
    /// Stage-local (x, z) under the player.
    pub focus: Vec2,
    /// The player's camera forward in the stage's ground plane (unit x, z): up on the minimap.
    pub fwd: Vec2,
    /// Half the minimap window's span, stage metres.
    pub half_span: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum MapScene {
    Overland,
    Hogwarts,
    Hogsmeade,
}

impl MapScene {
    pub fn umap(self) -> &'static str {
        match self {
            MapScene::Overland => "/Game/Levels/UI/Map/Levels/UI_MapOverland",
            MapScene::Hogwarts => "/Game/Levels/UI/Map/Levels/UI_MapHogwarts",
            MapScene::Hogsmeade => "/Game/Levels/UI/Map/Levels/UI_MapHogsmeade",
        }
    }
    /// HL's `MapCameraParameters` table for the scene.
    fn params_table(self) -> &'static str {
        match self {
            MapScene::Overland => "/Game/UI/Map/DT_MCP_OverlandMap",
            MapScene::Hogwarts => "/Game/UI/Map/DT_MCP_HogwartsBirdsEye",
            MapScene::Hogsmeade => "/Game/UI/Map/DT_MCP_HogsmeadeMap",
        }
    }
    pub fn from_world(w: &str) -> MapScene {
        match w {
            "Hogwarts" => MapScene::Hogwarts,
            "Hogsmeade" => MapScene::Hogsmeade,
            _ => MapScene::Overland,
        }
    }
}

/// HL's map camera parameters (`MapCameraParameters`): degrees and UE cm as HL stores them.
#[derive(Clone, Copy, Debug)]
pub struct CamParams {
    pub pitch_default: f32,
    pub pitch_limit: Vec2,
    pub pitch_by_radius: bool,
    pub yaw_default: f32,
    pub yaw_limit: Vec2,
    pub radius_default: f32,
    pub radius_limit: Vec2,
    pub drag_max_speed: f32,
    pub flick_decel: f32,
}

impl Default for CamParams {
    /// `DT_MCP_OverlandMap` as shipped (read live; this is only the fallback).
    fn default() -> Self {
        Self {
            pitch_default: 35.0,
            pitch_limit: Vec2::new(35.0, 89.8),
            pitch_by_radius: true,
            yaw_default: 90.0,
            yaw_limit: Vec2::new(10.0, 170.0),
            radius_default: 4000.0,
            radius_limit: Vec2::new(3000.0, 15000.0),
            drag_max_speed: 5.0,
            flick_decel: 4.0,
        }
    }
}

fn read_params(p: &Provider, table: &str) -> Result<CamParams> {
    use hlassets::props::Value;
    let h = p.header_by_path(table)?;
    let i = h.main_export().context("no main export")?;
    let o = hlassets::zen::Object::load(p, h, i)?;
    let mut c = CamParams::default();
    for prop in &o.props.0 {
        let f = match &prop.value {
            Value::Float(f) => Some(*f as f32),
            _ => None,
        };
        let v2 = match &prop.value {
            Value::Vector2D(v) => Some(Vec2::new(v[0] as f32, v[1] as f32)),
            _ => None,
        };
        let b = match &prop.value {
            Value::Bool(b) => Some(*b),
            _ => None,
        };
        match prop.name.as_str() {
            "PitchDefault" => c.pitch_default = f.unwrap_or(c.pitch_default),
            "PitchLimit" => c.pitch_limit = v2.unwrap_or(c.pitch_limit),
            "LimitPitchBasedOnRadius" => c.pitch_by_radius = b.unwrap_or(c.pitch_by_radius),
            "YawDefault" => c.yaw_default = f.unwrap_or(c.yaw_default),
            "YawLimit" => c.yaw_limit = v2.unwrap_or(c.yaw_limit),
            "RadiusDefault" => c.radius_default = f.unwrap_or(c.radius_default),
            "RadiusLimit" => c.radius_limit = v2.unwrap_or(c.radius_limit),
            "MoveMouseDragMaxSpeedFactor" => c.drag_max_speed = f.unwrap_or(c.drag_max_speed),
            "MoveDecelerationFactorMouseFlick" => c.flick_decel = f.unwrap_or(c.flick_decel),
            _ => {}
        }
    }
    Ok(c)
}

// ---------------------------------------------------------------------------
// CPU side (loader thread)
// ---------------------------------------------------------------------------

struct PartCpu {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    colors: Vec<[f32; 4]>,
    indices: Vec<u32>,
    slot: usize,
}

#[derive(Clone, Debug)]
struct MatCpu {
    tex: Option<String>,
    alpha: AlphaMode,
    color: [f32; 4],
    /// `color` is the material's own colour parameter (an untextured material draws in it,
    /// e.g. HL's purple 3D player arrow `MI_Map3DArrow`).
    has_color: bool,
    name: String,
}

struct InstCpu {
    mesh: usize,
    /// Material index per mesh slot.
    mats: Vec<Option<usize>>,
    xf: Transform,
}

/// Terrain height (stage-local Bevy metres) on a grid over the scene, for placing icons on the map.
#[derive(Clone, Default)]
pub struct HeightGrid {
    min: Vec2,
    cell: Vec2,
    n: usize,
    h: Vec<f32>,
}

impl HeightGrid {
    fn new(min: Vec2, max: Vec2, n: usize) -> Self {
        Self { min, cell: (max - min).max(Vec2::splat(1e-3)) / n as f32, n, h: vec![f32::NEG_INFINITY; n * n] }
    }
    fn tri(&mut self, a: Vec3, b: Vec3, c: Vec3) {
        let lo = a.xz().min(b.xz()).min(c.xz());
        let hi = a.xz().max(b.xz()).max(c.xz());
        let to = |v: Vec2| ((v - self.min) / self.cell).floor().as_ivec2();
        let (l, h) = (to(lo).max(IVec2::ZERO), to(hi).min(IVec2::splat(self.n as i32 - 1)));
        let d = (b.z - c.z) * (a.x - c.x) + (c.x - b.x) * (a.z - c.z);
        if d.abs() < 1e-9 {
            return;
        }
        for j in l.y..=h.y {
            for i in l.x..=h.x {
                let p = self.min + (Vec2::new(i as f32, j as f32) + 0.5) * self.cell;
                let w0 = ((b.z - c.z) * (p.x - c.x) + (c.x - b.x) * (p.y - c.z)) / d;
                let w1 = ((c.z - a.z) * (p.x - c.x) + (a.x - c.x) * (p.y - c.z)) / d;
                let w2 = 1.0 - w0 - w1;
                if w0 < -0.01 || w1 < -0.01 || w2 < -0.01 {
                    continue;
                }
                let y = w0 * a.y + w1 * b.y + w2 * c.y;
                let k = j as usize * self.n + i as usize;
                if y > self.h[k] {
                    self.h[k] = y;
                }
            }
        }
    }
    /// Fills empty cells from their neighbours (a few passes), then the rest with the mean.
    fn fill(&mut self) {
        for _ in 0..8 {
            let old = self.h.clone();
            for j in 0..self.n {
                for i in 0..self.n {
                    if old[j * self.n + i].is_finite() {
                        continue;
                    }
                    let mut s = 0.0;
                    let mut c = 0;
                    for (di, dj) in [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)] {
                        let (x, y) = (i as i32 + di, j as i32 + dj);
                        if x >= 0 && y >= 0 && (x as usize) < self.n && (y as usize) < self.n && old[y as usize * self.n + x as usize].is_finite() {
                            s += old[y as usize * self.n + x as usize];
                            c += 1;
                        }
                    }
                    if c > 0 {
                        self.h[j * self.n + i] = s / c as f32;
                    }
                }
            }
        }
        let fin: Vec<f32> = self.h.iter().copied().filter(|v| v.is_finite()).collect();
        let mean = if fin.is_empty() { 0.0 } else { fin.iter().sum::<f32>() / fin.len() as f32 };
        for v in &mut self.h {
            if !v.is_finite() {
                *v = mean;
            }
        }
    }
    /// Height at stage-local (x, z), bilinear.
    pub fn sample(&self, xz: Vec2) -> f32 {
        if self.n == 0 {
            return 0.0;
        }
        let g = ((xz - self.min) / self.cell - 0.5).clamp(Vec2::ZERO, Vec2::splat(self.n as f32 - 1.001));
        let (i, j) = (g.x as usize, g.y as usize);
        let (fx, fy) = (g.x - i as f32, g.y - j as f32);
        let at = |i: usize, j: usize| self.h[j.min(self.n - 1) * self.n + i.min(self.n - 1)];
        let a = at(i, j) * (1.0 - fx) + at(i + 1, j) * fx;
        let b = at(i, j + 1) * (1.0 - fx) + at(i + 1, j + 1) * fx;
        a * (1.0 - fy) + b * fy
    }
}

struct SceneCpu {
    scene: MapScene,
    parts: Vec<Vec<PartCpu>>,
    #[allow(dead_code)]
    mesh_names: Vec<String>,
    mats: Vec<MatCpu>,
    textures: Vec<(String, TexData)>,
    /// Instances drawn as their own entities (all of them with `OPENHL_MAP_MERGE=0`; else only
    /// those with an alpha-blended slot, which need per-object sorting).
    insts: Vec<InstCpu>,
    /// The rest, baked into stage-space meshes per (material, [`MERGE_CELL_M`] cell).
    merged: Vec<MergedCpu>,
    bounds: (Vec3, Vec3),
    heights: HeightGrid,
    params: CamParams,
    /// HL's 3D player arrow (`SM_Map_PlayerDirectionArrow`) as placed in the scene: drawn at the
    /// player, not where the designer left it.
    arrow: Option<InstCpu>,
    report: String,
}

/// One baked map mesh: every opaque / masked instance part of one material in one cell, in the
/// stage's own space (identity transform under the stage root). No normals (unlit map).
struct MergedCpu {
    mat: Option<usize>,
    part: PartCpu,
}

/// Duplicated vertices the merge may add (36 B each on the GPU: ~36 MiB; Overland then draws
/// ~2.8k entities instead of 5.2k). `OPENHL_MAP_MERGE_VERTS=<n>` overrides it (3000000 merges
/// everything: 112 entities, ~2.5M vertices, ~90 MiB).
const MERGE_VERTEX_BUDGET: usize = 1 << 20;

/// Cell size (stage metres) the map scene's static instances are merged by. The Overland scene
/// spans ~280 × 350 m: ~100 cells, so the minimap's view still frustum-culls most of them.
const MERGE_CELL_M: f32 = 40.0;

/// `OPENHL_MAP_MERGE=0`: one entity per map instance part (the old 5,192-entity Overland stage).
///
/// Why merged: the HUD minimap films the scene at [`MINI_HZ`], its camera off in between. A view
/// that comes back after frames unextracted has its bins wiped and every entity re-queued
/// (`bevy_pbr` OpenHL patch `OpenhlViewPresence`), and the stage is re-posed (every child's
/// transform propagated and re-extracted) each time. Per instance that was ~5k entities ten
/// times a second (~6,300 wipes in a 6-minute flight, plus the ~5k extra entities every other
/// view's visibility pass walks each frame); merged it is ~100.
fn map_merge() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_MAP_MERGE").map_or(true, |v| v != "0"))
}

/// Bakes `insts` into per (material, cell) meshes; returns the instances left to draw on their
/// own (any slot alpha-blended).
fn merge_instances(parts: &[Vec<PartCpu>], mats: &[MatCpu], insts: Vec<InstCpu>, budget: usize) -> (Vec<InstCpu>, Vec<MergedCpu>) {
    // Which meshes bake: a mesh placed once costs nothing extra (its own GPU mesh is then never
    // uploaded); repeated meshes cost their vertices once per placement, so the cheapest go first
    // until `budget` duplicated vertices (Overland: ~2.5M vertices if everything merged).
    let verts = |m: usize| parts[m].iter().map(|p| p.positions.len()).sum::<usize>();
    let mut uses = vec![0usize; parts.len()];
    for i in &insts {
        uses[i.mesh] += 1;
    }
    let mut bake = vec![false; parts.len()];
    let mut order: Vec<usize> = (0..parts.len()).filter(|m| uses[*m] > 0).collect();
    order.sort_by_key(|m| (uses[*m] > 1, verts(*m)));
    let mut spent = 0usize;
    for m in order {
        let cost = if uses[m] > 1 { verts(m) * uses[m] } else { 0 };
        if spent + cost <= budget {
            spent += cost;
            bake[m] = true;
        }
    }
    let mut keep = vec![];
    let mut buckets: HashMap<(Option<usize>, i32, i32), PartCpu> = HashMap::new();
    for inst in insts {
        let blended = parts[inst.mesh].iter().any(|p| inst.mats.get(p.slot).copied().flatten().is_some_and(|i| matches!(mats[i].alpha, AlphaMode::Blend | AlphaMode::Premultiplied | AlphaMode::Add | AlphaMode::Multiply)));
        if blended || !bake[inst.mesh] {
            keep.push(inst);
            continue;
        }
        let m = inst.xf.to_matrix();
        let mirrored = Mat3::from_mat4(m).determinant() < 0.0;
        let cell = (inst.xf.translation.xz() / MERGE_CELL_M).floor().as_ivec2();
        for p in &parts[inst.mesh] {
            let mat = inst.mats.get(p.slot).copied().flatten();
            let b = buckets.entry((mat, cell.x, cell.y)).or_insert_with(|| PartCpu { positions: vec![], normals: vec![], uvs: vec![], colors: vec![], indices: vec![], slot: 0 });
            let base = b.positions.len() as u32;
            b.positions.extend(p.positions.iter().map(|v| m.transform_point3(Vec3::from_array(*v)).to_array()));
            b.uvs.extend_from_slice(&p.uvs);
            b.colors.extend_from_slice(&p.colors);
            for t in p.indices.chunks_exact(3) {
                if mirrored {
                    b.indices.extend_from_slice(&[base + t[0], base + t[2], base + t[1]]);
                } else {
                    b.indices.extend_from_slice(&[base + t[0], base + t[1], base + t[2]]);
                }
            }
        }
    }
    let mut merged: Vec<MergedCpu> = buckets.into_iter().filter(|(_, p)| !p.indices.is_empty()).map(|((mat, _, _), part)| MergedCpu { mat, part }).collect();
    // Stable spawn order (HashMap order is random): by material then first vertex.
    merged.sort_by(|a, b| a.mat.cmp(&b.mat).then(a.part.positions[0][0].total_cmp(&b.part.positions[0][0])));
    (keep, merged)
}

/// Picks a material's painted base colour texture: a parameter named like a base / diffuse colour
/// whose texture is a `_D`, else any `_D`, else the first texture.
fn base_texture(m: &material::Material) -> Option<String> {
    let tex: Vec<(&str, &str)> = m.textures.iter().filter_map(|(n, t, _)| Some((n.as_str(), t.as_deref()?))).collect();
    let is_d = |t: &str| {
        let s = t.rsplit('/').next().unwrap_or(t).to_ascii_uppercase();
        s.ends_with("_D") || s.contains("_D_") || s.ends_with("_BC") || s.ends_with("_A_D")
    };
    let named = |n: &str| {
        let n = n.to_ascii_lowercase();
        ["diffuse", "basecolor", "base color", "albedo", "color", "paint", "watercolor", "tex"].iter().any(|k| n.contains(k)) && !n.contains("normal") && !n.contains("mask")
    };
    // HL's papercraft terrain materials also carry a "Detail Diffuse" (the watercolour paper
    // grain): never the base colour while a main diffuse exists.
    let main = |n: &str| !n.to_ascii_lowercase().contains("detail");
    tex.iter()
        .find(|(n, t)| main(n) && named(n) && is_d(t))
        .or_else(|| tex.iter().find(|(n, t)| main(n) && is_d(t)))
        .or_else(|| tex.iter().find(|(n, t)| named(n) && is_d(t)))
        .or_else(|| tex.iter().find(|(_, t)| is_d(t)))
        .or_else(|| tex.iter().find(|(n, _)| named(n)))
        .or_else(|| tex.first())
        .map(|(_, t)| (*t).to_owned())
}

fn decode_material(p: &Provider, r: hlassets::zen::ObjRef) -> MatCpu {
    let name = p.obj_package_path(r).unwrap_or_default();
    let Ok(m) = material::decode(p, r) else {
        return MatCpu { tex: None, alpha: AlphaMode::Opaque, color: [0.8, 0.75, 0.62, 1.0], has_color: false, name };
    };
    let render = |k: &str| m.chain.iter().rev().flat_map(|c| c.render.iter().chain(c.overrides.iter())).filter(|(kk, _)| kk == k).map(|(_, v)| v.clone()).last();
    let blend = render("BlendMode").unwrap_or_default();
    let clip = render("OpacityMaskClipValue").and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.3333);
    let alpha = if blend.contains("Masked") {
        AlphaMode::Mask(clip)
    } else if blend.contains("Translucent") || blend.contains("Additive") {
        AlphaMode::Blend
    } else {
        AlphaMode::Opaque
    };
    let found = m
        .vectors
        .iter()
        .find(|(n, _, _)| {
            let n = n.to_ascii_lowercase();
            (n.contains("tint") || n == "color" || n.contains("base color")) && !n.contains("emiss")
        })
        .map(|(_, c, _)| *c);
    MatCpu { tex: base_texture(&m), alpha, color: found.unwrap_or([1.0; 4]), has_color: found.is_some(), name }
}

/// Scene meshes that are not part of the drawn map: volumetric fog cubes, the additive region-edge
/// glow shells (HL lights a region's outline on hover), path end markers / focus placeholders, and
/// the castle's interior floor slices (HL shows those only when a floor is picked).
fn skip_mesh(mesh: &str) -> bool {
    let s = mesh.to_ascii_lowercase();
    ["sm_volume_cube", "/vfx/", "sm_map_endpoint", "sm_map_focuslocation", "sm_map_sanctum", "_int", "sm_map_ingamearrow", "sm_map_playerdirectionarrow", "sm_map_overlandallregions"].iter().any(|k| s.contains(k))
}

/// HL's 3D player arrow mesh (spawned natively by HL's map; decoded by path here).
const ARROW_MESH: &str = "/Game/Levels/UI/Map/Meshes/SM_Map_PlayerDirectionArrow";
/// The by-path arrow's scale (see where it is decoded).
const ARROW_SCALE: f32 = 0.08;

/// HL's 3D player arrow on the papercraft map.
fn is_player_arrow(mesh: &str) -> bool {
    mesh.to_ascii_lowercase().contains("sm_map_playerdirectionarrow")
}

/// Meshes that make up the ground (used for the icon height grid).
fn is_terrain(mesh: &str) -> bool {
    let s = mesh.rsplit('/').next().unwrap_or(mesh).to_ascii_lowercase();
    s.starts_with("sm_map_overland_") || s.contains("terrain") || s.contains("layouttile") || s == "sm_map_hogwarts"
}

/// One decoded static mesh LOD as our parts (UE → Bevy, winding flipped, baked soft relief).
fn mesh_parts(lod: &staticmesh::MeshLod, light: Vec3) -> Vec<PartCpu> {
    let mut ps = vec![];
    for s in &lod.sections {
        if s.num_triangles == 0 {
            continue;
        }
        let (lo, hi) = (s.min_vertex as usize, (s.max_vertex as usize).min(lod.positions.len().saturating_sub(1)));
        let n = hi + 1 - lo;
        let mut positions = Vec::with_capacity(n);
        let mut normals = Vec::with_capacity(n);
        let mut colors = Vec::with_capacity(n);
        let mut uvs = Vec::with_capacity(n);
        for v in lo..=hi {
            let q = lod.positions[v];
            let pos = gl::pos(D3::new(q[0] as f64, q[1] as f64, q[2] as f64));
            positions.push([pos.x as f32, pos.y as f32, pos.z as f32]);
            let nz = lod.tangent_z.get(v).copied().unwrap_or([0.0, 0.0, 1.0, 1.0]);
            let nb = Vec3::new(nz[0], nz[2], nz[1]).normalize_or(Vec3::Y);
            normals.push(nb.to_array());
            // Soft key light from above (rotation about the vertical keeps it valid).
            let s = 0.78 + 0.27 * nb.dot(light).max(0.0);
            colors.push([s, s, s, 1.0]);
            uvs.push(lod.uvs.first().and_then(|u| u.get(v)).copied().unwrap_or([0.0, 0.0]));
        }
        let first = s.first_index as usize;
        let tris = &lod.indices[first..(first + s.num_triangles as usize * 3).min(lod.indices.len())];
        let mut indices = Vec::with_capacity(tris.len());
        // UE → Bevy is a reflection (y ↔ z): flip the winding.
        for t in tris.chunks_exact(3) {
            indices.extend_from_slice(&[t[0] - lo as u32, t[2] - lo as u32, t[1] - lo as u32]);
        }
        ps.push(PartCpu { positions, normals, uvs, colors, indices, slot: s.material_index.max(0) as usize });
    }
    ps
}

fn load_scene(p: &Provider, scene: MapScene) -> Result<SceneCpu> {
    let t0 = std::time::Instant::now();
    let umap = scene.umap().to_owned();
    let opts = level::Options { world_mode: true, radius_cm: None, origin: D3::ZERO, no_placement: false };
    let g = level::gather_tier(p, std::slice::from_ref(&umap), opts, Default::default())?;
    let params = read_params(p, scene.params_table()).unwrap_or_else(|e| {
        warn!("map3d: {}: {e:#} (using defaults)", scene.params_table());
        CamParams::default()
    });
    let mut mesh_index: HashMap<String, usize> = HashMap::new();
    let mut mesh_names = vec![];
    let mut parts: Vec<Vec<PartCpu>> = vec![];
    let mut mat_index: HashMap<String, usize> = HashMap::new();
    let mut mats: Vec<MatCpu> = vec![];
    let mut insts = vec![];
    let mut failures = vec![];
    let mut arrow: Option<InstCpu> = None;
    let light = Vec3::new(-0.35, 1.0, -0.25).normalize();
    for inst in &g.instances {
        let is_arrow = is_player_arrow(&inst.mesh);
        if inst.world.is_empty() || inst.collision_only || inst.mesh.contains('#') || (skip_mesh(&inst.mesh) && !is_arrow) {
            continue;
        }
        let mi = match mesh_index.get(&inst.mesh) {
            Some(i) => *i,
            None => {
                let decoded = match staticmesh::decode(p, &inst.mesh) {
                    Ok(m) => m,
                    Err(e) => {
                        failures.push(format!("{}: {e:#}", inst.mesh));
                        mesh_index.insert(inst.mesh.clone(), usize::MAX);
                        continue;
                    }
                };
                let Some(lod) = decoded.lods.first() else {
                    mesh_index.insert(inst.mesh.clone(), usize::MAX);
                    continue;
                };
                let ps = mesh_parts(lod, light);
                let i = parts.len();
                parts.push(ps);
                mesh_names.push(inst.mesh.clone());
                mesh_index.insert(inst.mesh.clone(), i);
                i
            }
        };
        if mi == usize::MAX {
            continue;
        }
        let slots = g.meshes.get(&inst.mesh).map(|m| m.slot_refs.clone()).unwrap_or_default();
        let n_slots = slots.len().max(inst.overrides.len());
        let mut inst_mats = Vec::with_capacity(n_slots);
        for k in 0..n_slots {
            let r = inst.overrides.get(k).copied().flatten().or_else(|| slots.get(k).copied());
            let Some(r) = r else {
                inst_mats.push(None);
                continue;
            };
            let key = p.obj_package_path(r).unwrap_or_else(|| format!("{r:?}"));
            let idx = match mat_index.get(&key) {
                Some(i) => *i,
                None => {
                    let m = decode_material(p, r);
                    mats.push(m);
                    mat_index.insert(key, mats.len() - 1);
                    mats.len() - 1
                }
            };
            inst_mats.push(Some(idx));
        }
        // Editor / helper geometry (engine materials such as `WorldGridMaterial`, e.g. the flat
        // all-regions plane that poked through the lake as a cream wedge): never drawn by HL's map.
        if !is_arrow && !inst_mats.is_empty() && inst_mats.iter().all(|m| m.is_none_or(|i| mats[i].name.starts_with("/Engine/"))) {
            debug!("map3d: skipping helper mesh {}", inst.mesh);
            continue;
        }
        for x in &inst.world {
            let t = gl::pos(x.t);
            let r = gl::rot(x.r);
            let xf = Transform { translation: Vec3::new(t.x as f32, t.y as f32, t.z as f32), rotation: Quat::from_xyzw(r.x as f32, r.y as f32, r.z as f32, r.w as f32).normalize(), scale: Vec3::new(x.s.x as f32, x.s.z as f32, x.s.y as f32) };
            let ic = InstCpu { mesh: mi, mats: inst_mats.clone(), xf };
            if is_arrow {
                arrow.get_or_insert(ic);
            } else {
                insts.push(ic);
            }
        }
    }
    // HL places the player arrow natively (the scenes don't hold one): decode it by path, with
    // the mesh's own materials.
    if arrow.is_none() {
        match staticmesh::decode(p, ARROW_MESH) {
            Ok(m) => {
                if let Some(lod) = m.lods.first() {
                    let mi = parts.len();
                    parts.push(mesh_parts(lod, light));
                    mesh_names.push(ARROW_MESH.to_owned());
                    let mut am = vec![];
                    for slot in &m.materials {
                        let r = slot.material_path.as_deref().and_then(|mp| {
                            let h = p.header_by_path(mp).ok()?;
                            Some(hlassets::zen::ObjRef::Export { pkg: h.id, index: h.main_export()? as u32 })
                        });
                        am.push(r.map(|r| {
                            let key = p.obj_package_path(r).unwrap_or_else(|| format!("{r:?}"));
                            *mat_index.entry(key).or_insert_with(|| {
                                mats.push(decode_material(p, r));
                                mats.len() - 1
                            })
                        }));
                    }
                    // HL spawns it natively at a scale we can't read; the mesh is ~30 m long in
                    // map units, against a 40 m default camera radius. ARROW_SCALE makes it a
                    // ~2.5 m marker (a few % of the view), HL's on-screen size.
                    arrow = Some(InstCpu { mesh: mi, mats: am, xf: Transform::from_scale(Vec3::splat(ARROW_SCALE)) });
                }
            }
            Err(e) => failures.push(format!("{ARROW_MESH}: {e:#}")),
        }
    }
    // Bounds and the terrain height grid.
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    let mut terrain_tris: Vec<[Vec3; 3]> = vec![];
    for inst in &insts {
        let m = inst.xf.to_matrix();
        let terrain = is_terrain(&mesh_names[inst.mesh]);
        for part in &parts[inst.mesh] {
            for v in &part.positions {
                let w = m.transform_point3(Vec3::from_array(*v));
                lo = lo.min(w);
                hi = hi.max(w);
            }
            if terrain {
                for t in part.indices.chunks_exact(3) {
                    let at = |i: u32| m.transform_point3(Vec3::from_array(part.positions[i as usize]));
                    terrain_tris.push([at(t[0]), at(t[1]), at(t[2])]);
                }
            }
        }
    }
    if insts.is_empty() {
        anyhow::bail!("{umap}: no drawable instances");
    }
    let (tlo, thi) = terrain_tris.iter().flatten().fold((Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)), |(a, b), v| (a.min(v.xz()), b.max(v.xz())));
    let mut heights = if terrain_tris.is_empty() { HeightGrid::new(lo.xz(), hi.xz(), 256) } else { HeightGrid::new(tlo, thi, 512) };
    // The pannable area is the ground (stray placements far outside it exist in the scenes).
    if !terrain_tris.is_empty() {
        lo = Vec3::new(tlo.x, lo.y, tlo.y);
        hi = Vec3::new(thi.x, hi.y, thi.y);
    }
    for t in &terrain_tris {
        heights.tri(t[0], t[1], t[2]);
    }
    heights.fill();
    // Textures: the painted terrain sections keep their 4K; everything else 2K. Plus HL's paper
    // transition noise.
    let mut textures = vec![];
    match crate::ui_theme::load_tex(p, PAPER_NOISE, 512) {
        Ok(d) => textures.push((PAPER_NOISE.to_owned(), d)),
        Err(e) => failures.push(format!("{PAPER_NOISE}: {e:#}")),
    }
    let mut seen = std::collections::HashSet::new();
    for m in &mats {
        let Some(t) = &m.tex else { continue };
        if !seen.insert(t.clone()) {
            continue;
        }
        let max = if t.contains("/Sections/") || t.contains("Terrain") || t.contains("Paper") { 4096 } else { 2048 };
        match crate::ui_theme::load_tex(p, t, max) {
            Ok(d) => textures.push((t.clone(), d)),
            Err(e) => failures.push(format!("{t}: {e:#}")),
        }
    }
    let n_insts = insts.len();
    let (insts, merged) = if map_merge() { merge_instances(&parts, &mats, insts, std::env::var("OPENHL_MAP_MERGE_VERTS").ok().and_then(|v| v.parse().ok()).unwrap_or(MERGE_VERTEX_BUDGET)) } else { (insts, vec![]) };
    let merged_verts: usize = merged.iter().map(|m| m.part.positions.len()).sum();
    let report = format!(
        "{umap}: {} meshes, {} instances ({} entities: {} merged meshes, {} merged vertices, {} unmerged instances), {} materials, {} textures, bounds {:?}..{:?} m, terrain tris {}, arrow {}, {:.0} ms{}",
        parts.len(),
        n_insts,
        merged.len() + insts.iter().map(|i| parts[i.mesh].len()).sum::<usize>(),
        merged.len(),
        merged_verts,
        insts.len(),
        mats.len(),
        textures.len(),
        lo.to_array().map(|v| v.round()),
        hi.to_array().map(|v| v.round()),
        terrain_tris.len(),
        arrow.is_some(),
        t0.elapsed().as_secs_f32() * 1000.0,
        if failures.is_empty() { String::new() } else { format!(", {} failures (first: {})", failures.len(), failures[0]) }
    );
    Ok(SceneCpu { scene, parts, mesh_names, mats, textures, insts, merged, bounds: (lo, hi), heights, params, arrow, report })
}

// ---------------------------------------------------------------------------
// Main thread
// ---------------------------------------------------------------------------

struct SceneGpu {
    /// Per mesh, per section: (mesh handle, slot).
    parts: Vec<Vec<(Handle<Mesh>, usize)>>,
    mats: Vec<Handle<MapMaterial>>,
    fallback: Handle<MapMaterial>,
    insts: Vec<InstCpu>,
    /// Baked (material, cell) meshes ([`MergedCpu`]).
    merged: Vec<(Handle<Mesh>, Option<usize>)>,
    pub bounds: (Vec3, Vec3),
    pub heights: HeightGrid,
    pub params: CamParams,
    arrow: Option<InstCpu>,
}

/// The virtual map camera, in the scene's own space (Bevy metres; yaw 0 = north up).
#[derive(Clone, Copy, Debug)]
pub struct MapView {
    /// Point on the map the camera orbits (stage-local x, z).
    pub focus: Vec2,
    /// Camera distance (UE cm, as HL's `Radius*`).
    pub radius: f32,
    pub target_radius: f32,
    /// HL yaw (degrees; HL's default 90 = our north-up).
    pub yaw: f32,
    /// Pan velocity after a flick (stage m/s).
    pub vel: Vec2,
}

impl Default for MapView {
    fn default() -> Self {
        Self { focus: Vec2::ZERO, radius: 4000.0, target_radius: 4000.0, yaw: 90.0, vel: Vec2::ZERO }
    }
}

#[derive(Resource, Default)]
pub struct Map3d {
    scenes: HashMap<MapScene, SceneGpu>,
    loading: Option<MapScene>,
    failed: HashMap<MapScene, String>,
    rx: Option<Mutex<mpsc::Receiver<Result<SceneCpu>>>>,
    /// Decoded scene waiting for its textures to be handed to the renderer.
    staging: Option<(SceneCpu, Vec<Option<Handle<Image>>>, usize)>,
    /// What should be on screen (`None` = the map is closed).
    pub want: Option<MapScene>,
    shown: Option<(MapScene, Entity)>,
    cam: Option<Entity>,
    pub target: Option<Handle<Image>>,
    target_size: UVec2,
    pub view: MapView,
    /// The scene the view was initialised for.
    view_for: Option<MapScene>,
    /// The HUD minimap's request (see [`MiniView`]) and its render target.
    pub mini: Option<MiniView>,
    pub mini_target: Option<Handle<Image>>,
    mini_size: UVec2,
    /// Seconds until the minimap view renders again.
    mini_wait: f32,
    /// The main camera's vertical FOV (radians) and the target's aspect (w / h), for the
    /// minimap framing and sampling.
    pub mini_fov: f32,
    pub mini_aspect: f32,
    /// The map camera renders this frame (the stage is only re-posed then).
    pub rendering: bool,
    /// The image the map camera currently renders into.
    cam_target: Option<Handle<Image>>,
    /// Seconds since the full map opened on the shown scene (HL's paper transition); `None`
    /// once it has finished.
    paper_t: Option<f32>,
    /// The scene the full map showed last frame.
    was_full: Option<MapScene>,
    /// uipreview: hold the paper transition at this alpha (frame-rate independent shots).
    pub paper_hold: Option<f32>,
    /// Where HL's 3D player arrow stands: stage-local (x, z) and the player's facing in the
    /// stage's ground plane (unit x, z). `None` hides it (the map screen sets this every frame).
    pub arrow: Option<(Vec2, Vec2)>,
    arrow_ent: Option<Entity>,
}

#[derive(Component)]
pub struct MapCam;

#[derive(Component)]
struct MapStage;

#[derive(Component)]
struct MapArrow {
    /// The arrow's placed rotation with its yaw removed, and its placed scale.
    tilt: Quat,
    scale: Vec3,
}

impl Map3d {
    /// Starts loading a scene in the background (no-op if loaded / loading / failed).
    pub fn request(&mut self, scene: MapScene) {
        if self.scenes.contains_key(&scene) || self.failed.contains_key(&scene) || self.loading.is_some() || self.staging.as_ref().is_some_and(|s| s.0.scene == scene) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.rx = Some(Mutex::new(rx));
        self.loading = Some(scene);
        let spawned = std::thread::Builder::new().name("openhl-map3d".into()).spawn(move || {
            let r = crate::world::direct::shared_provider().and_then(|p| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| load_scene(&p, scene))).unwrap_or_else(|_| Err(anyhow::anyhow!("map scene loader panicked")))
            });
            let _ = tx.send(r);
        });
        if spawned.is_err() {
            self.loading = None;
            self.failed.insert(scene, "could not start the loader thread".into());
        }
    }
    pub fn ready(&self, scene: MapScene) -> bool {
        self.scenes.contains_key(&scene)
    }
    pub fn failed(&self, scene: MapScene) -> Option<&str> {
        self.failed.get(&scene).map(String::as_str)
    }
    pub fn params(&self, scene: MapScene) -> CamParams {
        self.scenes.get(&scene).map(|s| s.params).unwrap_or_default()
    }
    pub fn bounds(&self, scene: MapScene) -> Option<(Vec3, Vec3)> {
        self.scenes.get(&scene).map(|s| s.bounds)
    }
    /// Map height at a stage-local (x, z).
    pub fn height(&self, scene: MapScene, xz: Vec2) -> f32 {
        self.scenes.get(&scene).map_or(0.0, |s| s.heights.sample(xz))
    }
    /// Puts the view at HL's defaults for `scene`, centred on `focus` (stage-local x, z).
    pub fn reset_view(&mut self, scene: MapScene, focus: Vec2) {
        let p = self.params(scene);
        self.view = MapView { focus, radius: p.radius_default, target_radius: p.radius_default, yaw: p.yaw_default, vel: Vec2::ZERO };
        self.view_for = Some(scene);
    }
    pub fn view_scene(&self) -> Option<MapScene> {
        self.view_for
    }
    /// The shown scene has HL's 3D player arrow (the screen then hides its 2D blip).
    pub fn has_arrow(&self, scene: MapScene) -> bool {
        self.scenes.get(&scene).is_some_and(|s| s.arrow.is_some())
    }

    /// HL's pitch for a radius: limits[0] at the closest radius, rising toward limits[1] (top-down)
    /// as the camera pulls out (`LimitPitchBasedOnRadius`). Capped short of straight down so the
    /// papercraft keeps its relief.
    pub fn pitch(&self, scene: MapScene) -> f32 {
        let p = self.params(scene);
        if !p.pitch_by_radius {
            return p.pitch_default;
        }
        let t = ((self.view.radius - p.radius_limit.x) / (p.radius_limit.y - p.radius_limit.x).max(1.0)).clamp(0.0, 1.0);
        p.pitch_limit.x + (p.pitch_limit.y.min(72.0) - p.pitch_limit.x) * t.powf(0.8)
    }

    /// The scene on the map camera this frame (the full map first, else the minimap's).
    fn active_scene(&self) -> Option<MapScene> {
        self.want.or(self.mini.map(|m| m.scene)).filter(|s| self.scenes.contains_key(s))
    }
    /// The pose the map camera films from this frame (full map view, else the minimap's).
    fn active_cam(&self, scene: MapScene) -> Transform {
        match self.mini {
            Some(m) if self.want.is_none() => Self::mini_cam(&m, self.height(scene, m.focus), self.mini_fov),
            _ => self.virtual_cam(scene),
        }
    }
    /// The minimap's camera: above the player at [`MINI_PITCH`], forward up, framing
    /// `half_span` above and below the focus with the main camera's vertical FOV `fov`.
    fn mini_cam(m: &MiniView, ground: f32, fov: f32) -> Transform {
        let focus = Vec3::new(m.focus.x, ground, m.focus.y);
        let fwd = Vec3::new(m.fwd.x, 0.0, m.fwd.y).normalize_or(Vec3::NEG_Z);
        let p = MINI_PITCH.to_radians();
        let d = m.half_span.max(0.1) / (fov.clamp(0.2, 2.8) * 0.5).tan();
        let eye = focus - fwd * p.cos() * d + Vec3::Y * p.sin() * d;
        Transform::from_translation(eye).looking_at(focus, fwd)
    }

    /// The virtual map camera's pose in the scene's space.
    pub fn virtual_cam(&self, scene: MapScene) -> Transform {
        let pitch = self.pitch(scene).to_radians();
        let r = self.view.radius * 0.01;
        let yaw = (self.view.yaw - 90.0).to_radians();
        let ground = self.height(scene, self.view.focus);
        let focus = Vec3::new(self.view.focus.x, ground, self.view.focus.y);
        let arm = Quat::from_rotation_y(-yaw) * Vec3::new(0.0, pitch.sin(), pitch.cos()) * r;
        Transform::from_translation(focus + arm).looking_at(focus, Vec3::Y)
    }

    /// HL's map camera field of view: UE's default 90° horizontal.
    pub fn projection(aspect: f32) -> PerspectiveProjection {
        let fov = 2.0 * (1.0f32 / aspect.max(0.1)).atan();
        PerspectiveProjection { fov, aspect_ratio: aspect, near: 0.5, far: 20_000.0, ..default() }
    }

    /// Stage-local point → window logical px (`None` behind the camera / off the view).
    pub fn project(&self, scene: MapScene, p: Vec3, window: Vec2) -> Option<Vec2> {
        let view = self.virtual_cam(scene).to_matrix().inverse();
        let proj = Self::projection(window.x / window.y.max(1.0));
        let clip = proj.get_clip_from_view() * view * p.extend(1.0);
        if clip.w <= 1e-4 {
            return None;
        }
        let ndc = clip.xyz() / clip.w;
        Some(Vec2::new((ndc.x + 1.0) * 0.5 * window.x, (1.0 - ndc.y) * 0.5 * window.y))
    }

    /// Window logical px → the stage-local ground point under it (ray onto the focus height).
    pub fn unproject(&self, scene: MapScene, px: Vec2, window: Vec2) -> Option<Vec3> {
        let cam = self.virtual_cam(scene);
        let proj = Self::projection(window.x / window.y.max(1.0));
        let ndc = Vec2::new(px.x / window.x * 2.0 - 1.0, 1.0 - px.y / window.y * 2.0);
        let inv = (proj.get_clip_from_view()).inverse();
        let far = inv * Vec4::new(ndc.x, ndc.y, 0.1, 1.0);
        let dir_view = (far.xyz() / far.w).normalize();
        let dir = cam.rotation * dir_view;
        let ground = self.height(scene, self.view.focus);
        if dir.y.abs() < 1e-5 {
            return None;
        }
        let t = (ground - cam.translation.y) / dir.y;
        (t > 0.0).then(|| cam.translation + dir * t)
    }
}

pub fn register(app: &mut App) {
    // The paper-transition material needs the renderer (absent in headless tests).
    if let Some(mut shaders) = app.world_mut().get_resource_mut::<Assets<bevy::shader::Shader>>() {
        if let Err(e) = shaders.insert(&PAPER_SHADER, bevy::shader::Shader::from_wgsl(include_str!("mappaper.wgsl"), "openhl/hlui/mappaper.wgsl")) {
            error!("map3d: could not register the paper transition shader: {e}");
        }
        app.add_plugins(bevy::pbr::MaterialPlugin::<MapMaterial>::default());
    }
    app.init_resource::<Map3d>().add_systems(Update, (poll, show)).add_systems(PostUpdate, (place_stage, paper).chain().before(bevy::transform::TransformSystems::Propagate)).add_systems(
        PostUpdate,
        drop_map_cascades.after(bevy::light::SimulationLightSystems::UpdateDirectionalLightCascades).before(bevy::light::SimulationLightSystems::UpdateLightFrusta),
    );
}

/// `OPENHL_MAP_CASCADES=1`: keep Bevy's sun cascades for the map camera (old).
fn keep_map_cascades() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_MAP_CASCADES").is_ok_and(|v| v == "1"))
}

/// Bevy builds directional-light cascades for every active camera, so each minimap frame the
/// sun's shadow-caster visibility pass walked the whole world once more per cascade for the map
/// camera. Its view never gets those shadow views (the sun's layers don't include
/// [`MAP_LAYER`]; the map is unlit and receives no shadows): drop its cascades before the
/// frusta are built from them.
fn drop_map_cascades(mut lights: Query<(&mut bevy::light::Cascades, Option<&RenderLayers>)>, cams: Query<(Entity, Option<&RenderLayers>), With<MapCam>>) {
    if keep_map_cascades() || cams.is_empty() {
        return;
    }
    for (mut c, light_layers) in &mut lights {
        let light_layers = light_layers.cloned().unwrap_or_default();
        for (cam, layers) in &cams {
            if c.cascades.contains_key(&cam) && !light_layers.intersects(&layers.cloned().unwrap_or_default()) {
                c.cascades.remove(&cam);
            }
        }
    }
}

/// HL's paper transition: restarts when the full map comes up (or changes scene), then runs the
/// scene's curve; every map material gets the focus (world space), radius and alpha.
fn paper(
    mut st: ResMut<Map3d>,
    time: Res<Time<Real>>,
    mut mats: ResMut<Assets<MapMaterial>>,
    stage: Query<&Transform, With<MapStage>>,
) {
    let Some((scene, root)) = st.shown else {
        st.was_full = None;
        return;
    };
    let full = st.want == Some(scene);
    let cur = full.then_some(scene);
    if cur.is_some() && cur != st.was_full {
        st.paper_t = Some(0.0);
    }
    st.was_full = cur;
    if st.paper_hold.is_some() && full {
        st.paper_t = Some(0.0);
    }
    let Some(t) = st.paper_t else { return };
    let t = if full { t + time.delta_secs().min(0.1) } else { f32::MAX };
    let a = st.paper_hold.filter(|_| full).unwrap_or_else(|| paper_alpha(scene, t));
    let finished = a >= 0.999 || !full;
    st.paper_t = (!finished).then_some(t);
    let stage_xf = stage.get(root).copied().unwrap_or_default();
    let focus = st.view.focus;
    let local = Vec3::new(focus.x, st.height(scene, focus), focus.y);
    let world = stage_xf.transform_point(local);
    let ss = {
        let x = ((a - 0.95) / 0.05).clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    };
    let radius = (PAPER_MAX_RADIUS_M + ss * 10_000.0) * a.clamp(0.0, 1.0);
    let mut params = PaperParams::done();
    if !finished {
        params.origin = world.extend(radius);
        params.p.y = a.min(0.999);
    }
    let Some(g) = st.scenes.get(&scene) else { return };
    for h in g.mats.iter().chain(std::iter::once(&g.fallback)) {
        if let Some(mut m) = mats.get_mut(h) {
            m.extension.params = params;
        }
    }
}

fn sampler() -> ImageSampler {
    ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: 8,
        ..default()
    })
}

/// Bytes of textures handed to the renderer per frame (the world shares the upload budget).
const UPLOAD_BYTES_PER_FRAME: usize = 12 << 20;

fn poll(mut st: ResMut<Map3d>, mut images: ResMut<Assets<Image>>, mut meshes: ResMut<Assets<Mesh>>, mut mats: ResMut<Assets<MapMaterial>>) {
    // Loader results.
    let got = st.rx.as_ref().and_then(|rx| rx.lock().ok().and_then(|r| r.try_recv().ok()));
    if let Some(r) = got {
        let scene = st.loading.take();
        st.rx = None;
        match r {
            Ok(cpu) => {
                info!("map3d: {}", cpu.report);
                let n = cpu.textures.len();
                st.staging = Some((cpu, vec![None; n], 0));
            }
            Err(e) => {
                warn!("map3d: {scene:?}: {e:#}");
                if let Some(s) = scene {
                    st.failed.insert(s, format!("{e:#}"));
                }
            }
        }
    }
    // Textures a few MiB per frame, then the meshes and materials at once.
    let Some((mut cpu, mut handles, mut next)) = st.staging.take() else { return };
    let mut budget = UPLOAD_BYTES_PER_FRAME;
    while next < cpu.textures.len() && budget > 0 {
        let data = std::mem::replace(&mut cpu.textures[next].1, TexData { w: 1, h: 1, px: crate::ui_theme::Pixels::Rgba(vec![255; 4]) });
        let bytes = match &data.px {
            crate::ui_theme::Pixels::Rgba(d) | crate::ui_theme::Pixels::RgbaLinear(d) => d.len(),
            crate::ui_theme::Pixels::Gpu { levels, .. } => levels.iter().map(Vec::len).sum(),
        };
        let mut img = data.into_image();
        img.sampler = sampler();
        handles[next] = Some(images.add(img));
        budget = budget.saturating_sub(bytes);
        next += 1;
    }
    if next < cpu.textures.len() {
        st.staging = Some((cpu, handles, next));
        return;
    }
    let by_path: HashMap<String, Handle<Image>> = cpu.textures.iter().zip(handles).filter_map(|((path, _), h)| Some((path.clone(), h?))).collect();
    let noise = by_path.get(PAPER_NOISE).cloned().unwrap_or_else(|| images.add(Image::default()));
    let ext = || PaperExt { params: PaperParams::done(), noise: noise.clone() };
    let gpu_mats: Vec<Handle<MapMaterial>> = cpu
        .mats
        .iter()
        .map(|m| {
            let tex = m.tex.as_ref().and_then(|t| by_path.get(t)).cloned();
            mats.add(MapMaterial {
                base: StandardMaterial {
                    base_color: if tex.is_some() || m.has_color { Color::srgba(m.color[0].min(1.5), m.color[1].min(1.5), m.color[2].min(1.5), m.color[3]) } else { Color::srgb(0.78, 0.72, 0.58) },
                    base_color_texture: tex,
                    unlit: true,
                    alpha_mode: m.alpha,
                    double_sided: true,
                    cull_mode: None,
                    fog_enabled: false,
                    perceptual_roughness: 1.0,
                    ..default()
                },
                extension: ext(),
            })
        })
        .collect();
    let fallback = mats.add(MapMaterial { base: StandardMaterial { base_color: Color::srgb(0.78, 0.72, 0.58), unlit: true, double_sided: true, cull_mode: None, fog_enabled: false, ..default() }, extension: ext() });
    // Merged meshes go without normals (the map is unlit; its relief is baked into the vertex
    // colours): 36 instead of 48 bytes a vertex.
    let to_mesh = |p: PartCpu, normals: bool| {
        let mut m = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::RENDER_WORLD);
        m.insert_attribute(Mesh::ATTRIBUTE_POSITION, p.positions);
        if normals {
            m.insert_attribute(Mesh::ATTRIBUTE_NORMAL, p.normals);
        }
        m.insert_attribute(Mesh::ATTRIBUTE_UV_0, p.uvs);
        m.insert_attribute(Mesh::ATTRIBUTE_COLOR, p.colors);
        m.insert_indices(Indices::U32(p.indices));
        m
    };
    // Only the meshes still drawn per instance (unmerged instances, the arrow) go to the GPU.
    let mut used = vec![false; cpu.parts.len()];
    for i in cpu.insts.iter().chain(cpu.arrow.as_ref()) {
        used[i.mesh] = true;
    }
    let parts = cpu
        .parts
        .drain(..)
        .zip(used)
        .map(|(ps, used)| if used { ps.into_iter().map(|p| {
                let slot = p.slot;
                (meshes.add(to_mesh(p, true)), slot)
            }).collect() } else { vec![] })
        .collect();
    let merged = cpu.merged.drain(..).map(|m| (meshes.add(to_mesh(m.part, false)), m.mat)).collect();
    let scene = cpu.scene;
    for m in &cpu.mats {
        debug!("map3d: material {} tex {:?} {:?}", m.name, m.tex, m.alpha);
    }
    st.scenes.insert(scene, SceneGpu { parts, mats: gpu_mats, fallback, insts: std::mem::take(&mut cpu.insts), merged, bounds: cpu.bounds, heights: std::mem::take(&mut cpu.heights), params: cpu.params, arrow: cpu.arrow.take() });
}

/// Spawns / despawns the scene and the map camera to match [`Map3d::want`].
fn show(
    mut commands: Commands,
    mut st: ResMut<Map3d>,
    mut images: ResMut<Assets<Image>>,
    time: Res<Time<Real>>,
    win: Query<&Window, With<PrimaryWindow>>,
    mut cams: Query<(&mut Camera, &mut RenderTarget, &mut Projection, &mut Msaa), With<MapCam>>,
    main: Query<&Projection, (With<crate::camera::OrbitCam>, Without<MapCam>)>,
    transit: Option<Res<crate::transit::TransitView>>,
) {
    let want = st.active_scene();
    let full = st.want.is_some() && want == st.want;
    // Scene swap / close.
    if st.shown.map(|(s, _)| Some(s)) != Some(want) {
        if let Some((_, e)) = st.shown.take() {
            commands.entity(e).despawn();
        }
        st.arrow_ent = None;
        if let Some(scene) = want {
            let g = &st.scenes[&scene];
            let root = commands.spawn((Name::new(format!("HL map scene {scene:?}")), MapStage, Transform::default(), Visibility::default())).id();
            for (mesh, mat) in &g.merged {
                let mat = mat.and_then(|i| g.mats.get(i)).unwrap_or(&g.fallback).clone();
                commands.spawn((Mesh3d(mesh.clone()), MeshMaterial3d::<MapMaterial>(mat), Transform::default(), RenderLayers::layer(MAP_LAYER), NotShadowCaster, NotShadowReceiver, ChildOf(root)));
            }
            for inst in &g.insts {
                for (mesh, slot) in &g.parts[inst.mesh] {
                    let mat = inst.mats.get(*slot).copied().flatten().and_then(|i| g.mats.get(i)).unwrap_or(&g.fallback).clone();
                    commands.spawn((Mesh3d(mesh.clone()), MeshMaterial3d::<MapMaterial>(mat), inst.xf, RenderLayers::layer(MAP_LAYER), NotShadowCaster, NotShadowReceiver, ChildOf(root)));
                }
            }
            // HL's 3D player arrow: its own entity under the stage, moved by `place_stage`.
            let arrow = g.arrow.as_ref().map(|a| {
                let (yaw, _, _) = a.xf.rotation.to_euler(EulerRot::YXZ);
                let tilt = Quat::from_rotation_y(-yaw) * a.xf.rotation;
                let e = commands.spawn((Name::new("HL map player arrow"), MapArrow { tilt, scale: a.xf.scale }, Transform::default(), Visibility::Hidden, ChildOf(root))).id();
                for (mesh, slot) in &g.parts[a.mesh] {
                    let mat = a.mats.get(*slot).copied().flatten().and_then(|i| g.mats.get(i)).unwrap_or(&g.fallback).clone();
                    commands.spawn((Mesh3d(mesh.clone()), MeshMaterial3d::<MapMaterial>(mat), Transform::default(), RenderLayers::layer(MAP_LAYER), NotShadowCaster, NotShadowReceiver, ChildOf(e)));
                }
                e
            });
            st.arrow_ent = arrow;
            st.shown = Some((scene, root));
        }
    }
    // The camera and its target (window-sized, shared by the full map and the minimap).
    let size = win.single().map(|w| UVec2::new(w.physical_width().max(1), w.physical_height().max(1))).unwrap_or(UVec2::new(1920, 1080));
    // The window's scale factor on the image target too, so its logical viewport is the
    // window's (identical `world_to_viewport` results from either camera).
    let sf = win.single().map(|w| w.scale_factor()).unwrap_or(1.0);
    let rt = |h: Handle<Image>, full: bool| RenderTarget::Image(bevy::camera::ImageRenderTarget { handle: h, scale_factor: if full { sf } else { sf / MINI_DIV as f32 } });
    // Behind a transition's curtain with the world camera off nothing shows the minimap: its 3D
    // camera (and its Core3d graph) stays off too.
    let mut active = want.is_some() && !transit.is_some_and(|t| t.world_dark());
    let main_proj = main.iter().next().cloned();
    if let Some(Projection::Perspective(p)) = &main_proj {
        st.mini_fov = p.fov;
    } else if st.mini_fov <= 0.0 {
        st.mini_fov = std::f32::consts::FRAC_PI_4;
    }
    st.mini_aspect = size.x as f32 / size.y.max(1) as f32;
    if active && !full {
        // The minimap re-renders at MINI_HZ (the camera is off in between; its target keeps the
        // last picture).
        st.mini_wait -= time.delta_secs();
        if st.mini_wait <= 0.0 {
            st.mini_wait += 1.0 / MINI_HZ;
            st.mini_wait = st.mini_wait.max(0.0);
        } else {
            active = false;
        }
    }
    st.rendering = active;
    let mini_size = (size / MINI_DIV).max(UVec2::ONE);
    if !full && want.is_some() && (st.mini_target.is_none() || st.mini_size != mini_size) {
        let mut img = Image::new_target_texture(mini_size.x, mini_size.y, TextureFormat::Rgba8UnormSrgb, None);
        img.asset_usage = RenderAssetUsages::default();
        // `OPENHL_MINIMAP_DUMP` (hlui::hud) screenshots this target: a GPU copy needs COPY_SRC,
        // which render targets lack by default (the dump came out black without it).
        if std::env::var_os("OPENHL_MINIMAP_DUMP").is_some() {
            img.texture_descriptor.usage |= bevy::render::render_resource::TextureUsages::COPY_SRC;
        }
        let h = images.add(img);
        if let Some(old) = st.mini_target.replace(h) {
            images.remove(&old);
        }
        st.mini_size = mini_size;
    }
    if full && (st.target.is_none() || st.target_size != size) {
        let mut img = Image::new_target_texture(size.x, size.y, TextureFormat::Rgba8UnormSrgb, None);
        img.asset_usage = RenderAssetUsages::default();
        let h = images.add(img);
        if let Some(old) = st.target.replace(h.clone()) {
            images.remove(&old);
        }
        st.target_size = size;
    }
    let target = if full { st.target.clone() } else { st.mini_target.clone() };
    if let (Some(c), Some(h)) = (st.cam, target.clone())
        && st.cam_target.as_ref() != Some(&h)
        && let Ok((_, mut t, _, mut msaa)) = cams.get_mut(c)
    {
        *t = rt(h.clone(), full);
        // MSAA only for the full map.
        *msaa = if full { Msaa::Sample4 } else { Msaa::Off };
        st.cam_target = Some(h);
    }
    let aspect = size.x as f32 / size.y.max(1) as f32;
    match st.cam {
        None if active => {
            let Some(target) = target else { return };
            let e = commands
                .spawn((
                    Name::new("HL map camera"),
                    MapCam,
                    Camera3d::default(),
                    Camera { order: -20, is_active: true, clear_color: ClearColorConfig::Custom(MAP_PAPER), ..default() },
                    rt(target.clone(), full),
                    Projection::Perspective(Map3d::projection(aspect)),
                    Tonemapping::None,
                    if full { Msaa::Sample4 } else { Msaa::Off },
                    RenderLayers::layer(MAP_LAYER),
                    Transform::default(),
                ))
                .id();
            st.cam = Some(e);
            st.cam_target = Some(target);
        }
        // No scene wanted (castle floor plan, dungeons, other worlds, HUD gone): despawn the
        // camera rather than leave it inactive. An inactive camera's render entity keeps its last
        // per-view `ViewShadowBindings` / `MeshViewBindGroup`, which hold the shared directional
        // (and point) shadow arrays it last saw: whenever the main view's array is reallocated
        // (governor tier, sun shadows off indoors, spot-layer reserve) the old one stayed alive
        // with the dormant map camera, a second `directional_light_shadow_map_texture` of
        // 64-112 MiB (render-128 H / HALL / DUN_*: ×2 until the camera next rendered).
        Some(c) if want.is_none() => {
            commands.entity(c).try_despawn();
            st.cam = None;
            st.cam_target = None;
        }
        Some(c) => {
            if let Ok((mut cam, _, mut proj, _)) = cams.get_mut(c) {
                if cam.is_active != active {
                    cam.is_active = active;
                }
                // Full map: HL's map camera FOV. Minimap: exactly the main camera's projection.
                match (&main_proj, full) {
                    (Some(mp), false) => {
                        let same = match (&*proj, mp) {
                            (Projection::Perspective(a), Projection::Perspective(b)) => a.fov == b.fov && a.aspect_ratio == b.aspect_ratio && a.near == b.near && a.far == b.far,
                            _ => false,
                        };
                        if !same {
                            *proj = mp.clone();
                        }
                    }
                    _ => {
                        if let Projection::Perspective(p) = &mut *proj
                            && ((p.aspect_ratio - aspect).abs() > 1e-4 || (p.fov - Map3d::projection(aspect).fov).abs() > 1e-4)
                        {
                            *p = Map3d::projection(aspect);
                        }
                    }
                }
            }
        }
        None => {}
    }
}

/// Keeps the map camera on the main camera and the scene in front of it (module doc).
fn place_stage(
    st: Res<Map3d>,
    main: Query<&GlobalTransform, (With<crate::camera::OrbitCam>, Without<MapCam>, Without<MapStage>)>,
    mut cam: Query<&mut Transform, (With<MapCam>, Without<MapStage>)>,
    mut stage: Query<&mut Transform, (With<MapStage>, Without<MapCam>, Without<MapArrow>)>,
    mut arrow: Query<(&mut Transform, &mut Visibility, &MapArrow), (Without<MapStage>, Without<MapCam>)>,
) {
    let Some((scene, root)) = st.shown else { return };
    let main = main.iter().next().copied().unwrap_or_default();
    // Re-pose the stage (and so its ~5k children) only on frames the camera films: the
    // throttled minimap keeps its last picture in between.
    if st.rendering {
        let virt = st.active_cam(scene);
        let m = main.affine() * virt.compute_affine().inverse();
        if let Ok(mut t) = stage.get_mut(root) {
            *t = Transform::from_matrix(Mat4::from(m));
        }
    }
    if let Some(c) = st.cam
        && let Ok(mut t) = cam.get_mut(c)
    {
        *t = main.compute_transform();
    }
    if let Some(e) = st.arrow_ent
        && let Ok((mut t, mut vis, a)) = arrow.get_mut(e)
    {
        // Full map only: the HUD minimap has HL's own 2D blip at its centre.
        let want = if st.arrow.is_some() && st.want == Some(scene) { Visibility::Inherited } else { Visibility::Hidden };
        if *vis != want {
            *vis = want;
        }
        if let Some((at, fwd)) = st.arrow {
            // The mesh points down its +X (UE forward); turn it to the player's facing, and keep
            // it the same size on screen as the camera pulls in and out.
            let yaw = (-fwd.y).atan2(fwd.x);
            let k = (st.view.radius / st.params(scene).radius_default.max(1.0)).clamp(0.5, 4.0);
            *t = Transform { translation: Vec3::new(at.x, st.height(scene, at) + 0.05, at.y), rotation: Quat::from_rotation_y(yaw) * a.tilt, scale: a.scale * k };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn height_grid_and_projection() {
        let mut g = HeightGrid::new(Vec2::ZERO, Vec2::splat(10.0), 16);
        g.tri(Vec3::new(0.0, 1.0, 0.0), Vec3::new(10.0, 1.0, 0.0), Vec3::new(0.0, 1.0, 10.0));
        g.fill();
        assert!((g.sample(Vec2::new(2.0, 2.0)) - 1.0).abs() < 1e-3);
        let mut m = Map3d::default();
        m.view = MapView::default();
        // The focus projects to the centre of the window.
        let p = m.project(MapScene::Overland, Vec3::new(0.0, 0.0, 0.0), Vec2::new(1920.0, 1080.0)).unwrap();
        assert!((p - Vec2::new(960.0, 540.0)).length() < 1.0, "{p}");
        let back = m.unproject(MapScene::Overland, Vec2::new(960.0, 540.0), Vec2::new(1920.0, 1080.0)).unwrap();
        assert!(back.xz().length() < 0.05, "{back}");
        // North (-Z) is up the screen.
        let n = m.project(MapScene::Overland, Vec3::new(0.0, 0.0, -5.0), Vec2::new(1920.0, 1080.0)).unwrap();
        assert!(n.y < 540.0);
    }

    #[test]
    fn paper_curve_runs_from_paper_to_map() {
        assert!(paper_alpha(MapScene::Overland, 0.0) < 0.05);
        assert!((paper_alpha(MapScene::Overland, 1.0) - 0.152381).abs() < 1e-4);
        assert!(paper_alpha(MapScene::Overland, 1.5) > 0.4);
        assert_eq!(paper_alpha(MapScene::Overland, 2.0), 1.0);
        assert!(paper_alpha(MapScene::Hogwarts, 2.0) > 0.7);
    }

    #[test]
    fn minimap_camera_puts_forward_up() {
        let mut m = Map3d::default();
        m.mini = Some(MiniView { scene: MapScene::Overland, focus: Vec2::ZERO, fwd: Vec2::new(1.0, 0.0), half_span: 6.0 });
        // 90 degree vertical FOV on a square target (`projection(1.0)`: 90 horizontal).
        let cam = Map3d::mini_cam(&m.mini.unwrap(), 0.0, std::f32::consts::FRAC_PI_2);
        // A point ahead of the player (+X) lands above the centre of the target.
        let view = cam.to_matrix().inverse();
        let proj = Map3d::projection(1.0);
        let clip = proj.get_clip_from_view() * view * Vec4::new(3.0, 0.0, 0.0, 1.0);
        assert!(clip.y / clip.w > 0.05, "{clip}");
        assert!((clip.x / clip.w).abs() < 0.05, "{clip}");
    }

    /// Opaque instances bake into one mesh per (material, cell) in stage space (mirrored ones
    /// with their winding flipped); alpha-blended instances stay their own entities.
    #[test]
    fn map_instances_merge_per_material_and_cell() {
        let tri = || PartCpu { positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]], normals: vec![[0.0, 1.0, 0.0]; 3], uvs: vec![[0.0; 2]; 3], colors: vec![[1.0; 4]; 3], indices: vec![0, 1, 2], slot: 0 };
        let mat = |alpha| MatCpu { tex: None, alpha, color: [1.0; 4], has_color: false, name: String::new() };
        let parts = vec![vec![tri()]];
        let mats = vec![mat(AlphaMode::Opaque), mat(AlphaMode::Blend)];
        let at = |x: f32, m: usize, sx: f32| InstCpu { mesh: 0, mats: vec![Some(m)], xf: Transform::from_xyz(x, 0.0, 0.0).with_scale(Vec3::new(sx, 1.0, 1.0)) };
        let insts = vec![at(1.0, 0, 1.0), at(2.0, 0, -1.0), at(100.0, 0, 1.0), at(3.0, 1, 1.0)];
        let (keep, merged) = merge_instances(&parts, &mats, insts, usize::MAX);
        assert_eq!(keep.len(), 1, "the blended instance is drawn on its own");
        assert_eq!(merged.len(), 2, "two cells of one material");
        let near = merged.iter().find(|m| m.part.positions.len() == 6).expect("both near instances in one mesh");
        assert_eq!(near.part.positions[0], [1.0, 0.0, 0.0]);
        assert_eq!(near.part.positions[4], [1.0, 0.0, 0.0], "mirrored instance at x 2 scaled -1");
        assert_eq!(&near.part.indices[..], &[0, 1, 2, 3, 5, 4]);
        // Over the duplicated-vertex budget a repeated mesh stays per instance.
        let insts = vec![at(1.0, 0, 1.0), at(2.0, 0, 1.0)];
        let (keep, merged) = merge_instances(&parts, &mats, insts, 5);
        assert_eq!((keep.len(), merged.len()), (2, 0));
    }

    /// The map camera's sun cascades go (its layer is not the sun's); a camera on the sun's
    /// layer keeps them.
    #[test]
    fn map_camera_gets_no_sun_cascades() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_systems(Update, drop_map_cascades);
        let map = app.world_mut().spawn((MapCam, RenderLayers::layer(MAP_LAYER))).id();
        let main = app.world_mut().spawn_empty().id();
        let mut c = bevy::light::Cascades::default();
        c.cascades.insert(map, vec![]);
        c.cascades.insert(main, vec![]);
        let sun = app.world_mut().spawn(c).id();
        app.update();
        let c = app.world().get::<bevy::light::Cascades>(sun).unwrap();
        assert!(!c.cascades.contains_key(&map) || keep_map_cascades());
        assert!(c.cascades.contains_key(&main));
    }

    #[test]
    fn systems_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<Assets<Image>>().init_resource::<Assets<Mesh>>().init_resource::<Assets<MapMaterial>>();
        register(&mut app);
        app.update();
    }

    /// With no scene wanted the map camera is despawned, not left inactive: a dormant camera
    /// keeps its last shadow bindings and so pins a stale directional shadow array (VRAM).
    #[test]
    fn idle_map_camera_is_despawned() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<Assets<Image>>().init_resource::<Assets<Mesh>>().init_resource::<Assets<MapMaterial>>();
        register(&mut app);
        let cam = app.world_mut().spawn((MapCam, Camera { is_active: false, ..default() }, RenderTarget::default(), Projection::default(), Msaa::Off)).id();
        {
            let mut st = app.world_mut().resource_mut::<Map3d>();
            st.cam = Some(cam);
            assert!(st.want.is_none() && st.mini.is_none());
        }
        app.update();
        assert!(app.world().get_entity(cam).is_err(), "idle map camera still alive");
        assert!(app.world().resource::<Map3d>().cam.is_none());
    }
}
