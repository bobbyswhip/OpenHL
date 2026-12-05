//! Frame-cost instrumentation (docs/design/performance.md).
//!
//! Always on in world mode (cheap: a dozen `Instant::now()` per frame):
//! - **Main world**: wall time of the `Main` schedule, split at the start of
//!   `PostUpdate`, after the transform propagation and after the visibility checks
//!   (all boundaries are approximate: systems of a schedule run in parallel).
//! - **Render world**: wall time of the `Render` schedule, split at its system
//!   sets (views/specialize, queue, sort, prepare/batching, graph encode+submit).
//!   With pipelined rendering it runs on its own thread, in parallel with the
//!   next main-world frame: a frame costs roughly `max(main + extract, render)`.
//! - `OPENHL_PERF_GPU=1` also adds Bevy's `RenderDiagnosticsPlugin` (GPU
//!   timestamp queries per pass).
//!
//! [`PerfStats::reset`] starts a measurement window (the autopath does it when
//! the flight starts); [`PerfStats::summary`] gives the per-phase means.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Instant,
};

use bevy::{
    camera::visibility::VisibilitySystems,
    diagnostic::DiagnosticsStore,
    prelude::*,
    render::{Render, RenderApp, RenderSystems},
    transform::TransformSystems,
};

pub struct PerfPlugin;

mod suspend;

/// A frame of `gap_s` seconds that just ended was system sleep (or a frozen process), not a slow
/// frame: frame statistics and slow-frame judges leave it out (see `perf/suspend.rs`).
pub fn suspended(gap_s: f32) -> bool {
    suspend::suspended(gap_s)
}

/// Frame start, after the time update: game time skips a suspend frame (its virtual delta, already
/// clamped to the catch-up cap, becomes zero, so the fixed loop runs no catch-up ticks for hours of
/// sleep), and the suspend is logged once. Judged on both this frame's own gap and `Time<Real>`'s
/// delta: under pipelined rendering the latter can show the gap a frame later.
fn note_suspend(mut last: Local<Option<Instant>>, mut logged: Local<Option<Instant>>, real: Res<Time<Real>>, mut virt: ResMut<Time<Virtual>>, mut time: ResMut<Time>) {
    let now = Instant::now();
    let gap = last.replace(now).map_or(0.0, |l| now.duration_since(l).as_secs_f32());
    let (own, delta) = (suspended(gap), suspended(real.delta_secs()));
    if !own && !delta {
        return;
    }
    skip_game_time(&mut virt, &mut time);
    if logged.is_none_or(|t| now.duration_since(t).as_secs_f32() > suspend::MIN_GAP_S) {
        *logged = Some(now);
        info!(
            "frames: resumed after {:.0} s with the whole process stopped (system sleep); that frame is left out of the frame statistics and game time skips it",
            gap.max(real.delta_secs())
        );
    }
}

/// 1.0.8 field reports: where the pipeline compiles' time went and what the persistent cache did,
/// one `pipeline cache: at world ready:` line each time the world's initial set comes in (the
/// vendored cache logs the same at each save, `release::session::end` at exit).
fn pipeline_summary_at_ready(stream: Option<Res<crate::world::stream::WorldStream>>, mut was: Local<bool>) {
    let ready = stream.is_some_and(|s| s.initial_ready);
    if ready && !*was {
        info!("{}", bevy::render::render_resource::openhl_pipelines::summary("at world ready"));
    }
    *was = ready;
}

/// On `AppExit`, while the renderer still runs: the pipeline cache file gets what compiled since its
/// last save (once per process: `release::session::end` covers the exits that skip `AppExit`).
fn save_pipelines_on_exit(mut exit: MessageReader<AppExit>) {
    use bevy::render::render_resource::openhl_pipelines as p;
    if exit.read().count() > 0 && p::COMPILED.load(std::sync::atomic::Ordering::Relaxed) > 0 && p::save_now() != p::exit::Outcome::AlreadyRan {
        info!("{}", p::summary("at exit (AppExit)"));
    }
}

/// This frame advances game time by nothing (the elapsed time it already gained stays).
fn skip_game_time(virt: &mut Time<Virtual>, time: &mut Time) {
    virt.advance_by(std::time::Duration::ZERO);
    *time = virt.as_generic();
}

/// Main-world phases (between consecutive stamps). Baseline frame-time pass (2026-10-30): the old
/// `first..postupdate` is split at the fixed loop (First + PreUpdate = lightyear receive, input;
/// RunFixedMainLoop = avian + prediction ticks; Update = game systems).
const MAIN: [&str; 6] = ["first+preupdate", "fixed loop", "update", "transform propagate", "visibility checks", "postupdate rest..last"];
/// Render-world phases.
/// v17: the old "extract cmds, assets" phase is split in three (render-78 F: ~20 ms of it over Overland).
const RENDER: [&str; 9] = ["extract cmds", "prepare assets", "prepare meshes", "views + specialize", "queue", "sort", "prepare (batching)", "graph encode+submit", "cleanup"];

#[derive(Default)]
struct Series {
    sum: f64,
    n: u32,
    max: f32,
}

impl Series {
    fn add(&mut self, v: f32) {
        self.sum += v as f64;
        self.n += 1;
        self.max = self.max.max(v);
    }
    fn mean(&self) -> f32 {
        if self.n == 0 { 0.0 } else { (self.sum / self.n as f64) as f32 }
    }
}

#[derive(Default)]
struct Shared {
    render: [Series; 9],
    render_total: Series,
}

/// Accumulated phase times since the last [`PerfStats::reset`].
#[derive(Resource, Default)]
pub struct PerfStats {
    main: [Series; 6],
    main_total: Series,
    gpu: BTreeMap<String, Series>,
    gpu_seen: BTreeMap<String, Instant>,
    shared: Arc<Mutex<Shared>>,
}

impl PerfStats {
    pub fn reset(&mut self) {
        self.main = Default::default();
        self.main_total = Series::default();
        self.gpu.clear();
        if let Ok(mut s) = self.shared.lock() {
            *s = Shared::default();
        }
    }

    /// One line per phase (mean / max ms over the window).
    pub fn summary(&self) -> Vec<String> {
        let f = |name: &str, s: &Series| format!("{name:<30} mean {:6.2} ms  max {:6.2} ms", s.mean(), s.max);
        let mut out = vec![f("MAIN schedule", &self.main_total)];
        out.extend(MAIN.iter().zip(&self.main).map(|(n, s)| f(&format!("  {n}"), s)));
        if let Ok(s) = self.shared.lock() {
            out.push(f("RENDER schedule", &s.render_total));
            out.extend(RENDER.iter().zip(&s.render).map(|(n, s)| f(&format!("  {n}"), s)));
        }
        if !self.gpu.is_empty() {
            let mut g: Vec<(&String, &Series)> = self.gpu.iter().collect();
            g.sort_by(|a, b| b.1.mean().total_cmp(&a.1.mean()));
            for (k, s) in g.into_iter().take(48) {
                // Pass spans: `…/elapsed_gpu` (GPU time) and `…/elapsed_cpu` (render-thread encode time,
                // which attributes "graph encode+submit" per pass; WP-FL8).
                let name = k.trim_start_matches("render/");
                let label = match name.strip_suffix("/elapsed_cpu") {
                    Some(p) => format!("CPU {p}"),
                    None => format!("GPU {}", name.trim_end_matches("/elapsed_gpu")),
                };
                out.push(f(&label, s));
            }
        }
        out
    }
}

#[derive(Resource, Default)]
struct MainStamps([Option<Instant>; 7]);

#[derive(Resource, Clone)]
struct RenderShared {
    stamps: [Option<Instant>; 10],
    shared: Arc<Mutex<Shared>>,
}

/// rc90 `OPENHL_PERF_HITCH`: what this render frame's asset prepare had to upload (the biggest
/// images and meshes, extracted this frame or waiting from earlier ones), so a slow `prepare
/// assets` names its assets on the `perf hitch` line.
#[derive(Resource, Default)]
struct UploadNote(String);

/// `w x h x layers format mips MiB` of an image, `D3` marked.
fn image_note(i: &Image) -> String {
    let d = &i.texture_descriptor;
    let dim = if d.dimension == bevy::render::render_resource::TextureDimension::D3 { " D3" } else { "" };
    format!("{}x{}x{}{dim} {:?} m{} {:.1}", d.size.width, d.size.height, d.size.depth_or_array_layers, d.format, d.mip_level_count, i.data.as_ref().map_or(0, Vec::len) as f64 / 1048576.0)
}

fn note_uploads(
    mut note: ResMut<UploadNote>,
    images: Res<bevy::render::render_asset::ExtractedAssets<bevy::render::texture::GpuImage>>,
    images_q: Res<bevy::render::render_asset::PrepareNextFrameAssets<bevy::render::texture::GpuImage>>,
    meshes: Res<bevy::render::render_asset::ExtractedAssets<bevy::render::mesh::RenderMesh>>,
    meshes_q: Res<bevy::render::render_asset::PrepareNextFrameAssets<bevy::render::mesh::RenderMesh>>,
) {
    note.0.clear();
    let img: Vec<&Image> = images.extracted.iter().map(|(_, i)| i).chain(images_q.openhl_assets().map(|(_, i)| i)).collect();
    let msh: Vec<&Mesh> = meshes.extracted.iter().map(|(_, m)| m).chain(meshes_q.openhl_assets().map(|(_, m)| m)).collect();
    if img.is_empty() && msh.is_empty() {
        return;
    }
    let ib = |i: &Image| i.data.as_ref().map_or(0, Vec::len);
    let mb = |m: &Mesh| m.get_vertex_size() as usize * m.count_vertices() + m.indices().map_or(0, |x| x.len() * 4);
    let mut img = img;
    img.sort_by_key(|i| std::cmp::Reverse(ib(i)));
    let mut msh = msh;
    msh.sort_by_key(|m| std::cmp::Reverse(mb(m)));
    let mib = |b: usize| b as f64 / 1048576.0;
    let top_i: Vec<String> = img.iter().take(4).filter(|i| ib(i) >= 256 * 1024).map(|i| image_note(i)).collect();
    let top_m: Vec<String> = msh.iter().take(3).filter(|m| mb(m) >= 256 * 1024).map(|m| format!("{}v {:.1}", m.count_vertices(), mib(mb(m)))).collect();
    note.0 = format!(
        "images {} ({:.1} MiB, {} waiting) [{}]; meshes {} ({:.1} MiB, {} waiting) [{}]",
        img.len(),
        mib(img.iter().map(|i| ib(i)).sum()),
        images_q.openhl_len(),
        top_i.join(", "),
        msh.len(),
        mib(msh.iter().map(|m| mb(m)).sum()),
        meshes_q.openhl_len(),
        top_m.join(", ")
    );
}

impl Plugin for PerfPlugin {
    fn build(&self, app: &mut App) {
        let stats = PerfStats::default();
        let shared = stats.shared.clone();
        suspend::start();
        app.insert_resource(stats)
            .init_resource::<MainStamps>()
            .add_systems(First, note_suspend.after(bevy::time::TimeSystems))
            .add_systems(Last, (pipeline_summary_at_ready, save_pipelines_on_exit))
            .add_systems(First, stamp_main::<0>)
            .add_systems(
                RunFixedMainLoop,
                (
                    stamp_main::<1>.in_set(bevy::app::RunFixedMainLoopSystems::BeforeFixedMainLoop),
                    stamp_main::<2>.in_set(bevy::app::RunFixedMainLoopSystems::AfterFixedMainLoop),
                ),
            )
            .add_systems(
                PostUpdate,
                (
                    stamp_main::<3>.before(TransformSystems::Propagate).before(VisibilitySystems::CheckVisibility),
                    stamp_main::<4>.after(TransformSystems::Propagate).before(VisibilitySystems::CheckVisibility),
                    stamp_main::<5>.after(VisibilitySystems::CheckVisibility),
                ),
            )
            .add_systems(Last, finish_main);
        #[cfg(feature = "systrace")]
        app.add_systems(Last, (systrace::log_systrace, systrace::log_hitch_spans.after(finish_main)));
        if let Some(thr) = hitch_threshold() {
            info!("perf: hitch breakdown for frames over {thr} ms (OPENHL_PERF_HITCH)");
            app.init_resource::<HitchFrame>().add_systems(Last, log_hitch.after(finish_main));
        }
        if std::env::var("OPENHL_PERF_GPU").is_ok_and(|v| v == "1") {
            info!("perf: GPU pass timings on (OPENHL_PERF_GPU=1)");
            app.add_plugins(bevy::render::diagnostic::RenderDiagnosticsPlugin).add_systems(Last, collect_gpu);
            // render-61: the switch logged no pass at all. Says where the chain breaks.
            if let Some(ra) = app.get_sub_app_mut(bevy::render::RenderApp) {
                ra.add_systems(bevy::render::Render, gpu_diag_render_side);
            } else {
                warn!("perf: OPENHL_PERF_GPU: no render sub-app when PerfPlugin was built (GPU timings can't be recorded)");
            }
        }
        // `OPENHL_UNFOCUSED_CONTINUOUS=1` (baseline frame-time pass, dev): an unfocused window keeps
        // updating continuously. Bevy's default (`WinitSettings::game`) is reactive-low-power at
        // 60 Hz when unfocused, so capture windows (always unfocused) could never measure a frame
        // under 16.7 ms.
        #[cfg(not(target_arch = "wasm32"))]
        if std::env::var("OPENHL_UNFOCUSED_CONTINUOUS").is_ok_and(|v| v == "1") {
            info!("perf: unfocused window updates continuously (OPENHL_UNFOCUSED_CONTINUOUS=1)");
            app.insert_resource(bevy::winit::WinitSettings { focused_mode: bevy::winit::UpdateMode::Continuous, unfocused_mode: bevy::winit::UpdateMode::Continuous });
        }
        if std::env::var("OPENHL_PERF_HIDE_BLEND").is_ok_and(|v| v == "1") {
            app.add_systems(Update, hide_blend);
        }
        if std::env::var("OPENHL_PERF_HIDE_MASK").is_ok_and(|v| v == "1") {
            app.add_systems(Update, hide_mask);
        }
        if std::env::var("OPENHL_OCCLUSION").is_ok_and(|v| v == "1") {
            info!("perf: GPU two-phase occlusion culling on (OPENHL_OCCLUSION=1)");
            app.add_systems(Update, |mut commands: Commands, cams: Query<Entity, (With<Camera3d>, Without<bevy::render::occlusion_culling::OcclusionCulling>)>| {
                for c in &cams {
                    commands.entity(c).insert((bevy::core_pipeline::prepass::DepthPrepass, bevy::render::occlusion_culling::OcclusionCulling));
                }
            });
        }
        if std::env::var("OPENHL_PERF_NO_SUN_SHADOWS").is_ok_and(|v| v == "1") {
            app.add_systems(Last, |mut q: Query<&mut DirectionalLight>| {
                for mut l in &mut q {
                    if l.shadow_maps_enabled {
                        l.shadow_maps_enabled = false;
                    }
                }
            });
        }
        // Render lead v12 (render-66 H: the StandardMaterial and LayersExt bindless slabs, ~2.6k and
        // ~1.9k textures, were rebuilt ~0.8 times a frame each: some material is modified every
        // frame). `material churn:` lines name the materials behind it (diagnostic, cheap).
        if std::env::var("OPENHL_FRAME_PHASES").is_ok_and(|v| v == "1") || std::env::var("OPENHL_PERF_PHASES").is_ok_and(|v| v == "1") {
            app.add_systems(Last, (material_churn::<StandardMaterial>, material_churn::<crate::hlmaterial::layers::LayersMaterial>, churn_census, mirrored_object_parts));
            app.add_systems(Last, ui_dirty_census);
        }
        let phases = std::env::var("OPENHL_PERF_PHASES").is_ok_and(|v| v == "1");
        let dump = PhaseDump::default();
        let opaque_dump = OpaqueDump::default();
        let binned_dump = BinnedDump::default();
        if phases {
            app.insert_resource(dump.clone()).insert_resource(opaque_dump.clone()).insert_resource(binned_dump.clone()).add_systems(Last, log_phases);
        }
        // `OPENHL_FRAME_LOG=1`: frame-time spikes every 5 s (any mode with this plugin, e.g. play)
        // plus the render pipelines created / still compiling (docs/design/render-performance.md).
        let frame_log = std::env::var("OPENHL_FRAME_LOG").is_ok_and(|v| v == "1");
        let pipelines = PipelineCounts::default();
        if frame_log {
            app.insert_resource(pipelines.clone()).add_systems(Last, log_frames);
        }
        // `OPENHL_FRAME_CSV=<path>`: every frame's wall time (`t_s,dt_ms` per line, flushed every
        // 5 s). The perf hitch pass (2026-10-30) needs p50 / p95 / p99 over every frame of a route,
        // not only the >33 ms frames the `hitch:` lines keep.
        if let Some(path) = std::env::var_os("OPENHL_FRAME_CSV").filter(|p| !p.is_empty()) {
            match std::fs::File::create(&path) {
                Ok(f) => {
                    info!("perf: frame CSV to {} (OPENHL_FRAME_CSV)", path.to_string_lossy());
                    let mut out = std::io::BufWriter::with_capacity(64 * 1024, f);
                    let header: &[u8] = if hitch_threshold().is_some() { b"t_s,dt_ms,main_ms,render_ms,gpu_ms\n" } else { b"t_s,dt_ms\n" };
                    let _ = std::io::Write::write_all(&mut out, header);
                    app.insert_resource(FrameCsv { out, flushed_at: 0.0 }).add_systems(Last, frame_csv.after(finish_main).after(log_hitch));
                }
                Err(e) => warn!("perf: OPENHL_FRAME_CSV {}: {e}", path.to_string_lossy()),
            }
        }
        // `OPENHL_FRAME_PHASES=1`: the per-phase means (and GPU passes with `OPENHL_PERF_GPU=1`)
        // every 5 s, then a fresh window — for A/B runs in play mode (docs/design/npc-schedules.md §5).
        let frame_phases = std::env::var("OPENHL_FRAME_PHASES").is_ok_and(|v| v == "1");
        if frame_phases {
            app.add_systems(Last, log_phase_window.after(finish_main));
        } else {
            app.add_systems(Last, log_frame_minute.after(finish_main));
        }
        // `OPENHL_PERF_AB=<s>`: in-session A/B of the round-5 main-thread changes, flipped every
        // <s> seconds (logged as `perf ab: mode ...`), so both sides share the machine's load.
        if let Some(s) = std::env::var("OPENHL_PERF_AB").ok().and_then(|v| v.parse::<f32>().ok()).filter(|s| *s >= 5.0) {
            info!("perf: in-session A/B every {s} s (OPENHL_PERF_AB)");
            app.insert_resource(PerfAb { period: s, ..default() }).add_systems(First, perf_ab);
        }
        // Entity / view census every 5 s (docs/design/render-performance.md round 5): what the
        // main-thread visibility and transform passes iterate, and how much of it changes per frame.
        let census = phases || frame_phases || std::env::var("OPENHL_PERF_CENSUS").is_ok_and(|v| v == "1");
        if census {
            // Review check D4: masked StandardMaterials whose cut-out the prepass can't reproduce.
            app.add_systems(Last, mask_census);
            app.add_systems(Last, (log_census, light_census, storage_census));
            add_light_timers(app);
        }
        if std::env::var("OPENHL_PREPARE_SPLIT").is_ok_and(|v| v == "1") {
            app.add_systems(Last, mesh_churn);
        }
        let Some(render_app) = app.get_sub_app_mut(RenderApp) else { return };
        if std::env::var("OPENHL_PREPARE_SPLIT").is_ok_and(|v| v == "1") {
            add_prepare_split(render_app);
        }
        if frame_log {
            render_app.insert_resource(pipelines).add_systems(Render, count_pipelines.in_set(RenderSystems::Cleanup));
        }
        if census {
            render_app.add_systems(Render, tri_census.after(RenderSystems::PhaseSort).before(RenderSystems::Prepare));
        }
        // `OPENHL_PREPASS_AUDIT=1` (review check D3 of the read-only main-pass depth): main-pass
        // entities of prepass-enabled materials missing from the prepass phases, every frame.
        if std::env::var("OPENHL_PREPASS_AUDIT").is_ok_and(|v| v == "1") {
            render_app.add_systems(Render, prepass_audit.after(RenderSystems::QueueMeshes).before(RenderSystems::PhaseSort));
        }
        if phases {
            render_app.insert_resource(dump).insert_resource(opaque_dump).insert_resource(binned_dump).add_systems(Render, grab_phases.after(RenderSystems::PhaseSort).before(RenderSystems::Prepare));
        }
        use RenderSystems as R;
        if hitch_threshold().is_some() {
            use bevy::render::{mesh::{RenderMesh, allocator::allocate_and_free_meshes}, render_asset::prepare_assets, texture::GpuImage};
            render_app.init_resource::<UploadNote>().add_systems(
                Render,
                note_uploads.in_set(R::PrepareAssets).before(prepare_assets::<GpuImage>).before(prepare_assets::<RenderMesh>).before(allocate_and_free_meshes),
            );
        }
        render_app.insert_resource(RenderShared { stamps: [None; 10], shared }).add_systems(
            Render,
            (
                stamp_render::<0>.before(R::ExtractCommands),
                stamp_render::<1>.after(R::ExtractCommands).before(R::PrepareAssets),
                stamp_render::<2>.after(R::PrepareAssets).before(R::PrepareMeshes),
                stamp_render::<3>.after(R::PrepareMeshes).before(R::CreateViews),
                stamp_render::<4>.after(R::PrepareViews).before(R::Queue),
                stamp_render::<5>.after(R::Queue).before(R::PhaseSort),
                stamp_render::<6>.after(R::PhaseSort).before(R::Prepare),
                stamp_render::<7>.after(R::Prepare).before(R::Render),
                stamp_render::<8>.after(R::Render).before(R::Cleanup),
                stamp_render::<9>.after(R::PostCleanup),
            ),
        );
    }
}

/// (ready, compiling or queued, failed) render pipelines, from the render world.
#[derive(Resource, Clone, Default)]
struct PipelineCounts(Arc<Mutex<(usize, usize, usize)>>);

fn count_pipelines(cache: Res<bevy::render::render_resource::PipelineCache>, counts: Res<PipelineCounts>, mut n: Local<u32>) {
    *n += 1;
    if !n.is_multiple_of(30) {
        return;
    }
    use bevy::render::render_resource::CachedPipelineState as S;
    let mut c = (0, 0, 0);
    for p in cache.pipelines() {
        match p.state {
            S::Ok(_) => c.0 += 1,
            S::Queued | S::Creating(_) => c.1 += 1,
            S::Err(_) => c.2 += 1,
        }
    }
    if let Ok(mut d) = counts.0.lock() {
        *d = c;
    }
}

/// `OPENHL_FRAME_LOG=1`: frame times over the last 5 s (p50 / p99 / max, hitches) + pipeline counts.
fn log_frames(time: Res<Time<Real>>, counts: Res<PipelineCounts>, mut buf: Local<Vec<f32>>, mut since: Local<f32>, mut total: Local<(u64, u64, u64, u64)>) {
    let dt = time.delta_secs() * 1000.0;
    if suspended(time.delta_secs()) {
        return;
    }
    buf.push(dt);
    total.0 += 1;
    total.1 += (dt > 33.4) as u64;
    total.2 += (dt > 50.0) as u64;
    total.3 += (dt > 100.0) as u64;
    let now = time.elapsed_secs();
    if now - *since < 5.0 {
        return;
    }
    *since = now;
    let mut v = std::mem::take(&mut *buf);
    v.sort_by(f32::total_cmp);
    let q = |p: f32| v.get(((v.len().saturating_sub(1)) as f32 * p).round() as usize).copied().unwrap_or(0.0);
    let mean = v.iter().sum::<f32>() / v.len().max(1) as f32;
    let over = |t: f32| v.iter().filter(|x| **x > t).count();
    let (ok, pending, err) = counts.0.lock().map(|c| *c).unwrap_or_default();
    info!(
        "frame log t={now:.0}s: {} frames, mean {mean:.2} ms, p50 {:.2}, p99 {:.2}, max {:.2} | >33 ms {} >50 ms {} >100 ms {} | total frames {} (>33 {} >50 {} >100 {}) | pipelines ready {ok}, compiling {pending}, failed {err}",
        v.len(),
        q(0.5),
        q(0.99),
        v.last().copied().unwrap_or(0.0),
        over(33.4),
        over(50.0),
        over(100.0),
        total.0,
        total.1,
        total.2,
        total.3
    );
}

/// `OPENHL_FRAME_CSV`: the writer and when it was last flushed.
#[derive(Resource)]
struct FrameCsv {
    out: std::io::BufWriter<std::fs::File>,
    flushed_at: f32,
}

/// One `t_s,dt_ms` line per frame (see [`FrameCsv`]).
fn frame_csv(time: Res<Time<Real>>, mut csv: ResMut<FrameCsv>, hitch: Option<Res<HitchFrame>>) {
    use std::io::Write;
    let now = time.elapsed_secs();
    match hitch {
        Some(h) => {
            let (m, r, g) = h.csv;
            let _ = writeln!(csv.out, "{now:.4},{:.3},{m:.2},{r:.2},{g:.2}", time.delta_secs() * 1000.0);
        }
        None => {
            let _ = writeln!(csv.out, "{now:.4},{:.3}", time.delta_secs() * 1000.0);
        }
    }
    if now - csv.flushed_at >= 5.0 {
        csv.flushed_at = now;
        let _ = csv.out.flush();
    }
}

/// `OPENHL_FRAME_PHASES=1`: [`PerfStats::summary`] over the last 5 s, one line, then reset.
fn log_phase_window(time: Res<Time<Real>>, mut stats: ResMut<PerfStats>, mut since: Local<f32>) {
    let now = time.elapsed_secs();
    if now - *since < 5.0 {
        return;
    }
    *since = now;
    let line = stats.summary().iter().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join(" | ");
    info!("frame phases t={now:.0}s: {line}");
    {
        use std::sync::atomic::Ordering::Relaxed;
        static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let total = crate::HEAP_ALLOCATED.load(Relaxed);
        let rate = total.saturating_sub(LAST.swap(total, Relaxed)) as f64 / 5.0 / (1024.0 * 1024.0);
        info!("rust heap: {:.0} MiB live, {rate:.0} MiB/s allocated", crate::HEAP_LIVE.load(Relaxed) as f64 / (1024.0 * 1024.0));
    }
    // Vendored bevy_render deferred mesh drops (OPENHL_DEFERRED_DROP, bounded queue).
    let (now_q, peak_q, full) = bevy::render::render_asset::openhl_dropper_stats();
    info!("asset dropper: {now_q} waiting, peak {peak_q} over the window, {full} dropped in place (queue full)");
    stats.reset();
}

/// Every minute, one line: the frame rate and where the frame went (main and render schedule phase
/// means over that minute), so a player's report says what a slow machine is slow at.
fn log_frame_minute(time: Res<Time<Real>>, stats: Res<PerfStats>, mut window: Local<(f32, u32, f32)>, mut seen: Local<Vec<(f64, u32)>>) {
    let now = time.elapsed_secs();
    if suspended(time.delta_secs()) {
        // System sleep: neither a frame nor time of this minute.
        window.0 += time.delta_secs();
        return;
    }
    window.1 += 1;
    window.2 = window.2.max(time.delta_secs() * 1000.0);
    let secs = now - window.0;
    if secs < 60.0 {
        return;
    }
    // Means since the last line: the series keep running totals (the autopath summary reads them whole).
    let mut totals: Vec<(f64, u32)> = std::iter::once(&stats.main_total).chain(&stats.main).map(|s| (s.sum, s.n)).collect();
    if let Ok(s) = stats.shared.lock() {
        totals.extend(std::iter::once(&s.render_total).chain(&s.render).map(|s| (s.sum, s.n)));
    }
    let mean = |i: usize| {
        let (sum, n) = totals.get(i).copied().unwrap_or_default();
        let (sum0, n0) = seen.get(i).copied().filter(|(_, n0)| *n0 <= n).unwrap_or_default();
        if n > n0 { (sum - sum0) / (n - n0) as f64 } else { 0.0 }
    };
    let phases = |at: usize, names: &[&str]| names.iter().enumerate().map(|(i, n)| format!("{n} {:.1}", mean(at + 1 + i))).collect::<Vec<_>>().join(", ");
    info!(
        "frames: {:.0} fps, mean {:.1} ms, worst {:.0} ms{} | main {:.1} ms ({}) | render {:.1} ms ({})",
        window.1 as f32 / secs,
        secs * 1000.0 / window.1 as f32,
        window.2,
        if on_battery() { ", on battery" } else { "" },
        mean(0),
        phases(0, &MAIN),
        mean(1 + MAIN.len()),
        phases(1 + MAIN.len(), &RENDER)
    );
    *seen = totals;
    *window = (now, 0, 0.0);
}

/// True on a laptop running from its battery (Windows throttles the CPU and graphics card then).
fn on_battery() -> bool {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct PowerStatus {
            ac_line: u8,
            battery_flag: u8,
            battery_percent: u8,
            status_flag: u8,
            battery_life_s: u32,
            battery_full_life_s: u32,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetSystemPowerStatus(status: *mut PowerStatus) -> i32;
        }
        let mut p = PowerStatus::default();
        // SAFETY: `p` is a valid SYSTEM_POWER_STATUS for the call to fill.
        unsafe { GetSystemPowerStatus(&mut p) != 0 && p.ac_line == 0 }
    }
    #[cfg(not(windows))]
    false
}

/// `OPENHL_PERF_AB` state: the period and the current side.
#[derive(Resource, Default)]
struct PerfAb {
    period: f32,
    next: f32,
    stock: bool,
}

/// Flips the round-5 switches together: Bevy's culling patch (`FAST_CULL`, vendored
/// bevy_camera / bevy_light) and the texture streamer's parallel demand pass.
fn perf_ab(time: Res<Time<Real>>, mut ab: ResMut<PerfAb>, #[cfg(not(target_arch = "wasm32"))] ts: Option<ResMut<crate::texstream::TexStreamSettings>>) {
    let now = time.elapsed_secs();
    if now < ab.next {
        return;
    }
    if ab.next > 0.0 {
        ab.stock = !ab.stock;
    }
    ab.next = now + ab.period;
    let fast = !ab.stock;
    bevy::camera::visibility::FAST_CULL.store(fast, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(mut ts) = ts {
        ts.parallel_pass = fast;
    }
    info!("perf ab: mode {} at t={now:.0}s", if fast { "fast" } else { "stock" });
}

type CensusMesh<'a> = (
    &'a InheritedVisibility,
    &'a ViewVisibility,
    Has<bevy::camera::visibility::VisibilityRange>,
    Has<bevy::light::NotShadowCaster>,
    Has<bevy::camera::visibility::NoCpuCulling>,
    Has<bevy::mesh::skinning::SkinnedMesh>,
    Has<crate::world::tier::TierMember>,
);

/// Entity census (every 5 s): entities by kind, render views, and per-frame churn (entities whose
/// `Transform` / `GlobalTransform` / `ViewVisibility` changed on the sampled frame). The `Changed`
/// queries see one frame because the system runs every frame (and returns early).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn log_census(
    time: Res<Time<Real>>,
    mut since: Local<f32>,
    all: Query<()>,
    meshes: Query<CensusMesh, With<Mesh3d>>,
    transforms: Query<(Has<ChildOf>, Has<Children>), With<GlobalTransform>>,
    changed_gt: Query<(Has<Mesh3d>, Has<crate::world::tier::TierMember>, Has<ChildOf>), Changed<GlobalTransform>>,
    changed_t: Query<Has<Mesh3d>, Changed<Transform>>,
    changed_vv: Query<(), (Changed<ViewVisibility>, With<Mesh3d>)>,
    changed_vis: Query<(), Changed<Visibility>>,
    cams: Query<&Camera>,
    dirs: Query<(&DirectionalLight, Option<&bevy::light::cascade::Cascades>)>,
    points: Query<&PointLight>,
    spots: Query<&SpotLight>,
) {
    let now = time.elapsed_secs();
    if now - *since < 5.0 {
        return;
    }
    *since = now;
    // [total, inherited-visible, view-visible, ranged, no shadow, gpu-culled, skinned, tier]
    let mut m = [0usize; 8];
    for (iv, vv, ranged, no_shadow, gpu, skinned, tier) in &meshes {
        for (i, b) in [true, iv.get(), vv.get(), ranged, no_shadow, gpu, skinned, tier].into_iter().enumerate() {
            m[i] += b as usize;
        }
    }
    let (mut tf, mut tf_child, mut tf_parent) = (0, 0, 0);
    for (child, parent) in &transforms {
        tf += 1;
        tf_child += child as usize;
        tf_parent += parent as usize;
    }
    // Changed GlobalTransform: [total, meshes, tier meshes, children (joints, attached parts)]
    let mut g = [0usize; 4];
    for (mesh, tier, child) in &changed_gt {
        for (i, b) in [true, mesh, mesh && tier, child].into_iter().enumerate() {
            g[i] += b as usize;
        }
    }
    let (t_all, t_mesh) = changed_t.iter().fold((0, 0), |(a, b), mesh| (a + 1, b + mesh as usize));
    let cams_on = cams.iter().filter(|c| c.is_active).count();
    let cascades: usize = dirs.iter().filter(|(l, _)| l.shadow_maps_enabled).map(|(_, c)| c.map_or(0, |c| c.cascades.values().map(Vec::len).max().unwrap_or(0))).sum();
    let pts = points.iter().filter(|l| l.shadow_maps_enabled).count();
    let sps = spots.iter().filter(|l| l.shadow_maps_enabled).count();
    info!(
        "perf census t={now:.0}s: {} entities | meshes {} (hierarchy-visible {}, drawn by some view {}, VisibilityRange {}, NotShadowCaster {}, NoCpuCulling {}, skinned {}, tier {}) | transforms {tf} ({tf_child} children, {tf_parent} parents) | this frame: Transform changed {t_all} ({t_mesh} meshes), GlobalTransform changed {} ({} meshes, {} tier meshes, {} children), ViewVisibility flips {}, Visibility changed {} | views: {cams_on} cameras, {cascades} sun cascades, {pts} shadowed point lights (x6 faces), {sps} shadowed spot lights; {} lights total",
        all.iter().count(),
        m[0],
        m[1],
        m[2],
        m[3],
        m[4],
        m[5],
        m[6],
        m[7],
        g[0],
        g[1],
        g[2],
        g[3],
        changed_vv.iter().count(),
        changed_vis.iter().count(),
        points.iter().count() + spots.iter().count(),
    );
}

fn span_ms(a: Option<Instant>, b: Option<Instant>) -> Option<f32> {
    match (a, b) {
        (Some(a), Some(b)) if b >= a => Some((b - a).as_secs_f32() * 1000.0),
        _ => None,
    }
}

fn stamp_main<const I: usize>(mut s: ResMut<MainStamps>) {
    s.0[I] = Some(Instant::now());
}

fn finish_main(mut s: ResMut<MainStamps>, mut stats: ResMut<PerfStats>, hitch: Option<ResMut<HitchFrame>>) {
    s.0[6] = Some(Instant::now());
    let st = std::mem::take(&mut s.0);
    // System sleep inside the main schedule: not a phase time.
    if span_ms(st[0], st[6]).is_some_and(|t| suspended(t / 1000.0)) {
        return;
    }
    let mut frame = [0.0f32; 7];
    if let Some(t) = span_ms(st[0], st[6]) {
        stats.main_total.add(t);
        frame[0] = t;
    }
    for i in 0..6 {
        if let Some(t) = span_ms(st[i], st[i + 1]) {
            stats.main[i].add(t);
            frame[i + 1] = t;
        }
    }
    if let Some(mut h) = hitch {
        h.main = frame;
        h.first = st[0];
    }
}

/// rc89 `OPENHL_PERF_HITCH=<ms>`: frames longer than this get a `perf hitch:` line (the main
/// phases of the frame that ran long, the slowest render frame that finished during it, the GPU
/// pass sum with `OPENHL_PERF_GPU=1`), and `OPENHL_FRAME_CSV` gains `main_ms,render_ms,gpu_ms`
/// columns. Diagnostic only.
pub fn hitch_threshold() -> Option<f32> {
    static V: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_PERF_HITCH").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| *v > 0.0))
}

/// rc93 perf: one switch (`OPENHL_REGROW_INDEX`, `OPENHL_VRAM_BREAKDOWN_SLICED`,
/// `OPENHL_TERRAIN_COLLIDER_ASYNC`, `OPENHL_MESH_FIX_ASYNC`): on with `<name>=1`, off with `=0`,
/// otherwise its shipped `default`.
pub fn rc93_switch(name: &str, default: bool) -> bool {
    match std::env::var(name).map(|v| v.trim().to_ascii_lowercase()) {
        Ok(v) if v == "0" || v == "off" => false,
        Ok(v) if v == "1" || v == "on" => true,
        _ => default,
    }
}

/// The current main frame's phase times ([total, MAIN...]) and the newest GPU pass sum.
#[derive(Resource, Default)]
struct HitchFrame {
    main: [f32; 7],
    /// rc90: when this main frame's `First` began.
    first: Option<Instant>,
    /// Sum of the top-level GPU pass spans that arrived this main frame (0 = none arrived).
    gpu: f32,
    /// What the CSV writes for the frame just measured: (main of the previous frame, render, gpu).
    csv: (f32, f32, f32),
}

/// Render frames finished recently: (finish time, [total, RENDER...]).
type RecentRender = Mutex<std::collections::VecDeque<(Instant, [f32; 10], String)>>;

fn recent_render() -> &'static RecentRender {
    static R: std::sync::OnceLock<RecentRender> = std::sync::OnceLock::new();
    R.get_or_init(Default::default)
}

/// The slowest render frame that finished in the last `window_ms`.
fn slowest_render(window_ms: f32) -> Option<([f32; 10], String)> {
    let now = Instant::now();
    let q = recent_render().lock().ok()?;
    q.iter().filter(|(t, ..)| now.duration_since(*t).as_secs_f32() * 1000.0 <= window_ms).max_by(|a, b| a.1[0].total_cmp(&b.1[0])).map(|(_, r, n)| (*r, n.clone()))
}

/// `Time<Real>`'s delta (read in `Last`) is the previous main frame's duration: that frame's
/// phases are the ones kept from the last run.
fn log_hitch(time: Res<Time<Real>>, mut h: ResMut<HitchFrame>, mut prev_main: Local<[f32; 7]>, mut prev_wait: Local<u32>, mut prev_first: Local<Option<Instant>>) {
    let Some(thr) = hitch_threshold() else { return };
    // rc90: the previous frame's own length (its `First` to this one's), the frame whose phases
    // `prev_main` holds. `Time<Real>`'s delta lags the main phases under pipelined rendering (a
    // 172 ms `update` showed on the line before its 188 ms frame), so the line measures its own.
    let dt = match (std::mem::replace(&mut *prev_first, h.first), h.first) {
        (Some(a), Some(b)) if b > a => (b - a).as_secs_f32() * 1000.0,
        _ => time.delta_secs() * 1000.0,
    };
    // rc90: the capture canvas' GPU wait (`shot::canvas_pace`, also in `Last`, either side of this
    // system): this frame's and the previous one's.
    let wait_now = crate::shot::CANVAS_WAIT_US.swap(0, std::sync::atomic::Ordering::Relaxed);
    let gpu_wait = (wait_now + std::mem::replace(&mut *prev_wait, wait_now)) as f32 / 1000.0;
    let main = *prev_main;
    *prev_main = h.main;
    // The render frame beside the slow main frame finished within it or during this one.
    let (render, uploads) = slowest_render(dt + h.main[0] + 2.0).unwrap_or_default();
    h.csv = (main[0], render[0], h.gpu);
    if dt > thr && !suspended(dt / 1000.0) {
        let m = MAIN.iter().zip(&main[1..]).filter(|(_, v)| **v >= 0.5).map(|(n, v)| format!("{n} {v:.1}")).collect::<Vec<_>>().join(", ");
        let r = RENDER.iter().zip(&render[1..]).filter(|(_, v)| **v >= 0.5).map(|(n, v)| format!("{n} {v:.1}")).collect::<Vec<_>>().join(", ");
        // rc90: the render frame's uploads (`note_uploads`) when its asset prepare ran long.
        let up = if render[2] >= 4.0 && !uploads.is_empty() { format!(" | uploads: {uploads}") } else { String::new() };
        info!("perf hitch t={:.3} dt {dt:.1} ms | main {:.1} ms ({m}) | render {:.1} ms ({r}) | gpu {:.1} ms | gpu wait {gpu_wait:.1} ms{up}", time.elapsed_secs(), main[0], render[0], h.gpu);
    }
    h.gpu = 0.0;
}

/// rc90 `OPENHL_PERF_HITCH`: render frames bucketed by the MiB their asset prepare wrote (Bevy's
/// `RenderAssetBytesPerFrameLimiter`): frames, mean and max `prepare assets` ms per bucket, logged
/// every 5 s as `upload cost:` (what a MiB of upload costs the render thread on this machine).
#[derive(Default)]
struct UploadCost {
    since: Option<Instant>,
    /// Per bucket: frames, prepare ms sum, max, MiB sum.
    b: [(u32, f32, f32, f32); 6],
}

const UPLOAD_BUCKETS: [f32; 6] = [0.0, 1.0, 4.0, 8.0, 16.0, 32.0];

impl UploadCost {
    fn add(&mut self, mib: f32, ms: f32) {
        let i = UPLOAD_BUCKETS.iter().rposition(|lo| mib >= *lo).unwrap_or(0);
        let b = &mut self.b[i];
        *b = (b.0 + 1, b.1 + ms, b.2.max(ms), b.3 + mib);
        let since = *self.since.get_or_insert_with(Instant::now);
        if since.elapsed().as_secs_f32() < 5.0 {
            return;
        }
        let parts: Vec<String> = UPLOAD_BUCKETS
            .iter()
            .zip(&self.b)
            .filter(|(_, b)| b.0 > 0)
            .map(|(lo, b)| format!(">={lo} MiB: {} frames, {:.1} MiB avg, prepare {:.1} ms avg {:.1} max", b.0, b.3 / b.0 as f32, b.1 / b.0 as f32, b.2))
            .collect();
        info!("upload cost: {}", parts.join(" | "));
        *self = UploadCost { since: Some(Instant::now()), ..default() };
    }
}

fn stamp_render<const I: usize>(
    mut r: ResMut<RenderShared>,
    note: Option<ResMut<UploadNote>>,
    bpf: Option<Res<bevy::render::render_asset::RenderAssetBytesPerFrameLimiter>>,
    mut cost: Local<UploadCost>,
) {
    r.stamps[I] = Some(Instant::now());
    // The limiter resets in Cleanup: its count is read right after PrepareAssets.
    if I == 2
        && note.is_some()
        && let (Some(bpf), Some(ms)) = (bpf, span_ms(r.stamps[1], r.stamps[2]))
    {
        cost.add(bpf.bytes_written.load(std::sync::atomic::Ordering::Relaxed) as f32 / 1048576.0, ms);
    }
    if I != 9 {
        return;
    }
    let note = note.map(|mut n| std::mem::take(&mut n.0)).unwrap_or_default();
    let st = std::mem::take(&mut r.stamps);
    let Ok(mut s) = r.shared.lock() else { return };
    let mut frame = [0.0f32; 10];
    if let Some(t) = span_ms(st[0], st[9]) {
        s.render_total.add(t);
        frame[0] = t;
    }
    for i in 0..9 {
        if let Some(t) = span_ms(st[i], st[i + 1]) {
            s.render[i].add(t);
            frame[i + 1] = t;
        }
    }
    drop(s);
    if hitch_threshold().is_some()
        && let Ok(mut q) = recent_render().lock()
    {
        q.push_back((Instant::now(), frame, note));
        while q.len() > 8 {
            q.pop_front();
        }
    }
}

/// `OPENHL_PERF_PHASES=1`: every ~2 s, the transparent-phase items of each view
/// (main-world entities), logged by material name.
#[derive(Resource, Clone, Default)]
struct PhaseDump(Arc<Mutex<Vec<Vec<Entity>>>>);

/// Opaque-phase draw-call shape, summed over every view (docs/design/performance.md
/// "render diagnostics"): how many of the courtyard's opaque meshes land in one
/// multi-draw-indirect batch set vs. a GPU-instanced bin vs. their own unbatched draw
/// call — the number to watch for the "static-copy takeover un-merges batching"
/// hypothesis (`OPENHL_OBJECTS=0` / `OPENHL_CLAIM=0` A/B).
#[derive(Clone, Copy, Debug, Default)]
struct OpaqueShape {
    /// Distinct multi-draw-indirect batch sets (~that many indirect draw calls,
    /// each covering every bin/mesh sharing a pipeline).
    multidraw_sets: usize,
    /// GPU-instanced bins not in a multidraw set (~one draw call each).
    batchable_bins: usize,
    /// Entities inside those instanced bins.
    batchable_items: usize,
    /// Entities each drawn in their own, unbatched draw call.
    unbatchable_items: usize,
    /// Distinct pipelines, material slabs, vertex slabs, index slabs among the batch sets.
    distinct: [usize; 4],
}
#[derive(Resource, Clone, Default)]
struct OpaqueDump(Arc<Mutex<OpaqueShape>>);

/// Every binned phase's draw-call shape (`OPENHL_PERF_PHASES=1`): views, multidraw batch
/// sets, instanced bins, unbatched items per phase type (docs/design/render-performance.md).
#[derive(Resource, Clone, Default)]
struct BinnedDump(Arc<Mutex<Vec<PhaseShape>>>);

/// (phase name, views, shape).
type PhaseShape = (&'static str, usize, OpaqueShape);

/// Hashes of a batch set key's pipeline, material slab, vertex slab and index slab.
trait KeyFields {
    fn fields(&self) -> [u64; 4];
}

fn h<T: std::hash::Hash>(t: &T) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    BuildHasherDefault::<DefaultHasher>::default().hash_one(t)
}

macro_rules! key_fields {
    ($($t:ty),*) => {$(
        impl KeyFields for $t {
            fn fields(&self) -> [u64; 4] {
                [h(&self.pipeline), h(&self.material_bind_group_index), h(&self.slabs.vertex_slab_id), h(&self.slabs.index_slab_id)]
            }
        }
    )*};
}
key_fields!(bevy::core_pipeline::core_3d::Opaque3dBatchSetKey, bevy::core_pipeline::prepass::OpaqueNoLightmap3dBatchSetKey, bevy::pbr::ShadowBatchSetKey);

fn shape_of<BPI: bevy::render::render_phase::BinnedPhaseItem>(
    phases: &bevy::render::render_phase::ViewBinnedRenderPhases<BPI>,
) -> (usize, OpaqueShape)
where
    BPI::BatchSetKey: KeyFields,
{
    let mut shape = OpaqueShape::default();
    // What splits the batch sets: distinct values of each key field.
    let mut distinct: [std::collections::HashSet<u64>; 4] = Default::default();
    for phase in phases.0.values() {
        for k in phase.multidrawable_meshes.keys() {
            for (set, v) in distinct.iter_mut().zip(k.fields()) {
                set.insert(v);
            }
        }
        shape.multidraw_sets += phase.multidrawable_meshes.len();
        shape.batchable_bins += phase.batchable_meshes.len();
        shape.batchable_items += phase.batchable_meshes.values().map(|b| b.entities().len()).sum::<usize>();
        shape.unbatchable_items += phase.unbatchable_meshes.values().map(|u| u.entities.len()).sum::<usize>();
    }
    shape.distinct = [distinct[0].len(), distinct[1].len(), distinct[2].len(), distinct[3].len()];
    (phases.0.len(), shape)
}

#[allow(clippy::too_many_arguments)]
fn grab_phases(
    dump: Res<PhaseDump>,
    opaque_dump: Res<OpaqueDump>,
    binned_dump: Res<BinnedDump>,
    transparent: Res<bevy::render::render_phase::ViewSortedRenderPhases<bevy::core_pipeline::core_3d::Transparent3d>>,
    opaque: Res<bevy::render::render_phase::ViewBinnedRenderPhases<bevy::core_pipeline::core_3d::Opaque3d>>,
    mask: Res<bevy::render::render_phase::ViewBinnedRenderPhases<bevy::core_pipeline::core_3d::AlphaMask3d>>,
    pre: Res<bevy::render::render_phase::ViewBinnedRenderPhases<bevy::core_pipeline::prepass::Opaque3dPrepass>>,
    pre_mask: Res<bevy::render::render_phase::ViewBinnedRenderPhases<bevy::core_pipeline::prepass::AlphaMask3dPrepass>>,
    shadow: Res<bevy::render::render_phase::ViewBinnedRenderPhases<bevy::pbr::Shadow>>,
    allocators: Option<Res<bevy::pbr::MaterialBindGroupAllocators>>,
    mut n: Local<u32>,
) {
    *n += 1;
    if !n.is_multiple_of(120) {
        return;
    }
    let views: Vec<Vec<Entity>> = transparent.values().map(|p| p.items.keys().map(|(_, m)| m.id()).collect()).collect();
    if let Ok(mut d) = dump.0.lock() {
        *d = views;
    }
    let (_, shape) = shape_of(&opaque);
    if let Ok(mut d) = opaque_dump.0.lock() {
        *d = shape;
    }
    let all = vec![
        ("Opaque3d", shape_of(&opaque)),
        ("AlphaMask3d", shape_of(&mask)),
        ("Opaque3dPrepass", shape_of(&pre)),
        ("AlphaMask3dPrepass", shape_of(&pre_mask)),
        ("Shadow", shape_of(&shadow)),
    ];
    if let Some(a) = allocators {
        for (ty, alloc) in a.iter() {
            info!("perf: material allocator {ty:?}: {} bindless slabs, {} allocated resources", alloc.slab_count(), alloc.allocations());
        }
    }
    if let Ok(mut d) = binned_dump.0.lock() {
        *d = all.into_iter().map(|(n, (v, s))| (n, v, s)).collect();
    }
}

#[allow(clippy::too_many_arguments)]
fn log_phases(
    cam_vis: Query<&bevy::camera::visibility::VisibleEntities, With<Camera3d>>,
    casc_vis: Query<&bevy::camera::visibility::CascadesVisibleEntities>,
    dump: Res<PhaseDump>,
    opaque_dump: Res<OpaqueDump>,
    binned_dump: Res<BinnedDump>,
    names: Query<&bevy::gltf::GltfMaterialName>,
    tfs: Query<&GlobalTransform>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    ranges: Query<&bevy::camera::visibility::VisibilityRange>,
) {
    let Some(views) = dump.0.lock().ok().map(|mut d| std::mem::take(&mut *d)) else { return };
    if views.is_empty() {
        return;
    }
    if let Ok(s) = opaque_dump.0.lock() {
        let draws = s.multidraw_sets + s.batchable_bins + s.unbatchable_items;
        info!(
            "perf: opaque draw shape: ~{draws} draw calls ({} multidraw sets, {} instanced bins over {} items, {} unbatched single-entity draws)",
            s.multidraw_sets, s.batchable_bins, s.batchable_items, s.unbatchable_items
        );
    }
    if let Ok(all) = binned_dump.0.lock() {
        for (name, views, s) in all.iter() {
            info!(
                "perf: phase {name}: {views} views, {} multidraw sets, {} instanced bins over {} items, {} unbatched; distinct pipelines {} / material slabs {} / vertex slabs {} / index slabs {}",
                s.multidraw_sets,
                s.batchable_bins,
                s.batchable_items,
                s.unbatchable_items,
                s.distinct[0],
                s.distinct[1],
                s.distinct[2],
                s.distinct[3]
            );
        }
    }
    for v in &cam_vis {
        info!("perf: camera visible meshes {}", v.get(std::any::TypeId::of::<Mesh3d>()).len());
    }
    for c in &casc_vis {
        for (_, cascades) in &c.entities {
            let n: Vec<usize> = cascades.iter().map(|x| x.entities.len()).collect();
            info!("perf: cascade visible meshes {n:?}");
        }
    }
    let cam = cams.iter().next().map_or(Vec3::ZERO, |c| c.translation());
    for (i, v) in views.iter().enumerate() {
        let mut by: std::collections::HashMap<&str, usize> = Default::default();
        let mut hist = [0usize; 6];
        for e in v {
            *by.entry(names.get(*e).map_or("(other)", |n| n.0.as_str())).or_default() += 1;
            if let Ok(t) = tfs.get(*e) {
                let d = t.translation().distance(cam);
                hist[[10.0, 25.0, 50.0, 100.0, 200.0].iter().position(|x| d < *x).unwrap_or(5)] += 1;
            }
        }
        let ranged = v.iter().filter(|e| ranges.contains(**e)).count();
        // Merged cells sit at a cell centre with an identity rotation and unit scale.
        let merged = v.iter().filter(|e| !ranges.contains(**e) && tfs.get(**e).is_ok_and(|t| t.affine().matrix3 == bevy::math::Mat3A::IDENTITY)).count();
        info!("perf: view {i}: {merged} merged-cell items, {} other un-ranged", v.len() - ranged - merged);
        info!("perf: view {i}: transparent by distance <10/<25/<50/<100/<200/more m: {hist:?}, {ranged} with a VisibilityRange");
        let mut top: Vec<_> = by.into_iter().collect();
        top.sort_by_key(|t| std::cmp::Reverse(t.1));
        top.truncate(12);
        info!("perf: view {i}: {} transparent items; top materials {top:?}", v.len());
    }
}

/// Material churn per type (render lead v12): `Modified` / `Added` asset events over 10 s, and the
/// most-modified materials with a mesh that uses them (its name / glTF material name), so the
/// system that rewrites a material every frame (rebuilding its whole bindless slab) can be found.
fn material_churn<M: bevy::pbr::Material>(
    mut events: MessageReader<AssetEvent<M>>,
    users: Query<(Entity, &MeshMaterial3d<M>, Option<&Name>, Option<&bevy::gltf::GltfMaterialName>)>,
    time: Res<Time<Real>>,
    mut acc: Local<(std::collections::HashMap<AssetId<M>, u32>, u32, u32, f32)>,
) {
    let (counts, added, frames, next) = &mut *acc;
    *frames += 1;
    for ev in events.read() {
        match ev {
            AssetEvent::Modified { id } => *counts.entry(*id).or_default() += 1,
            AssetEvent::Added { .. } => *added += 1,
            _ => {}
        }
    }
    if time.elapsed_secs() < *next {
        return;
    }
    *next = time.elapsed_secs() + 10.0;
    let f = (*frames).max(1) as f32;
    let total: u32 = counts.values().sum();
    let mut top: Vec<(AssetId<M>, u32)> = counts.drain().collect();
    let distinct = top.len();
    top.sort_by(|a, b| b.1.cmp(&a.1));
    top.truncate(6);
    let named: Vec<String> = top
        .iter()
        .map(|(id, n)| {
            let user = users.iter().find(|(_, m, _, _)| m.id() == *id);
            let who = user.map_or("(no mesh)".to_owned(), |(e, _, name, gm)| {
                format!("{} / {}", name.map_or_else(|| format!("{e}"), |n| n.as_str().to_owned()), gm.map_or("-", |g| g.0.as_str()))
            });
            format!("{who} {:.2}/frame", *n as f32 / f)
        })
        .collect();
    info!(
        "perf: material churn {}: {:.2} modified/frame ({} distinct), {:.2} added/frame | top: {}",
        std::any::type_name::<M>().rsplit("::").next().unwrap_or("?"),
        total as f32 / f,
        distinct,
        *added as f32 / f,
        named.join(" | ")
    );
    *added = 0;
    *frames = 0;
}

/// Render lead v14: object parts (BP object glTF primitives, objects/mod.rs) under a mirrored
/// transform (negative determinant). The world tiers swap those to reversed-winding mesh copies;
/// object parts don't, so their front faces turn into back faces: single-sided ones vanish and
/// double-sided ones get their normal flipped the wrong way (render-75: the Great Hall banners'
/// probe light read black). Logged every 10 s when the count changes, by owning object.
fn mirrored_object_parts(
    time: Res<Time<Real>>,
    mut acc: Local<(f32, usize)>,
    parts: Query<(&GlobalTransform, Option<&ChildOf>), (With<Mesh3d>, With<crate::objects::ObjectOwned>)>,
    names: Query<&Name>,
    up: Query<&ChildOf>,
) {
    if time.elapsed_secs() < acc.0 {
        return;
    }
    acc.0 = time.elapsed_secs() + 10.0;
    let mut by: std::collections::HashMap<String, u32> = Default::default();
    let mut n = 0usize;
    for (gt, parent) in &parts {
        if gt.affine().matrix3.determinant() >= 0.0 {
            continue;
        }
        n += 1;
        let owner = parent.and_then(|p| std::iter::once(p.parent()).chain(up.iter_ancestors(p.parent())).take(32).find_map(|a| names.get(a).ok().filter(|n| n.as_str().starts_with("object "))));
        *by.entry(owner.map_or("(no object)".to_owned(), |o| o.as_str().chars().take(64).collect())).or_default() += 1;
    }
    // `acc.1` holds n + 1 (0 = nothing logged yet), so a count of 0 is logged once too.
    if n + 1 == acc.1 {
        return;
    }
    acc.1 = n + 1;
    let mut v: Vec<_> = by.into_iter().collect();
    v.sort_unstable_by_key(|(_, c)| std::cmp::Reverse(*c));
    let top: Vec<String> = v.iter().take(10).map(|(k, c)| format!("{k} {c}")).collect();
    info!("perf: mirrored object parts: {n} of {} | {}", parts.iter().count(), top.join(", "));
}

/// Who dirties transforms and visibility every frame (render lead v12; render-66 census: 10.5k
/// `Transform` and 13k `GlobalTransform` changes and 2.6k `Visibility` changes a frame in the
/// central hall, `propagate_parent_transforms` 2.8 ms). Every 10 s, one frame's changes grouped by
/// kind and by the entity's (or its parent's) name. Runs every frame so `Changed` covers exactly
/// one frame, but only iterates on the sampled frame.
#[allow(clippy::type_complexity)]
fn churn_census(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    tf: Query<(Entity, Has<bevy::animation::AnimationTargetId>, Has<Mesh3d>, Option<&Name>, Option<&ChildOf>), Changed<Transform>>,
    gt: Query<(Has<crate::world::tier::TierMember>, Option<&ChildOf>), (Changed<GlobalTransform>, With<Mesh3d>)>,
    vis: Query<(Entity, Has<Mesh3d>, Has<crate::world::tier::TierMember>, Option<&Name>, Option<&ChildOf>), Changed<Visibility>>,
    names: Query<&Name>,
    up: Query<&ChildOf>,
    texts: Query<&Text>,
    ui: (
        Query<(Entity, &Node, &InheritedVisibility, Option<&ChildOf>)>,
        Query<(Entity, Option<&Name>, Option<&ChildOf>), Changed<Node>>,
        Query<(Entity, Option<&Name>, Option<&ChildOf>), Or<(Changed<Text>, Changed<ImageNode>)>>,
    ),
) {
    if time.elapsed_secs() < *next {
        return;
    }
    *next = time.elapsed_secs() + 10.0;
    // UI (hlui): `ui_layout_system` walks every node each frame; how many, how many hidden, churn.
    let (ui_nodes, ui_changed, ui_content) = ui;
    let (mut n_ui, mut n_none, mut n_hidden) = (0u32, 0u32, 0u32);
    // Render lead v13: nodes per UI root (layout cost is per laid-out node; a hidden-but-not-
    // Display::None tree is still laid out), and which nodes change each frame.
    let mut per_root: std::collections::HashMap<Entity, (u32, bool)> = Default::default();
    // render-71: the HL HUD root holds one widget holding ~3.1k nodes, so the root's direct
    // children say nothing. Count every UI node's subtree size, then (below) walk down from the
    // biggest root while one child holds >= 80 % of the subtree, and list that node's children.
    let mut subtree: std::collections::HashMap<Entity, u32> = Default::default();
    let mut kids: std::collections::HashMap<Entity, Vec<Entity>> = Default::default();
    for (e, node, iv, parent) in &ui_nodes {
        n_ui += 1;
        n_none += (node.display == Display::None) as u32;
        n_hidden += (!iv.get()) as u32;
        *subtree.entry(e).or_default() += 1;
        if let Some(p) = parent.map(|p| p.parent()).filter(|p| ui_nodes.contains(*p)) {
            kids.entry(p).or_default().push(e);
        }
        let (mut root, mut up, mut depth) = (e, parent.map(|p| p.parent()), 0);
        while let Some(p) = up
            && depth < 64
            && let Ok((_, _, _, pp)) = ui_nodes.get(p)
        {
            *subtree.entry(p).or_default() += 1;
            root = p;
            up = pp.map(|c| c.parent());
            depth += 1;
        }
        let r = per_root.entry(root).or_insert((0, false));
        r.0 += 1;
        r.1 |= node.display == Display::None;
    }
    let mut roots: Vec<_> = per_root.into_iter().collect();
    roots.sort_unstable_by_key(|(_, (n, _))| std::cmp::Reverse(*n));
    // Nearest named ancestor (hlui names widget nodes; text/image leaves are unnamed).
    let ui_label = |e: Entity, own: Option<&Name>, _parent: Option<&ChildOf>| -> String {
        if let Some(n) = own {
            return n.as_str().chars().take(32).collect();
        }
        match up.iter_ancestors(e).take(16).find_map(|a| names.get(a).ok()) {
            Some(n) => format!("in {}", n.as_str().chars().take(32).collect::<String>()),
            // Main-thread pass: an unnamed node says what it shows (its text, or its parent).
            None => match (texts.get(e), up.get(e)) {
                (Ok(t), _) => format!("(unnamed {e} text {:?})", t.0.chars().take(24).collect::<String>()),
                (_, Ok(p)) => format!("(unnamed {e} under {})", p.parent()),
                _ => format!("(unnamed {e})"),
            },
        }
    };
    let size = |e: Entity| subtree.get(&e).copied().unwrap_or(0);
    let mut cur = roots.first().map(|(e, _)| *e);
    let mut path: Vec<String> = Vec::new();
    while let Some(c) = cur
        && path.len() < 24
    {
        let biggest = kids.get(&c).and_then(|k| k.iter().copied().max_by_key(|k| size(*k)));
        match biggest {
            Some(b) if size(b) * 5 >= size(c) * 4 => {
                path.push(ui_label(b, names.get(b).ok(), None));
                cur = Some(b);
            }
            _ => break,
        }
    }
    let mut panels: Vec<Entity> = cur.and_then(|c| kids.get(&c)).cloned().unwrap_or_default();
    panels.sort_unstable_by_key(|p| std::cmp::Reverse(size(*p)));
    // render-76: the HUD's big panels are unnamed holder nodes ("in NoTickWhenHidden"). Name them
    // by their first named descendants (breadth first, up to 2), and count this frame's Node /
    // Text changes inside each, so idle panels can be told apart from live ones.
    let first_named = |p: Entity| -> Option<String> {
        let mut q = std::collections::VecDeque::from([p]);
        let mut found: Vec<String> = Vec::new();
        let mut seen = 0;
        while let Some(e) = q.pop_front()
            && seen < 4096
            && found.len() < 2
        {
            seen += 1;
            if e != p
                && let Ok(n) = names.get(e)
            {
                found.push(n.as_str().chars().take(28).collect());
                continue;
            }
            if let Some(k) = kids.get(&e) {
                q.extend(k.iter().copied());
            }
        }
        (!found.is_empty()).then(|| found.join("+"))
    };
    let changed_in: std::collections::HashMap<Entity, u32> = {
        let mut m: std::collections::HashMap<Entity, u32> = Default::default();
        let set: std::collections::HashSet<Entity> = panels.iter().copied().collect();
        for e in ui_changed.iter().map(|(e, _, _)| e).chain(ui_content.iter().map(|(e, _, _)| e)) {
            if let Some(p) = std::iter::once(e).chain(up.iter_ancestors(e).take(64)).find(|a| set.contains(a)) {
                *m.entry(p).or_default() += 1;
            }
        }
        m
    };
    let panels_s: Vec<String> = panels
        .iter()
        .take(14)
        .map(|p| {
            let n = size(*p);
            let none = ui_nodes.get(*p).is_ok_and(|(_, node, _, _)| node.display == Display::None);
            let vis = ui_nodes.get(*p).is_ok_and(|(_, _, iv, _)| iv.get());
            let label = match (names.get(*p).ok(), first_named(*p)) {
                (Some(own), _) => own.as_str().chars().take(32).collect(),
                (None, Some(d)) => format!("[{d}]"),
                (None, None) => ui_label(*p, None, None),
            };
            let ch = changed_in.get(p).copied().unwrap_or(0);
            format!("{label} {n}{} ch{ch}", if none { " None" } else if !vis { " hidden" } else { "" })
        })
        .collect();
    let panels_s = {
        let mut v = vec![format!("[{}]", path.join(" > "))];
        v.extend(panels_s);
        v
    };
    let roots_s: Vec<String> = roots
        .iter()
        .take(8)
        .map(|(e, (n, has_none))| format!("{} {n}{}", ui_label(*e, names.get(*e).ok(), None), if *has_none { " (some None)" } else { "" }))
        .collect();
    let top = |it: &mut dyn Iterator<Item = String>| -> String {
        let mut m: std::collections::HashMap<String, u32> = Default::default();
        for k in it {
            *m.entry(k).or_default() += 1;
        }
        let mut v: Vec<_> = m.into_iter().collect();
        v.sort_unstable_by_key(|(_, n)| std::cmp::Reverse(*n));
        v.iter().take(8).map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", ")
    };
    info!(
        "perf: ui churn: {n_ui} UI nodes ({n_none} Display::None, {n_hidden} not visible) | this frame: Node changed {}, Text/ImageNode changed {} | roots: {} | biggest root's panels: {} | Node changed: {} | Text/Image changed: {}",
        ui_changed.iter().count(),
        ui_content.iter().count(),
        roots_s.join(", "),
        panels_s.join(", "),
        top(&mut ui_changed.iter().map(|(e, n, p)| ui_label(e, n, p))),
        top(&mut ui_content.iter().map(|(e, n, p)| ui_label(e, n, p))),
    );
    let label = |e: Entity, own: Option<&Name>, parent: Option<&ChildOf>| -> String {
        if let Some(n) = own {
            return n.as_str().chars().take(40).collect();
        }
        match parent.and_then(|p| names.get(p.parent()).ok()) {
            Some(n) => format!("child of {}", n.as_str().chars().take(40).collect::<String>()),
            None => if parent.is_some() { "(unnamed child)".to_owned() } else { format!("(unnamed root {e})") },
        }
    };
    let top = |m: std::collections::HashMap<String, u32>| -> String {
        let mut v: Vec<_> = m.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        v.into_iter().take(8).map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", ")
    };
    let (mut joints, mut meshes, mut other) = (0u32, 0u32, std::collections::HashMap::<String, u32>::new());
    // Main-thread pass (2026-10-31): changed joints grouped by their topmost named ancestor (the
    // avatar / object that owns the rig), to tell rig evaluations from other per-frame writers.
    let mut joint_owner = std::collections::HashMap::<String, u32>::new();
    for (e, joint, mesh, name, parent) in &tf {
        if joint {
            joints += 1;
            let owner = up.iter_ancestors(e).take(48).filter_map(|a| names.get(a).ok()).last();
            *joint_owner.entry(owner.map_or("(no named ancestor)".to_owned(), |n| n.as_str().chars().take(40).collect())).or_default() += 1;
        } else {
            if mesh {
                meshes += 1;
            }
            *other.entry(label(e, name, parent)).or_default() += 1;
        }
    }
    let mut gt_parents = std::collections::HashMap::<String, u32>::new();
    let mut gt_tier = 0u32;
    for (tier, parent) in &gt {
        if tier {
            gt_tier += 1;
            let mut k: String = parent.and_then(|p| names.get(p.parent()).ok()).map_or("(unnamed / root)".to_owned(), |n| n.as_str().chars().take(40).collect());
            // render-70: these parents are animation joints; name the object that owns them.
            if let Some(o) = parent.and_then(|p| up.iter_ancestors(p.parent()).take(32).find_map(|a| names.get(a).ok().filter(|n| n.as_str().starts_with("object ")))) {
                k = format!("{k} in {}", o.as_str().chars().take(56).collect::<String>());
            }
            *gt_parents.entry(k).or_default() += 1;
        }
    }
    let (mut vis_mesh, mut vis_tier, mut vis_by) = (0u32, 0u32, std::collections::HashMap::<String, u32>::new());
    for (e, mesh, tier, name, parent) in &vis {
        vis_mesh += mesh as u32;
        vis_tier += tier as u32;
        *vis_by.entry(label(e, name, parent)).or_default() += 1;
    }
    info!(
        "perf: churn: Transform changed {} ({joints} animation joints, {meshes} meshes) | others by name: {} | tier meshes with GlobalTransform changed {gt_tier}, by parent: {} | Visibility changed {} ({vis_mesh} meshes, {vis_tier} tier) by name: {} | joints by owner ({} owners): {}",
        tf.iter().count(),
        top(other),
        top(gt_parents),
        vis.iter().count(),
        top(vis_by),
        joint_owner.len(),
        top(joint_owner)
    );
}

/// Main-thread pass (2026-10-31): every 10 s, the UI entities whose `Node` / `Text` / `TextFont` /
/// `ContentSize` changed this frame, with their component list (what dirties UI layout every frame,
/// `hlui::layout_gate`). Exclusive: it reads entity archetypes.
fn ui_dirty_census(world: &mut World, mut state: Local<Option<QueryState<Entity, Or<(Changed<Node>, Changed<Text>, Changed<TextFont>, Changed<bevy::ui::ContentSize>)>>>>, mut next: Local<f32>) {
    let now = world.resource::<Time<Real>>().elapsed_secs();
    let st = state.get_or_insert_with(|| world.query_filtered());
    // Runs every frame so the change ticks cover exactly one frame; lists on the sampled one.
    let es: Vec<Entity> = st.iter(world).collect();
    if now < *next {
        return;
    }
    *next = now + 10.0;
    let names: Vec<String> = es
        .iter()
        .take(6)
        .map(|e| {
            let comps: Vec<String> = world
                .inspect_entity(*e)
                .map(|it| it.map(|c| c.name().shortname().to_string()).filter(|n| !n.starts_with("Computed") && !n.contains("Transform") && !n.contains("Visibility")).take(14).collect())
                .unwrap_or_default();
            let parent = world.get::<ChildOf>(*e).and_then(|p| world.get::<Name>(p.parent()).map(|n| n.as_str().to_owned()).or(Some(format!("{}", p.parent()))));
            format!("{e} [{}] under {}", comps.join(","), parent.unwrap_or_default())
        })
        .collect();
    info!("perf: ui dirty: {} entities this frame: {}", es.len(), names.join(" | "));
}

/// A/B experiment (`OPENHL_PERF_HIDE_BLEND=1`): hides every alpha-blended mesh.
fn hide_blend(
    materials: Res<Assets<StandardMaterial>>,
    mut q: Query<(&MeshMaterial3d<StandardMaterial>, &mut Visibility), Changed<MeshMaterial3d<StandardMaterial>>>,
) {
    for (m, mut v) in &mut q {
        if materials.get(&m.0).is_some_and(|m| matches!(m.alpha_mode, AlphaMode::Blend | AlphaMode::Add | AlphaMode::Multiply)) {
            *v = Visibility::Hidden;
        }
    }
}

/// A/B experiment (`OPENHL_PERF_HIDE_MASK=1`, baseline frame-time pass): hides every alpha-masked
/// mesh (foliage cards, leaves, heather: the alpha-mask phase shares the `main_opaque_pass_3d` GPU
/// span with the opaque phase, so this is how its share is measured). StandardMaterial and the
/// layers / wind twins; grass has `OPENHL_GRASS=0`.
#[allow(clippy::type_complexity)]
fn hide_mask(
    std_mats: Res<Assets<StandardMaterial>>,
    layer_mats: Res<Assets<crate::hlmaterial::layers::LayersMaterial>>,
    wind_mats: Res<Assets<crate::objects::wind::WindMaterial>>,
    mut q: ParamSet<(
        Query<(&MeshMaterial3d<StandardMaterial>, &mut Visibility), Changed<MeshMaterial3d<StandardMaterial>>>,
        Query<(&MeshMaterial3d<crate::hlmaterial::layers::LayersMaterial>, &mut Visibility), Changed<MeshMaterial3d<crate::hlmaterial::layers::LayersMaterial>>>,
        Query<(&MeshMaterial3d<crate::objects::wind::WindMaterial>, &mut Visibility), Changed<MeshMaterial3d<crate::objects::wind::WindMaterial>>>,
    )>,
) {
    let mask = |a: AlphaMode| matches!(a, AlphaMode::Mask(_) | AlphaMode::AlphaToCoverage);
    for (m, mut v) in &mut q.p0() {
        if std_mats.get(&m.0).is_some_and(|m| mask(m.alpha_mode)) {
            *v = Visibility::Hidden;
        }
    }
    for (m, mut v) in &mut q.p1() {
        if layer_mats.get(&m.0).is_some_and(|m| mask(m.base.alpha_mode)) {
            *v = Visibility::Hidden;
        }
    }
    for (m, mut v) in &mut q.p2() {
        if wind_mats.get(&m.0).is_some_and(|m| mask(m.base.alpha_mode)) {
            *v = Visibility::Hidden;
        }
    }
}

/// Baseline frame-time pass: what each render view draws, in meshes, triangles and vertices
/// (every 300 render frames with the census on). The GPU opaque pass was 11 ms at 1280x720 with
/// 6 clustered lights: this says whether it is geometry (resolution-independent) or pixels.
#[allow(clippy::type_complexity)]
fn tri_census(
    views: Query<(&bevy::render::view::ExtractedView, &bevy::render::view::RenderVisibleEntities, Option<&bevy::pbr::LightEntity>, Has<bevy::render::camera::ExtractedCamera>)>,
    instances: Res<bevy::pbr::RenderMeshInstances>,
    meshes: Res<bevy::render::render_asset::RenderAssets<bevy::render::mesh::RenderMesh>>,
    mut n: Local<u32>,
) {
    *n += 1;
    if !n.is_multiple_of(300) {
        return;
    }
    let mut parts: Vec<String> = Vec::new();
    let (mut tot_m, mut tot_t) = (0u64, 0u64);
    for (view, visible, light, is_cam) in &views {
        let Some(class) = visible.get::<Mesh3d>() else { continue };
        let (mut m, mut tris, mut verts) = (0u64, 0u64, 0u64);
        for (_, main) in class.iter_visible() {
            let Some(id) = instances.mesh_asset_id(*main) else { continue };
            let Some(mesh) = meshes.get(id) else { continue };
            m += 1;
            verts += mesh.vertex_count as u64;
            tris += match mesh.buffer_info {
                bevy::render::mesh::RenderMeshBufferInfo::Indexed { count, .. } => count as u64 / 3,
                bevy::render::mesh::RenderMeshBufferInfo::NonIndexed => mesh.vertex_count as u64 / 3,
            };
        }
        let name = match light {
            Some(bevy::pbr::LightEntity::Directional { cascade_index, .. }) => format!("cascade{cascade_index}"),
            Some(bevy::pbr::LightEntity::Spot { .. }) => "spot".to_owned(),
            Some(bevy::pbr::LightEntity::Point { face_index, .. }) => format!("point face{face_index}"),
            None if is_cam => "camera".to_owned(),
            None => format!("other {:?}", view.retained_view_entity.main_entity),
        };
        tot_m += m;
        tot_t += tris;
        parts.push(format!("{name}: {m} meshes, {:.2} Mtri, {:.2} Mvert", tris as f64 / 1e6, verts as f64 / 1e6));
    }
    info!("tri census: {} meshes, {:.2} Mtri over all views | {}", tot_m, tot_t as f64 / 1e6, parts.join(" | "));
}

/// Review check D3 (`OPENHL_PREPASS_AUDIT=1`): per frame, main-pass (`Opaque3d` / `AlphaMask3d`)
/// entities whose material is prepass-enabled but which are not binned in the prepass phases of
/// the same view (their depth would be missing under `OPENHL_PREPASS_DEPTH_READONLY`). Logs every
/// 5 s: frames with any, the worst frame, and the total entity-frames.
#[allow(clippy::type_complexity)]
fn prepass_audit(
    opaque: Res<bevy::render::render_phase::ViewBinnedRenderPhases<bevy::core_pipeline::core_3d::Opaque3d>>,
    mask: Res<bevy::render::render_phase::ViewBinnedRenderPhases<bevy::core_pipeline::core_3d::AlphaMask3d>>,
    pre: Res<bevy::render::render_phase::ViewBinnedRenderPhases<bevy::core_pipeline::prepass::Opaque3dPrepass>>,
    pre_mask: Res<bevy::render::render_phase::ViewBinnedRenderPhases<bevy::core_pipeline::prepass::AlphaMask3dPrepass>>,
    instances: Res<bevy::pbr::RenderMaterialInstances>,
    materials: Res<bevy::render::erased_render_asset::ErasedRenderAssets<bevy::pbr::PreparedMaterial>>,
    mut acc: Local<(u32, u32, u32, u64, Option<Instant>)>,
) {
    let mut missing = 0u32;
    for (view, main) in opaque.0.iter() {
        let in_pre: std::collections::HashSet<bevy::render::sync_world::MainEntity> = pre
            .0
            .get(view)
            .into_iter()
            .flat_map(|p| p.openhl_binned_entities().copied())
            .chain(pre_mask.0.get(view).into_iter().flat_map(|p| p.openhl_binned_entities().copied()))
            .collect();
        if in_pre.is_empty() {
            continue; // a view without a prepass
        }
        for e in main.openhl_binned_entities().chain(mask.0.get(view).into_iter().flat_map(|p| p.openhl_binned_entities())) {
            if in_pre.contains(e) {
                continue;
            }
            let prepass = instances.instances.get(e).and_then(|i| materials.get(i.asset_id)).is_some_and(|m| m.properties.prepass_enabled);
            missing += prepass as u32;
        }
    }
    let (frames, with, worst, total, since) = &mut *acc;
    *frames += 1;
    *with += (missing > 0) as u32;
    *worst = (*worst).max(missing);
    *total += missing as u64;
    let now = Instant::now();
    if since.is_none_or(|t| now.duration_since(t).as_secs_f32() >= 5.0) {
        if since.is_some() {
            info!("prepass audit: {with} of {frames} frames had main-pass entities missing from the prepass (worst {worst}, {total} entity-frames)");
        }
        *acc = (0, 0, 0, 0, Some(now));
    }
}

/// Review check D4 (every 30 s with the census): alpha-masked materials whose main-pass cut-out the
/// prepass can't reproduce: vertex-colour alpha (the mesh has `ATTRIBUTE_COLOR`) or a parallax
/// depth map. StandardMaterial and the layers twin's base.
fn mask_census(
    time: Res<Time<Real>>,
    mut since: Local<f32>,
    std_mats: Res<Assets<StandardMaterial>>,
    layer_mats: Res<Assets<crate::hlmaterial::layers::LayersMaterial>>,
    meshes: Res<Assets<Mesh>>,
    std_q: Query<(&Mesh3d, &MeshMaterial3d<StandardMaterial>)>,
    layer_q: Query<(&Mesh3d, &MeshMaterial3d<crate::hlmaterial::layers::LayersMaterial>)>,
) {
    let now = time.elapsed_secs();
    if now - *since < 30.0 {
        return;
    }
    *since = now;
    let masked = |m: &StandardMaterial| matches!(m.alpha_mode, AlphaMode::Mask(_) | AlphaMode::AlphaToCoverage);
    // (masked entities, with vertex colours, with a depth map, mesh data gone (unknown))
    let mut c = [0usize; 4];
    let mut tally = |mesh: &Mesh3d, m: &StandardMaterial| {
        if !masked(m) {
            return;
        }
        c[0] += 1;
        c[2] += m.depth_map.is_some() as usize;
        match meshes.get(&mesh.0).map(|me| me.try_attributes().map(|mut a| a.any(|(attr, _)| attr.id == Mesh::ATTRIBUTE_COLOR.id))) {
            Some(Ok(true)) => c[1] += 1,
            Some(Ok(false)) => {}
            _ => c[3] += 1,
        }
    };
    for (mesh, m) in &std_q {
        if let Some(m) = std_mats.get(&m.0) {
            tally(mesh, m);
        }
    }
    for (mesh, m) in &layer_q {
        if let Some(m) = layer_mats.get(&m.0) {
            tally(mesh, &m.base);
        }
    }
    info!("mask census: {} masked entities, {} with vertex colours, {} with a parallax depth map, {} unknown (mesh data in the render world)", c[0], c[1], c[2], c[3]);
}

/// GPU pass times from the render diagnostics (each new measurement once).
/// render-61 diagnostic: whether the render world has the diagnostics recorder.
fn gpu_diag_render_side(r: Option<Res<bevy::render::diagnostic::DiagnosticsRecorder>>, mut frames: Local<u32>) {
    // Logged at the 1st and the 600th render frame (the recorder is a GPU resource, created late).
    *frames += 1;
    if *frames == 1 || *frames == 600 {
        info!("perf: GPU timings: render-world DiagnosticsRecorder {} (render frame {})", if r.is_some() { "present" } else { "MISSING" }, *frames);
    }
}

fn collect_gpu(store: Res<DiagnosticsStore>, mut stats: ResMut<PerfStats>, time: Res<Time<Real>>, mut next: Local<f32>, mut hitch: Option<ResMut<HitchFrame>>) {
    if time.elapsed_secs() >= *next {
        *next = time.elapsed_secs() + 10.0;
        let render = store.iter().filter(|d| d.path().as_str().starts_with("render/")).count();
        let timed = store.iter().filter(|d| d.path().as_str().ends_with("elapsed_gpu") || d.path().as_str().ends_with("elapsed_cpu")).count();
        info!("perf: GPU timings: {} diagnostics in the store, {render} under render/, {timed} pass spans", store.iter().count());
    }
    let stats = &mut *stats;
    for d in store.iter() {
        let path = d.path().as_str();
        if !path.ends_with("elapsed_gpu") && !path.ends_with("elapsed_cpu") {
            continue;
        }
        let Some(m) = d.measurement() else { continue };
        if stats.gpu_seen.get(path) == Some(&m.time) {
            continue;
        }
        stats.gpu_seen.insert(path.to_owned(), m.time);
        stats.gpu.entry(path.to_owned()).or_default().add(m.value as f32);
        // Top-level passes only (`render/<pass>/elapsed_gpu`): nested spans are inside them.
        if let Some(h) = hitch.as_mut()
            && path.ends_with("elapsed_gpu")
            && path.matches('/').count() == 2
        {
            h.gpu += m.value as f32;
        }
    }
}

/// Per-system profile without a trace file (render lead v12; render-64 T's Chrome trace grew to
/// 1.9 GB in 50 s and filled C:). Build with `--features client/systrace` (Bevy's `trace` spans,
/// no chrome writer): every span's wall time is summed in memory by name (`system` spans by their
/// system name, `schedule` spans by schedule) and `systrace:` lines list the top spans in ms per
/// main frame every 10 s. Spans on parallel threads add up (CPU time, not the critical path).
#[cfg(feature = "systrace")]
pub mod systrace {
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex, OnceLock},
        time::Instant,
    };

    use bevy::log::{BoxedLayer, tracing_subscriber::{Layer, layer::Context, registry::LookupSpan}};
    use bevy::prelude::*;
    use tracing::{Subscriber, field::{Field, Visit}, span};

    /// Span name → (total ns, entries).
    fn agg() -> &'static Mutex<HashMap<Arc<str>, (u64, u64)>> {
        static A: OnceLock<Mutex<HashMap<Arc<str>, (u64, u64)>>> = OnceLock::new();
        A.get_or_init(Default::default)
    }

    struct Key(Arc<str>);

    #[derive(Default)]
    struct NameField(Option<String>);

    impl Visit for NameField {
        fn record_str(&mut self, field: &Field, value: &str) {
            if field.name() == "name" {
                self.0 = Some(value.to_owned());
            }
        }
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            if field.name() == "name" && self.0.is_none() {
                self.0 = Some(format!("{value:?}"));
            }
        }
    }

    /// `a::b::c::sys` → `c::sys` (system names are full paths).
    fn short(s: &str) -> &str {
        let s = s.trim_matches('"');
        let mut it = s.rmatch_indices("::");
        match (it.next(), it.next()) {
            (Some(_), Some((i, _))) => &s[i + 2..],
            _ => s,
        }
    }

    std::thread_local! {
        static STACK: std::cell::RefCell<Vec<(span::Id, Instant)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    struct SysTraceLayer;

    impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for SysTraceLayer {
        fn on_new_span(&self, attrs: &span::Attributes<'_>, id: &span::Id, ctx: Context<'_, S>) {
            let mut v = NameField::default();
            attrs.record(&mut v);
            let name = attrs.metadata().name();
            let key: Arc<str> = match v.0 {
                Some(n) if name == "system" => Arc::from(format!("sys {}", short(&n))),
                Some(n) => Arc::from(format!("{name} {}", short(&n))),
                None => Arc::from(name),
            };
            if let Some(span) = ctx.span(id) {
                span.extensions_mut().insert(Key(key));
            }
        }

        fn on_enter(&self, id: &span::Id, _ctx: Context<'_, S>) {
            STACK.with(|s| s.borrow_mut().push((id.clone(), Instant::now())));
        }

        fn on_exit(&self, id: &span::Id, ctx: Context<'_, S>) {
            let Some(t0) = STACK.with(|s| {
                let mut s = s.borrow_mut();
                let i = s.iter().rposition(|(sid, _)| sid == id)?;
                Some(s.remove(i).1)
            }) else {
                return;
            };
            let ns = t0.elapsed().as_nanos() as u64;
            let Some(span) = ctx.span(id) else { return };
            let ext = span.extensions();
            let Some(Key(k)) = ext.get::<Key>() else { return };
            if let Ok(mut m) = agg().lock() {
                let e = m.entry(k.clone()).or_default();
                e.0 += ns;
                e.1 += 1;
            }
            if super::hitch_threshold().is_some()
                && let Ok(mut m) = frame_agg().lock()
            {
                *m.entry(k.clone()).or_default() += ns;
            }
        }
    }

    /// rc89 `OPENHL_PERF_HITCH`: span name → ns in the current main frame (any thread).
    fn frame_agg() -> &'static Mutex<HashMap<Arc<str>, u64>> {
        static A: OnceLock<Mutex<HashMap<Arc<str>, u64>>> = OnceLock::new();
        A.get_or_init(Default::default)
    }

    /// rc89 `OPENHL_PERF_HITCH=<ms>` (with the `systrace` feature): the spans that ended since the
    /// previous `Last` (this main frame's systems and their commands, plus render-world systems that
    /// finished meanwhile), largest first, when this main frame's own work (`First`..`Last`) or the
    /// slowest render frame that finished meanwhile passed the threshold. rc93: keyed to the frame
    /// itself (rc89 used `Time<Real>`'s delta, which lags the main phases under pipelined rendering).
    /// `dt` on the line = max(main, render) ms; schedules follow `||` (they contain the rest).
    pub(super) fn log_hitch_spans(time: Res<Time<Real>>, h: Option<Res<super::HitchFrame>>, mut last: Local<Option<std::time::Instant>>) {
        let Some(thr) = super::hitch_threshold() else { return };
        let cur = frame_agg().lock().map(|mut m| std::mem::take(&mut *m)).unwrap_or_default();
        let now = Instant::now();
        let window = last.replace(now).map_or(0.0, |t| now.duration_since(t).as_secs_f32() * 1000.0);
        let main = h.map_or(0.0, |h| h.main[0]);
        let render = super::slowest_render(window + 1.0).map_or(0.0, |(r, _)| r[0]);
        let worst = main.max(render);
        if worst > thr {
            let (sched, rest): (Vec<_>, Vec<_>) = cur.iter().filter(|(_, ns)| **ns > 300_000).partition(|(k, _)| k.starts_with("schedule "));
            let top = |mut v: Vec<(&Arc<str>, &u64)>, n: usize| {
                v.sort_by(|a, b| b.1.cmp(a.1));
                v.iter().take(n).map(|(k, ns)| format!("{k} {:.1}", **ns as f64 / 1e6)).collect::<Vec<_>>().join(" | ")
            };
            info!("systrace hitch t={:.3} dt {worst:.1} ms: {} || main {main:.1} render {render:.1} | {}", time.elapsed_secs(), top(rest, 16), top(sched, 8));
        }
    }

    /// `LogPlugin::custom_layer` for `play` with the `systrace` feature.
    pub fn layer(_app: &mut App) -> Option<BoxedLayer> {
        info!("perf: systrace on (in-memory span totals, `systrace:` lines every 10 s)");
        Some(Box::new(SysTraceLayer))
    }

    /// Main-world `Last` system: the summary every 10 s (top spans in ms per main frame).
    pub fn log_systrace(time: Res<Time<Real>>, mut frames: Local<u64>, mut next: Local<f32>) {
        *frames += 1;
        if time.elapsed_secs() < *next {
            return;
        }
        *next = time.elapsed_secs() + 10.0;
        let Some(m) = agg().lock().ok().map(|mut m| std::mem::take(&mut *m)) else { return };
        let f = (*frames).max(1) as f64;
        *frames = 0;
        let mut v: Vec<_> = m.into_iter().collect();
        v.sort_by(|a, b| b.1.0.cmp(&a.1.0));
        let (sched, rest): (Vec<_>, Vec<_>) = v.into_iter().partition(|(k, _)| k.starts_with("schedule "));
        let fmt = |(k, (ns, n)): &(Arc<str>, (u64, u64))| format!("{k} {:.2} ms ({:.1}x)", *ns as f64 / f / 1e6, *n as f64 / f);
        info!("systrace: schedules per frame: {}", sched.iter().take(24).map(fmt).collect::<Vec<_>>().join(" | "));
        for (i, chunk) in rest.iter().take(200).collect::<Vec<_>>().chunks(20).enumerate() {
            info!("systrace: top spans {}-{} per frame: {}", i * 20 + 1, i * 20 + chunk.len(), chunk.iter().map(|e| fmt(e)).collect::<Vec<_>>().join(" | "));
        }
    }
}

/// Render lead v22 (RC5, the hall's dusk step): wall time of light clustering, the shadow-caster
/// visibility checks (main world) and `extract_lights` (extract), ns sums since the last light census.
/// [assign_objects_to_clusters, CheckLightVisibility, extract_lights, frames]
static LIGHT_NS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Start stamps of the bracketed spans (one per bracket; a bracket's start and end are ordered).
#[derive(Resource, Default)]
struct LightStamps([Option<Instant>; 3]);

fn light_stamp_start<const I: usize>(mut s: ResMut<LightStamps>) {
    s.0[I] = Some(Instant::now());
}

fn light_stamp_end<const I: usize>(mut s: ResMut<LightStamps>) {
    if let Some(t) = s.0[I].take() {
        LIGHT_NS[I].fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    }
    if I == 0 {
        LIGHT_NS[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Brackets (approximate in the multi-threaded PostUpdate: other systems may overlap a span).
fn add_light_timers(app: &mut App) {
    use bevy::light::SimulationLightSystems as L;
    app.init_resource::<LightStamps>().add_systems(
        PostUpdate,
        (
            light_stamp_start::<0>
                .after(VisibilitySystems::CheckVisibility)
                .after(TransformSystems::Propagate)
                .after(bevy::camera::CameraUpdateSystems)
                .before(L::AssignLightsToClusters),
            light_stamp_end::<0>.after(L::AssignLightsToClusters).before(L::UpdateLightFrusta),
            light_stamp_start::<1>.after(L::UpdateLightFrusta).after(VisibilitySystems::CalculateBounds).before(L::CheckLightVisibility),
            light_stamp_end::<1>.after(L::CheckLightVisibility),
        ),
    );
    if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
        render_app.init_resource::<LightStamps>().add_systems(
            bevy::render::ExtractSchedule,
            (light_stamp_start::<2>.before(bevy::pbr::extract_lights), light_stamp_end::<2>.after(bevy::pbr::extract_lights)),
        );
    }
}

type CensusLight<'a> = (&'a Visibility, &'a ViewVisibility, Has<crate::world::NightOnlyLight>, Option<&'a PointLight>, Option<&'a SpotLight>);

/// Light census (every 5 s, with the entity census): level lights by state, what the clusterer
/// takes (view-visible point/spot lights), the camera's cluster light references, per-view drawn
/// mesh counts, and the light-system times above. Day vs night in one run: compare before/after dusk.
#[allow(clippy::type_complexity)]
fn light_census(
    time: Res<Time<Real>>,
    mut since: Local<f32>,
    lights: Query<CensusLight, Or<(With<PointLight>, With<SpotLight>)>>,
    cams: Query<(&Camera, &bevy::camera::visibility::VisibleEntities, Option<&bevy::light::cluster::Clusters>)>,
    spot_vis: Query<(&SpotLight, &GlobalTransform, &bevy::camera::visibility::VisibleMeshEntities)>,
    casters: Query<(Has<crate::world::tier::TierMember>, Option<&bevy::camera::primitives::Aabb>, &GlobalTransform, Has<bevy::camera::visibility::NoFrustumCulling>)>,
    cube_vis: Query<&bevy::camera::visibility::CubemapVisibleEntities, With<PointLight>>,
    casc_vis: Query<&bevy::camera::visibility::CascadesVisibleEntities, With<DirectionalLight>>,
    names: Query<(Option<&Name>, Option<&ChildOf>, Has<crate::world::tier::TierMember>)>,
    vol_lights: Query<(), (With<bevy::light::VolumetricLight>, Or<(With<PointLight>, With<SpotLight>)>)>,
) {
    let now = time.elapsed_secs();
    if now - *since < 5.0 {
        return;
    }
    *since = now;
    // [point, spot] x [total, shown (Visibility not Hidden), view-visible (clustered), night-only, night-only view-visible, shadowed]
    let mut c = [[0usize; 6]; 2];
    for (vis, vv, night, p, s) in &lights {
        let (k, shadows) = match (p, s) {
            (Some(p), _) => (0, p.shadow_maps_enabled),
            (None, Some(s)) => (1, s.shadow_maps_enabled),
            _ => continue,
        };
        for (i, b) in [true, *vis != Visibility::Hidden, vv.get(), night, night && vv.get(), shadows].into_iter().enumerate() {
            c[k][i] += b as usize;
        }
    }
    let (mut cam_drawn, mut refs, mut clusters, mut cpu) = (0usize, 0u64, 0usize, false);
    for (cam, ve, cl) in &cams {
        if !cam.is_active {
            continue;
        }
        cam_drawn += ve.get(std::any::TypeId::of::<Mesh3d>()).len();
        if let Some(cl) = cl
            && let bevy::light::cluster::ClusterableObjects::Cpu(v) = &cl.clusterable_objects
        {
            cpu = true;
            clusters += v.len();
            refs += v.iter().map(|o| (o.counts.point_lights + o.counts.spot_lights) as u64).sum::<u64>();
        }
    }
    let spot_drawn: usize = spot_vis.iter().map(|(_, _, v)| v.entities.len()).sum();
    // Shadowed spots' casters by kind: why a spot view draws what it draws (render-105: +7k drawn
    // at night). [casters, tier members, no Aabb, bounds radius over the light's range, centre beyond range,
    // NoFrustumCulling]
    let mut sc = [0usize; 6];
    let mut spot_desc = Vec::new();
    for (l, gt, v) in &spot_vis {
        if !l.shadow_maps_enabled {
            continue;
        }
        let at = gt.translation();
        spot_desc.push(format!("{:.0}m/{}", l.range, v.entities.len()));
        for &e in &v.entities {
            let Ok((tier, aabb, t, nfc)) = casters.get(e) else { continue };
            sc[5] += nfc as usize;
            sc[0] += 1;
            sc[1] += tier as usize;
            match aabb {
                None => sc[2] += 1,
                Some(a) => {
                    let r = (Vec3::from(a.half_extents) * t.scale()).length();
                    sc[3] += (r > l.range) as usize;
                    sc[4] += (t.transform_point(Vec3::from(a.center)).distance(at) > l.range) as usize;
                }
            }
        }
    }
    let cube_drawn: usize = cube_vis.iter().map(|v| (0..6).map(|i| v.get(i).entities.len()).sum::<usize>()).sum();
    let casc_drawn: usize = casc_vis.iter().map(|v| v.entities.values().flatten().map(|e| e.entities.len()).sum::<usize>()).sum();
    use std::sync::atomic::Ordering::Relaxed;
    let ns: Vec<u64> = LIGHT_NS.iter().map(|a| a.swap(0, Relaxed)).collect();
    let f = ns[3].max(1) as f64;
    // Heap probe (render-107: the hall step starts at the vram guard's warm-tier drop, ~2k
    // materials / meshes freed, 560 MiB of heap; then every CPU stage is ~40 % slower with
    // ~1 GB/s of allocation churn): how long a fixed allocate/touch/free pattern takes now.
    let probe_us = {
        let t0 = Instant::now();
        let mut v: Vec<Vec<u8>> = Vec::with_capacity(512);
        for i in 0..512usize {
            let n = 512 + (i * 7919) % (192 * 1024);
            let mut b = Vec::<u8>::with_capacity(n);
            b.resize(n, 0);
            v.push(b);
        }
        drop(v);
        t0.elapsed().as_secs_f64() * 1.0e6
    };
    info!("heap probe: 512 allocs (0.5-192 KiB, zeroed) + frees in {probe_us:.0} us");
    let dirty: Vec<u64> = crate::world::SHADOW_DIRTY.iter().map(|a| a.swap(0, Relaxed)).collect();
    let sample = match crate::world::SHADOW_DIRTY_SAMPLE.swap(0, Relaxed) {
        0 => "none".to_owned(),
        bits => {
            let mut e = Entity::from_bits(bits);
            let mut path = Vec::new();
            for _ in 0..3 {
                let Ok((n, parent, tier)) = names.get(e) else { break };
                path.push(format!("{}{}", n.map_or("?", |n| n.as_str()), if tier { "[tier]" } else { "" }));
                let Some(p) = parent else { break };
                e = p.parent();
            }
            path.join(" < ")
        }
    };
    info!(
        "shadow cache dirty since last census (per frame): light moved {:.2}, caster changed/added in range {:.2}, removed in range {:.2}, skinned in range {:.2} | last changed caster: {sample}",
        dirty[0] as f64 / f,
        dirty[1] as f64 / f,
        dirty[2] as f64 / f,
        dirty[3] as f64 / f,
    );
    info!(
        "light census t={now:.0}s: point {} (shown {}, clustered {}, night-only {} / {} lit, shadowed {}) | spot {} (shown {}, clustered {}, night-only {} / {} lit, shadowed {}) | clusters {} ({}), light refs {refs} ({:.1}/cluster) | volumetric: {} local (fog list {}) | drawn: camera {cam_drawn}, cascades {casc_drawn}, spot shadows {spot_drawn}, point faces {cube_drawn} | shadowed spots (range/casters) [{}]: casters {} (tier {}, no Aabb {}, bounds over range {}, centre beyond range {}, NoFrustumCulling {}) | ms/frame: assign_objects_to_clusters {:.2}, light mesh visibility {:.2}, extract_lights {:.2}",
        c[0][0], c[0][1], c[0][2], c[0][3], c[0][4], c[0][5],
        c[1][0], c[1][1], c[1][2], c[1][3], c[1][4], c[1][5],
        clusters,
        if cpu { "cpu" } else { "gpu/none" },
        refs as f64 / clusters.max(1) as f64,
        vol_lights.iter().count(),
        bevy::pbr::OPENHL_VOL_LIST_LEN.load(Relaxed),
        spot_desc.join(" "),
        sc[0], sc[1], sc[2], sc[3], sc[4], sc[5],
        ns[0] as f64 / f / 1.0e6,
        ns[1] as f64 / f / 1.0e6,
        ns[2] as f64 / f / 1.0e6,
    );
}

/// Render lead v22 (render-107: everything ~40 % slower after the warm-tier drop freed ~2k
/// meshes / materials; main asked for container sizes): ECS archetypes / tables (fragmentation
/// after a mass despawn), and the big asset stores, every 5 s.
fn storage_census(world: &mut World, mut since: Local<f32>) {
    let now = world.resource::<Time<Real>>().elapsed_secs();
    if now - *since < 5.0 {
        return;
    }
    *since = now;
    let archetypes = world.archetypes().len();
    let empty_arch = world.archetypes().iter().filter(|a| a.is_empty()).count();
    let tables = world.storages().tables.iter().count();
    let empty_tables = world.storages().tables.iter().filter(|t| t.is_empty()).count();
    let n = |w: &World| (w.resource::<Assets<Mesh>>().len(), w.resource::<Assets<StandardMaterial>>().len(), w.resource::<Assets<Image>>().len());
    let (meshes, mats, images) = n(world);
    info!(
        "storage census t={now:.0}s: archetypes {archetypes} ({empty_arch} empty), tables {tables} ({empty_tables} empty), entities {} | assets: meshes {meshes}, standard materials {mats}, images {images}",
        world.entities().len()
    );
}

// ---------------------------------------------------------------------------
// `OPENHL_PREPARE_SPLIT=1`: what the render world's `PrepareAssets` set spends its time on
// (flight-lag diagnosis, 2026-10-12). Serialises image prepare → mesh allocation → mesh prepare
// → StandardMaterial prepare → LayersMaterial prepare (diagnostic only: it costs parallelism) and
// logs per-kind mean / max ms and the extracted counts / bytes every 5 s.
// ---------------------------------------------------------------------------

type StdMat3d = bevy::pbr::MeshMaterial3d<StandardMaterial>;
type LayersMat3d = bevy::pbr::MeshMaterial3d<crate::hlmaterial::layers::LayersMaterial>;

#[derive(Resource, Default)]
struct PrepSplit {
    t: Option<Instant>,
    ms: [f64; 5],
    max: [f32; 5],
    frames: u32,
    /// meshes, mesh MiB, images, image MiB, std materials, layers materials (extracted this window).
    counts: [f64; 6],
    since: Option<Instant>,
}

const PREP_KINDS: [&str; 5] = ["image prepare", "mesh alloc+upload", "mesh prepare", "StandardMaterial prepare", "LayersMaterial prepare"];

fn prep_split_mark<const I: usize>(mut s: ResMut<PrepSplit>) {
    prep_split_stamp(&mut s, I);
}

fn prep_split_stamp(s: &mut PrepSplit, i: usize) {
    let now = Instant::now();
    if i > 0
        && let Some(t) = s.t
    {
        let ms = (now - t).as_secs_f32() * 1000.0;
        s.ms[i - 1] += ms as f64;
        s.max[i - 1] = s.max[i - 1].max(ms);
    }
    s.t = Some(now);
}

fn prep_split_begin(
    mut s: ResMut<PrepSplit>,
    meshes: Res<bevy::render::render_asset::ExtractedAssets<bevy::render::mesh::RenderMesh>>,
    images: Res<bevy::render::render_asset::ExtractedAssets<bevy::render::texture::GpuImage>>,
    std_mats: Option<Res<bevy::render::erased_render_asset::ExtractedAssets<StdMat3d>>>,
    layer_mats: Option<Res<bevy::render::erased_render_asset::ExtractedAssets<LayersMat3d>>>,
) {
    use bevy::render::render_asset::RenderAsset;
    s.counts[0] += meshes.extracted.len() as f64;
    s.counts[1] += meshes.extracted.iter().filter_map(|(_, m)| bevy::render::mesh::RenderMesh::byte_len(m)).sum::<usize>() as f64 / 1048576.0;
    s.counts[2] += images.extracted.len() as f64;
    s.counts[3] += images.extracted.iter().filter_map(|(_, i)| bevy::render::texture::GpuImage::byte_len(i)).sum::<usize>() as f64 / 1048576.0;
    s.counts[4] += std_mats.map_or(0, |m| m.extracted.len()) as f64;
    s.counts[5] += layer_mats.map_or(0, |m| m.extracted.len()) as f64;
    s.t = Some(Instant::now());
}

fn prep_split_end(mut s: ResMut<PrepSplit>) {
    prep_split_stamp(&mut s, 5);
    s.frames += 1;
    let since = *s.since.get_or_insert_with(Instant::now);
    if since.elapsed().as_secs_f32() < 5.0 {
        return;
    }
    let n = s.frames.max(1) as f64;
    let parts: Vec<String> = PREP_KINDS.iter().enumerate().map(|(i, k)| format!("{k} mean {:.2} ms max {:.1}", s.ms[i] / n, s.max[i])).collect();
    let c = s.counts;
    info!(
        "prepare split: {} frames | {} | extracted/frame: meshes {:.1} ({:.2} MiB), images {:.1} ({:.2} MiB), StandardMaterial {:.1}, LayersMaterial {:.1}",
        s.frames,
        parts.join(" | "),
        c[0] / n,
        c[1] / n,
        c[2] / n,
        c[3] / n,
        c[4] / n,
        c[5] / n
    );
    *s = PrepSplit { since: Some(Instant::now()), ..default() };
}

/// `OPENHL_PREPARE_SPLIT=1`, main world: which meshes reach the render world's mesh upload
/// (`Mesh` assets added or modified per frame, MiB), attributed every 16th frame to the name of
/// an entity drawing them (or its parent's), logged every 5 s as "mesh churn".
#[derive(Default)]
struct MeshChurn {
    frames: u32,
    events: u64,
    bytes: f64,
    sampled: u32,
    by: std::collections::HashMap<String, (u32, f64)>,
    since: Option<Instant>,
}

fn mesh_churn(mut ev: MessageReader<AssetEvent<Mesh>>, meshes: Res<Assets<Mesh>>, mesh_mem: Option<Res<crate::meshmem::MeshMem>>, users: Query<(&Mesh3d, Option<&Name>, Option<&ChildOf>)>, names: Query<&Name>, mut c: Local<MeshChurn>) {
    // (`gpu_bytes`: a mesh may be render-world-only by now; the plain accessors panic on those.)
    let size = |id: AssetId<Mesh>| crate::meshmem::gpu_bytes(&meshes, mesh_mem.as_deref(), id) as f64 / 1048576.0;
    let mut ids: std::collections::HashMap<AssetId<Mesh>, f64> = std::collections::HashMap::new();
    for e in ev.read() {
        if let AssetEvent::Added { id } | AssetEvent::Modified { id } = e {
            ids.entry(*id).or_insert_with(|| size(*id));
        }
    }
    c.frames += 1;
    c.events += ids.len() as u64;
    c.bytes += ids.values().sum::<f64>();
    if c.frames % 16 == 0 && !ids.is_empty() {
        c.sampled += 1;
        let mut seen = std::collections::HashSet::new();
        for (m, n, parent) in &users {
            let Some(mib) = ids.get(&m.0.id()) else { continue };
            if !seen.insert(m.0.id()) {
                continue;
            }
            let label = n.map(|n| n.as_str().to_string()).or_else(|| parent.and_then(|p| names.get(p.parent()).ok()).map(|n| format!("child of {n}"))).unwrap_or_else(|| "(unnamed)".into());
            let label: String = label.chars().take(48).collect();
            let e = c.by.entry(label).or_default();
            e.0 += 1;
            e.1 += mib;
        }
        let orphans = ids.len() - seen.len();
        if orphans > 0 {
            let e = c.by.entry("(no Mesh3d user)".into()).or_default();
            e.0 += orphans as u32;
        }
    }
    let since = *c.since.get_or_insert_with(Instant::now);
    if since.elapsed().as_secs_f32() < 5.0 {
        return;
    }
    let (f, sm) = (c.frames.max(1) as f64, c.sampled.max(1) as f64);
    let mut top: Vec<(String, (u32, f64))> = c.by.drain().collect();
    top.sort_by(|a, b| b.1.1.total_cmp(&a.1.1).then(b.1.0.cmp(&a.1.0)));
    let top: Vec<String> = top.iter().take(10).map(|(k, (n, mib))| format!("{k} {:.1}/{:.2} MiB", *n as f64 / sm, mib / sm)).collect();
    info!("mesh churn: {:.1} meshes / {:.2} MiB added or modified per frame | per sampled frame: {}", c.events as f64 / f, c.bytes / f, top.join(", "));
    *c = MeshChurn { since: Some(Instant::now()), ..default() };
}

fn add_prepare_split(render_app: &mut bevy::app::SubApp) {
    use bevy::render::{erased_render_asset::prepare_erased_assets, mesh::allocator::allocate_and_free_meshes, render_asset::prepare_assets};
    type Mesh_ = bevy::render::mesh::RenderMesh;
    type Img = bevy::render::texture::GpuImage;
    info!("perf: OPENHL_PREPARE_SPLIT=1: PrepareAssets serialised and timed per kind");
    render_app.init_resource::<PrepSplit>().add_systems(
        Render,
        (
            prep_split_begin.in_set(RenderSystems::PrepareAssets).before(prepare_assets::<Img>).before(allocate_and_free_meshes),
            prep_split_mark::<1>.in_set(RenderSystems::PrepareAssets).after(prepare_assets::<Img>).before(allocate_and_free_meshes),
            prep_split_mark::<2>.in_set(RenderSystems::PrepareAssets).after(allocate_and_free_meshes).before(prepare_assets::<Mesh_>),
            prep_split_mark::<3>.in_set(RenderSystems::PrepareAssets).after(prepare_assets::<Mesh_>).before(prepare_erased_assets::<StdMat3d>),
            prep_split_mark::<4>.in_set(RenderSystems::PrepareAssets).after(prepare_erased_assets::<StdMat3d>).before(prepare_erased_assets::<LayersMat3d>),
            prep_split_end.in_set(RenderSystems::PrepareAssets).after(prepare_erased_assets::<LayersMat3d>),
        )
            .chain(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The vendored exit save (`openhl_pipelines::exit`; bevy_render can't be tested in this
    /// workspace): once only; off, no cache and nothing new skip; a session with new pipelines saves.
    #[test]
    fn the_exit_save_runs_once_and_only_when_needed() {
        use bevy::render::render_resource::openhl_pipelines::exit::{Outcome, skip};
        assert_eq!(skip(true, true, true, 812, 640), None);
        assert_eq!(skip(true, false, true, 812, 640), Some(Outcome::AlreadyRan));
        assert_eq!(skip(false, true, true, 812, 640), Some(Outcome::Off));
        assert_eq!(skip(true, true, false, 812, 640), Some(Outcome::NoCache));
        assert_eq!(skip(true, true, true, 812, 812), Some(Outcome::NothingNew));
        assert_eq!(skip(true, true, true, 0, 0), Some(Outcome::NothingNew));
        assert_eq!(Outcome::AlreadyRan.line(), None);
        assert_eq!(Outcome::Saved { kib: 48812, ms: 640 }.line().unwrap(), "pipeline cache: at exit: saved 48812 KiB in 640 ms");
        assert!(Outcome::NothingNew.line().unwrap().ends_with("not saved (nothing new)"));
        assert!(Outcome::TimedOut.line().unwrap().starts_with("pipeline cache: at exit: not saved (timed out"));
        // No cache in a test process: the real entry point skips at once, and runs only once.
        let save = || bevy::render::render_resource::openhl_pipelines::exit::save(std::time::Duration::from_millis(50));
        assert!(matches!(save(), Outcome::NoCache | Outcome::Off));
        assert_eq!(save(), Outcome::AlreadyRan);
    }

    /// A periodic save in flight is waited for, within the deadline only; the exit save needs room
    /// for two copies of the cache in the commit left; the file is replaced whole.
    #[test]
    fn the_exit_save_waits_checks_memory_and_writes_whole() {
        use bevy::render::render_resource::openhl_pipelines::exit::{enough_memory, wait_turn, write_atomic};
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        use std::time::Duration;
        let flag = AtomicBool::new(true);
        let t = Instant::now();
        assert!(!wait_turn(&flag, t + Duration::from_millis(50)));
        assert!(t.elapsed() >= Duration::from_millis(50));
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(30));
                flag.store(false, Relaxed);
            });
            assert!(wait_turn(&flag, Instant::now() + Duration::from_secs(5)));
        });
        assert!(flag.load(Relaxed), "taken");

        let cache = 50 << 20;
        assert!(enough_memory(Some(21_000), cache), "the 1.0.8 exit 4: 21 GB of commit left");
        assert!(!enough_memory(Some(200), cache));
        assert!(enough_memory(None, cache));

        let dir = std::env::temp_dir().join(format!("openhl-exit-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cache.bin");
        std::fs::write(&path, b"old").unwrap();
        write_atomic(&path, b"new data").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new data");
        assert!(!dir.join("cache.bin.tmp").exists());
        assert!(write_atomic(&dir.join("missing").join("x.bin"), b"y").is_err());
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    /// Baseline frame-time pass: the A/B and census systems initialise in a World (overlapping
    /// `&mut Visibility` queries must not conflict: `hide_mask` panicked with B0001 before).
    #[test]
    fn perf_ab_systems_initialise_in_world() {
        let mut world = World::new();
        let _ = IntoSystem::into_system(hide_mask).initialize(&mut world);
        let _ = IntoSystem::into_system(hide_blend).initialize(&mut world);
        let _ = IntoSystem::into_system(tri_census).initialize(&mut world);
        let _ = IntoSystem::into_system(finish_main).initialize(&mut world);
        let _ = IntoSystem::into_system(prepass_audit).initialize(&mut world);
        let _ = IntoSystem::into_system(mask_census).initialize(&mut world);
        // rc89 `OPENHL_PERF_HITCH`.
        let _ = IntoSystem::into_system(log_hitch).initialize(&mut world);
        let _ = IntoSystem::into_system(frame_csv).initialize(&mut world);
        let _ = IntoSystem::into_system(collect_gpu).initialize(&mut world);
        // rc90 upload notes.
        let _ = IntoSystem::into_system(note_uploads).initialize(&mut world);
        let _ = IntoSystem::into_system(stamp_render::<9>).initialize(&mut world);
    }

    /// rc90 (vendored `GpuImage` chunked uploads): the pieces cover the image data end to end in
    /// `create_texture_with_data`'s order, each within the piece size, extents inside their mip.
    #[test]
    fn chunked_upload_pieces_cover_the_data() {
        use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat, TextureUsages};
        use bevy::render::texture::openhl_pieces;
        type Desc = bevy::render::render_resource::TextureDescriptor<'static>;
        let desc = |w: u32, h: u32, d: u32, mips: u32, dim: TextureDimension, format: TextureFormat| -> Desc { Desc {
            label: None,
            size: Extent3d { width: w, height: h, depth_or_array_layers: d },
            mip_level_count: mips,
            sample_count: 1,
            dimension: dim,
            format,
            usage: TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        } };
        let mib = 1usize << 20;
        let check = |d: &Desc, expect_total: usize, max: usize| {
            let p = openhl_pieces(d, bevy::render::render_resource::TextureDataOrder::LayerMajor, max);
            let mut at = 0;
            for x in &p {
                assert_eq!(x.offset, at, "{x:?}");
                assert!(x.len <= max || x.extent[1] <= 4 || x.extent[2] == 1, "{x:?}");
                let m = d.mip_level_size(x.mip).unwrap().physical_size(d.format);
                assert!(x.origin[0] + x.extent[0] <= m.width && x.origin[1] + x.extent[1] <= m.height, "{x:?} in {m:?}");
                at += x.len;
            }
            assert_eq!(at, expect_total);
            p
        };
        // 4096² BC7, 13 mips: the 16 MiB top mip in 4 MiB row bands.
        let bc7: usize = (0..13).map(|k| { let b = ((4096u32 >> k).max(1).div_ceil(4)) as usize; b * b * 16 }).sum();
        let p = check(&desc(4096, 4096, 1, 13, TextureDimension::D2, TextureFormat::Bc7RgbaUnormSrgb), bc7, 4 * mib);
        assert_eq!(p.iter().filter(|x| x.mip == 0).count(), 4);
        assert_eq!(p.iter().filter(|x| x.mip == 0).map(|x| x.origin[1]).collect::<Vec<_>>(), vec![0, 1024, 2048, 3072]);
        // The probe atlas: a 3D Rgba16Float in depth-slice bands.
        let p = check(&desc(160, 200, 420, 1, TextureDimension::D3, TextureFormat::Rgba16Float), 160 * 200 * 420 * 8, 4 * mib);
        assert_eq!(p.len(), 420usize.div_ceil(4 * mib / (160 * 200 * 8)));
        assert!(p.iter().all(|x| x.extent[0] == 160 && x.extent[1] == 200));
        // A terrain layer array: every (layer, mip) whole, layers in order.
        let arr: usize = 20 * (0..11).map(|k| { let b = ((1024u32 >> k).max(1).div_ceil(4)) as usize; b * b * 16 }).sum::<usize>();
        let p = check(&desc(1024, 1024, 20, 11, TextureDimension::D2, TextureFormat::Bc5RgUnorm), arr, 4 * mib);
        assert_eq!(p.len(), 220);
        assert_eq!((p[0].origin[2], p[11].origin[2], p[11].mip), (0, 1, 0));
    }
}
