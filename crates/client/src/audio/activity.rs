//! The music's **activity** from real gameplay state (docs/design/M5b-music.md): the markers
//! [`super::MusicCombat`], [`super::MusicFlying`], [`super::MusicMounted`] and
//! [`super::MusicStealth`] on the local player, which [`super::direct_music`] turns into HL's own
//! Wwise states (`EnemyProximity` + `Enemies`, `AvatarMount`, the stealth selector). HL's own
//! decision trees and transition rules then pick and cross the music, as before.
//!
//! - **Combat**: a hostile creature that is engaging (`CreatureState::in_combat`: alert, engaged
//!   or fleeing) and alive within [`COMBAT_RADIUS_M`], or (PvP) a hit taken in the last
//!   [`PVP_HIT_S`] with another player within [`COMBAT_RADIUS_M`]. The nearest engaged enemy
//!   names HL's `Enemies` state (HL's combat switch picks its suite by enemy type). Combat holds
//!   for [`COMBAT_HOLD_S`] after the last engaged enemy, as HL's combat music outlasts the fight
//!   by a few bars instead of flipping on every lost aggro tick.
//! - **Flying**: on a broom (`MoveMode::Broom`). HL's `Music_Stinger_BroomMount` plays as the
//!   broom is mounted.
//! - **Mounted**: HL's mount music is `AvatarMount` = `Hippogriff_Flying` (hippogriff and
//!   thestral in the air) or `Graphorn` (riding a graphorn); a hippogriff walking is still
//!   exploration in HL.
//! - **Stealth**: Disillusionment / the invisibility potion (`CombatState::stealthed`).
//!
//! `OPENHL_MUSIC_ACTIVITY=0` leaves the markers alone (exploration music everywhere, the
//! pre-2026-10-15 behaviour; `--music-activity` / Shift+F11 still force one).

use bevy::prelude::*;
use shared::{
    Locomotion,
    combat::{CombatState, PlayerId},
    enemy::{Creature, CreatureState, Phase},
    flight::{MountKind, MoveMode},
};

use super::{MusicCombat, MusicFlying, MusicMounted, MusicStealth, MusicStinger};
use crate::camera::LocalPlayer;

/// Engaged enemies farther than this don't start combat music.
pub const COMBAT_RADIUS_M: f32 = 30.0;
/// Combat music holds this long after the last engaged enemy.
pub const COMBAT_HOLD_S: f32 = 6.0;
/// A hit taken this recently near another player counts as a PvP fight.
pub const PVP_HIT_S: f32 = 5.0;

/// `OPENHL_MUSIC_ACTIVITY=0`: no automatic activity markers.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_MUSIC_ACTIVITY").is_ok_and(|v| v.trim() == "0"))
}

/// HL's `Enemies` music state for a creature art key (the values HL's combat switch knows).
pub fn enemy_state(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "troll" => "Troll",
        "wolf" => "Wolf",
        "dugbog" => "Dugbog",
        "acromantula" | "spider" | "spiderling" => "SpiderAcromantula",
        "rookwood" => "DarkWizardExtortionist",
        k if k.starts_with("goblin") => "Goblin",
        k if k.starts_with("inferi") => "inferius",
        k if k.starts_with("tombprotector") => "TombProtectorMinion",
        k if k.starts_with("darkwizard") || k.starts_with("dw_") || k.starts_with("poacher") || k.starts_with("ashwinder") => "DarkWizardPoacher",
        _ => return None,
    })
}

/// What the markers should be (pure: testable without a World).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Want {
    pub combat: Option<Option<&'static str>>,
    pub flying: bool,
    pub mounted: Option<&'static str>,
    pub stealth: bool,
}

/// The mount music state for a locomotion, if any.
pub fn mount_state(loc: &Locomotion) -> Option<&'static str> {
    match (loc.mode, loc.mount_kind) {
        (MoveMode::MountFly, _) => Some("Hippogriff_Flying"),
        (MoveMode::MountGround, MountKind::Graphorn) => Some("Graphorn"),
        _ => None,
    }
}

/// Combat hold-off memory.
#[derive(Default)]
pub struct CombatMemory {
    last_engaged: Option<f32>,
    enemy: Option<&'static str>,
    was_broom: bool,
}

impl CombatMemory {
    /// `engaged`: this frame's engagement (with the nearest enemy's state, if named).
    pub fn update(&mut self, now: f32, engaged: Option<Option<&'static str>>) -> Option<Option<&'static str>> {
        if let Some(e) = engaged {
            self.last_engaged = Some(now);
            if e.is_some() || self.enemy.is_none() {
                self.enemy = e;
            }
        }
        match self.last_engaged {
            Some(t) if now - t <= COMBAT_HOLD_S => Some(self.enemy),
            _ => {
                self.last_engaged = None;
                self.enemy = None;
                None
            }
        }
    }
}

type Me = (Entity, &'static GlobalTransform, &'static Locomotion, Option<&'static CombatState>, Option<&'static MusicCombat>, Option<&'static MusicMounted>, Has<MusicFlying>, Has<MusicStealth>);

pub fn drive_activity(
    mut commands: Commands,
    time: Res<Time>,
    render_tick: Option<Res<crate::net::RenderTick>>,
    me: Query<Me, With<LocalPlayer>>,
    enemies: Query<(&crate::net::RemoteView, &CombatState, &Creature, &CreatureState)>,
    players: Query<&crate::net::RemoteView, (With<PlayerId>, Without<Creature>, Without<LocalPlayer>)>,
    mut mem: Local<CombatMemory>,
    mut stingers: MessageWriter<MusicStinger>,
) {
    if !enabled() {
        return;
    }
    let Ok((e, tf, loc, state, combat, mounted, flying, stealth)) = me.single() else { return };
    let now = time.elapsed_secs();
    let tick = render_tick.map_or(0, |r| r.0.max(0.0) as u32);
    let pos = tf.translation();
    // Combat: the nearest engaged hostile creature, else a PvP exchange.
    let nearest = enemies
        .iter()
        .filter(|(_, st, c, cs)| c.hostile && cs.in_combat() && cs.phase != Phase::Defeated && !st.knocked_out(tick))
        .map(|(v, _, c, _)| (v.pos.distance(pos), c))
        .filter(|(d, _)| *d < COMBAT_RADIUS_M)
        .min_by(|a, b| a.0.total_cmp(&b.0));
    let pvp = || {
        let hit_recently = state.is_some_and(|s| s.last_hit > 0 && (tick as f32 - s.last_hit as f32) < PVP_HIT_S * shared::movement::TICK_HZ as f32);
        hit_recently && players.iter().any(|v| v.pos.distance(pos) < COMBAT_RADIUS_M)
    };
    let engaged = match nearest {
        Some((_, c)) => Some(enemy_state(&c.kind)),
        None if pvp() => Some(None),
        None => None,
    };
    let want = Want {
        combat: mem.update(now, engaged),
        flying: loc.mode == MoveMode::Broom,
        mounted: mount_state(loc),
        stealth: state.is_some_and(|s| s.stealthed(tick)),
    };
    let mut ec = commands.entity(e);
    match want.combat {
        Some(enemy) => {
            let name = enemy.map(str::to_owned);
            if combat.is_none_or(|c| c.enemy != name) {
                ec.try_insert(MusicCombat { enemy: name });
            }
        }
        None if combat.is_some() => {
            ec.try_remove::<MusicCombat>();
        }
        None => {}
    }
    if want.flying != flying {
        if want.flying {
            ec.try_insert(MusicFlying);
        } else {
            ec.try_remove::<MusicFlying>();
        }
    }
    // HL's broom-mount stinger on the mount edge.
    if want.flying && !mem.was_broom {
        stingers.write(MusicStinger("Music_Stinger_BroomMount"));
    }
    mem.was_broom = want.flying;
    match want.mounted {
        Some(m) if mounted.is_none_or(|x| x.avatar_mount != Some(m)) => {
            ec.try_insert(MusicMounted { avatar_mount: Some(m) });
        }
        None if mounted.is_some() => {
            ec.try_remove::<MusicMounted>();
        }
        _ => {}
    }
    if want.stealth != stealth {
        if want.stealth {
            ec.try_insert(MusicStealth);
        } else {
            ec.try_remove::<MusicStealth>();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combat_holds_then_ends() {
        let mut m = CombatMemory::default();
        assert_eq!(m.update(0.0, None), None);
        assert_eq!(m.update(1.0, Some(Some("Troll"))), Some(Some("Troll")));
        // Aggro lost for a moment: the music holds, still the troll's.
        assert_eq!(m.update(3.0, None), Some(Some("Troll")));
        // An unnamed engagement keeps the named enemy.
        assert_eq!(m.update(4.0, Some(None)), Some(Some("Troll")));
        assert_eq!(m.update(4.0 + COMBAT_HOLD_S + 0.1, None), None);
        assert_eq!(m.update(20.0, Some(None)), Some(None));
    }

    #[test]
    fn enemy_and_mount_states() {
        assert_eq!(enemy_state("goblin_mage"), Some("Goblin"));
        assert_eq!(enemy_state("inferi"), Some("inferius"));
        assert_eq!(enemy_state("sheep"), None);
        let mut l = Locomotion::IDLE;
        assert_eq!(mount_state(&l), None);
        l.mode = MoveMode::MountGround;
        assert_eq!(mount_state(&l), None, "a hippogriff walking is exploration in HL");
        l.mount_kind = MountKind::Graphorn;
        assert_eq!(mount_state(&l), Some("Graphorn"));
        l.mode = MoveMode::MountFly;
        l.mount_kind = MountKind::Thestral;
        assert_eq!(mount_state(&l), Some("Hippogriff_Flying"));
    }

    #[test]
    fn drive_activity_initialises() {
        use bevy::ecs::system::IntoSystem;
        let mut w = World::new();
        w.init_resource::<Time>();
        w.init_resource::<Messages<MusicStinger>>();
        let mut s = IntoSystem::into_system(drive_activity);
        s.initialize(&mut w);
    }
}
