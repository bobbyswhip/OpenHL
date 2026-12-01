//! Level-placed VFX layer (research missing-content #1): `vfx.json` next to a detail-like tier's
//! `decals.json`, listing HL's `NiagaraComponent`s, Cascade `ParticleSystemComponent`s and WorldFX
//! presets (`DT_WorldFXPreset_*` rows: fireflies, bees, pollen, dust, waterfall mist, bird swarms)
//! placed in the tier's levels ([`crate::decode::level::Gatherer::gather_vfx`]). The client
//! (`client::world::levelfx`) streams and plays them through HL's own Niagara runtime and the
//! Cascade simulation (`crate::cascade`).
//!
//! - **Lazy side layer**: written by [`RtWorld::ensure_level_vfx`] whenever a detail-like tier is
//!   requested and its `vfx.json` is missing or older than [`LEVEL_VFX_VERSION`]. Only the VFX
//!   components are read (no meshes, materials or textures), so a bump re-exports this layer
//!   alone, never the tier.
//! - Every Niagara record's system lands in the client's spell library on demand (the systems are
//!   HL's packages, read from the install; nothing else is exported for them).
//!
//! vfx.json (format 1):
//! ```text
//! { format, version, counts {niagara, cascade},
//!   vfx: [{ k: "niagara"|"cascade", s: system package path,
//!           t: [glTF x y z, qx qy qz qw, sx sy sz] (as decals.json), q: UE world quat [x y z w],
//!           c: cull distance m (0 = none), r?: WorldFX rule, p?: "<table>:<row>",
//!           u?: {"User.X": [f32...]} (Niagara) | {"SpawnScale": [f32...]} (Cascade instance
//!               parameters, `decode::level::cascade_params`),
//!           a: owner actor class, o?: its objects-layer family, src,
//!           -- ambient trigger volumes (`k: "volume"`, `decode::level::VfxVolume`) also carry --
//!           vk: "niagara"|"cascade" (the system's kind), b: the Box's unscaled half extent
//!           [x y z] (UE cm, local axes; `t`/`q` are the Box component's transform, scale
//!           included), off: Offset Amount (s), au?: Wwise play events }] }
//! ```
//!
//! Volume records use their own `k` so a client that predates them never plays them as placed
//! effects (it lists an unknown kind and moves on).

use std::path::Path;

use anyhow::Result;
use serde_json::{Value, json};

use super::world::{RtWorld, tier_sources, write_atomic};
use crate::decode::level::{self, Options};
use crate::decode::math::{Xf, gl};

/// The layer file, next to `decals.json`.
pub const FILE: &str = "vfx.json";

/// Bump when what `vfx.json` holds changes: only this layer is rewritten (per tier, on its next
/// request). 1: Niagara / Cascade components and WorldFX presets (rules, culling, initializers).
/// 2: Cascade instance parameters (`u`: the preset's `CascadeInstanceParameters`, the component's
/// `InstanceParameters`) for `crate::cascade`.
/// 3: HL's ambient trigger volumes (`BP_VFX_Trigger_Volume_C`: pollen, dust, flies, leaves around
/// the player), `k: "volume"` (`OPENHL_AMB_VOLUMES=0` leaves them out).
pub const LEVEL_VFX_VERSION: u64 = 3;

/// `OPENHL_LEVEL_VFX=0` leaves the layer out (export and client).
pub fn enabled() -> bool {
    !std::env::var("OPENHL_LEVEL_VFX").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

/// Tier kinds whose levels place VFX (the objects layer's tiers).
fn is_detail_like(tier: &str) -> bool {
    tier == "detail" || tier.starts_with("season_") || tier.starts_with("holiday_")
}

/// Logs instead of failing the tier (like `grass::ensure_logged`).
pub fn ensure_logged(w: &RtWorld, region: &str, tier: &str, dir: &Path) {
    if let Err(e) = w.ensure_level_vfx(region, tier, dir) {
        eprintln!("levelfx: {}: {e:#}", dir.display());
    }
}

/// The tier's objects-layer actors (`objects.json` ids `<level>:<actor>`) → their family: the
/// objects layer runs those actors itself (lit state, gameplay), so their components are marked.
fn object_families(dir: &Path) -> std::collections::HashMap<String, String> {
    let Some(j) = std::fs::read(dir.join("objects.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return Default::default() };
    j["objects"].as_array().into_iter().flatten().filter_map(|o| Some((o["id"].as_str()?.to_ascii_lowercase(), o["family"].as_str().unwrap_or("").to_owned()))).collect()
}

/// The owner actor id (`<level>:<actor>`) of a record's `source` (`<level>:<actor>.<component>`).
pub fn actor_id(source: &str) -> &str {
    source.rsplit_once('.').map_or(source, |(a, _)| a)
}

/// One record of the layer (see the module doc). `family`: the objects-layer family of its actor.
pub fn record_json(v: &level::LevelVfx, origin: crate::decode::math::D3, family: Option<&str>) -> Value {
    let mut j = json!({
        "k": if v.volume.is_some() { "volume" } else { v.kind },
        "s": v.system,
        "a": v.actor_class,
        "t": super::to_gl(&v.world, origin).to_vec(),
        "q": [gl::r(v.world.r.x, 6), gl::r(v.world.r.y, 6), gl::r(v.world.r.z, 6), gl::r(v.world.r.w, 6)],
        "c": gl::r(v.cull_m as f64, 2),
        "src": v.source,
    });
    if let Some(r) = &v.rule {
        j["r"] = json!(r);
    }
    if let Some(p) = &v.preset {
        j["p"] = json!(p);
    }
    if let Some(f) = family {
        j["o"] = json!(f);
    }
    if let Some(vol) = &v.volume {
        j["vk"] = json!(v.kind);
        j["b"] = json!([gl::r(vol.extent.x, 2), gl::r(vol.extent.y, 2), gl::r(vol.extent.z, 2)]);
        j["off"] = json!(vol.offset_s);
        if !vol.audio.is_empty() {
            j["au"] = json!(vol.audio);
        }
    }
    if !v.user.is_empty() {
        j["u"] = Value::Object(v.user.iter().map(|(n, x)| (n.clone(), json!(x.iter().map(|f| if f.is_finite() { json!(f) } else { json!(f.to_bits()) }).collect::<Vec<_>>()))).collect());
    }
    j
}

/// Whether `vfx.json` in `dir` is current.
fn current(dir: &Path) -> bool {
    std::fs::read(dir.join(FILE)).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|j| j["version"].as_u64()) == Some(LEVEL_VFX_VERSION)
}

impl RtWorld {
    /// See the module doc. Returns whether the layer was written.
    pub fn ensure_level_vfx(&self, region: &str, tier: &str, dir: &Path) -> Result<bool> {
        if !enabled() || !is_detail_like(tier) || current(dir) {
            return Ok(false);
        }
        let Some(r) = self.index.region(region) else { return Ok(false) };
        let Some(sources) = tier_sources(r, tier) else { return Ok(false) };
        let t0 = std::time::Instant::now();
        let p = &*self.provider;
        let mut g = level::Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: self.origin, no_placement: false });
        g.streamer_hints = self.index.hints();
        // The tier's own placement rules (`RtWorld::ensure_tier`): town sets / meals at their
        // set's placement, holiday decorations at their sibling level's.
        if (r.kind.starts_with("town") || r.kind == "meal")
            && let Some((t, q, s)) = r.streaming.first().and_then(|s| s.placement)
        {
            let x = Xf { t: crate::decode::math::D3::new(t[0], t[1], t[2]), r: crate::decode::math::DQ::new(q[0], q[1], q[2], q[3]), s: crate::decode::math::D3::new(s[0], s[1], s[2]) };
            for l in r.detail.iter().chain(&r.proxy).chain(&r.proxy_lod2) {
                g.set_placement(l, x);
            }
        }
        for s in &sources {
            if let Some(sib) = self.index.placement_like.get(&s.to_lowercase()) {
                let x = g.resolve_placement(sib, 0);
                g.set_placement(s, x);
            }
        }
        for s in sources.iter().filter(|s| !s.starts_with(crate::worldindex::FAR_FOLIAGE_SOURCE)) {
            g.gather_vfx(s);
        }
        let n = |k: &str| g.out.vfx.iter().filter(|v| v.kind == k && v.volume.is_none()).count();
        let vol = g.out.vfx.iter().filter(|v| v.volume.is_some()).count();
        let counts = json!({"niagara": n("niagara"), "cascade": n("cascade"), "volume": vol});
        let families = object_families(dir);
        let list: Vec<Value> = g.out.vfx.iter().map(|v| record_json(v, self.origin, families.get(&actor_id(&v.source).to_ascii_lowercase()).map(String::as_str))).collect();
        std::fs::create_dir_all(dir)?;
        write_atomic(&dir.join(FILE), &serde_json::to_vec(&json!({"format": 1, "version": LEVEL_VFX_VERSION, "counts": counts, "skipped": g.out.skipped.iter().filter(|(k, _)| k.starts_with("vfx_")).collect::<std::collections::BTreeMap<_, _>>(), "vfx": list}))?)?;
        if !list.is_empty() {
            eprintln!("levelfx: {region}/{tier}: {} VFX ({counts}) in {:.0} ms", list.len(), t0.elapsed().as_secs_f64() * 1000.0);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::math::{D3, DQ};

    #[test]
    fn record_json_layout() {
        let v = level::LevelVfx {
            kind: "niagara",
            system: "/Game/VFX/Niagara/AmbientFX/VFX_NS_Fireflies".into(),
            world: Xf { t: D3::new(1100.0, 200.0, 300.0), r: DQ::IDENTITY, s: D3::ONE },
            preset: Some("DT_WorldFXPreset_HogwartsNorth:FireFlies".into()),
            rule: Some("OnlyNight".into()),
            cull_m: 30.0,
            user: vec![("User.Emit Radially".into(), vec![f32::from_bits(u32::MAX)])],
            source: "HN_AN_VFX:WFX_FireFlies3.WorldFXComponent".into(),
            actor_class: "WorldFXPresetActor".into(),
            volume: None,
        };
        let j = record_json(&v, D3::new(100.0, 0.0, 0.0), Some("vfx"));
        assert_eq!(j["o"], "vfx");
        assert_eq!(j["a"], "WorldFXPresetActor");
        assert_eq!(actor_id("HN_AN_VFX:WFX_FireFlies3.WorldFXComponent"), "HN_AN_VFX:WFX_FireFlies3");
        assert_eq!(j["k"], "niagara");
        assert_eq!(j["c"], 30.0);
        assert_eq!(j["r"], "OnlyNight");
        // glTF: x = UE x, y = UE z, z = UE y (metres, origin removed); see `export::to_gl`.
        let t: Vec<f64> = j["t"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        assert_eq!(t.len(), 10);
        assert!((t[0] - 10.0).abs() < 1e-6 && (t[1] - 3.0).abs() < 1e-6, "{t:?}");
        assert_eq!(j["q"].as_array().unwrap().len(), 4);
        // A NaN bit pattern (bool true) is stored as its bits, which JSON can hold.
        assert_eq!(j["u"]["User.Emit Radially"][0].as_u64(), Some(u32::MAX as u64));
        assert!(j.get("vk").is_none() && j.get("b").is_none(), "placed records carry no volume");
    }

    #[test]
    fn volume_record_layout() {
        let v = level::LevelVfx {
            kind: "niagara",
            system: "/Game/VFX/Niagara/AmbientFX/AmbientVolumeEffects/VFX_NS_AMB_Pollen".into(),
            world: Xf { t: D3::new(0.0, 0.0, 0.0), r: DQ::IDENTITY, s: D3::new(2.0, 1.0, 1.0) },
            preset: None,
            rule: None,
            cull_m: 0.0,
            user: vec![("User.Spawnrate".into(), vec![10.0])],
            source: "HN_AN_VFX:VFX_Trigger_Volume_Pollen.0".into(),
            actor_class: "BP_VFX_Trigger_Volume_C".into(),
            volume: Some(level::VfxVolume { extent: D3::new(1500.0, 2000.0, 200.0), offset_s: 1.0, audio: vec!["/Game/WWise/Events/Ambience/WorldFXs/VFX/Amb3D_VFX_Flies_Play".into()], index: 0 }),
        };
        let j = record_json(&v, D3::ZERO, None);
        assert_eq!(j["k"], "volume", "old clients must not play a volume as a placed effect");
        assert_eq!(j["vk"], "niagara");
        assert_eq!(j["b"], json!([1500.0, 2000.0, 200.0]));
        assert_eq!(j["off"], 1.0);
        assert_eq!(j["au"][0], "/Game/WWise/Events/Ambience/WorldFXs/VFX/Amb3D_VFX_Flies_Play");
        assert_eq!(j["u"]["User.Spawnrate"][0], 10.0);
    }
}
