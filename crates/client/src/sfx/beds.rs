//! HL's 2D ambience beds the way Wwise plays them (rc84 audio). A bed event (`Amb_2D_Rain`,
//! `Amb_2D_Hogwarts_Lerp_Location_Loop_Start`, `Amb2D_Overland_Global_Play`) is a tree: switch
//! containers pick a package by state (`TimeOfDay`, the castle room), and a package holds several
//! looping layers that all play at once, each with its own level and RTPC curves. HL crossfades
//! those layers by game parameters: the castle's room tones fade in only at `Indoor` = 100 and its
//! open-air layer fades out; the rain bed follows `RainIntensity`.
//!
//! [`crate::sfx::set_loop`] plays the first media of an event only, with no RTPCs, so a bed
//! collapsed to one arbitrary layer at a fixed level. Here every layer of the chosen packages
//! plays (up to [`MAX_LAYERS`]), its level is the node chain's own Volume plus the RTPC curves at
//! the given parameter values, and a change of parameter only re-tunes levels (a 1.5 s tween,
//! Wwise's RTPC interpolation); a change of state crossfades to the new layer set. Layers are
//! decoded on a worker thread, never on the frame.
//!
//! Everything plays on the SFX bus, so the Sound Effects slider and mute apply.
//! `OPENHL_SFX_BEDS=0`: beds play through `set_loop` again (one layer, no RTPCs).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use bevy::prelude::*;
use hlassets::wwise::{Bank, Obj, RTPC_PARAM_VOLUME};
use kira::{
    Decibels, Tween,
    sound::{FromFileError, streaming::{StreamingSoundData, StreamingSoundHandle}},
    track::{TrackBuilder, TrackHandle},
};

use super::{Sfx, SfxInner};

/// Layers one bed plays at most (the castle's busiest room package has 3).
pub const MAX_LAYERS: usize = 8;
/// Crossfade between layer sets, and the RTPC re-tune tween.
const XFADE_S: f32 = 2.5;
const RETUNE_S: f32 = 1.5;
/// A layer quieter than this is kept running (for a later crossfade) but silent.
const SILENT_DB: f32 = -60.0;

/// `OPENHL_SFX_BEDS=0`: see the module doc.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SFX_BEDS").is_ok_and(|v| v.trim() == "0"))
}

/// What a bed should play.
#[derive(Clone, Debug, PartialEq)]
pub struct BedWant {
    pub bank: &'static str,
    /// The event's Wwise id.
    pub event: u32,
    /// State / switch values (group id -> value id) for this bed; global states apply under them.
    pub states: Vec<(u32, u32)>,
    /// Game parameter values (RTPC id -> value). An RTPC the bed uses and this omits reads 0.
    pub rtpcs: Vec<(u32, f32)>,
    pub gain_db: f32,
}

impl BedWant {
    fn same_layers(&self, o: &BedWant) -> bool {
        self.bank == o.bank && self.event == o.event && self.states == o.states
    }
}

/// One looping layer: its `Sound` node and media.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layer {
    pub sound: u32,
    pub media: u32,
}

/// Every layer `event`'s Play actions start under `states`: a switch / state container plays all
/// nodes of its package (the default's when the value has none; an unknown value with no default
/// package plays nothing, as Wwise does), a random container one child (`pick`), mixers and layer
/// containers all children.
pub fn layers(bank: &Bank, event: u32, states: &HashMap<u32, u32>, pick: &mut dyn FnMut(usize) -> usize) -> Vec<Layer> {
    let mut out = vec![];
    let Some(Obj::Event(ev)) = bank.objects.get(&event) else { return out };
    for a in &ev.actions {
        if let Some(Obj::EventAction(x)) = bank.objects.get(a)
            && x.is_play()
        {
            walk(bank, x.target, states, pick, &mut out, 0);
        }
    }
    out.dedup();
    out
}

fn walk(bank: &Bank, id: u32, states: &HashMap<u32, u32>, pick: &mut dyn FnMut(usize) -> usize, out: &mut Vec<Layer>, depth: u32) {
    if depth > 16 || out.len() >= MAX_LAYERS {
        return;
    }
    match bank.objects.get(&id) {
        Some(Obj::Sound(s)) => {
            if !out.iter().any(|l| l.media == s.source_id) {
                out.push(Layer { sound: id, media: s.source_id });
            }
        }
        Some(Obj::ActorMixer(m) | Obj::LayerContainer(m)) => {
            for &c in &m.children {
                walk(bank, c, states, pick, out, depth + 1);
            }
        }
        Some(Obj::RandomSequenceContainer(r)) => {
            if !r.playlist.is_empty() {
                let i = pick(r.playlist.len()) % r.playlist.len();
                walk(bank, r.playlist[i].play_id, states, pick, out, depth + 1);
            }
        }
        Some(Obj::SwitchContainer(sw)) => {
            let value = states.get(&sw.group_id).copied().unwrap_or(sw.default_switch);
            let pkg = sw.packages.iter().find(|p| p.switch_id == value).or_else(|| sw.packages.iter().find(|p| p.switch_id == sw.default_switch));
            if let Some(p) = pkg {
                for &n in &p.node_ids {
                    walk(bank, n, states, pick, out, depth + 1);
                }
            }
        }
        _ => {}
    }
}

/// Whether any node of `bank` has a Volume curve on game parameter `rtpc`.
pub fn bank_uses_rtpc(sfx: &SfxInner, bank: &'static str, rtpc: u32) -> bool {
    static SEEN: std::sync::OnceLock<std::sync::Mutex<HashMap<(&'static str, u32), bool>>> = std::sync::OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    if let Some(v) = seen.lock().unwrap().get(&(bank, rtpc)) {
        return *v;
    }
    // rc93: not parsed yet -> false for now (not remembered); asked again on the next call.
    let Some(b) = sfx.bank_now(bank) else { return false };
    let v = uses_rtpc(&b.bank, rtpc);
    seen.lock().unwrap().insert((bank, rtpc), v);
    v
}

pub fn uses_rtpc(bank: &Bank, rtpc: u32) -> bool {
    bank.objects.keys().filter_map(|id| bank.node_base(*id)).any(|n| n.rtpc_curves.iter().any(|c| c.rtpc == rtpc && c.param == RTPC_PARAM_VOLUME))
}

/// Whether switch container(s) keyed on `group` in `bank` have a package for `value`.
pub fn has_value(bank: &Bank, group: u32, value: u32) -> bool {
    bank.objects.values().any(|o| matches!(o, Obj::SwitchContainer(s) if s.group_id == group && s.packages.iter().any(|p| p.switch_id == value)))
}

/// A layer's level (dB): its node chain's Volume plus every Volume RTPC curve along the chain at
/// the given parameter values. A game parameter we don't drive (each bed's own fade-in RTPC, which
/// HL's `LerpVolumeAudioFadeInterpolant` volumes open inside their zone; `TimeOfDay` in hours)
/// reads at its curve's loudest point: open, not muted. Wwise stores a dB-scaled curve as linear
/// gain minus one (`eScaling` 2), like the attenuation curves. Plus the nodes' own state
/// properties under `states` (rc86: HL drops a castle layer 6 dB in some rooms;
/// `OPENHL_SFX_BED_STATE_PROPS=0` ignores them).
pub fn layer_db(bank: &Bank, sound: u32, rtpcs: &[(u32, f32)], states: &HashMap<u32, u32>) -> f32 {
    static PROPS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let props = *PROPS.get_or_init(|| !std::env::var("OPENHL_SFX_BED_STATE_PROPS").is_ok_and(|v| v.trim() == "0"));
    let chain = bank.ancestry(sound);
    let mut db = bank.mix_of(&chain).volume_db;
    for n in &chain {
        if props {
            db += bank.state_volume_db(*n, states);
        }
        let Some(base) = bank.node_base(*n) else { continue };
        for c in base.rtpc_curves.iter().filter(|c| c.param == RTPC_PARAM_VOLUME) {
            let y = match rtpcs.iter().find(|(r, _)| *r == c.rtpc) {
                Some((_, x)) => c.eval(*x),
                None if c.points.is_empty() => 0.0,
                None => c.points.iter().map(|p| p.y).fold(f32::MIN, f32::max),
            };
            db += if c.scaling == 2 { 20.0 * (1.0 + y).max(1e-6).log10() } else { y };
        }
    }
    db.max(-120.0)
}

struct Voice {
    layer: Layer,
    handle: StreamingSoundHandle<FromFileError>,
    db: f32,
}

pub(super) struct Bed {
    want: BedWant,
    _track: TrackHandle,
    voices: Vec<Voice>,
}

impl Bed {
    fn stop(mut self, secs: f32) {
        for v in &mut self.voices {
            v.handle.stop(tween(secs));
        }
        // The track lives on in kira until its sounds finish; dropping the handle is fine.
    }
}

/// One bed key's state: what was last asked for, what plays, and the generation of the newest
/// layer-set request (a worker that finishes after a newer request discards its work).
#[derive(Default)]
pub(super) struct Slot {
    want: Option<BedWant>,
    playing: Option<Bed>,
    generation: u64,
}

fn tween(secs: f32) -> Tween {
    Tween { duration: Duration::from_secs_f32(secs), ..Default::default() }
}

fn vol(db: f32) -> Decibels {
    if db <= SILENT_DB { Decibels::SILENCE } else { Decibels(db) }
}

/// Starts, re-tunes, crossfades or stops the bed `key` (cheap when nothing changed).
pub fn set_bed(sfx: &Sfx, key: &'static str, want: Option<BedWant>) {
    let inner = &sfx.inner;
    let mut slots = inner.beds.lock().unwrap();
    let slot = slots.entry(key).or_default();
    if slot.want == want {
        return;
    }
    slot.want = want.clone();
    let Some(want) = want else {
        slot.generation += 1;
        if let Some(b) = slot.playing.take() {
            b.stop(XFADE_S);
        }
        return;
    };
    // Same layers, new parameters or gain: re-tune in place.
    if let Some(bed) = slot.playing.as_mut()
        && bed.want.same_layers(&want)
    {
        if let Some(loaded) = inner.bank_now(want.bank) {
            let states = all_states(inner, &want);
            for v in &mut bed.voices {
                let db = want.gain_db + layer_db(&loaded.bank, v.layer.sound, &want.rtpcs, &states);
                if (db - v.db).abs() > 0.2 {
                    v.handle.set_volume(vol(db), tween(RETUNE_S));
                    v.db = db;
                }
            }
        }
        bed.want = want;
        // A request for another layer set may be in flight: this one supersedes it.
        slot.generation += 1;
        return;
    }
    slot.generation += 1;
    let generation = slot.generation;
    drop(slots);
    let shared = sfx.inner.clone();
    let spawned = std::thread::Builder::new().name("openhl-bed".into()).spawn(move || start_layers(&shared, key, want, generation));
    if let Err(e) = spawned {
        warn!("sfx: bed {key}: no worker thread ({e})");
    }
}

/// The global states (`TimeOfDay`, `Season`) with the bed's own over them.
fn all_states(inner: &SfxInner, want: &BedWant) -> HashMap<u32, u32> {
    let mut states: HashMap<u32, u32> = inner.global_states.lock().unwrap().iter().copied().collect();
    states.extend(want.states.iter().copied());
    states
}

/// Worker: resolves and decodes the layers, then swaps them in (if still wanted).
fn start_layers(inner: &Arc<SfxInner>, key: &'static str, want: BedWant, generation: u64) {
    let loaded = match inner.cache.bank(want.bank) {
        Ok(b) => b,
        Err(e) => {
            warn!("sfx: bed {key}: bank {} unavailable ({e:#})", want.bank);
            return;
        }
    };
    let states = all_states(inner, &want);
    let mut seed = super::pick_seed();
    let mut pick = |n: usize| super::pick_index(&mut seed, n);
    let found = layers(&loaded.bank, want.event, &states, &mut pick);
    let mut ready = vec![];
    for l in found {
        let Some(path) = inner.ogg_for(&loaded, &[l.media]) else { continue };
        match StreamingSoundData::from_file(&path) {
            Ok(d) => ready.push((l, d.loop_region(inner.loop_of(l.media)))),
            Err(e) => warn!("sfx: bed {key}: cannot open {}: {e}", path.display()),
        }
    }
    let mut slots = inner.beds.lock().unwrap();
    let Some(slot) = slots.get_mut(key) else { return };
    if slot.generation != generation {
        return;
    }
    let mut backend = inner.backend.lock().unwrap();
    let Some(b) = backend.as_mut() else { return };
    // Kept alive until its stopped layers have faded out (a dropped track is unloaded at once).
    let track = match b.main.add_sub_track(TrackBuilder::new().persist_until_sounds_finish(true)) {
        Ok(t) => t,
        Err(e) => {
            warn!("sfx: bed {key}: no track ({e})");
            return;
        }
    };
    let old = slot.playing.take();
    let mut bed = Bed { want: want.clone(), _track: track, voices: vec![] };
    let mut log = vec![];
    for (layer, data) in ready {
        let db = want.gain_db + layer_db(&loaded.bank, layer.sound, &want.rtpcs, &states);
        match bed._track.play(data) {
            Ok(mut h) => {
                h.set_volume(Decibels::SILENCE, Tween::default());
                h.set_volume(vol(db), tween(XFADE_S));
                log.push(format!("{} {:+.0} dB", layer.media, db));
                bed.voices.push(Voice { layer, handle: h, db });
            }
            Err(e) => warn!("sfx: bed {key}: cannot play layer {}: {e}", layer.media),
        }
    }
    drop(backend);
    info!("sfx: bed {key}: {} event {} -> {} layer(s) [{}]", want.bank, want.event, bed.voices.len(), log.join(", "));
    if let Some(o) = old {
        o.stop(XFADE_S);
    }
    slot.playing = Some(bed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use hlassets::wwise::{ActorMixer, CurvePoint, Event, EventAction, NodeBase, RtpcCurve, Sound, SwitchContainer, SwitchPackage};

    fn sound(parent: u32, media: u32, curves: Vec<RtpcCurve>) -> Obj {
        Obj::Sound(Sound { stream_type: 0, source_id: media, base: NodeBase { parent, rtpc_curves: curves, ..Default::default() } })
    }

    fn indoor(points: [(f32, f32); 3]) -> RtpcCurve {
        RtpcCurve { rtpc: 340398852, param: RTPC_PARAM_VOLUME, scaling: 2, points: points.iter().map(|&(x, y)| CurvePoint { x, y, shape: 4 }).collect() }
    }

    /// HL's castle bed shape: a state switch whose packages hold several looping layers, an
    /// indoor-only room tone and an outdoor-only layer.
    fn castle() -> Bank {
        let mut b = Bank { id: 0, version: 0, objects: HashMap::new(), didx: HashMap::new(), data: vec![], errors: vec![], census: HashMap::new() };
        let objs: Vec<(u32, Obj)> = vec![
            (1, Obj::Event(Event { actions: vec![2] })),
            (2, Obj::EventAction(EventAction { action_type: 0x0403, target: 10, group: 0, value: 0, props: vec![] })),
            (
                10,
                Obj::SwitchContainer(SwitchContainer {
                    base: NodeBase::default(),
                    children: vec![11, 12, 13],
                    group_type: 1,
                    group_id: 500,
                    default_switch: 0,
                    packages: vec![SwitchPackage { switch_id: 0, node_ids: vec![] }, SwitchPackage { switch_id: 7, node_ids: vec![11, 12] }, SwitchPackage { switch_id: 8, node_ids: vec![13] }],
                }),
            ),
            (11, sound(10, 101, vec![indoor([(0.0, -1.0), (35.0, -1.0), (100.0, 0.0)])])),
            (12, sound(10, 102, vec![indoor([(0.0, 0.0), (35.0, 0.0), (100.0, -0.82)])])),
            (13, sound(10, 103, vec![])),
            (20, Obj::ActorMixer(ActorMixer { base: NodeBase::default(), children: vec![] })),
        ];
        for (id, o) in objs {
            b.objects.insert(id, o);
        }
        b
    }

    #[test]
    fn package_layers_all_play_and_unknown_rooms_are_silent() {
        let b = castle();
        let mut pick = |_: usize| 0;
        let mut room = |v: u32| -> Vec<u32> { layers(&b, 1, &[(500, v)].into(), &mut pick).iter().map(|l| l.media).collect() };
        assert_eq!(room(7), vec![101, 102]);
        assert_eq!(room(8), vec![103]);
        assert!(room(99).is_empty(), "an unknown room falls to the default (empty) package");
        assert!(has_value(&b, 500, 7) && !has_value(&b, 500, 99));
    }

    #[test]
    fn indoor_rtpc_crossfades_the_layers() {
        let b = castle();
        let (inside, outside) = ([(340398852u32, 100.0f32)], [(340398852u32, 0.0f32)]);
        let none = HashMap::new();
        assert!(layer_db(&b, 11, &inside, &none).abs() < 0.01, "room tone at full indoors");
        assert!(layer_db(&b, 11, &outside, &none) <= -100.0, "room tone silent outdoors (Indoor 0)");
        assert!(layer_db(&b, 12, &outside, &none).abs() < 0.01, "open-air layer full outdoors");
        let muffled = layer_db(&b, 12, &inside, &none);
        assert!(muffled < -12.0 && muffled > -18.0, "{muffled}");
        // A parameter nobody drives (a bed's own fade-in RTPC) reads open, not muted.
        assert!(layer_db(&b, 11, &[], &none).abs() < 0.01);
    }

    /// rc86: a layer's own state property (HL's castle layer 15888019: -6 dB in one room) applies
    /// only in that room.
    #[test]
    fn state_property_lowers_a_layer_in_its_room() {
        let mut b = castle();
        if let Some(Obj::Sound(s)) = b.objects.get_mut(&13) {
            s.base.state_objs = vec![(500, 8, 900)];
        }
        b.objects.insert(900, Obj::State(vec![(0, -6.0), (3, 34.0)]));
        let room = |v: u32| layer_db(&b, 13, &[], &[(500u32, v)].into());
        if std::env::var_os("OPENHL_SFX_BED_STATE_PROPS").is_none() {
            assert!((room(8) + 6.0).abs() < 0.01, "{}", room(8));
        }
        assert!(room(7).abs() < 0.01);
    }

    #[test]
    fn same_layers_ignores_parameters() {
        let a = BedWant { bank: "b", event: 1, states: vec![(1, 2)], rtpcs: vec![(3, 0.0)], gain_db: 0.0 };
        let mut c = a.clone();
        c.rtpcs = vec![(3, 100.0)];
        c.gain_db = -3.0;
        assert!(a.same_layers(&c));
        c.states = vec![(1, 4)];
        assert!(!a.same_layers(&c));
    }
}
