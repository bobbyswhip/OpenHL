//! HL spell master materials: the census and the per-master mapping (spellvfx stream A).
//!
//! Every renderer material of every spell Niagara system resolves to one of HL's 57 master
//! materials (`niagara_probe spellmats`, 2026-10-19: 204 instances). [`MASTERS`] lists each by its
//! exact package path with the shader family that draws it and how faithful that family is to the
//! master's Creator Kit graph ([`Port`]). `render::mat_info` keys on the master's **path**
//! ([`lookup`]); the old name-substring classifier (`render::legacy_family`) is only the fallback
//! for masters outside the census (world / ambient VFX) and the `OPENHL_SPELLMAT=legacy` escape.
//!
//! The graph ports (families 14-17 here, `spellvfx.wgsl` `ultra_flare` / `ribbon_unlit` /
//! `panning_mesh` / `warp_sprite`; families 18+ in `ports.rs` / `ports.wgsl`) take their scalars, vectors and static switches from
//! [`VfxParams::g`](super::VfxParams), filled here from the instance's values over the
//! master's own defaults (read off the Creator Kit graphs; `niagara_probe kitmat`).

use bevy::math::Vec4;
use hlassets::decode::material::Material;

use super::family;

/// How a master is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Port {
    /// Its Creator Kit graph ported node for node on the switch paths HL's instances use.
    Graph,
    /// A shared family that implements the graph's main terms (documented gaps in the family's
    /// doc comment in render.rs).
    Family,
    /// Draws nothing in HL (`VFX_MM_Null`: masked, OpacityMask 0); not drawn (`MatInfo::hidden`).
    Hidden,
}

/// One HL master material.
#[derive(Clone, Copy, Debug)]
pub struct Master {
    /// Package path (`/Game/...`, no object suffix), compared case-insensitively.
    pub path: &'static str,
    /// Shader family (`render::family`).
    pub family: u32,
    pub port: Port,
    /// Which DynamicMaterialParameter channels feed the shader's second dynamic vector (`dynb`):
    /// `slot × 4 + channel` (slots 1-3; slot 0 is always the first vector), [`ONE`] for a constant 1.
    pub dyn_pick: [u8; 4],
}

/// `dyn_pick` entry: a constant 1 (UE's unbound dynamic parameter value).
pub const ONE: u8 = 255;
/// Masters that read no dynamic parameter beyond slot 0.
pub const NO_PICK: [u8; 4] = [ONE; 4];

const fn m(path: &'static str, family: u32, port: Port, dyn_pick: [u8; 4]) -> Master {
    Master { path, family, port, dyn_pick }
}

/// The spell census (65 masters: the 57 of the 2026-10-12 `spellmats` probe and 8 more the
/// 2026-10-19 stage chains reach). Every row is ported from its Creator Kit graph (`Graph`; the
/// last 25 on 2026-10-20, `ports3.rs`) or draws nothing in HL (`Hidden`). No row is left on a
/// shared approximation family (`Family`; `ports3::tests::no_master_left_on_a_shared_family`).
pub const MASTERS: &[Master] = &[
    // --- Graph ports (this pass) ---
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_UltraFlare", family::ULTRA, Port::Graph, [4, 5, 7, ONE]),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_Ribbon_Unlit", family::RIBBON_UNLIT, Port::Graph, [4, 8, 9, 5]),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_PanningMesh", family::PANMESH, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_Warp", family::WARP, Port::Graph, NO_PICK),
    // --- Graph ports (earlier passes, their own families) ---
    m("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_Bubble", family::BUBBLE, Port::Graph, NO_PICK),
    m("/Game/VFX/Particles/Magic/Protego/VFX_M_ProtegoShield_WaveLines", family::WAVES, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_AOE_Blast_01", family::AOE, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/VFX_MM_Radial_Blur_Refract_Glow", family::RGLOW, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_CandleFlame", family::FLASH, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/VFX_MM_LightShaft_AngleFade", family::LIGHTSHAFT, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_Main", family::MAIN, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_FlameModUVBasic", family::FLAME, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_FlameModUVSprite", family::FLAME, Port::Graph, NO_PICK),
    m("/Game/Cinematics/Marketing/MKT_Random_DragonFire/VFX/VFX_MM_FireFlipbook_CIN_Dragon_", family::FIREFB, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_Smoke_FakeLitBloomEA", family::SMOKEFAKE, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/VFX_MM_SmokeAndFire_Lit", family::SMOKEFIRE, Port::Graph, NO_PICK),
    // --- Shared families ---
    m("/Game/VFX/MasterMaterials/Base_Mat/PM_WispyVapor_Ribbon_Flippendo_A", family::WISPY2, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Base_Mat/PM_WispyVapor_Ribbon_darin_Niagara", family::WISPY2, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_AncMag_GooSwirl", family::GOO, Port::Graph, NO_PICK),
    m("/Game/VFX/Niagara/AncientMagic/Burst/VFX_MM_AncMag_ShockRingA", family::SHOCKRING, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_Ice_Deep", family::ICEDEEP, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/VFX_MM_AshParticle", family::ASH, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_BasicMRO_DitherDissolve", family::MRO, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_BasicMRO_Masked", family::MRO, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_BasicMRO_Masked_EmisAdapt", family::MRO, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_Debris", family::DEBRIS, Port::Graph, NO_PICK),
    m("/Game/VFX/Particles/Magic/Glacius/VFX_MM_IceChunks", family::ICECHUNK, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/TEST/VFX_MM_VertColorOnly", family::VERTCOL, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_FlashAndGlow_Master", family::LENSFLARE, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/VFX_MM_Flash_Soften", family::FLASHSOFT, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_LensFlare_Master", family::LENSFLARE, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/VFX_MM_LensFlare_Master_v02", family::LENSFLARE, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/VFX_M_Lensflare_TB_Soft", family::LFTB, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_Shockwave", family::SHOCKWAVE, Port::Graph, [4, 5, 6, ONE]),
    m("/Game/VFX/MasterMaterials/Particles/VFX_M_BasicGlow", family::GLOWPORT, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Base_Mat/VFX_M_radial_ramp", family::GLOWPORT, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_Metaball", family::METABALL, Port::Graph, [4, 5, 15, ONE]),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_GlowSharp", family::GLOWSHARP2, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/VFX_MM_Specks_Cheap", family::SPECKS, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_Ribbon_Lit", family::RIBBONLIT, Port::Graph, [4, ONE, ONE, ONE]),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_Ribbon_Zap_Adv", family::ZAP, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_Panning", family::PANNING, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_SplineThicken_Pan", family::SPLINE, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Mesh/VFX_MM_Swipe", family::SWIPE, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_Refraction", family::REFRACT, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_Ribbon_Refraction", family::RIBBONREFR, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_RadialBlur3D", family::RB3D, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/VFX_MM_RadialBlurShockwave", family::RBSHOCK, Port::Graph, [4, 8, ONE, ONE]),
    m("/Game/VFX/MasterMaterials/VFX_MM_RadialBlur_Distortion", family::REFRACT, Port::Graph, NO_PICK),
    // Graph: Opacity 0, no emissive; only HL's wMotion (velocity motion blur) output, not ported.
    m("/Game/VFX/MasterMaterials/VFX_MM_MotionBlur_Velocity", family::DISTORT, Port::Hidden, NO_PICK),
    m("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_TangentSpaceBlur", family::TSBLUR, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/VFX_MM_Radial_Blur_Refract_Depth_Glow", family::RBDGLOW, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_SnowLit_Masked", family::SNOWLIT, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_ambient_lit", family::LITPORT, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_lit", family::LITPORT, Port::Graph, NO_PICK),
    m("/Game/VFX/World_Events/Announce/DragonFight/VFX_MM_lit_LowDirectionalIntensity", family::LITPORT, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_GroundMist", family::GROUNDMIST, Port::Graph, NO_PICK),
    // --- Reached by the 2026-10-19 stage chains ---
    m("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_Null", family::MAIN, Port::Hidden, NO_PICK),
    // Graph: emissive = particle colour x Emisive_Mult, opacity = DepthFade(particle alpha x
    // texture.r x Opacity_Mult); `render::mat_info` sets the MAIN family up that way.
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_Unlit_NoFade", family::MAIN, Port::Graph, NO_PICK),
    m("/Game/Cinematics/Missions/WET/WET_01/VFX/VFX_MM_RibbonBolt", family::BOLT, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Base_Mat/VFX_MI_Patrificuse_AOE_Whispy_Ring", family::WISPY2, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/Particles/VFX_MM_VolumetricRadialGradient", family::VOLGRAD, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/VFX_MM_SubUV_Masked_Geo", family::SUBUVGEO, Port::Graph, NO_PICK),
    m("/Game/VFX/MasterMaterials/VFX_M_Spark_VelocityLerp", family::SPARK, Port::Graph, NO_PICK),
    m("/Game/VFX/ParticleMaterials/Base_Mat/PM_Darkener_01", family::DARKENER, Port::Graph, NO_PICK),
];

/// `OPENHL_SPELLMAT=legacy`: every master through the pre-2026-10-19 name-substring families
/// (no graph ports, no path mapping; `VFX_MM_Warp` hidden again).
pub fn legacy() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPELLMAT").is_ok_and(|v| v.trim().eq_ignore_ascii_case("legacy")))
}

/// The census entry for a master package path (any `.Object` suffix ignored, case-insensitive).
pub fn lookup(path: &str) -> Option<&'static Master> {
    let path = path.split('.').next().unwrap_or(path);
    MASTERS.iter().find(|m| m.path.eq_ignore_ascii_case(path))
}

/// The family a graph port belongs to (`spellvfx.wgsl` families 14-17, `ports.wgsl` 18+).
pub const fn is_graph_family(f: u32) -> bool {
    f >= family::ULTRA && f <= family::LAST
}

/// Picks `dynb` from the particle's dynamic-parameter slots 1-3 (`slots[k]` = slot k + 1, `None`
/// when the renderer has no binding: UE then reads 1).
pub fn pick(dyn_pick: &[u8; 4], slots: &[Option<[f32; 4]>; 3]) -> [f32; 4] {
    let ch = |c: u8| -> f32 {
        if c == ONE || !(4..16).contains(&c) {
            return 1.0;
        }
        slots[(c / 4 - 1) as usize].map_or(1.0, |s| s[(c % 4) as usize])
    };
    [ch(dyn_pick[0]), ch(dyn_pick[1]), ch(dyn_pick[2]), ch(dyn_pick[3])]
}

/// UE's unbound dynamic-parameter vector (the `DynamicParameter` expression's own default).
pub const DYN_ONE: [f32; 4] = [1.0; 4];

/// Each census master's `DynamicParameter` expression defaults, per slot 0-3 (Creator Kit graphs,
/// every switch combination its spell instances use; no master has two different defaults on one
/// slot; spellpass materials protocol 2026-10-28). UE's material reads this default for a slot the
/// emitter doesn't write (`MaterialTemplate.ush` `GetDynamicParameter`: `DynamicParameterValidMask`),
/// not 1: 211 of 1240 spell renderers read such a slot on a channel whose default isn't 1.
/// Masters not listed read [`DYN_ONE`] everywhere.
const DYN_DEFAULTS: &[(&str, [[f32; 4]; 4])] = {
    const O: [f32; 4] = DYN_ONE;
    &[
        ("VFX_MM_AncMag_GooSwirl", [[0.5, 1.0, 1.0, 1.0], O, [0.0, 1.0, 0.0, 1.0], O]),
        ("VFX_MM_BasicMRO_DitherDissolve", [[0.0, 1.0, 0.0, 0.0], [1.0, 1.0, 0.0, 0.0], O, O]),
        ("VFX_MM_BasicMRO_Masked", [[0.0, 1.0, 0.0, 0.0], O, O, O]),
        ("VFX_MM_BasicMRO_Masked_EmisAdapt", [[0.0, 1.0, 0.0, 0.0], O, O, O]),
        ("VFX_MM_Debris", [[0.0; 4], O, O, O]),
        ("VFX_MM_FlameModUVBasic", [[0.0; 4], O, O, O]),
        ("VFX_MM_FlameModUVSprite", [[0.0; 4], O, O, O]),
        ("VFX_MM_IceChunks", [[0.0, 0.0, -1.0, 1.0], O, O, O]),
        ("VFX_MM_LensFlare_Master", [[1.0, 0.0, 0.0, 0.0], O, O, O]),
        ("VFX_MM_LensFlare_Master_v02", [[1.0, 1.3, 0.0, 1.0], O, O, O]),
        ("VFX_MM_Panning", [[0.0, 0.0, 1.0, 1.0], O, O, O]),
        ("VFX_MM_PanningMesh", [[0.0, 0.0, 1.0, 1.0], O, O, O]),
        ("VFX_MM_RadialBlurShockwave", [[1.0, 1.0, 1.0, 0.5], [1.0, 1.0, 1.0, 0.5], [1.0, 1.0, 1.0, 0.5], O]),
        ("VFX_MM_Refraction", [[0.0, 0.0, 1.0, 1.0], O, O, O]),
        ("VFX_MM_RibbonBolt", [[0.0, 1.0, 1.0, 1.0], O, O, O]),
        ("VFX_MM_Ribbon_Unlit", [O, [0.0, 0.0, 1.0, 0.0], [1.0, 1.0, 0.0, 0.0], O]),
        ("VFX_MM_Shockwave", [[0.5, 1.0, 1.0, 1.0], O, O, O]),
        ("VFX_MM_SmokeAndFire_Lit", [[0.0, 1.0, 0.0, 1.0], O, O, O]),
        ("VFX_MM_SplineThicken_Pan", [[0.5, 1.0, 1.0, 1.0], O, O, O]),
        ("VFX_MM_SubUV_Masked_Geo", [[0.0, 1.0, 1.0, 1.0], O, O, O]),
        ("VFX_MM_Swipe", [[0.0, 0.5, 1.0, 1.0], O, O, O]),
        ("VFX_MM_UltraFlare", [[1.0, 1.0, 1.0, 0.0], [1.0, 0.25, 1.0, 0.25], O, O]),
        ("VFX_MM_Warp", [[0.0, 0.0, 1.0, 1.0], O, O, O]),
        ("VFX_MM_ambient_lit", [[1.0, 1.0, 1.0, 0.0], O, O, O]),
    ]
};

/// `OPENHL_SPELLMAT_DYN_DEFAULTS=0`: unwritten dynamic-parameter slots read 1 (the pre-2026-10-28
/// fill) instead of the master's expression default.
pub fn dyn_defaults_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLMAT_DYN_DEFAULTS").is_ok_and(|v| v.trim() == "0"))
}

/// The `DynamicParameter` defaults (slots 0-3) of the master at `path` (package path, any
/// `.Object` suffix): what a slot reads when the emitter doesn't write it. All 1 off the table or
/// with [`dyn_defaults_enabled`] off.
pub fn dyn_defaults(path: &str) -> [[f32; 4]; 4] {
    if !dyn_defaults_enabled() {
        return [DYN_ONE; 4];
    }
    let name = path.split('.').next().unwrap_or(path).rsplit('/').next().unwrap_or(path);
    DYN_DEFAULTS.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map_or([DYN_ONE; 4], |(_, d)| *d)
}

/// [`pick`] with each unwritten slot (`None`) reading the master's default (`defaults[k + 1]`, from
/// [`dyn_defaults`]) instead of 1.
pub fn pick_or(dyn_pick: &[u8; 4], slots: &[Option<[f32; 4]>; 3], defaults: &[[f32; 4]; 4]) -> [f32; 4] {
    let filled = [slots[0].or(Some(defaults[1])), slots[1].or(Some(defaults[2])), slots[2].or(Some(defaults[3]))];
    pick(dyn_pick, &filled)
}

/// Static switch bits, per graph family (must match the `U_*` / `R_*` / `P_*` constants in
/// spellvfx.wgsl).
pub mod sw {
    pub const U_TWO_COLORS: u32 = 1;
    pub const U_USE_MASK: u32 = 2;
    pub const U_USE_TEXTURE: u32 = 4;
    pub const U_TEX_POLAR: u32 = 8;
    pub const U_MASK_POLAR: u32 = 16;
    pub const U_WARP_MASK: u32 = 32;
    pub const U_WIPE: u32 = 64;
    pub const U_TEX_INSTEAD_SQUARE: u32 = 128;
    pub const U_SQUARE_FALLBACK: u32 = 256;
    pub const U_EROSION: u32 = 512;
    pub const U_ANGLE_FADE: u32 = 1024;

    pub const R_UV2: u32 = 1;
    pub const R_CUSTOM_TILING: u32 = 2;
    pub const R_ROTATE: u32 = 4;
    pub const R_MOD_UV: u32 = 8;
    pub const R_SECOND: u32 = 16;
    pub const R_MUL_SECOND: u32 = 32;
    pub const R_DYN_COLOR: u32 = 64;
    pub const R_MIDDLE_BAND: u32 = 128;
    pub const R_ADV_MASK: u32 = 256;
    pub const R_TEX_COLOR: u32 = 512;
    pub const R_EMISSIVE: u32 = 1024;
    pub const R_FRESNEL_OPACITY: u32 = 2048;
    pub const R_U_MASK: u32 = 4096;
    pub const R_FRESNEL_INVERT: u32 = 8192;
    pub const R_FRESNEL_CHEAP: u32 = 16384;
    /// "Use World Position Offset": the WPO Texture (tangent normal map) x WPO Strength x slot 1 g.
    pub const R_WPO: u32 = 32768;

    pub const P_PANNING: u32 = 1;
    pub const P_UV_DISTORT: u32 = 2;
    pub const P_DUAL: u32 = 4;
    pub const P_USE_MASK: u32 = 8;
    pub const P_FRESNEL: u32 = 16;
    pub const P_TWO_SIDED_FRESNEL: u32 = 32;
    pub const P_COLOR_REMAP: u32 = 64;
    pub const P_EROSION: u32 = 128;
    pub const P_EMISSIVE: u32 = 256;
    /// PanningMesh "UseWorldPositionOffset": lerp(-1, 1, WPOTexture.g) x WPO x the vertex normal.
    pub const P_WPO: u32 = 512;
}

/// What a graph port contributes to `MatInfo`.
#[derive(Clone, Debug, Default)]
pub struct GraphMat {
    pub g: [Vec4; super::G_SLOTS],
    pub textures: [Option<String>; 4],
    pub remap_min: Vec4,
    pub remap_max: Vec4,
    /// MF_Near_Camera_Fade in the graph: (start cm, distance cm, on).
    pub near_cam: Option<(f32, f32)>,
    /// Reads the scene behind it (the refraction / radial-blur ports: Bevy's transmissive phase).
    pub distort: bool,
    /// The lens-flare masters' per-particle CPU terms (`MF_LensFlare(_v02)`: opacity and the
    /// world-position offset), [`super::ports::Flare`].
    pub flare: Option<super::ports::Flare>,
    /// A sprite shrink to at most this fraction of the screen (`VFX_MM_GlowSharp` UseMaxScreenSize).
    pub max_screen: Option<f32>,
    /// The pipeline's blend instead of the chain's (masters with no BlendMode in their render
    /// properties, or masked lit ports).
    pub blend: Option<&'static str>,
    /// CPU sprite terms of the third-pass ports ([`super::ports3::CpuExtra`]).
    pub size_wpo: Option<[f32; 3]>,
    pub speed_dynb: bool,
    /// `VFX_MM_UltraFlare`'s world-position offset: every vertex moves toward the camera by
    /// ParticleSize.x x this ("Camera Offset Relative to Particle Size").
    pub cam_offset: Option<f32>,
    /// The port's master is lit (BaseColor under the scene's lights in `finish`).
    pub lit: bool,
    /// A `CurveAtlasRowParameter` the port samples: (atlas package, row); `render::graph_mat_info`
    /// reads the row's curve from the install into `g[8..16]` ([`super::ports::CURVE_SLOTS`] samples).
    pub curve_row: Option<(&'static str, usize)>,
    /// The ribbon builder's thickening (`VFX_MM_SplineThicken_Pan`'s `SplineThicken` world-position
    /// offset): (Width Min cm, Width Max cm, Use Vert Color for Thickness).
    pub thicken: Option<[f32; 3]>,
}

/// Parameter lookups on a decoded material instance, with the master's defaults.
pub(super) struct Vals<'a>(pub(super) &'a Material);

impl Vals<'_> {
    pub(super) fn s(&self, n: &str, d: f32) -> f32 {
        self.0.scalars.iter().find(|s| s.0.eq_ignore_ascii_case(n)).map_or(d, |s| s.1)
    }
    pub(super) fn v(&self, n: &str, d: [f32; 4]) -> Vec4 {
        Vec4::from(self.0.vectors.iter().find(|s| s.0.eq_ignore_ascii_case(n)).map_or(d, |s| s.1))
    }
    pub(super) fn b(&self, n: &str, d: bool) -> bool {
        self.0.switches.iter().find(|s| s.0.eq_ignore_ascii_case(n)).map_or(d, |s| s.1)
    }
    /// The instance's texture parameter, else the master's own default (a referenced texture
    /// whose name contains `default`).
    pub(super) fn t(&self, n: &str, default: &str) -> Option<String> {
        self.0.textures.iter().find(|s| s.0.eq_ignore_ascii_case(n)).and_then(|s| s.1.clone()).or_else(|| {
            let want = default.to_ascii_lowercase();
            (!want.is_empty()).then(|| self.0.chain.iter().flat_map(|c| c.referenced_textures.iter()).find(|t| t.to_ascii_lowercase().rsplit('/').next().is_some_and(|x| x == want)).cloned()).flatten()
        })
    }
    /// [`Self::t`], else the master's own texture by its full package path (a non-parameter
    /// `TextureSample` the kit dump resolves; used when the cooked instance's referenced-texture
    /// list doesn't carry it).
    pub(super) fn t_or(&self, n: &str, path: &str) -> Option<String> {
        self.t(n, path.rsplit('/').next().unwrap_or(path)).or_else(|| Some(path.to_owned()))
    }
    pub(super) fn bits(&self, list: &[(&str, bool, u32)]) -> f32 {
        list.iter().filter(|(n, d, _)| self.b(n, *d)).fold(0u32, |a, (_, _, bit)| a | bit) as f32
    }
}

/// The graph parameters of a family-14..17 master (`fam`) for one decoded instance.
pub fn graph_mat(fam: u32, m: &Material) -> GraphMat {
    let x = Vals(m);
    let mut o = GraphMat { remap_min: Vec4::ZERO, remap_max: Vec4::ONE, ..Default::default() };
    match fam {
        family::ULTRA => {
            use sw::*;
            let s = |n: &str, d: f32| x.s(n, d);
            o.g[0] = Vec4::new(s("ShrinkFlare", 1.0), s("Tile U", 1.0), s("Tile V", 0.3), s("Pan U", 0.0));
            o.g[1] = Vec4::new(s("Pan V", 0.25), s("SpiralU", 0.0), s("SpiralV (Whole Numbers)", 0.0), s("Randomize Texture", 1.0));
            o.g[2] = Vec4::new(s("Texture RGB Strength", 0.5), s("Mask RGB Strength", 1.0), s("Texture Alpha Strength", 1.0), s("Texture Bias", 0.0));
            o.g[3] = x.v("Texture Channels", [0.3, 0.55, 0.15, 0.0]);
            o.g[4] = x.v("Mask Channels", [0.3, 0.4, 0.3, 0.0]);
            o.g[5] = Vec4::new(s("Mask Bias", 0.0), s("CenterFillBrightness", 1.0), s("Color Bias", -1.0), s("AlphaMin", 0.0));
            o.g[6] = Vec4::new(s("AlphaSoft", 0.5), s("AlphaBias", 0.0), s("Edge Mask Multiplyer", 1.0), s("FadeSensitivity (optional) (S)", 1.0));
            o.g[7] = Vec4::new(s("Camera Distance", 150.0), s("FadeDistanceEdge", 50.0), s("FadeDistanceCenter", 5.0), s("TextureUVBias", 0.0));
            o.g[8] = Vec4::new(s("Rotation Angle (0-1) (W)", 0.0), s("Rotation Angle (0-1) (AE)", 0.0), s("Tiling U (AE)", 1.0), s("Tiling V (AE)", 1.0));
            let bits = x.bits(&[
                ("TwoColors", true, U_TWO_COLORS),
                ("Use Mask Texture", false, U_USE_MASK),
                ("Use Texture", true, U_USE_TEXTURE),
                ("Texture Polar Coords", true, U_TEX_POLAR),
                ("Mask Polar Coords", false, U_MASK_POLAR),
                ("Warp Mask", false, U_WARP_MASK),
                ("Use Wipe", false, U_WIPE),
                ("Use Texture Insted Of Square Fallback", false, U_TEX_INSTEAD_SQUARE),
                ("Square Fallback Mask", false, U_SQUARE_FALLBACK),
                ("Use Alpha Erosion", false, U_EROSION),
                ("Use Angle Baied Fade", false, U_ANGLE_FADE),
            ]);
            o.g[9] = Vec4::new(s("Speed U (AE)", 0.0), s("Speed V (AE)", 0.0), bits, s("Warp Strength", -1.0));
            let b = bits as u32;
            o.remap_min = x.v("FlareColorEdge", [0.25, 0.5, 2.0, 1.0]);
            o.remap_max = x.v("FlareColorCenter", [10.0, 5.0, 1.0, 1.0]);
            o.textures[0] = (b & U_USE_TEXTURE != 0).then(|| x.t("Texture", "VFX_T_Noise_Anisotropic2_height_D")).flatten();
            o.textures[1] = if b & U_USE_MASK != 0 { x.t("Mask Texture", "VFX_T_FlareWisp_D") } else if b & U_EROSION != 0 { x.t("Erosion Texture", "VFX_T_SwirlNoise_05_D") } else { None };
            o.textures[2] = (b & U_TEX_INSTEAD_SQUARE != 0).then(|| x.t("Edge Mask", "VFX_T_ThinTop_Gradiant_D")).flatten();
            o.textures[3] = (b & U_TEX_INSTEAD_SQUARE != 0 && b & U_WIPE != 0).then(|| x.t("Wipe Texture", "VFX_T_Gradient03_D")).flatten();
            o.cam_offset = Some(s("Camera Offset Relative to Particle Size", 0.1));
        }
        family::RIBBON_UNLIT => {
            use sw::*;
            let s = |n: &str, d: f32| x.s(n, d);
            o.g[0] = Vec4::new(s("RibbonTiling U", 1.0), s("RibbonTiling V", 1.0), s("RibbonSpeed U", 0.0), s("RibbonSpeed V", 0.0));
            o.g[1] = Vec4::new(s("RibbonTiling U 2", 1.0), s("RibbonTiling V 2", 1.0), s("RibbonSpeed U 2", 0.0), s("RibbonSpeed V 2", 0.0));
            o.g[2] = Vec4::new(s("CustomTilingDistance", 100.0), s("Rotation Angle (0-1) (S)", 0.0), s("Rotation Angle (0-1) Texture 2", 0.0), s("Emissive Amount", 1.0));
            let rot = x.v("Rot Offset", [0.5, 0.5, 0.0, 1.0]);
            o.g[3] = Vec4::new(rot.x, rot.y, s("Mask Power", 1.0), s("Exp", 1.502_72));
            // MF_ModUV_Macro / VFX_MF_ModUV.
            o.g[4] = Vec4::new(s("Mod UV Tiling U (S)", 0.290_476), s("Mod UV Tiling V (S)", 0.271_429), s("Mod UV Speed U (S)", 0.1), s("Mod UV Speed V (S)", 1.0));
            o.g[5] = Vec4::new(s("Mod UV Strength", 0.038_095), s("Swizzle U and V (0-1)", 0.0), s("Scale Strength U (S)", 1.0), s("Scale Strength V (S)", 1.0));
            o.g[6] = Vec4::new(s("Ribbon Mask Center U (S)", 0.5), s("Ribbon Mask Center V (S)", 0.5), s("Ribbon Mask Width U (S)", 1.0), s("Ribbon Mask Width V (S)", 0.0));
            o.g[7] = Vec4::new(s("Ribbon Mask Softness Exp (S)", 2.0), s("Mid Band Intensity Exp (S)", 1.0), s("Mid Band Opacity", 1.0), s("Angle Baised Fade", 0.0));
            o.g[8] = Vec4::new(s("Mid Band Center U (S)", 0.5), s("Mid Band Center V (S)", 0.5), s("Mid Band Width U (S)", 1.0), s("Mid Band Width V (S)", 0.0));
            let bits = x.bits(&[
                ("UV2", false, R_UV2),
                ("UseCustomTiling", false, R_CUSTOM_TILING),
                ("Rotate texture", false, R_ROTATE),
                ("Use Mod UV's", false, R_MOD_UV),
                ("Use Second Texture", true, R_SECOND),
                ("MultiplySecondTexture", false, R_MUL_SECOND),
                ("Dynamic Param Color Channel", false, R_DYN_COLOR),
                ("Middle Band", false, R_MIDDLE_BAND),
                ("Use Advanced Ribbon Mask", false, R_ADV_MASK),
                ("Use Texture For Color", true, R_TEX_COLOR),
                ("Use Emissive", true, R_EMISSIVE),
                ("Use Fresnel Opacity", false, R_FRESNEL_OPACITY),
                ("Use U Mask", false, R_U_MASK),
                ("Invert Fresnel (B)", true, R_FRESNEL_INVERT),
                ("Use Cheap contrast (B)", true, R_FRESNEL_CHEAP),
                ("Use World Position Offset", false, R_WPO),
            ]);
            o.g[9] = Vec4::new(s("Power (S)", 1.0), s("Cheap contrast dark (S)", 0.0), s("Cheap contrast bright (S)", 1.0), 0.0);
            o.g[10] = x.v("TextureChannel", [0.0, 1.0, 0.0, 0.0]);
            o.g[11] = Vec4::new(bits, s("FadeDistance", 50.0), 0.0, 0.0);
            let b = bits as u32;
            o.textures[0] = x.t("RibbonTexture 1", "VFX_T_Noise04_D");
            o.textures[1] = (b & R_SECOND != 0).then(|| x.t("RibbonTexture 2", "VFX_T_Noise04_D")).flatten();
            o.textures[2] = (b & R_MOD_UV != 0).then(|| x.t("ModUV Texture", "VFX_T_RibbonOffset_N")).flatten();
            o.near_cam = Some((s("Near Camera Fade Start Offset", 32.0), s("Near Camera Fade Distance", 256.0)));
            // The world-position offset (vertex shader `vfx_wpo`): WPO Texture in slot 3.
            o.g[12] = Vec4::new(s("WPO Tiling U (S)", 1.0), s("WPO Tiling V (S)", 1.0), s("WPO Speed U (S)", -0.933_334), s("WPO Speed V (S)", 0.180_952));
            o.g[13] = Vec4::new(s("WPO  Strength", 8.0), 0.0, 0.0, 0.0);
            if b & R_WPO != 0 {
                o.textures[3] = x.t("WPO Texture", "VFX_T_RibbonOffset_N");
            }
        }
        family::PANMESH => {
            use sw::*;
            let s = |n: &str, d: f32| x.s(n, d);
            o.g[0] = Vec4::new(s("TextureTileX", 1.0), s("TextureTileY", 1.0), s("TexturePanX", 0.0), s("TexturePanY", 0.2));
            o.g[1] = Vec4::new(s("Texture2TileX", 1.0), s("Texture2TileY", 1.0), s("Texture2PanX", 0.0), s("Texture2PanY", 0.095_238));
            o.g[2] = Vec4::new(s("DistortionTileX", 1.0), s("DistortionTileY", 1.0), s("DistortionPanX", 0.0), s("DistortionPanY", 0.2));
            o.g[3] = Vec4::new(s("DistortionStrengthMin", 0.1), s("DistortionStrengthMax", 0.2), s("Mask Distortion Edge", 0.0), s("MaskPower", 4.0));
            o.g[4] = Vec4::new(s("MaskStrength", 0.0), s("FresnelExponent", 0.5), s("FresnelMultiply", 2.0), s("Alpha Contrast", 1.0));
            let bits = x.bits(&[
                ("Panning", true, P_PANNING),
                ("UVDistortion", false, P_UV_DISTORT),
                ("Dual Texture Panning", false, P_DUAL),
                ("UseMaskTexture", false, P_USE_MASK),
                ("Fresnel", false, P_FRESNEL),
                ("Two-Sided Fresnel", false, P_TWO_SIDED_FRESNEL),
                ("Color Remapping", true, P_COLOR_REMAP),
                ("UseWorldPositionOffset", false, P_WPO),
            ]);
            o.g[5] = Vec4::new(s("Alpha", 1.0), s("FadeDistance", 20.0), bits, 0.0);
            o.g[6] = x.v("AlphaChannel", [0.0, 1.0, 0.0, 0.0]);
            o.g[7] = x.v("MaskChannel", [0.0, 1.0, 0.0, 0.0]);
            o.remap_min = x.v("Remap BaseColor Min", [0.0, 0.0, 0.0, 0.0]);
            o.remap_max = x.v("Remap BaseColor Max", [1.0, 1.0, 1.0, 0.0]);
            let b = bits as u32;
            o.textures[0] = x.t("Texture", "VFX_T_Wisps_2_D");
            o.textures[1] = (b & P_DUAL != 0).then(|| x.t("Texture2", "VFX_T_Wisps_2_D")).flatten();
            o.textures[2] = (b & P_USE_MASK != 0).then(|| x.t("Mask", "VFX_T_Circle_LerpMask_D")).flatten();
            o.textures[3] = (b & P_UV_DISTORT != 0).then(|| x.t("DistortionTexture", "VFX_T_RibbonOffset_N")).flatten();
            o.near_cam = Some((s("Near Camera Fade Start Offset", 32.0), s("Near Camera Fade Distance", 256.0)));
            // The WPO texture takes a free slot (1 without the second texture, else 2 without the mask).
            if b & P_WPO != 0 {
                let slot = if o.textures[1].is_none() { 1 } else if o.textures[2].is_none() { 2 } else { 0 };
                o.g[8] = Vec4::new(s("WPOTextureTileX", 1.0), s("WPOTextureTileY", 1.0), s("WPOTexturePanX", 0.0), s("WPOTexturePanY", 0.5));
                o.g[9] = Vec4::new(s("WPO", 20.0), slot as f32, 0.0, 0.0);
                if slot > 0 {
                    o.textures[slot] = x.t("WPOTexture", "VFX_T_Noise04_D");
                }
            }
        }
        family::WARP => {
            use sw::*;
            let s = |n: &str, d: f32| x.s(n, d);
            o.g[0] = Vec4::new(s("TextureTileX", 1.0), s("TextureTileY", 1.0), s("TexturePanX", 0.0), s("TexturePanY", 0.25));
            o.g[2] = Vec4::new(s("DistortionTileX", 1.0), s("DistortionTileY", 1.0), s("DistortionPanX", 0.0), s("DistortionPanY", 0.2));
            o.g[3] = Vec4::new(s("DistortionStrengthMin", 0.1), s("DistortionStrengthMax", 0.2), s("Mask Distortion Edge", 0.0), s("MaskStrength", 0.0));
            o.g[4] = Vec4::new(s("Alpha Contrast", 0.0), s("Alpha Min", 0.1), s("Alpha Softness", 0.25), s("FadeDistance", 50.0));
            let bits = x.bits(&[("Panning", false, P_PANNING), ("UseMaskTexture", false, P_USE_MASK), ("Use Alpha Erosion", false, P_EROSION), ("Color Remapping", true, P_COLOR_REMAP), ("UseEmissive", true, P_EMISSIVE)]);
            o.g[5] = Vec4::new(1.0, 0.0, bits, 0.0);
            o.g[6] = x.v("AlphaChannel", [0.0, 0.0, 0.0, 1.0]);
            o.g[7] = x.v("MaskChannel", [0.0, 1.0, 0.0, 0.0]);
            o.remap_min = x.v("Remap BaseColor Min", [0.0, 0.0, 0.0, 0.0]);
            o.remap_max = x.v("Remap BaseColor Max", [1.0, 1.0, 1.0, 0.0]);
            let b = bits as u32;
            o.textures[0] = x.t("Texture", "VFX_T_Wisps_D");
            o.textures[1] = (b & P_USE_MASK != 0).then(|| x.t("Mask", "VFX_T_Circle_LerpMask_D")).flatten();
            o.textures[3] = x.t("DistortionTexture", "VFX_T_RibbonOffset_N");
            o.near_cam = Some((s("Near Camera Fade Start Offset", 32.0), s("Near Camera Fade Distance", 256.0)));
        }
        _ => {
            if !super::ports3::graph_mat(fam, &x, &mut o) {
                super::ports::graph_mat(fam, &x, &mut o)
            }
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use hlassets::decode::material::ChainEntry;

    fn inst(master: &str, scalars: &[(&str, f32)], switches: &[(&str, bool)], textures: &[(&str, &str)], referenced: &[&str]) -> Material {
        Material {
            path: "/Game/Test/MI".into(),
            chain: vec![ChainEntry { path: master.into(), name: master.rsplit('/').next().unwrap_or("").into(), referenced_textures: referenced.iter().map(|s| s.to_string()).collect(), ..Default::default() }],
            scalars: scalars.iter().map(|(n, v)| (n.to_string(), *v, String::new())).collect(),
            switches: switches.iter().map(|(n, v)| (n.to_string(), *v, String::new())).collect(),
            textures: textures.iter().map(|(n, v)| (n.to_string(), Some(v.to_string()), String::new())).collect(),
            ..Default::default()
        }
    }

    /// Unwritten dynamic slots read the master's expression defaults (kit graphs), not 1.
    #[test]
    fn unwritten_dynamic_slots_read_the_graph_default() {
        let d = dyn_defaults("/Game/VFX/MasterMaterials/Base_Mat/VFX_MM_Shockwave.VFX_MM_Shockwave");
        assert_eq!(d[0], [0.5, 1.0, 1.0, 1.0], "WipePosition 0.5");
        assert_eq!(dyn_defaults("/Game/VFX/Particles/Magic/Glacius/VFX_MM_IceChunks")[0], [0.0, 0.0, -1.0, 1.0], "IcicleScale 0");
        assert_eq!(dyn_defaults("/Game/VFX/MasterMaterials/Particles/VFX_MM_Main"), [DYN_ONE; 4]);
        // Ribbon_Unlit picks (slot 1 r, slot 2 r, slot 2 g, slot 1 g): unwritten = (0, 1, 1, 0).
        let ru = lookup("/Game/VFX/MasterMaterials/Particles/VFX_MM_Ribbon_Unlit").expect("census");
        let dd = dyn_defaults(ru.path);
        assert_eq!(pick_or(&ru.dyn_pick, &[None, None, None], &dd), [0.0, 1.0, 1.0, 0.0]);
        assert_eq!(pick_or(&ru.dyn_pick, &[Some([0.3, 0.4, 0.0, 0.0]), None, None], &dd), [0.3, 1.0, 1.0, 0.4], "a written slot wins");
        // UltraFlare's slot 1 (Wipe Amount, Wipe Sharpen, -, Alpha Erosion Sharpen) = (1, 0.25, 0.25).
        let uf = lookup("/Game/VFX/MasterMaterials/Particles/VFX_MM_UltraFlare").expect("census");
        assert_eq!(pick_or(&uf.dyn_pick, &[None, None, None], &dyn_defaults(uf.path)), [1.0, 0.25, 0.25, 1.0]);
        // Every table entry names a census master.
        for (n, _) in DYN_DEFAULTS {
            assert!(MASTERS.iter().any(|m| m.path.rsplit('/').next() == Some(*n)), "{n}");
        }
    }

    #[test]
    fn census_has_65_distinct_masters() {
        assert_eq!(MASTERS.len(), 65);
        let mut paths: Vec<String> = MASTERS.iter().map(|m| m.path.to_ascii_lowercase()).collect();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), 65, "duplicate master path");
        assert!(MASTERS.iter().all(|m| m.path.starts_with("/Game/")));
    }

    #[test]
    fn lookup_is_exact_path_not_substring() {
        let u = lookup("/Game/VFX/MasterMaterials/Particles/VFX_MM_UltraFlare.VFX_MM_UltraFlare").expect("ultraflare");
        assert_eq!(u.family, family::ULTRA);
        assert_eq!(lookup("/game/vfx/masterMaterials/particles/vfx_mm_ultraflare").map(|m| m.family), Some(family::ULTRA));
        // Same name elsewhere, or a name containing a census name: not a census master.
        assert!(lookup("/Game/Other/VFX_MM_UltraFlare").is_none());
        assert!(lookup("/Game/VFX/MasterMaterials/Particles/VFX_MM_UltraFlare_Copy").is_none());
        assert_eq!(lookup("/Game/VFX/MasterMaterials/Particles/VFX_MM_Ribbon_Unlit").map(|m| m.family), Some(family::RIBBON_UNLIT));
        assert_eq!(lookup("/Game/VFX/MasterMaterials/Particles/VFX_MM_Ribbon_Lit").map(|m| m.family), Some(family::RIBBONLIT));
    }

    #[test]
    fn legacy_family_matches_census_except_graph_ports() {
        // Every `Family` row keeps the family the substring classifier gave it; only the new graph
        // ports moved.
        for m in MASTERS {
            let name = m.path.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
            let legacy = super::super::legacy_family(&name, false);
            if m.port == Port::Hidden {
                continue;
            } else if is_graph_family(m.family) {
                assert_ne!(legacy, m.family, "{}", m.path);
            } else if name == "vfx_mm_unlit_nofade" {
                // "lit_" in its name made it a lit master; it is unlit.
                assert_eq!((legacy, m.family), (family::LIT, family::MAIN));
            } else {
                assert_eq!(legacy, m.family, "{} drifted from its legacy family", m.path);
            }
        }
    }

    #[test]
    fn dyn_pick_reads_slots_and_defaults_to_one() {
        let slots = [Some([0.1, 0.2, 0.3, 0.4]), Some([1.1, 1.2, 1.3, 1.4]), None];
        assert_eq!(pick(&[4, 5, 7, ONE], &slots), [0.1, 0.2, 0.4, 1.0]);
        assert_eq!(pick(&[8, 9, 12, 0], &slots), [1.1, 1.2, 1.0, 1.0]);
        assert_eq!(pick(&NO_PICK, &slots), [1.0; 4]);
        let ultra = lookup("/Game/VFX/MasterMaterials/Particles/VFX_MM_UltraFlare").unwrap();
        // Wipe Amount, Wipe Sharpen, Alpha Erosion Sharpen (slot 1 r, g, a).
        assert_eq!(ultra.dyn_pick, [4, 5, 7, ONE]);
    }

    #[test]
    fn ultraflare_defaults_and_switches() {
        let path = "/Game/VFX/MasterMaterials/Particles/VFX_MM_UltraFlare";
        // Stupefy's flash: the master's defaults (polar noise texture, TwoColors, circle fallback).
        let m = inst(path, &[], &[], &[], &["/Game/VFX/Textures/Noise/VFX_T_Noise_Anisotropic2_height_D", "/Game/VFX/Textures/Flares/VFX_T_FlareWisp_D"]);
        let g = graph_mat(family::ULTRA, &m);
        let bits = g.g[9].z as u32;
        assert_eq!(bits, sw::U_TWO_COLORS | sw::U_USE_TEXTURE | sw::U_TEX_POLAR);
        assert_eq!(g.g[0], Vec4::new(1.0, 1.0, 0.3, 0.0));
        assert_eq!(g.remap_min, Vec4::new(0.25, 0.5, 2.0, 1.0));
        assert_eq!(g.textures[0].as_deref(), Some("/Game/VFX/Textures/Noise/VFX_T_Noise_Anisotropic2_height_D"));
        assert!(g.textures[1].is_none() && g.textures[2].is_none() && g.textures[3].is_none());
        // Incendio's AOE ring: wipe + erosion + edge mask, erosion texture in the mask slot.
        let m = inst(
            path,
            &[("Tile U", 3.0), ("AlphaSoft", 20.0)],
            &[("Use Alpha Erosion", true), ("Use Mask Texture", false), ("Use Texture Insted Of Square Fallback", true), ("Use Wipe", true), ("Texture Polar Coords", false), ("Use Angle Baied Fade", true)],
            &[("Erosion Texture", "/E"), ("Edge Mask", "/Edge"), ("Wipe Texture", "/W"), ("Texture", "/T")],
            &[],
        );
        let g = graph_mat(family::ULTRA, &m);
        let bits = g.g[9].z as u32;
        assert_eq!(bits, sw::U_TWO_COLORS | sw::U_USE_TEXTURE | sw::U_WIPE | sw::U_TEX_INSTEAD_SQUARE | sw::U_EROSION | sw::U_ANGLE_FADE);
        assert_eq!(g.textures, [Some("/T".into()), Some("/E".into()), Some("/Edge".into()), Some("/W".into())]);
        assert_eq!(g.g[0].y, 3.0);
        assert_eq!(g.g[6].x, 20.0);
    }

    #[test]
    fn ribbon_unlit_switches_and_textures() {
        let path = "/Game/VFX/MasterMaterials/Particles/VFX_MM_Ribbon_Unlit";
        // VFX_MI_Ribbon_Flame_Confringo's switches.
        let m = inst(
            path,
            &[("Mod UV Strength", 0.091_429), ("RibbonTiling U 2", 1.906_924)],
            &[("UV2", true), ("Use Texture For Color", false), ("Use Mod UV's", true), ("Use Second Texture", true), ("MultiplySecondTexture", true)],
            &[("ModUV Texture", "/N"), ("RibbonTexture 1", "/A"), ("RibbonTexture 2", "/B")],
            &[],
        );
        let g = graph_mat(family::RIBBON_UNLIT, &m);
        let bits = g.g[11].x as u32;
        assert_eq!(bits, sw::R_UV2 | sw::R_MOD_UV | sw::R_SECOND | sw::R_MUL_SECOND | sw::R_EMISSIVE | sw::R_FRESNEL_INVERT | sw::R_FRESNEL_CHEAP);
        assert_eq!(g.textures[..3], [Some("/A".into()), Some("/B".into()), Some("/N".into())]);
        assert!((g.g[5].x - 0.091_429).abs() < 1e-6);
        assert_eq!(g.g[10], Vec4::new(0.0, 1.0, 0.0, 0.0));
        assert_eq!(g.near_cam, Some((32.0, 256.0)));
        // Second texture off: no texture bound for it.
        let m = inst(path, &[], &[("Use Second Texture", false)], &[("RibbonTexture 2", "/B")], &[]);
        assert!(graph_mat(family::RIBBON_UNLIT, &m).textures[1].is_none());
    }

    #[test]
    fn wpo_switches_take_their_texture_slots() {
        let m = inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_PanningMesh", &[], &[("UseWorldPositionOffset", true)], &[("WPOTexture", "/W")], &[]);
        let g = graph_mat(family::PANMESH, &m);
        assert!(g.g[5].z as u32 & sw::P_WPO != 0);
        assert_eq!((g.g[9].x, g.g[9].y), (20.0, 1.0), "WPO 20 in slot 1");
        assert_eq!(g.textures[1].as_deref(), Some("/W"));
        let m = inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_PanningMesh", &[], &[("UseWorldPositionOffset", true), ("Dual Texture Panning", true)], &[("WPOTexture", "/W"), ("Texture2", "/T2")], &[]);
        let g = graph_mat(family::PANMESH, &m);
        assert_eq!(g.g[9].y, 2.0, "slot 2 when the second texture is used");
        assert_eq!(g.textures[2].as_deref(), Some("/W"));
        let m = inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_Ribbon_Unlit", &[("WPO  Strength", 20.0)], &[("Use World Position Offset", true)], &[("WPO Texture", "/N")], &[]);
        let g = graph_mat(family::RIBBON_UNLIT, &m);
        assert!(g.g[11].x as u32 & sw::R_WPO != 0);
        assert_eq!(g.g[13].x, 20.0);
        assert_eq!(g.textures[3].as_deref(), Some("/N"));
        let g = graph_mat(family::ULTRA, &inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_UltraFlare", &[], &[], &[], &[]));
        assert_eq!(g.cam_offset, Some(0.1));
    }

    #[test]
    fn panning_mesh_and_warp_defaults() {
        let m = inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_PanningMesh", &[], &[], &[], &["/Game/VFX/Textures/VFX_T_Wisps_2_D"]);
        let g = graph_mat(family::PANMESH, &m);
        assert_eq!(g.g[5].z as u32, sw::P_PANNING | sw::P_COLOR_REMAP);
        assert_eq!(g.g[4].w, 1.0);
        assert_eq!(g.textures[0].as_deref(), Some("/Game/VFX/Textures/VFX_T_Wisps_2_D"));
        let m = inst("/Game/VFX/MasterMaterials/Particles/VFX_MM_Warp", &[], &[("Panning", true)], &[("DistortionTexture", "/D")], &[]);
        let g = graph_mat(family::WARP, &m);
        assert_eq!(g.g[5].z as u32, sw::P_PANNING | sw::P_COLOR_REMAP | sw::P_EMISSIVE);
        assert_eq!(g.g[6], Vec4::new(0.0, 0.0, 0.0, 1.0));
        assert_eq!(g.textures[3].as_deref(), Some("/D"));
    }
}
