//! The per-character material: hlmaterial's `StandardMaterial` for the piece
//! (normal / roughness / AO / alpha / shading tweaks) extended with HL's
//! character composites (`avatar.wgsl`): skin + face layers, hair colour, iris
//! colour, cloth swatch regions with dyes. Built from a piece's merged material
//! parameters ([`super::catalog::Params`]).

use bevy::{
    asset::uuid_handle,
    mesh::MeshVertexBufferLayoutRef,
    pbr::{ExtendedMaterial, MaterialExtension, MaterialExtensionKey, MaterialExtensionPipeline},
    prelude::*,
    render::render_resource::{AsBindGroup, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError},
    shader::ShaderRef,
};

/// Characters fall back to the sky's diffuse where no irradiance volume covers them (vendored
/// bevy_pbr `OPENHL_SKY_FALLBACK`, render lead v29). Test-only until proven (review 2026-10-11:
/// no visible effect on the rider repro, untested in caves): off unless `OPENHL_SKY_FALLBACK=1`.
pub fn sky_fallback() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SKY_FALLBACK").is_ok_and(|v| v == "1"))
}

pub type AvatarMaterial = ExtendedMaterial<StandardMaterial, AvatarExt>;

const SHADER: Handle<Shader> = uuid_handle!("7d0f5b2e-3c1a-4e8b-9a6d-2f4c8e1b7a90");

pub const MODE_SKIN: u32 = 1;
pub const MODE_HAIR: u32 = 2;
pub const MODE_EYE: u32 = 3;
pub const MODE_CLOTH: u32 = 4;

/// SKIN layer flags (which layer textures are bound); keep in sync with avatar.wgsl.
pub const F_HAIRCAP: u32 = 1;
pub const F_BROWS: u32 = 2;
pub const F_FRECKLE: u32 = 4;
pub const F_COMPLEXION: u32 = 8;
pub const F_FEATURE: u32 = 16;
pub const F_MAKEUP: u32 = 32;
/// The feature layer also has a diffuse texture (scars 01-03; the rest are mask-only).
pub const F_FEATURE_DIFFUSE: u32 = 64;
/// SKIN: `Skin SRXO` bound raw at t10 (R specular, G roughness, B scatter, A AO).
pub const F_SRXO: u32 = 128;
/// SKIN: MF_Skin's detail set bound: t11 `Detail Normal`, t12 `Detail Roughness`, t13 `Detail Mask`.
pub const F_DETAIL: u32 = 256;
/// SKIN: MF_WrinkleMap's set bound: w0..w3 `Comp_1..4` (expression normal deltas), w4..w7
/// `Comp_Cavity_1..4` (diffuse multipliers, neutral 0.25), w8..w19 the 12 region masks
/// `Mask_01_02_03` .. `Mask_34_35_36` (`T_HUM_Head_mask_*_I`).
pub const F_WRINKLE: u32 = 512;

/// A UE `SubsurfaceProfile` as HL's heads use it (read from the cooked `T_*_SSP` assets; fields an
/// asset leaves alone are UE 4.27's struct defaults: ScatterRadius 1.2 cm, Roughness0 0.75,
/// Roughness1 1.30, LobeMix 0.85).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubsurfaceProfile {
    pub subsurface: [f32; 3],
    pub falloff: [f32; 3],
    pub radius_cm: f32,
    pub roughness0: f32,
    pub roughness1: f32,
    pub lobe_mix: f32,
}

impl SubsurfaceProfile {
    /// The single-lobe roughness factor closest to UE's dual specular (DualSpecularGGX mixes a
    /// lobe at Roughness0 x r with weight LobeMix and one at Roughness1 x r).
    pub fn lobe_factor(&self) -> f32 {
        self.lobe_mix * self.roughness0 + (1.0 - self.lobe_mix) * self.roughness1
    }
}

/// `T_Base_SSP` (MM_Skin's own; Young_F / Adult_F / Adult_M / T3 heads, arms).
pub const SSP_BASE: SubsurfaceProfile = SubsurfaceProfile { subsurface: [0.915, 0.75165, 0.6039], falloff: [1.0, 0.433, 0.37], radius_cm: 1.2, roughness0: 0.75, roughness1: 1.30, lobe_mix: 0.85 };
/// `T_YoungMHead_SSP` (MI_Young_M_Head_Master overrides it).
pub const SSP_YOUNG_M: SubsurfaceProfile = SubsurfaceProfile { subsurface: [0.90625, 0.515875, 0.350966], falloff: [0.708333, 0.158713, 0.116398], radius_cm: 1.2, roughness0: 0.8, roughness1: 1.2, lobe_mix: 0.85 };
/// `T_OldHead_SSP` (MI_Old_M_Head_Master, MI_Old_F_Head_Master).
pub const SSP_OLD: SubsurfaceProfile = SubsurfaceProfile { subsurface: [0.895833, 0.85092, 0.74175], falloff: [0.630208, 0.420139, 0.420139], radius_cm: 0.4, roughness0: 0.9, roughness1: 1.5, lobe_mix: 0.7 };

/// The profile a skin material uses, from the names in its material chain (the exported JSON does
/// not carry `SubsurfaceProfile`; these are the only overrides among HL's human head masters).
pub fn subsurface_profile<'a>(chain: impl IntoIterator<Item = &'a str>) -> SubsurfaceProfile {
    for n in chain {
        let n = n.to_ascii_lowercase();
        if n.contains("young_m_head_master") {
            return SSP_YOUNG_M;
        }
        if n.contains("old_m_head_master") || n.contains("old_f_head_master") {
            return SSP_OLD;
        }
    }
    SSP_BASE
}
/// HAIR: THV mask bound. EYE: iris pattern bound.
pub const F_SECOND: u32 = 1;

/// WP-D character shading features (docs/research/render-gap-analysis.md §2.2; avatar.wgsl).
/// All on by default. A/B toggles: `OPENHL_CHAR_FX=<mask>` sets the whole mask
/// (`OPENHL_CHAR_SHADING=0` = 0), then each named variable `=0` clears its bit:
/// `OPENHL_HAIR_ANISO`, `OPENHL_HAIR_DITHER`, `OPENHL_HAIR_KK`, `OPENHL_EYE_REFRACT`,
/// `OPENHL_EYE_CAUSTIC`, `OPENHL_SKIN_SSS`, `OPENHL_CLOTH_SHEEN`, `OPENHL_EYE_RING` (occlusion ring +
/// pupil size), `OPENHL_EYE_WET` (sclera / iris specular).
pub const FX_HAIR_ANISO: u32 = 1;
pub const FX_HAIR_DITHER: u32 = 2;
pub const FX_HAIR_KK: u32 = 4;
pub const FX_EYE_REFRACT: u32 = 8;
pub const FX_EYE_CAUSTIC: u32 = 16;
pub const FX_SKIN_SSS: u32 = 32;
pub const FX_CLOTH_SHEEN: u32 = 64;
pub const FX_EYE_RING: u32 = 128;
pub const FX_EYE_WET: u32 = 256;
/// SKIN (character-look pass, 2026-10-27; docs/properties/characters.md): MF_Skin's own surface
/// from `Skin SRXO` instead of render::shading's constants: Specular = lerp(Skin Spec Min, Max, R)
/// (UE F0 = 0.08 x spec), Roughness = G x `Skin Roughness Scale` + the pore detail term + `Edge
/// Roughness` x (1 - N.V)^2 (MF_Skin's "Skin PeachFuzz" default), scaled by the subsurface
/// profile's dual-lobe roughness; the scatter amount lerp(Skin Scatter Min, Max, B) drives every
/// SSS term. `OPENHL_SKIN_HL_SURFACE=0` = the old constants (reflectance 0.42, roughness >= 0.5,
/// SSS strength 1 everywhere).
pub const FX_SKIN_HL_SURFACE: u32 = 16384;
/// SKIN: MF_Skin's micro detail normal (`Detail Normal` T_Skin_N at UV x `Detail Scale` 15,
/// strength `Detail Mask` (pore mask) G x `Detail Amount` 0.6, blended over the skin normal).
/// `OPENHL_SKIN_DETAIL_NORMAL=0` = off.
pub const FX_SKIN_DETAIL_N: u32 = 32768;
/// SKIN: subsurface scattering for EVERY light (sun, local lights, probes, sky), not just the sun:
/// the scattered share of the albedo (scatter amount x the profile's FalloffColor, per channel) is
/// lit with the geometric normal (the screen-space SSS blur HL runs on SubsurfaceProfile pixels
/// removes sub-centimetre normal detail from diffuse light, red the most); the rest and all of the
/// specular keep the detailed normal. `OPENHL_SKIN_SSS_ALL=0` = off (sun-only wrap, as before).
pub const FX_SKIN_SSS_ALL: u32 = 65536;
/// SKIN: HL's expression wrinkle maps (MF_Skin `Use Wrinkle Maps`, the head MI's `Enable Wrinkle
/// Map`): the face's FACS morph weights drive 36 region masks into four expression normal / cavity
/// sets (`appearance::wrinkle`, formulas from the kit graphs MF_WrinklePram / MF_WrinkleCompute).
/// `OPENHL_SKIN_WRINKLES=0` = off (no creases when the face moves, as before).
pub const FX_SKIN_WRINKLE: u32 = 131072;
/// HAIR: MM_HairSheet's own parameters the shader ignored: `EdgeMaskMin` (cards seen edge-on fade to
/// the THV edge channel, unless the MI keeps `SimpleHair`) and `Dye Roughness` (dyed strands).
/// `OPENHL_HAIR_HL_PARAMS=0` = off.
pub const FX_HAIR_HL_PARAMS: u32 = 262144;
/// Every default-on feature (the opt-in A/B bits below are outside it).
pub const FX_ALL: u32 = 511 | FX_SKIN_HL_SURFACE | FX_SKIN_DETAIL_N | FX_SKIN_SSS_ALL | FX_SKIN_WRINKLE | FX_HAIR_HL_PARAMS;
/// Opt-in A/B (`OPENHL_EYE_IRIS_OLD=1`, not in `FX_ALL`): the pre-v29 iris colour (~1.9x HL's).
pub const FX_EYE_IRIS_OLD: u32 = 512;
/// Opt-in A/B (`OPENHL_CHAR_SUN_ATMO=0`, not in `FX_ALL`): the extra sun terms (hair, skin, cloth,
/// eye) skip the atmosphere's transmittance, as before RC28 (twilight sun below the horizon lit
/// characters at full strength: the RC27 "neon hair"; docs/design/visuals.md "Lighting pass 3").
pub const FX_SUN_NO_ATMO: u32 = 1024;
/// Opt-in A/B (`OPENHL_HAIR_HL_SCATTER=0`, not in `FX_ALL`): hair's diffuse albedo is the fibre colour
/// (pre-RC45-fix). Default: UE MSM_Hair's multiple-scatter diffuse, sqrt(BaseColor) x luminance
/// (MM_HairSheet's Metallic = Desaturation(colour) x Scatter); the fibre colour still tints the
/// TRT / backlight lobes. Saturated colours (HL's lime HairColorFemale023) read neon without it.
pub const FX_HAIR_LINEAR_ALBEDO: u32 = 2048;
/// Opt-in A/B (`OPENHL_HAIR_HL_BASECOLOR=0`, not in `FX_ALL`): RC45's hair colour and TRT lobe. Default:
/// MM_HairSheet's BaseColor (the dye before the THV value variation `lerp(1, lerp(0.2, 1.8, v), VV)`, then
/// the graph's brightness curve `lerp(0.2, 2.0, cos(2.5 pi lum / 4 + 7 pi / 8) + 1.1)`), and UE HairBSDF's
/// TRT weight (Fp ~0.065) in `BaseColor^0.8`. RC45 drew the TRT lobe 0.35 in the raw fibre colour (~10x
/// UE's), so the lime `HairColorFemale023` glowed (render-157).
pub const FX_HAIR_RC45: u32 = 4096;
/// Opt-in A/B (`OPENHL_MAKEUP_ALPHA=0`, not in `FX_ALL`): the skin's makeup mask ignores the makeup colours'
/// alpha (RC45). HL's MF_Skin multiplies each mask channel by its colour's alpha; the "none" presets are white
/// with alpha 0, so a face marking's makeup mask (gallery_4's Makeup03) drew white patches under the eyes.
pub const FX_MAKEUP_NO_ALPHA: u32 = 8192;

/// MF_Skin's makeup coverage per channel (lip, blush, eyeshadow, eyeliner): mask x colour alpha x opacity.
pub fn hl_makeup_coverage(mask: [f32; 4], colour_alpha: [f32; 4], opacity: f32) -> [f32; 4] {
    std::array::from_fn(|i| (mask[i] * opacity).clamp(0.0, 1.0) * colour_alpha[i])
}

/// The feature mask every avatar material gets (env read once, see the `FX_*` docs).
pub fn fx_mask() -> u32 {
    static M: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *M.get_or_init(|| {
        let var = |k: &str| std::env::var(k).ok();
        let mut m = match var("OPENHL_CHAR_FX").and_then(|v| v.trim().parse::<u32>().ok()) {
            Some(v) => v & FX_ALL,
            None if var("OPENHL_CHAR_SHADING").is_some_and(|v| v == "0") => 0,
            None => FX_ALL,
        };
        for (k, bit) in [
            ("OPENHL_HAIR_ANISO", FX_HAIR_ANISO),
            ("OPENHL_HAIR_DITHER", FX_HAIR_DITHER),
            ("OPENHL_HAIR_KK", FX_HAIR_KK),
            ("OPENHL_EYE_REFRACT", FX_EYE_REFRACT),
            ("OPENHL_EYE_CAUSTIC", FX_EYE_CAUSTIC),
            ("OPENHL_SKIN_SSS", FX_SKIN_SSS),
            ("OPENHL_CLOTH_SHEEN", FX_CLOTH_SHEEN),
            ("OPENHL_EYE_RING", FX_EYE_RING),
            ("OPENHL_EYE_WET", FX_EYE_WET),
            ("OPENHL_SKIN_HL_SURFACE", FX_SKIN_HL_SURFACE),
            ("OPENHL_SKIN_DETAIL_NORMAL", FX_SKIN_DETAIL_N),
            ("OPENHL_SKIN_SSS_ALL", FX_SKIN_SSS_ALL),
            ("OPENHL_SKIN_WRINKLES", FX_SKIN_WRINKLE),
            ("OPENHL_HAIR_HL_PARAMS", FX_HAIR_HL_PARAMS),
        ] {
            if var(k).is_some_and(|v| v == "0") {
                m &= !bit;
            }
        }
        if var("OPENHL_EYE_IRIS_OLD").is_some_and(|v| v == "1") {
            m |= FX_EYE_IRIS_OLD;
        }
        if var("OPENHL_CHAR_SUN_ATMO").is_some_and(|v| v == "0") {
            m |= FX_SUN_NO_ATMO;
        }
        if var("OPENHL_HAIR_HL_SCATTER").is_some_and(|v| v == "0") {
            m |= FX_HAIR_LINEAR_ALBEDO;
        }
        if var("OPENHL_HAIR_HL_BASECOLOR").is_some_and(|v| v == "0") {
            m |= FX_HAIR_RC45;
        }
        if var("OPENHL_MAKEUP_ALPHA").is_some_and(|v| v == "0") {
            m |= FX_MAKEUP_NO_ALPHA;
        }
        info!("appearance: character shading features {m:#019b} (OPENHL_CHAR_FX)");
        m
    })
}

/// What an avatar material needs from the hlmaterial `StandardMaterial` it extends, re-applied
/// whenever that base is re-copied (`sync_base`), so hlmaterial's later texture swaps can't undo it.
///
/// HAIR: always alpha-masked and two-sided. hlmaterial makes a hair material OPAQUE when its own
/// hair bake isn't on disk (`map_hair`: "no DAO mask / hair bake"); the avatar shader cuts the cards
/// out from the DAO mask itself, but an opaque base made every card a solid quad (the "flat paper
/// strips"). The anisotropy strength only switches Bevy's anisotropic GGX on (a pipeline key); the
/// shader supplies the strand tangents.
pub fn tune_base(mode: u32, features: u32, base: &mut StandardMaterial) {
    if mode == MODE_HAIR {
        if !matches!(base.alpha_mode, AlphaMode::Mask(_)) {
            base.alpha_mode = AlphaMode::Mask(0.4);
        }
        base.double_sided = true;
        base.cull_mode = None;
        base.anisotropy_strength = if features & FX_HAIR_ANISO != 0 { 0.8 } else { 0.0 };
        // The avatar shader's own TT lobe (`hair_extra`: forward scattering of the shadowed
        // directional lights, HL `BackLitAmount`) replaces Bevy's diffuse transmission, which
        // render::shading gives hlmaterial's hair (0.35). Bevy samples the transmitted
        // environment light from the sky cubemap, unoccluded and ignoring HL's probes: indoors
        // the side cards (-N toward the horizon) glowed sky-blue around a dark crown, the
        // owner's "ghostly blue hair, black spot on top" (char-9 `transmitted` view).
        if features & FX_HAIR_KK != 0 {
            base.diffuse_transmission = 0.0;
        }
    }
    if mode == MODE_SKIN && features & FX_SKIN_SSS != 0 {
        // Same for skin: the avatar shader's pre-integrated SSS (`skin_extra`) replaces Bevy's
        // diffuse transmission (0.12 from render::shading), which lit indoor heads with the
        // outdoor sky (char-9: blue-grey heads in the `transmitted` view).
        base.diffuse_transmission = 0.0;
    }
}

/// Cloth regions HL's `MM_ClothSwatch` addresses (4-bit ids).
pub const REGIONS: usize = 16;
/// Distinct swatch sets one cloth material can bind: diffuse t3..t8, MRAB t9..t14, normal t15..t20.
pub const SWATCH_SLOTS: usize = 6;

#[derive(Clone, Copy, Debug, ShaderType)]
pub struct AvatarParams {
    pub mode: u32,
    pub flags: u32,
    /// WP-D shading features on this material (`FX_*`, from [`fx_mask`]).
    pub features: u32,
    /// Non-zero: output the composite albedo unlit (debug views).
    pub debug: u32,
    /// SKIN: 0 skin tint, 1/2 hair cap A/B, 3/4 brow A/B, 5 lip, 6 blush, 7 eyeshadow, 8 eyeliner,
    /// 9/10 feature (scar) colour A/B.
    /// 11 subsurface colour (the head's subsurface profile; .a = its dual-lobe roughness factor).
    /// HAIR: 0 root, 1 tip, 2 dye. EYE: 0/1 iris A/B. Linear RGB.
    pub colors: [Vec4; 12],
    /// SKIN: [0] = freckle amount, freckle opacity, complexion amount, complexion opacity;
    /// [1] = makeup opacity, feature opacity, freckle tiling, feature colour opacity; [2] = SSS scatter
    /// radius (m), SSS strength, `Skin Scatter Min`, `Skin Scatter Max`; [3] = `Skin Spec Min`,
    /// `Skin Spec Max`, `Skin Roughness Scale`, `Edge Roughness`. HAIR: [0] = dye opacity, value variation, hair roughness,
    /// `EdgeMaskMin` (1 = `SimpleHair`, no edge fade); [1].x = `Dye Roughness`. EYE: [0] =
    /// sclera brightness, iris size, cornea IoR, iris depth below the apex (m; 0 = no refraction);
    /// [1] = pupil size, shadow hardness, shadow radius, sclera spec; [2].x = iris spec. EYE colours: 2 = eye
    /// corner darkness.
    pub scalars: [Vec4; 4],
    /// CLOTH per region: x = swatch slot (-1 none), y = overlay opacity, z = base SROD alpha,
    /// w = swatch normal intensity.
    pub region: [Vec4; REGIONS],
    /// CLOTH per region: HL `MRAB_Modifier` (multipliers on the swatch metal / roughness / AO).
    pub mrab: [Vec4; REGIONS],
    pub tint_lo: [Vec4; REGIONS],
    pub tint_hi: [Vec4; REGIONS],
    /// UE RotateScaleOffsetTexCoords: uv' = (dot(uv, rs.xy), dot(uv, rs.zw)) + bias.
    pub uv_rs: [Vec4; REGIONS],
    /// xy = the UV bias; z = cloth amount (`Fuzz[r]` x `Fuzz Intensity`), w = `Scatter_Color[r]`
    /// grey (the sheen's fuzz tint).
    pub uv_bias: [Vec4; REGIONS],
    /// SKIN (character-look pass): [0] = subsurface profile FalloffColor rgb, `Detail Amount`;
    /// [1] = `Detail Scale`, -, -, -.
    pub skin: [Vec4; 2],
    /// SKIN wrinkle maps (per head, written every frame by `appearance::wrinkle`): mask texture j's
    /// R/G/B region weights in xyz (j / 3 = which expression set, Mask1..4); [0].w = WrinkleMapOffset;
    /// [1].w > 0 = any weight non-zero (the shader skips the 20 samples otherwise).
    pub wrinkle: [Vec4; WRINKLE_MASKS],
    /// HL SkinFX layer (`VFX_MF_SkinFX_*`, the permuted character material's sub-type), packed by
    /// `spellvfx::skinfx::pack`: [0].x = sub-type (0 = none, `SKINFX_*`), the rest per sub-type.
    /// Only on a body's own material copy while an effect runs (`spellvfx::skinfx`).
    pub skinfx: [Vec4; SKINFX_SLOTS],
}

/// MF_WrinklePram's region mask textures (3 regions each, 36 in all).
pub const WRINKLE_MASKS: usize = 12;

/// Vec4 slots of [`AvatarParams::skinfx`].
pub const SKINFX_SLOTS: usize = 8;

impl Default for AvatarParams {
    fn default() -> Self {
        Self {
            mode: 0,
            flags: 0,
            features: fx_mask(),
            debug: 0,
            colors: [Vec4::ONE; 12],
            scalars: [Vec4::ZERO; 4],
            region: [Vec4::new(-1.0, 0.0, 0.0, 0.0); REGIONS],
            mrab: [Vec4::ONE; REGIONS],
            tint_lo: [Vec4::splat(0.5); REGIONS],
            tint_hi: [Vec4::splat(0.5); REGIONS],
            uv_rs: [Vec4::new(1.0, 0.0, 0.0, 1.0); REGIONS],
            uv_bias: [Vec4::ZERO; REGIONS],
            skin: [Vec4::ZERO; 2],
            wrinkle: [Vec4::ZERO; WRINKLE_MASKS],
            skinfx: [Vec4::ZERO; SKINFX_SLOTS],
        }
    }
}

/// Texture slots t0..t20 (see avatar.wgsl for what each mode binds). `None`
/// binds Bevy's white fallback; the shader only reads slots its flags enable.
///
/// Bindless (docs/design/render-performance.md, render-fidelity-plan.md item 0b): with its own
/// uniform and 21 textures per material, every NPC's material was its own bind group and batch
/// set in every pass and view (~95 breakfast NPCs: shadow-phase material slabs 9 → ~200, multidraw
/// sets 65 → ~700). Now the params sit in a per-slab storage array (binding 101, index table at
/// 100) and the textures in the shared bindless arrays, so NPCs batch like StandardMaterial.
/// Platforms without binding arrays get the uniform at 50 and the textures at 51..71 (sampler 72).
/// The SkinFX layer's HL textures (`fx0..fx3`, per sub-type) sit at 73..76, the skin's wrinkle set
/// (`w0..w19`) at 77..96.
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone, Default)]
#[data(50, AvatarParams, binding_array(101))]
#[bindless(index_table(range(50..97), binding(100)))]
pub struct AvatarExt {
    pub p: AvatarParams,
    #[texture(51)]
    #[sampler(72)]
    pub t0: Option<Handle<Image>>,
    #[texture(52)]
    pub t1: Option<Handle<Image>>,
    #[texture(53)]
    pub t2: Option<Handle<Image>>,
    #[texture(54)]
    pub t3: Option<Handle<Image>>,
    #[texture(55)]
    pub t4: Option<Handle<Image>>,
    #[texture(56)]
    pub t5: Option<Handle<Image>>,
    #[texture(57)]
    pub t6: Option<Handle<Image>>,
    #[texture(58)]
    pub t7: Option<Handle<Image>>,
    #[texture(59)]
    pub t8: Option<Handle<Image>>,
    #[texture(60)]
    pub t9: Option<Handle<Image>>,
    #[texture(61)]
    pub t10: Option<Handle<Image>>,
    #[texture(62)]
    pub t11: Option<Handle<Image>>,
    #[texture(63)]
    pub t12: Option<Handle<Image>>,
    #[texture(64)]
    pub t13: Option<Handle<Image>>,
    #[texture(65)]
    pub t14: Option<Handle<Image>>,
    #[texture(66)]
    pub t15: Option<Handle<Image>>,
    #[texture(67)]
    pub t16: Option<Handle<Image>>,
    #[texture(68)]
    pub t17: Option<Handle<Image>>,
    #[texture(69)]
    pub t18: Option<Handle<Image>>,
    #[texture(70)]
    pub t19: Option<Handle<Image>>,
    #[texture(71)]
    pub t20: Option<Handle<Image>>,
    #[texture(73)]
    pub fx0: Option<Handle<Image>>,
    #[texture(74)]
    pub fx1: Option<Handle<Image>>,
    #[texture(75)]
    pub fx2: Option<Handle<Image>>,
    #[texture(76)]
    pub fx3: Option<Handle<Image>>,
    /// SKIN wrinkle set (see [`F_WRINKLE`]).
    #[texture(77)]
    pub w0: Option<Handle<Image>>,
    #[texture(78)]
    pub w1: Option<Handle<Image>>,
    #[texture(79)]
    pub w2: Option<Handle<Image>>,
    #[texture(80)]
    pub w3: Option<Handle<Image>>,
    #[texture(81)]
    pub w4: Option<Handle<Image>>,
    #[texture(82)]
    pub w5: Option<Handle<Image>>,
    #[texture(83)]
    pub w6: Option<Handle<Image>>,
    #[texture(84)]
    pub w7: Option<Handle<Image>>,
    #[texture(85)]
    pub w8: Option<Handle<Image>>,
    #[texture(86)]
    pub w9: Option<Handle<Image>>,
    #[texture(87)]
    pub w10: Option<Handle<Image>>,
    #[texture(88)]
    pub w11: Option<Handle<Image>>,
    #[texture(89)]
    pub w12: Option<Handle<Image>>,
    #[texture(90)]
    pub w13: Option<Handle<Image>>,
    #[texture(91)]
    pub w14: Option<Handle<Image>>,
    #[texture(92)]
    pub w15: Option<Handle<Image>>,
    #[texture(93)]
    pub w16: Option<Handle<Image>>,
    #[texture(94)]
    pub w17: Option<Handle<Image>>,
    #[texture(95)]
    pub w18: Option<Handle<Image>>,
    #[texture(96)]
    pub w19: Option<Handle<Image>>,
}

impl From<&AvatarExt> for AvatarParams {
    fn from(e: &AvatarExt) -> Self {
        e.p
    }
}

/// The streamer re-points and sizes avatar textures like world ones (one pool; parity §7.3).
#[cfg(not(target_arch = "wasm32"))]
impl crate::texstream::StreamedTextures for AvatarMaterial {
    fn streamed(&self) -> Vec<&Handle<Image>> {
        let b = &self.base;
        [&b.base_color_texture, &b.normal_map_texture, &b.metallic_roughness_texture, &b.occlusion_texture, &b.emissive_texture, &b.depth_map]
            .into_iter()
            .chain(self.extension.slots())
            .flatten()
            .collect()
    }
    fn streamed_mut(&mut self) -> Vec<&mut Option<Handle<Image>>> {
        let (b, e) = (&mut self.base, &mut self.extension);
        vec![
            &mut b.base_color_texture, &mut b.normal_map_texture, &mut b.metallic_roughness_texture, &mut b.occlusion_texture, &mut b.emissive_texture, &mut b.depth_map,
            &mut e.t0, &mut e.t1, &mut e.t2, &mut e.t3, &mut e.t4, &mut e.t5, &mut e.t6, &mut e.t7, &mut e.t8, &mut e.t9, &mut e.t10, &mut e.t11, &mut e.t12, &mut e.t13,
            &mut e.t14, &mut e.t15, &mut e.t16, &mut e.t17, &mut e.t18, &mut e.t19, &mut e.t20,
            &mut e.w0, &mut e.w1, &mut e.w2, &mut e.w3, &mut e.w4, &mut e.w5, &mut e.w6, &mut e.w7, &mut e.w8, &mut e.w9, &mut e.w10, &mut e.w11, &mut e.w12, &mut e.w13,
            &mut e.w14, &mut e.w15, &mut e.w16, &mut e.w17, &mut e.w18, &mut e.w19,
        ]
    }
    fn alpha_masked(&self) -> bool {
        matches!(self.base.alpha_mode, AlphaMode::Mask(_) | AlphaMode::Blend)
    }
}

impl AvatarExt {
    /// Every texture slot's handle, the wrinkle set included (diagnostics: a material is only drawn
    /// once all are loaded).
    pub fn slots(&self) -> [&Option<Handle<Image>>; 41] {
        [
            &self.t0, &self.t1, &self.t2, &self.t3, &self.t4, &self.t5, &self.t6, &self.t7, &self.t8, &self.t9, &self.t10, &self.t11, &self.t12, &self.t13, &self.t14, &self.t15, &self.t16,
            &self.t17, &self.t18, &self.t19, &self.t20, &self.w0, &self.w1, &self.w2, &self.w3, &self.w4, &self.w5, &self.w6, &self.w7, &self.w8, &self.w9, &self.w10, &self.w11,
            &self.w12, &self.w13, &self.w14, &self.w15, &self.w16, &self.w17, &self.w18, &self.w19,
        ]
    }

    /// Wrinkle slot `i` (0..20, see [`F_WRINKLE`]).
    pub fn wrinkle_slot_mut(&mut self, i: usize) -> Option<&mut Option<Handle<Image>>> {
        Some(match i {
            0 => &mut self.w0,
            1 => &mut self.w1,
            2 => &mut self.w2,
            3 => &mut self.w3,
            4 => &mut self.w4,
            5 => &mut self.w5,
            6 => &mut self.w6,
            7 => &mut self.w7,
            8 => &mut self.w8,
            9 => &mut self.w9,
            10 => &mut self.w10,
            11 => &mut self.w11,
            12 => &mut self.w12,
            13 => &mut self.w13,
            14 => &mut self.w14,
            15 => &mut self.w15,
            16 => &mut self.w16,
            17 => &mut self.w17,
            18 => &mut self.w18,
            19 => &mut self.w19,
            _ => return None,
        })
    }

    pub fn slot_mut(&mut self, i: usize) -> Option<&mut Option<Handle<Image>>> {
        Some(match i {
            0 => &mut self.t0,
            1 => &mut self.t1,
            2 => &mut self.t2,
            3 => &mut self.t3,
            4 => &mut self.t4,
            5 => &mut self.t5,
            6 => &mut self.t6,
            7 => &mut self.t7,
            8 => &mut self.t8,
            9 => &mut self.t9,
            10 => &mut self.t10,
            11 => &mut self.t11,
            12 => &mut self.t12,
            13 => &mut self.t13,
            14 => &mut self.t14,
            15 => &mut self.t15,
            16 => &mut self.t16,
            17 => &mut self.t17,
            18 => &mut self.t18,
            19 => &mut self.t19,
            20 => &mut self.t20,
            _ => return None,
        })
    }
}

impl MaterialExtension for AvatarExt {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }

    /// The same source under `PREPASS_PIPELINE`: hair opacity (DAO + dither) must match in the
    /// depth/normal/motion prepass and the shadow maps, not come from the base's texture alpha.
    fn prepass_fragment_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }

    fn specialize(
        _pipeline: &MaterialExtensionPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        _key: MaterialExtensionKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        if sky_fallback()
            && let Some(f) = descriptor.fragment.as_mut()
        {
            f.shader_defs.push("OPENHL_SKY_FALLBACK".into());
        }
        Ok(())
    }
}

/// avatar.wgsl + WP-A's cloth BRDF library, inlined (its `#define_import_path` dropped) so the
/// avatar shader doesn't depend on whether or how hlmaterial registers that module.
pub(crate) fn shader_source() -> String {
    let lib: String = include_str!("../hlmaterial/cloth_lib.wgsl").lines().filter(|l| !l.trim_start().starts_with("#define_import_path")).map(|l| format!("{l}\n")).collect();
    format!("{}\n// ---- inlined from hlmaterial/cloth_lib.wgsl (WP-A) ----\n{lib}", include_str!("avatar.wgsl"))
}

pub(super) fn build(app: &mut App) {
    let shader = Shader::from_wgsl(shader_source(), "openhl/appearance/avatar.wgsl");
    if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&SHADER, shader) {
        error!("appearance: could not register the shader: {e}");
    }
    app.add_plugins(MaterialPlugin::<AvatarMaterial>::default());
}

/// MM_HairSheet's BaseColor scale for a hair colour of luminance `lum` (kit graph `Custom_4` ->
/// `LinearInterpolate_13` -> `LinearInterpolate_12`, Scatter 1); `avatar.wgsl` `hair_brightness` is the same
/// expression.
pub fn hl_hair_brightness(lum: f32) -> f32 {
    let pi = std::f32::consts::PI;
    0.2 + 1.8 * ((2.5 * pi * lum / 4.0 + pi * 7.0 / 8.0).cos() + 1.1)
}

/// MSM_Hair's diffuse albedo for HL hair colour `c` (already value-varied): sqrt(BaseColor) x luminance.
pub fn hl_hair_albedo(c: [f32; 3]) -> [f32; 3] {
    let lum = c[0] * 0.3 + c[1] * 0.59 + c[2] * 0.11;
    let k = hl_hair_brightness(lum);
    c.map(|x| (x * k).min(1.0).sqrt() * lum)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HL's head masters' subsurface profiles (cooked T_*_SSP), and the dual-lobe factor.
    #[test]
    fn head_subsurface_profiles() {
        assert_eq!(subsurface_profile(["MI_Young_M_Head", "MI_Young_M_Head_Master", "MM_Skin"]), SSP_YOUNG_M);
        assert_eq!(subsurface_profile(["MI_Old_F_Head_Master"]), SSP_OLD);
        assert_eq!(subsurface_profile(["MI_Young_F_Head", "MI_Young_F_Head_Master", "MM_Skin"]), SSP_BASE);
        assert_eq!(subsurface_profile(["MI_HUM_M_Body_Arms01", "MM_Skin_Simple"]), SSP_BASE);
        // 0.85 x 0.75 + 0.15 x 1.3: a slightly tighter single lobe than the raw roughness.
        assert!((SSP_BASE.lobe_factor() - 0.8325).abs() < 1e-4);
        assert!(FX_ALL & (FX_SKIN_HL_SURFACE | FX_SKIN_DETAIL_N | FX_SKIN_SSS_ALL) != 0);
        assert_eq!(FX_ALL & (FX_EYE_IRIS_OLD | FX_SUN_NO_ATMO | FX_HAIR_LINEAR_ALBEDO | FX_HAIR_RC45 | FX_MAKEUP_NO_ALPHA), 0);
    }

    /// render-157: HL's "no makeup" colours carry alpha 0, so a marking's makeup mask paints nothing.
    #[test]
    fn hl_makeup_none_is_invisible() {
        // DA_Makeup*Color001 ("none"): white, alpha 0 -> no coverage even under a full mask.
        assert_eq!(hl_makeup_coverage([1.0; 4], [0.0; 4], 1.0), [0.0; 4]);
        let c = hl_makeup_coverage([0.5, 1.0, 0.0, 1.0], [1.0, 1.0, 1.0, 0.0], 1.0);
        assert_eq!(c, [0.5, 1.0, 0.0, 0.0]);
    }

    /// render-157: the lime HairColorFemale023 (mid 0.23/0.54/0.06) is ~0.5x in MM_HairSheet's BaseColor, and
    /// its MSM_Hair diffuse is a dark olive, well under RC45's sqrt(c) x lum; dark brown stays dark.
    #[test]
    fn hl_hair_basecolor_curve() {
        let lime = [0.23, 0.54, 0.06];
        let lum = 0.23 * 0.3 + 0.54 * 0.59 + 0.06 * 0.11;
        assert!((hl_hair_brightness(lum) - 0.51).abs() < 0.02, "{}", hl_hair_brightness(lum));
        assert!((hl_hair_brightness(0.06) - 0.45).abs() < 0.02);
        let a = hl_hair_albedo(lime);
        let rc45 = lime.map(|x: f32| x.sqrt() * lum);
        for i in 0..3 {
            assert!(a[i] < rc45[i] * 0.75, "{a:?} vs {rc45:?}");
        }
        assert!(a[1] < 0.25 && a[1] > a[0] && a[0] > a[2]);
        let brown = hl_hair_albedo([0.1, 0.04, 0.03]);
        assert!(brown.iter().all(|x| *x < 0.02));
    }

    /// An opaque hlmaterial hair base (no hair bake on disk) still cuts its cards out, two-sided,
    /// with Bevy's anisotropic lobe keyed on; other modes keep their base untouched.
    #[test]
    fn hair_base_is_masked_and_anisotropic() {
        let mut b = StandardMaterial { alpha_mode: AlphaMode::Opaque, ..default() };
        tune_base(MODE_HAIR, FX_ALL, &mut b);
        assert!(matches!(b.alpha_mode, AlphaMode::Mask(c) if (c - 0.4).abs() < 1e-6));
        assert!(b.double_sided && b.cull_mode.is_none());
        assert!(b.anisotropy_strength > 0.0);
        // No Bevy diffuse transmission under the avatar's own hair / skin lobes (char-9).
        let mut h = StandardMaterial { diffuse_transmission: 0.35, ..default() };
        tune_base(MODE_HAIR, FX_ALL, &mut h);
        assert_eq!(h.diffuse_transmission, 0.0);
        let mut s = StandardMaterial { diffuse_transmission: 0.12, ..default() };
        tune_base(MODE_SKIN, FX_ALL, &mut s);
        assert_eq!(s.diffuse_transmission, 0.0);
        let mut c = StandardMaterial { diffuse_transmission: 0.3, ..default() };
        tune_base(MODE_CLOTH, FX_ALL, &mut c);
        assert_eq!(c.diffuse_transmission, 0.3);
        let mut b = StandardMaterial { alpha_mode: AlphaMode::Mask(0.3), ..default() };
        tune_base(MODE_HAIR, FX_ALL & !FX_HAIR_ANISO, &mut b);
        assert!(matches!(b.alpha_mode, AlphaMode::Mask(c) if (c - 0.3).abs() < 1e-6));
        assert_eq!(b.anisotropy_strength, 0.0);
        let mut s = StandardMaterial::default();
        tune_base(MODE_SKIN, FX_ALL, &mut s);
        assert_eq!(s.alpha_mode, StandardMaterial::default().alpha_mode);
        assert_eq!(s.anisotropy_strength, 0.0);
    }

    /// The registered source carries WP-A's `cloth_sheen` without its import path (inlined).
    #[test]
    fn shader_source_inlines_cloth_lib() {
        let s = shader_source();
        assert!(s.contains("fn cloth_sheen("));
        assert!(!s.contains("#define_import_path"));
    }
}
