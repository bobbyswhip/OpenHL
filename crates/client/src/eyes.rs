//! Eye blinks (polish ledger item 5): every head with HL's lid morph targets (`eye_blink_l/r`, the
//! same FACS set the lip-sync drives) blinks with HL's own blink / double-blink weight curves
//! (`/Game/Data/AimEyes/C_Blink`, `C_DoubleBlink`, read by `hlassets::export::aimeyes`). Applies to
//! the local avatar, remote players and NPCs alike (anything with `MorphWeights` over a head mesh).
//!
//! The spacing between blinks is HL's `DA_IdleAimEyes_Conv.Min/MaxTimeBetweenBlinks` (2-5 s, the
//! only AimEyes asset that sets it; read into `AimEyes::blink_gap_s`), with about one blink in six
//! doubled. Before 2026-10-27 it was our own 2.5-6.5 s (`OPENHL_EYE_AIM=0` keeps that). Heads farther than
//! [`NEAR_M`] from the camera do not blink (nobody can see it; the weight is released). Cost: a
//! per-head timer and, only while a blink plays (~0.3 s in 4 s), two morph weights written.
//! With the face arbiter on (`crate::face`, the default) the blink is handed to it as the head's
//! [`FaceLayers::blink`] layer (it closes the lids over every other face layer) instead of being
//! written to the weights here. `OPENHL_BLINK=0` disables.

use std::collections::HashMap;
use std::sync::{Mutex, mpsc};

use bevy::{mesh::morph::MorphWeights, prelude::*};
use hlassets::export::aimeyes::AimEyes;

use crate::face::FaceLayers;

/// Heads farther than this (m) from the camera keep their eyes open.
const NEAR_M: f32 = 35.0;
const BLINK_GAP_S: [f32; 2] = [2.5, 6.5];

pub fn plugin(app: &mut App) {
    if std::env::var("OPENHL_BLINK").is_ok_and(|v| v == "0") {
        return;
    }
    app.add_systems(PostUpdate, blink.after(bevy::app::AnimationSystems).before(bevy::transform::TransformSystems::Propagate).before(crate::face::FaceSet::Compose));
}

struct Head {
    l: usize,
    r: usize,
    next: f32,
    /// Start time of the blink playing now, and whether a second one follows it.
    playing: Option<(f32, bool)>,
    open: bool,
    /// The weight this system last wrote (a different value found later was written by someone else).
    last: f32,
}

#[derive(Default)]
pub struct State {
    started: bool,
    rx: Option<Mutex<mpsc::Receiver<Option<AimEyes>>>>,
    data: Option<AimEyes>,
    heads: HashMap<Entity, Head>,
    /// Entities with no blink morphs (re-checked every few seconds: their mesh may still be loading).
    none: HashMap<Entity, f32>,
    seed: u32,
}

/// HL's blink spacing (s), or ours when the data lacks it or `OPENHL_EYE_AIM=0`.
fn blink_gap(a: &AimEyes) -> [f32; 2] {
    let g = a.blink_gap_s;
    if crate::face::bones::eye_aim() && g[0] > 0.5 && g[1] >= g[0] { g } else { BLINK_GAP_S }
}

fn rand01(seed: &mut u32) -> f32 {
    *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
    (*seed >> 8) as f32 / (1u32 << 24) as f32
}

fn spawn_loader(st: &mut State) {
    st.started = true;
    let (tx, rx) = mpsc::channel();
    st.rx = Some(Mutex::new(rx));
    std::thread::spawn(move || {
        let run = || -> anyhow::Result<AimEyes> {
            let install = hlassets::locate::find_install()?;
            let rt = hlassets::export::world::rt_dir(&hlassets::locate::cache_dir(&install.build_id)?)?;
            let cache = rt.join("aimeyes.json");
            if let Some(a) = hlassets::export::aimeyes::load_cached(&cache) {
                return Ok(a);
            }
            let p = hlassets::provider::Provider::for_install(&install)?;
            hlassets::export::aimeyes::load_or_scan(&p, &cache)
        };
        let _ = tx.send(run().map_err(|e| warn!("eyes: blink curves unavailable ({e:#})")).ok());
    });
}

#[allow(clippy::too_many_arguments)]
fn blink(
    time: Res<Time>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    children: Query<&Children>,
    meshes: Query<&Mesh3d>,
    mesh_assets: Res<Assets<Mesh>>,
    mut heads: Query<(Entity, &GlobalTransform, &mut MorphWeights, Option<&mut FaceLayers>)>,
    mut st: Local<State>,
) {
    if !st.started {
        spawn_loader(&mut st);
        st.seed = 0x9E37_79B9;
        return;
    }
    if let Some(rx) = &st.rx {
        let got = rx.lock().unwrap().try_recv();
        match got {
            Ok(d) => {
                if let Some(a) = &d {
                    info!("eyes: HL blink curve {} keys / {:.2} s, double {} keys / {:.2} s", a.blink.keys.len(), a.blink.length(), a.double_blink.keys.len(), a.double_blink.length());
                }
                st.data = d;
                st.rx = None;
            }
            Err(mpsc::TryRecvError::Disconnected) => st.rx = None,
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }
    let Some(data) = st.data.clone() else { return };
    let Some(cam) = cams.iter().next().map(GlobalTransform::translation) else { return };
    let now = time.elapsed_secs();
    let st = &mut *st;
    let mut seen = 0usize;
    for (e, tf, mut w, mut layers) in &mut heads {
        seen += 1;
        let near = tf.translation().distance_squared(cam) < NEAR_M * NEAR_M;
        if !st.heads.contains_key(&e) {
            if !near || st.none.get(&e).is_some_and(|t| now < *t) {
                continue;
            }
            let names = std::iter::once(e)
                .chain(children.iter_descendants(e))
                .filter_map(|c| meshes.get(c).ok())
                .find_map(|m| mesh_assets.get(&m.0).and_then(|m| m.try_morph_target_names().ok().flatten().map(<[String]>::to_vec)))
                .unwrap_or_default();
            let (l, r) = (names.iter().position(|n| n == "eye_blink_l"), names.iter().position(|n| n == "eye_blink_r"));
            match (l, r) {
                (Some(l), Some(r)) => {
                    let next = now + BLINK_GAP_S[0] + rand01(&mut st.seed) * (BLINK_GAP_S[1] - BLINK_GAP_S[0]);
                    st.heads.insert(e, Head { l, r, next, playing: None, open: true, last: 0.0 });
                }
                _ => {
                    st.none.insert(e, now + 4.0);
                    continue;
                }
            }
        }
        let h = st.heads.get_mut(&e).unwrap();
        if !near {
            if !h.open && layers.is_none() {
                for i in [h.l, h.r] {
                    if let Some(x) = w.weights_mut().get_mut(i) {
                        *x = 0.0;
                    }
                }
                h.open = true;
            }
            h.playing = None;
            continue;
        }
        let gap = blink_gap(&data);
        if h.playing.is_none() && now >= h.next {
            h.playing = Some((now, rand01(&mut st.seed) < 0.16));
        }
        let Some((t0, double)) = h.playing else { continue };
        // HL's own curves: C_Blink, or C_DoubleBlink (both blinks are inside that curve).
        let curve = if double && !data.double_blink.keys.is_empty() { &data.double_blink } else { &data.blink };
        let t = now - t0;
        let v = if t < curve.length().max(0.05) {
            curve.sample(t)
        } else {
            h.playing = None;
            h.next = now + gap[0] + rand01(&mut st.seed) * (gap[1] - gap[0]);
            0.0
        };
        let v = v.clamp(0.0, 1.0);
        h.open = v == 0.0;
        // The face arbiter composes it over the other layers.
        if let Some(l) = layers.as_deref_mut() {
            l.blink = l.blink.max(v);
            continue;
        }
        // A speaking line's own lid curve (a weight someone else wrote) wins when it is more closed.
        for i in [h.l, h.r] {
            if let Some(x) = w.weights_mut().get_mut(i) {
                let ext = if (*x - h.last).abs() > 1e-3 { *x } else { 0.0 };
                *x = ext.max(v);
            }
        }
        h.last = v;
    }
    if seen == 0 {
        st.heads.clear();
    } else if now.fract() < 0.02 {
        // Drop state of heads that no longer exist.
        let live: std::collections::HashSet<Entity> = heads.iter().map(|(e, ..)| e).collect();
        st.heads.retain(|e, _| live.contains(e));
        st.none.retain(|e, _| live.contains(e));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rand_is_in_unit_range() {
        let mut s = 7;
        for _ in 0..1000 {
            let r = rand01(&mut s);
            assert!((0.0..1.0).contains(&r));
        }
    }
}
