//! HL's eye behaviour data (`/Game/Data/AimEyes/DA_*AimEyes`, class `AimEyesData`): the blink and
//! double-blink weight curves (`C_Blink`, `C_DoubleBlink`: RichCurves over the lid morph weight) and
//! the micro-look timing the idle/listening/speaking eye controller uses. The blink curves are read
//! straight from the install (nothing authored here); the client drives the head morph targets
//! `eye_blink_l/r` with them.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::{ObjRef, Object};

/// 2: glance weights, listening micro-look spacing and the conversation blink spacing.
pub const VERSION: u32 = 2;

/// One RichCurve key (cubic hermite with per-key tangents; weights ignored).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct Key {
    pub t: f32,
    pub v: f32,
    pub arrive: f32,
    pub leave: f32,
    /// `RCIM_Linear` / `RCIM_Constant` instead of cubic.
    pub mode: u8,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Curve {
    pub keys: Vec<Key>,
}

impl Curve {
    pub fn length(&self) -> f32 {
        self.keys.last().map_or(0.0, |k| k.t)
    }

    /// The curve's value at `t` (clamped to its first/last key).
    pub fn sample(&self, t: f32) -> f32 {
        let (Some(first), Some(last)) = (self.keys.first(), self.keys.last()) else { return 0.0 };
        if t <= first.t {
            return first.v;
        }
        if t >= last.t {
            return last.v;
        }
        let i = self.keys.partition_point(|k| k.t <= t).saturating_sub(1);
        let (a, b) = (self.keys[i], self.keys[i + 1]);
        let dt = (b.t - a.t).max(1e-6);
        let u = (t - a.t) / dt;
        match a.mode {
            1 => a.v,                      // constant
            2 => a.v + (b.v - a.v) * u,    // linear
            _ => {
                let (u2, u3) = (u * u, u * u * u);
                let (m0, m1) = (a.leave * dt, b.arrive * dt);
                (2.0 * u3 - 3.0 * u2 + 1.0) * a.v + (u3 - 2.0 * u2 + u) * m0 + (-2.0 * u3 + 3.0 * u2) * b.v + (u3 - u2) * m1
            }
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct AimEyes {
    pub version: u32,
    pub blink: Curve,
    pub double_blink: Curve,
    /// Seconds between micro-looks while idle (`DA_IdleAimEyes`).
    pub micro_look_s: [f32; 2],
    /// Seconds before the first central focus while speaking (`DA_SpeakingAimEyes`).
    pub speaking_focus_s: [f32; 2],
    pub central_focus_weight: f32,
    /// `DA_IdleAimEyes`' weights of the off-centre glances, in HL's own (NLP eye-accessing) terms:
    /// `[InternalMemory, AuditoryMemory, EmotionalMemory, VisualConstruction, AuditoryConstruction,
    /// BodySensationRecall, Smell, Taste]` (0.08, then 0.01 each). See [`GLANCES`].
    #[serde(default)]
    pub glance_weights: [f32; 8],
    /// Seconds between micro-looks while listening (`DA_ListeningAimEyes`: 10 s).
    #[serde(default)]
    pub listening_micro_look_s: [f32; 2],
    /// Seconds between blinks (`DA_IdleAimEyes_Conv.Min/MaxTimeBetweenBlinks`: 2-5 s; the only
    /// AimEyes asset that sets them, the others keep the native default).
    #[serde(default)]
    pub blink_gap_s: [f32; 2],
}

/// The glance weight properties of an `AimEyesData`, in [`AimEyes::glance_weights`] order.
pub const GLANCES: [&str; 8] = [
    "InternalMemoryWeight",
    "AuditoryMemoryWeight",
    "EmotionalMemoryWeight",
    "VisualConstructionWeight",
    "AuditoryConstructionWeight",
    "BodySensationRecallWeight",
    "SmellWeight",
    "TasteWeight",
];

fn curve_of(p: &Provider, o: &Object, name: &str) -> Option<Curve> {
    let st = o.props.strukt(name)?;
    let r = o.resolve(p, st.object("ExternalCurve")?);
    let co = Object::load_ref(p, r).ok()?;
    let keys = co.props.strukt("FloatCurve")?.array("Keys")?;
    let mut out = Curve::default();
    for k in keys.iter().filter_map(Value::as_struct) {
        let mode = match k.name("InterpMode") {
            Some(m) if m.ends_with("Constant") => 1,
            Some(m) if m.ends_with("Linear") => 2,
            _ => 0,
        };
        out.keys.push(Key { t: k.f32("Time")?, v: k.f32("Value")?, arrive: k.f32("ArriveTangent").unwrap_or(0.0), leave: k.f32("LeaveTangent").unwrap_or(0.0), mode });
    }
    (!out.keys.is_empty()).then_some(out)
}

fn load_da(p: &Provider, path: &str) -> Result<Object> {
    let h = p.header_by_path(path).with_context(|| format!("package {path}"))?;
    let i = h.main_export().context("no main export")?;
    Object::load_ref(p, ObjRef::Export { pkg: h.id, index: i as u32 })
}

fn pair(props: &Properties, a: &str, b: &str) -> Option<[f32; 2]> {
    Some([props.f32(a)?, props.f32(b)?])
}

/// Reads the AimEyes data assets.
pub fn scan(p: &Provider) -> Result<AimEyes> {
    let idle = load_da(p, "/Game/Data/AimEyes/DA_IdleAimEyes")?;
    let speaking = load_da(p, "/Game/Data/AimEyes/DA_SpeakingAimEyes")?;
    let listening = load_da(p, "/Game/Data/AimEyes/DA_ListeningAimEyes").ok();
    let conv = load_da(p, "/Game/Data/AimEyes/DA_IdleAimEyes_Conv").ok();
    let mut glance_weights = [0.0; 8];
    for (w, n) in glance_weights.iter_mut().zip(GLANCES) {
        *w = idle.props.f32(n).unwrap_or(0.0);
    }
    let blink = curve_of(p, &idle, "BlinkCurve").context("BlinkCurve")?;
    let double_blink = curve_of(p, &idle, "DoubleBlinkCurve").unwrap_or_default();
    Ok(AimEyes {
        version: VERSION,
        blink,
        double_blink,
        micro_look_s: pair(&idle.props, "MinTimeBetweenMicroLook", "MaxTimeBetweenMicroLook").unwrap_or([1.0, 2.0]),
        speaking_focus_s: pair(&speaking.props, "MinTimeForInitialCentralFocus", "MaxTimeForInitialCentralFocus").unwrap_or([3.0, 5.0]),
        central_focus_weight: idle.props.f32("CentralFocusWeight").unwrap_or(0.85),
        glance_weights,
        listening_micro_look_s: listening.and_then(|l| pair(&l.props, "MinTimeBetweenMicroLook", "MaxTimeBetweenMicroLook")).unwrap_or([10.0, 10.0]),
        blink_gap_s: conv.and_then(|c| pair(&c.props, "MinTimeBetweenBlinks", "MaxTimeBetweenBlinks")).unwrap_or([2.0, 5.0]),
    })
}

/// The cached read at `cache`, or a fresh one (written there).
pub fn load_or_scan(p: &Provider, cache: &Path) -> Result<AimEyes> {
    if let Some(a) = load_cached(cache) {
        return Ok(a);
    }
    let a = scan(p)?;
    if let Some(d) = cache.parent() {
        std::fs::create_dir_all(d).ok();
    }
    crate::cache::write_file_atomic(cache, &serde_json::to_vec(&a)?).with_context(|| format!("writing {}", cache.display()))?;
    Ok(a)
}

pub fn load_cached(cache: &Path) -> Option<AimEyes> {
    let a = serde_json::from_slice::<AimEyes>(&std::fs::read(cache).ok()?).ok()?;
    (a.version == VERSION).then_some(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hermite_hits_its_keys_and_clamps() {
        let c = Curve { keys: vec![Key { t: 0.0, v: 0.0, arrive: 0.0, leave: 0.0, mode: 0 }, Key { t: 1.0, v: 1.0, arrive: 0.0, leave: 0.0, mode: 0 }] };
        assert_eq!(c.sample(-1.0), 0.0);
        assert_eq!(c.sample(2.0), 1.0);
        assert!((c.sample(0.5) - 0.5).abs() < 1e-5);
        assert!((c.sample(0.0)).abs() < 1e-6 && (c.sample(1.0) - 1.0).abs() < 1e-6);
    }
}
