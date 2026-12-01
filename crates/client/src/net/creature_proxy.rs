//! Predicted collision against nearby enemies (gameplay v9, game-17 R1 "hunting" mispredictions).
//!
//! The server simulates every enemy as a `Character` capsule that blocks players
//! (`bodies.creatures_push_players` false), but the client had no creature colliders: walking
//! into an enemy predicted a walk straight through it, and the server's answer came back as a
//! rollback with a correction of up to ~0.7 m. Here each replicated hostile [`Creature`] gets a
//! kinematic proxy: a separate body with the server's own capsule
//! ([`shared::enemy::hit_body_for`]) that follows the creature's latest replicated position. The
//! predicted local player then collides with it like it does on the server.
//!
//! - The proxy sits where the server last said the creature was, so it lags a moving creature by
//!   about a round trip. Contact mostly happens with a creature that is standing still (an idle
//!   one, or one holding `enemy.standoff_m` from the player), where that lag doesn't matter.
//! - Its membership is [`PROXY_LAYER`], filtering only the default layer: only bodies collide
//!   with it. Spatial queries that pass a default filter (camera, aim) still see it; the camera
//!   and lock-on mask it out.
//! - `enemy.client_proxies` (predicted scope) turns it off; existing proxies are removed.

use avian3d::prelude::*;
use bevy::prelude::*;
use shared::enemy::{Creature, CreatureState, Phase};

/// Collision layer bit of the proxies (bit 30: the server's dungeon slots only reach it in a run
/// that visits 30 worlds, and those layers never exist on a client).
pub const PROXY_LAYER: u32 = 1 << 30;

/// On a proxy: the replicated creature it follows.
#[derive(Component)]
pub struct CreatureProxy(pub Entity);

/// On a replicated creature: its proxy.
#[derive(Component)]
pub struct HasProxy(pub Entity);

pub struct CreatureProxyPlugin;

impl Plugin for CreatureProxyPlugin {
    fn build(&self, app: &mut App) {
        // Before physics, so the step that moves the player sees the proxy where it now is.
        app.add_systems(FixedPreUpdate, sync_proxies);
    }
}

/// The proxy's layers: its own membership bit, colliding with default-layer bodies only.
pub fn proxy_layers() -> CollisionLayers {
    CollisionLayers::new(PROXY_LAYER, LayerMask::DEFAULT)
}

/// The server's capsule for `c` (`shared::movement` builds a `Character` with a `HitBody` the
/// same way).
pub fn proxy_collider(c: &Creature) -> Collider {
    let hb = shared::enemy::hit_body_for(&c.kind, shared::enemy::large_from_def(&c.def));
    Collider::capsule(hb.radius, (hb.height - shared::movement::FLOAT_GAP - 2.0 * hb.radius).max(0.0))
}

/// Spawns, moves and removes proxies. Defeated creatures and wildlife get none.
#[allow(clippy::type_complexity)]
pub fn sync_proxies(
    mut commands: Commands,
    creatures: Query<(Entity, &Creature, Option<&CreatureState>, Option<&Position>, Option<&HasProxy>)>,
    mut proxies: Query<(Entity, &CreatureProxy, &mut Position, &mut Transform), Without<Creature>>,
) {
    let on = shared::enemy::tuning::CLIENT_PROXIES.get();
    for (e, c, st, pos, has) in &creatures {
        // A buried inferius has no server collision until it rises (a sensor, `enemies::Lurk::Buried`).
        let want = on && c.hostile && pos.is_some() && st.is_none_or(|s| s.phase != Phase::Defeated) && !(c.kind == "inferi" && st.is_some_and(|s| s.flags & shared::enemy::CS_LURK != 0));
        match (want, has) {
            (true, None) => {
                let p = pos.map_or(Vec3::ZERO, |p| p.0);
                let proxy = commands
                    .spawn((
                        Name::new("CreatureProxy"),
                        CreatureProxy(e),
                        RigidBody::Kinematic,
                        proxy_collider(c),
                        proxy_layers(),
                        Position(p),
                        Rotation::default(),
                        Transform::from_translation(p),
                    ))
                    .id();
                commands.entity(e).try_insert(HasProxy(proxy));
            }
            (false, Some(h)) => {
                commands.entity(h.0).try_despawn();
                commands.entity(e).try_remove::<HasProxy>();
            }
            _ => {}
        }
    }
    for (pe, proxy, mut pos, mut tf) in &mut proxies {
        match creatures.get(proxy.0) {
            Ok((_, _, _, Some(src), Some(h))) if h.0 == pe => {
                pos.0 = src.0;
                tf.translation = src.0;
            }
            // The creature left (despawned / out of the room) or was given a new proxy.
            Err(_) => commands.entity(pe).despawn(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hostile creature gets one proxy at its position, wildlife none; the proxy follows and
    /// goes away with its creature. `sync_proxies` initialises in a World.
    #[test]
    fn proxies_follow_hostile_creatures() {
        // Off by default (0.1.0): this test turns it on through the console layer.
        shared::enemy::tuning::register();
        let mut layers = shared::props::Layers::default();
        layers.set_console("enemy.client_proxies", &shared::props::PropValue::Bool(true)).unwrap();
        let mut w = World::new();
        let mut s = Schedule::default();
        s.add_systems(sync_proxies);
        let spider = Creature { kind: "spider".into(), def: "SpiderWoodlouse".into(), variant: 0, hostile: true, level: 1, max_hp: 50.0 };
        let deer = Creature { kind: "deer".into(), hostile: false, ..spider.clone() };
        let a = w.spawn((spider, Position(Vec3::new(1.0, 2.0, 3.0)))).id();
        w.spawn((deer, Position(Vec3::ZERO)));
        s.run(&mut w);
        let mut q = w.query::<(&CreatureProxy, &Position)>();
        assert_eq!(q.iter(&w).count(), 1);
        assert_eq!(q.iter(&w).next().map(|(p, _)| p.0), Some(a));
        w.get_mut::<Position>(a).unwrap().0 = Vec3::new(4.0, 2.0, 3.0);
        s.run(&mut w);
        assert_eq!(q.iter(&w).next().map(|(_, p)| p.0), Some(Vec3::new(4.0, 2.0, 3.0)));
        w.despawn(a);
        s.run(&mut w);
        assert_eq!(q.iter(&w).count(), 0);
    }
}
