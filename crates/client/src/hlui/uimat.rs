//! HL's animated UI materials that a still frame can't stand in for, drawn as bevy_ui
//! [`UiMaterial`]s from the retail material instance's own parameters and textures.
//!
//! - [`HlHealthBarMaterial`]: `UI_M_HealthBar_Material_A` (instance
//!   `/Game/UI/Actor/NewEnemyHealthBar/UI_MI_HealthBar_A`), the shimmering fill of HL's enemy
//!   bar (`UI_BP_FancyEnemyHealthBar` → `TheBar`). The graph is rebuilt in `healthbar.wgsl`
//!   (Progress / GhostProgress / Depleting are the parameters HL's `FancyProgressBar` drives).
//!
//! - [`HlButtonFxMaterial`]: `UI_BP_MenuTextButton`'s side plates (`MM_UI_ButtonBg`), frame
//!   (`MM_UI_ButtonFrame`) and gold leaves (`MM_UI_ButtoCornerMotiveTranslucent`), from the
//!   retail compiled pixel shaders (`buttonfx.wgsl`); `launcher::menu_button` drives them with
//!   HL's own material-parameter animation tracks.
//!
//! [`bind_health_bar`] swaps an HL image widget's still look for a live material; the caller
//! owns the returned handle and sets [`HlHealthBarMaterial::set`] as its numbers change.

use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, Extent3d, ShaderType, TextureDimension, TextureFormat};
use bevy::shader::ShaderRef;
use bevy::tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future};

const SHADER: Handle<Shader> = uuid_handle!("8b2f4f7e-1c3d-4e5a-9b6c-7d8e9f0a1b2c");
const FILL_SHADER: Handle<Shader> = uuid_handle!("2d7c1e9a-5b4f-4c3e-8a1d-6f0e9b8c7a5d");
const METER_SHADER: Handle<Shader> = uuid_handle!("6a0d3b2c-9e8f-4d1a-b7c6-5e4f3a2b1c0d");
const MINIMAP_SHADER: Handle<Shader> = uuid_handle!("4f1e2d3c-7b6a-4958-8c7d-0e1f2a3b4c5d");
const GLITTER_SHADER: Handle<Shader> = uuid_handle!("9c8b7a6d-5e4f-4a3b-9c2d-1e0f9a8b7c6d");
const BUTTON_FX_SHADER: Handle<Shader> = uuid_handle!("3e5d7c9b-1a2f-4b6e-8d0c-2f4a6b8c0e1d");

/// `MM_UI_GlitterRise`'s own default textures (glitter mask, smoke, cloud distortion).
pub const GLITTER_TEX: &str = "/Game/UI/FX/UI_T_SparkelsRise";
pub const GLITTER_SMOKE_TEX: &str = "/Game/UI/HUD/MiniMap/UI_T_MiniMapSmoke";
pub const GLITTER_DISTORT_TEX: &str = "/Game/VFX/UI/NoiseMap/UI_T_CloudDistortion";

/// `MM_UI_ProgressMeter`'s own textures (master defaults of `MI_UI_ActionItemIcon`).
pub const METER_PATH_TEX: &str = "/Game/Environment/MasterMaterials/BaseTextures/T_BasicGradient_A";
pub const METER_RIPPLE_TEX: &str = "/Game/VFX/UI/T_CollectionsMeterLine_A";

/// HL's bottom-up ring fill texture (`UI_M_HUD_Ring_Alert_Fill_Mat`'s own texture).
pub const ALERT_FILL_TEX: &str = "/Game/UI/Icons/HUD/Ring_Marker_Icons/UI_T_HUD_Ring_Alert_Fill";

/// HL's enemy health bar material instance.
pub const HEALTH_BAR_MI: &str = "/Game/UI/Actor/NewEnemyHealthBar/UI_MI_HealthBar_A";

#[derive(Clone, Copy, Debug, Default, ShaderType)]
pub struct BarParams {
    /// progress, ghost progress, depleting, gradient row (v)
    pub state: Vec4,
    /// tile x, tile y, texture scale, global panner speed
    pub tile: Vec4,
    /// Texture_A panner (xy), Texture_B panner (zw)
    pub pan_tex: Vec4,
    /// Distortion_A panner (xy), Distortion_Secondary_A panner (zw)
    pub pan_dist: Vec4,
    /// Texture_A, Texture_B, Distortion_A, Distortion_Secondary speeds
    pub speeds: Vec4,
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct HlHealthBarMaterial {
    #[uniform(0)]
    pub params: BarParams,
    #[texture(1)]
    #[sampler(2)]
    pub gradient: Handle<Image>,
    #[texture(3)]
    #[sampler(4)]
    pub tex_a: Handle<Image>,
    #[texture(5)]
    #[sampler(6)]
    pub tex_b: Handle<Image>,
    #[texture(7)]
    #[sampler(8)]
    pub dist_a: Handle<Image>,
    #[texture(9)]
    #[sampler(10)]
    pub dist_s: Handle<Image>,
}

impl UiMaterial for HlHealthBarMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
}

/// `UI_M_HUD_Ring_Alert_Fill_Mat` (HL's stealth / suspicion ring): the texture, shown from the
/// bottom up to `fill.x` (HL's `Alpha` parameter). `fill.wgsl` is its graph.
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct HlFillMaterial {
    #[uniform(0)]
    pub fill: Vec4,
    #[texture(1)]
    #[sampler(2)]
    pub texture: Handle<Image>,
}

impl UiMaterial for HlFillMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(FILL_SHADER)
    }
}

/// Swaps the HL image widget `e` for HL's ring fill material over `texture`.
pub fn bind_fill(commands: &mut Commands, mats: &mut Assets<HlFillMaterial>, e: Entity, texture: Handle<Image>, fill: f32) -> Handle<HlFillMaterial> {
    let h = mats.add(HlFillMaterial { fill: Vec4::new(fill, 0.0, 0.0, 0.0), texture });
    commands.entity(e).remove::<ImageNode>().insert(MaterialNode(h.clone()));
    h
}

#[derive(Clone, Copy, Debug, Default, ShaderType)]
pub struct MeterParams {
    /// Amount, FilledOpacity, RippleOpacity, DistoredStrength
    pub state: Vec4,
    pub meter_color: Vec4,
    pub unfill_color: Vec4,
    pub charged_color: Vec4,
    pub ripple_color: Vec4,
    /// DistoredSpeed, unused ×3
    pub extra: Vec4,
}

impl MeterParams {
    /// `MI_UI_ActionItemIcon`'s values (UnFillColor 0.1 grey, full opacity, ripple on).
    pub fn action_icon() -> Self {
        MeterParams {
            state: Vec4::new(1.0, 1.0, 1.0, 0.05),
            meter_color: Vec4::ONE,
            unfill_color: Vec4::new(0.1, 0.1, 0.1, 1.0),
            charged_color: Vec4::ONE,
            ripple_color: Vec4::ONE,
            extra: Vec4::new(0.5, 0.0, 0.0, 0.0),
        }
    }
}

/// `MM_UI_ProgressMeter` (HL's spell-slot icon / meter): `meter.wgsl` is its graph.
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct HlMeterMaterial {
    #[uniform(0)]
    pub params: MeterParams,
    #[texture(1)]
    #[sampler(2)]
    pub meter: Handle<Image>,
    #[texture(3)]
    #[sampler(4)]
    pub path: Handle<Image>,
    #[texture(5)]
    #[sampler(6)]
    pub ripple: Handle<Image>,
}

impl UiMaterial for HlMeterMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(METER_SHADER)
    }
}

/// The HUD minimap view over HL's overland map art (`minimap.wgsl`).
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct HlMinimapMaterial {
    /// centre uv (xy), camera forward in map uv (zw)
    #[uniform(0)]
    pub view: Vec4,
    /// uv span across the window, edge softness, u scale, edge radius
    #[uniform(0)]
    pub span: Vec4,
    /// brightness gain, saturation (0 = untouched)
    #[uniform(0)]
    pub look: Vec4,
    #[texture(1)]
    #[sampler(2)]
    pub map: Handle<Image>,
}

impl UiMaterial for HlMinimapMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(MINIMAP_SHADER)
    }
}

#[derive(Clone, Copy, Debug, Default, ShaderType)]
pub struct GlitterParams {
    /// speeds A (xy), B (zw)
    pub speed_ab: Vec4,
    /// speed C (xy), smoke speed (zw)
    pub speed_c_smoke: Vec4,
    /// mask move (xy), mask scale (zw)
    pub mask: Vec4,
    /// tiling U, tiling V, UV multiplier, glitter
    pub tiling: Vec4,
    /// back light
    pub extra: Vec4,
    pub dark: Vec4,
    pub bright: Vec4,
}

impl GlitterParams {
    /// A `MM_UI_GlitterRise` instance's values (the master's defaults where it doesn't override).
    pub fn from_material(m: &hlassets::decode::material::Material) -> Self {
        let sc = |n: &str, d: f32| m.scalars.iter().find(|s| s.0.eq_ignore_ascii_case(n)).map_or(d, |s| s.1);
        let v = |n: &str, d: [f32; 4]| Vec4::from(m.vectors.iter().find(|s| s.0.eq_ignore_ascii_case(n)).map_or(d, |s| s.1));
        GlitterParams {
            speed_ab: Vec4::new(sc("Glitter Speed A X", -0.05), sc("Glitter Speed A Y", 0.1), sc("Glitter Speed B X", 0.035), sc("Glitter Speed B Y", 0.2)),
            speed_c_smoke: Vec4::new(sc("Glitter Speed C X", -0.03), sc("Glitter Speed C Y", 0.3), sc("Smoke Speed X", -0.03), sc("Smoke Speed Y", 0.3)),
            mask: Vec4::new(sc("Move Mask Glitter X", 0.0), sc("Move Mask Glitter Y", -0.5), sc("Scale Mask Glitter X", 1.0), sc("Scale Mask Glitter Y", 2.0)),
            tiling: Vec4::new(sc("TilingU", 1.0), sc("TilingV", 1.0), sc("UVMultiplier", 0.05), sc("Gllitter", 1.0)),
            extra: Vec4::new(sc("BackLight", 0.2), 0.0, 0.0, 0.0),
            dark: v("Smoke Dark Color", [0.014_444, 0.045_186, 0.057_805, 1.0]),
            bright: v("Smoke Bright Color", [0.0, 0.338_893, 1.0, 1.0]),
        }
    }
}

/// `MM_UI_GlitterRise` (HL's rising-glitter UI effect): `glitter.wgsl` is its graph. Additive.
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct HlGlitterMaterial {
    #[uniform(0)]
    pub params: GlitterParams,
    #[texture(1)]
    #[sampler(2)]
    pub glitter: Handle<Image>,
    #[texture(3)]
    #[sampler(4)]
    pub smoke: Handle<Image>,
    #[texture(5)]
    #[sampler(6)]
    pub distort: Handle<Image>,
    #[texture(7)]
    #[sampler(8)]
    pub mask: Handle<Image>,
}

impl UiMaterial for HlGlitterMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(GLITTER_SHADER)
    }
    fn specialize(descriptor: &mut bevy::render::render_resource::RenderPipelineDescriptor, _key: UiMaterialKey<Self>) {
        use bevy::render::render_resource::{BlendComponent, BlendFactor, BlendOperation, BlendState};
        // HL's BLEND_Additive: colour (already x opacity) added onto what's behind.
        if let Some(t) = descriptor.fragment.as_mut().and_then(|f| f.targets.first_mut()).and_then(|t| t.as_mut()) {
            let add = BlendComponent { src_factor: BlendFactor::One, dst_factor: BlendFactor::One, operation: BlendOperation::Add };
            t.blend = Some(BlendState { color: add, alpha: add });
        }
    }
}

/// A glitter instance's parameters and textures, decoded in the background (by material path).
#[derive(Resource, Default)]
pub struct GlitterLooks {
    tasks: Vec<(String, Task<Option<(GlitterParams, Option<String>)>>)>,
    /// Material path → (parameters, effect mask texture).
    pub ready: std::collections::HashMap<String, Option<(GlitterParams, Option<String>)>>,
}

impl GlitterLooks {
    pub fn request(&mut self, mi: &str) {
        if self.ready.contains_key(mi) || self.tasks.iter().any(|t| t.0 == mi) {
            return;
        }
        let path = mi.to_owned();
        self.tasks.push((
            mi.to_owned(),
            AsyncComputeTaskPool::get().spawn(async move {
                let p = crate::world::direct::shared_provider().ok()?;
                let m = hlassets::decode::material::decode_path(&p, &path).ok()?;
                let mask = m.textures.iter().find(|t| t.0.eq_ignore_ascii_case("Effect Mask")).and_then(|t| t.1.clone());
                Some((GlitterParams::from_material(&m), mask))
            }),
        ));
    }
}

fn poll_glitter(mut looks: ResMut<GlitterLooks>) {
    let mut done = vec![];
    for (i, (_, t)) in looks.tasks.iter_mut().enumerate() {
        if let Some(r) = block_on(future::poll_once(t)) {
            done.push((i, r));
        }
    }
    for (i, r) in done.into_iter().rev() {
        let (k, _) = looks.tasks.remove(i);
        looks.ready.insert(k, r);
    }
}

/// Swaps the HL image widget `e` (an `MM_UI_GlitterRise` instance `mi`) for the live material,
/// once its parameters and textures are in; `None` until then.
pub fn bind_glitter(commands: &mut Commands, ui: &mut super::HlUi, looks: &mut GlitterLooks, mats: &mut Assets<HlGlitterMaterial>, e: Entity, mi: &str) -> Option<Handle<HlGlitterMaterial>> {
    looks.request(mi);
    let (params, mask) = looks.ready.get(mi)?.clone()?;
    let mask = mask?;
    ui.request_images([GLITTER_TEX, GLITTER_SMOKE_TEX, GLITTER_DISTORT_TEX, mask.as_str()]);
    let img = |p: &str| ui.image(p).map(|(h, _)| h);
    let (glitter, smoke, distort, mask) = (img(GLITTER_TEX)?, img(GLITTER_SMOKE_TEX)?, img(GLITTER_DISTORT_TEX)?, img(&mask)?);
    let h = mats.add(HlGlitterMaterial { params, glitter, smoke, distort, mask });
    commands.entity(e).remove::<ImageNode>().insert(MaterialNode(h.clone()));
    Some(h)
}

/// HL's menu-button side plates (`MM_UI_ButtonBg`), frame (`MM_UI_ButtonFrame`) and gold leaves
/// (`MM_UI_ButtoCornerMotiveTranslucent`): `buttonfx.wgsl` is their retail pixel shaders.
pub const BUTTON_PLATE_L_MI: &str = "/Game/UI/FX/MI_UI_ButtonBgLeft";
pub const BUTTON_PLATE_R_MI: &str = "/Game/UI/FX/MI_UI_ButtonBgRigth";
pub const BUTTON_FRAME_MI: &str = "/Game/UI/FX/MI_UI_SquareButtonFrame";
pub const BUTTON_CORNER_MI: &str = "/Game/UI/FX/MI_UI_ButtonCornerMotive";
/// `UI_BP_SelectedBox`'s three corner motifs (`MM_UI_ButtonsMotive`, additive).
pub const BUTTON_MOTIVE_MIS: [&str; 3] = ["/Game/UI/FX/MI_UI_ButtonTopLeftMotive", "/Game/UI/FX/MI_UI_ButtonBotLeftMotive", "/Game/UI/FX/MI_UI_ButtonTopRigthMotive"];
/// The masters' own textures (none is a parameter).
pub const BUTTON_CLOUD_TEX: &str = "/Game/VFX/UI/NoiseMap/UI_T_CloudDistortion";
pub const BUTTON_FRAME_TEX: &str = "/Game/UI/FX/Textures/UI_T_SquareFrame";
pub const BUTTON_DETAILS_TEX: &str = "/Game/UI/FX/Textures/UI_T_ButtonDetails";

/// Which of the three masters a [`HlButtonFxMaterial`] draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonFxKind {
    Plate,
    Frame,
    Corner,
    /// `MM_UI_ButtonsMotive` (additive; [`HlButtonMotiveMaterial`]).
    Motive,
}

#[derive(Clone, Copy, Debug, Default, ShaderType)]
pub struct ButtonFxParams {
    /// mode, 9-slice margin (physical px), 9-slice margin (texture uv), unused
    pub mode: Vec4,
    pub a: Vec4,
    pub b: Vec4,
    pub color1: Vec4,
    pub color2: Vec4,
}

impl ButtonFxParams {
    /// An instance's values over the master's defaults (the Creator Kit's master defaults; the
    /// retail instance overrides what it sets).
    pub fn from_material(kind: ButtonFxKind, m: &hlassets::decode::material::Material) -> Self {
        let sc = |n: &str, d: f32| m.scalars.iter().find(|s| s.0.eq_ignore_ascii_case(n)).map_or(d, |s| s.1);
        let v = |n: &str, d: [f32; 4]| Vec4::from(m.vectors.iter().find(|s| s.0.eq_ignore_ascii_case(n)).map_or(d, |s| s.1));
        match kind {
            ButtonFxKind::Plate => {
                let ms = v("Move&Scale", [0.0, 0.0, 1.0, 1.0]);
                ButtonFxParams {
                    mode: Vec4::ZERO,
                    a: Vec4::new(sc("Radious", 0.5), sc("Density", 3.0), sc("ExtraDark", 1.0), sc("Speed", 0.1)),
                    b: Vec4::new(sc("SquashCenterX", 1.0), sc("SquashCenterY", 1.0), ms.x, ms.y),
                    color1: v("Color1", [0.0, 0.854_029, 1.0, 1.0]),
                    color2: v("Color2", [0.0, 0.000_14, 0.005_208, 1.0]),
                }
            }
            ButtonFxKind::Frame => ButtonFxParams {
                mode: Vec4::new(1.0, 0.0, 0.0, 0.0),
                a: Vec4::new(sc("Glow", 13.667), sc("EdgeSoftness", 1.0), sc("Goldglow", 1.0), sc("State", 1.0)),
                ..default()
            },
            ButtonFxKind::Corner => ButtonFxParams {
                mode: Vec4::new(2.0, 0.0, 0.0, 0.0),
                a: Vec4::new(sc("Shine", 1.0), sc("GoldGlow", 1.0), sc("Color", 0.0), sc("Opacity", 2.0)),
                b: Vec4::new(sc("Motive", 3.0), sc("Contrast", 0.25), 0.0, 0.0),
                ..default()
            },
            // a: Shine, Contrast, Motive, the widget's render opacity (Slate's vertex alpha).
            ButtonFxKind::Motive => ButtonFxParams {
                mode: Vec4::new(3.0, 0.0, 0.0, 0.0),
                a: Vec4::new(sc("Shine", 1.0), sc("Contrast", 0.25), sc("Motive", 3.0), 1.0),
                color1: v("Color1", [0.347_096, 1.0, 0.165_22, 1.0]),
                color2: v("Color2", [0.183_883, 0.232_302, 0.569_444, 1.0]),
                ..default()
            },
        }
    }

    /// Sets the parameter HL's widget animations name (`Radious`, `Color1.R`, ...); false if
    /// this master has no such parameter (HL's tracks also key a few that don't exist).
    pub fn set(&mut self, kind: ButtonFxKind, name: &str, value: f32) -> bool {
        let n = name.to_ascii_lowercase();
        let slot: Option<&mut f32> = match (kind, n.as_str()) {
            (ButtonFxKind::Plate, "radious") => Some(&mut self.a.x),
            (ButtonFxKind::Plate, "density") => Some(&mut self.a.y),
            (ButtonFxKind::Plate, "extradark") => Some(&mut self.a.z),
            (ButtonFxKind::Plate, "speed") => Some(&mut self.a.w),
            (ButtonFxKind::Plate, "squashcenterx") => Some(&mut self.b.x),
            (ButtonFxKind::Plate, "squashcentery") => Some(&mut self.b.y),
            (ButtonFxKind::Plate, c) if c.starts_with("color1.") || c.starts_with("color2.") => {
                let col = if c.starts_with("color1.") { &mut self.color1 } else { &mut self.color2 };
                match &c[7..] {
                    "r" => Some(&mut col.x),
                    "g" => Some(&mut col.y),
                    "b" => Some(&mut col.z),
                    "a" => Some(&mut col.w),
                    _ => None,
                }
            }
            (ButtonFxKind::Frame, "glow") => Some(&mut self.a.x),
            (ButtonFxKind::Frame, "edgesoftness") => Some(&mut self.a.y),
            (ButtonFxKind::Frame, "goldglow") => Some(&mut self.a.z),
            (ButtonFxKind::Frame, "state") => Some(&mut self.a.w),
            (ButtonFxKind::Corner, "shine") => Some(&mut self.a.x),
            (ButtonFxKind::Corner, "goldglow") => Some(&mut self.a.y),
            (ButtonFxKind::Corner, "color") => Some(&mut self.a.z),
            (ButtonFxKind::Corner, "opacity") => Some(&mut self.a.w),
            (ButtonFxKind::Corner, "motive") => Some(&mut self.b.x),
            (ButtonFxKind::Corner, "contrast") => Some(&mut self.b.y),
            (ButtonFxKind::Motive, "shine") => Some(&mut self.a.x),
            (ButtonFxKind::Motive, "contrast") => Some(&mut self.a.y),
            (ButtonFxKind::Motive, "motive") => Some(&mut self.a.z),
            _ => None,
        };
        match slot {
            Some(s) => {
                *s = value;
                true
            }
            None => false,
        }
    }
}

/// One of HL's menu-button materials (see [`ButtonFxKind`]). Translucent.
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct HlButtonFxMaterial {
    #[uniform(0)]
    pub params: ButtonFxParams,
    #[texture(1)]
    #[sampler(2)]
    pub texture: Handle<Image>,
}

impl UiMaterial for HlButtonFxMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(BUTTON_FX_SHADER)
    }
}

/// `MM_UI_ButtonsMotive` (the selected box's corner motifs): additive, `buttonfx.wgsl` mode 3.
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct HlButtonMotiveMaterial {
    #[uniform(0)]
    pub params: ButtonFxParams,
    #[texture(1)]
    #[sampler(2)]
    pub texture: Handle<Image>,
}

impl UiMaterial for HlButtonMotiveMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(BUTTON_FX_SHADER)
    }
    fn specialize(descriptor: &mut bevy::render::render_resource::RenderPipelineDescriptor, _key: UiMaterialKey<Self>) {
        use bevy::render::render_resource::{BlendComponent, BlendFactor, BlendOperation, BlendState};
        // HL's BLEND_Additive: colour (already x opacity) added onto what's behind.
        if let Some(t) = descriptor.fragment.as_mut().and_then(|f| f.targets.first_mut()).and_then(|t| t.as_mut()) {
            let add = BlendComponent { src_factor: BlendFactor::One, dst_factor: BlendFactor::One, operation: BlendOperation::Add };
            t.blend = Some(BlendState { color: add, alpha: add });
        }
    }
}

/// The button instances' parameters, decoded once in the background.
#[derive(Resource, Default)]
pub struct ButtonFxLooks {
    task: Option<Task<Option<[ButtonFxParams; 7]>>>,
    started: bool,
    /// Left plate, right plate, frame, corner leaf, then the selected box's top-left, bottom-left
    /// and top-right motifs (None: not loaded yet; `failed` set if it can't be).
    pub ready: Option<[ButtonFxParams; 7]>,
    pub failed: bool,
}

impl ButtonFxLooks {
    pub fn request(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        self.task = Some(AsyncComputeTaskPool::get().spawn(async move {
            let p = crate::world::direct::shared_provider().ok()?;
            let get = |mi: &str, k: ButtonFxKind| match hlassets::decode::material::decode_path(&p, mi) {
                Ok(m) => Some(ButtonFxParams::from_material(k, &m)),
                Err(e) => {
                    warn!("hlui: HL's button material {mi}: {e:#}");
                    None
                }
            };
            Some([
                get(BUTTON_PLATE_L_MI, ButtonFxKind::Plate)?,
                get(BUTTON_PLATE_R_MI, ButtonFxKind::Plate)?,
                get(BUTTON_FRAME_MI, ButtonFxKind::Frame)?,
                get(BUTTON_CORNER_MI, ButtonFxKind::Corner)?,
                get(BUTTON_MOTIVE_MIS[0], ButtonFxKind::Motive)?,
                get(BUTTON_MOTIVE_MIS[1], ButtonFxKind::Motive)?,
                get(BUTTON_MOTIVE_MIS[2], ButtonFxKind::Motive)?,
            ])
        }));
    }
}

fn poll_button_fx(mut looks: ResMut<ButtonFxLooks>) {
    let Some(t) = looks.task.as_mut() else { return };
    let Some(r) = block_on(future::poll_once(t)) else { return };
    looks.task = None;
    looks.failed = r.is_none();
    looks.ready = r;
}

impl HlHealthBarMaterial {
    /// HL's `FancyProgressBar` parameters: the fill, the trailing ghost (recent damage).
    pub fn set(&mut self, progress: f32, ghost: f32) {
        self.params.state.x = progress.clamp(0.0, 1.0);
        self.params.state.y = ghost.clamp(0.0, 1.0).max(self.params.state.x);
    }
}

/// The instance's parameters and textures, loaded once in the background.
#[derive(Resource, Default)]
pub struct HealthBarLook {
    task: Option<Task<Option<Loaded>>>,
    started: bool,
    /// The material every bar starts from (textures + HL's instance parameters).
    pub template: Option<HlHealthBarMaterial>,
}

struct Tex {
    w: u32,
    h: u32,
    format: TextureFormat,
    data: Vec<u8>,
    clamp: bool,
}

struct Loaded {
    params: BarParams,
    /// gradient, Texture_A, Texture_B, Distortion_A, Distortion_Secondary_A
    tex: [Option<Tex>; 5],
}

pub fn register(app: &mut App) {
    if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&SHADER, Shader::from_wgsl(include_str!("healthbar.wgsl"), "openhl/hlui/healthbar.wgsl")) {
        error!("hlui: could not register the health bar shader: {e}");
    }
    if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&FILL_SHADER, Shader::from_wgsl(include_str!("fill.wgsl"), "openhl/hlui/fill.wgsl")) {
        error!("hlui: could not register the fill shader: {e}");
    }
    if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&METER_SHADER, Shader::from_wgsl(include_str!("meter.wgsl"), "openhl/hlui/meter.wgsl")) {
        error!("hlui: could not register the meter shader: {e}");
    }
    if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&MINIMAP_SHADER, Shader::from_wgsl(include_str!("minimap.wgsl"), "openhl/hlui/minimap.wgsl")) {
        error!("hlui: could not register the minimap shader: {e}");
    }
    if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&GLITTER_SHADER, Shader::from_wgsl(include_str!("glitter.wgsl"), "openhl/hlui/glitter.wgsl")) {
        error!("hlui: could not register the glitter shader: {e}");
    }
    if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&BUTTON_FX_SHADER, Shader::from_wgsl(include_str!("buttonfx.wgsl"), "openhl/hlui/buttonfx.wgsl")) {
        error!("hlui: could not register the button shader: {e}");
    }
    app.add_plugins((
        UiMaterialPlugin::<HlHealthBarMaterial>::default(),
        UiMaterialPlugin::<HlFillMaterial>::default(),
        UiMaterialPlugin::<HlMeterMaterial>::default(),
        UiMaterialPlugin::<HlMinimapMaterial>::default(),
        UiMaterialPlugin::<HlGlitterMaterial>::default(),
        UiMaterialPlugin::<HlButtonFxMaterial>::default(),
        UiMaterialPlugin::<HlButtonMotiveMaterial>::default(),
    ))
    .init_resource::<GlitterLooks>()
    .init_resource::<ButtonFxLooks>()
    .add_systems(Update, (poll_glitter, poll_button_fx))
    .init_resource::<HealthBarLook>()
    .add_systems(Update, load_look);
}

fn load(p: &hlassets::provider::Provider) -> Option<Loaded> {
    let m = match hlassets::decode::material::decode_path(p, HEALTH_BAR_MI) {
        Ok(m) => m,
        Err(e) => {
            warn!("hlui: HL's enemy health bar material {HEALTH_BAR_MI}: {e:#}");
            return None;
        }
    };
    let scalar = |n: &str, d: f32| m.scalars.iter().find(|s| s.0.eq_ignore_ascii_case(n)).map_or(d, |s| s.1);
    let vector = |n: &str| m.vectors.iter().find(|s| s.0.eq_ignore_ascii_case(n)).map_or([0.0; 4], |s| s.1);
    let texture = |n: &str| m.textures.iter().find(|s| s.0.eq_ignore_ascii_case(n)).and_then(|s| s.1.clone());
    let (pa, pb, da, ds) = (vector("Texture_A_Panner"), vector("Texture_B_Panner"), vector("Distortion_A_Panner"), vector("Distortion_Secondary_A_Panner"));
    let params = BarParams {
        state: Vec4::new(1.0, 1.0, scalar("Depleting", 0.0), scalar("LUT Selector", 0.0) * 0.125 + 0.0675),
        tile: Vec4::new(scalar("TileX", 1.0), scalar("TileY", 1.0), scalar("TextureScale", 0.855), scalar("Panner_Speed_Global", 1.0)),
        pan_tex: Vec4::new(pa[0], pa[1], pb[0], pb[1]),
        pan_dist: Vec4::new(da[0], da[1], ds[0], ds[1]),
        speeds: Vec4::new(scalar("Texture_A_Panner_Speed", 1.0), scalar("Texture_B_Panner_Speed", 1.0), scalar("Distortion_A_Panner_Speed", 1.0), scalar("Texture_Secondary_A_Speed", 1.0)),
    };
    let names = ["Gradient Texture", "Texture_A", "Texture_B", "Distortion_A", "Distortion_Secondary_A"];
    let tex = names.map(|n| {
        let path = texture(n)?;
        let r = load_tex(p, &path, n == "Gradient Texture");
        if let Err(e) = &r {
            warn!("hlui: health bar texture {n} ({path}): {e:#}");
        }
        r.ok()
    });
    info!("hlui: HL's enemy health bar material ready ({} of 5 textures)", tex.iter().flatten().count());
    Some(Loaded { params, tex })
}

/// A texture as-is: GPU block formats through `ui_theme`, HL's half-float curve atlas
/// (`PF_FloatRGBA`, which the UI loader doesn't take) straight as `Rgba16Float`.
fn load_tex(p: &hlassets::provider::Provider, path: &str, clamp: bool) -> anyhow::Result<Tex> {
    let t = hlassets::decode::texture::decode(p, path)?;
    if t.pixel_format == "PF_FloatRGBA" {
        let m = t.mips.iter().find(|m| !m.data.is_empty()).ok_or_else(|| anyhow::anyhow!("no mip data"))?;
        anyhow::ensure!(m.data.len() as u32 >= m.width * m.height * 8, "short half-float data");
        return Ok(Tex { w: m.width, h: m.height, format: TextureFormat::Rgba16Float, data: m.data[..(m.width * m.height * 8) as usize].to_vec(), clamp });
    }
    let d = crate::ui_theme::load_tex(p, path, 512)?;
    let img = d.into_image();
    let size = img.texture_descriptor.size;
    Ok(Tex { w: size.width, h: size.height, format: img.texture_descriptor.format, data: img.data.unwrap_or_default(), clamp })
}

fn load_look(mut look: ResMut<HealthBarLook>, mut images: ResMut<Assets<Image>>) {
    if !look.started {
        look.started = true;
        look.task = Some(AsyncComputeTaskPool::get().spawn(async move {
            let p = crate::world::direct::shared_provider().ok()?;
            load(&p)
        }));
    }
    let Some(task) = look.task.as_mut() else { return };
    let Some(res) = block_on(future::poll_once(task)) else { return };
    look.task = None;
    let Some(l) = res else { return };
    let white = images.add(Image::new_fill(Extent3d { width: 1, height: 1, depth_or_array_layers: 1 }, TextureDimension::D2, &[255, 255, 255, 255], TextureFormat::Rgba8UnormSrgb, RenderAssetUsages::default()));
    let mut handles: Vec<Handle<Image>> = vec![];
    for t in l.tex {
        let Some(t) = t else {
            handles.push(white.clone());
            continue;
        };
        // A whole mip chain was handed over for block formats: keep only level 0 (UI-sized).
        let level0 = level0_len(t.format, t.w, t.h).min(t.data.len());
        let mut img = Image::new(Extent3d { width: t.w, height: t.h, depth_or_array_layers: 1 }, TextureDimension::D2, t.data[..level0].to_vec(), t.format, RenderAssetUsages::default());
        let mode = if t.clamp { ImageAddressMode::ClampToEdge } else { ImageAddressMode::Repeat };
        img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor { address_mode_u: mode, address_mode_v: mode, mag_filter: ImageFilterMode::Linear, min_filter: ImageFilterMode::Linear, ..default() });
        handles.push(images.add(img));
    }
    look.template = Some(HlHealthBarMaterial { params: l.params, gradient: handles[0].clone(), tex_a: handles[1].clone(), tex_b: handles[2].clone(), dist_a: handles[3].clone(), dist_s: handles[4].clone() });
}

/// Bytes of a texture's first level.
fn level0_len(f: TextureFormat, w: u32, h: u32) -> usize {
    let blocks = |b: u32| (w.div_ceil(4) * h.div_ceil(4) * b) as usize;
    match f {
        TextureFormat::Bc1RgbaUnorm | TextureFormat::Bc1RgbaUnormSrgb | TextureFormat::Bc4RUnorm | TextureFormat::Bc4RSnorm => blocks(8),
        TextureFormat::Bc2RgbaUnorm | TextureFormat::Bc2RgbaUnormSrgb | TextureFormat::Bc3RgbaUnorm | TextureFormat::Bc3RgbaUnormSrgb | TextureFormat::Bc5RgUnorm | TextureFormat::Bc5RgSnorm | TextureFormat::Bc7RgbaUnorm | TextureFormat::Bc7RgbaUnormSrgb => {
            blocks(16)
        }
        TextureFormat::Rgba16Float => (w * h * 8) as usize,
        _ => (w * h * 4) as usize,
    }
}

/// Swaps the HL image widget `bar` (e.g. `FancyHealthBar/TheBar`) for a live HL health bar
/// material; `None` until HL's material has loaded.
pub fn bind_health_bar(commands: &mut Commands, look: &HealthBarLook, mats: &mut Assets<HlHealthBarMaterial>, bar: Entity) -> Option<Handle<HlHealthBarMaterial>> {
    let h = mats.add(look.template.clone()?);
    commands.entity(bar).remove::<ImageNode>().insert(MaterialNode(h.clone()));
    Some(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_level_sizes() {
        assert_eq!(level0_len(TextureFormat::Bc1RgbaUnorm, 256, 256), 64 * 64 * 8);
        assert_eq!(level0_len(TextureFormat::Bc7RgbaUnormSrgb, 6, 6), 2 * 2 * 16);
        assert_eq!(level0_len(TextureFormat::Rgba16Float, 16, 16), 16 * 16 * 8);
        assert_eq!(level0_len(TextureFormat::Rgba8UnormSrgb, 3, 2), 24);
    }

    #[test]
    fn button_params_follow_hl_names() {
        let mut p = ButtonFxParams::default();
        assert!(p.set(ButtonFxKind::Plate, "Radious", 1.0) && p.a.x == 1.0);
        assert!(p.set(ButtonFxKind::Plate, "SquashCenterY", 4.45) && p.b.y == 4.45);
        assert!(p.set(ButtonFxKind::Plate, "Color1.G", 0.5) && p.color1.y == 0.5);
        assert!(p.set(ButtonFxKind::Plate, "Color2.B", 0.24) && p.color2.z == 0.24);
        // HL's ShowSparkles also keys "Extra", which MM_UI_ButtonBg doesn't have.
        assert!(!p.set(ButtonFxKind::Plate, "Extra", 8.0));
        assert!(p.set(ButtonFxKind::Frame, "State", 1.0) && p.a.w == 1.0);
        assert!(p.set(ButtonFxKind::Corner, "GoldGlow", 4.0) && p.a.y == 4.0);
        assert!(!p.set(ButtonFxKind::Frame, "Radious", 1.0));
    }

    #[test]
    fn ghost_never_below_fill() {
        let mut m = HlHealthBarMaterial { params: BarParams::default(), gradient: default(), tex_a: default(), tex_b: default(), dist_a: default(), dist_s: default() };
        m.set(0.6, 0.4);
        assert_eq!(m.params.state.x, 0.6);
        assert_eq!(m.params.state.y, 0.6);
        m.set(0.3, 0.8);
        assert_eq!(m.params.state.y, 0.8);
    }
}
