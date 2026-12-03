//! Lip-sync hook (docs/design/M9-voice-chat.md §8): a talking player's voice level opens their
//! mouth. Drives the head's FACS morph targets by name — the same names M4c's lip-sync curves use
//! (`voice::drive_morphs`) — so an audio-driven viseme estimator can replace the level→jaw map
//! later without touching anything else.
//!
//! With the face arbiter on (`crate::face`, the default) the smoothed level goes to the head's
//! [`FaceLayers::talk`] layer instead: the arbiter plays HL's own generic talking performance
//! (`anim_facial_poses_talking_Noeyes`, its viseme poses turned into morphs through HL's pose table)
//! at that level, with a little plain jaw opening, so a talking player's mouth cycles through real
//! HL mouth shapes rather than only hinging open.

use std::collections::HashMap;

use bevy::{mesh::morph::MorphWeights, prelude::*};
use shared::combat::PlayerId;

use super::{VoiceChat, talking_level};
use crate::face::FaceLayers;
use crate::net::avatar::RemoteAvatar;

/// Morph targets that open the mouth, with how much of the "openness" each gets.
const MOUTH_MORPHS: &[(&str, f32)] = &[("jaw_drop_mid", 0.8), ("o_wide", 0.25)];

#[derive(Default)]
pub struct MouthState {
    /// Smoothed openness per avatar (attack ~30 ms, release ~120 ms).
    open: HashMap<Entity, f32>,
    /// Last openness written per avatar (skip writes while closed: no needless morph uploads).
    written: HashMap<Entity, f32>,
    /// Morph-weight entity → (index in its target list, share) for each of [`MOUTH_MORPHS`].
    slots: HashMap<Entity, Vec<(usize, f32)>>,
}

pub fn drive_mouths(
    vc: Res<VoiceChat>,
    time: Res<Time>,
    avatars: Query<(Entity, &RemoteAvatar)>,
    ids: Query<&PlayerId>,
    children: Query<&Children>,
    mut weights: Query<&mut MorphWeights>,
    mut layers: Query<&mut FaceLayers>,
    meshes: Query<&Mesh3d>,
    mesh_assets: Res<Assets<Mesh>>,
    mut st: Local<MouthState>,
) {
    let dt = time.delta_secs();
    let mut live = vec![];
    for (av, ra) in &avatars {
        live.push(av);
        let target = ids.get(ra.data).ok().and_then(|id| talking_level(&vc, id.0)).unwrap_or(0.0);
        let cur = st.open.entry(av).or_insert(0.0);
        let tau = if target > *cur { 0.03 } else { 0.12 };
        *cur += (target - *cur) * (1.0 - (-dt / tau).exp());
        if *cur < 0.002 {
            *cur = 0.0;
        }
        let open = *cur;
        if open == 0.0 && st.written.get(&av).copied().unwrap_or(0.0) == 0.0 {
            continue;
        }
        st.written.insert(av, open);
        for e in children.iter_descendants(av) {
            if !weights.contains(e) {
                continue;
            }
            if let Ok(mut l) = layers.get_mut(e) {
                l.talk = l.talk.max(open);
                continue;
            }
            if let std::collections::hash_map::Entry::Vacant(slot) = st.slots.entry(e) {
                let names = std::iter::once(e)
                    .chain(children.iter_descendants(e))
                    .filter_map(|c| meshes.get(c).ok())
                    .find_map(|m| mesh_assets.get(&m.0).and_then(|m| m.try_morph_target_names().ok().flatten().map(<[String]>::to_vec)))
                    .unwrap_or_default();
                if names.is_empty() {
                    continue; // mesh not loaded yet (or no morphs): try again next frame
                }
                let found = MOUTH_MORPHS.iter().filter_map(|(n, k)| names.iter().position(|x| x == n).map(|i| (i, *k))).collect();
                slot.insert(found);
            }
            let Ok(mut w) = weights.get_mut(e) else { continue };
            for &(i, k) in &st.slots[&e] {
                if let Some(x) = w.weights_mut().get_mut(i) {
                    *x = open * k;
                }
            }
        }
    }
    st.open.retain(|e, _| live.contains(e));
    st.written.retain(|e, _| live.contains(e));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `drive_mouths` (now also writing the face arbiter's layer) initialises in a World.
    #[test]
    fn drive_mouths_initialises() {
        let mut w = World::new();
        IntoSystem::into_system(drive_mouths).initialize(&mut w);
    }
}
