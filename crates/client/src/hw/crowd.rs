//! The tier's crowd budgets as `net::npcs` reads them (hardware-scaling.md; the NPC perf round's
//! knobs, living-npcs.md §8): how far NPCs are drawn and animated (`npc_draw_m`), how far they
//! cast shadows (`npc_shadow_m`), and how the animation-rate ladder scales (`npc_uro_scale`).
//!
//! Precedence, per knob: the env A/B override (`OPENHL_NPC_DRAW_M`, `OPENHL_NPC_SHADOW_M`,
//! `OPENHL_NPC_URO_SCALE`, parsed exactly as before) wins; else the active tier's
//! [`ScalingKnobs`]; else (no resource: tools, tests) High's. High's and Ultra's values are the
//! constants the client shipped with (40 m, 15 m, 1.0), so High and Ultra machines, and every
//! machine with `OPENHL_HW_KNOBS=0` (the knobs then stay at High), behave exactly as before;
//! Very Low and Low draw, shadow and animate fewer NPCs.

use std::sync::OnceLock;

use super::{ScalingKnobs, TierKnobs};
use crate::render::Quality;

/// One frame's crowd budgets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CrowdBudget {
    /// NPCs beyond this (m) are neither drawn nor animated.
    pub draw_m: f32,
    /// NPC shadow range (m, on screen).
    pub shadow_m: f32,
    /// Multiplies the animation-rate (URO) screen-size thresholds (> 1 = lower rates nearer).
    pub uro_scale: f32,
}

fn env_f32(key: &str, cell: &'static OnceLock<Option<f32>>) -> Option<f32> {
    *cell.get_or_init(|| std::env::var(key).ok().and_then(|v| v.parse().ok()))
}

/// `OPENHL_NPC_DRAW_M`, when set.
pub fn env_draw_m() -> Option<f32> {
    static V: OnceLock<Option<f32>> = OnceLock::new();
    env_f32("OPENHL_NPC_DRAW_M", &V)
}

/// `OPENHL_NPC_SHADOW_M`, when set.
pub fn env_shadow_m() -> Option<f32> {
    static V: OnceLock<Option<f32>> = OnceLock::new();
    env_f32("OPENHL_NPC_SHADOW_M", &V)
}

/// `OPENHL_NPC_URO_SCALE`, when set and positive.
pub fn env_uro_scale() -> Option<f32> {
    static V: OnceLock<Option<f32>> = OnceLock::new();
    env_f32("OPENHL_NPC_URO_SCALE", &V).filter(|k| *k > 0.0)
}

impl CrowdBudget {
    /// The tier's budgets, before env overrides.
    pub fn of(k: &TierKnobs) -> Self {
        CrowdBudget { draw_m: k.npc_draw_m, shadow_m: k.npc_shadow_m, uro_scale: if k.npc_uro_scale > 0.0 { k.npc_uro_scale } else { 1.0 } }
    }

    /// What `net::npcs` uses this frame: env override, else the active tier, else High.
    pub fn current(knobs: Option<&ScalingKnobs>) -> Self {
        let tier = match knobs {
            Some(k) => Self::of(&k.0),
            None => Self::of(&TierKnobs::for_quality(Quality::High)),
        };
        CrowdBudget {
            draw_m: env_draw_m().unwrap_or(tier.draw_m),
            shadow_m: env_shadow_m().unwrap_or(tier.shadow_m),
            uro_scale: env_uro_scale().unwrap_or(tier.uro_scale),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIPPED: CrowdBudget = CrowdBudget { draw_m: 40.0, shadow_m: 15.0, uro_scale: 1.0 };

    #[test]
    fn high_and_ultra_are_the_shipped_crowd() {
        // net::npcs' constants before the knobs were wired: NPC_DRAW_M 40, NPC_SHADOW_M 15, URO 1.0.
        for q in [Quality::High, Quality::Ultra] {
            assert_eq!(CrowdBudget::of(&TierKnobs::for_quality(q)), SHIPPED, "{q:?}");
        }
        assert_eq!(CrowdBudget::of(&ScalingKnobs::default().0), SHIPPED);
    }

    #[test]
    fn low_tiers_cut_the_crowd() {
        for q in [Quality::VeryLow, Quality::Low] {
            let b = CrowdBudget::of(&TierKnobs::for_quality(q));
            assert!(b.draw_m < SHIPPED.draw_m && b.shadow_m < SHIPPED.shadow_m && b.uro_scale > SHIPPED.uro_scale, "{q:?}: {b:?}");
        }
        let m = CrowdBudget::of(&TierKnobs::for_quality(Quality::Medium));
        assert!(m.draw_m <= SHIPPED.draw_m && m.shadow_m <= SHIPPED.shadow_m && m.uro_scale >= SHIPPED.uro_scale, "{m:?}");
    }
}
