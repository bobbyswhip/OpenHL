//! Data-driven animation state machine (ARCHITECTURE §5/§5a, M2-courtyard §4).
//!
//! One `assets/animsets/<type>.ron` per creature type (biped, hippogriff, ...)
//! lists clips, states and transitions; nothing here knows about humans.
//!
//! Usage (the app owner wires this; the viewer is the reference):
//! ```ignore
//! let anim = anim::register_sources(&mut app, &["biped"])?; // before DefaultPlugins
//! app.add_plugins(DefaultPlugins).add_plugins(anim);
//! commands.spawn((WorldAssetRoot(scene), AnimSet::new("biped"), Locomotion::default()));
//! // the controller writes `Locomotion` every tick; the machine does the rest.
//! ```
//!
//! How it runs:
//! - At load each set's clips are re-keyed by joint NAME ([`retarget::bone_id`]),
//!   the root bone's horizontal translation is stripped (the controller moves
//!   the body), and each loop's reference speed is measured from that root
//!   travel and logged.
//! - One `AnimationGraph` per SET (not per character): a flat blend root with
//!   one clip node per (state, clip). Graph node weights stay 1; every character
//!   drives its own `AnimationPlayer` by setting each node's weight and seek time
//!   each frame (all nodes are started paused, so Bevy never advances time on
//!   its own and weight-0 nodes cost nothing in evaluation).
//! - `drive` does no heap allocation per frame: the crossfade list is a small
//!   pre-reserved Vec and the set data is read-only.
//!
//! Scaling notes (many characters): the graph and clips are already shared per
//! set; the remaining per-character cost is Bevy's per-bone evaluation. Later:
//! evaluate far characters at a reduced rate (skip `drive` + freeze the player's
//! targets every N frames), and share one evaluated pose between NPCs that are
//! in the same state at the same phase (crowd instancing).

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments)]

mod clipmem;
pub mod def;
pub mod demo;
mod health;
pub mod retarget;
mod runtime;

use std::path::PathBuf;

use anyhow::{Context, bail};
use bevy::{asset::io::AssetSourceBuilder, prelude::*};

pub use runtime::{AnimLibrary, AnimSm};

/// A per-character animation clock rate (on the entity with the [`AnimSm`]): the state machine
/// and its overlays advance `dt × 0.0..` per frame. HL's `CharacterTimeDilation` (Arresto
/// Momentum's 0.02, `spellvfx::present`). Absent = 1.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct AnimTimeScale(pub f32);
pub(crate) use runtime::{OverlayState, take_machine_ns};

/// npcperf in-session A/B (`OPENHL_NPCPERF_AB=<s>`, `net::npcs::npcperf_ab`): while set, the NPC
/// pose and shadow paths behave as before the 2026-10-11 perf round (look-at and robe cloth joints
/// written every frame, off-screen NPCs cast shadows and stay unfrozen out to the shadow range).
pub(crate) static NPC_PERF_OLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn npc_perf_old() -> bool {
    NPC_PERF_OLD.load(std::sync::atomic::Ordering::Relaxed)
}

/// M4c voices: the `AnimationGraph` mask group carrying a set's facial bones (see `AnimSetDef::face_bones`).
/// Every body-state clip node is masked off this group at compile time, so it is free for the voice
/// module's additive lip-sync layer (`crate::voice`) to claim exclusively.
pub const FACE_MASK_GROUP: u32 = 0;

/// Movement input the state machine reads; written by the character controller
/// (`shared::MovementPlugin`) or, for remote characters, by replication.
pub use shared::Locomotion;

/// M6: requests for the set's `overlays` (casts, Protego, hit reactions, KO) on
/// an entity with [`AnimSet`]. `play` starts a one-shot (taken when started);
/// `hold` keeps an overlay up (looping, or frozen on its last frame) until it is
/// cleared, then it fades out.
#[derive(Component, Clone, Debug, Default, PartialEq, Eq)]
pub struct AnimOverlay {
    pub play: Option<String>,
    pub hold: Option<String>,
}

/// Start the next overlay this far (s) into its clip, once (late joiners of a world-event vignette). Put it on the same
/// entity as [`AnimOverlay`] in the same frame as the change that starts the overlay; the machine removes it after use.
#[derive(Component, Clone, Copy, Debug, Default, PartialEq)]
pub struct OverlaySeek(pub f32);

/// Where a newly held overlay starts in its clip, in seconds wrapped by the clip's span, blending in
/// as usual (unlike [`OverlaySeek`], it stays on the entity and only applies to `hold` changes).
/// NPCs set it from the shared ambient clock (`net::npcs::task_overlays`), so the members of one HL
/// group conversation play their slot clips in step and every client shows the same moment.
#[derive(Component, Clone, Copy, Debug, Default, PartialEq)]
pub struct OverlayPhase(pub f64);

/// Selects the animation set for a character. Put it on the entity whose
/// descendants include the rig (e.g. the entity with the character's
/// `WorldAssetRoot`); the machine adds the `AnimationPlayer` there.
#[derive(Component, Clone, Debug, PartialEq, Eq)]
pub struct AnimSet(pub String);

impl AnimSet {
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }
}

/// Registers one asset source per clip directory of the given sets (names like
/// `biped`, or paths to `.ron` files). Must run before `DefaultPlugins`; add
/// the returned plugin after them.
pub fn register_sources(app: &mut App, sets: &[&str]) -> anyhow::Result<AnimStateMachinePlugin> {
    let loaded = sets.iter().map(|s| prepare(s)).collect::<anyhow::Result<Vec<_>>>()?;
    Ok(register_prepared(app, loaded))
}

/// M4b: like [`register_sources`] for the `required` sets, plus every `optional` set that
/// loads (the creature sets: one whose clips aren't available is skipped with a warning, and
/// the creatures it animates stand still instead of the whole client failing to start).
///
/// rc164-mem3: the sets named in `on_demand` (a subset of `optional`: creature kinds) are loaded
/// when their first character appears and released some time after the last one is gone
/// (`runtime::gate_scenes`, `OPENHL_ANIM_ON_DEMAND=0` = all loaded at start as before).
pub fn register_sources_lenient(app: &mut App, required: &[&str], optional: &[&str], on_demand: &[&str]) -> anyhow::Result<AnimStateMachinePlugin> {
    let mut loaded = required.iter().map(|s| prepare(s)).collect::<anyhow::Result<Vec<_>>>()?;
    for s in optional {
        match prepare(s) {
            Ok(l) => loaded.push(l),
            Err(e) => warn!("animset {s} unavailable ({e:#}); its characters won't animate"),
        }
    }
    let mut plugin = register_prepared(app, loaded);
    plugin.on_demand = on_demand.iter().map(|s| s.to_string()).collect();
    Ok(plugin)
}

/// Loads a set's definition and makes sure its clips are on disk (natively decoded when possible).
fn prepare(s: &str) -> anyhow::Result<def::LoadedDef> {
    #[allow(unused_mut)]
    let mut loaded = def::load(s)?;
    // Phase 3 (docs/design/runtime-assets.md): the set's clips decoded natively, all or none.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let files: Vec<String> = loaded.def.clips.iter().map(|c| c.file.clone()).collect();
        loaded.clip_dir = crate::skel_native::prepare_clip_dir(&loaded.name, &loaded.clip_dir, &files, &loaded.def.skeleton);
    }
    if !loaded.clip_dir.is_dir() {
        bail!("animset {}: clip_dir not found: {}", loaded.name, loaded.clip_dir.display());
    }
    // rc95: a clip the install couldn't provide costs only the states that play it (with a warning),
    // not the whole set; the set still fails when what is left can't run (its initial state).
    let missing: Vec<String> = loaded.def.clips.iter().filter(|c| !loaded.clip_dir.join(&c.file).is_file()).map(|c| c.name.clone()).collect();
    if !missing.is_empty() {
        let files: Vec<String> = loaded.def.clips.iter().filter(|c| missing.contains(&c.name)).map(|c| c.file.clone()).collect();
        let states = def::drop_clips(&mut loaded.def, &missing).with_context(|| format!("animset {}: clips not found in {}: {}", loaded.name, loaded.clip_dir.display(), files.join(", ")))?;
        warn!("animset {}: {} clip(s) not found ({}); dropped with state(s) {}", loaded.name, files.len(), files.join(", "), states.join(", "));
    }
    for c in &loaded.def.clips {
        check_sidecar(&loaded.name, &loaded.def.skeleton, &loaded.clip_dir.join(&c.file))?;
    }
    Ok(loaded)
}

fn register_prepared(app: &mut App, sets: Vec<def::LoadedDef>) -> AnimStateMachinePlugin {
    let mut dirs: Vec<PathBuf> = vec![];
    let mut out = vec![];
    for loaded in sets {
        let idx = dirs.iter().position(|d| *d == loaded.clip_dir).unwrap_or_else(|| {
            dirs.push(loaded.clip_dir.clone());
            dirs.len() - 1
        });
        out.push((loaded, format!("animset{idx}")));
    }
    for (i, d) in dirs.iter().enumerate() {
        let name = format!("animset{i}");
        // (rc163-mem2: whole-file reads on native, `world::filesrc`; their clips' constant tracks
        // collapsed as they are read, `clipmem`.)
        #[cfg(not(target_arch = "wasm32"))]
        let source = {
            let n = name.clone();
            crate::world::filesrc::source_mapped(d, Some(std::sync::Arc::new(move |p: &std::path::Path, b: Vec<u8>| clipmem::on_read(&n, p, b))))
        };
        #[cfg(target_arch = "wasm32")]
        let source = AssetSourceBuilder::platform_default(&d.to_string_lossy(), None);
        app.register_asset_source(name, source);
    }
    AnimStateMachinePlugin { sets: out, on_demand: vec![] }
}

/// Errors if a clip's hlconv sidecar says it was converted for another skeleton
/// (clips only retarget by joint name within one skeleton family).
fn check_sidecar(set: &str, skeleton: &str, glb: &std::path::Path) -> anyhow::Result<()> {
    let json = glb.with_extension("json");
    let Ok(text) = std::fs::read_to_string(&json) else { return Ok(()) };
    let v: serde_json::Value = serde_json::from_str(&text).with_context(|| format!("sidecar {}", json.display()))?;
    match v.get("skeleton").and_then(|s| s.as_str()) {
        Some(sk) if sk != skeleton => bail!("animset {set}: {} is for skeleton {sk}, set says {skeleton}", glb.display()),
        _ => Ok(()),
    }
}

/// wasm32 (docs/design/web-client.md): like [`register_sources`], but for one set
/// whose `.ron` text is already in hand and whose clips live under an asset source
/// that's already registered (`source`, e.g. `"hlweb0"` — the same source the mesh
/// loads from, when the clips sit next to it, as the native viewer's own convention
/// puts them). No existence checks (the browser can't stat); a missing clip just
/// fails to load later with the normal asset-server error.
#[cfg(target_arch = "wasm32")]
pub fn register_sources_wasm(name: &str, ron_text: &str, source: &str) -> anyhow::Result<AnimStateMachinePlugin> {
    let loaded = def::load_from_text(name, ron_text, PathBuf::from(source))?;
    Ok(AnimStateMachinePlugin { sets: vec![(loaded, source.to_owned())], on_demand: vec![] })
}

/// Loads the registered sets, builds their graphs and drives every entity with
/// an [`AnimSet`]. Get it from [`register_sources`].
pub struct AnimStateMachinePlugin {
    sets: Vec<(def::LoadedDef, String)>,
    /// Names of the sets that load on demand (rc164-mem3).
    on_demand: Vec<String>,
}

impl Plugin for AnimStateMachinePlugin {
    fn build(&self, app: &mut App) {
        runtime::build(app, &self.sets, &self.on_demand);
        health::build(app);
    }
}
