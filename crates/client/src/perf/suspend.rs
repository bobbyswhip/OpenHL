//! System sleep / resume (1.0.6 field report: after a laptop's Modern Standby, 07:34 to 13:16, the
//! log had `hitch: 20560346.0 ms frame` and a `frames: 0 fps, mean 10477.5 ms` line).
//!
//! A frame gap is a *suspend* when it is long ([`MIN_GAP_S`]) and the whole process stood still
//! through it. A heartbeat thread stamps a clock every [`BEAT_MS`]: during a real stall (a driver
//! wait, render-139's 14.5 s broom-mount freeze) it keeps beating, during system sleep or a frozen
//! process it does not. A gap over [`ANY_GAP_S`] counts whatever the heartbeat says (nothing real
//! lasts that long: the server drops a silent client after 60 s). No OS resume signal is used:
//! winit does not pass `WM_POWERBROADCAST` on, and the clocks alone settle it.
//!
//! A suspend frame is left out of every frame statistic and slow-frame judge, and game time skips
//! it (`super::note_suspend` zeroes that frame's virtual delta, so the fixed loop runs no catch-up
//! ticks for it).

use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering::Relaxed},
};
use std::time::Instant;

/// Shortest frame gap that can be a suspend (s).
pub const MIN_GAP_S: f32 = 5.0;
/// A gap this long is a suspend whatever the heartbeat says (s).
pub const ANY_GAP_S: f32 = 120.0;
/// Heartbeat period (ms).
const BEAT_MS: u64 = 250;
/// A heartbeat silence this long means the process was frozen (s).
const FROZEN_S: f32 = 3.0;

/// Last beat (ms since [`epoch`], + 1; 0 = never beat).
static BEAT: AtomicU64 = AtomicU64::new(0);
/// The last freeze the heartbeat saw: when it ended (ms since [`epoch`]) and how long it was (ms).
static FROZE_END: AtomicU64 = AtomicU64::new(0);
static FROZE_MS: AtomicU64 = AtomicU64::new(0);

fn epoch() -> Instant {
    static E: OnceLock<Instant> = OnceLock::new();
    *E.get_or_init(Instant::now)
}

fn now_ms() -> u64 {
    epoch().elapsed().as_millis() as u64
}

/// Starts the heartbeat (once per process).
pub fn start() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        BEAT.store(now_ms() + 1, Relaxed);
        let _ = std::thread::Builder::new().name("suspend-watch".into()).spawn(|| {
            loop {
                let before = now_ms();
                std::thread::sleep(std::time::Duration::from_millis(BEAT_MS));
                let after = now_ms();
                if after - before >= (FROZEN_S * 1000.0) as u64 {
                    FROZE_MS.store(after - before, Relaxed);
                    FROZE_END.store(after, Relaxed);
                }
                BEAT.store(after + 1, Relaxed);
            }
        });
    });
}

/// The longest time (s) the whole process stood still within the last `gap_s` seconds, as far as
/// the heartbeat knows (0 without a heartbeat).
fn frozen_within(gap_s: f32) -> f32 {
    evidence(now_ms(), BEAT.load(Relaxed), FROZE_END.load(Relaxed), FROZE_MS.load(Relaxed), gap_s)
}

/// [`frozen_within`] from the heartbeat's stamps (pure): `beat` = last beat + 1 (0 = none),
/// `froze_end` / `froze_ms` = the last freeze it saw.
fn evidence(now: u64, beat: u64, froze_end: u64, froze_ms: u64, gap_s: f32) -> f32 {
    if beat == 0 {
        return 0.0;
    }
    // Not woken yet after a freeze: its silence so far.
    let silent = now.saturating_sub(beat - 1);
    // Woken already: the freeze it recorded, if it ended within this gap (plus a second of slack).
    let since = now.saturating_sub((gap_s * 1000.0) as u64 + 1000);
    let froze = if froze_end >= since { froze_ms } else { 0 };
    silent.max(froze) as f32 / 1000.0
}

/// The suspend rule (pure): a long gap through most of which the process stood still, or a gap
/// beyond anything real.
pub fn is_suspend(gap_s: f32, frozen_s: f32) -> bool {
    gap_s >= MIN_GAP_S && (gap_s >= ANY_GAP_S || frozen_s >= FROZEN_S.max(gap_s * 0.5))
}

/// A frame (or any span) of `gap_s` seconds that just ended was a suspend. Cheap: short gaps
/// return at once.
pub fn suspended(gap_s: f32) -> bool {
    gap_s >= MIN_GAP_S && is_suspend(gap_s, frozen_within(gap_s))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Field report 1.0.6: a 5.7 h Modern Standby is a suspend; a real 14.5 s stall (render-139,
    /// the heartbeat kept beating) is a hitch; anything past two minutes is a suspend regardless.
    #[test]
    fn sleep_is_told_from_a_stall() {
        assert!(is_suspend(20560.3, 20560.0), "the 1.0.6 sleep");
        assert!(!is_suspend(14.5, 0.25), "a driver stall: the heartbeat kept going");
        assert!(!is_suspend(4.0, 4.0), "under the shortest gap");
        assert!(is_suspend(6.0, 5.8), "a short sleep");
        assert!(!is_suspend(30.0, 3.5), "a 30 s stall with one starved heartbeat");
        assert!(is_suspend(ANY_GAP_S, 0.0), "nothing real lasts two minutes");
        assert!(!suspended(0.016) && !suspended(0.4), "ordinary frames never ask the heartbeat");
    }

    /// The heartbeat's evidence: silent since before the gap (not woken yet), or a recorded
    /// freeze that ended within it; a live heartbeat or a stale freeze is no evidence.
    #[test]
    fn the_heartbeat_tells_a_frozen_process() {
        let now = 3_600_000;
        assert_eq!(evidence(now, now - 9_000 + 1, 0, 0, 9.0), 9.0, "not woken yet");
        assert!(evidence(now, now - 200 + 1, 0, 0, 9.0) < 0.3, "beating: a stall");
        assert_eq!(evidence(now, now - 100 + 1, now - 100, 8_900, 9.0), 8.9, "woken, freeze recorded");
        assert!(evidence(now, now - 100 + 1, now - 60_000, 8_900, 9.0) < 0.3, "an older freeze");
        assert_eq!(evidence(now, 0, now, 9_000, 9.0), 0.0, "no heartbeat");
        assert!(is_suspend(9.0, evidence(now, now - 9_000 + 1, 0, 0, 9.0)));
        assert!(!is_suspend(9.0, evidence(now, now - 200 + 1, 0, 0, 9.0)));
    }
}
