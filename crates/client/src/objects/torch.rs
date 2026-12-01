//! HL torches placed unlit, lit by the player's Incendio (docs/design/castle-magic.md §3c).
//!
//! 131 `BP_Torch_C` actors have `bStartLit` false and every light at intensity 0: HL lights them at
//! runtime (the native `Torch` class' `IncendioComponent`, or a `BPI_Switch`). The server decides
//! (`server::collectibles`, family `torch`: the nearest unlit torch to an Incendio hit, shared and
//! persisted like a brazier) and replicates `InteractState.open` under the object's id; this module
//! gives the client side:
//! - at spawn, the torch's light gets HL's *lit* setup (below) but is gated to 0 (`NightFixture::gate`),
//!   so its flame emitter is hidden and the light is off, through the same switch the day/night
//!   fixtures use (`light::switch`);
//! - when the replicated state opens, the gate follows BP_Torch's `Lightswitch_Timeline` track
//!   `Intensity_Percent` (`CurveFloat_1`: cubic 0 -> 1 over 0.755 s; the timeline is
//!   `TL_LastKeyFrame`, so it ends at that key, not at its nominal 2.5 s length), which
//!   fades the light in and shows the flame (and the AnimatedLight flicker, HL's `WaveSpeed1/2`).
//!
//! **Lit setup.** `DT_TorchLF_DefaultSetup` is only the light-function setup (custom texture,
//! rotation, shadow toggles), not intensity; the lit values HL uses live on the placed lit torches
//! themselves. A torch's own light spec has intensity 0 when placed unlit, so the intensity,
//! temperature and radius are taken from the median of HL's placed LIT `BP_Torch_C` lights of the
//! same `Environment` (677 of them: [`ENV_SETUP`]), keeping the unlit torch's own colour / shadow /
//! day-night settings.

use bevy::prelude::*;
use lightyear::prelude::client::Remote;
use serde_json::Value;
use shared::net::{InteractState as NetState, WorldObjectId};

use super::{WorldObject, light::NightFixture};

/// `Lightswitch_Timeline`'s last key in `BP_Torch` (s; `TL_LastKeyFrame`).
const RAMP_SECS: f32 = 0.755_076_17;

/// BP_Torch `CurveFloat_1` (`Intensity_Percent`): one cubic segment from (0, 0) leaving with tangent
/// 0.3569437 to (0.75507617, 1) arriving with 3.4784453 (UE's non-weighted Hermite), held at 1 after.
fn intensity_percent(t: f32) -> f32 {
    let s = (t / RAMP_SECS).clamp(0.0, 1.0);
    let (m0, m1) = (0.356_943_7 * RAMP_SECS, 3.478_445_3 * RAMP_SECS);
    let (s2, s3) = (s * s, s * s * s);
    ((s3 - 2.0 * s2 + s) * m0 + (-2.0 * s3 + 3.0 * s2) + (s3 - s2) * m1).clamp(0.0, 1.0)
}

/// (EnvInt, candelas, kelvin, radius m): medians over HL's placed lit torches per `Environment`.
const ENV_SETUP: [(i64, f32, f32, f32); 6] = [(1, 8.0, 1850.0, 7.0), (2, 6.0, 2100.0, 4.5), (3, 6.0, 2100.0, 4.0), (4, 5.0, 2600.0, 6.0), (5, 8.0, 2100.0, 4.0), (6, 8.0, 1950.0, 4.0)];

/// On the root of a torch HL places unlit.
#[derive(Component, Debug)]
pub struct UnlitTorch {
    /// The server says it is lit.
    pub lit: bool,
    /// Seconds since it was lit (the ramp), `None` before.
    pub since: Option<f32>,
    /// Lit live (with the ramp): [`ignition_sound`] plays HL's ignition one-shot once.
    pub ignite_sfx: bool,
    /// The server's replicated state was seen unlit (so a later lit is live, not a late join).
    pub seen_unlit: bool,
}

/// A `BP_Torch_C` HL never lights at load (the same test the server uses).
pub fn is_unlit_torch(class: &str, params: &Value) -> bool {
    class == "BP_Torch_C"
        && params.pointer("/hl/bStartLit").and_then(Value::as_bool) == Some(false)
        && params.get("lights").and_then(Value::as_array).is_some_and(|l| !l.is_empty() && l.iter().all(|x| x.get("intensity").and_then(Value::as_f64).unwrap_or(0.0) == 0.0))
}

/// HL's lit light for an unlit torch: the instance's own light spec with the environment's lit
/// intensity (candelas), temperature and radius.
pub fn lit_spec(spec: &Value, params: &Value) -> Value {
    let env = params.pointer("/hl/EnvInt").and_then(Value::as_i64).unwrap_or(2);
    let (_, cd, k, r) = ENV_SETUP.iter().copied().find(|e| e.0 == env).unwrap_or(ENV_SETUP[1]);
    let mut s = spec.clone();
    if let Some(o) = s.as_object_mut() {
        o.insert("intensity".into(), cd.into());
        o.insert("units".into(), "Candelas".into());
        o.insert("temperature_k".into(), k.into());
        o.insert("radius_m".into(), r.into());
    }
    s
}

/// The light's flicker for a torch placed unlit: HL's AnimatedLight settings with `enabled` true
/// (the export carries false because the torch was unlit when read).
pub fn lit_flicker(flicker: Option<&Value>) -> Option<Value> {
    let mut f = flicker.cloned().unwrap_or_else(|| Value::Object(Default::default()));
    f.as_object_mut()?.insert("enabled".into(), true.into());
    Some(f)
}

/// Applies the server's lit state and ramps the gate (4 Hz granularity of `light::switch` downstream).
pub(super) fn drive(
    time: Res<Time>,
    server: Query<(&WorldObjectId, &NetState), With<Remote>>,
    mut torches: Query<(&WorldObject, &mut UnlitTorch, &mut NightFixture)>,
) {
    if torches.is_empty() {
        return;
    }
    let open: std::collections::HashSet<&str> = server.iter().filter(|(_, s)| s.open).map(|(id, _)| id.0.as_str()).collect();
    let closed: std::collections::HashSet<&str> = server.iter().filter(|(_, s)| !s.open).map(|(id, _)| id.0.as_str()).collect();
    let dt = time.delta_secs();
    for (obj, mut t, mut nf) in &mut torches {
        if !t.lit && !t.seen_unlit && closed.contains(obj.id.as_str()) {
            t.seen_unlit = true;
        }
        if !t.lit && open.contains(obj.id.as_str()) {
            t.lit = true;
            // Already lit when we first hear of it (a late joiner, a persisted torch, a torch streamed in
            // after it was lit): no ramp, no ignition sound. Live only if this client saw it unlit first.
            let live = t.seen_unlit;
            t.since = Some(if live { 0.0 } else { RAMP_SECS });
            t.ignite_sfx = live;
            info!("torch: {} lit", obj.id);
        }
        let Some(since) = t.since else { continue };
        let since = (since + dt).min(RAMP_SECS);
        t.since = Some(since);
        let g = intensity_percent(since);
        if (nf.gate - g).abs() > 1e-3 {
            nf.gate = g;
        }
    }
}

/// HL's torch ignition (`BP_Torch`'s `Ak_Light`: `Amb_3D_Torch_Light_OneShot`, bank `ambience_fire_akb`) at a
/// torch lit live. Only with the sfx plugin (`--no-sfx` has no `SfxEvent` messages).
pub(super) fn ignition_sound(mut torches: Query<(&mut UnlitTorch, &GlobalTransform)>, mut sfx: MessageWriter<crate::sfx::SfxEvent>) {
    for (mut t, gt) in &mut torches {
        if t.ignite_sfx {
            t.ignite_sfx = false;
            sfx.write(crate::sfx::SfxEvent::at(IGNITE_BANK, crate::sfx::SfxTarget::Named { keyword: "fire", name: IGNITE_EVENT }, gt.translation()));
        }
    }
}

/// `/Game/WWise/Events/Ambience/Fire/Amb_3D_Torch_Light_OneShot` lives in this bank (`event_where`).
const IGNITE_BANK: &str = "ambience_fire_akb";
const IGNITE_EVENT: &str = "Amb_3D_Torch_Light_OneShot";

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unlit_torches_are_recognised_and_get_their_environment_setup() {
        let p = json!({"hl": {"bStartLit": false, "EnvInt": 1}, "lights": [{"name": "PointLight", "intensity": 0.0, "units": "Unitless", "radius_m": 2.0}]});
        assert!(is_unlit_torch("BP_Torch_C", &p));
        assert!(!is_unlit_torch("BP_Lantern_C", &p));
        let lit = json!({"hl": {"bStartLit": false}, "lights": [{"intensity": 12.0}]});
        assert!(!is_unlit_torch("BP_Torch_C", &lit), "a torch with its own intensity is not 'unlit'");
        let s = lit_spec(&p["lights"][0], &p);
        assert_eq!(s["intensity"], 8.0);
        assert_eq!(s["units"], "Candelas");
        assert_eq!(s["radius_m"], 7.0);
        assert_eq!(lit_flicker(Some(&json!({"enabled": false, "wave_speed1": 3.5}))).unwrap()["enabled"], true);
    }

    /// The system initialises without a query access conflict.
    #[test]
    fn intensity_curve_matches_bp_torch() {
        assert_eq!(intensity_percent(0.0), 0.0);
        assert!((intensity_percent(RAMP_SECS) - 1.0).abs() < 1e-4);
        assert_eq!(intensity_percent(5.0), 1.0);
        // Slow start (leave tangent 0.36), fast finish (arrive 3.48): about 0.2 at half time.
        let mid = intensity_percent(RAMP_SECS * 0.5);
        assert!(mid > 0.12 && mid < 0.22, "{mid}");
        let mut last = 0.0;
        for i in 1..=20 {
            let v = intensity_percent(RAMP_SECS * i as f32 / 20.0);
            assert!(v >= last, "monotonic");
            last = v;
        }
    }

    #[test]
    fn drive_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(drive);
        s.initialize(&mut w);
        let mut s = IntoSystem::into_system(ignition_sound);
        s.initialize(&mut w);
    }
}
