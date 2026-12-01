//! HL's light-function textures on spotlights (overcast-2 item 5): the Forbidden Forest's canopy
//! spotlights (`HN_AN_Lighting` & co., tag `FF_Spotlight`) carry the WB engine property
//! `wLightFunctionTexture` = `T_foliage_gobo_MSK` (64x64 BC1, `TC_Masks`, a round disc of leaf
//! dapples with a black border). It is neither a UE light-function material nor an IES profile.
//!
//! - **Source**: `level.json`'s light `light_function` (hlassets `Light::light_function`), else the
//!   day/night light table (`ppv::dnlights`, `DnLightCtl::light_function`), for worlds exported
//!   before the field existed. Either inserts [`LightFunction`].
//! - **Runtime**: the texture is decoded from the install once per path (off the main thread), its R
//!   channel becomes an R8 image, and spots get Bevy's [`SpotLightTexture`] (the `pbr_light_textures`
//!   feature; the gobo fills the outer cone, as UE fits a spot light function to the cone). All
//!   identical gobos share one decal texture slot. Point lights (castle lantern grills) are not done:
//!   Bevy wants a cubemap there.
//! - **Shafts (RC32).** The vendored fog pass (`bevy_pbr` volumetric_fog, "OpenHL patch (RC32)")
//!   binds the view's binding arrays (the light textures, bindings 5..7) at `@group(1)` and its own
//!   uniform at 2, and samples spot gobos, point cubemaps and the sun's cloud cookie per ray step.
//!   Only spots that carry `VolumetricLight` shaft at all (`render::volfog` gives it to the nearest
//!   16 scattering fixtures within 40 m). `OPENHL_VOLFOG_LIGHT_TEXTURES=0` = untextured shafts.
//!
//! **Which masks.** Only the forest's `T_foliage_gobo_MSK` by default: Bevy's light textures share
//! one `binding_array<texture_2d, 8>` per view and spot textures are bound before the sun's, so
//! eight distinct castle masks (chandeliers, lamps: 1024² each) in view would push the sun's
//! cloud cookie (render::clouds) past the array and make it sample a lamp mask. `OPENHL_GOBO=all`
//! textures every exported light function (test only).
//!
//! `OPENHL_GOBO=0` = untextured spots (pre-RC31).

use std::collections::HashMap;

use bevy::{
    image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor},
    light::SpotLightTexture,
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
};

pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let off = |k: &str| std::env::var(k).is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"));
        // Light textures ride the clustered-decal binding arrays (off with OPENHL_BINDLESS=0).
        !off("OPENHL_GOBO") && !off("OPENHL_BINDLESS")
    })
}

/// The forest canopy spotlights' gobo (the only mask used by default, module doc).
pub const FOREST_GOBO: &str = "T_foliage_gobo_MSK";

/// Whether a light function is drawn: the forest gobo, or any with `OPENHL_GOBO=all`.
pub fn wanted(path: &str) -> bool {
    static ALL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ALL.get_or_init(|| std::env::var("OPENHL_GOBO").is_ok_and(|v| v.eq_ignore_ascii_case("all"))) || is_forest_gobo(path)
}

pub fn is_forest_gobo(path: &str) -> bool {
    path.rsplit('/').next().is_some_and(|leaf| leaf.split('.').next().is_some_and(|n| n.eq_ignore_ascii_case(FOREST_GOBO)))
}

/// A light's HL light-function texture (`/Game/...` texture package).
#[derive(Component, Clone, Debug, PartialEq, Eq)]
pub struct LightFunction(pub String);

/// Decoded gobos by path (`None` = failed, logged once), and decodes in flight.
#[derive(Resource, Default)]
struct Gobos {
    images: HashMap<String, Option<Handle<Image>>>,
    pending: HashMap<String, Task<anyhow::Result<(u32, u32, Vec<u8>)>>>,
    attached: usize,
}

pub fn plugin(app: &mut App) {
    if enabled() {
        app.init_resource::<Gobos>().add_systems(Update, attach);
    }
}

/// An R8 gobo image from the texture's R channel (`w`x`h`), sampled like the sun's cloud cookie
/// (Bevy's light textures share one sampler: the first image's).
pub fn gobo_image(w: u32, h: u32, r: Vec<u8>) -> Image {
    let mut img = Image::new(
        Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        TextureDimension::D2,
        r,
        TextureFormat::R8Unorm,
        bevy::asset::RenderAssetUsages::RENDER_WORLD,
    );
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        ..default()
    });
    img
}

/// The R channel of RGBA8 texels.
pub fn red_channel(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4).map(|p| p[0]).collect()
}

/// Width, height and R8 texels of a gobo texture from the install (mip 0).
#[cfg(not(target_arch = "wasm32"))]
fn decode(path: &str) -> anyhow::Result<(u32, u32, Vec<u8>)> {
    let p = crate::world::direct::shared_provider()?;
    let t = hlassets::decode::texture::decode(&p, path)?;
    let img = hlassets::export::texture::decode_rgba(&t)?;
    Ok((img.w, img.h, red_channel(&img.d)))
}

#[cfg(target_arch = "wasm32")]
fn decode(path: &str) -> anyhow::Result<(u32, u32, Vec<u8>)> {
    anyhow::bail!("no install access on the web ({path})")
}

#[allow(clippy::type_complexity)]
fn attach(
    mut commands: Commands,
    mut gobos: ResMut<Gobos>,
    mut images: ResMut<Assets<Image>>,
    lights: Query<(Entity, &LightFunction), (With<SpotLight>, Without<SpotLightTexture>)>,
) {
    // Finished decodes become images.
    let mut done = vec![];
    for (k, t) in gobos.pending.iter_mut() {
        if let Some(r) = block_on(future::poll_once(t)) {
            done.push((k.clone(), r));
        }
    }
    for (k, r) in done {
        gobos.pending.remove(&k);
        let img = match r {
            Ok((w, h, texels)) => {
                info!("gobo: {k} ({w}x{h}, mean R {:.2})", texels.iter().map(|x| *x as f32).sum::<f32>() / texels.len().max(1) as f32 / 255.0);
                Some(images.add(gobo_image(w, h, texels)))
            }
            Err(e) => {
                warn!("gobo: {k}: {e:#} (its lights stay untextured)");
                None
            }
        };
        gobos.images.insert(k, img);
    }
    for (e, lf) in &lights {
        if !wanted(&lf.0) {
            continue;
        }
        match gobos.images.get(&lf.0) {
            Some(Some(img)) => {
                commands.entity(e).try_insert(SpotLightTexture { image: img.clone() });
                gobos.attached += 1;
                if gobos.attached.is_power_of_two() {
                    info!("gobo: {} spotlight(s) textured", gobos.attached);
                }
            }
            Some(None) => {}
            None if !gobos.pending.contains_key(&lf.0) => {
                let path = lf.0.clone();
                let task = AsyncComputeTaskPool::get().spawn(async move { decode(&path) });
                gobos.pending.insert(lf.0.clone(), task);
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gobo_image_is_r8_linear_repeat() {
        let img = gobo_image(2, 2, red_channel(&[10, 0, 0, 255, 20, 1, 1, 255, 0, 0, 0, 0, 255, 9, 9, 9]));
        assert_eq!(img.texture_descriptor.format, TextureFormat::R8Unorm);
        assert_eq!(img.data.as_deref(), Some(&[10u8, 20, 0, 255][..]));
        let ImageSampler::Descriptor(d) = &img.sampler else { panic!("sampler") };
        assert_eq!((d.address_mode_u, d.mag_filter), (ImageAddressMode::Repeat, ImageFilterMode::Linear));
    }

    #[test]
    fn only_the_forest_gobo_by_default() {
        assert!(is_forest_gobo("/Game/Environment/Lighting/Sanctuary/Textures/LightfunctionTextures/T_foliage_gobo_MSK"));
        assert!(is_forest_gobo("/Game/X/T_foliage_gobo_MSK.T_foliage_gobo_MSK"));
        assert!(!is_forest_gobo("/Game/Environment/Lighting/Functions/Bitmaps/T_HW_BT_Chandelier_MSK"));
    }

    /// The attach system initialises and runs in a bare world (no lights, no install).
    #[test]
    fn attach_runs_in_a_bare_world() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default())).init_asset::<Image>().init_resource::<Gobos>().add_systems(Update, attach);
        app.update();
    }
}
