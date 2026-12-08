//! Runtime safety net (docs/design/hardware-scaling.md §4): watches frame time, graphics memory
//! and free system memory once the game is playable, and steps the quality tier down one level
//! when the machine stays overloaded. It sits in front of the machine-safety watchdog
//! (`crate::safety`: free RAM under its floor = shed, then exit) and never changes it.
//!
//! Triggers (each must hold for [`HOLD_S`] seconds; a step is followed by a [`COOLDOWN_S`] pause):
//! - frame-time p50 over the last 10 s above 33.4 ms (or 1.5× the frame cap / refresh period
//!   when that is longer: a player's 30 fps cap is not an overload);
//! - a crawl: the median over the last 10 s above 66.7 ms (under 15 fps) for twice the hold,
//!   streaming or not ([`crawl_allowed`]);
//! - graphics memory: the VRAM guard has the texture pool at HL's 1000 MiB floor and the process
//!   still uses ≥ 92 % of the card;
//! - system memory: readings that still ask for the memory budget's Tight stage
//!   (`hw::memory::asked_stage`) [`RAM_HOLD_S`] s on, i.e. after that stage's own levers (the
//!   working set handed back, far tiers released) have acted; judged during loads too. The
//!   pause after such a step is [`PRESSURE_COOLDOWN_S`] while readings ask for Critical, so the
//!   watchdog's exit is the last resort after the sheds and the steps.
//!
//! Frame-time samples count only once the game is playable, uncovered and visible for
//! [`SETTLE_S`], and never while streaming in bulk / exporting (`Tiers::busy()`) or minimised
//! ([`sampling_allowed`]); plus 10 s after any tier change. Never steps up by itself; the player's choice in
//! Settings resets it. The first step shows a notice for 10 s; later steps are logged only.
//! `OPENHL_HW_GOVERNOR=0` disables it; `OPENHL_HW_GOVERNOR_P50_MS`, `OPENHL_HW_GOVERNOR_HOLD_S`
//! (tests).

use std::collections::VecDeque;

use bevy::{prelude::*, window::PrimaryMonitor};

use super::{HardwareScaling, TierSource, set_tier};
use crate::render::{Quality, RenderSettings};

/// Sustained-overload hold (s) and the pause after a step.
pub const HOLD_S: f32 = 10.0;
pub const COOLDOWN_S: f32 = 60.0;
pub const RAM_HOLD_S: f32 = 5.0;
const P50_LIMIT_MS: f32 = 33.4;
const VRAM_FRACTION: f32 = 0.92;
/// Texture pool at or under this = the guard has nothing left to give (HL's floor).
const POOL_FLOOR_MIB: f32 = 1000.0 + 1.0;
const NOTICE_S: f32 = 10.0;

#[derive(Resource)]
pub struct Governor {
    /// (time, frame ms) over the last 10 s.
    window: VecDeque<(f32, f32)>,
    next_eval: f32,
    slow_since: Option<f32>,
    /// Frame times while streaming too ([`crawl_allowed`]), and since when their median has been
    /// over [`CRAWL_MS`].
    crawl: VecDeque<(f32, f32)>,
    crawl_since: Option<f32>,
    vram_since: Option<f32>,
    ram_since: Option<f32>,
    /// Last tier change (ours or anyone's) and our last step.
    last_change: f32,
    last_step: f32,
    last_quality: Option<Quality>,
    pub steps: u32,
    notified: bool,
    sys: sysinfo::System,
    next_ram: f32,
    pub ram_free_mib: f32,
    min_free_mib: f32,
    p50_limit_ms: f32,
    hold_s: f32,
    /// The window is on screen (false while minimised / occluded; start-minimised runs begin false).
    visible: bool,
    /// Since when the game has been playable, uncovered and visible (the settle clock).
    quiet_since: Option<f32>,
    occluded: bevy::ecs::message::MessageCursor<bevy::window::WindowOccluded>,
}

impl Default for Governor {
    fn default() -> Self {
        let env = |k: &str, d: f32| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
        Governor {
            window: VecDeque::with_capacity(1024),
            next_eval: 0.0,
            slow_since: None,
            crawl: VecDeque::with_capacity(256),
            crawl_since: None,
            vram_since: None,
            ram_since: None,
            last_change: 0.0,
            last_step: -COOLDOWN_S,
            last_quality: None,
            steps: 0,
            notified: false,
            sys: sysinfo::System::new(),
            next_ram: 0.0,
            ram_free_mib: f32::INFINITY,
            // The watchdog's own line for this machine (same rule, same env).
            min_free_mib: {
                let mut sys = sysinfo::System::new();
                crate::safety::mem_floor_mb(crate::safety::system_mem(&mut sys).total_mb) as f32
            },
            p50_limit_ms: env("OPENHL_HW_GOVERNOR_P50_MS", P50_LIMIT_MS),
            hold_s: env("OPENHL_HW_GOVERNOR_HOLD_S", HOLD_S),
            visible: !crate::shot::start_minimised(),
            quiet_since: None,
            occluded: Default::default(),
        }
    }
}

/// Settle time (s) after loading ends / the window becomes visible before frame times count.
pub const SETTLE_S: f32 = 30.0;

/// Whether a frame-time sample counts (minimising fixer, RC20: a cold start-minimised load stepped
/// High → Medium 2.5 min in while the world was still exporting): the game must be playable, with
/// no travel curtain, not streaming in bulk (the initial set in and `Tiers::busy()` false — that
/// also covers a cold export, which runs inside the tiers' phases), the window visible, and all of
/// that settled for [`SETTLE_S`].
pub fn sampling_allowed(playable: bool, covered: bool, streaming: bool, visible: bool, quiet_for_s: f32) -> bool {
    playable && !covered && !streaming && visible && quiet_for_s >= SETTLE_S
}

/// A median frame this long (ms; under 15 fps) is an overload whatever is streaming.
pub const CRAWL_MS: f32 = 66.7;

/// Whether a frame counts toward the crawl rule: as [`sampling_allowed`], but streaming does not
/// excuse it once the first set is in. A slow machine streams the whole time it moves, so the
/// ordinary rule never sampled there (1.0.11 laptop on battery: five minutes at 4-31 fps and no
/// step down). The rule asks for a median over [`CRAWL_MS`] for twice the usual hold.
pub fn crawl_allowed(playable: bool, covered: bool, first_set_in: bool, visible: bool, quiet_for_s: f32) -> bool {
    playable && !covered && first_set_in && visible && quiet_for_s >= SETTLE_S
}

/// Since when the crawl rule has held, given the window's median (None: too few frames).
pub fn crawl_since_next(prev: Option<f32>, median_ms: Option<f32>, limit_ms: f32, now: f32) -> Option<f32> {
    match median_ms {
        Some(m) if m > limit_ms.max(CRAWL_MS) => prev.or(Some(now)),
        _ => None,
    }
}

/// RC20 default on; `OPENHL_HW_GOVERNOR=0` opts out.
pub fn enabled() -> bool {
    std::env::var("OPENHL_HW_GOVERNOR").map_or(true, |v| v != "0")
}

/// p50 of a window of frame times (ms); None under 60 frames.
pub fn p50(times: &[f32]) -> Option<f32> {
    if times.len() < 60 {
        return None;
    }
    let mut v = times.to_vec();
    v.sort_by(f32::total_cmp);
    Some(v[v.len() / 2])
}

/// The frame-time limit (ms) given a frame cap (fps, 0 = none) and the display's refresh (Hz).
pub fn frame_limit_ms(base: f32, cap_fps: u32, vsync: bool, refresh_hz: Option<f32>) -> f32 {
    let mut limit = base;
    if cap_fps > 0 {
        limit = limit.max(1500.0 / cap_fps as f32);
    }
    if vsync && let Some(hz) = refresh_hz.filter(|h| *h > 1.0) {
        limit = limit.max(1500.0 / hz);
    }
    limit
}

/// Graphics-memory overload: the VRAM guard's pool lever is spent (pool at HL's floor, or held
/// because its cuts stopped freeing memory, `VramState::pool_cut_stalled`) and the card is nearly
/// full. The driver's own numbers (this process's heap usage against the budget the OS gives it,
/// other processes included) decide when the backend reports them; our allocator count against
/// the card's total is the fallback. render-128 COLDD quit on "Out of Memory" at driver 6728 of
/// 6714 MiB while our count stood at 5987 of the card's 8017 (75 %): the card-total rule alone
/// could never fire before the OS's limit.
pub fn vram_overload(pool_mib: f32, pool_stalled: bool, driver: Option<(f32, f32)>, own: Option<(f32, f32)>) -> bool {
    let spent = pool_mib <= POOL_FLOOR_MIB || pool_stalled;
    let frac = match driver {
        Some((used, budget)) if budget > 0.0 => Some(used / budget),
        _ => own.filter(|(_, total)| *total > 0.0).map(|(used, total)| used / total),
    };
    spent && frac.is_some_and(|f| f >= VRAM_FRACTION)
}

/// The pause after a step (s): [`COOLDOWN_S`], or [`PRESSURE_COOLDOWN_S`] while the watchdog
/// counts low-memory seconds (the next step must come before its exit). Never steps up, so a
/// step cannot oscillate.
pub const PRESSURE_COOLDOWN_S: f32 = 15.0;

pub fn step_cooldown_s(pressure: bool) -> f32 {
    if pressure { PRESSURE_COOLDOWN_S } else { COOLDOWN_S }
}

/// Since when system memory has been low.
pub fn ram_since_next(prev: Option<f32>, low: bool, now: f32) -> Option<f32> {
    match (low, prev) {
        (false, _) => None,
        (true, None) => Some(now),
        (true, p) => p,
    }
}

/// Pure decision: which trigger fires, given the sustained-since stamps.
pub fn due(now: f32, hold: f32, slow_since: Option<f32>, vram_since: Option<f32>, ram_since: Option<f32>) -> Option<&'static str> {
    if slow_since.is_some_and(|s| now - s >= hold) {
        Some("frame time")
    } else if vram_since.is_some_and(|s| now - s >= hold) {
        Some("graphics memory")
    } else if ram_since.is_some_and(|s| now - s >= RAM_HOLD_S) {
        Some("system memory")
    } else {
        None
    }
}

#[derive(Component)]
pub struct GovernorNotice(f32);

type GovernorParams<'w> = (
    Option<Res<'w, crate::camera::Playable>>,
    Option<Res<'w, crate::world::stream::StreamOverride>>,
    Option<Res<'w, crate::render::vram::VramState>>,
    Option<Res<'w, crate::texstream::TexStreamSettings>>,
    Option<Res<'w, crate::hlui::settings::FrameCap>>,
);

type StreamingParams<'w> = (Option<Res<'w, crate::world::stream::WorldStream>>, Option<Res<'w, crate::world::tier::Tiers>>, Option<Res<'w, Messages<bevy::window::WindowOccluded>>>);

pub fn govern(
    time: Res<Time<Real>>,
    mut g: ResMut<Governor>,
    render: Option<ResMut<RenderSettings>>,
    mut hw: ResMut<HardwareScaling>,
    (playable, over, vram, tex, cap): GovernorParams,
    (stream, tiers, occluded): StreamingParams,
    monitors: Query<&bevy::window::Monitor, With<PrimaryMonitor>>,
    windows: Query<&Window, With<bevy::window::PrimaryWindow>>,
    messages: Option<ResMut<Messages<crate::launcher::InGameSettings>>>,
    mut commands: Commands,
) {
    let Some(mut render) = render else { return };
    let now = time.elapsed_secs();
    let dt = time.delta_secs() * 1000.0;
    // Any tier change (the player's, ours, F6) restarts the settle clock.
    if g.last_quality != Some(render.quality) {
        g.last_quality = Some(render.quality);
        g.last_change = now;
        g.slow_since = None;
        g.vram_since = None;
        g.window.clear();
        g.crawl.clear();
        g.crawl_since = None;
    }
    // Window visibility: minimised / occluded windows render capped frames (or none).
    if let Some(m) = occluded.as_deref() {
        let g = &mut *g;
        for e in g.occluded.read(m) {
            g.visible = !e.occluded;
        }
    }
    let playable = playable.is_some_and(|p| p.0);
    let covered = over.as_ref().is_some_and(|o| o.covered);
    let streaming = stream.as_deref().is_none_or(|s| !s.initial_ready) || tiers.as_deref().is_some_and(|t| t.busy());
    let quiet = playable && !covered && g.visible;
    g.quiet_since = if quiet { g.quiet_since.or(Some(now)) } else { None };
    let active = sampling_allowed(playable, covered, streaming, g.visible, g.quiet_since.map_or(0.0, |s| now - s));
    let first_set_in = stream.as_deref().is_none_or(|s| s.initial_ready);
    if crawl_allowed(playable, covered, first_set_in, g.visible, g.quiet_since.map_or(0.0, |s| now - s)) && !crate::perf::suspended(time.delta_secs()) {
        g.crawl.push_back((now, dt));
        while g.crawl.front().is_some_and(|(t, _)| now - *t > HOLD_S) {
            g.crawl.pop_front();
        }
    } else {
        g.crawl.clear();
        g.crawl_since = None;
    }
    // System sleep is not a slow frame.
    if active && !crate::perf::suspended(time.delta_secs()) {
        g.window.push_back((now, dt));
        while g.window.front().is_some_and(|(t, _)| now - *t > HOLD_S) {
            g.window.pop_front();
        }
    } else {
        if !quiet {
            // Loading, a curtain or a hidden window: forget the window; a streaming burst only
            // skips its own frames (the 10 s window ages them out).
            g.window.clear();
        }
        g.slow_since = None;
        g.vram_since = None;
    }
    if now < g.next_eval {
        return;
    }
    g.next_eval = now + 1.0;

    // System memory: judged whenever the game is playable, streaming and unsettled included (a
    // load is where it peaks). Free RAM every 2 s (one GlobalMemoryStatusEx call), every second
    // while memory is short.
    let asked = super::memory::asked_stage();
    let pressure = asked == super::memory::Stage::Critical;
    if now >= g.next_ram || pressure {
        g.next_ram = now + 2.0;
        let g = &mut *g;
        g.ram_free_mib = crate::safety::system_mem(&mut g.sys).avail_mb as f32;
    }
    let ram_low = playable && asked >= super::memory::Stage::Tight;
    g.ram_since = ram_since_next(g.ram_since, ram_low, now);
    if render.quality == Quality::VeryLow || now - g.last_step < step_cooldown_s(pressure) {
        return;
    }

    // Frame time.
    let vsync = windows.iter().next().is_none_or(|w| !matches!(w.present_mode, bevy::window::PresentMode::Immediate | bevy::window::PresentMode::Mailbox));
    let refresh = monitors.iter().next().and_then(|m| m.refresh_rate_millihertz).map(|mhz| mhz as f32 / 1000.0);
    let limit = frame_limit_ms(g.p50_limit_ms, cap.map_or(0, |c| c.0), vsync, refresh);
    let times: Vec<f32> = g.window.iter().map(|(_, d)| *d).collect();
    if active && now - g.last_change >= 10.0 {
        let slow = p50(&times).is_some_and(|p| p > limit);
        g.slow_since = match (slow, g.slow_since) {
            (true, None) => Some(now),
            (true, s) => s,
            (false, _) => None,
        };
        // Graphics memory: the guard is out of room (pool at the floor, or its cuts stopped freeing
        // memory) and the card is nearly full by the driver's count (see `vram_overload`).
        let vram_full = match (vram.as_deref(), tex.as_deref()) {
            (Some(v), Some(t)) => vram_overload(t.pool_mib, v.pool_cut_stalled, v.driver_used_mib.zip(v.driver_budget_mib), v.used_mib.zip(v.total_mib)),
            _ => false,
        };
        g.vram_since = match (vram_full, g.vram_since) {
            (true, None) => Some(now),
            (true, s) => s,
            (false, _) => None,
        };
    }

    // Under 15 fps the window holds fewer than `p50`'s 60 frames in 10 s: 20 are enough here.
    let crawl_times: Vec<f32> = g.crawl.iter().map(|(_, d)| *d).collect();
    let crawl_p50 = (crawl_times.len() >= 20).then(|| {
        let mut v = crawl_times.clone();
        v.sort_by(f32::total_cmp);
        v[v.len() / 2]
    });
    g.crawl_since = if now - g.last_change >= 10.0 { crawl_since_next(g.crawl_since, crawl_p50, limit, now) } else { None };
    let crawling = g.crawl_since.is_some_and(|s| now - s >= 2.0 * g.hold_s);
    let Some(why) = due(now, g.hold_s, g.slow_since, g.vram_since, g.ram_since).or(crawling.then_some("frame time")) else { return };
    let from = render.quality;
    let to = from.lower();
    let detail = match why {
        "frame time" if crawling && g.slow_since.is_none() => format!("p50 {:.1} ms over the last {:.0} s, streaming included (limit {:.1})", crawl_p50.unwrap_or(0.0), HOLD_S, limit.max(CRAWL_MS)),
        "frame time" => format!("p50 {:.1} ms over the last {:.0} s (limit {limit:.1})", p50(&times).unwrap_or(0.0), HOLD_S),
        "graphics memory" => format!(
            "{:.0} of {:.0} MiB in use (driver {}) with the texture pool {}",
            vram.as_deref().and_then(|v| v.used_mib).unwrap_or(0.0),
            vram.as_deref().and_then(|v| v.total_mib).unwrap_or(0.0),
            vram.as_deref().and_then(|v| v.driver_used_mib.zip(v.driver_budget_mib)).map_or("n/a".to_string(), |(u, b)| format!("{u:.0}/{b:.0}")),
            if vram.as_deref().is_some_and(|v| v.pool_cut_stalled) { "held (cuts freed nothing)" } else { "at its floor" }
        ),
        _ => format!("{:.0} MB free, the watchdog closes the game under {:.0} MB", g.ram_free_mib, g.min_free_mib),
    };
    warn!("hw governor: {why} overload ({detail}): quality {} -> {}", super::tiers::tier_label(from), super::tiers::tier_label(to));
    set_tier(to, TierSource::Governor, &mut render, &mut hw, messages);
    g.steps += 1;
    g.last_step = now;
    g.last_change = now;
    g.slow_since = None;
    g.vram_since = None;
    g.ram_since = None;
    g.window.clear();
    g.crawl.clear();
    g.crawl_since = None;
    hw.governor_steps = g.steps;
    if !g.notified {
        g.notified = true;
        let what = match why {
            "frame time" => "the frame rate stayed low",
            "graphics memory" => "the graphics card ran out of memory",
            _ => "the PC was running out of free memory",
        };
        commands.spawn((
            GovernorNotice(now + NOTICE_S),
            Node { position_type: PositionType::Absolute, top: px(72), left: px(0), right: px(0), justify_content: JustifyContent::Center, ..default() },
            GlobalZIndex(i32::MAX - 1),
            children![(
                Node { padding: UiRect::axes(px(18), px(10)), ..default() },
                BackgroundColor(Color::srgba(0.05, 0.05, 0.08, 0.86)),
                children![(
                    Text::new(format!("Graphics quality lowered to {} because {what}. You can change it in Settings.", super::tiers::tier_label(to))),
                    TextFont { font_size: 16.0.into(), ..default() },
                    TextColor(Color::WHITE)
                )]
            )],
        ));
    }
}

pub fn expire_notice(time: Res<Time<Real>>, mut commands: Commands, q: Query<(Entity, &GovernorNotice)>) {
    for (e, n) in &q {
        if time.elapsed_secs() >= n.0 {
            commands.entity(e).despawn();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p50_needs_a_window_and_takes_the_median() {
        assert_eq!(p50(&[40.0; 10]), None);
        let mut v = vec![10.0; 100];
        v.extend([100.0; 50]);
        assert_eq!(p50(&v), Some(10.0));
        v.extend([100.0; 60]);
        assert_eq!(p50(&v), Some(100.0));
    }

    #[test]
    fn frame_caps_and_refresh_raise_the_limit() {
        assert_eq!(frame_limit_ms(33.4, 0, false, None), 33.4);
        assert_eq!(frame_limit_ms(33.4, 30, false, None), 50.0);
        assert_eq!(frame_limit_ms(33.4, 0, true, Some(144.0)), 33.4);
        assert!((frame_limit_ms(33.4, 0, true, Some(30.0)) - 50.0).abs() < 1e-3);
        // Vsync off: the display does not matter.
        assert_eq!(frame_limit_ms(33.4, 0, false, Some(30.0)), 33.4);
    }

    /// render-128 COLDD: the driver's budget, not the card's total, is the limit the OS enforces.
    #[test]
    fn vram_overload_measures_against_the_driver_budget() {
        // COLDD at 17:30:24: pool at the floor, our count 5635 of 8017 (70 %), driver 6330 of 6652 (95 %).
        assert!(vram_overload(1000.0, false, Some((6330.0, 6652.0)), Some((5635.0, 8017.0))));
        // The same by our count alone (no driver report) is no overload.
        assert!(!vram_overload(1000.0, false, None, Some((5635.0, 8017.0))));
        assert!(vram_overload(1000.0, false, None, Some((7400.0, 8017.0))));
        // The pool lever still has room: the guard goes first...
        assert!(!vram_overload(1520.0, false, Some((6330.0, 6652.0)), None));
        // ...unless the guard holds it because its cuts freed nothing.
        assert!(vram_overload(1520.0, true, Some((6330.0, 6652.0)), None));
        // Plenty of room by the driver's count: nothing to do.
        assert!(!vram_overload(1000.0, true, Some((5000.0, 6652.0)), None));
        assert!(!vram_overload(1000.0, true, None, None));
    }

    /// Minimising fixer (RC20): no frame-time samples while loading, exporting / streaming in
    /// bulk, or minimised, and only after a settle period once all of that has ended.
    #[test]
    fn samples_count_only_when_playable_visible_quiet_and_settled() {
        assert!(sampling_allowed(true, false, false, true, SETTLE_S));
        assert!(!sampling_allowed(false, false, false, true, 100.0), "loading screen");
        assert!(!sampling_allowed(true, true, false, true, 100.0), "travel curtain");
        assert!(!sampling_allowed(true, false, true, true, 100.0), "streaming / exporting in bulk");
        assert!(!sampling_allowed(true, false, false, false, 100.0), "window minimised");
        assert!(!sampling_allowed(true, false, false, true, SETTLE_S - 1.0), "not settled yet");
    }

    /// Memory steps: readings short for 5 s; one step per cooldown (15 s while they ask for the
    /// critical stage, else 60 s); recovery clears the stamp.
    #[test]
    fn a_crawl_counts_while_streaming() {
        // Streaming does not excuse it; loading, a curtain or an unsettled window do.
        assert!(crawl_allowed(true, false, true, true, SETTLE_S));
        assert!(!crawl_allowed(true, false, false, true, SETTLE_S));
        assert!(!crawl_allowed(true, true, true, true, SETTLE_S));
        assert!(!crawl_allowed(true, false, true, true, SETTLE_S - 1.0));
        // Over 66.7 ms (or a longer limit of the player's own), from the first such second on.
        assert_eq!(crawl_since_next(None, Some(227.0), 33.4, 100.0), Some(100.0));
        assert_eq!(crawl_since_next(Some(100.0), Some(140.0), 33.4, 110.0), Some(100.0));
        assert_eq!(crawl_since_next(Some(100.0), Some(50.0), 33.4, 111.0), None);
        assert_eq!(crawl_since_next(Some(100.0), None, 33.4, 111.0), None);
        assert_eq!(crawl_since_next(None, Some(90.0), 100.0, 5.0), None, "a 15 fps cap is the player's choice");
    }

    #[test]
    fn memory_step_down_rule() {
        let mut s = None;
        for t in [100.0, 102.0, 104.0] {
            s = ram_since_next(s, true, t);
        }
        assert_eq!(s, Some(100.0));
        assert_eq!(due(104.0, 10.0, None, None, s), None);
        assert_eq!(due(105.0, 10.0, None, None, s), Some("system memory"));
        assert_eq!(ram_since_next(s, false, 106.0), None);
        assert_eq!((step_cooldown_s(true), step_cooldown_s(false)), (PRESSURE_COOLDOWN_S, COOLDOWN_S));
        // The 1.0.2 reporter's laptop (15.3 GB): 3030 MB available during a load sheds nothing.
        let b = super::super::memory::budget_for(15.3 * 1024.0, 6200.0, 150.0, crate::safety::mem_floor_for(15.3 * 1024.0));
        assert_eq!(b.stage_for(3030.0, None), super::super::memory::Stage::Normal);
    }

    #[test]
    fn a_trigger_must_hold_for_the_whole_window() {
        assert_eq!(due(20.0, 10.0, Some(15.0), None, None), None);
        assert_eq!(due(25.0, 10.0, Some(15.0), None, None), Some("frame time"));
        assert_eq!(due(25.0, 10.0, None, Some(15.0), None), Some("graphics memory"));
        assert_eq!(due(21.0, 10.0, None, None, Some(15.0)), Some("system memory"));
        assert_eq!(due(19.0, 10.0, None, None, Some(15.0)), None);
    }
}
