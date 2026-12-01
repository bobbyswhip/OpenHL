//! Skin joint upload trim (perffight, 2026-10-20).
//!
//! Bevy's `SkinUniforms` keeps every visible skinned mesh's joint matrices in one CPU staging
//! vector and `prepare_skins` uploads the *whole* vector every frame. The vector only ever grows
//! (`add_skin` resizes it to the highest allocation it has ever handed out; freeing a skin never
//! shrinks it), so after a castle visit (tens of NPCs, each with several skinned pieces) the
//! client kept uploading the castle's high-water mark of joints at the forest edge: perffight D2
//! (systrace) measured `prepare_skins` 0.12 ms/frame at the start of a session and 0.7 ms after
//! one castle round trip, at the same spot with the same camera, plus the matching
//! `write_buffer` staging copies and GPU copy.
//!
//! Here, after `extract_skins` each frame, the staging vector is cut back to the end of the
//! highest *live* skin (offset + its joint count), so the upload covers only what is drawn.
//! Nothing a live skin owns is touched; `add_skin` grows the vector again on demand. The GPU
//! buffers are unchanged (they still never shrink: VRAM, not per-frame work).
//!
//! `OPENHL_SKIN_TRIM=0` turns it off (stock Bevy: upload the high-water mark).

use bevy::{
    pbr::SkinUniforms,
    prelude::*,
    render::{Extract, ExtractSchedule, RenderApp, sync_world::MainEntity},
};

pub struct SkinTrimPlugin;

pub fn enabled() -> bool {
    std::env::var("OPENHL_SKIN_TRIM").map_or(true, |v| v.trim() != "0")
}

impl Plugin for SkinTrimPlugin {
    fn build(&self, app: &mut App) {
        if !enabled() {
            info!("skin trim off (OPENHL_SKIN_TRIM=0): the joint upload covers the high-water mark");
            return;
        }
        let Some(render_app) = app.get_sub_app_mut(RenderApp) else { return };
        render_app.add_systems(ExtractSchedule, trim_skin_staging.after(bevy::pbr::extract_skins));
    }
}

/// End (in joints) of the highest live skin: `offset + joints` over the live skins, with
/// `MAX_JOINTS` for a skin whose `SkinnedMesh` can't be read this frame (conservative).
pub fn live_end(skins: impl Iterator<Item = (u32, Option<usize>)>) -> usize {
    skins.map(|(offset, joints)| offset as usize + joints.unwrap_or(bevy::pbr::MAX_JOINTS)).max().unwrap_or(0)
}

fn trim_skin_staging(
    uniforms: Option<ResMut<SkinUniforms>>,
    skinned: Extract<Query<&bevy::mesh::skinning::SkinnedMesh>>,
    time: Extract<Res<Time<Real>>>,
    mut last_log: Local<f32>,
    mut cut: Local<(u64, u64)>,
) {
    let Some(mut uniforms) = uniforms else { return };
    let end = live_end(uniforms.all_skins().map(|e: &MainEntity| {
        let offset = uniforms.skin_index(*e).unwrap_or(0);
        (offset, skinned.get(e.id()).ok().map(|s| s.joints.len()))
    }));
    let len = uniforms.current_staging_buffer.len();
    if end < len {
        uniforms.current_staging_buffer.truncate(end);
        cut.0 += (len - end) as u64;
        cut.1 += 1;
    }
    let now = time.elapsed_secs();
    if now - *last_log >= 30.0 {
        *last_log = now;
        debug!("skin trim: {} live skins, upload {} joints ({} frames trimmed, {} joints cut in 30 s)", uniforms.all_skins().count(), uniforms.current_staging_buffer.len(), cut.1, cut.0);
        *cut = (0, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_end_is_the_highest_skin_end() {
        assert_eq!(live_end([].into_iter()), 0);
        assert_eq!(live_end([(0, Some(10)), (64, Some(30)), (16, Some(200))].into_iter()), 216);
        // Unknown joint count: assume a full MAX_JOINTS skin.
        assert_eq!(live_end([(100, None)].into_iter()), 100 + bevy::pbr::MAX_JOINTS);
    }

    /// The system's queries and resources initialise in a render-style World (overlapping-query
    /// rule, AGENT-RULES).
    #[test]
    fn system_initialises() {
        let mut world = World::new();
        world.insert_resource(bevy::render::MainWorld::default());
        let mut sys = IntoSystem::into_system(trim_skin_staging);
        sys.initialize(&mut world);
    }
}
