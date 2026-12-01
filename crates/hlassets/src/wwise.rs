//! A from-scratch Wwise SoundBank / HIRC reader for SFX, ambience, UI, spell and door banks
//! (docs/design/sfx.md). Same container format `tools/hlconv/src/WwiseChunks.cs` and
//! `MusicBank.cs`/`VoiceBank.cs` already decode for music and dialogue — this is that same
//! format ported to Rust so the client can read it **on demand, with no hlconv/CUE4Parse at
//! runtime** (the brief's explicit requirement for SFX, unlike music/VO which stay hlconv-side).
//!
//! Only the object types SFX banks actually use are decoded: `Sound` (2), `EventAction` (3),
//! `Event` (4), `RandomSequenceContainer` (5), `SwitchContainer` (6), `ActorMixer` (7) and
//! `Attenuation` (14) — the numeric type ids are confirmed against CUE4Parse's own
//! `EAKBKHircType` enum (reflected during this work, not guessed), and `Sound`/`EventAction`/
//! `Event`'s byte layouts are the exact ones already proven against this game's real banks by
//! `VoiceBank.cs`/`MusicBank.cs` (ported here verbatim, not re-derived). `RandomSequenceContainer`/
//! `SwitchContainer`/`Attenuation` have no prior art in this repo (music's `RanSeq`/`Switch` are a
//! different, music-only node shape — same containers, different domain-specific tail) and are
//! implemented from the public Wwise bank format, with every object required to consume its
//! declared size exactly (the same self-check `MusicBank`/`VoiceBank` use) so a wrong guess fails
//! that one object loudly instead of silently mis-decoding; verified live against real retail
//! banks via `openhl sfx --bank <substring> --dump` during development.

use std::collections::HashMap;

use anyhow::{Result, bail, ensure};

use crate::reader::Reader;

/// Outer chunk framing shared by every Wwise SoundBank (BKHD/DIDX/DATA/HIRC).
#[derive(Default)]
pub struct Chunks {
    pub version: u32,
    pub bank_id: u32,
    pub didx: HashMap<u32, (u32, u32)>,
    pub data: Vec<u8>,
    pub hirc: Option<(usize, usize)>,
}

impl Chunks {
    pub fn read(b: &[u8]) -> Result<Chunks> {
        let mut c = Chunks::default();
        let mut o = 0usize;
        while o + 8 <= b.len() {
            let tag = &b[o..o + 4];
            let n = u32::from_le_bytes(b[o + 4..o + 8].try_into().unwrap()) as usize;
            let body = o + 8;
            ensure!(body + n <= b.len(), "chunk {:?} runs past end of bank", String::from_utf8_lossy(tag));
            match tag {
                b"BKHD" => {
                    c.version = u32::from_le_bytes(b[body..body + 4].try_into().unwrap());
                    c.bank_id = u32::from_le_bytes(b[body + 4..body + 8].try_into().unwrap());
                }
                b"DIDX" => {
                    let mut i = 0;
                    while i + 12 <= n {
                        let s = &b[body + i..];
                        let id = u32::from_le_bytes(s[0..4].try_into().unwrap());
                        let off = u32::from_le_bytes(s[4..8].try_into().unwrap());
                        let size = u32::from_le_bytes(s[8..12].try_into().unwrap());
                        c.didx.insert(id, (off, size));
                        i += 12;
                    }
                }
                b"DATA" => c.data = b[body..body + n].to_vec(),
                b"HIRC" => c.hirc = Some((body, n)),
                _ => {}
            }
            o = body + n;
        }
        Ok(c)
    }

    /// Embedded media for `id` from this bank's own DATA chunk (small SFX banks sometimes
    /// inline their media instead of streaming a loose `.wem`).
    pub fn embedded_media(&self, id: u32) -> Option<&[u8]> {
        let (off, size) = *self.didx.get(&id)?;
        self.data.get(off as usize..(off + size) as usize)
    }
}

#[derive(Clone, Debug, Default)]
pub struct NodeBase {
    pub bus: u32,
    pub parent: u32,
    pub state_groups: Vec<(u32, Vec<u32>)>,
    /// The same, flat, with each state's property object (`(group, state, State object id)`):
    /// a node's level in one state ([`Bank::state_volume_db`]).
    pub state_objs: Vec<(u32, u32, u32)>,
    pub rtpcs: Vec<(u32, u32)>,
    /// The same bindings with their curves (game parameter value -> property offset), in
    /// `rtpcs` order: what HL's ambience beds use to crossfade layers on `Indoor`, `TimeOfDay`,
    /// `WindSpeed` and `RainIntensity`.
    pub rtpc_curves: Vec<RtpcCurve>,
    /// `AkPropBundle`: property id -> raw 32-bit value (an `f32` for volumes/pitch, an object id
    /// for `AttenuationID`). Which id is the attenuation one differs per Wwise version, so
    /// [`Bank::attenuation_prop_id`] calibrates it from the bank itself.
    pub props: Vec<(u8, u32)>,
    /// `AkPropBundle<RANGED_MODIFIERS>`: the randomizer's `(id, min, max)` offsets (a volume or
    /// pitch picked anew in that range each time the node plays).
    pub ranged: Vec<(u8, f32, f32)>,
    /// `AdvSettings.u16MaxNumInstance`: Wwise's per-node playback-instance limit (0 = unlimited;
    /// inherited from the parent unless the node overrides it — see [`Bank::max_instances_of`]).
    pub max_instances: u16,
    /// `NodeBaseParams` priority bits (rc93): bit 0 `bPriorityOverrideParent`, bit 1
    /// `bPriorityApplyDistFactor` ([`Bank::priority_of`]).
    pub priority_flags: u8,
}

/// Wwise's playback priority of a node ([`Bank::priority_of`]): `Priority` (0-100, default 50) and,
/// when "Offset priority by ... at max distance" is on, that offset (default -10), applied in
/// proportion to the source's distance over its attenuation's max distance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Priority {
    pub base: f32,
    pub distance_offset: Option<f32>,
}

impl Default for Priority {
    fn default() -> Self {
        Self { base: 50.0, distance_offset: None }
    }
}

impl Priority {
    /// The priority at `dist / max_dist` (clamped 0..1), as Wwise computes it per voice.
    pub fn at(&self, dist_frac: f32) -> f32 {
        (self.base + self.distance_offset.unwrap_or(0.0) * dist_frac.clamp(0.0, 1.0)).clamp(0.0, 100.0)
    }
}

/// One RTPC binding's curve: game parameter `rtpc` drives property `param` (Wwise `AkRTPC_ParameterID`:
/// 0 Volume, 2 Pitch, 3 LPF, 4 HPF, ...) through `points` (x = parameter value, y = the property
/// offset), with Wwise's `eScaling` (2 = dB).
#[derive(Clone, Debug, Default)]
pub struct RtpcCurve {
    pub rtpc: u32,
    pub param: u32,
    pub scaling: u8,
    pub points: Vec<CurvePoint>,
}

/// Wwise RTPC parameter ids this crate reads.
pub const RTPC_PARAM_VOLUME: u32 = 0;
pub const RTPC_PARAM_LPF: u32 = 3;

impl RtpcCurve {
    /// The property offset at parameter value `x` (dB for Volume, 0..100 for LPF).
    pub fn eval(&self, x: f32) -> f32 {
        if self.points.is_empty() {
            return 0.0;
        }
        eval_curve(&self.points, x)
    }
}

impl NodeBase {
    /// The raw value of property `id`, if the node sets it.
    pub fn prop(&self, id: u8) -> Option<u32> {
        self.props.iter().find(|(k, _)| *k == id).map(|(_, v)| *v)
    }
}

#[derive(Clone, Debug)]
pub struct Sound {
    pub stream_type: u8,
    pub source_id: u32,
    pub base: NodeBase,
}

#[derive(Clone, Debug)]
pub struct Playlist {
    pub play_id: u32,
    pub weight: i32,
}

#[derive(Clone, Debug)]
pub struct RandomSequenceContainer {
    pub base: NodeBase,
    pub children: Vec<u32>,
    pub mode: u8, // 0 Random, 1 Sequence (EAkContainerMode)
    pub playlist: Vec<Playlist>,
    /// `sLoopCount`: how many times a continuous container plays its playlist (0 = forever).
    pub loop_count: u16,
    /// `byBitVector` (bit 0 using weight, 1 reset playlist, 2 restart backward, 3 continuous,
    /// 4 global).
    pub flags: u8,
}

#[derive(Clone, Debug)]
pub struct SwitchPackage {
    pub switch_id: u32,
    pub node_ids: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct SwitchContainer {
    pub base: NodeBase,
    pub children: Vec<u32>,
    pub group_type: u8, // 0 Switch, 1 State (EAkGroupType)
    pub group_id: u32,
    pub default_switch: u32,
    pub packages: Vec<SwitchPackage>,
}

#[derive(Clone, Debug)]
pub struct ActorMixer {
    pub base: NodeBase,
    pub children: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct CurvePoint {
    pub x: f32,
    pub y: f32,
    pub shape: u32,
}

#[derive(Clone, Debug)]
pub struct Cone {
    pub inside_deg: f32,
    pub outside_deg: f32,
    pub outside_volume_db: f32,
    pub lopass: f32,
    pub hipass: f32,
}

/// Best-effort: the one HIRC type with no prior art in this codebase to port from. A bank with
/// a mis-decoded Attenuation object just loses that one object (self-check below), never crashes.
#[derive(Clone, Debug)]
pub struct Attenuation {
    pub cone: Option<Cone>,
    /// One curve per enabled Wwise "curve to use" slot (volume/LPF/HPF/spread/...), in file order.
    pub curves: Vec<Vec<CurvePoint>>,
    /// Wwise's 7 curve-role slots (dry volume, game-defined aux send, user-defined aux send, LPF,
    /// HPF, spread, focus): each is an index into `curves`, `0xFF` = that role has no curve.
    pub slots: [u8; 7],
    /// Each curve's `eScaling` byte (Wwise: 0 none, 2 dB, 3 log, 4 dB-like frequency ...).
    pub scalings: Vec<u8>,
}

impl Default for Attenuation {
    fn default() -> Self {
        Self { cone: None, curves: vec![], slots: [0xFF; 7], scalings: vec![] }
    }
}

impl Attenuation {
    fn slot(&self, i: usize) -> Option<&[CurvePoint]> {
        let k = *self.slots.get(i)?;
        if k == 0xFF {
            return None;
        }
        self.curves.get(k as usize).map(Vec::as_slice)
    }

    /// The dry-volume-over-distance curve (x in Wwise units = UE centimetres, y in dB). Falls back
    /// to the first curve when the slot table names none (older banks).
    pub fn volume_curve(&self) -> Option<&[CurvePoint]> {
        self.slot(0).or_else(|| self.curves.first().map(Vec::as_slice))
    }

    /// The low-pass-over-distance curve (y = Wwise LPF 0..100), if authored.
    pub fn lpf_curve(&self) -> Option<&[CurvePoint]> {
        self.slot(3)
    }

    /// The distance (cm) past which the volume curve has reached its final value: Wwise's "max
    /// distance" for this attenuation.
    pub fn max_distance_cm(&self) -> Option<f32> {
        self.volume_curve().and_then(|c| c.last()).map(|p| p.x)
    }

    /// Dry volume at `dist_cm` in dB, with the curve's own `eScaling` applied. Wwise stores a
    /// dB-scaled curve (`eScaling` 2) as *linear gain minus one* — "mirror image around 0 = -1"
    /// in the SDK's words — so HL's footstep curve `(0, 0) -> (4000, -1)` is 0 dB at the feet
    /// and silence at 40 m, eased by the segment's Sine shape, not "-1 dB at 40 m".
    pub fn volume_db(&self, dist_cm: f32) -> Option<f32> {
        let k = *self.slots.first()? as usize;
        let (curve, scaling) = match (k != 0xFF).then(|| self.curves.get(k)).flatten() {
            Some(c) => (c.as_slice(), self.scalings.get(k).copied().unwrap_or(2)),
            None => (self.curves.first()?.as_slice(), self.scalings.first().copied().unwrap_or(2)),
        };
        let y = eval_curve(curve, dist_cm);
        Some(match scaling {
            2 => 20.0 * (1.0 + y).max(1e-10).log10().max(-200.0),
            _ => y,
        })
    }

    /// Wwise low-pass amount (0 open .. 100 closed) at `dist_cm`, if the attenuation authors one.
    pub fn lpf_at(&self, dist_cm: f32) -> Option<f32> {
        self.lpf_curve().map(|c| eval_curve(c, dist_cm).clamp(0.0, 100.0))
    }
}

/// Wwise's `AkCurveInterpolation` for the segment that starts at a point: the eased 0..1 position
/// along it. 0 Log3, 1 Sine, 2 Log1, 3 InvSCurve, 4 Linear, 5 SCurve, 6 Exp1, 7 SineRecip,
/// 8 Exp3, 9 Constant (hold the segment's start value).
pub fn ease(shape: u32, t: f32) -> f32 {
    use std::f32::consts::{FRAC_PI_2, PI};
    let t = t.clamp(0.0, 1.0);
    let log = |b: f32| (1.0 + t * (b - 1.0)).ln() / b.ln();
    let exp = |b: f32| (b.powf(t) - 1.0) / (b - 1.0);
    match shape {
        0 => log(3.0),
        1 => (t * FRAC_PI_2).sin(),
        2 => log(1.41),
        3 => (1.0 - 2.0 * t).clamp(-1.0, 1.0).acos() / PI,
        5 => (1.0 - (PI * t).cos()) * 0.5,
        6 => exp(1.41),
        7 => 1.0 - (t * FRAC_PI_2).cos(),
        8 => exp(3.0),
        9 => 0.0,
        _ => t,
    }
}

/// Evaluates a Wwise conversion-table curve at `x` in its stored domain: each segment eased by the
/// shape of its starting point ([`ease`]), clamped to the end values outside the points (Wwise
/// holds the last value past the max distance).
pub fn eval_curve(points: &[CurvePoint], x: f32) -> f32 {
    let Some(first) = points.first() else { return 0.0 };
    if x <= first.x {
        return first.y;
    }
    for w in points.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        if x <= b.x {
            if b.x - a.x <= f32::EPSILON {
                return b.y;
            }
            let t = (x - a.x) / (b.x - a.x);
            return a.y + (b.y - a.y) * ease(a.shape, t);
        }
    }
    points.last().map_or(0.0, |p| p.y)
}

#[derive(Clone, Debug)]
pub struct EventAction {
    pub action_type: u16,
    pub target: u32,
    /// SetState / SetSwitch only.
    pub group: u32,
    pub value: u32,
    /// The action's own `AkPropBundle` (delay, transition time, ...: raw 32-bit values).
    pub props: Vec<(u8, u32)>,
}

impl EventAction {
    /// `Play` (0x04xx).
    pub fn is_play(&self) -> bool {
        self.action_type & 0xFF00 == 0x0400
    }
    /// `Stop` (0x01xx): `Stop_E` 0x0102 (every game object), `Stop_E_O` 0x0103 (the event's own
    /// game object), `Stop_ALL` 0x0104 / `Stop_ALL_O` 0x0105.
    pub fn is_stop(&self) -> bool {
        self.action_type & 0xFF00 == 0x0100
    }
    /// Scoped to the event's own game object (the `_O` variants: odd low byte).
    pub fn on_own_object(&self) -> bool {
        self.action_type & 1 == 1
    }
    /// `DelayTime` (ms).
    pub fn delay_ms(&self) -> u32 {
        self.props.iter().find(|(k, _)| *k == ACTION_PROP_DELAY).map_or(0, |(_, v)| *v)
    }
    /// `TransitionTime` (ms): a Stop's fade-out, a Play's fade-in.
    pub fn transition_ms(&self) -> u32 {
        self.props.iter().find(|(k, _)| *k == ACTION_PROP_TRANSITION).map_or(0, |(_, v)| *v)
    }
}

/// `AkPropBundle` ids in this game's banks, calibrated from HL's own spell banks
/// (`spell_audio_probe`): `Loop` on a `Sound` (0 = infinite: `accio_cast`'s 12 s reel loop,
/// `arresto_bubble_loop`, `disillusionment_loop`), and an action's `DelayTime` / `TransitionTime`
/// in ms (`spell_stupefy_live_loop_Play` stops itself 4000 ms after it starts; the cast's Stop of
/// the prep whoosh fades over 200 ms).
pub const PROP_LOOP: u8 = 0x3a;
/// `Volume` (dB), `Pitch` (cents), `LPF` (0-100), `MakeUpGain` (dB) and `OutputBusVolume` (dB): an
/// `f32` each, relative per node and summed down the hierarchy (Wwise's own mixing). Calibrated
/// on HL's spell banks (`spell_audio_probe`): `spells_stupefy_akb`'s top mixer sets Volume -5 and
/// its child +5 / MakeUpGain +3; containers set Pitch +330..+500 and LPF 12..18.
pub const PROP_VOLUME: u8 = 0x00;
pub const PROP_PITCH: u8 = 0x02;
pub const PROP_LPF: u8 = 0x03;
pub const PROP_MAKEUP_GAIN: u8 = 0x06;
pub const PROP_OUTPUT_BUS_VOLUME: u8 = 0x18;
/// `Priority` (0-100) and `PriorityDistanceOffset` (rc93; the same Wwise property table).
pub const PROP_PRIORITY: u8 = 0x07;
pub const PROP_PRIORITY_DISTANCE_OFFSET: u8 = 0x08;

/// What a voice's hierarchy (a sound and its ancestors) sets on it: Wwise's relative node
/// properties summed, and the randomizers' ranges summed (pick within them per play).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NodeMix {
    pub volume_db: f32,
    pub pitch_cents: f32,
    pub lpf: f32,
    pub volume_range: (f32, f32),
    pub pitch_range: (f32, f32),
}

impl NodeMix {
    /// One play's values: the randomizers at `rv` / `rp` in 0..1 within their ranges.
    pub fn sample(&self, rv: f32, rp: f32) -> (f32, f32) {
        let pick = |(lo, hi): (f32, f32), r: f32| lo + (hi - lo) * r.clamp(0.0, 1.0);
        (self.volume_db + pick(self.volume_range, rv), self.pitch_cents + pick(self.pitch_range, rp))
    }
}
pub const ACTION_PROP_DELAY: u8 = 0x0f;
pub const ACTION_PROP_TRANSITION: u8 = 0x10;

#[derive(Clone, Debug)]
pub struct Event {
    pub actions: Vec<u32>,
}

#[derive(Clone, Debug)]
pub enum Obj {
    Sound(Sound),
    RandomSequenceContainer(RandomSequenceContainer),
    SwitchContainer(SwitchContainer),
    ActorMixer(ActorMixer),
    /// `CAkLayerCntr`: every child plays at once (a footstep = shoe + cloth + ... layers). Only the child
    /// list is read (the layers' RTPC crossfades are not): [`LoadedBank::resolve_media`] yields the first child's media.
    LayerContainer(ActorMixer),
    Attenuation(Attenuation),
    EventAction(EventAction),
    Event(Event),
    DialogueEvent(DialogueEvent),
    /// `CAkState`: the property offsets a node takes in one state (`(AkPropID, value)`; 0 is
    /// Volume in dB, 3 LPF).
    State(Vec<(u16, f32)>),
}

/// A Wwise dialogue event: argument groups and every leaf's audio node (a `Sound` in a speaker's
/// `dialogue_emote_<speaker>` / dialogue bank; one event spans every speaker).
#[derive(Clone, Debug)]
pub struct DialogueEvent {
    pub groups: Vec<u32>,
    pub leaves: Vec<u32>,
}

pub struct Bank {
    pub id: u32,
    pub version: u32,
    pub objects: HashMap<u32, Obj>,
    pub didx: HashMap<u32, (u32, u32)>,
    pub data: Vec<u8>,
    pub errors: Vec<String>,
    /// Object type byte -> count, including types not decoded (same bookkeeping as hlconv's
    /// `MusicBank.Census`).
    pub census: HashMap<u8, usize>,
}

const T_STATE: u8 = 1;
const T_SOUND: u8 = 2;
const T_EVENT_ACTION: u8 = 3;
const T_EVENT: u8 = 4;
const T_RANDOM_SEQUENCE: u8 = 5;
const T_SWITCH: u8 = 6;
const T_ACTOR_MIXER: u8 = 7;
const T_LAYER: u8 = 9;
const T_ATTENUATION: u8 = 14;
const T_DIALOGUE_EVENT: u8 = 15;

impl Bank {
    pub fn parse(b: &[u8]) -> Result<Bank> {
        let chunks = Chunks::read(b)?;
        let mut bank = Bank {
            id: chunks.bank_id,
            version: chunks.version,
            objects: HashMap::new(),
            didx: chunks.didx.clone(),
            data: chunks.data.clone(),
            errors: vec![],
            census: HashMap::new(),
        };
        let Some((hoff, _hlen)) = chunks.hirc else { return Ok(bank) };
        ensure!(hoff + 4 <= b.len(), "HIRC chunk header runs past end of bank");
        let count = u32::from_le_bytes(b[hoff..hoff + 4].try_into().unwrap()) as usize;
        let mut o = hoff + 4;
        for _ in 0..count {
            ensure!(o + 5 <= b.len(), "HIRC object header runs past end of bank");
            let ty = b[o];
            let size = u32::from_le_bytes(b[o + 1..o + 5].try_into().unwrap()) as usize;
            ensure!(size >= 4 && o + 5 + (size - 4) <= b.len(), "HIRC object {ty} size runs past end of bank");
            let id = u32::from_le_bytes(b[o + 5..o + 9].try_into().unwrap());
            let data = &b[o + 9..o + 5 + size];
            o += 5 + size;
            *bank.census.entry(ty).or_insert(0) += 1;
            let mut r = Reader::new(data);
            let decoded = match ty {
                T_SOUND => read_sound(&mut r).map(Obj::Sound),
                T_EVENT_ACTION => read_event_action(&mut r).map(Obj::EventAction),
                T_EVENT => read_event(&mut r).map(Obj::Event),
                T_RANDOM_SEQUENCE => read_random_sequence(&mut r).map(Obj::RandomSequenceContainer),
                T_SWITCH => read_switch(&mut r).map(Obj::SwitchContainer),
                T_ACTOR_MIXER => read_actor_mixer(&mut r).map(Obj::ActorMixer),
                T_LAYER => read_layer_container(&mut r).map(|l| {
                    // The layer table after the children is skipped (not needed to find media).
                    r.pos = data.len();
                    Obj::LayerContainer(l)
                }),
                T_ATTENUATION => read_attenuation(&mut r).map(Obj::Attenuation),
                T_DIALOGUE_EVENT => read_dialogue_event(&mut r).map(Obj::DialogueEvent),
                T_STATE => read_state(&mut r).map(Obj::State),
                _ => continue,
            };
            match decoded {
                Ok(obj) => {
                    // EventAction's tail length is a per-action-type variable the public format
                    // doesn't fully enumerate here (mirrors MusicBank.ReadAction, which also
                    // skips this exact-length check for type 3) — every other type must land
                    // exactly on the object's declared end.
                    if ty != T_EVENT_ACTION && r.pos != data.len() {
                        bank.errors.push(format!("object {id} type {ty}: consumed {} of {} bytes", r.pos, data.len()));
                    } else {
                        bank.objects.insert(id, obj);
                    }
                }
                Err(e) => bank.errors.push(format!("object {id} type {ty}: {e:#}")),
            }
        }
        Ok(bank)
    }

    /// This bank's own embedded media (small SFX banks sometimes inline their `.wem` instead of
    /// streaming a loose file; [`sfx::SfxCache`](crate::sfx::SfxCache) tries the loose file first).
    pub fn embedded_media(&self, id: u32) -> Option<&[u8]> {
        let (off, size) = *self.didx.get(&id)?;
        self.data.get(off as usize..(off + size) as usize)
    }

    /// The hierarchy node's shared base params (`Sound`, containers, mixers), if `id` is one.
    pub fn node_base(&self, id: u32) -> Option<&NodeBase> {
        match self.objects.get(&id)? {
            Obj::Sound(s) => Some(&s.base),
            Obj::RandomSequenceContainer(r) => Some(&r.base),
            Obj::SwitchContainer(s) => Some(&s.base),
            Obj::ActorMixer(a) | Obj::LayerContainer(a) => Some(&a.base),
            _ => None,
        }
    }

    /// The `Sound` object whose source is media `source_id` (the inverse of resolving to media).
    pub fn sound_for_media(&self, source_id: u32) -> Option<u32> {
        self.objects.iter().find_map(|(id, o)| match o {
            Obj::Sound(s) if s.source_id == source_id => Some(*id),
            _ => None,
        })
    }

    /// Which `AkPropBundle` id carries `AttenuationID` in this bank's Wwise version: the one
    /// property whose values are ids of this bank's own `Attenuation` objects (calibrated from the
    /// data instead of a per-version constant). `None` when no node references an attenuation.
    pub fn attenuation_prop_id(&self) -> Option<u8> {
        let mut votes: HashMap<u8, usize> = HashMap::new();
        for id in self.objects.keys() {
            let Some(base) = self.node_base(*id) else { continue };
            for (k, v) in &base.props {
                if matches!(self.objects.get(v), Some(Obj::Attenuation(_))) {
                    *votes.entry(*k).or_insert(0) += 1;
                }
            }
        }
        votes.into_iter().max_by_key(|(_, n)| *n).map(|(k, _)| k)
    }

    /// The attenuation that applies to hierarchy node `id`: its own `AttenuationID` property, else
    /// the nearest ancestor's (Wwise children inherit positioning unless they override it).
    pub fn attenuation_of(&self, id: u32) -> Option<&Attenuation> {
        let prop = self.attenuation_prop_id()?;
        let mut cur = id;
        for _ in 0..24 {
            let base = self.node_base(cur)?;
            if let Some(a) = base.prop(prop)
                && let Some(Obj::Attenuation(att)) = self.objects.get(&a)
            {
                return Some(att);
            }
            if base.parent == 0 || base.parent == cur {
                return None;
            }
            cur = base.parent;
        }
        None
    }

    /// How a `Sound` loops: `None` = plays once, `Some(0)` = forever (until a Stop), `Some(n)` =
    /// `n` times. Its own `Loop` property ([`PROP_LOOP`]; Wwise does not inherit it).
    pub fn sound_loop(&self, id: u32) -> Option<u32> {
        match self.objects.get(&id)? {
            Obj::Sound(s) => s.base.prop(PROP_LOOP).filter(|n| *n != 1),
            _ => None,
        }
    }

    /// `id` and every ancestor up the hierarchy (a Stop on any of them stops `id`).
    pub fn ancestry(&self, id: u32) -> Vec<u32> {
        let mut out = vec![id];
        let mut cur = id;
        for _ in 0..24 {
            let Some(base) = self.node_base(cur) else { break };
            if base.parent == 0 || base.parent == cur || out.contains(&base.parent) {
                break;
            }
            cur = base.parent;
            out.push(cur);
        }
        out
    }

    /// [`NodeMix`] over `nodes` (a sound's [`Self::ancestry`], each node counted once).
    pub fn mix_of(&self, nodes: &[u32]) -> NodeMix {
        let mut m = NodeMix::default();
        let mut seen: Vec<u32> = vec![];
        for &id in nodes {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            let Some(b) = self.node_base(id) else { continue };
            let f = |k: u8| b.prop(k).map(f32::from_bits).filter(|v| v.is_finite()).unwrap_or(0.0);
            m.volume_db += f(PROP_VOLUME) + f(PROP_MAKEUP_GAIN) + f(PROP_OUTPUT_BUS_VOLUME);
            m.pitch_cents += f(PROP_PITCH);
            m.lpf += f(PROP_LPF);
            for (k, lo, hi) in &b.ranged {
                let r = match *k {
                    PROP_VOLUME | PROP_MAKEUP_GAIN => &mut m.volume_range,
                    PROP_PITCH => &mut m.pitch_range,
                    _ => continue,
                };
                if lo.is_finite() && hi.is_finite() {
                    r.0 += lo.min(*hi);
                    r.1 += hi.max(*lo);
                }
            }
        }
        m.lpf = m.lpf.clamp(0.0, 100.0);
        m
    }

    /// The Volume offset (dB) node `id` takes from its own state properties under `states`
    /// (group -> value): HL lowers and muffles some castle bed layers in particular rooms.
    pub fn state_volume_db(&self, id: u32, states: &HashMap<u32, u32>) -> f32 {
        let Some(base) = self.node_base(id) else { return 0.0 };
        base.state_objs
            .iter()
            .filter(|(g, s, _)| states.get(g) == Some(s))
            .filter_map(|(_, _, o)| match self.objects.get(o) {
                Some(Obj::State(p)) => p.iter().find(|(k, _)| *k == u16::from(PROP_VOLUME)).map(|(_, v)| *v),
                _ => None,
            })
            .filter(|v| v.is_finite())
            .sum()
    }

    /// The actions of event `id`, in order.
    pub fn event_actions(&self, id: u32) -> Vec<&EventAction> {
        let Some(Obj::Event(e)) = self.objects.get(&id) else { return vec![] };
        e.actions.iter().filter_map(|a| if let Some(Obj::EventAction(ea)) = self.objects.get(a) { Some(ea) } else { None }).collect()
    }

    /// Wwise's playback priority of node `id`: the nearest node up the chain that overrides its
    /// parent's priority (`bPriorityOverrideParent`), else the top of the chain's own values
    /// (Wwise defaults: 50, no distance offset). The offset applies only with
    /// `bPriorityApplyDistFactor` (default -10 when the bank leaves the value unset).
    pub fn priority_of(&self, id: u32) -> Priority {
        let mut cur = id;
        let mut last = None;
        for _ in 0..24 {
            let Some(base) = self.node_base(cur) else { break };
            last = Some(base);
            if base.priority_flags & 1 != 0 || base.parent == 0 || base.parent == cur {
                break;
            }
            cur = base.parent;
        }
        let Some(b) = last else { return Priority::default() };
        let f = |k: u8, d: f32| b.prop(k).map(f32::from_bits).filter(|v| v.is_finite()).unwrap_or(d);
        Priority { base: f(PROP_PRIORITY, 50.0), distance_offset: (b.priority_flags & 2 != 0).then(|| f(PROP_PRIORITY_DISTANCE_OFFSET, -10.0)) }
    }

    /// Wwise's playback-instance limit for node `id`: the nearest node up the chain with a
    /// non-zero `u16MaxNumInstance` (0 everywhere = unlimited -> `None`).
    pub fn max_instances_of(&self, id: u32) -> Option<u16> {
        let mut cur = id;
        for _ in 0..24 {
            let base = self.node_base(cur)?;
            if base.max_instances > 0 {
                return Some(base.max_instances);
            }
            if base.parent == 0 || base.parent == cur {
                return None;
            }
            cur = base.parent;
        }
        None
    }
}

fn read_var(r: &mut Reader) -> Result<u32> {
    let mut v: u32 = 0;
    for _ in 0..5 {
        let c = r.u8()?;
        v = (v << 7) | u32::from(c & 0x7F);
        if c & 0x80 == 0 {
            return Ok(v);
        }
    }
    bail!("bad varint")
}

/// `CAkState` (HIRC type 1): `AkPropBundle<f32, u16>`: a u16 count, u16 property ids, f32 values.
fn read_state(r: &mut Reader) -> Result<Vec<(u16, f32)>> {
    let n = r.u16()? as usize;
    let mut ids = Vec::with_capacity(n);
    for _ in 0..n {
        ids.push(r.u16()?);
    }
    ids.into_iter().map(|id| Ok((id, f32::from_bits(r.u32()?)))).collect()
}

/// `AkPropBundle`: `n` property ids, then `n` 32-bit values in the same order.
fn read_props(r: &mut Reader) -> Result<Vec<(u8, u32)>> {
    let n = r.u8()? as usize;
    let ids = r.take(n)?.to_vec();
    let mut out = Vec::with_capacity(n);
    for id in ids {
        out.push((id, r.u32()?));
    }
    Ok(out)
}

fn skip_ranged_props(r: &mut Reader) -> Result<()> {
    let n = r.u8()? as usize;
    r.skip(n + 8 * n)
}

/// `AkPropBundle<RANGED_MODIFIERS>`: `n` ids, then `n` (min, max) `f32` pairs.
fn read_ranged_props(r: &mut Reader) -> Result<Vec<(u8, f32, f32)>> {
    let n = r.u8()? as usize;
    let ids = r.take(n)?.to_vec();
    let mut out = Vec::with_capacity(n);
    for id in ids {
        let lo = f32::from_bits(r.u32()?);
        let hi = f32::from_bits(r.u32()?);
        out.push((id, lo, hi));
    }
    Ok(out)
}

/// `NodeBaseParams`: ported field-for-field from `MusicBank.ReadNodeBase` (`tools/hlconv/src/MusicBank.cs`),
/// already proven byte-exact against this game's real banks (Music_AKB: 7,279/7,279 objects decoded
/// to a byte-perfect finish). Wwise reuses this same struct for every hierarchy object type
/// (Sound, ActorMixer, RandomSequenceContainer, SwitchContainer, music nodes alike), so the exact
/// same read sequence applies here unchanged.
fn read_node_base(r: &mut Reader) -> Result<NodeBase> {
    r.u8()?; // bIsOverrideParentFX
    let nfx = r.u8()? as usize;
    if nfx > 0 {
        r.u8()?;
        r.skip(nfx * 7)?;
    }
    r.u8()?; // bIsOverrideParentMetadata
    let nmd = r.u8()? as usize;
    r.skip(nmd * 6)?;
    r.u8()?; // bOverrideAttachmentParams
    let bus = r.u32()?;
    let parent = r.u32()?;
    let priority_flags = r.u8()?;
    let props = read_props(r)?;
    let ranged = read_ranged_props(r)?;
    let pos = r.u8()?;
    if (pos >> 1) & 1 != 0 {
        r.u8()?; // 3D bits
        if (pos >> 5) & 3 != 0 {
            r.u8()?;
            r.i32()?;
            let nv = r.u32()? as usize;
            r.skip(nv * 16)?;
            let npl = r.u32()? as usize;
            r.skip(npl * 8 + npl * 12)?;
        }
    }
    let aux = r.u8()?;
    if (aux >> 3) & 1 != 0 {
        r.skip(16)?;
    }
    r.u32()?; // reflections aux bus
    // `AdvSettings` (6 bytes, unchanged in count from the skip this replaces): playback-limit bit
    // flags, virtual-voice queue behaviour, `u16MaxNumInstance`, below-threshold behaviour, a
    // second flag byte (bIsMaxNumInstOverrideParent, ...).
    r.u8()?;
    r.u8()?;
    let max_instances = r.u16()?;
    r.u8()?;
    r.u8()?;
    let nsp = read_var(r)?;
    for _ in 0..nsp {
        read_var(r)?;
        r.u8()?;
        r.u8()?;
    }
    let nsg = read_var(r)?;
    let mut state_groups = Vec::with_capacity(nsg as usize);
    let mut state_objs = vec![];
    for _ in 0..nsg {
        let g = r.u32()?;
        r.u8()?;
        let ns = read_var(r)?;
        let mut sts = Vec::with_capacity(ns as usize);
        for _ in 0..ns {
            let s = r.u32()?;
            sts.push(s);
            state_objs.push((g, s, r.u32()?));
        }
        state_groups.push((g, sts));
    }
    let rtpc_curves = read_rtpc_list(r)?;
    let rtpcs = rtpc_curves.iter().map(|c| (c.rtpc, c.param)).collect();
    Ok(NodeBase { bus, parent, state_groups, state_objs, rtpcs, rtpc_curves, props, ranged, max_instances, priority_flags })
}

/// `AkRtpc[]`: a u16-counted array of RTPC bindings (`RTPCID`, type, accumulation, parameter id,
/// curve id), each ending in its own conversion table (`eScaling`, u16 count, `{x, y, shape}`).
/// Shared by `NodeBaseParams` and `CAkAttenuation`, which both carry one of these.
fn read_rtpc_list(r: &mut Reader) -> Result<Vec<RtpcCurve>> {
    let nc = r.u16()? as usize;
    let mut rtpcs = Vec::with_capacity(nc);
    for _ in 0..nc {
        let rtpc = r.u32()?;
        r.u8()?;
        r.u8()?;
        let param = read_var(r)?;
        r.u32()?;
        let (scaling, points) = read_conversion_table(r)?;
        rtpcs.push(RtpcCurve { rtpc, param, scaling, points });
    }
    Ok(rtpcs)
}

fn read_children(r: &mut Reader) -> Result<Vec<u32>> {
    let n = r.u32()? as usize;
    let mut v = Vec::with_capacity(n);
    for _ in 0..n {
        v.push(r.u32()?);
    }
    Ok(v)
}

/// `AkBankSourceData` + `NodeBaseParams`: ported verbatim from `VoiceBank.ReadSound`
/// (`tools/hlconv/src/VoiceBank.cs`), already proven against this game's real dialogue banks
/// (0 decode failures across every sampled speaker, M4c "As built").
fn read_sound(r: &mut Reader) -> Result<Sound> {
    let plugin_id = r.u32()?;
    let stream_type = r.u8()?;
    let source_id = r.u32()?;
    r.u32()?; // in-memory media size
    r.u8()?; // source bits
    // A source plugin (Wwise Silence, Tone Generator, ...; plugin type nibble 2) carries its
    // parameter block here: a u32 size then the bytes.
    if plugin_id & 0xF == 2 {
        let n = r.u32()? as usize;
        r.skip(n)?;
    }
    let base = read_node_base(r)?;
    Ok(Sound { stream_type, source_id, base })
}

/// `CAkLayerCntr`: `NodeBaseParams`, then `AkChildren`, then the layers (skipped by the caller).
fn read_layer_container(r: &mut Reader) -> Result<ActorMixer> {
    let base = read_node_base(r)?;
    let children = read_children(r)?;
    Ok(ActorMixer { base, children })
}

fn read_actor_mixer(r: &mut Reader) -> Result<ActorMixer> {
    let base = read_node_base(r)?;
    let children = read_children(r)?;
    Ok(ActorMixer { base, children })
}

/// `CAkRanSeqCntr`: `NodeBaseParams`, then the fixed-size playlist-mode params, *then*
/// `AkChildren` (unlike `MusicBank`'s Music-domain `RanSeq`/`Switch`, which read children
/// immediately after the base params — a different field order confirmed here against real
/// retail data, not assumed: `TransitionTime` landed exactly on a plausible value (1000.0) only
/// with children read after these fixed fields, see docs/design/sfx.md), then the weighted
/// playlist itself.
fn read_random_sequence(r: &mut Reader) -> Result<RandomSequenceContainer> {
    let base = read_node_base(r)?;
    let loop_count = r.u16()?;
    r.u16()?; // loop mod min
    r.u16()?; // loop mod max
    r.f32()?; // transition time
    r.f32()?; // transition time mod min
    r.f32()?; // transition time mod max
    r.u16()?; // avoid repeat count
    r.u8()?; // transition mode
    r.u8()?; // random mode
    let mode = r.u8()?;
    let flags = r.u8()?; // playlist flags
    let children = read_children(r)?;
    let n = r.u16()? as usize;
    let mut playlist = Vec::with_capacity(n);
    for _ in 0..n {
        playlist.push(Playlist { play_id: r.u32()?, weight: r.i32()? });
    }
    Ok(RandomSequenceContainer { base, children, mode, playlist, loop_count, flags })
}

/// `CAkSwitchCntr`: `NodeBaseParams`, the switch group this container keys on, *then*
/// `AkChildren` (same corrected order as `read_random_sequence` above — CUE4Parse's own reflected
/// field order for `HierarchySwitchContainer`, `BaseParams, GroupType, GroupId, DefaultSwitch,
/// IsContinuousValidation, ChildIds, SwitchPackages, SwitchParams`, agrees with this), a flat
/// `switch value -> child node ids` map (unlike Music's hashed multi-group decision tree, Wwise's
/// plain switch container keys on exactly one group), then per-node switch params (fade in/out on
/// activation — not needed yet, skipped past).
fn read_switch(r: &mut Reader) -> Result<SwitchContainer> {
    let base = read_node_base(r)?;
    let group_type = r.u8()?;
    let group_id = r.u32()?;
    let default_switch = r.u32()?;
    r.u8()?; // is continuous validation
    let children = read_children(r)?;
    let np = r.u32()? as usize;
    let mut packages = Vec::with_capacity(np);
    for _ in 0..np {
        let switch_id = r.u32()?;
        let nn = r.u32()? as usize;
        let mut node_ids = Vec::with_capacity(nn);
        for _ in 0..nn {
            node_ids.push(r.u32()?);
        }
        packages.push(SwitchPackage { switch_id, node_ids });
    }
    let ns = r.u32()? as usize;
    for _ in 0..ns {
        r.u32()?; // node id
        r.u8()?; // is-first-only + continue-playback (packed in one byte)
        r.u8()?; // on switch mode
        r.i32()?; // fade out time
        r.i32()?; // fade in time
    }
    Ok(SwitchContainer { base, children, group_type, group_id, default_switch, packages })
}

/// `CAkConversionTable` (scaling byte + u16-counted points): confirmed byte-for-byte against a
/// real retail Attenuation object (id 436212378, `footsteps_akb.bnk`) by matching known floats
/// (4000.0, 550.0, 65.0, -1.0 from the CUE4Parse oracle, see docs/design/sfx.md) to their exact
/// offsets in the raw bytes.
fn read_conversion_table(r: &mut Reader) -> Result<(u8, Vec<CurvePoint>)> {
    let scaling = r.u8()?; // eScaling (dB / None / ...)
    let n = r.u16()? as usize;
    let mut pts = Vec::with_capacity(n);
    for _ in 0..n {
        pts.push(CurvePoint { x: r.f32()?, y: r.f32()?, shape: r.u32()? });
    }
    Ok((scaling, pts))
}

/// `CAkAttenuation`: cone params, then 7 bytes of per-"curve usage" slot indices (which of the
/// up to 7 standard Wwise curve roles — volume/LPF/HPF/spread/... — map to which entry of the
/// conversion-table array below; a 0xFF byte means that role has no curve), a `u8` count of how
/// many conversion tables follow, then the tables themselves. The slot indices aren't needed to
/// just evaluate "the" distance curve(s), so they're skipped rather than decoded. Byte layout
/// confirmed against real retail data the same way as `read_conversion_table` above.
fn read_attenuation(r: &mut Reader) -> Result<Attenuation> {
    r.u8()?; // height spread enabled
    let cone_enabled = r.u8()? != 0;
    let cone = if cone_enabled {
        Some(Cone { inside_deg: r.f32()?, outside_deg: r.f32()?, outside_volume_db: r.f32()?, lopass: r.f32()?, hipass: r.f32()? })
    } else {
        None
    };
    let slots: [u8; 7] = r.arr()?; // curve-usage slot indices (0xFF = unused)
    let n_curves = r.u8()? as usize;
    let mut curves = Vec::with_capacity(n_curves);
    let mut scalings = Vec::with_capacity(n_curves);
    for _ in 0..n_curves {
        let (scaling, pts) = read_conversion_table(r)?;
        scalings.push(scaling);
        curves.push(pts);
    }
    read_rtpc_list(r)?; // Attenuation's own RTPC bindings (distinct from NodeBase's): not needed yet.
    Ok(Attenuation { cone, curves, slots, scalings })
}

/// `CAkEvent`: ported verbatim from `MusicBank.cs` (type 4), proven against both music and VO banks.
fn read_event(r: &mut Reader) -> Result<Event> {
    let n = read_var(r)? as usize;
    let mut actions = Vec::with_capacity(n);
    for _ in 0..n {
        actions.push(r.u32()?);
    }
    Ok(Event { actions })
}

/// `CAkDialogueEvent` (bank v140, `dialogue_events.bnk`): probability, the argument game-sync
/// groups (u32 each, then a u8 group type each), the decision-tree size and mode, the tree (flat
/// 12-byte nodes: key, then audio node id at a leaf or (first child, child count), then weight
/// and probability, u16 each; nodes at `depth` are leaves), then the prop bundles. Checked
/// byte-exact against HL's `emote_react_pain_grunt_*` (one argument; per-line variant keys).
fn read_dialogue_event(r: &mut Reader) -> Result<DialogueEvent> {
    r.u8()?; // probability
    let depth = r.u32()? as usize;
    ensure!(depth <= 16, "dialogue event tree depth {depth}");
    let mut groups = Vec::with_capacity(depth);
    for _ in 0..depth {
        groups.push(r.u32()?);
    }
    r.skip(depth)?; // group types
    let size = r.u32()? as usize;
    r.u8()?; // mode
    ensure!(size % 12 == 0, "dialogue event tree size {size}");
    let tree = r.take(size)?;
    let n = size / 12;
    let node = |i: usize| {
        let x = &tree[i * 12..i * 12 + 12];
        (u32::from_le_bytes(x[4..8].try_into().unwrap()), u16::from_le_bytes(x[4..6].try_into().unwrap()) as usize, u16::from_le_bytes(x[6..8].try_into().unwrap()) as usize)
    };
    let mut leaves = vec![];
    if n > 0 {
        let mut stack = vec![(0usize, 0usize)];
        while let Some((i, lvl)) = stack.pop() {
            let (audio, first, count) = node(i);
            if lvl == depth {
                if audio != 0 {
                    leaves.push(audio);
                }
                continue;
            }
            ensure!(first + count <= n, "dialogue event child range {first}+{count} of {n}");
            for c in first..first + count {
                stack.push((c, lvl + 1));
            }
        }
    }
    read_props(r)?;
    skip_ranged_props(r)?;
    Ok(DialogueEvent { groups, leaves })
}

/// `CAkEventAction`: ported verbatim from `MusicBank.ReadAction`, proven against both music and
/// VO banks (including SFX's own Play/Stop/Pause/Resume/SetState/SetSwitch actions, the same
/// action-type union Wwise uses everywhere).
fn read_event_action(r: &mut Reader) -> Result<EventAction> {
    let action_type = r.u16()?;
    let target = r.u32()?;
    r.u8()?; // target is a bus
    let props = read_props(r)?;
    skip_ranged_props(r)?;
    let hi = action_type & 0xFF00;
    let (group, value) = if hi == 0x1200 || hi == 0x1900 { (r.u32()?, r.u32()?) } else { (0, 0) };
    Ok(EventAction { action_type, target, group, value, props })
}

/// Wwise ID -> name recovery for SFX (same idea as `tools/hlconv/src/MusicNames.cs`, much
/// smaller: a Wwise ID is the 32-bit FNV-1 hash of the lower-cased name, and unlike music's
/// opaque switch-container tree, every other domain's events are *also* named `.uasset`s under
/// `/Game/WWise/Events/<Category>/**` (confirmed live: 15 of 19 of `spells_protego_akb`'s event
/// ids matched real asset paths under `.../Events/Spells/Protego/**` on the first try, e.g.
/// `spell_protego_on`/`spell_protego_off`/`protego_shockwave` — see docs/design/sfx.md). So SFX
/// name recovery doesn't need music's affix/combination search: hashing the real path components
/// already in the install's own asset index is enough.
pub mod names {
    use std::collections::HashMap;

    pub fn fnv(s: &str) -> u32 {
        let mut h: u32 = 2166136261;
        for c in s.chars() {
            let c = c.to_ascii_lowercase();
            h = h.wrapping_mul(16777619);
            h ^= c as u32;
        }
        h
    }

    /// Every `/Game/WWise/Events/**` (or `/Game/WWise/Banks/**`) asset path whose lowercased form
    /// contains `keyword` (e.g. a bank's own name, "protego", "door_template", "footstep"),
    /// hashed by path component and by leaf name -> that name. Collisions are possible (a 32-bit
    /// hash) but hashing only real strings from the player's own install, scoped to one category,
    /// makes a wrong match very unlikely — same posture as `MusicNames.cs`'s "exact" matches.
    pub fn scan<'a>(packages: impl Iterator<Item = (u64, &'a str, bool)>, keyword: &str) -> HashMap<u32, String> {
        let keyword = keyword.to_ascii_lowercase();
        let mut names = HashMap::new();
        for (_, path, _) in packages {
            let lower = path.to_ascii_lowercase();
            if !lower.contains("/wwise/") || !lower.contains(&keyword) {
                continue;
            }
            for comp in path.split('/') {
                if comp.is_empty() {
                    continue;
                }
                names.entry(fnv(comp)).or_insert_with(|| comp.to_string());
            }
        }
        names
    }
}

/// A `.wem`'s own loop points (rc86 audio): the RIFF `smpl` chunk's first loop as
/// `(start, end)` sample frames, `end` exclusive, with the file's sample rate. Wwise loops a
/// looping sound between these (the part before `start` plays once); HL's castle and ambience
/// layers start their loop 1-3 s in, so looping the whole file replays the lead-in each time and
/// jumps at the seam. `None`: no loop points (the whole file loops).
pub fn smpl_loop(wem: &[u8]) -> Option<(u32, u32, u32)> {
    let u32_at = |i: usize| wem.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (mut i, mut rate, mut lp) = (12usize, None, None);
    while i + 8 <= wem.len() {
        let size = u32_at(i + 4)? as usize;
        match &wem[i..i + 4] {
            b"fmt " => rate = u32_at(i + 8 + 4),
            // smpl: 9 header words, then loops of 6 words (cue id, type, start, end, fraction, count).
            b"smpl" if size >= 0x3C && u32_at(i + 8 + 0x1C)? >= 1 => lp = Some((u32_at(i + 8 + 0x2C)?, u32_at(i + 8 + 0x30)?)),
            _ => {}
        }
        i += 8 + size + (size & 1);
    }
    let ((start, end), rate) = (lp?, rate.filter(|r| *r > 0)?);
    (end > start).then_some((start, end + 1, rate))
}

/// Wwise-Vorbis `.wem` -> standard Ogg Vorbis, done here instead of through hlconv at runtime
/// (the brief's requirement for SFX). Same approach as `tools/hlconv/src/MusicExport.cs`'s
/// `ToOgg` (header/codebook rebuild, lossless, BSD-3 `ww2ogg` — the Rust port of the exact tool
/// `Ww2Ogg.Core` wraps in C#), including its codebook-library fallback and decode-sanity gate.
pub mod vorbis {
    use std::io::Cursor;

    use anyhow::{Result, bail};
    use ww2ogg::{CodebookLibrary, ForcePacketFormat, WwiseRiffVorbis};

    /// Returns the converted Ogg bytes and the peak absolute sample seen in the first 8s (for
    /// logging / the `openhl sfx --verify` decode-sanity report). Peak > 2.0 or non-finite means
    /// the wrong codebook library was tried; the other one is tried next.
    pub fn to_ogg(wem: &[u8]) -> Result<(Vec<u8>, f32)> {
        to_ogg_lib(wem).map(|(ogg, _, peak)| (ogg, peak))
    }

    /// [`to_ogg`] that also says which codebook library it used.
    pub fn to_ogg_lib(wem: &[u8]) -> Result<(Vec<u8>, &'static str, f32)> {
        to_ogg_ordered(wem, false)
    }

    /// Music's order (`MusicExport.ToOgg`): aoTuV codebooks first (every one of HL's music files
    /// uses them), then the default library. Also returns which library worked.
    pub fn to_ogg_music(wem: &[u8]) -> Result<(Vec<u8>, &'static str, f32)> {
        to_ogg_ordered(wem, true)
    }

    /// `OPENHL_WEM_PACKET_CHECK=0`: trust ww2ogg's packet-format guess again (rc86 audio).
    ///
    /// Wwise's newer `.wem` layout (the 0x2A-byte `vorb` block inside a 0x42 `fmt `) may strip
    /// each audio packet's Vorbis header bits ("modified packets") or not, and the file doesn't
    /// say which. ww2ogg guesses from one header word, and for HL's low-rate loops (6-12 kHz, one
    /// block size) it guesses "modified" wrongly: the packets are re-framed one bit off, still
    /// decode without an error, and come out as loud random tone bursts with clipping (the castle
    /// beds' "robotic" layers, e.g. media 651735800: 13 dB over its own room tone). With the check
    /// both framings are converted and the one Wwise wrote is kept ([`pick_framing`]).
    pub fn packet_check_enabled() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| !std::env::var("OPENHL_WEM_PACKET_CHECK").is_ok_and(|v| v.trim() == "0"))
    }

    /// Whether `wem` is the layout whose packet framing ww2ogg has to guess (a `vorb` block of
    /// 0x2A bytes, standalone or inside a 0x42-byte `fmt `).
    pub fn ambiguous_packets(wem: &[u8]) -> bool {
        let mut i = 12usize;
        while i + 8 <= wem.len() {
            let size = u32::from_le_bytes([wem[i + 4], wem[i + 5], wem[i + 6], wem[i + 7]]) as usize;
            match &wem[i..i + 4] {
                b"fmt " if size == 0x42 => return true,
                b"vorb" => return size == 0x2A,
                _ => {}
            }
            i += 8 + size + (size & 1);
        }
        false
    }

    /// What decoding a converted stream's first seconds showed.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct DecodeStats {
        pub peak: f32,
        pub rms_db: f32,
        pub errors: usize,
    }

    /// Which of several conversions of one file to keep: any that decodes with no packet error
    /// and a sane peak, the quietest of them. A misframed packet still "decodes", but its floor
    /// and residue values are random: far louder (13-17 dB on HL's castle layers) and clipping.
    pub fn pick_framing(c: &[DecodeStats]) -> Option<usize> {
        c.iter().enumerate().filter(|(_, s)| s.errors == 0 && s.peak.is_finite() && s.peak <= 2.0).min_by(|a, b| a.1.rms_db.total_cmp(&b.1.rms_db)).map(|(i, _)| i)
    }

    fn convert(wem: &[u8], lib: CodebookLibrary, force: ForcePacketFormat) -> Result<Vec<u8>> {
        let mut conv = WwiseRiffVorbis::builder(Cursor::new(wem), lib).force_packet_format(force).build()?;
        let mut ogg = Vec::new();
        conv.generate_ogg(&mut ogg)?;
        ww2ogg::validate(&ogg).map_err(|e| anyhow::anyhow!("validate: {e}"))?;
        Ok(ogg)
    }

    fn to_ogg_ordered(wem: &[u8], aotuv_first: bool) -> Result<(Vec<u8>, &'static str, f32)> {
        let mut last_err = String::new();
        let mut libs = [("default", CodebookLibrary::default_codebooks as fn() -> _), ("aotuv", CodebookLibrary::aotuv_codebooks as fn() -> _)];
        if aotuv_first {
            libs.swap(0, 1);
        }
        let framings: &[ForcePacketFormat] = if packet_check_enabled() && ambiguous_packets(wem) {
            &[ForcePacketFormat::ForceModPackets, ForcePacketFormat::ForceNoModPackets]
        } else {
            &[ForcePacketFormat::NoForce]
        };
        for (name, make) in libs {
            let mut cands: Vec<(Vec<u8>, DecodeStats)> = vec![];
            for &force in framings {
                let lib = match make() {
                    Ok(l) => l,
                    Err(e) => {
                        last_err = format!("{name}: {e}");
                        break;
                    }
                };
                let ogg = match convert(wem, lib, force) {
                    Ok(o) => o,
                    Err(e) => {
                        last_err = format!("{name} {force:?}: {e:#}");
                        continue;
                    }
                };
                match decode_stats(&ogg, 8.0) {
                    Ok(s) => {
                        last_err = format!("{name} {force:?}: peak {:.2}, {} decode error(s)", s.peak, s.errors);
                        cands.push((ogg, s));
                    }
                    Err(e) => last_err = format!("{name} {force:?}: decode: {e}"),
                }
            }
            let stats: Vec<DecodeStats> = cands.iter().map(|c| c.1).collect();
            if let Some(i) = pick_framing(&stats) {
                let (ogg, s) = cands.swap_remove(i);
                return Ok((ogg, name, s.peak));
            }
        }
        bail!("no codebook library decodes sanely ({last_err})")
    }

    /// Peak, RMS and packet errors over the first `seconds` of decoded audio (the peak mirrors
    /// hlconv's `MusicExport.DecodePeak`: a wrong codebook choice still "decodes", just to loud
    /// noise). Errors are counted, not fatal (a misframed stream fails on most packets).
    pub fn decode_stats(ogg: &[u8], seconds: f32) -> Result<DecodeStats> {
        let mut rdr = lewton::inside_ogg::OggStreamReader::new(Cursor::new(ogg.to_vec()))?;
        let rate = rdr.ident_hdr.audio_sample_rate as f32 * f32::from(rdr.ident_hdr.audio_channels.max(1));
        let want = (seconds * rate).max(1.0) as usize;
        let (mut got, mut peak, mut sum, mut errors) = (0usize, 0f32, 0f64, 0usize);
        while got < want {
            match rdr.read_dec_packet_itl() {
                Ok(Some(pck)) => {
                    got += pck.len();
                    for &s in &pck {
                        let a = (f32::from(s) / 32768.0).abs();
                        peak = peak.max(a);
                        sum += f64::from(a) * f64::from(a);
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    errors += 1;
                    if errors >= 8 {
                        break;
                    }
                }
            }
        }
        let rms_db = 10.0 * (sum / got.max(1) as f64).max(1e-18).log10();
        Ok(DecodeStats { peak, rms_db: rms_db as f32, errors })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn st(peak: f32, rms_db: f32, errors: usize) -> DecodeStats {
            DecodeStats { peak, rms_db, errors }
        }

        /// The framing Wwise wrote decodes cleanly and quietly; the misframed one either fails on
        /// its packets or decodes to loud clipping noise.
        #[test]
        fn picks_the_clean_quiet_framing() {
            // HL media 651735800 (8 kHz castle layer): "modified" -27.9 dB clipping, plain -39.7 dB.
            assert_eq!(pick_framing(&[st(1.0, -27.9, 0), st(0.04, -39.7, 0)]), Some(1));
            // A 24 kHz layer: plain framing fails on every packet.
            assert_eq!(pick_framing(&[st(0.05, -39.5, 0), st(0.55, -28.2, 8)]), Some(0));
            assert_eq!(pick_framing(&[st(3.0, -10.0, 0), st(f32::NAN, -20.0, 0)]), None);
            assert_eq!(pick_framing(&[st(0.5, -20.0, 0)]), Some(0));
        }

        fn riff(chunks: &[(&[u8; 4], usize)]) -> Vec<u8> {
            let mut b = b"RIFF\0\0\0\0WAVE".to_vec();
            for (id, size) in chunks {
                b.extend_from_slice(*id);
                b.extend_from_slice(&(*size as u32).to_le_bytes());
                b.extend(std::iter::repeat_n(0u8, *size + (*size & 1)));
            }
            b
        }

        #[test]
        fn ambiguous_layout_is_the_0x2a_vorb() {
            assert!(ambiguous_packets(&riff(&[(b"fmt ", 0x42), (b"smpl", 60), (b"data", 10)])));
            assert!(ambiguous_packets(&riff(&[(b"fmt ", 0x18), (b"vorb", 0x2A), (b"data", 10)])));
            assert!(!ambiguous_packets(&riff(&[(b"fmt ", 0x18), (b"vorb", 0x34), (b"data", 10)])));
            assert!(!ambiguous_packets(&riff(&[(b"fmt ", 0x18), (b"data", 10)])));
            assert!(!ambiguous_packets(b"RIFF"));
        }

        /// HL's misframed castle layer converts to its quiet room tone. Skipped without an install.
        #[test]
        fn hl_low_rate_layer_decodes_clean() {
            let Ok(install) = crate::locate::find_install() else { return };
            let Ok(cache) = crate::sfx::SfxCache::open(&install) else { return };
            let Ok(bank) = cache.bank("ambience_hogwarts_akb") else { return };
            let Ok(wem) = cache.media_bytes(&bank, 651735800) else { return };
            let (ogg, _, _) = to_ogg_lib(&wem).expect("converts");
            let s = decode_stats(&ogg, 8.0).unwrap();
            if packet_check_enabled() {
                assert!(s.errors == 0 && s.peak < 0.5 && s.rms_db < -35.0, "{s:?}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f32, y: f32) -> CurvePoint {
        CurvePoint { x, y, shape: 4 }
    }

    /// The `smpl` loop of HL's castle layer 651735800 (8 kHz): start 12243, end 243744 inclusive.
    #[test]
    fn smpl_loop_points() {
        let mut w = b"RIFF\0\0\0\0WAVE".to_vec();
        w.extend_from_slice(b"fmt ");
        w.extend_from_slice(&0x18u32.to_le_bytes());
        let mut fmt = vec![0u8; 0x18];
        fmt[0..2].copy_from_slice(&0xFFFFu16.to_le_bytes());
        fmt[2..4].copy_from_slice(&2u16.to_le_bytes());
        fmt[4..8].copy_from_slice(&8000u32.to_le_bytes());
        w.extend_from_slice(&fmt);
        w.extend_from_slice(b"smpl");
        w.extend_from_slice(&60u32.to_le_bytes());
        let mut s = vec![0u8; 60];
        s[0x1C..0x20].copy_from_slice(&1u32.to_le_bytes());
        s[0x2C..0x30].copy_from_slice(&12243u32.to_le_bytes());
        s[0x30..0x34].copy_from_slice(&243744u32.to_le_bytes());
        w.extend_from_slice(&s);
        assert_eq!(smpl_loop(&w), Some((12243, 243745, 8000)));
        // No loops declared / no smpl at all: the whole file loops.
        let mut none = w.clone();
        none[12 + 8 + 0x18 + 8 + 0x1C] = 0;
        assert_eq!(smpl_loop(&none), None);
        assert_eq!(smpl_loop(&w[..12 + 8 + 0x18]), None);
    }

    /// Wwise's distance curve: flat before the first point, linear between, held after the last.
    #[test]
    fn curve_eval_clamps_and_interpolates() {
        let c = [pt(0.0, 0.0), pt(550.0, -1.0), pt(4000.0, -65.0)];
        assert_eq!(eval_curve(&c, -10.0), 0.0);
        assert_eq!(eval_curve(&c, 0.0), 0.0);
        assert!((eval_curve(&c, 275.0) + 0.5).abs() < 1e-4);
        assert!((eval_curve(&c, 550.0) + 1.0).abs() < 1e-4);
        let mid = eval_curve(&c, 2275.0);
        assert!((mid + 33.0).abs() < 1e-3, "{mid}");
        assert_eq!(eval_curve(&c, 9000.0), -65.0);
        assert_eq!(eval_curve(&[], 5.0), 0.0);
    }

    /// Segment shapes: every ease runs 0 -> 1, Sine leads linear, Exp trails it, Constant holds.
    #[test]
    fn eases_are_monotone_and_ordered() {
        for shape in 0..=8u32 {
            assert!(ease(shape, 0.0).abs() < 1e-5, "shape {shape} starts at 0");
            assert!((ease(shape, 1.0) - 1.0).abs() < 1e-4, "shape {shape} ends at 1");
            let mut last = -1.0;
            for i in 0..=20 {
                let v = ease(shape, i as f32 / 20.0);
                assert!(v >= last - 1e-6, "shape {shape} monotone");
                last = v;
            }
        }
        assert!(ease(1, 0.5) > 0.5 && ease(6, 0.5) < 0.5 && ease(9, 0.9) == 0.0);
        // A Constant first segment holds the start value until the next point.
        let c = [pt(0.0, 0.0), CurvePoint { x: 550.0, y: 0.0, shape: 6 }, pt(4000.0, 65.0)];
        let held = [CurvePoint { x: 0.0, y: 0.0, shape: 9 }, c[1].clone(), c[2].clone()];
        assert_eq!(eval_curve(&held, 300.0), 0.0);
        assert!(eval_curve(&held, 2000.0) > 10.0 && eval_curve(&held, 2000.0) < 32.5);
    }

    /// HL's real footstep attenuation (`footsteps_akb` 436212378): a dB-scaled `(0,0) -> (4000,-1)`
    /// Sine segment is 0 dB at the feet, about -11 dB at 20 m, silent by 40 m — never "-1 dB".
    #[test]
    fn db_scaled_volume_is_gain_minus_one() {
        let att = Attenuation {
            cone: None,
            curves: vec![vec![CurvePoint { x: 0.0, y: 0.0, shape: 1 }, pt(4000.0, -1.0)], vec![CurvePoint { x: 0.0, y: 0.0, shape: 9 }, CurvePoint { x: 550.0, y: 0.0, shape: 6 }, pt(4000.0, 65.0)]],
            slots: [0, 0, 0, 1, 0xFF, 0xFF, 0xFF],
            scalings: vec![2, 0],
        };
        assert!(att.volume_db(0.0).unwrap().abs() < 1e-4);
        assert!(att.volume_db(100.0).unwrap() > -0.5);
        let at20 = att.volume_db(2000.0).unwrap();
        assert!(at20 < -9.0 && at20 > -13.0, "{at20}");
        assert!(att.volume_db(3500.0).unwrap() < -30.0);
        assert!(att.volume_db(4000.0).unwrap() <= -100.0);
        assert!(att.volume_db(9000.0).unwrap() <= -100.0);
        assert_eq!(att.lpf_at(300.0), Some(0.0));
        assert!(att.lpf_at(2000.0).unwrap() > 10.0);
        assert_eq!(att.lpf_at(9000.0), Some(65.0));
        // Plain-dB (scaling 4 / none) curves pass through.
        let plain = Attenuation { cone: None, curves: vec![vec![pt(0.0, 0.0), pt(1000.0, -24.0)]], slots: [0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], scalings: vec![4] };
        assert!((plain.volume_db(500.0).unwrap() + 12.0).abs() < 1e-3);
    }

    fn bank_with(objects: Vec<(u32, Obj)>) -> Bank {
        Bank { id: 1, version: 141, objects: objects.into_iter().collect(), didx: HashMap::new(), data: vec![], errors: vec![], census: HashMap::new() }
    }

    fn node(parent: u32, props: Vec<(u8, u32)>, max_instances: u16) -> NodeBase {
        NodeBase { bus: 0, parent, props, max_instances, ..Default::default() }
    }

    /// The attenuation property id is read off the bank (whichever id points at an Attenuation
    /// object), a child without its own attenuation inherits the mixer's, and the instance limit
    /// comes from the nearest node that sets one.
    #[test]
    fn attenuation_and_instance_limit_follow_the_parent_chain() {
        let att = Attenuation { cone: None, curves: vec![vec![pt(0.0, 0.0), pt(3000.0, -60.0)]], slots: [0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], scalings: vec![2] };
        let bank = bank_with(vec![
            (900, Obj::Attenuation(att)),
            // The mixer sets volume (prop 0, an f32 bit pattern) and the attenuation (prop 70).
            (10, Obj::ActorMixer(ActorMixer { base: node(0, vec![(0, 0xC000_0000), (70, 900)], 8), children: vec![20] })),
            (20, Obj::RandomSequenceContainer(RandomSequenceContainer { base: node(10, vec![], 0), children: vec![30], mode: 0, playlist: vec![], loop_count: 1, flags: 0 })),
            (30, Obj::Sound(Sound { stream_type: 0, source_id: 5555, base: node(20, vec![(0, 0)], 0) })),
        ]);
        assert_eq!(bank.attenuation_prop_id(), Some(70));
        let a = bank.attenuation_of(30).expect("inherited from the mixer");
        assert_eq!(a.max_distance_cm(), Some(3000.0));
        assert!((eval_curve(a.volume_curve().unwrap(), 1500.0) + 30.0).abs() < 1e-3);
        assert_eq!(bank.max_instances_of(30), Some(8));
        assert_eq!(bank.sound_for_media(5555), Some(30));
        assert_eq!(bank.sound_for_media(1), None);
        // No attenuation anywhere: no property id, nothing inherited, no limit.
        let plain = bank_with(vec![(30, Obj::Sound(Sound { stream_type: 0, source_id: 1, base: node(0, vec![], 0) }))]);
        assert_eq!(plain.attenuation_prop_id(), None);
        assert!(plain.attenuation_of(30).is_none());
        assert_eq!(plain.max_instances_of(30), None);
    }

    /// Wwise mixing as HL's stupefy whoosh is built: the top mixer's -5 dB, the child mixer's +5 dB
    /// and +3 dB make-up gain, the container's pitch +330 cents and LPF 18, and a randomizer
    /// (±2 dB, ±100 cents) on the sound, all summed down the chain; ids other than volume / pitch /
    /// LPF (priority 80, the attenuation id) are not mixed in.
    #[test]
    fn node_mix_sums_the_hierarchy() {
        let f = |v: f32| v.to_bits();
        let mut snd = node(20, vec![], 0);
        snd.ranged = vec![(PROP_VOLUME, -2.0, 2.0), (PROP_PITCH, -100.0, 100.0)];
        let bank = bank_with(vec![
            (5, Obj::ActorMixer(ActorMixer { base: node(0, vec![(PROP_VOLUME, f(-5.0)), (0x07, f(80.0)), (70, 453671041)], 0), children: vec![10] })),
            (10, Obj::ActorMixer(ActorMixer { base: node(5, vec![(PROP_VOLUME, f(5.0)), (PROP_MAKEUP_GAIN, f(3.0))], 0), children: vec![20] })),
            (20, Obj::RandomSequenceContainer(RandomSequenceContainer { base: node(10, vec![(PROP_PITCH, f(330.0)), (PROP_LPF, f(18.0))], 0), children: vec![30], mode: 0, playlist: vec![], loop_count: 1, flags: 0 })),
            (30, Obj::Sound(Sound { stream_type: 0, source_id: 1, base: snd })),
        ]);
        let m = bank.mix_of(&bank.ancestry(30));
        assert!((m.volume_db - 3.0).abs() < 1e-5, "{m:?}");
        assert!((m.pitch_cents - 330.0).abs() < 1e-5 && (m.lpf - 18.0).abs() < 1e-5);
        assert_eq!(m.volume_range, (-2.0, 2.0));
        let (v, p) = m.sample(1.0, 0.0);
        assert!((v - 5.0).abs() < 1e-5 && (p - 230.0).abs() < 1e-5);
        // Counted once even if listed twice; nothing set = all zero.
        assert_eq!(bank.mix_of(&[30, 30]).pitch_cents, 0.0);
        assert_eq!(bank.mix_of(&[]), NodeMix::default());
    }

    /// rc93: Wwise priority comes from the nearest node that overrides its parent, with the
    /// distance offset only when that node applies it; nothing set = 50, no offset.
    #[test]
    fn priority_follows_the_override_chain() {
        let f = |v: f32| v.to_bits();
        let mut top = node(0, vec![(PROP_PRIORITY, f(30.0))], 0);
        top.priority_flags = 0;
        let mut mid = node(5, vec![(PROP_PRIORITY, f(80.0)), (PROP_PRIORITY_DISTANCE_OFFSET, f(-20.0))], 0);
        mid.priority_flags = 3;
        let mut plain = node(10, vec![(PROP_PRIORITY, f(10.0))], 0);
        plain.priority_flags = 0;
        let bank = bank_with(vec![
            (5, Obj::ActorMixer(ActorMixer { base: top, children: vec![10] })),
            (10, Obj::ActorMixer(ActorMixer { base: mid, children: vec![20] })),
            (20, Obj::Sound(Sound { stream_type: 0, source_id: 1, base: plain })),
        ]);
        let p = bank.priority_of(20);
        assert_eq!(p, Priority { base: 80.0, distance_offset: Some(-20.0) }, "the child without the override inherits");
        assert!((p.at(0.5) - 70.0).abs() < 1e-5 && (p.at(2.0) - 60.0).abs() < 1e-5);
        assert_eq!(bank.priority_of(5), Priority { base: 30.0, distance_offset: None }, "the top node's own values");
        assert_eq!(bank.priority_of(999), Priority::default());
    }

    /// The slot table picks the dry-volume and LPF curves by role, not by file order.
    #[test]
    fn attenuation_slots_select_curves_by_role() {
        let att = Attenuation { cone: None, curves: vec![vec![pt(0.0, 0.0), pt(100.0, 100.0)], vec![pt(0.0, 0.0), pt(100.0, -6.0)]], slots: [1, 0xFF, 0xFF, 0, 0xFF, 0xFF, 0xFF], scalings: vec![0, 2] };
        assert_eq!(att.volume_curve().unwrap()[1].y, -6.0);
        assert_eq!(att.lpf_curve().unwrap()[1].y, 100.0);
        let legacy = Attenuation { cone: None, curves: vec![vec![pt(0.0, -3.0)]], ..Default::default() };
        assert_eq!(legacy.volume_curve().unwrap()[0].y, -3.0);
        assert!(legacy.lpf_curve().is_none());
    }

    /// Loops, ancestry and event actions as HL's spell banks use them: `accio_cast`'s reel loop
    /// (`Loop` 0 = forever) under a mixer, a cast event that plays it and stops the prep whoosh on
    /// every object 200 ms long, and a flight loop that stops itself on its own object after 4 s.
    #[test]
    fn spell_bank_loops_stops_and_delays() {
        let act = |t: u16, target: u32, props: Vec<(u8, u32)>| Obj::EventAction(EventAction { action_type: t, target, group: 0, value: 0, props });
        let bank = bank_with(vec![
            (10, Obj::ActorMixer(ActorMixer { base: node(0, vec![], 0), children: vec![30, 31] })),
            (30, Obj::Sound(Sound { stream_type: 0, source_id: 1, base: node(10, vec![(PROP_LOOP, 0)], 0) })),
            (31, Obj::Sound(Sound { stream_type: 0, source_id: 2, base: node(10, vec![(PROP_LOOP, 1)], 0) })),
            (32, Obj::Sound(Sound { stream_type: 0, source_id: 3, base: node(10, vec![], 0) })),
            (100, act(0x0403, 30, vec![])),
            (101, act(0x0102, 31, vec![(ACTION_PROP_TRANSITION, 200)])),
            (102, act(0x0103, 30, vec![(ACTION_PROP_DELAY, 4000)])),
            (200, Obj::Event(Event { actions: vec![100, 101, 102] })),
        ]);
        assert_eq!(bank.sound_loop(30), Some(0), "forever");
        assert_eq!(bank.sound_loop(31), None, "Loop 1 = once");
        assert_eq!(bank.sound_loop(32), None);
        assert_eq!(bank.ancestry(30), vec![30, 10]);
        let a = bank.event_actions(200);
        assert_eq!(a.len(), 3);
        assert!(a[0].is_play() && !a[0].is_stop());
        assert!(a[1].is_stop() && !a[1].on_own_object() && a[1].transition_ms() == 200 && a[1].delay_ms() == 0);
        assert!(a[2].is_stop() && a[2].on_own_object() && a[2].delay_ms() == 4000);
        assert!(bank.event_actions(30).is_empty());
    }
}
