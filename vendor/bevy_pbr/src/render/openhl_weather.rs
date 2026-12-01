//! OpenHL patch: HL's rain-wet surfaces (the client's `render::rainocc::wetness`, a port of HL's
//! world rain decal `M_WeatherDecalRain`). The app sets [`OpenhlWeatherSurface`] in the main world;
//! it is extracted, and uploaded to mesh view binding 40 only when its `generation` changes. Its
//! `noise` image (HL's `VFX_T_NoiseTiled_1_D`) is mesh view binding 41 (the white fallback until
//! it loads). No sampler is bound: shaders read the noise with `textureLoad`.

use bevy_app::{App, Plugin};
use bevy_asset::Handle;
use bevy_ecs::prelude::*;
use bevy_image::Image;
use bevy_math::{UVec4, Vec4};
use bevy_render::{
    extract_resource::{ExtractResource, ExtractResourcePlugin},
    render_resource::{ShaderType, UniformBuffer},
    renderer::{RenderDevice, RenderQueue},
    Render, RenderApp, RenderSystems,
};

/// `OpenhlWeather.params` vec4s.
pub const OPENHL_WEATHER_PARAMS: usize = 6;
/// `OpenhlWeather.cover` vec4<u32>s (64 x 64 f16 heights).
pub const OPENHL_WEATHER_COVER: usize = 512;

/// Main-world source of the wet-surface uniform. Bump `generation` whenever anything changes.
#[derive(Resource, Clone, ExtractResource)]
pub struct OpenhlWeatherSurface {
    pub params: [Vec4; OPENHL_WEATHER_PARAMS],
    /// `OPENHL_WEATHER_COVER` entries (shorter = zero-padded).
    pub cover: Vec<UVec4>,
    pub noise: Option<Handle<Image>>,
    pub generation: u64,
}

impl Default for OpenhlWeatherSurface {
    fn default() -> Self {
        OpenhlWeatherSurface { params: [Vec4::ZERO; OPENHL_WEATHER_PARAMS], cover: Vec::new(), noise: None, generation: 0 }
    }
}

#[derive(Clone, Copy, ShaderType)]
pub struct GpuOpenhlWeather {
    pub params: [Vec4; OPENHL_WEATHER_PARAMS],
    pub cover: [UVec4; OPENHL_WEATHER_COVER],
}

impl Default for GpuOpenhlWeather {
    fn default() -> Self {
        GpuOpenhlWeather { params: [Vec4::ZERO; OPENHL_WEATHER_PARAMS], cover: [UVec4::ZERO; OPENHL_WEATHER_COVER] }
    }
}

/// The uploaded uniform and which generation it holds.
#[derive(Resource, Default)]
pub struct OpenhlWeatherMeta {
    pub buffer: UniformBuffer<GpuOpenhlWeather>,
    written: Option<u64>,
}

fn prepare_openhl_weather(surface: Option<Res<OpenhlWeatherSurface>>, mut meta: ResMut<OpenhlWeatherMeta>, device: Res<RenderDevice>, queue: Res<RenderQueue>) {
    let generation = surface.as_ref().map_or(0, |s| s.generation);
    if meta.written == Some(generation) && meta.buffer.buffer().is_some() {
        return;
    }
    let mut gpu = GpuOpenhlWeather::default();
    if let Some(s) = surface.as_deref() {
        gpu.params = s.params;
        for (d, c) in gpu.cover.iter_mut().zip(&s.cover) {
            *d = *c;
        }
    }
    meta.buffer.set(gpu);
    meta.buffer.write_buffer(&device, &queue);
    meta.written = Some(generation);
}

pub struct OpenhlWeatherPlugin;

impl Plugin for OpenhlWeatherPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(ExtractResourcePlugin::<OpenhlWeatherSurface>::default());
        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            render_app.init_resource::<OpenhlWeatherMeta>().add_systems(Render, prepare_openhl_weather.in_set(RenderSystems::PrepareResources));
        }
    }
}
