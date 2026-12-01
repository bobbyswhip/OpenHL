//! Doors/chests (docs/design/sfx.md item 3): `crate::objects::InteractChanged` is already fired
//! on every open/close/lock transition (`crate::objects::behave::apply_requests`) but was marked
//! `#[allow(dead_code)]`/"consumed by M3 replication" — nothing read it. This is its first reader:
//! an open/close edge plays the matching bank's door/chest sound.
//!
//! **RC22 door spam.** Edges are now tracked by the object's stable id, not its entity (a door
//! streamed out and back in is a new entity, and used to sound again on first sight), and one
//! object plays at most once per [`MIN_INTERVAL_S`]: the server's open/close cycle around a
//! doorway (`net::doors::apply_server_doors` closes silently, the local approach rule re-opens
//! with a sound, ~2 s apart in the RC22 log) can no longer rattle a door, and the voice manager's
//! per-event instance limit ([`super`]) bounds the rest.
//!
//! **Per-action events (2026-10-15 audio gap pass).** HL's door template bank has one event per
//! moment, and those are what play now (names recovered by FNV hash and confirmed in the retail
//! banks): `wood_doors_opening` as a door starts to swing open (the creak), `wood_doors_opened`
//! as it reaches the end of its swing, `wood_doors_closing` / `wood_doors_closed` (the latch) the
//! other way, `unlock_lock` on an unlock (Alohomora, a key). Chests: `house_chest_open_Play`
//! plus HL's `Music_Stinger_Chest_Open` when it is the listener's chest. Braziers lit:
//! `Puzzle_Incendio_Brazier_Fire_Ignited`. A Merlin trial solved:
//! `BP_Merlin_Gazebo_Base_Activated` plus HL's `Music_Stinger_MerlinPuzzleSolve` nearby.
//! Edges come from any change of `InteractState` (the local rules, the server's replicated
//! doors, collectibles' shared state), not only the local `InteractChanged` message, so another
//! player's door is heard too. `OPENHL_SFX_OBJECT_EVENTS=0` restores the old sounds (the bank's
//! lowest-id event on any door/chest edge, braziers and trials silent).

use std::collections::HashMap;

use bevy::prelude::*;

use super::{SfxEvent, SfxTarget, rules};
use crate::objects::InteractKind;

/// One object (by stable id) sounds at most this often.
pub const MIN_INTERVAL_S: f32 = 0.6;

/// Per-object edge memory: last open state heard, and when it last sounded.
#[derive(Default)]
pub struct Heard {
    open: HashMap<String, bool>,
    last_at: HashMap<String, f32>,
}

impl Heard {
    /// Whether `id` changing to `open` at `now` is a fresh, not-too-soon edge worth a sound.
    pub fn edge(&mut self, id: &str, open: bool, now: f32) -> bool {
        let was = self.open.insert(id.to_owned(), open);
        if was == Some(open) {
            return false; // no open/close edge (e.g. a lock-only change)
        }
        if self.last_at.get(id).is_some_and(|t| now - *t < MIN_INTERVAL_S) {
            return false;
        }
        self.last_at.insert(id.to_owned(), now);
        true
    }
}

/// `OPENHL_SFX_OBJECT_EVENTS=0`: the pre-2026-10-15 object sounds.
pub fn object_events_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SFX_OBJECT_EVENTS").is_ok_and(|v| v.trim() == "0"))
}

pub const DOOR_OPENING: &str = "wood_doors_opening";
pub const DOOR_OPENED: &str = "wood_doors_opened";
pub const DOOR_CLOSING: &str = "wood_doors_closing";
pub const DOOR_CLOSED: &str = "wood_doors_closed";
pub const DOOR_UNLOCK: &str = "unlock_lock";
pub const CHEST_OPEN: &str = "house_chest_open_Play";
pub const BRAZIER_BANK: &str = "puzzles_b_incendio_brazier_akb";
pub const BRAZIER_LIT: &str = "Puzzle_Incendio_Brazier_Fire_Ignited";
pub const TRIAL_BANK: &str = "puzzles_bp_merlin_gazebo_akb";
pub const TRIAL_SOLVED: &str = "BP_Merlin_Gazebo_Base_Activated";
/// A chest opened this close to the listener is theirs (HL's chest stinger).
pub const OWN_CHEST_M: f32 = 4.0;
/// A trial solved this close gets HL's puzzle-solved stinger.
pub const TRIAL_STINGER_M: f32 = 40.0;
/// Door swing ends are only tracked this close to the listener.
const DOOR_HEAR_M: f32 = 30.0;

/// The sound for one state change of an object: (bank, event name (`None` = the bank's first
/// event), the music stinger that goes with it).
pub type EdgeSound = (&'static str, Option<&'static str>, Option<&'static str>);

pub fn edge_sound(kind: InteractKind, opened: bool, unlocked: bool) -> Option<EdgeSound> {
    if !object_events_enabled() {
        return match kind {
            InteractKind::Door | InteractKind::Gate if !unlocked || opened => Some((rules::DOOR_BANK, None, None)),
            InteractKind::Chest => Some((rules::CHEST_BANK, None, None)),
            _ => None,
        };
    }
    match kind {
        InteractKind::Door | InteractKind::Gate if unlocked && !opened => Some((rules::DOOR_BANK, Some(DOOR_UNLOCK), None)),
        InteractKind::Door | InteractKind::Gate => Some((rules::DOOR_BANK, Some(if opened { DOOR_OPENING } else { DOOR_CLOSING }), None)),
        InteractKind::Chest if opened => Some((rules::CHEST_BANK, Some(CHEST_OPEN), Some("Music_Stinger_Chest_Open"))),
        InteractKind::Brazier if opened => Some((BRAZIER_BANK, Some(BRAZIER_LIT), None)),
        InteractKind::Trial if opened => Some((TRIAL_BANK, Some(TRIAL_SOLVED), Some("Music_Stinger_MerlinPuzzleSolve"))),
        _ => None,
    }
}

/// Edge memory per object: (open, locked) last seen.
#[derive(Default)]
pub struct Seen(HashMap<String, (bool, bool)>);

type ChangedObject = (Entity, &'static crate::objects::WorldObject, &'static crate::objects::InteractState, Option<&'static GlobalTransform>);

pub fn object_sounds(
    mut heard: Local<Heard>,
    mut seen: Local<Seen>,
    mut swing: Local<HashMap<String, bool>>,
    time: Res<Time<Real>>,
    changed: Query<ChangedObject, Changed<crate::objects::InteractState>>,
    doors: Query<(&crate::objects::WorldObject, &crate::objects::behave::Door, &GlobalTransform)>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    mut writer: MessageWriter<SfxEvent>,
    mut stingers: MessageWriter<crate::audio::MusicStinger>,
) {
    let now = time.elapsed_secs();
    let listener = cams.iter().next().map(GlobalTransform::translation);
    for (e, obj, st, gt) in &changed {
        let was = seen.0.insert(obj.id.clone(), (st.open, st.locked));
        // First sight (spawned / streamed in with its state): no sound.
        let Some((was_open, was_locked)) = was else { continue };
        let opened = st.open && !was_open;
        let closed = !st.open && was_open;
        let unlocked = was_locked && !st.locked;
        if !opened && !closed && !unlocked {
            continue;
        }
        if (opened || closed) && !heard.edge(&obj.id, st.open, now) {
            continue;
        }
        // A door already (nearly) where the edge sends it did not visibly swing: a server
        // close cancelling a local open a frame in, or the reverse (the RC22 doorway cycle).
        if let Ok((_, door, _)) = doors.get(e)
            && ((opened && door.alpha() > 0.7) || (closed && door.alpha() < 0.3))
        {
            continue;
        }
        let Some((bank, name, stinger)) = edge_sound(st.kind, opened, unlocked) else { continue };
        let pos = gt.map(GlobalTransform::translation).unwrap_or(Vec3::ZERO);
        let target = match name {
            Some(n) => SfxTarget::Id(rules::fnv(n)),
            None => SfxTarget::FirstEvent,
        };
        writer.write(SfxEvent::at(bank, target, pos));
        if matches!(st.kind, InteractKind::Door | InteractKind::Gate) && (opened || closed) && object_events_enabled() {
            swing.insert(obj.id.clone(), st.open);
        }
        if let (Some(s), Some(l)) = (stinger, listener) {
            let near = if st.kind == InteractKind::Chest { OWN_CHEST_M } else { TRIAL_STINGER_M };
            if l.distance(pos) < near {
                stingers.write(crate::audio::MusicStinger(s));
            }
        }
    }
    // The end of a door's swing: HL's opened knock / closed latch.
    if swing.is_empty() {
        return;
    }
    let mut done = vec![];
    for (obj, door, gt) in &doors {
        let Some(&opening) = swing.get(&obj.id) else { continue };
        let pos = gt.translation();
        if listener.is_some_and(|l| l.distance(pos) > DOOR_HEAR_M) {
            done.push(obj.id.clone());
            continue;
        }
        let a = door.alpha();
        if opening && a >= 0.98 {
            writer.write(SfxEvent::at(rules::DOOR_BANK, SfxTarget::Id(rules::fnv(DOOR_OPENED)), pos).with_gain(-3.0));
            done.push(obj.id.clone());
        } else if !opening && a <= 0.02 {
            writer.write(SfxEvent::at(rules::DOOR_BANK, SfxTarget::Id(rules::fnv(DOOR_CLOSED)), pos));
            done.push(obj.id.clone());
        }
    }
    for id in done {
        swing.remove(&id);
    }
    // Doors that streamed out mid-swing are forgotten.
    if swing.len() > 64 {
        swing.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An open, a close, a re-open far enough apart each sound; a flip-flop inside the interval,
    /// a repeated state and a lock-only change do not.
    #[test]
    fn door_edges_are_rate_limited_per_object() {
        let mut h = Heard::default();
        assert!(h.edge("door_a", true, 0.0));
        assert!(!h.edge("door_a", true, 0.1), "same state again");
        assert!(!h.edge("door_a", false, 0.2), "closed again within the interval: silent");
        assert!(!h.edge("door_a", true, 0.3), "re-opened within the interval: silent");
        assert!(h.edge("door_a", false, 1.0));
        assert!(h.edge("door_a", true, 2.0));
        // Another object is independent.
        assert!(h.edge("door_b", true, 2.0));
    }

    /// Each moment has HL's own event; braziers and trials sound; a re-lock is silent.
    #[test]
    fn edges_map_to_hl_events() {
        assert_eq!(edge_sound(InteractKind::Door, true, false).unwrap().1, Some(DOOR_OPENING));
        assert_eq!(edge_sound(InteractKind::Door, false, false).unwrap().1, Some(DOOR_CLOSING));
        assert_eq!(edge_sound(InteractKind::Gate, false, true).unwrap().1, Some(DOOR_UNLOCK));
        assert_eq!(edge_sound(InteractKind::Chest, true, false).unwrap().2, Some("Music_Stinger_Chest_Open"));
        assert!(edge_sound(InteractKind::Chest, false, false).is_none());
        assert_eq!(edge_sound(InteractKind::Brazier, true, false).unwrap().0, BRAZIER_BANK);
        assert_eq!(edge_sound(InteractKind::Trial, true, false).unwrap().1, Some(TRIAL_SOLVED));
        assert!(edge_sound(InteractKind::Collectible, true, false).is_none());
    }

    #[test]
    fn object_sounds_initialises() {
        use bevy::ecs::system::IntoSystem;
        let mut w = World::new();
        w.init_resource::<Messages<SfxEvent>>();
        w.init_resource::<Messages<crate::audio::MusicStinger>>();
        w.init_resource::<Time<Real>>();
        let mut s = IntoSystem::into_system(object_sounds);
        s.initialize(&mut w);
    }
}
