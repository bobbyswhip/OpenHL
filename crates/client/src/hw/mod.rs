//! Hardware scaling (docs/design/hardware-scaling.md): detect the machine, pick a quality tier,
//! scale every budget with it, and step down when the machine is overloaded.
//!
//! - [`preflight`] (the launcher, before the window): headless detection; at first launch and
//!   whenever the hardware fingerprint changes, the recommended tier and texture pool are written
//!   into the player's settings (`Settings.quality`, `Settings.texture_pool_mib`), which the
//!   launcher then applies the usual way (`OPENHL_QUALITY`). In between the player's own choice
//!   stands. The record lives in `%LOCALAPPDATA%\OpenHL\hardware.ron`.
//! - [`HardwareScalingPlugin`] (every windowed mode): the [`HardwareScaling`] resource (profile,
//!   recommendation, what is active and why: the settings screen's API), [`ScalingKnobs`] (the
//!   active tier's budgets, read by texture streaming, the streamer, local shadows, fixture
//!   lights, the GI bake and the crowd code), and the [`governor`].
//!
//! Tier = the render preset [`Quality`], Very Low .. Ultra. Dev overrides: `OPENHL_HW_TIER=<tier>`
//! forces one (everything follows it, the settings screen shows it as forced);
//! `OPENHL_QUALITY=auto` (plain `openhl play`) applies the detected tier; `OPENHL_HW_AUTO=0`
//! never writes the player's settings. Detection overrides are in [`detect`].

pub mod crowd;
pub mod detect;
pub mod governor;
pub mod memory;
pub mod threads;
pub mod tiers;
// Dev: address-space census (`OPENHL_MEM_VMMAP`, rc164-mem3).
pub mod vmmap;
// rc165-mem4 (dev builds with `--features memtrace` only): who reserves / commits / releases
// address space (`OPENHL_MEM_VMTRACE=1`). Not compiled into a shipped client.
#[cfg(feature = "memtrace")]
pub mod vmtrace;
// rc165-mem4: the Vulkan driver's command-pool memory goes back when a pool is recycled.
pub mod vkpool;

use std::sync::OnceLock;

use bevy::{prelude::*, render::renderer::RenderAdapter, window::PrimaryMonitor};

pub use detect::HardwareProfile;
pub use tiers::{Recommendation, TierKnobs, tier_label};

use crate::{
    launcher::{InGameSettings, QualityChoice, Settings},
    render::{Quality, RenderSettings},
};

/// Where the active tier came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TierSource {
    /// The detector, at first launch or after a hardware change.
    Auto,
    /// The player's settings (or `OPENHL_QUALITY` / `--quality`).
    #[default]
    Player,
    /// The runtime governor stepped it down.
    Governor,
    /// `OPENHL_HW_TIER` (dev).
    Forced,
}

/// The settings screen's view of hardware scaling (read-only there; change the tier through
/// `Settings.quality` as today — the launcher applies it — or [`HardwareScaling::recommended_settings`]).
#[derive(Resource, Clone, Debug, Default)]
pub struct HardwareScaling {
    pub profile: HardwareProfile,
    /// The detector's tier for this machine and why (one line per component).
    pub recommended: Quality,
    pub reasons: Vec<String>,
    /// What is in force now (mirrors `RenderSettings.quality`) and where it came from.
    pub active: Quality,
    pub source: TierSource,
    /// Times the governor stepped down this session.
    pub governor_steps: u32,
    /// `OPENHL_HW_TIER` is set: the tier cannot be changed from the UI this session.
    pub forced: Option<Quality>,
    /// This launch applied the recommendation (first launch or the hardware changed): the UI may
    /// say so once.
    pub applied_this_launch: bool,
    detected: bool,
    /// The pre-flight's adapter part came from its cache: checked against the renderer's adapter.
    gpu_cached: bool,
    first_launch_pending: bool,
    auto_requested: bool,
}

impl HardwareScaling {
    /// One line: "Detected: NVIDIA GeForce GTX 960, 4 GB graphics memory; 4 threads; 16 GB RAM — recommended Low".
    pub fn summary(&self) -> String {
        format!("Detected: {} — recommended {}", self.profile.summary(), tier_label(self.recommended))
    }

    /// Writes the recommended tier and texture pool into `s` (a "Use recommended settings" action).
    // (Settings-screen API, docs/design/hardware-scaling.md §3.4; the UI wires it.)
    #[allow(dead_code)]
    pub fn recommended_settings(&self, s: &mut Settings) {
        apply_auto(s, self.recommended, &self.profile);
    }
}

/// The active tier's budgets, for the modules that read them (`objects::light`, `render::gi`,
/// `net::npcs`, …). Follows `RenderSettings.quality`.
#[derive(Resource, Clone, Debug)]
pub struct ScalingKnobs(pub TierKnobs);

impl Default for ScalingKnobs {
    fn default() -> Self {
        ScalingKnobs(TierKnobs::for_quality(Quality::High))
    }
}

pub fn choice(q: Quality) -> QualityChoice {
    match q {
        Quality::VeryLow => QualityChoice::VeryLow,
        Quality::Low => QualityChoice::Low,
        Quality::Medium => QualityChoice::Medium,
        Quality::High => QualityChoice::High,
        Quality::Ultra => QualityChoice::Ultra,
    }
}

/// The detector's latest recommendation (index into `Quality::ALL`; `u8::MAX` = none yet), for
/// the in-game Quality row's Auto.
static RECOMMENDED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(u8::MAX);

fn note_recommended(q: Quality) {
    if let Some(i) = Quality::ALL.iter().position(|x| *x == q) {
        RECOMMENDED.store(i as u8, std::sync::atomic::Ordering::Relaxed);
    }
}

pub fn recommended_now() -> Option<Quality> {
    Quality::ALL.get(RECOMMENDED.load(std::sync::atomic::Ordering::Relaxed) as usize).copied()
}

/// What Auto sets in the player's settings for a recommendation: the tier and its texture pool.
/// Returns whether anything changed.
pub fn apply_auto(settings: &mut Settings, tier: Quality, profile: &HardwareProfile) -> bool {
    let pool = TierKnobs::for_machine(tier, profile.ram_mib, profile.ram_free_mib).texture_pool_mib;
    let changed = settings.quality != choice(tier) || settings.texture_pool_mib != pool;
    settings.quality = choice(tier);
    settings.texture_pool_mib = pool;
    changed
}

/// `OPENHL_HW_TIER` (dev / tests).
pub fn forced_tier() -> Option<Quality> {
    std::env::var("OPENHL_HW_TIER").ok().and_then(|v| Quality::parse(&v))
}

/// The launcher's pre-flight result (so the plugin reuses the detection).
pub struct Preflight {
    pub profile: HardwareProfile,
    pub recommendation: Recommendation,
    /// The tier written into the player's settings this launch, if any.
    pub applied: Option<Quality>,
    /// The adapter part came from `detect::AdapterCache` (checked against the renderer's adapter
    /// on the first frame).
    pub gpu_cached: bool,
    /// Where the pre-flight's time went, for the launcher's `startup:` line.
    pub split: String,
}

static PREFLIGHT: OnceLock<Preflight> = OnceLock::new();

/// [`preflight`] runs in `launcher::main` before Bevy's `LogPlugin` exists, so a plain `info!`
/// there is dropped (render-129: no "existing settings kept" / first-launch line in the log). Its
/// lines wait here and [`HardwareScalingPlugin`]'s build logs them (same posture as
/// [`threads::take_plan_note`]).
static PREFLIGHT_LOG: std::sync::Mutex<Vec<(bevy::log::Level, String)>> = std::sync::Mutex::new(Vec::new());

fn pre_log(level: bevy::log::Level, line: String) {
    if let Ok(mut v) = PREFLIGHT_LOG.lock() {
        v.push((level, line));
    }
}

/// Drains the buffered pre-flight lines (each is logged once).
pub fn take_preflight_log() -> Vec<(bevy::log::Level, String)> {
    PREFLIGHT_LOG.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default()
}

fn emit_preflight_log(lines: Vec<(bevy::log::Level, String)>) {
    use bevy::log::Level;
    for (level, line) in lines {
        if level <= Level::WARN {
            warn!("{line}");
        } else if level >= Level::DEBUG {
            debug!("{line}");
        } else {
            info!("{line}");
        }
    }
}

/// The auto tier (RC20 default on; `OPENHL_HW_AUTO=0` opts out: the profile is then detected
/// in-app on the first frame and only logged).
pub fn auto_enabled() -> bool {
    std::env::var("OPENHL_HW_AUTO").map_or(true, |v| v != "0")
}

/// Headless detection before the launcher's window; applies the recommendation to `settings` at
/// first launch and when the hardware changed (and saves them). Idempotent per process. `None`
/// when the auto tier is off (nothing runs, nothing is written).
pub fn preflight(settings: &mut Settings, writable: bool) -> Option<&'static Preflight> {
    if !auto_enabled() {
        return None;
    }
    // Test and capture runs (`--launcher-test`, `OPENHL_CAPTURE_DIR`) never write a player's
    // settings or hardware record: they detect and log only.
    let writable = writable && std::env::var_os("OPENHL_CAPTURE_DIR").is_none();
    if let Some(p) = PREFLIGHT.get() {
        return Some(p);
    }
    let t = std::time::Instant::now();
    let detect::Detected { profile, system_ms, gpu_ms, gpu_cached } = detect::detect_headless();
    let recommendation = tiers::recommend(&profile.specs());
    let fingerprint = profile.fingerprint();
    let record = detect::HardwareRecord::load();
    let settings_exist = crate::launcher::settings_path().exists();
    let decision = auto_decision(record.as_ref().map(|r| r.fingerprint.as_str()), &fingerprint, settings_exist);
    let changed = decision == AutoDecision::Apply;
    let mut applied = None;
    note_recommended(recommendation.tier);
    if writable && settings.quality_auto && forced_tier().is_none() {
        // 1.0.3 Auto (the default): the machine as it is at this launch decides, every launch; a
        // tier from an earlier launch never pins it. The governor steps it down at runtime.
        let was = settings.quality;
        if apply_auto(settings, recommendation.tier, &profile)
            && let Err(e) = settings.save()
        {
            pre_log(bevy::log::Level::WARN, format!("hw: saving settings: {e:#}"));
        }
        applied = Some(recommendation.tier);
        // (Also when the same hardware is judged differently now, e.g. less free RAM: the record's
        // tier and reasons are what a bug report shows, and went stale until the hardware changed.)
        if decision != AutoDecision::Nothing || record.as_ref().is_some_and(|r| r.recommended != recommendation.tier.name() || r.reasons != recommendation.reasons) {
            let rec = detect::HardwareRecord {
                fingerprint,
                recommended: recommendation.tier.name().to_owned(),
                applied: recommendation.tier.name().to_owned(),
                detected_at: format!("{:?}", std::time::SystemTime::now()),
                profile: profile.clone(),
                reasons: recommendation.reasons.clone(),
            };
            if let Err(e) = rec.save() {
                pre_log(bevy::log::Level::WARN, format!("hw: saving {}: {e:#}", detect::record_path().display()));
            }
        }
        pre_log(bevy::log::Level::INFO, format!(
            "hw: {}: Auto quality {} (was {:?}), {:.0} MiB texture pool ({})",
            profile.summary(),
            tier_label(recommendation.tier),
            was,
            settings.texture_pool_mib,
            recommendation.reasons.join("; ")
        ));
    } else if writable && decision == AutoDecision::RecordOnly {
        // A player who already has settings (an RC tester's, the owner's) keeps their quality;
        // only the fingerprint is remembered, so a later hardware change is still noticed.
        let rec = detect::HardwareRecord {
            fingerprint: fingerprint.clone(),
            recommended: recommendation.tier.name().to_owned(),
            applied: format!("kept:{}", settings.quality.env_value()),
            detected_at: format!("{:?}", std::time::SystemTime::now()),
            profile: profile.clone(),
            reasons: recommendation.reasons.clone(),
        };
        if let Err(e) = rec.save() {
            pre_log(bevy::log::Level::WARN, format!("hw: saving {}: {e:#}", detect::record_path().display()));
        }
        pre_log(bevy::log::Level::INFO, format!("hw: {} — recommended {} ({}); existing settings kept ({:?}), hardware recorded", profile.summary(), tier_label(recommendation.tier), recommendation.reasons.join("; "), settings.quality));
    } else if writable && changed && forced_tier().is_none() {
        let knobs = TierKnobs::for_machine(recommendation.tier, profile.ram_mib, profile.ram_free_mib);
        settings.quality = choice(recommendation.tier);
        settings.texture_pool_mib = knobs.texture_pool_mib;
        if let Err(e) = settings.save() {
            pre_log(bevy::log::Level::WARN, format!("hw: saving settings: {e:#}"));
        }
        applied = Some(recommendation.tier);
        let rec = detect::HardwareRecord {
            fingerprint,
            recommended: recommendation.tier.name().to_owned(),
            applied: recommendation.tier.name().to_owned(),
            detected_at: format!("{:?}", std::time::SystemTime::now()),
            profile: profile.clone(),
            reasons: recommendation.reasons.clone(),
        };
        if let Err(e) = rec.save() {
            pre_log(bevy::log::Level::WARN, format!("hw: saving {}: {e:#}", detect::record_path().display()));
        }
        pre_log(bevy::log::Level::INFO, format!(
            "hw: {} ({}): quality {} and a {:.0} MiB texture pool written to settings ({})",
            if record.is_none() { "first launch" } else { "hardware changed" },
            profile.summary(),
            tier_label(recommendation.tier),
            knobs.texture_pool_mib,
            recommendation.reasons.join("; ")
        ));
    } else {
        pre_log(bevy::log::Level::INFO, format!(
            "hw: {} — recommended {} ({}); settings keep {:?}{}",
            profile.summary(),
            tier_label(recommendation.tier),
            recommendation.reasons.join("; "),
            settings.quality,
            if !writable { " (test / capture run: nothing written)" } else if decision == AutoDecision::Nothing { " (same hardware as last time)" } else { "" }
        ));
    }
    let total_ms = t.elapsed().as_secs_f32() * 1000.0;
    let split = preflight_split(system_ms, gpu_ms, gpu_cached, total_ms);
    pre_log(bevy::log::Level::DEBUG, format!("hw: pre-flight detection took {total_ms:.0} ms ({split})"));
    Some(PREFLIGHT.get_or_init(|| Preflight { profile, recommendation, applied, gpu_cached, split }))
}

/// "hw 8270 ms: memory + CPU 40, GPU 8200 (probed), record + settings 30".
fn preflight_split(system_ms: f32, gpu_ms: f32, gpu_cached: bool, total_ms: f32) -> String {
    format!(
        "hw {total_ms:.0} ms: memory + CPU {system_ms:.0}, GPU {gpu_ms:.0} ({}), record + settings {:.0}",
        if gpu_cached { "cached" } else { "probed" },
        (total_ms - system_ms - gpu_ms).max(0.0)
    )
}

/// What the auto tier does at a launch (coordinator rule, RC20).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoDecision {
    /// No settings and no record: a first launch — write the detected tier and the record.
    /// Or: the recorded fingerprint differs from the hardware — write both too.
    Apply,
    /// Settings exist but no record (an install from before hardware scaling): keep the player's
    /// quality, record the fingerprint only.
    RecordOnly,
    /// Same hardware as recorded: nothing.
    Nothing,
}

pub fn auto_decision(recorded: Option<&str>, fingerprint: &str, settings_exist: bool) -> AutoDecision {
    match recorded {
        None if settings_exist => AutoDecision::RecordOnly,
        None => AutoDecision::Apply,
        Some(r) if r != fingerprint => AutoDecision::Apply,
        Some(_) => AutoDecision::Nothing,
    }
}

/// Whether `apply_knobs` writes the tier's budgets (from `OPENHL_HW_KNOBS=1`; tests insert it).
#[derive(Resource, Clone, Copy, Debug, Default)]
pub struct KnobsEnabled(pub bool);

pub struct HardwareScalingPlugin;

impl Plugin for HardwareScalingPlugin {
    fn build(&self, app: &mut App) {
        let mut hw = HardwareScaling { auto_requested: std::env::var("OPENHL_QUALITY").is_ok_and(|v| v.eq_ignore_ascii_case("auto")), ..default() };
        if let Some(p) = PREFLIGHT.get() {
            hw.profile = p.profile.clone();
            hw.recommended = p.recommendation.tier;
            hw.reasons = p.recommendation.reasons.clone();
            hw.detected = true;
            hw.gpu_cached = p.gpu_cached;
            hw.applied_this_launch = p.applied.is_some();
            hw.first_launch_pending = p.applied.is_some();
            if let Some(q) = p.applied {
                hw.source = TierSource::Auto;
                hw.active = q;
            }
        } else {
            detect::system_part(&mut hw.profile);
        }
        if let Some(f) = forced_tier() {
            hw.forced = Some(f);
            hw.source = TierSource::Forced;
            hw.active = f;
            if let Some(mut r) = app.world_mut().get_resource_mut::<RenderSettings>() {
                r.quality = f;
            }
            info!("hw: tier forced to {} (OPENHL_HW_TIER)", tier_label(f));
        }
        if !app.world().contains_resource::<KnobsEnabled>() {
            app.insert_resource(KnobsEnabled(knobs_enabled()));
        }
        if !knobs_enabled() {
            info!("hw: tier knobs off (OPENHL_HW_KNOBS=0): render preset only");
        }
        if let Some(line) = threads::take_plan_note() {
            info!("{line}");
        }
        emit_preflight_log(take_preflight_log());
        if !alloc_purge_enabled() {
            info!("hw: allocator purge delay left at mimalloc's default (OPENHL_HW_ALLOC_PURGE=0)");
        }
        app.insert_resource(hw)
            .init_resource::<ScalingKnobs>()
            .add_systems(PreUpdate, (first_frame, apply_knobs, loading_material_budget).chain())
            .add_systems(Update, relax_alloc_purge);
        memory::add_systems(app);
        if governor::enabled() {
            app.init_resource::<governor::Governor>().add_systems(Last, (governor::govern, governor::expire_notice));
        } else {
            info!("hw: overload governor off (OPENHL_HW_GOVERNOR=0)");
        }
    }
}

/// Sets the active tier everywhere: the render settings now, and (in the launcher's app) the
/// player's saved settings through the launcher's own path, so its live-apply agrees.
pub fn set_tier(to: Quality, source: TierSource, render: &mut RenderSettings, hw: &mut HardwareScaling, messages: Option<ResMut<Messages<InGameSettings>>>) {
    if render.quality != to {
        render.quality = to;
    }
    hw.active = to;
    hw.source = source;
    if let Some(mut m) = messages {
        let mut s = Settings::load();
        s.quality = choice(to);
        let knobs = TierKnobs::for_machine(to, hw.profile.ram_mib, hw.profile.ram_free_mib);
        if s.texture_pool_mib > knobs.texture_pool_mib {
            s.texture_pool_mib = knobs.texture_pool_mib;
        }
        m.write(InGameSettings(s));
    }
}

/// Fills the adapter and display parts of the profile from the live app once (play mode has no
/// pre-flight), applies `OPENHL_QUALITY=auto`, and finishes a first launch's display rule.
fn first_frame(
    mut hw: ResMut<HardwareScaling>,
    adapter: Option<Res<RenderAdapter>>,
    monitors: Query<&bevy::window::Monitor, With<PrimaryMonitor>>,
    render: Option<ResMut<RenderSettings>>,
    messages: Option<ResMut<Messages<InGameSettings>>>,
    mut done: Local<bool>,
) {
    if *done {
        return;
    }
    let Some(adapter) = adapter else { return };
    *done = true;
    if !hw.detected {
        detect::adapter_part(&mut hw.profile, &adapter.0);
        hw.detected = true;
    } else if hw.gpu_cached && !detect::same_adapter(&hw.profile, &adapter.0.get_info()) {
        // The cached adapter part named another GPU than the renderer opened (a preference
        // changed in the driver's control panel, which the cache key cannot see): drop the cache,
        // take the live adapter, and let the recommendation below step the Auto tier down if the
        // live card rates lower (the first-launch branch).
        warn!("hw: the remembered GPU ({}) is not the one the renderer opened ({}): adapter cache dropped, tier re-judged", hw.profile.gpu_name, adapter.0.get_info().name);
        detect::forget_adapter_cache();
        detect::adapter_part(&mut hw.profile, &adapter.0);
        hw.gpu_cached = false;
    }
    if let Some(m) = monitors.iter().next() {
        hw.profile.display = Some((m.physical_width, m.physical_height));
        hw.profile.refresh_hz = m.refresh_rate_millihertz.map(|mhz| mhz as f32 / 1000.0);
    }
    let rec = tiers::recommend(&hw.profile.specs());
    note_recommended(rec.tier);
    hw.recommended = rec.tier;
    hw.reasons = rec.reasons;
    info!("hw: {}", hw.summary());
    let Some(mut render) = render else { return };
    if hw.forced.is_some() {
        return;
    }
    if hw.auto_requested {
        // Plain `openhl play` with OPENHL_QUALITY=auto: the detected tier.
        let to = hw.recommended;
        info!("hw: OPENHL_QUALITY=auto: quality {}", tier_label(to));
        set_tier(to, TierSource::Auto, &mut render, &mut hw, None);
    } else if hw.first_launch_pending && hw.recommended < render.quality {
        // The pre-flight had no display: a 4K screen takes one more step.
        let to = hw.recommended;
        info!("hw: first launch, display rule: quality {} -> {}", tier_label(render.quality), tier_label(to));
        set_tier(to, TierSource::Auto, &mut render, &mut hw, messages);
        if let Some(mut r) = detect::HardwareRecord::load() {
            r.applied = to.name().to_owned();
            let _ = r.save();
        }
    } else {
        hw.active = render.quality;
    }
    hw.first_launch_pending = false;
}

fn env_set(k: &str) -> bool {
    std::env::var_os(k).is_some()
}

/// The tier knobs (RC20 default on; `OPENHL_HW_KNOBS=0` opts out: a tier then changes only the
/// render preset and every other budget keeps the value it shipped with).
pub fn knobs_enabled() -> bool {
    std::env::var("OPENHL_HW_KNOBS").map_or(true, |v| v != "0")
}

/// mimalloc returns freed segments to the OS at once (`mi_option_purge_delay = 0`; its default
/// keeps them for re-use). hardware-scaling.md §5.3/§5.4: a castle-start load on this box held
/// 23-27 GB private / 15-17 GB working set, 17 / 9.8 GB with the purge; the Great Hall hold A/B
/// showed no frame cost (p50 10.8 vs 13.2 ms) and −1.4 GB working set. RC20 default on;
/// `OPENHL_HW_ALLOC_PURGE=0` opts out.
pub fn alloc_purge_enabled() -> bool {
    std::env::var("OPENHL_HW_ALLOC_PURGE").map_or(true, |v| v != "0")
}

/// mimalloc's option API, from the static library `libmimalloc-sys` already links (its Rust
/// bindings for these sit behind an `extended` feature that would add a crate; the C symbols are
/// always there). `mi_option_purge_delay` is 15 in the bundled mimalloc 3.3.2 (`libmimalloc-sys`
/// 0.1.49 builds `c_src/mimalloc/v3`; `mimalloc.h` `mi_option_e`: `deprecated_eager_commit_delay`
/// 14, `purge_delay` 15, `use_numa_nodes` 16; the same index as in 2.x).
#[cfg(not(feature = "system-alloc"))]
unsafe extern "C" {
    fn mi_option_set(option: std::os::raw::c_int, value: std::os::raw::c_long);
}
#[cfg(not(feature = "system-alloc"))]
const MI_OPTION_PURGE_DELAY: std::os::raw::c_int = 15;

/// Purge delay (ms) while the world is still loading, back to 0 once it is playable
/// ([`relax_alloc_purge`]). **Default 0 = the RC20 behaviour**; `OPENHL_HW_ALLOC_PURGE_LOAD_MS=<ms>`
/// is a tester knob. hardware-scaling.md §5.5 (render-129): a cold home's first load runs the
/// tier exports on ~35 threads (rayon's 28 + `hlassets`' own) at 15-18 GB/s of allocation churn;
/// the render thread's `Prepare` set then takes 10-26 s in one frame while the main thread waits
/// for the render world (the loading-screen freeze, and the time-out through the keep-alives it
/// stops). With the purge at 0 every freed block also round-trips the kernel, and the perf heap
/// probe measured 83 µs per alloc + free; 250 ms here brought that to 33 µs and the cold load
/// from 107 to 90 s (one run each), **but not the stall** (7.4 + 8.2 s back to back instead of
/// one 15.9 s), so it is not the fix and does not change the default.
pub fn alloc_purge_load_ms() -> i64 {
    std::env::var("OPENHL_HW_ALLOC_PURGE_LOAD_MS").ok().and_then(|v| v.parse::<i64>().ok()).map_or(0, |v| v.max(0))
}

/// Perf-2: purge delay (ms) once the world is playable. 0 (the RC20 behaviour) hands every freed
/// segment straight back to the OS, so the 0.7-1.5 GB/s of steady-state churn re-faults its pages
/// (up to 380k page faults/s, 1-2 cores of kernel time in fights). A short delay lets mimalloc
/// reuse them while still returning memory within a fraction of a second.
/// `OPENHL_HW_ALLOC_PURGE_STEADY_MS=<ms>` (`0` = the RC20 immediate purge).
pub fn alloc_purge_steady_ms() -> i64 {
    std::env::var("OPENHL_HW_ALLOC_PURGE_STEADY_MS").ok().and_then(|v| v.trim().parse::<i64>().ok()).map_or(STEADY_PURGE_DEFAULT_MS, |v| v.max(0))
}

/// [`alloc_purge_steady_ms`]'s default.
pub const STEADY_PURGE_DEFAULT_MS: i64 = 0;

/// The purge delay [`configure_allocator`] chose for the load (logged and relaxed by [`relax_alloc_purge`]).
static LOAD_PURGE_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(-1);

/// Call first thing in `main` (before the app allocates in earnest): applies the allocator
/// options above. A no-op with `--features system-alloc`.
pub fn configure_allocator() {
    memory::configure_commit();
    #[cfg(not(feature = "system-alloc"))]
    if alloc_purge_enabled() {
        let ms = alloc_purge_load_ms();
        LOAD_PURGE_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
        // SAFETY: sets a process-wide allocator option (plain C call, no pointers); mimalloc
        // reads it when it purges, so setting it after the first allocations is fine.
        unsafe { mi_option_set(MI_OPTION_PURGE_DELAY, ms as std::os::raw::c_long) };
    }
}

/// Once the world is playable the load's churn is over: back to the RC20 purge (0 ms, RAM
/// headroom). Logs the load value once so a run's log shows what the allocator did.
fn relax_alloc_purge(playable: Option<Res<crate::camera::Playable>>, mut logged: Local<bool>, mut done: Local<bool>) {
    let ms = LOAD_PURGE_MS.load(std::sync::atomic::Ordering::Relaxed);
    if !*logged {
        *logged = true;
        match ms {
            -1 => {} // the plugin's build already said the purge is off
            0 => info!("hw: allocator purge delay 0 ms (OPENHL_HW_ALLOC_PURGE_LOAD_MS=<ms> keeps freed memory that long while the world loads)"),
            ms => info!("hw: allocator purge delay {ms} ms while the world loads, 0 once playable (OPENHL_HW_ALLOC_PURGE_LOAD_MS)"),
        }
    }
    let steady = alloc_purge_steady_ms();
    if *done || ms < 0 || ms == steady || !playable.is_some_and(|p| p.0) {
        return;
    }
    *done = true;
    #[cfg(not(feature = "system-alloc"))]
    // SAFETY: as in `configure_allocator`.
    unsafe {
        mi_option_set(MI_OPTION_PURGE_DELAY, steady as std::os::raw::c_long)
    };
    info!("hw: allocator purge delay {ms} -> {steady} ms (world playable; OPENHL_HW_ALLOC_PURGE_STEADY_MS)");
}

/// Frame-paced loading-screen budgets and a material-assignment budget behind the loading screen
/// (the launcher's `menu_budget`, [`loading_material_budget`] and the knobs' pacing band). RC20
/// default: on for Very Low and Low (smoothness over load time on small machines), off from
/// Medium up (§5.3: ~8 s longer loads for a steadier but not 60 fps screen).
/// `OPENHL_HW_LOAD_PACE=1` / `=0` force it for every tier.
pub fn load_pace_enabled(q: Quality) -> bool {
    match std::env::var("OPENHL_HW_LOAD_PACE").ok().as_deref() {
        Some("1") => true,
        Some("0") => false,
        _ => q <= Quality::Low,
    }
}

/// Standalone `play` / `level` (no launcher): `hlmaterial::apply_materials` had no budget at all
/// behind HL's loading screen, so a load's material builds and per-mesh tangent passes ran as
/// long as they liked in one frame (smoke runs: 0.1-6 s frames on a 4-CPU box). With the pacing
/// switch on, the tier's `loading_material_ms` applies while the game is not yet playable and is
/// removed once it is; the launcher's app keeps its own rule (`menu_budget`).
fn loading_material_budget(
    mut commands: Commands,
    knobs: Res<ScalingKnobs>,
    playable: Option<Res<crate::camera::Playable>>,
    launcher: Option<Res<State<crate::launcher::GameState>>>,
    budget: Option<Res<crate::hlmaterial::ApplyBudget>>,
    mut ours: Local<bool>,
) {
    if launcher.is_some() || !load_pace_enabled(knobs.0.quality) {
        return;
    }
    let loading = playable.is_some_and(|p| !p.0);
    match (loading, budget.as_deref(), *ours) {
        (true, None, _) => {
            commands.insert_resource(crate::hlmaterial::ApplyBudget(knobs.0.loading_material_ms));
            *ours = true;
        }
        (true, Some(b), true) if (b.0 - knobs.0.loading_material_ms).abs() > 0.01 => commands.insert_resource(crate::hlmaterial::ApplyBudget(knobs.0.loading_material_ms)),
        (false, Some(_), true) => {
            commands.remove_resource::<crate::hlmaterial::ApplyBudget>();
            *ours = false;
        }
        _ => {}
    }
}

type KnobTargets<'w> = (
    Option<ResMut<'w, crate::texstream::TexStreamSettings>>,
    Option<ResMut<'w, crate::world::stream::StreamSettings>>,
    Option<ResMut<'w, crate::world::tier::TierSettings>>,
    Option<ResMut<'w, crate::world::LocalShadowSettings>>,
    Option<ResMut<'w, bevy::render::render_asset::RenderAssetBytesPerFrame>>,
);

/// Follows `RenderSettings.quality`: on every tier change, the tier's knobs go into the texture
/// streamer, the streamer, the tier spawner and the GPU upload budget (env A/B overrides of a
/// knob are respected); the local-shadow caps are enforced every frame (another system sizes them
/// from the card once it is known).
fn apply_knobs(
    render: Option<ResMut<RenderSettings>>,
    mut hw: ResMut<HardwareScaling>,
    mut knobs: ResMut<ScalingKnobs>,
    (tex, stream, tier, shadows, upload): KnobTargets,
    mut applied: Local<Option<Quality>>,
    enabled: Res<KnobsEnabled>,
) {
    let Some(mut render) = render else { return };
    if let Some(f) = hw.forced
        && render.quality != f
    {
        render.quality = f;
    }
    let q = render.quality;
    if hw.active != q {
        // Changed behind our back after the first apply (settings screen, F6): the player's choice.
        // (The governor and the auto paths set `active` themselves before this runs.)
        if applied.is_some() && hw.source != TierSource::Forced {
            hw.source = TierSource::Player;
        }
        hw.active = q;
    }
    if !enabled.0 {
        return;
    }
    let k = TierKnobs::for_machine(q, hw.profile.ram_mib, hw.profile.ram_free_mib);
    let ram_capped = k != TierKnobs::for_quality(q);
    if let Some(mut s) = shadows
        && k.local_shadow_lights != usize::MAX
        && (s.max > k.local_shadow_lights || s.view_budget > k.local_shadow_views)
        && !env_set("OPENHL_LOCAL_SHADOWS")
        && !env_set("OPENHL_LOCAL_SHADOW_VIEWS")
    {
        s.max = s.max.min(k.local_shadow_lights);
        s.view_budget = s.view_budget.min(k.local_shadow_views);
        s.auto_budget = false;
    }
    if *applied == Some(q) {
        return;
    }
    let stepped_down = applied.is_some_and(|a| q < a);
    *applied = Some(q);
    knobs.0 = k.clone();
    if ram_capped {
        info!(
            "hw: {:.0} GB of system memory, {:.1} GB free at launch ({:?}): {} keeps its preset and texture pool, {} warm tiers, {} texture loads in flight, {} tiers loading at once ({} while the world loads) (OPENHL_HW_RAM_BUDGETS=0 = the tier's own)",
            hw.profile.ram_mib / 1024.0,
            hw.profile.ram_free_mib / 1024.0,
            memory::usable_ram_class(hw.profile.ram_mib, hw.profile.ram_free_mib),
            tier_label(q),
            k.warm_tiers,
            k.texture_loads_in_flight,
            k.max_loading,
            k.load_max_loading
        );
    }
    if let Some(mut t) = tex {
        if !env_set("OPENHL_TEXTURE_MIP_BIAS") {
            t.mip_bias = k.texture_mip_bias;
        }
        t.max_texture_px = k.max_texture_px;
        t.upload_mib_per_frame = k.texture_upload_mib;
        t.uploads_per_frame = k.texture_loads_in_flight;
        t.loads_in_flight = k.texture_loads_in_flight;
        t.load_mib_in_flight = k.texture_loads_in_flight as f32 * 10.0;
        if (stepped_down || ram_capped) && t.pool_mib > k.texture_pool_mib {
            t.pool_mib = k.texture_pool_mib;
        }
    }
    if let Some(mut s) = stream {
        s.radius_scale = k.stream_radius_scale;
        if !env_set("OPENHL_UPLOAD_MIB") {
            s.upload_mib_per_frame = Some(k.upload_mib_per_frame);
        }
        if !env_set("OPENHL_SPAWN_PER_FRAME") {
            s.steady_max_entities = k.steady_spawns_per_frame;
        }
        s.initial_budget_ms = k.initial_budget_ms;
        s.initial_max_entities = k.initial_spawns_per_frame;
        if !env_set("OPENHL_INITIAL_MAX_LOADING") {
            s.initial_max_loading = k.load_max_loading;
        }
        if !env_set("OPENHL_TRANSIT_BUDGET_MS") {
            s.covered_budget_ms = k.covered_budget_ms;
        }
        if !env_set("OPENHL_TRANSIT_SPAWN_PER_FRAME") {
            s.covered_max_entities = k.covered_spawns_per_frame;
        }
        // The 60 fps pacing band only where the load pacing is on for this tier; else the shipped
        // 45 / 70 / 0.25 rule stays (`StreamSettings::default`).
        let shipped = crate::world::stream::StreamSettings::default();
        let paced = load_pace_enabled(q);
        if !env_set("OPENHL_LOAD_PACE_MS") {
            s.pace_ok_ms = if paced { k.load_frame_ok_ms } else { shipped.pace_ok_ms };
            s.pace_slow_ms = if paced { k.load_frame_slow_ms } else { shipped.pace_slow_ms };
        }
        if !env_set("OPENHL_LOAD_PACE_START") {
            s.pace_start = if paced { k.load_pace_start } else { shipped.pace_start };
        }
    }
    if let Some(mut t) = tier {
        t.warm_tiers = k.warm_tiers;
        t.max_loading = k.max_loading;
        t.lod_distance_scale = k.lod_distance_scale;
        t.cell_spawn_per_frame = k.cell_spawns_per_frame;
        if !env_set("OPENHL_DESPAWN_PER_FRAME") {
            t.despawn_per_frame = k.despawns_per_frame;
        }
    }
    if let Some(mut u) = upload
        && !env_set("OPENHL_UPLOAD_MIB")
    {
        u.max_bytes = Some((k.upload_mib_per_frame * 1024.0 * 1024.0) as usize);
    }
    info!(
        "hw: tier {} ({:?}): texture pool ≤ {:.0} MiB, mip bias {:+.1}, max texture {} px, uploads {:.0} MiB/frame, spawns {}/frame, stream radius ×{:.2}, local shadows {}, fixture lights {}, GI bake {:.0} ms",
        tier_label(q),
        hw.source,
        k.texture_pool_mib,
        k.texture_mip_bias,
        if k.max_texture_px == 0 { "any".to_owned() } else { k.max_texture_px.to_string() },
        k.upload_mib_per_frame,
        k.steady_spawns_per_frame,
        k.stream_radius_scale,
        if k.local_shadow_lights == usize::MAX { "card's".to_owned() } else { k.local_shadow_lights.to_string() },
        k.fixture_lights,
        k.gi_bake_ms
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every tier maps to a settings choice and back.
    #[test]
    fn tiers_round_trip_through_the_settings_choice() {
        for q in Quality::ALL {
            assert_eq!(Quality::parse(choice(q).env_value()), Some(q));
        }
    }

    /// render-129: pre-flight lines are buffered (no logger yet) and drained exactly once.
    #[test]
    fn preflight_log_is_buffered_then_drained() {
        let marker = "hw: test marker — existing settings kept".to_owned();
        pre_log(bevy::log::Level::INFO, marker.clone());
        // Another test's plugin build may drain concurrently; either way the line leaves exactly once.
        let first = take_preflight_log();
        let second = take_preflight_log();
        assert!(!second.iter().any(|(_, l)| *l == marker));
        if first.iter().any(|(_, l)| *l == marker) {
            assert!(first.iter().any(|(lv, l)| *l == marker && *lv == bevy::log::Level::INFO));
        }
        emit_preflight_log(first);
    }

    /// The plugin's systems initialise in a world with the resources they read (overlapping-query rule).
    #[test]
    fn plugin_initialises_in_a_world() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(RenderSettings::default()).add_plugins(HardwareScalingPlugin);
        app.insert_resource(crate::world::stream::StreamSettings::default()).insert_resource(crate::world::tier::TierSettings::default()).insert_resource(crate::texstream::TexStreamSettings::default());
        app.update();
        app.update();
        let hw = app.world().resource::<HardwareScaling>();
        assert!(hw.profile.threads >= 1);
        assert_eq!(app.world().resource::<ScalingKnobs>().0.quality, app.world().resource::<RenderSettings>().quality);
    }

    /// With the knobs off (the RC19 default) a tier change touches nothing but the render preset.
    #[test]
    fn knobs_off_leave_every_budget_as_shipped() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(RenderSettings::default()).insert_resource(KnobsEnabled(false)).add_plugins(HardwareScalingPlugin);
        app.insert_resource(crate::world::stream::StreamSettings::default()).insert_resource(crate::world::tier::TierSettings::default()).insert_resource(crate::texstream::TexStreamSettings { pool_mib: 3000.0, ..Default::default() });
        app.update();
        app.world_mut().resource_mut::<RenderSettings>().quality = Quality::VeryLow;
        app.update();
        let t = app.world().resource::<crate::texstream::TexStreamSettings>();
        assert_eq!((t.max_texture_px, t.pool_mib), (0, 3000.0));
        let s = app.world().resource::<crate::world::stream::StreamSettings>();
        assert_eq!((s.steady_max_entities, s.initial_budget_ms, s.pace_ok_ms, s.pace_slow_ms), (500, 25.0, 45.0, 70.0));
        assert_eq!(app.world().resource::<ScalingKnobs>().0.quality, Quality::High);
    }

    /// Changing the quality re-applies the knobs; stepping down caps the texture pool.
    #[test]
    fn knobs_follow_the_quality_and_cap_the_pool_on_the_way_down() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(RenderSettings::default()).insert_resource(KnobsEnabled(true)).add_plugins(HardwareScalingPlugin);
        app.insert_resource(crate::world::stream::StreamSettings::default()).insert_resource(crate::world::tier::TierSettings::default()).insert_resource(crate::texstream::TexStreamSettings { pool_mib: 3000.0, ..Default::default() });
        app.update();
        app.world_mut().resource_mut::<RenderSettings>().quality = Quality::VeryLow;
        app.update();
        let t = app.world().resource::<crate::texstream::TexStreamSettings>();
        assert_eq!((t.max_texture_px, t.pool_mib), (1024, 1000.0));
        let s = app.world().resource::<crate::world::stream::StreamSettings>();
        assert_eq!((s.steady_max_entities, s.initial_budget_ms), (200, 8.0));
        // The 60 fps pacing band follows the load-pace rule for the tier (unless the env forces it).
        if std::env::var_os("OPENHL_HW_LOAD_PACE").is_none() && std::env::var_os("OPENHL_LOAD_PACE_MS").is_none() {
            assert_eq!((s.pace_ok_ms, s.pace_slow_ms, s.pace_start), (14.0, 18.0, 0.05));
        }
        assert_eq!(app.world().resource::<crate::world::tier::TierSettings>().warm_tiers, 0);
        assert_eq!(app.world().resource::<HardwareScaling>().source, TierSource::Player);
        // Back up to High: the shipped pacing rule returns (High loads at full speed).
        app.world_mut().resource_mut::<RenderSettings>().quality = Quality::High;
        app.update();
        let s = app.world().resource::<crate::world::stream::StreamSettings>();
        if std::env::var_os("OPENHL_HW_LOAD_PACE").is_none() && std::env::var_os("OPENHL_LOAD_PACE_MS").is_none() {
            assert_eq!((s.pace_ok_ms, s.pace_slow_ms, s.pace_start), (45.0, 70.0, 0.25));
        }
        assert_eq!(s.steady_max_entities, 500);
    }

    /// A player who already has a settings.ron (every RC tester, the owner) keeps their quality on
    /// the first RC20 launch: only the fingerprint is recorded. Hardware changes still apply.
    #[test]
    fn existing_settings_without_a_record_keep_their_quality() {
        assert_eq!(auto_decision(None, "gpu|8017|64|28", true), AutoDecision::RecordOnly);
        assert_eq!(auto_decision(None, "gpu|8017|64|28", false), AutoDecision::Apply);
        assert_eq!(auto_decision(Some("gpu|8017|64|28"), "gpu|8017|64|28", true), AutoDecision::Nothing);
        assert_eq!(auto_decision(Some("old gpu|4096|16|4"), "gpu|8017|64|28", true), AutoDecision::Apply);
    }

    /// RC20: the load pacing is on for Very Low and Low only (env `OPENHL_HW_LOAD_PACE` forces).
    #[test]
    fn load_pace_defaults_to_the_low_tiers() {
        if std::env::var_os("OPENHL_HW_LOAD_PACE").is_some() {
            return;
        }
        assert!(load_pace_enabled(Quality::VeryLow) && load_pace_enabled(Quality::Low));
        assert!(!load_pace_enabled(Quality::Medium) && !load_pace_enabled(Quality::High) && !load_pace_enabled(Quality::Ultra));
    }

    /// RC20 defaults: auto tier, knobs, loader priority and governor on unless opted out with `=0`.
    #[test]
    fn rc20_switches_default_on() {
        for (k, f) in [("OPENHL_HW_AUTO", auto_enabled as fn() -> bool), ("OPENHL_HW_KNOBS", knobs_enabled), ("OPENHL_HW_GOVERNOR", governor::enabled), ("OPENHL_HW_ALLOC_PURGE", alloc_purge_enabled)] {
            match std::env::var(k).ok().as_deref() {
                None => assert!(f(), "{k} should default on"),
                Some("0") => assert!(!f(), "{k}=0 should opt out"),
                _ => {}
            }
        }
        // Loader priority stays opt-in (§5.4: a priority inversion on 4 CPUs).
        match std::env::var("OPENHL_HW_LOW_PRIO").ok().as_deref() {
            None | Some("0") => assert!(!threads::low_priority_loaders()),
            Some("1") => assert!(threads::low_priority_loaders()),
            _ => {}
        }
    }
}
