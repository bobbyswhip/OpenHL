//! HL's combat Transformation (`BP_TransformationOverlandSpell`, spell gameplay pass 2,
//! 2026-10-15): while a body is `Transformed` (replicated `CombatState::transformed_until`, edge
//! from `net::status::StatusEdge`) it is shown as HL's transformation object, then turned back.
//!
//! - **The object** is HL's own, from `PhoenixGameData.sqlite`: `TransformationOverlandTargets`
//!   (`Enemy` -> `EnemyGroup`, `Player0` -> `PlayerResultsGroup`) and
//!   `TransformationOverlandResults` (`EnemyGroup` -> `ConjuredBarrel`, `PlayerResultsGroup` ->
//!   `Platform`), resolved through `DT_DbAssetMap_WorldObjectDefinition` to
//!   `BP_TransOnly_Barrel` (`SM_Prop_Barrel_Breakable_B`) and `BP_Uni_M_PlatformD`
//!   (`SM_TransformationPlatformC`). The static mesh is decoded from the install into the props
//!   cache with its material JSONs ([`static_prop`]).
//! - **The timing and effects** are the tool's: `HideDelay` 0.15 s then `HideFX2` (the body goes,
//!   `VFX_NS_Swirl_Impact` + sound), `SpawnDelay` 0.1 s then `SpawnFX2` (the object appears,
//!   spinning at `SpawnAngularVelocity` -600 deg/s yaw, facing the caster's way); at the end
//!   `UnspawnFX2` (object goes, swirl + `Transfiguration_Conjuration_Placement_Appear`), then after
//!   `RestoreDelay` 0.5 s `RestoreFX2` (the body is back, swirl + sound).
//!
//! `OPENHL_TRANSFORM_OBJECT=0` turns it off (the body stays visible, as before).

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use bevy::prelude::*;
use shared::combat::{Status, VictimClass};

use super::{Library, Played, filters_pass, intern, spawn_stage_system};

/// HL `BP_TransformationOverlandSpell` defaults.
pub const HIDE_DELAY_S: f32 = 0.15;
pub const SPAWN_DELAY_S: f32 = 0.1;
pub const RESTORE_DELAY_S: f32 = 0.5;
/// `SpawnAngularVelocity` / `CharacterSpawnAngularVelocity` / `PlayerSpawnAngularVelocity` Z
/// (UE yaw, deg/s).
pub const SPAWN_YAW_DEG_S: f32 = -600.0;
/// How fast the spawn spin dies away once the object rests (ours: HL leaves it to the physics
/// body's friction; half-life, s).
pub const SPIN_HALF_LIFE_S: f32 = 0.3;

/// The object HL turns an enemy (`ConjuredBarrel`) and a player (`Platform`) into.
pub const ENEMY_OBJECT: &str = "/Game/Environment/Objects/Interactables/SM_Prop_Barrel_Breakable_B";
pub const PLAYER_OBJECT: &str = "/Game/Environment/Objects/Meshes/SM_TransformationPlatformC";

/// The tool's chain key ([`super::spell_key`]).
const KEY: &str = "Transformation";

/// `OPENHL_TRANSFORM_OBJECT=0`: no object swap.
pub fn enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_TRANSFORM_OBJECT").is_ok_and(|v| v.trim() == "0"))
}

/// The HL object for a victim class (see the module docs).
pub fn object_for(class: VictimClass) -> &'static str {
    match class {
        VictimClass::Player => PLAYER_OBJECT,
        VictimClass::Character | VictimClass::Creature => ENEMY_OBJECT,
    }
}

pub(super) fn build(app: &mut App) {
    app.add_message::<crate::net::status::StatusEdge>().add_systems(Update, transform_bodies);
}

/// One transformation shown on a body.
#[derive(Component, Debug)]
pub struct TransformFx {
    pub t: f32,
    pub on: bool,
    /// `t` when the status ended.
    pub off_at: Option<f32>,
    pub object_path: &'static str,
    pub hidden: Vec<Entity>,
    pub object: Option<Entity>,
    pub hide_played: bool,
}

/// What happens at time `t` of a transformation (pure, for tests): (hide now, spawn now,
/// unspawn now, restore now) given what has happened already.
pub fn due(fx: &TransformFx) -> (bool, bool, bool, bool) {
    let hide = fx.on && !fx.hide_played && fx.t >= HIDE_DELAY_S;
    let spawn = fx.on && fx.hide_played && fx.object.is_none() && fx.t >= HIDE_DELAY_S + SPAWN_DELAY_S;
    let unspawn = !fx.on && fx.object.is_some();
    let restore = !fx.on && fx.off_at.is_some_and(|o| fx.t >= o + if fx.hide_played { RESTORE_DELAY_S } else { 0.0 });
    (hide, spawn, unspawn, restore)
}

/// The spinning object.
#[derive(Component)]
struct ObjectSpin {
    yaw_deg_s: f32,
}

/// Plays HL stage `name` of the Transformation tool at `pos` (its world systems and sounds).
pub fn play_stage_named(commands: &mut Commands, lib: &Library, name: &str, pos: Vec3, dir: Vec3, sfx: &mut MessageWriter<crate::sfx::SfxEvent>) -> Played {
    let mut out = Played::default();
    let Some((systems, events)) = lib.chains.get(KEY).and_then(|c| c.stages.get(name)) else { return out };
    for ev in events {
        sfx.write(crate::sfx::SfxEvent::at(intern(&ev.bank), crate::sfx::SfxTarget::Id(ev.id), pos));
        out.sound = true;
    }
    for st in systems.iter().filter(|s| filters_pass(&s.filters, lib.quality)) {
        // The play scope's shared seed (the transformed body / object event), as every stage.
        let seed = super::stage_seed(&super::current_scope(), super::fnv64(name.bytes()), &st.sys.path, 0, pos);
        out.effects.push(spawn_stage_system(commands, lib, &st.sys, &st.overrides, pos, dir, None, false, None, seed, None));
    }
    out
}

/// The static mesh `package` as a `props://<name>.glb` asset: decoded once from the install into
/// the props cache with its material JSONs (blocking; call off the main thread). None without an
/// install or on a decode error (logged).
pub fn static_prop(package: &str) -> Option<String> {
    let dir = crate::skel_native::props_dir()?;
    let name = package.rsplit('/').next()?.to_owned();
    let glb = dir.join(format!("{name}.glb"));
    let p = crate::world::direct::shared_provider().ok()?;
    if !glb.is_file() {
        let mesh = match hlassets::decode::staticmesh::decode(&p, package) {
            Ok(m) => m,
            Err(e) => {
                warn!("transformation: {package}: {e:#}");
                return None;
            }
        };
        let lod = mesh.lods.iter().find(|l| !l.positions.is_empty() && !l.indices.is_empty())?;
        let bytes = hlassets::export::glb::write_lod(&mesh, lod, &name);
        let mats: Vec<serde_json::Value> = mesh
            .materials
            .iter()
            .filter(|m| !m.material_name.is_empty())
            .filter_map(|m| m.material_path.as_ref().map(|path| serde_json::json!({"name": m.material_name, "material": path})))
            .collect();
        let side = serde_json::json!({"path": mesh.path, "static": true, "materials": mats});
        // Sidecar first (the material writer reads it), the glb last (its presence = done).
        std::fs::write(glb.with_extension("json"), serde_json::to_vec_pretty(&side).ok()?).ok()?;
        std::fs::write(&glb, bytes).ok()?;
    }
    match hlassets::export::skelcache::write_materials(&p, &glb, &dir) {
        Ok((written, failed)) => {
            crate::hlmaterial::note_files(&dir, &written);
            for f in failed {
                warn!("transformation: material {f}");
            }
        }
        Err(e) => warn!("transformation: materials of {name}: {e:#}"),
    }
    Some(format!("{}://{name}.glb", crate::skel_native::PROPS))
}

/// [`static_prop`] for each object, run once in the background; `Some(path)` when ready.
fn object_asset(package: &'static str) -> Option<String> {
    static READY: OnceLock<Mutex<HashMap<&'static str, Option<Option<String>>>>> = OnceLock::new();
    let m = READY.get_or_init(Default::default);
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    match g.get(package) {
        Some(Some(r)) => r.clone(),
        Some(None) => None,
        None => {
            g.insert(package, None);
            drop(g);
            std::thread::Builder::new()
                .name("transformation object".into())
                .spawn(move || {
                    let r = static_prop(package);
                    info!("transformation: HL object {package} -> {r:?}");
                    let m = READY.get_or_init(Default::default);
                    m.lock().unwrap_or_else(|e| e.into_inner()).insert(package, Some(r));
                })
                .ok();
            None
        }
    }
}

fn transform_bodies(
    mut commands: Commands,
    time: Res<Time>,
    lib: Option<Res<Library>>,
    assets: Res<AssetServer>,
    mut edges: MessageReader<crate::net::status::StatusEdge>,
    mut bodies: Query<(Entity, &mut TransformFx)>,
    classes: Query<&crate::net::status::HitClass>,
    children: Query<&Children>,
    visuals: Query<(), With<crate::play::CharacterVisual>>,
    mut vis: Query<&mut Visibility>,
    gts: Query<&GlobalTransform>,
    mut spins: Query<(&mut Transform, &mut ObjectSpin)>,
    mut sfx: MessageWriter<crate::sfx::SfxEvent>,
) {
    for ev in edges.read() {
        if ev.status != Status::Transformed || !enabled() {
            continue;
        }
        match bodies.get_mut(ev.body) {
            Ok((_, mut fx)) => {
                if ev.on && !fx.on {
                    // Transformed again during the restore: start over.
                    fx.on = true;
                    fx.off_at = None;
                    fx.t = HIDE_DELAY_S;
                } else if !ev.on && fx.on {
                    fx.on = false;
                    fx.off_at = Some(fx.t);
                }
            }
            Err(_) if ev.on => {
                let class = classes.get(ev.body).map_or(VictimClass::Character, |c| c.class);
                let object_path = object_for(class);
                let _ = object_asset(object_path);
                commands.entity(ev.body).try_insert(TransformFx { t: 0.0, on: true, off_at: None, object_path, hidden: vec![], object: None, hide_played: false });
            }
            Err(_) => {}
        }
    }
    let dt = time.delta_secs();
    for (mut tf, mut s) in &mut spins {
        tf.rotate_y((s.yaw_deg_s * dt).to_radians());
        s.yaw_deg_s *= 0.5f32.powf(dt / SPIN_HALF_LIFE_S);
    }
    let lib = lib.as_deref().filter(|l| l.ready());
    for (body, mut fx) in &mut bodies {
        fx.t += dt;
        let Ok(g) = gts.get(body) else { continue };
        let pos = g.translation();
        let feet = pos - Vec3::Y * shared::movement::FLOAT_HEIGHT;
        let fwd = g.forward().as_vec3();
        let (hide, spawn, unspawn, restore) = due(&fx);
        if hide {
            fx.hide_played = true;
            if let Some(lib) = lib {
                play_stage_named(&mut commands, lib, "Hide", pos, fwd, &mut sfx);
            }
            let hidden: Vec<Entity> = children.get(body).map(|c| c.iter().filter(|e| visuals.contains(*e)).collect()).unwrap_or_default();
            for e in &hidden {
                if let Ok(mut v) = vis.get_mut(*e) {
                    *v = Visibility::Hidden;
                }
            }
            fx.hidden = hidden;
        }
        if spawn && let Some(path) = object_asset(fx.object_path) {
            if let Some(lib) = lib {
                play_stage_named(&mut commands, lib, "Spawn", feet, fwd, &mut sfx);
            }
            // A child of the body: rides it (a transformed body can't move) and goes with it.
            let local = Transform::from_translation(Vec3::NEG_Y * shared::movement::FLOAT_HEIGHT);
            let o = commands
                .spawn((
                    Name::new("HL transformation object"),
                    WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(path))),
                    local,
                    Visibility::default(),
                    ObjectSpin { yaw_deg_s: -SPAWN_YAW_DEG_S },
                    ChildOf(body),
                ))
                .id();
            fx.object = Some(o);
        }
        if unspawn {
            if let Some(o) = fx.object.take() {
                if let Some(lib) = lib {
                    play_stage_named(&mut commands, lib, "Unspawn", feet, fwd, &mut sfx);
                }
                commands.entity(o).try_despawn();
            }
        }
        if restore {
            if let Some(lib) = lib.filter(|_| fx.hide_played) {
                play_stage_named(&mut commands, lib, "Restore", pos, fwd, &mut sfx);
            }
            for e in &fx.hidden {
                if let Ok(mut v) = vis.get_mut(*e) {
                    *v = Visibility::Inherited;
                }
            }
            commands.entity(body).try_remove::<TransformFx>();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fx(t: f32) -> TransformFx {
        TransformFx { t, on: true, off_at: None, object_path: ENEMY_OBJECT, hidden: vec![], object: None, hide_played: false }
    }

    /// HL's order: hide at 0.15 s, the object at 0.25 s; at the end the object goes at once and
    /// the body is back 0.5 s later.
    #[test]
    fn follows_hl_delays() {
        assert_eq!(due(&fx(0.1)), (false, false, false, false));
        assert_eq!(due(&fx(0.15)), (true, false, false, false));
        let hidden = TransformFx { hide_played: true, ..fx(0.2) };
        assert_eq!(due(&hidden), (false, false, false, false));
        let spawn = TransformFx { hide_played: true, ..fx(0.26) };
        assert_eq!(due(&spawn), (false, true, false, false));
        let ending = TransformFx { on: false, off_at: Some(3.0), hide_played: true, object: Some(Entity::PLACEHOLDER), ..fx(3.0) };
        assert_eq!(due(&ending), (false, false, true, false));
        let back = TransformFx { on: false, off_at: Some(3.0), hide_played: true, ..fx(3.5) };
        assert_eq!(due(&back), (false, false, false, true));
        // Ended before the body was ever hidden: nothing to wait for.
        let quick = TransformFx { on: false, off_at: Some(0.1), ..fx(0.1) };
        assert_eq!(due(&quick), (false, false, false, true));
    }

    #[test]
    fn objects_follow_hl_tables() {
        assert_eq!(object_for(VictimClass::Player), PLAYER_OBJECT);
        assert_eq!(object_for(VictimClass::Character), ENEMY_OBJECT);
        assert_eq!(object_for(VictimClass::Creature), ENEMY_OBJECT);
    }

    #[test]
    fn transform_bodies_initialises() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default())).add_message::<crate::sfx::SfxEvent>();
        build(&mut app);
        app.update();
    }
}
