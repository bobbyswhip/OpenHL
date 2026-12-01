//! Headless main-thread visibility benchmark (docs/design/render-performance.md, round 5).
//!
//! Spawns a synthetic world shaped like a streamed castle scene (N static meshes, part of them
//! with LOD `VisibilityRange`s or `NotShadowCaster`), one camera, a directional light with three
//! cascades and two shadowed spot lights, then times Bevy's main-thread visibility systems one by
//! one (`check_visibility_ranges`, `check_visibility_cpu_culling`, `check_dir_light_mesh_visibility`,
//! `check_point_light_mesh_visibility`) and the transform systems over a static scene.
//! No window, no GPU. The vendored `bevy_camera` / `bevy_light` patches switch with
//! `OPENHL_BEVY_FAST_CULL=0` (stock), so one binary gives both sides of an A/B.
//!
//! `cargo run --release -p client --example visbench --target-dir target\agents -- [meshes] [frames]`
//! Env: `VISBENCH_THREADS` (default: all cores), `VISBENCH_RANGED` (fraction with a VisibilityRange,
//! 0.5), `VISBENCH_NO_SHADOW` (0.4).

use std::{any::TypeId, time::Instant};

use bevy::{
    camera::{
        primitives::{Aabb, CascadesFrusta, Frustum},
        visibility::{
            check_visibility_cpu_culling, check_visibility_ranges, update_cull_spheres, CascadesVisibleEntities, CullSphere, InheritedVisibility, ViewVisibility, VisibilityClass,
            VisibilityRange, VisibleEntities, VisibleEntityRanges,
        },
        CameraProjection, PerspectiveProjection,
    },
    ecs::system::SystemId,
    light::{check_dir_light_mesh_visibility, check_point_light_mesh_visibility, NotShadowCaster},
    platform::collections::HashMap,
    prelude::*,
    tasks::{ComputeTaskPool, TaskPoolBuilder},
};

/// xorshift64*: deterministic, no dependency.
struct Rng(u64);
impl Rng {
    fn f(&mut self) -> f32 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        ((self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32) / (1u64 << 24) as f32
    }
    fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.f()
    }
}

fn env_f(k: &str, d: f32) -> f32 {
    std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d)
}

fn spawn_mesh(world: &mut World, rng: &mut Rng, ranged: f32, no_shadow: f32) -> Entity {
    // 70 % within 400 m of the camera (castle + grounds), the rest out to 1.2 km.
    let r = if rng.f() < 0.7 { rng.range(0.0, 400.0) } else { rng.range(400.0, 1200.0) };
    let a = rng.range(0.0, std::f32::consts::TAU);
    let pos = Vec3::new(r * a.cos(), rng.range(-5.0, 60.0), r * a.sin());
    let half = Vec3A::new(rng.range(0.1, 4.0), rng.range(0.1, 3.0), rng.range(0.1, 4.0));
    let tf = Transform::from_translation(pos).with_rotation(Quat::from_rotation_y(rng.range(0.0, std::f32::consts::TAU))).with_scale(Vec3::splat(rng.range(0.5, 2.0)));
    let mut e = world.spawn((
        Mesh3d(Handle::default()),
        Aabb { center: Vec3A::ZERO, half_extents: half },
        tf,
        GlobalTransform::from(tf),
        Visibility::default(),
        InheritedVisibility::VISIBLE,
        ViewVisibility::default(),
        mesh_class(),
    ));
    if rng.f() < ranged {
        // A LOD chain member: LOD0 [0, e), LODn [s, e) with e in 20..400 m.
        let end = rng.range(20.0, 400.0);
        let start = if rng.f() < 0.4 { 0.0 } else { end * 0.4 };
        e.insert(VisibilityRange { start_margin: start..start + 2.0, end_margin: end..end + 2.0, use_aabb: false });
    }
    if rng.f() < no_shadow {
        e.insert(NotShadowCaster);
    }
    e.id()
}

fn mesh_class() -> VisibilityClass {
    let mut v = VisibilityClass::default();
    v.push(TypeId::of::<Mesh3d>());
    v
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let n: usize = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(180_000);
    let frames: usize = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(120);
    let threads = std::env::var("VISBENCH_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or_else(|| std::thread::available_parallelism().map_or(8, |n| n.get()));
    ComputeTaskPool::get_or_init(|| TaskPoolBuilder::new().num_threads(threads).build());
    let ranged = env_f("VISBENCH_RANGED", 0.5);
    let no_shadow = env_f("VISBENCH_NO_SHADOW", 0.4);

    // The patch's switch is normally read by `VisibilityPlugin`, which this bench doesn't add.
    let fast = std::env::var("OPENHL_BEVY_FAST_CULL").map_or(true, |v| v != "0");
    bevy::camera::visibility::FAST_CULL.store(fast, std::sync::atomic::Ordering::Relaxed);
    let mut world = World::new();
    world.init_resource::<VisibleEntityRanges>();
    world.register_required_components::<VisibilityRange, bevy::camera::visibility::VisibilityRangeMask>();
    world.register_required_components::<Mesh3d, CullSphere>();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut ents: Vec<Entity> = (0..n).map(|_| spawn_mesh(&mut world, &mut rng, ranged, no_shadow)).collect();
    // Scramble table order vs entity ids like streaming does (despawn / respawn 25 %).
    for _ in 0..n / 4 {
        let k = (rng.f() * ents.len() as f32) as usize % ents.len();
        world.despawn(ents[k]);
        ents[k] = spawn_mesh(&mut world, &mut rng, ranged, no_shadow);
    }

    // Camera at the origin, 1.7 m up, looking down -Z.
    let proj = PerspectiveProjection { fov: 70f32.to_radians(), aspect_ratio: 16.0 / 9.0, near: 0.1, far: 2500.0, ..default() };
    let cam_tf = GlobalTransform::from(Transform::from_xyz(0.0, 1.7, 0.0).looking_to(-Vec3::Z, Vec3::Y));
    let cam = world.spawn((Camera::default(), Projection::Perspective(proj.clone()), cam_tf, InheritedVisibility::VISIBLE, ViewVisibility::default())).id();
    world.entity_mut(cam).insert(proj.compute_frustum(&cam_tf));

    // Sun with 3 cascades (orthographic boxes along the view: 0-40, 40-120, 120-360 m).
    let sun_dir = Vec3::new(-0.4, -0.8, -0.45).normalize();
    let sun_view = Mat4::look_to_rh(Vec3::ZERO, sun_dir, Vec3::Y);
    let mut cascades = vec![];
    for (near, far) in [(0.0f32, 40.0f32), (40.0, 120.0), (120.0, 360.0)] {
        let c = Vec3::new(0.0, 1.7, -(near + far) * 0.5);
        let h = (far - near) * 0.5 + far * 0.7;
        let cv = sun_view.transform_point3(c);
        let ortho = Mat4::orthographic_rh(cv.x - h, cv.x + h, cv.y - h, cv.y + h, -cv.z - 600.0, -cv.z + 600.0);
        cascades.push(Frustum(bevy::math::primitives::ViewFrustum::from_clip_from_world(&(ortho * sun_view))));
    }
    let mut frusta = CascadesFrusta::default();
    frusta.frusta.insert(cam, cascades);
    world.spawn((DirectionalLight { shadow_maps_enabled: true, ..default() }, frusta, CascadesVisibleEntities::default(), ViewVisibility::VISIBLE, InheritedVisibility::VISIBLE));

    // Two shadowed spot lights in view (the nearest local lights HL would shadow).
    for x in [-6.0f32, 7.0] {
        let tf = Transform::from_xyz(x, 6.0, -12.0).looking_to(Vec3::new(0.0, -1.0, -0.3), Vec3::Y);
        let gtf = GlobalTransform::from(tf);
        let spot = SpotLight { shadow_maps_enabled: true, range: 20.0, outer_angle: 0.8, ..default() };
        let fr = PerspectiveProjection { fov: 1.6, aspect_ratio: 1.0, near: 0.1, far: 20.0, ..default() }.compute_frustum(&gtf);
        world.spawn((spot, tf, gtf, fr, InheritedVisibility::VISIBLE, ViewVisibility::default(), bevy::camera::primitives::Sphere { center: Vec3A::ZERO, radius: 20.0 }));
    }

    println!("visbench: {n} meshes ({:.0} % ranged, {:.0} % no shadow), {threads} threads, {frames} frames, fast cull {fast}", ranged * 100.0, no_shadow * 100.0);

    // Registered systems keep their `Local`s and change ticks between frames, like in a schedule.
    let systems: [(&'static str, SystemId); 6] = [
        ("update_cull_spheres", world.register_system(update_cull_spheres)),
        ("check_visibility_ranges", world.register_system(check_visibility_ranges)),
        ("check_visibility_cpu_culling", world.register_system(check_visibility_cpu_culling)),
        ("check_dir_light_mesh_visibility", world.register_system(check_dir_light_mesh_visibility)),
        ("check_point_light_mesh_visibility", world.register_system(check_point_light_mesh_visibility)),
        ("transform: sync_simple_transforms", world.register_system(bevy::transform::systems::sync_simple_transforms)),
    ];
    let mut times: HashMap<&'static str, Vec<f64>> = HashMap::default();
    for f in 0..frames + 5 {
        // Walk the camera forward slowly (frusta follow; cascades stay put, as they would within a frame).
        let tf = GlobalTransform::from(Transform::from_xyz(0.0, 1.7, -(f as f32) * 0.05).looking_to(-Vec3::Z, Vec3::Y));
        world.entity_mut(cam).insert((tf, proj.compute_frustum(&tf)));
        for (name, id) in systems.iter() {
            let t = Instant::now();
            world.run_system(*id).expect("visbench system");
            if f >= 5 {
                times.entry(name).or_default().push(t.elapsed().as_secs_f64() * 1000.0);
            }
        }
        world.clear_trackers();
    }
    let mut total = 0.0;
    for (name, _) in systems.iter() {
        let mut v = times.remove(name).unwrap_or_default();
        v.sort_by(f64::total_cmp);
        let mean = v.iter().sum::<f64>() / v.len().max(1) as f64;
        total += mean;
        println!("  {name:<36} mean {mean:6.2} ms  p50 {:6.2}  p90 {:6.2}", v[v.len() / 2], v[v.len() * 9 / 10]);
    }
    let vis = world.query::<&VisibleEntities>().iter(&world).map(|v| v.len(TypeId::of::<Mesh3d>())).sum::<usize>();
    let casc: Vec<usize> = world.query::<&CascadesVisibleEntities>().iter(&world).flat_map(|c| c.entities.values().flat_map(|v| v.iter().map(|x| x.entities.len())).collect::<Vec<_>>()).collect();
    let spots: Vec<usize> = world.query::<&bevy::camera::visibility::VisibleMeshEntities>().iter(&world).map(|v| v.entities.len()).collect();
    println!("  total {total:.2} ms | camera visible {vis}, cascades {casc:?}, spots {spots:?}");
}
