use bevy_app::prelude::*;
use bevy_asset::{embedded_asset, AssetApp, Assets, Handle};
use bevy_ecs::prelude::*;
use bevy_render::{
    diagnostic::RecordDiagnostics,
    extract_component::ExtractComponentPlugin,
    globals::GlobalsBuffer,
    render_asset::{RenderAssetPlugin, RenderAssets},
    render_resource::{
        BindGroupEntries, Buffer, BufferBinding, BufferDescriptor, BufferUsages,
        ComputePassDescriptor, PipelineCache, ShaderType, SpecializedComputePipelines,
    },
    renderer::{RenderContext, RenderDevice, ViewQuery},
    texture::{FallbackImage, GpuImage},
    view::{ExtractedView, ViewTarget, ViewUniform, ViewUniformOffset, ViewUniforms},
    ExtractSchedule, GpuResourceAppExt, Render, RenderApp, RenderStartup, RenderSystems,
};

mod buffers;
mod compensation_curve;
mod pipeline;
mod settings;

use buffers::{extract_buffers, prepare_buffers, AutoExposureBuffers};
pub use compensation_curve::{AutoExposureCompensationCurve, AutoExposureCompensationCurveError};
use pipeline::{AutoExposurePass, AutoExposurePipeline, ViewAutoExposurePipeline};
pub use settings::AutoExposure;

use crate::auto_exposure::{
    compensation_curve::GpuAutoExposureCompensationCurve, pipeline::init_auto_exposure_pipeline,
};
use bevy_core_pipeline::{
    schedule::{Core3d, Core3dSystems},
    tonemapping::tonemapping,
};

/// Plugin for the auto exposure feature.
///
/// See [`AutoExposure`] for more details.
pub struct AutoExposurePlugin;

/// OpenHL patch (render diagnostics): every ~120 frames the main view's adapted exposure (the
/// `exposure` state the shader writes: stops added to the camera's exposure) is copied to a
/// mappable buffer and read back. `openhl_exposure()` returns the latest value.
struct OpenhlExposureReadback {
    buffer: Option<Buffer>,
    /// 0 idle, 1 copy recorded this frame, 2 mapping.
    state: u8,
    frame: u32,
}

static OPENHL_EXPOSURE_RB: std::sync::Mutex<OpenhlExposureReadback> = std::sync::Mutex::new(OpenhlExposureReadback { buffer: None, state: 0, frame: 0 });
/// OpenHL patch: frames between exposure / histogram readbacks (`OPENHL_EXPOSURE_READBACK_FRAMES`,
/// default 120; the per-frame dungeon log uses a few).
fn openhl_readback_period() -> u32 {
    static V: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let env = *V.get_or_init(|| std::env::var("OPENHL_EXPOSURE_READBACK_FRAMES").ok().and_then(|v| v.trim().parse().ok()).filter(|v: &u32| *v >= 2).unwrap_or(120));
    match OPENHL_READBACK_OVERRIDE.load(core::sync::atomic::Ordering::Relaxed) {
        0 => env,
        n => n.max(2).min(env),
    }
}

/// OpenHL patch (transit drawable gate): a runtime readback period that wins over the env one
/// while set (0 = none). The client's transit sets a few frames while its curtain waits for the
/// destination's exposure to converge (`OPENHL_TRANSIT_WAIT_DRAWABLE=0`: never set).
static OPENHL_READBACK_OVERRIDE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// OpenHL patch: completed readbacks so far (a new `openhl_exposure` / `openhl_meter` reading).
static OPENHL_READBACK_SEQ: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// OpenHL patch: see [`OPENHL_READBACK_OVERRIDE`].
pub fn openhl_set_readback_period(frames: u32) {
    OPENHL_READBACK_OVERRIDE.store(frames, core::sync::atomic::Ordering::Relaxed);
}

/// OpenHL patch: see [`OPENHL_READBACK_SEQ`].
pub fn openhl_readback_seq() -> u32 {
    OPENHL_READBACK_SEQ.load(core::sync::atomic::Ordering::Relaxed)
}

/// OpenHL patch: the largest auto-exposure viewport seen (the main view; see the node).
static OPENHL_MAIN_AREA: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static OPENHL_EXPOSURE_BITS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);

/// OpenHL patch: the histogram's (min_log_lum, log_lum_range) when the readback was recorded.
static OPENHL_METER_RANGE: std::sync::Mutex<(f32, f32)> = std::sync::Mutex::new((0.0, 1.0));
/// OpenHL patch: (mean log2 luminance over the metered pixels, fraction in the bottom bin, fraction
/// in the top bin), from the same frame's histogram, before the compensation curve / clamp.
static OPENHL_METER: std::sync::Mutex<Option<(f32, f32, f32)>> = std::sync::Mutex::new(None);

/// OpenHL patch: the pre-clamp meter (see [`OPENHL_METER`]); Sealed Door white-out diagnostics:
/// the clamped exposure alone can't say how far above the room's EV100 cap the scene is.
pub fn openhl_meter() -> Option<(f32, f32, f32)> {
    OPENHL_METER.lock().ok().and_then(|m| *m)
}

/// Mean log2 luminance and the bottom / top bin fractions of a 64-bin histogram (bin 0 = below
/// `min_log`, bins 1..=63 spread over `range`, as `color_to_bin`).
pub fn openhl_histogram_mean(bins: &[u32], min_log: f32, range: f32) -> Option<(f32, f32, f32)> {
    let total: f64 = bins.iter().map(|&b| b as f64).sum();
    let lit: f64 = bins.iter().skip(1).map(|&b| b as f64).sum();
    if total <= 0.0 || lit <= 0.0 {
        return None;
    }
    let mean_bin: f64 = bins.iter().enumerate().skip(1).map(|(i, &b)| (i as f64 - 1.0) * b as f64).sum::<f64>() / lit;
    let mean = (mean_bin / 62.0) as f32 * range + min_log;
    Some((mean, (bins[0] as f64 / total) as f32, (*bins.last().unwrap() as f64 / total) as f32))
}

/// OpenHL patch: the last read-back 64-bin histogram with its (min_log_lum, log_lum_range).
static OPENHL_HISTOGRAM: std::sync::Mutex<Option<(Vec<u32>, f32, f32)>> = std::sync::Mutex::new(None);

/// OpenHL patch: the last read-back histogram (bins, min_log_lum, log_lum_range), if any.
pub fn openhl_histogram() -> Option<(Vec<u32>, f32, f32)> {
    OPENHL_HISTOGRAM.lock().ok().and_then(|h| h.clone())
}

/// OpenHL patch: the latest read-back auto exposure (stops), if any.
pub fn openhl_exposure() -> Option<f32> {
    let b = OPENHL_EXPOSURE_BITS.load(core::sync::atomic::Ordering::Relaxed);
    (b != u32::MAX).then(|| f32::from_bits(b))
}

/// OpenHL patch: maps the readback buffer after the frame's commands were submitted.
fn openhl_map_exposure() {
    let Ok(mut rb) = OPENHL_EXPOSURE_RB.lock() else { return };
    if rb.state != 1 {
        return;
    }
    let Some(buffer) = rb.buffer.clone() else { return };
    rb.state = 2;
    let b2 = buffer.clone();
    buffer.slice(..).map_async(bevy_render::render_resource::MapMode::Read, move |res| {
        if res.is_ok() {
            let v = {
                let data = b2.slice(..).get_mapped_range();
                if data.len() >= 4 + 64 * 4 {
                    let bins: Vec<u32> = data[4..4 + 64 * 4].chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
                    let (min_log, range) = OPENHL_METER_RANGE.lock().map(|r| *r).unwrap_or((0.0, 1.0));
                    if let Ok(mut m) = OPENHL_METER.lock() {
                        *m = openhl_histogram_mean(&bins, min_log, range);
                    }
                    // OpenHL patch: the bins themselves (`openhl_histogram`, dungeon bisect log).
                    if let Ok(mut h) = OPENHL_HISTOGRAM.lock() {
                        *h = Some((bins.clone(), min_log, range));
                    }
                }
                f32::from_le_bytes([data[0], data[1], data[2], data[3]])
            };
            b2.unmap();
            OPENHL_EXPOSURE_BITS.store(v.to_bits(), core::sync::atomic::Ordering::Relaxed);
            OPENHL_READBACK_SEQ.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        if let Ok(mut rb) = OPENHL_EXPOSURE_RB.lock() {
            rb.state = 0;
        }
    });
}

#[derive(Resource)]
struct AutoExposureResources {
    histogram: Buffer,
}

impl Plugin for AutoExposurePlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "auto_exposure.wgsl");

        app.add_plugins(RenderAssetPlugin::<GpuAutoExposureCompensationCurve>::default())
            .init_asset::<AutoExposureCompensationCurve>()
            .register_asset_reflect::<AutoExposureCompensationCurve>();
        app.world_mut()
            .resource_mut::<Assets<AutoExposureCompensationCurve>>()
            .insert(&Handle::default(), AutoExposureCompensationCurve::default())
            .unwrap();

        app.add_plugins(ExtractComponentPlugin::<AutoExposure>::default());

        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };

        render_app
            .init_gpu_resource::<SpecializedComputePipelines<AutoExposurePipeline>>()
            .init_resource::<AutoExposureBuffers>()
            .add_systems(
                RenderStartup,
                (init_auto_exposure_pipeline, init_auto_exposure_resources),
            )
            .add_systems(ExtractSchedule, extract_buffers)
            .add_systems(
                Render,
                (
                    prepare_buffers.in_set(RenderSystems::Prepare),
                    queue_view_auto_exposure_pipelines.in_set(RenderSystems::Queue),
                    openhl_map_exposure.in_set(RenderSystems::Cleanup),
                ),
            )
            // OpenHL patch (exposure swing pass, 2026-10-18): the meter runs on the scene colour
            // BEFORE bloom, as UE 4.27 (`AddHistogramPass` reads the half-res scene colour; bloom is
            // composited later). Stock Bevy orders the two only `before(tonemapping)`, and the
            // schedule ran the meter after bloom: the sun's glow (and RC45's 1e-4 bloom floor) were
            // metered. `OPENHL_AE_PRE_BLOOM=0` (or `openhl_set_meter_pre_bloom(false)` at runtime,
            // the client's A/B sweep) = the post-bloom order. Needs reviewer approval.
            .add_systems(
                Core3d,
                (
                    auto_exposure::<OpenhlPreBloom>
                        .before(crate::bloom::bloom)
                        .before(tonemapping)
                        .run_if(openhl_meter_pre_bloom)
                        .in_set(Core3dSystems::PostProcess),
                    auto_exposure::<OpenhlPostBloom>
                        .after(crate::bloom::bloom)
                        .before(tonemapping)
                        .run_if(|| !openhl_meter_pre_bloom())
                        .in_set(Core3dSystems::PostProcess),
                ),
            );
    }
}

/// OpenHL patch: marker for the pre-bloom meter instance of [`auto_exposure`].
pub struct OpenhlPreBloom;
/// OpenHL patch: marker for the post-bloom (stock Bevy schedule) meter instance.
pub struct OpenhlPostBloom;

/// OpenHL patch: 0 = not read yet, 1 = pre-bloom, 2 = post-bloom.
static OPENHL_PRE_BLOOM: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// OpenHL patch: whether the meter runs before bloom (`OPENHL_AE_PRE_BLOOM`, default on).
pub fn openhl_meter_pre_bloom() -> bool {
    use core::sync::atomic::Ordering::Relaxed;
    match OPENHL_PRE_BLOOM.load(Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let on = !std::env::var("OPENHL_AE_PRE_BLOOM").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false"));
            OPENHL_PRE_BLOOM.store(if on { 1 } else { 2 }, Relaxed);
            on
        }
    }
}

/// OpenHL patch (sky-weighted meter, 2026-10-18): `OPENHL_AE_SKY_DEPTH=0` never binds the prepass
/// depth (the metering mask's alpha, the sky weight, is then ignored).
pub fn openhl_sky_depth_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_AE_SKY_DEPTH").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false")))
}

/// OpenHL patch: switches the meter's order against bloom at runtime (dev A/B).
pub fn openhl_set_meter_pre_bloom(on: bool) {
    OPENHL_PRE_BLOOM.store(if on { 1 } else { 2 }, core::sync::atomic::Ordering::Relaxed);
}

pub fn init_auto_exposure_resources(mut commands: Commands, render_device: Res<RenderDevice>) {
    commands.insert_resource(AutoExposureResources {
        histogram: render_device.create_buffer(&BufferDescriptor {
            label: Some("histogram buffer"),
            size: pipeline::HISTOGRAM_BIN_COUNT * 4,
            // OpenHL patch: COPY_SRC for the pre-clamp meter readback (`openhl_meter`).
            usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        }),
    });
}

fn queue_view_auto_exposure_pipelines(
    mut commands: Commands,
    pipeline_cache: Res<PipelineCache>,
    mut compute_pipelines: ResMut<SpecializedComputePipelines<AutoExposurePipeline>>,
    pipeline: Res<AutoExposurePipeline>,
    view_targets: Query<(Entity, &AutoExposure, Has<bevy_core_pipeline::prepass::DepthPrepass>, Option<&bevy_render::view::Msaa>)>,
) {
    for (entity, auto_exposure, depth_prepass, msaa) in view_targets.iter() {
        // OpenHL patch (sky-weighted meter): views with a single-sample depth prepass bind its depth.
        let sky_depth = depth_prepass && msaa.is_none_or(|m| m.samples() == 1) && openhl_sky_depth_enabled();
        let histogram_pipeline =
            compute_pipelines.specialize(&pipeline_cache, &pipeline, (AutoExposurePass::Histogram, sky_depth));
        let average_pipeline =
            compute_pipelines.specialize(&pipeline_cache, &pipeline, (AutoExposurePass::Average, sky_depth));

        commands.entity(entity).insert(ViewAutoExposurePipeline {
            histogram_pipeline,
            mean_luminance_pipeline: average_pipeline,
            compensation_curve: auto_exposure.compensation_curve.clone(),
            metering_mask: auto_exposure.metering_mask.clone(),
            sky_depth,
        });
    }
}

fn auto_exposure<M: Send + Sync + 'static>(
    view: ViewQuery<(
        &ViewUniformOffset,
        &ViewTarget,
        &ViewAutoExposurePipeline,
        &ExtractedView,
        Option<&bevy_core_pipeline::prepass::ViewPrepassTextures>,
    )>,
    pipeline_cache: Res<PipelineCache>,
    pipeline: Res<AutoExposurePipeline>,
    resources: Res<AutoExposureResources>,
    view_uniforms: Res<ViewUniforms>,
    globals_buffer: Res<GlobalsBuffer>,
    auto_exposure_buffers: Res<AutoExposureBuffers>,
    fallback: Res<FallbackImage>,
    gpu_images: Res<RenderAssets<GpuImage>>,
    compensation_curves: Res<RenderAssets<GpuAutoExposureCompensationCurve>>,
    mut ctx: RenderContext,
) {
    let view_entity = view.entity();
    let (view_uniform_offset, view_target, auto_exposure_pipeline, extracted_view, prepass) =
        view.into_inner();
    // OpenHL patch: a sky-depth pipeline needs this frame's prepass depth.
    let depth_view = prepass.and_then(|p| p.depth_view());
    if auto_exposure_pipeline.sky_depth && depth_view.is_none() {
        return;
    }

    let Some(auto_exposure_buffer) = auto_exposure_buffers.buffers.get(&view_entity) else {
        return;
    };

    let (Some(histogram_pipeline), Some(average_pipeline)) = (
        pipeline_cache.get_compute_pipeline(auto_exposure_pipeline.histogram_pipeline),
        pipeline_cache.get_compute_pipeline(auto_exposure_pipeline.mean_luminance_pipeline),
    ) else {
        return;
    };

    let view_uniforms_buffer = view_uniforms.uniforms.buffer().unwrap();
    let source = view_target.main_texture_view();

    let mask = gpu_images
        .get(&auto_exposure_pipeline.metering_mask)
        .map(|i| &i.texture_view)
        .unwrap_or(&fallback.d2.texture_view);

    let Some(compensation_curve) =
        compensation_curves.get(&auto_exposure_pipeline.compensation_curve)
    else {
        return;
    };

    let view_binding = || BufferBinding {
        buffer: view_uniforms_buffer,
        size: Some(ViewUniform::min_size()),
        offset: 0,
    };
    // OpenHL patch: the sky-depth layout adds the prepass depth at binding 9.
    let compute_bind_group = match depth_view.filter(|_| auto_exposure_pipeline.sky_depth) {
        Some(depth) => ctx.render_device().create_bind_group(
            None,
            &pipeline_cache.get_bind_group_layout(&pipeline.histogram_layout_depth),
            &BindGroupEntries::sequential((
                &globals_buffer.buffer,
                &auto_exposure_buffer.settings,
                source,
                mask,
                &compensation_curve.texture_view,
                &compensation_curve.extents,
                resources.histogram.as_entire_buffer_binding(),
                &auto_exposure_buffer.state,
                view_binding(),
                depth,
            )),
        ),
        None => ctx.render_device().create_bind_group(
            None,
            &pipeline_cache.get_bind_group_layout(&pipeline.histogram_layout),
            &BindGroupEntries::sequential((
                &globals_buffer.buffer,
                &auto_exposure_buffer.settings,
                source,
                mask,
                &compensation_curve.texture_view,
                &compensation_curve.extents,
                resources.histogram.as_entire_buffer_binding(),
                &auto_exposure_buffer.state,
                view_binding(),
            )),
        ),
    };

    let diagnostics = ctx.diagnostic_recorder();
    let diagnostics = diagnostics.as_deref();
    let time_span = diagnostics.time_span(ctx.command_encoder(), "auto_exposure");

    // OpenHL patch: on readback frames the pass splits so the histogram can be copied out before
    // `compute_average` clears it (pre-clamp meter).
    // OpenHL patch (RC41): the readback is the MAIN view's only. Every camera with auto exposure runs
    // this node (and shares `resources.histogram`), and the frame counter advanced per view: the
    // meter / exposure read back alternated between views (single-bin 100 % histograms in the
    // dungeon logs). The main view is the largest viewport this frame range has seen.
    let openhl_area = extracted_view.viewport.z as u64 * extracted_view.viewport.w as u64;
    // OpenHL patch (RC41 view census): `OPENHL_AE_VIEWLOG=1` logs every auto-exposure view about
    // every 240 node runs (render entity, viewport, its exposure state buffer).
    if std::env::var("OPENHL_AE_VIEWLOG").is_ok_and(|v| v == "1") {
        static RUNS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
        let n = RUNS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        if n % 240 < 4 {
            tracing::info!("openhl ae view: run {n} render entity {view_entity:?} viewport {:?} retained {:?} target size {:?}", extracted_view.viewport, extracted_view.retained_view_entity, view_target.main_texture().size());
        }
    }
    let openhl_main = openhl_area >= OPENHL_MAIN_AREA.load(core::sync::atomic::Ordering::Relaxed);
    if openhl_area > OPENHL_MAIN_AREA.load(core::sync::atomic::Ordering::Relaxed) {
        OPENHL_MAIN_AREA.store(openhl_area, core::sync::atomic::Ordering::Relaxed);
    }
    let openhl_rb = openhl_main && OPENHL_EXPOSURE_RB.lock().is_ok_and(|rb| rb.state == 0 && rb.frame.wrapping_add(1) % openhl_readback_period() == 0);
    {
        let mut compute_pass = ctx
            .command_encoder()
            .begin_compute_pass(&ComputePassDescriptor {
                label: Some("auto_exposure"),
                timestamp_writes: None,
            });

        compute_pass.set_bind_group(0, &compute_bind_group, &[view_uniform_offset.offset]);
        compute_pass.set_pipeline(histogram_pipeline);
        compute_pass.dispatch_workgroups(
            extracted_view.viewport.z.div_ceil(16),
            extracted_view.viewport.w.div_ceil(16),
            1,
        );
        if !openhl_rb {
            compute_pass.set_pipeline(average_pipeline);
            compute_pass.dispatch_workgroups(1, 1, 1);
        }
    }
    if openhl_rb {
        let device = ctx.render_device().clone();
        let dst = OPENHL_EXPOSURE_RB.lock().ok().map(|mut rb| {
            rb.buffer
                .get_or_insert_with(|| {
                    device.create_buffer(&BufferDescriptor {
                        label: Some("openhl exposure readback"),
                        size: 4 + pipeline::HISTOGRAM_BIN_COUNT * 4,
                        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    })
                })
                .clone()
        });
        if let Some(dst) = dst {
            ctx.command_encoder().copy_buffer_to_buffer(&resources.histogram, 0, &dst, 4, pipeline::HISTOGRAM_BIN_COUNT * 4);
            if let Ok(mut r) = OPENHL_METER_RANGE.lock() {
                let u = auto_exposure_buffer.settings.get();
                *r = (u.min_log_lum, u.log_lum_range);
            }
        }
        let mut compute_pass = ctx
            .command_encoder()
            .begin_compute_pass(&ComputePassDescriptor {
                label: Some("auto_exposure average"),
                timestamp_writes: None,
            });
        compute_pass.set_bind_group(0, &compute_bind_group, &[view_uniform_offset.offset]);
        compute_pass.set_pipeline(average_pipeline);
        compute_pass.dispatch_workgroups(1, 1, 1);
    }

    time_span.end(ctx.command_encoder());

    // OpenHL patch: exposure readback (see `OpenhlExposureReadback`), main view only.
    if let Some(mut rb) = OPENHL_EXPOSURE_RB.lock().ok().filter(|_| openhl_main) {
        rb.frame = rb.frame.wrapping_add(1);
        if rb.state == 0 && rb.frame % openhl_readback_period() == 0 {
            if let Some(src) = auto_exposure_buffer.state.buffer() {
                let device = ctx.render_device().clone();
                let dst = rb
                    .buffer
                    .get_or_insert_with(|| {
                        device.create_buffer(&BufferDescriptor {
                            label: Some("openhl exposure readback"),
                            size: 4 + pipeline::HISTOGRAM_BIN_COUNT * 4,
                            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
                            mapped_at_creation: false,
                        })
                    })
                    .clone();
                ctx.command_encoder().copy_buffer_to_buffer(src, 0, &dst, 0, 4);
                rb.state = 1;
            }
        }
    }
}
