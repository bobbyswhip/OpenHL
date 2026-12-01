//! HL's own effects for the enemy AI's 2026-10-15 behaviours (docs/design/enemies.md §17), keyed
//! off the replicated `CreatureState` (no new wire type):
//!
//! - **Apparate** (`CS_HIDDEN`): on the rising edge the body disapparates (HL `BP_SkinFX_Disapparate`:
//!   `VFX_NS_Apparate_Universal_Master_Lg_Out_V1` + `Spell_Apparate_Out`) and is hidden; on the
//!   falling edge it apparates at its new spot (`BP_SkinFX_Apparate`: the same system +
//!   `Spell_Apparate_In`) and shows again. The overlays (`apparate_out` / `apparate_in`) come from
//!   the action like any other.
//! - **Goblin mage buff** (`CS_BUFFED`): HL's `VFX_NS_Goblin_Corrupted_Buff_Target` rides the
//!   buffed goblin's head while it lasts (`BP_GoblinBase.NpcTimers.DamageBuff`), `..._TargetEnd`
//!   when it runs out.
//! - **Acromantula summon** (`ACTION_SUMMON`): `ABL_Spider_Attack_Summon`'s
//!   `VFX_NS_Wolf_Corruption_SkinGoo` on the spider.
//! - **Hatching** (a spiderling first seen with `ACTION_SPAWN`): `BP_EggSackA`'s burst
//!   (`VFX_NS_SpiderSackExplode` + `spider_goop_pop`).
//! - **Burrow** (a spider's `CS_HIDDEN`): HL's dig-in and burst sounds (`spider_burow_start`,
//!   `spider_grunt_burrow_attack_burst_Play`) instead of the apparate. Its dirt emitters
//!   (`VFX_NE_Spider_Burrow` / `_Surfcae`) are bare Niagara emitters, not systems: not played.
//!
//! `OPENHL_CREATURE_FX=0` turns all of it off (the body still hides while apparating).

use std::collections::HashMap;

use bevy::prelude::*;
use shared::enemy::{ACTION_SPAWN, ACTION_SUMMON, CS_BUFFED, CS_HIDDEN, Creature, CreatureState};

use super::creatures::CreatureVisual;

pub const APPARATE_FX: &str = "/Game/VFX/Particles/Magic/Apparition/VFX_NS_Apparate_Universal_Master_Lg_Out_V1";
pub const BUFF_FX: &str = "/Game/VFX/Enemies/Goblin_Cheiften/Goblin_Chieftain_Corrupted/VFX_NS_Goblin_Corrupted_Buff_Target";
pub const BUFF_END_FX: &str = "/Game/VFX/Enemies/Goblin_Cheiften/Goblin_Chieftain_Corrupted/VFX_NS_Goblin_Corrupted_Buff_TargetEnd";
pub const SUMMON_FX: &str = "/Game/VFX/Enemies/Wolf/VFX_NS_Wolf_Corruption_SkinGoo";
pub const HATCH_FX: &str = "/Game/VFX/Particles/Destruction/DST_BonesPiles/VFX_NS_SpiderSackExplode";
/// Niagara systems this module plays (loaded with the spell library, `spellvfx::EXTRA_SYSTEMS`).
pub const FX_SYSTEMS: &[&str] = &[APPARATE_FX, BUFF_FX, BUFF_END_FX, SUMMON_FX, HATCH_FX];

const APPARITION_BANK: &str = "spells_apparition_akb";
const SPIDER_BANK: &str = "enemies_spider_akb";

fn fx_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_CREATURE_FX").map_or(true, |v| v != "0"))
}

/// What this module last saw of one creature.
#[derive(Default)]
struct Seen {
    hidden: bool,
    buffed: bool,
    seq: Option<u8>,
    /// Where it last stood visibly (the disapparate plays there: the body's interpolation may
    /// already be sliding toward the landing).
    last_pos: Vec3,
    buff_fx: Vec<Entity>,
}

pub struct CreatureFxPlugin;

impl Plugin for CreatureFxPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, creature_fx.in_set(super::NetSet));
    }
}

/// The edges above, per creature visual.
fn creature_fx(
    mut commands: Commands,
    lib: Option<Res<crate::spellvfx::Library>>,
    mut sfx: MessageWriter<crate::sfx::SfxEvent>,
    visuals: Query<(Entity, &CreatureVisual, &GlobalTransform)>,
    states: Query<(&CreatureState, &Creature)>,
    names: Query<&Name>,
    children: Query<&Children>,
    mut seen: Local<HashMap<Entity, Seen>>,
) {
    let lib = lib.filter(|l| l.ready() && fx_on());
    let mut live = Vec::with_capacity(seen.len());
    for (v, cv, gt) in &visuals {
        let Ok((st, c)) = states.get(cv.data) else { continue };
        live.push(v);
        let pos = gt.translation();
        let first = !seen.contains_key(&v);
        let s = seen.entry(v).or_default();
        let hidden = st.flags & CS_HIDDEN != 0;
        if first {
            s.last_pos = pos;
            s.seq = Some(st.action_seq);
            // A hatchling: the egg sac bursts where it appears.
            if st.action == ACTION_SPAWN
                && let Some(lib) = lib.as_deref()
            {
                crate::spellvfx::play_system(&mut commands, lib, HATCH_FX, pos, Vec3::Y, None);
                sfx.write(crate::sfx::SfxEvent::at(SPIDER_BANK, crate::sfx::SfxTarget::Named { keyword: "spider", name: "spider_goop_pop" }, pos));
            }
        }
        // Apparate (a spider: burrow): hide between the two spots; HL's effect at each.
        if hidden != s.hidden {
            s.hidden = hidden;
            let at = if hidden { s.last_pos } else { pos };
            commands.entity(v).try_insert(if hidden { Visibility::Hidden } else { Visibility::Inherited });
            let spider = matches!(c.kind.as_str(), "spider" | "spiderling" | "acromantula");
            if !spider && let Some(lib) = lib.as_deref() {
                crate::spellvfx::play_system(&mut commands, lib, APPARATE_FX, at, Vec3::Y, None);
            }
            if fx_on() {
                let (bank, keyword, name) = match (spider, hidden) {
                    (true, true) => (SPIDER_BANK, "spider", "spider_burow_start"),
                    (true, false) => (SPIDER_BANK, "spider", "spider_grunt_burrow_attack_burst_Play"),
                    (false, true) => (APPARITION_BANK, "apparition", "Spell_Apparate_Out"),
                    (false, false) => (APPARITION_BANK, "apparition", "Spell_Apparate_In"),
                };
                sfx.write(crate::sfx::SfxEvent::at(bank, crate::sfx::SfxTarget::Named { keyword, name }, at));
            }
            debug!("creature fx: {} {} at ({:.1}, {:.1}, {:.1})", c.kind, if hidden { "disapparates" } else { "apparates" }, at.x, at.y, at.z);
        }
        if !hidden {
            s.last_pos = pos;
        }
        // A goblin mage's buff on this body: HL's loop on its head while it lasts.
        let buffed = st.flags & CS_BUFFED != 0;
        if buffed != s.buffed
            && let Some(lib) = lib.as_deref()
        {
            s.buffed = buffed;
            let head = children.iter_descendants(v).find(|d| names.get(*d).is_ok_and(|n| n.as_str().eq_ignore_ascii_case("head"))).unwrap_or(v);
            if buffed {
                s.buff_fx = crate::spellvfx::play_system(&mut commands, lib, BUFF_FX, pos + Vec3::Y * 1.2, Vec3::Y, Some(head)).effects;
            } else {
                for e in s.buff_fx.drain(..) {
                    commands.entity(e).try_insert(crate::spellvfx::StopEffect);
                }
                crate::spellvfx::play_system(&mut commands, lib, BUFF_END_FX, pos + Vec3::Y * 1.2, Vec3::Y, Some(head));
            }
        }
        // An acromantula's summon call.
        if s.seq != Some(st.action_seq) {
            s.seq = Some(st.action_seq);
            if st.action == ACTION_SUMMON
                && let Some(lib) = lib.as_deref()
            {
                crate::spellvfx::play_system(&mut commands, lib, SUMMON_FX, pos, Vec3::Y, Some(v));
            }
        }
    }
    // Forget visuals that are gone (their buff loops end with them).
    if seen.len() > live.len() {
        seen.retain(|k, s| {
            let keep = live.contains(k);
            if !keep {
                for e in s.buff_fx.drain(..) {
                    commands.entity(e).try_insert(crate::spellvfx::StopEffect);
                }
            }
            keep
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creature_fx_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(creature_fx);
        s.initialize(&mut w);
    }

    #[test]
    fn systems_are_hls() {
        assert!(FX_SYSTEMS.iter().all(|p| p.starts_with("/Game/VFX/") && p.rsplit('/').next().is_some_and(|n| n.starts_with("VFX_NS_"))));
    }
}
