//! HL's own Niagara scalability (UE4.27 `UNiagaraEffectType` + per-system / per-emitter
//! overrides), resolved for one engine quality level (docs/design/spell-vfx.md §5).
//!
//! - **Platform sets** (`FNiagaraPlatformSet::QualityLevelMask`): bit `q` = quality level `q`
//!   (0 Low, 1 Medium, 2 High, 3 Epic, 4 Cinematic). HL stores some masks as negative numbers
//!   (`~bits`); only the low five bits matter. A set without a mask is active everywhere.
//! - **System settings** (`SystemScalabilitySettings`, first active entry wins, as
//!   `UNiagaraEffectType::GetActiveSystemScalabilitySettings`): distance cull (`MaxDistance`, cm),
//!   instance-count cull (`MaxInstances` per effect type) and the cull reaction.
//! - **Emitter settings** (`EmitterScalabilitySettings`, first active entry wins): the spawn-count
//!   scale fed to `Engine.<Emitter>.SpawnCountScale`, which HL's spawn modules multiply into
//!   their rates and bursts.
//! - **Overrides**: a system's `SystemScalabilityOverrides` (when `bOverrideScalabilitySettings`)
//!   and an emitter's `ScalabilityOverrides` replace the matching fields; an emitter whose own
//!   `Platforms` excludes the level is disabled.

use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::Object;

use super::asset::System;

/// UE's quality levels (`sg.EffectsQuality`).
pub const LOW: u32 = 0;
pub const MEDIUM: u32 = 1;
pub const HIGH: u32 = 2;
pub const EPIC: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CullReaction {
    /// Stop spawning and let what is alive finish (`Deactivate`).
    #[default]
    Deactivate,
    /// Kill the instance and its particles now (`DeactivateImmediate`).
    DeactivateImmediate,
    /// Stop while culled, start again when back in range (`DeactivateResume` /
    /// `DeactivateImmediateResume`).
    Resume,
}

/// System-level settings at one quality level.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemScalability {
    pub effect_type: Option<String>,
    /// Distance cull (UE cm), when enabled.
    pub max_distance: Option<f32>,
    /// At most this many live instances of the same effect type, when enabled.
    pub max_instances: Option<u32>,
    pub cull_reaction: CullReaction,
}

/// Emitter-level settings at one quality level.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EmitterScalability {
    pub enabled: bool,
    pub spawn_count_scale: f32,
}

impl Default for EmitterScalability {
    fn default() -> Self {
        EmitterScalability { enabled: true, spawn_count_scale: 1.0 }
    }
}

/// Whether a `FNiagaraPlatformSet` includes quality level `q`.
pub fn platform_active(set: Option<&Properties>, q: u32) -> bool {
    match set.and_then(|s| s.i32("QualityLevelMask")) {
        None => true,
        Some(mask) => (mask as u32) & (1 << q) != 0,
    }
}

fn first_active(arr: Option<&[Value]>, q: u32) -> Option<&Properties> {
    arr?.iter().filter_map(Value::as_struct).find(|s| platform_active(s.strukt("Platforms"), q))
}

fn reaction(name: Option<&str>) -> CullReaction {
    match name.map(|n| n.rsplit("::").next().unwrap_or(n)) {
        Some("DeactivateImmediate") => CullReaction::DeactivateImmediate,
        Some("DeactivateResume" | "DeactivateImmediateResume") => CullReaction::Resume,
        _ => CullReaction::Deactivate,
    }
}

fn apply_system(out: &mut SystemScalability, s: &Properties, only_overridden: bool) {
    let dist = !only_overridden || s.bool("bOverrideDistanceSettings").unwrap_or(false);
    let inst = !only_overridden || s.bool("bOverrideInstanceCountSettings").unwrap_or(false);
    if dist {
        out.max_distance = s.bool("bCullByDistance").unwrap_or(false).then(|| s.f32("MaxDistance").unwrap_or(0.0)).filter(|d| *d > 0.0);
    }
    if inst {
        out.max_instances = s.bool("bCullMaxInstanceCount").unwrap_or(false).then(|| s.i32("MaxInstances").unwrap_or(0).max(0) as u32).filter(|n| *n > 0);
    }
}

fn apply_emitter(out: &mut EmitterScalability, s: &Properties, only_overridden: bool) {
    if (!only_overridden || s.bool("bOverrideSpawnCountScale").unwrap_or(false)) && s.bool("bScaleSpawnCount").unwrap_or(false) {
        out.spawn_count_scale = s.f32("SpawnCountScale").unwrap_or(1.0).max(0.0);
    }
}

/// The effect type's own properties (`None` if the package can't be read).
pub fn load_effect_type(p: &Provider, path: &str) -> Option<Properties> {
    let path = path.split('.').next().unwrap_or(path);
    let h = p.header_by_path(path).ok()?;
    let i = h.main_export()?;
    Object::load(p, h, i).ok().map(|o| (*o.props).clone())
}

/// Resolves `sys`'s scalability at quality level `q`; `effect_type` = the loaded
/// [`load_effect_type`] of `sys.effect_type`.
pub fn resolve(sys: &System, effect_type: Option<&Properties>, q: u32) -> (SystemScalability, Vec<EmitterScalability>) {
    let mut s = SystemScalability { effect_type: sys.effect_type.clone(), ..Default::default() };
    let mut base_emitter = EmitterScalability::default();
    if let Some(et) = effect_type {
        s.cull_reaction = reaction(et.name("CullReaction"));
        if let Some(set) = first_active(et.strukt("SystemScalabilitySettings").and_then(|a| a.array("Settings")), q) {
            apply_system(&mut s, set, false);
        }
        if let Some(set) = first_active(et.strukt("EmitterScalabilitySettings").and_then(|a| a.array("Settings")), q) {
            apply_emitter(&mut base_emitter, set, false);
        }
    }
    if sys.props.bool("bOverrideScalabilitySettings").unwrap_or(false)
        && let Some(o) = first_active(sys.props.strukt("SystemScalabilityOverrides").and_then(|a| a.array("Overrides")), q)
    {
        apply_system(&mut s, o, true);
    }
    let emitters = sys
        .emitters
        .iter()
        .map(|e| {
            let mut out = base_emitter;
            out.enabled = platform_active(e.props.strukt("Platforms"), q);
            if let Some(o) = first_active(e.props.strukt("ScalabilityOverrides").and_then(|a| a.array("Overrides")), q) {
                apply_emitter(&mut out, o, true);
            }
            out
        })
        .collect();
    (s, emitters)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::props::Property;

    fn prop(name: &str, value: Value) -> Property {
        Property { name: name.into(), array_index: 0, value }
    }

    #[test]
    fn negative_masks_select_hl_tiers() {
        // HL's VFX_NET_Spell_Projectile emitter tiers: 1 / 2 / -28 / 31 → 0.125 / 0.25 / 0.5 / 1.
        let set = |m: i32| Properties(vec![prop("QualityLevelMask", Value::Int(m.into()))]);
        assert!(platform_active(Some(&set(-28)), HIGH));
        assert!(!platform_active(Some(&set(-28)), EPIC));
        assert!(!platform_active(Some(&set(-28)), MEDIUM));
        assert!(platform_active(Some(&set(-2)), EPIC) && !platform_active(Some(&set(-2)), LOW));
        assert!(platform_active(None, LOW));
    }
}
