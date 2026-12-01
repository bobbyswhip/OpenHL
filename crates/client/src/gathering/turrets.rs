//! Thrown combat plants (upgrade checklist G20, docs/design/potions-gathering.md): the server's
//! replicated [`PlantTurret`] (a Chinese Chomping Cabbage or a Venomous Tentacula at work, owned
//! by its thrower) gets HL's own skeletal plant and clips here. The server decides every bite
//! (`server::gathering::strike_any`); a bite reaches the client as the owner's caster-less
//! `SpellFx` (`Hit` on a creature, `Melee` on a player) near the plant, which turns it toward the
//! victim and plays an attack. When the server drops the plant, it plays its leaving clip and
//! goes.
//!
//! - Cabbage: `SK_ChompingCabbage_LOD0` + `assets/animsets/plant_cabbage.ron` (drop landing on
//!   arrival, `Cabbage_Attack_Air_*` jump bites, the idle shake as it leaves).
//! - Tentacula: `SK_VenomousTentacula_Stage4` + `forage_tentacula` (the living-forage set: bites
//!   A/B and shake, its death clip as it leaves; its flowers are separate meshes, not drawn).

use std::collections::HashSet;

use bevy::prelude::*;
use shared::{
    combat::{FxKind, SpellFx},
    gathering::PlantTurret,
};

use crate::anim::{AnimOverlay, AnimSet};

/// A turret plant's art.
struct PlantArt {
    /// Fragment of the plant's `ItemDefinition.ItemID`.
    item: &'static str,
    mesh: &'static str,
    set: &'static str,
    /// Played once when it lands (empty: none).
    arrive: &'static str,
    attacks: &'static [&'static str],
    /// Played as it goes, and for how long before the visual is dropped.
    leave: &'static str,
    leave_secs: f32,
}

const PLANTS: &[PlantArt] = &[
    PlantArt { item: "ChompingCabbage", mesh: "SK_ChompingCabbage_LOD0", set: "plant_cabbage", arrive: "land", attacks: &["attack_a", "attack_b", "attack_c"], leave: "shake", leave_secs: 0.9 },
    PlantArt { item: "Tentacula", mesh: "SK_VenomousTentacula_Stage4", set: "forage_tentacula", arrive: "", attacks: &["bite_a", "bite_b", "shake"], leave: "collect", leave_secs: 1.6 },
];

fn plant_for(item: &str) -> Option<usize> {
    PLANTS.iter().position(|p| item.contains(p.item))
}

/// The anim sets this module adds (for `play.rs` to register; Tentacula's comes with `living`).
pub fn animsets() -> Vec<String> {
    vec!["plant_cabbage".to_owned()]
}

/// Resolved mesh asset paths, one per [`PLANTS`] entry (`None`: not in this install).
#[derive(Resource)]
struct PlantMeshes(Vec<Option<String>>);

/// The drawn plant for the replicated turret `turret`.
#[derive(Component)]
struct PlantVisual {
    turret: Entity,
    owner: u64,
    art: usize,
    pos: Vec3,
    radius: f32,
    bites: u32,
    /// Leaving clip playing; despawn at this time.
    leaving_at: Option<f32>,
}

pub struct PlantTurretPlugin;

impl Plugin for PlantTurretPlugin {
    fn build(&self, app: &mut App) {
        let meshes = PLANTS.iter().map(|p| crate::skel_native::prop_named(p.mesh)).collect::<Vec<_>>();
        for (p, m) in PLANTS.iter().zip(&meshes) {
            if m.is_none() {
                warn!("plants: {} not found in the install; thrown {} stay invisible", p.mesh, p.item);
            }
        }
        app.insert_resource(PlantMeshes(meshes)).add_systems(Update, (spawn_plants, plant_bites, retire_plants).chain().in_set(crate::net::NetSet));
    }
}

/// A visual for every new turret.
fn spawn_plants(
    mut commands: Commands,
    assets: Res<AssetServer>,
    meshes: Res<PlantMeshes>,
    turrets: Query<(Entity, &PlantTurret), Added<PlantTurret>>,
) {
    for (e, t) in &turrets {
        let Some(art) = plant_for(&t.item) else { continue };
        let Some(path) = meshes.0[art].clone() else { continue };
        let p = &PLANTS[art];
        let mut overlay = AnimOverlay::default();
        if !p.arrive.is_empty() {
            overlay.play = Some(p.arrive.into());
        }
        info!("plants: {} lands at ({:.1}, {:.1}, {:.1})", t.item, t.pos.x, t.pos.y, t.pos.z);
        commands.spawn((
            Name::new(format!("PlantVisual {}", t.item)),
            PlantVisual { turret: e, owner: t.owner, art, pos: t.pos, radius: t.radius, bites: 0, leaving_at: None },
            AnimSet::new(p.set),
            shared::Locomotion::IDLE,
            overlay,
            WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(path))),
            Transform::from_translation(t.pos),
            Visibility::default(),
        ));
    }
}

/// Is `fx` one of this plant's bites: the owner's caster-less hit or melee strike on a body in
/// the plant's reach?
fn is_bite(fx: &SpellFx, owner: u64, pos: Vec3, radius: f32) -> bool {
    matches!(fx.kind, FxKind::Hit | FxKind::Melee) && fx.cast_id == 0 && fx.caster == owner && fx.amount > 0.0 && fx.pos.distance(pos) <= radius + 1.5
}

/// Plays an attack, facing the victim, for each bite the server sent.
fn plant_bites(
    queue: Option<Res<crate::net::combat::FxQueue>>,
    mut seen: Local<HashSet<(u32, u64, u64)>>,
    mut plants: Query<(&mut PlantVisual, &mut Transform, &mut AnimOverlay)>,
) {
    let Some(queue) = queue else { return };
    if seen.len() > 512 {
        seen.clear();
    }
    for fx in &queue.0 {
        for (mut v, mut tf, mut o) in &mut plants {
            if v.leaving_at.is_some() || !is_bite(fx, v.owner, v.pos, v.radius) {
                continue;
            }
            if !seen.insert((fx.tick, fx.target.unwrap_or(0), v.turret.to_bits())) {
                continue;
            }
            let p = &PLANTS[v.art];
            let to = (fx.pos - v.pos).with_y(0.0);
            if to.length_squared() > 1e-4 {
                tf.rotation = Quat::from_rotation_arc(Vec3::NEG_Z, to.normalize());
            }
            o.play = Some(p.attacks[v.bites as usize % p.attacks.len()].into());
            v.bites += 1;
        }
    }
}

/// The server dropped the turret: the leaving clip, then the visual goes.
fn retire_plants(
    mut commands: Commands,
    time: Res<Time<Real>>,
    turrets: Query<(), With<PlantTurret>>,
    mut plants: Query<(Entity, &mut PlantVisual, &mut AnimOverlay)>,
) {
    let now = time.elapsed_secs();
    for (e, mut v, mut o) in &mut plants {
        match v.leaving_at {
            Some(t) if now >= t => {
                commands.entity(e).try_despawn();
            }
            Some(_) => {}
            None if !turrets.contains(v.turret) => {
                let p = &PLANTS[v.art];
                o.play = Some(p.leave.into());
                v.leaving_at = Some(now + p.leave_secs);
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy::ecs::system::IntoSystem;
    use shared::combat::Spell;

    use super::*;

    /// The systems' queries must not conflict (initialise-in-World, per the build rules).
    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        IntoSystem::into_system(spawn_plants).initialize(&mut world);
        IntoSystem::into_system(plant_bites).initialize(&mut world);
        IntoSystem::into_system(retire_plants).initialize(&mut world);
    }

    #[test]
    fn items_map_to_plants_and_bites_are_the_owners() {
        assert_eq!(plant_for("ChompingCabbage_Byproduct").map(|i| PLANTS[i].set), Some("plant_cabbage"));
        assert_eq!(plant_for("VenomousTentacula_Byproduct").map(|i| PLANTS[i].set), Some("forage_tentacula"));
        assert!(plant_for("Mandrake_Byproduct").is_none());
        let fx = SpellFx { kind: FxKind::Melee, spell: Spell::BasicCast, caster: 7, cast_id: 0, target: Some(9), pos: Vec3::new(0.0, 0.0, 4.0), dir: Vec3::Z, tick: 1, amount: 9.0, normal: SpellFx::NO_NORMAL };
        assert!(is_bite(&fx, 7, Vec3::ZERO, 5.0));
        assert!(!is_bite(&fx, 8, Vec3::ZERO, 5.0), "someone else's");
        assert!(!is_bite(&SpellFx { cast_id: 3, ..fx }, 7, Vec3::ZERO, 5.0), "a cast bolt, not a bite");
        assert!(!is_bite(&fx, 7, Vec3::new(0.0, 0.0, 20.0), 5.0), "out of the plant's reach");
    }
}
