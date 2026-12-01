//! Room reverb (polish ledger "AkRoom reverb"): HL's `AkSpatialAudioVolume` rooms each name an aux
//! bus (`IndoorHogwartsLarge`, `IndoorWoodSmall`, `OutdoorCanyonMedium`, ...). We find the room
//! around the listener (oriented boxes, highest priority then smallest) and feed every positional
//! sound through one send track carrying a parametric reverb tuned from that bus's own data
//! (`hlassets::reverb`: the reverb time measured from HL's impulse response, the bus's level).
//! HL convolves the impulse response; Audiokinetic's pre-processed IR format is not something we
//! decode, so this is an approximation of the same space (pre-delay is not modelled).
//!
//! The sweep (1,497 rooms, 30 buses) runs once on a background thread and is cached in
//! `<rt>/reverb.json` + `ak_rooms.json`. `OPENHL_REVERB=0` disables; `OPENHL_REVERB_DB` offsets the
//! wet level (default +3 dB).

use std::sync::{Mutex, mpsc};

use bevy::prelude::*;
use hlassets::reverb::{BusAcoustics, ReverbData};
use kira::{
    AudioManager, Decibels, Mix, Tween,
    effect::reverb::{ReverbBuilder, ReverbHandle},
    track::{SendTrackBuilder, SendTrackHandle},
};

use super::Sfx;

/// The send track every positional sound routes to, and its reverb's live controls.
pub struct ReverbSend {
    pub send: SendTrackHandle,
    fx: ReverbHandle,
}

pub fn disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var("OPENHL_REVERB").is_ok_and(|v| v == "0"))
}

fn base_db() -> f32 {
    static DB: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *DB.get_or_init(|| std::env::var("OPENHL_REVERB_DB").ok().and_then(|v| v.parse().ok()).unwrap_or(3.0))
}

/// Wet level (dB, before the master offset) for a bus. HL's outdoor buses are convolution reverbs of very faint
/// distant tails (the open-air ones decay from about -35 dB); our Freeverb stand-in cannot reproduce the IR's level,
/// so open air (the global overland room, hills, valleys, mountains, forest, canyons, cliffs) is DRY, which is how
/// HL's open world sounds, and the enclosed outdoor spaces (castle courtyards, bridges, cavern) are cut by 8 dB.
/// Interiors keep their level (the castle echo).
fn wet_for(bus: &str, level_db: f32) -> f32 {
    const OPEN_AIR: [&str; 10] =
        ["OutdoorOverland", "OutdoorRuralAir", "OutdoorHills", "OutdoorMountains", "OutdoorValley", "OutdoorCanyonWide", "OutdoorCanyonMedium", "OutdoorCliffSide", "OutdoorForestMedium", "OutdoorConvolution"];
    if OPEN_AIR.contains(&bus) {
        return -80.0;
    }
    let cut = if bus.starts_with("Outdoor") { -8.0 } else { 0.0 };
    (level_db + base_db() + cut).clamp(-30.0, 12.0)
}

/// rc111: keeps feedback states out of subnormal floats. Fed silence (every voice behind a shut
/// door, a quiet room, the gaps in speech), kira's Freeverb tail and filter states decay into
/// subnormal numbers, which the CPU handles about a hundred times slower: an idle voice-mixer reverb
/// cost most of a core. An offset of 1e-12 (-240 dBFS, far below hearing and below 24-bit output),
/// DC plus a sign flip every sample (so a band-pass state, which DC alone lets decay, keeps moving
/// too), keeps every state a normal float. Voice chat also puts one before each voice's low-pass.
pub struct DenormalGuard {
    flip: bool,
}

pub const DENORMAL_GUARD: DenormalGuard = DenormalGuard { flip: false };

const GUARD_DC: f32 = 1e-12;

impl kira::effect::EffectBuilder for DenormalGuard {
    type Handle = ();

    fn build(self) -> (Box<dyn kira::effect::Effect>, ()) {
        (Box::new(self), ())
    }
}

impl kira::effect::Effect for DenormalGuard {
    fn process(&mut self, input: &mut [kira::Frame], _dt: f64, _info: &kira::info::Info) {
        for f in input {
            self.flip = !self.flip;
            let d = if self.flip { 2.0 * GUARD_DC } else { 0.0 };
            f.left += d;
            f.right += d;
        }
    }
}

/// Creates the (silent until a room is found) reverb send track.
pub fn build_send<B: kira::backend::Backend>(manager: &mut AudioManager<B>) -> Option<ReverbSend> {
    build_send_with(manager, true)
}

/// [`build_send`]; `guard: false` only for the before/after cost test.
pub fn build_send_with<B: kira::backend::Backend>(manager: &mut AudioManager<B>, guard: bool) -> Option<ReverbSend> {
    if disabled() {
        return None;
    }
    let mut builder = SendTrackBuilder::new().volume(Decibels::SILENCE);
    if guard {
        builder.add_effect(DENORMAL_GUARD);
    }
    let fx = builder.add_effect(ReverbBuilder::new().feedback(0.8).damping(0.25).stereo_width(1.0).mix(Mix::WET));
    match manager.add_send_track(builder) {
        Ok(send) => Some(ReverbSend { send, fx }),
        Err(e) => {
            warn!("sfx: no reverb send track ({e})");
            None
        }
    }
}

impl ReverbSend {
    /// Eases the reverb to `room` (its bus name and acoustics, wet level dB) or to silence.
    fn apply(&mut self, room: Option<(&str, &BusAcoustics, f32)>, tween: Tween) {
        match room {
            Some((_, a, wet)) => {
                self.fx.set_feedback(feedback_for(a.rt60_s), tween);
                self.fx.set_damping(if a.rt60_s > 2.0 { 0.35 } else { 0.22 }, tween);
                self.send.set_volume(if wet <= -60.0 { Decibels::SILENCE } else { Decibels(wet) }, tween);
            }
            None => self.send.set_volume(Decibels::SILENCE, tween),
        }
    }

    /// rc109 (voice chat's own mixer): eases to the reverb of the room around Bevy point `p`, as
    /// [`drive`] does for the SFX mix. Returns the bus now playing (`None`: no room / not loaded).
    pub fn follow(&mut self, p: Vec3, current: &mut Option<String>) {
        let Some(l) = ROOMS.get() else { return };
        let ue = super::areastate::to_ue(p, l.origin);
        let room = room_at(&l.data, ue).map(|(name, a)| (name, a, wet_for(name, a.level_db) + room_send_db(&l.data, ue)));
        let bus = room.map(|r| r.0.to_owned());
        if bus == *current {
            return;
        }
        self.apply(room, Tween { duration: std::time::Duration::from_millis(1200), ..Default::default() });
        *current = bus;
    }
}

/// `feedback` of kira's Freeverb for a reverb time: its combs average ~31 ms, and each loop
/// multiplies the tail by `feedback`, so `feedback^(rt60 / 0.031) = 10^-3`.
pub fn feedback_for(rt60_s: f32) -> f64 {
    10f64.powf(-3.0 * 0.031 / rt60_s.clamp(0.2, 4.5) as f64).min(0.96)
}

struct Loaded {
    data: ReverbData,
    origin: [f64; 3],
    /// rc111: the runtime folder (separate worlds' `worlds/<key>/index.json`).
    rt: std::path::PathBuf,
}

#[derive(Default)]
pub struct State {
    started: bool,
    rx: Option<Mutex<mpsc::Receiver<anyhow::Result<Loaded>>>>,
    next_check: f32,
    current: Option<String>,
}

fn spawn_loader(state: &mut State) {
    state.started = true;
    let (tx, rx) = mpsc::channel();
    state.rx = Some(Mutex::new(rx));
    std::thread::spawn(move || {
        let run = || -> anyhow::Result<Loaded> {
            let install = hlassets::locate::find_install()?;
            let rt = hlassets::export::world::rt_dir(&hlassets::locate::cache_dir(&install.build_id)?)?;
            let cache = rt.join("reverb.json");
            let data = match hlassets::reverb::load_cached(&cache) {
                Some(d) => d,
                None => {
                    let p = hlassets::provider::Provider::for_install(&install)?;
                    let sfx = hlassets::sfx::SfxCache::open(&install)?;
                    hlassets::reverb::load_or_scan(&p, &sfx, &cache)?.0
                }
            };
            let origin = std::fs::read(rt.join("world").join("world.json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .and_then(|v| v.get("origin_ue_cm").and_then(|o| o.as_array()).map(|a| a.iter().map(|x| x.as_f64().unwrap_or(0.0)).collect::<Vec<_>>()))
                .and_then(|v| <[f64; 3]>::try_from(v).ok())
                .unwrap_or([354430.0, -443246.0, -83000.0]);
            Ok(Loaded { data, origin, rt })
        };
        let _ = tx.send(run());
    });
}

/// A room with a half extent past this (cm, 2 km) and a priority above 0 is a mis-scaled volume of a streamed level.
const MAX_ROOM_HALF_CM: f64 = 200_000.0;

/// The bus of the room around UE point `p` (cm): highest priority, then the smallest box.
pub fn room_at<'a>(data: &'a ReverbData, p: [f64; 3]) -> Option<(&'a str, &'a BusAcoustics)> {
    best_room(data, p).map(|(_, r, a)| (r.bus.as_str(), a))
}

/// HL's acoustic rooms, once the background load has them (shared with the emitters' room test).
static ROOMS: std::sync::OnceLock<Loaded> = std::sync::OnceLock::new();

/// The HL `AkSpatialAudioVolume` room around UE point `p` (cm), as [`room_at`] picks it: its index
/// and aux bus. `None`: not loaded yet, or no room here.
pub fn room_index_at(p: [f64; 3]) -> Option<(usize, &'static str)> {
    ROOMS.get().and_then(|l| best_room(&l.data, p)).map(|(i, r, _)| (i, r.bus.as_str()))
}

/// Whether [`room_index_at`] can answer yet.
pub fn rooms_loaded() -> bool {
    ROOMS.get().is_some()
}

/// rc109: the loaded sweep (rooms, portals, HL's obstruction / occlusion curves) and the Overland
/// origin it is placed against, for [`super::acoustics`].
pub fn shared() -> Option<(&'static ReverbData, [f64; 3])> {
    ROOMS.get().map(|l| (&l.data, l.origin))
}

/// rc111: the loaded sweep and the runtime folder it came from (separate worlds' map lists).
pub fn shared_rt() -> Option<(&'static ReverbData, &'static std::path::Path)> {
    ROOMS.get().map(|l| (&l.data, l.rt.as_path()))
}

/// `LateReverb.SendLevel` (dB) of the reverb room around `p`.
fn room_send_db(data: &ReverbData, p: [f64; 3]) -> f32 {
    best_room(data, p).map_or(0.0, |(_, r, _)| 20.0 * r.send.clamp(0.01, 1.0).log10())
}

fn best_room(data: &ReverbData, p: [f64; 3]) -> Option<(usize, &hlassets::export::ak_rooms::Room, &BusAcoustics)> {
    let mut best: Option<(usize, &hlassets::export::ak_rooms::Room, &BusAcoustics)> = None;
    for (i, r) in data.rooms.iter().enumerate() {
        let d = [p[0] - r.ue[0], p[1] - r.ue[1], p[2] - r.ue[2]];
        let reach = r.half_cm[0].max(r.half_cm[1]).max(r.half_cm[2]) * 1.8;
        // HL streams interior levels in and out, so a mis-scaled giant volume in some `SUB_*_Int` level (e.g. six
        // 20-40 km "Small" rooms of SUB_HufflepuffBasement_Int at priority 7) never competes in the game; our
        // sweep sees every level at once and they would swallow the Great Hall. Only the global priority-0 outdoor
        // room may be that big.
        if r.priority > 0.0 && r.half_cm[0].max(r.half_cm[1]).max(r.half_cm[2]) > MAX_ROOM_HALF_CM {
            continue;
        }
        if d[0].abs() > reach || d[1].abs() > reach || d[2].abs() > reach || !r.contains(p) {
            continue;
        }
        let Some(a) = data.buses.get(&r.bus) else { continue };
        let better = best.is_none_or(|(_, b, _)| r.priority > b.priority || (r.priority == b.priority && r.volume() < b.volume()));
        if better {
            best = Some((i, r, a));
        }
    }
    best
}

/// Picks the listener's room (4 Hz) and eases the reverb to its bus. The rooms still load with the
/// reverb off (`OPENHL_REVERB=0`) for [`super::acoustics`].
pub fn drive(sfx: Option<Res<Sfx>>, time: Res<Time>, mut st: Local<State>) {
    if disabled() && !super::acoustics::enabled() {
        return;
    }
    // rc110: the rooms load with no SFX backend too (a headless bot's `acoustics::drive`).
    if !st.started {
        spawn_loader(&mut st);
        return;
    }
    if let Some(rx) = &st.rx {
        let got = rx.lock().unwrap().try_recv();
        match got {
            Ok(Ok(l)) => {
                info!("sfx: room reverb: {} rooms, {} buses", l.data.rooms.len(), l.data.buses.len());
                // One load per process (the render tool and the game each run one `drive`).
                let _ = ROOMS.set(l);
                st.rx = None;
            }
            Ok(Err(e)) => {
                warn!("sfx: room reverb off ({e:#})");
                st.rx = None;
            }
            Err(mpsc::TryRecvError::Disconnected) => st.rx = None,
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }
    let Some(sfx) = sfx else { return };
    let now = time.elapsed_secs();
    if disabled() || now < st.next_check {
        return;
    }
    st.next_check = now + 0.25;
    let Some(l) = ROOMS.get() else { return };
    let mut backend = sfx.backend.lock().unwrap();
    let Some(b) = backend.as_mut() else { return };
    let Some(rv) = b.reverb.as_mut() else { return };
    let p = b.listener_pos;
    // Bevy -> UE centimetres (the inverse of the emitter placement).
    let ue = [p.x as f64 * 100.0 + l.origin[0], p.z as f64 * 100.0 + l.origin[1], p.y as f64 * 100.0 + l.origin[2]];
    let room = room_at(&l.data, ue);
    let bus = room.map(|(b, _)| b.to_owned());
    if bus == st.current {
        return;
    }
    let tween = Tween { duration: std::time::Duration::from_millis(1200), ..Default::default() };
    match room {
        Some((name, a)) => {
            // rc109: HL's `LateReverb.SendLevel` of the room (0.3-1.0) scales what is sent to it.
            let wet = wet_for(name, a.level_db) + room_send_db(&l.data, ue);
            info!("sfx: room reverb -> {name} (rt60 {:.2} s, level {:+.0} dB, wet {wet:+.0} dB)", a.rt60_s, a.level_db);
            rv.apply(Some((name, a, wet)), tween);
        }
        None => {
            if st.current.is_some() {
                info!("sfx: room reverb -> none");
            }
            rv.apply(None, Tween { duration: std::time::Duration::from_millis(1500), ..Default::default() });
        }
    }
    st.current = bus;
}

#[cfg(test)]
mod tests {
    use super::*;
    use hlassets::export::ak_rooms::Room;

    #[test]
    fn feedback_grows_with_reverb_time_and_stays_stable() {
        assert!(feedback_for(0.5) < feedback_for(2.5));
        assert!(feedback_for(30.0) <= 0.96);
        assert!((feedback_for(2.5) - 0.918).abs() < 0.01);
    }

    #[test]
    fn smaller_room_of_equal_priority_wins() {
        let mk = |bus: &str, half: f64| Room { bus: bus.into(), level: "L".into(), ue: [0.0; 3], rot: [0.0, 0.0, 0.0, 1.0], half_cm: [half, half, half], priority: 1.0, room: true, room_priority: 1.0, wall_occlusion: 1.0, send: 1.0, reverb: true };
        let mut d = ReverbData::default();
        d.rooms = vec![mk("Big", 2000.0), mk("Small", 500.0)];
        for b in ["Big", "Small"] {
            d.buses.insert(b.into(), BusAcoustics { level_db: 0.0, predelay_ms: 0.0, rt60_s: 1.0 });
        }
        assert_eq!(room_at(&d, [0.0, 0.0, 0.0]).map(|r| r.0), Some("Small"));
        assert_eq!(room_at(&d, [1500.0, 0.0, 0.0]).map(|r| r.0), Some("Big"));
        assert!(room_at(&d, [9000.0, 0.0, 0.0]).is_none());
    }

    #[test]
    fn open_air_is_dry_and_castle_keeps_its_echo() {
        assert!(wet_for("OutdoorOverland", 0.0) <= -60.0);
        assert!(wet_for("OutdoorHills", 0.0) <= -60.0);
        assert!(wet_for("OutdoorCourtyardWide", 0.0) < wet_for("IndoorHogwartsMedium", 0.0));
        assert!(wet_for("IndoorHogwartsLarge", -10.0) > -30.1 && wet_for("IndoorHogwartsLarge", -10.0) < wet_for("IndoorHogwartsMedium", 3.0));
        assert!(wet_for("IndoorDungeonStone", 0.0) > 0.0);
    }

    #[test]
    fn giant_mis_scaled_rooms_do_not_win() {
        let mk = |bus: &str, half: f64, pri: f32| Room { bus: bus.into(), level: "L".into(), ue: [0.0; 3], rot: [0.0, 0.0, 0.0, 1.0], half_cm: [half, half, half], priority: pri, room: true, room_priority: pri, wall_occlusion: 1.0, send: 1.0, reverb: true };
        let mut d = ReverbData::default();
        d.rooms = vec![mk("Outdoor", 7_800_000.0, 0.0), mk("Hall", 2000.0, 6.0), mk("Giant", 4_000_000.0, 7.0)];
        for b in ["Outdoor", "Hall", "Giant"] {
            d.buses.insert(b.into(), BusAcoustics { level_db: 0.0, predelay_ms: 0.0, rt60_s: 1.0 });
        }
        assert_eq!(room_at(&d, [0.0, 0.0, 0.0]).map(|r| r.0), Some("Hall"));
        assert_eq!(room_at(&d, [50_000.0, 0.0, 0.0]).map(|r| r.0), Some("Outdoor"));
    }
}
