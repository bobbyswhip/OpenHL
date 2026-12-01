//! HL's dive transitions (world index v20 `swim_teleports`, 2026-10-15): how the 6 underwater vaults
//! (`Vault_Underwater_B_*`, 200–370 m under the Overland) are entered and left. HL places a
//! `BP_WorldTeleport_Swimming` whirlpool in the water above each vault; swimming into its sphere
//! fades out and moves the player to its paired actor inside the vault (`Teleport Destination` +
//! `TeleportDestinationOffset`), and the vault's own whirlpool (`..._Lower`) takes them back up.
//! Without this the rooms exist but nothing reaches them (and nothing can leave one).
//!
//! The jump is an ordinary server teleport (`transit::begin`, `TransitKind::Teleport`): held until
//! the destination's collision is in on both sides, behind the client's curtain. Like UE's overlap
//! begin, a whirlpool fires only when a player *enters* its sphere — and an arrival, which lands
//! inside the paired whirlpool's sphere, counts as already inside it (no bounce back). HL keeps
//! the way back up (`StartActivated: false`) shut until the vault's puzzle is solved; here every
//! whirlpool is open, so nobody can be trapped 300 m down. Not while flying (a broom over the sea
//! is not a dive). `OPENHL_DIVES=0`: off.

use std::collections::HashMap;

use avian3d::prelude::*;
use bevy::prelude::*;
use shared::{
    flight::{Flight, MoveMode},
    net::{PlayerWorld, TransitKind},
};

/// One whirlpool, in the Overland's Bevy frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Dive {
    pub name: String,
    pub at: Vec3,
    pub radius_m: f32,
    pub dest: Vec3,
}

#[derive(Resource, Default)]
pub struct Dives(pub Vec<Dive>);

impl Dives {
    /// From the world index's `swim_teleports` (UE cm) in the Overland frame `origin_ue_cm`.
    pub fn from_index(list: &[hlassets::worldindex::SwimTeleport], origin_ue_cm: [f32; 3]) -> Self {
        let o = origin_ue_cm;
        let bevy = |p: [f64; 3]| Vec3::new((p[0] as f32 - o[0]) * 0.01, (p[2] as f32 - o[2]) * 0.01, (p[1] as f32 - o[1]) * 0.01);
        Dives(list.iter().map(|t| Dive { name: t.name.clone(), at: bevy(t.at), radius_m: (t.radius_cm as f32 * 0.01).max(0.5), dest: bevy(t.dest) }).collect())
    }

    /// The whirlpool whose sphere holds `p`, if any (nearest first).
    pub fn containing(&self, p: Vec3) -> Option<usize> {
        self.0.iter().enumerate().filter(|(_, d)| d.at.distance(p) <= d.radius_m).min_by(|a, b| a.1.at.distance(p).total_cmp(&b.1.at.distance(p))).map(|(i, _)| i)
    }
}

fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DIVES").map_or(true, |v| v != "0"))
}

/// One player's step: `inside` = the whirlpool they were in last time. Returns (now inside,
/// destination feet when this step enters a whirlpool). After a jump, "inside" becomes the
/// whirlpool the destination lies in, so arriving is not entering.
pub fn step(dives: &Dives, inside: Option<usize>, feet: Vec3) -> (Option<usize>, Option<Vec3>) {
    let now = dives.containing(feet);
    match now {
        Some(i) if now != inside => {
            let dest = dives.0[i].dest;
            (dives.containing(dest), Some(dest))
        }
        _ => (now, None),
    }
}

/// Every frame: players swimming (or walking) into a whirlpool jump to its pair.
#[allow(clippy::type_complexity)]
pub fn dive(
    mut commands: Commands,
    time: Res<Time>,
    dives: Option<Res<Dives>>,
    mut inside: Local<HashMap<Entity, Option<usize>>>,
    q: Query<(Entity, &Position, &PlayerWorld, Option<&Flight>), (With<crate::ServerPlayer>, Without<crate::TpHold>, Without<crate::floo::FlooHold>, Without<crate::dungeons::DungeonHold>)>,
) {
    let Some(dives) = dives.filter(|d| !d.0.is_empty() && enabled()) else { return };
    inside.retain(|e, _| q.contains(*e));
    for (e, pos, world, flight) in &q {
        if !matches!(world, PlayerWorld::Overland) || flight.is_some_and(|f| matches!(f.mode, MoveMode::Broom | MoveMode::MountFly)) {
            continue;
        }
        let feet = pos.0 - Vec3::Y * shared::movement::FLOAT_HEIGHT;
        let was = inside.get(&e).copied().flatten();
        let (now, dest) = step(&dives, was, feet);
        inside.insert(e, now);
        if let Some(dest) = dest {
            let i = dives.containing(feet).unwrap_or(0);
            info!("dive: {e:?} entered {}; to ({:.1}, {:.1}, {:.1})", dives.0[i].name, dest.x, dest.y, dest.z);
            crate::transit::begin(&mut commands, e, dest, TransitKind::Teleport, time.elapsed_secs());
            commands.entity(e).insert(crate::transit::TransitFrom(feet));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> Dives {
        // HL's CO_AN pair: the surface whirlpool and the vault's, ~241 m below; each sends to the other.
        Dives(vec![
            Dive { name: "CO_AN_Tech:BP_WorldTeleport_Swimming4".into(), at: Vec3::new(1437.0, -127.8, 2584.6), radius_m: 2.0, dest: Vec3::new(1497.5, -369.5, 2594.2) },
            Dive { name: "CO_AN_Tech:BP_WorldTeleport_Swimming_Lower".into(), at: Vec3::new(1497.5, -369.7, 2594.2), radius_m: 2.0, dest: Vec3::new(1437.0, -128.6, 2584.6) },
        ])
    }

    /// Entering fires once; the arrival sits inside the paired whirlpool without firing; leaving it
    /// and coming back fires the way back up.
    #[test]
    fn whirlpools_fire_on_entry_only() {
        let d = pair();
        let (s, j) = step(&d, None, Vec3::new(1430.0, -127.8, 2584.6));
        assert_eq!((s, j), (None, None), "outside");
        let (s, j) = step(&d, s, Vec3::new(1437.5, -128.0, 2584.6));
        assert_eq!(j, Some(Vec3::new(1497.5, -369.5, 2594.2)), "dives");
        assert_eq!(s, Some(1), "the arrival is inside the vault's whirlpool already");
        let (s, j) = step(&d, s, Vec3::new(1497.5, -369.5, 2594.2));
        assert_eq!((s, j), (Some(1), None), "no bounce back");
        let (s, j) = step(&d, s, Vec3::new(1490.0, -369.5, 2594.2));
        assert_eq!((s, j), (None, None), "swam away");
        let (_, j) = step(&d, s, Vec3::new(1497.0, -369.5, 2594.2));
        assert_eq!(j, Some(Vec3::new(1437.0, -128.6, 2584.6)), "and back up");
    }

    #[test]
    fn index_rows_convert_to_bevy() {
        let t = hlassets::worldindex::SwimTeleport { name: "x".into(), at: [354430.0 + 100.0, -443246.0 + 300.0, -83000.0 + 200.0], radius_cm: 150.0, dest: [354430.0, -443246.0, -83000.0], ..Default::default() };
        let d = Dives::from_index(&[t], [354430.0, -443246.0, -83000.0]);
        assert_eq!(d.0[0].at, Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(d.0[0].radius_m, 1.5);
        assert_eq!(d.0[0].dest, Vec3::ZERO);
    }

    /// The system initialises and runs in a World (no dives: a no-op).
    #[test]
    fn dive_runs_in_a_world() {
        let mut w = World::new();
        w.insert_resource(Time::<()>::default());
        let mut s = IntoSystem::into_system(dive);
        s.initialize(&mut w);
        let _ = s.run((), &mut w);
    }
}
