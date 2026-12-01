//! System-RAM census (RC48 gate render-161: client working set 9-15 GB, private up to 22.7 GB).
//!
//! `OPENHL_RAM_CENSUS=1` (or `OPENHL_FRAME_PHASES=1`): every 15 s one `ram census:` line with
//! the process working set / commit, the Rust heap, and the CPU-side bytes still held by
//! `Assets<Mesh>` and `Assets<Image>` (data that stays in the main world after the GPU upload:
//! `RenderAssetUsages::MAIN_WORLD`), grouped by asset path root so the holder is named. Off by
//! default: it walks every mesh and image (~16k / ~7k in the castle, a few ms every 15 s).

use std::collections::HashMap;

use bevy::prelude::*;

pub struct RamCensusPlugin;

pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        std::env::var("OPENHL_RAM_CENSUS").is_ok_and(|v| v.trim() == "1") || std::env::var("OPENHL_FRAME_PHASES").is_ok_and(|v| v.trim() == "1")
    })
}

impl Plugin for RamCensusPlugin {
    fn build(&self, app: &mut App) {
        if enabled() {
            app.add_systems(Last, (census, holders));
        }
    }
}

/// CPU bytes of a mesh's main-world copy (0 once it moved to the render world).
pub fn mesh_cpu_bytes(m: &Mesh) -> usize {
    let mut b = 0;
    if let Ok(attrs) = m.try_attributes() {
        for (_, v) in attrs {
            b += v.get_bytes().len();
        }
    }
    if let Ok(i) = m.try_indices() {
        b += match i {
            bevy::mesh::Indices::U16(v) => v.len() * 2,
            bevy::mesh::Indices::U32(v) => v.len() * 4,
        };
    }
    b
}

/// The holder group of an asset: the start of its path under the cache (`rt/<kind>/…`) and its
/// file extension, or `runtime` for assets added in code.
fn group(server: &AssetServer, id: impl Into<bevy::asset::UntypedAssetId>) -> String {
    match server.get_path(id.into()) {
        Some(p) => {
            let s = p.path().to_string_lossy().replace('\\', "/");
            let parts: Vec<&str> = s.split('/').filter(|c| !c.is_empty() && !c.contains(':')).collect();
            let start = parts.iter().position(|c| *c == "rt").map_or(parts.len().saturating_sub(2), |i| i + 1);
            let tail: Vec<&str> = parts[start.min(parts.len())..].iter().take(2).copied().collect();
            let ext = s.rsplit('.').next().unwrap_or("").to_string();
            format!("{}[{ext}]", tail.join("/"))
        }
        None => "runtime".into(),
    }
}

fn mib(b: usize) -> f64 {
    b as f64 / (1024.0 * 1024.0)
}

fn top(map: HashMap<String, (usize, usize)>, n: usize) -> String {
    let mut v: Vec<_> = map.into_iter().filter(|(_, (_, b))| *b > 0).collect();
    v.sort_by(|a, b| b.1.1.cmp(&a.1.1));
    v.iter().take(n).map(|(k, (c, b))| format!("{k} {c}x {:.0}", mib(*b))).collect::<Vec<_>>().join(", ")
}

#[allow(clippy::too_many_arguments)]
fn census(
    time: Res<Time<Real>>,
    mut last: Local<f32>,
    meshes: Res<Assets<Mesh>>,
    images: Res<Assets<Image>>,
    clips: Res<Assets<AnimationClip>>,
    server: Res<AssetServer>,
    colliders: Query<(&avian3d::prelude::Collider, Option<&avian3d::prelude::Position>, Option<&GlobalTransform>), With<crate::world::LevelCollider>>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
) {
    let now = time.elapsed_secs();
    if now - *last < 15.0 {
        return;
    }
    *last = now;
    let t0 = std::time::Instant::now();
    let (mut m_n, mut m_cpu_n, mut m_b) = (0usize, 0usize, 0usize);
    let mut m_groups: HashMap<String, (usize, usize)> = HashMap::new();
    for (id, m) in meshes.iter() {
        m_n += 1;
        let b = mesh_cpu_bytes(m);
        if b > 0 {
            m_cpu_n += 1;
            m_b += b;
            let e = m_groups.entry(group(&server, id)).or_default();
            e.0 += 1;
            e.1 += b;
        }
    }
    let (mut i_n, mut i_cpu_n, mut i_b) = (0usize, 0usize, 0usize);
    let mut i_groups: HashMap<String, (usize, usize)> = HashMap::new();
    for (id, img) in images.iter() {
        i_n += 1;
        let b = img.data.as_ref().map_or(0, |d| d.len());
        if b > 0 {
            i_cpu_n += 1;
            i_b += b;
            let e = i_groups.entry(group(&server, id)).or_default();
            e.0 += 1;
            e.1 += b;
        }
    }
    let (ws, virt) = process_mem();
    let heap = crate::HEAP_LIVE.load(std::sync::atomic::Ordering::Relaxed).max(0) as usize;
    info!(
        "ram census t={now:.0}s: working set {:.0} MiB, virtual {:.0} MiB | rust heap {:.0} MiB live | meshes {m_n} ({m_cpu_n} with CPU data: {:.0} MiB) | images {i_n} ({i_cpu_n} with CPU data: {:.0} MiB) | clips {} | heap not in mesh/image data {:.0} MiB | census {:.1} ms",
        mib(ws),
        mib(virt),
        mib(heap),
        mib(m_b),
        mib(i_b),
        clips.len(),
        mib(heap.saturating_sub(m_b + i_b)),
        t0.elapsed().as_secs_f32() * 1000.0
    );
    // Level colliders: unique trimesh shapes (parry's own heap estimate), by the distance of their
    // nearest instance from the camera.
    let cam = cams.iter().next().map(GlobalTransform::translation).unwrap_or_default();
    let mut shapes: HashMap<usize, (usize, f32)> = HashMap::new();
    let (mut bodies, mut other) = (0usize, 0usize);
    for (c, pos, gt) in &colliders {
        bodies += 1;
        let sh = c.shape_scaled();
        let Some(tm) = sh.as_trimesh() else {
            other += 1;
            continue;
        };
        let at = pos.map(|p| p.0).or(gt.map(GlobalTransform::translation)).unwrap_or(cam);
        let d = at.distance(cam);
        let key = std::sync::Arc::as_ptr(&sh.0) as *const () as usize;
        let e = shapes.entry(key).or_insert((tm.heap_memory_size(), f32::MAX));
        e.1 = e.1.min(d);
    }
    let mut buckets = [(0usize, 0usize); 4];
    for (b, d) in shapes.values() {
        let i = if *d < 150.0 { 0 } else if *d < 300.0 { 1 } else if *d < 600.0 { 2 } else { 3 };
        buckets[i].0 += 1;
        buckets[i].1 += b;
    }
    let tot: usize = buckets.iter().map(|b| b.1).sum();
    info!(
        "ram census colliders: {bodies} level bodies ({other} not trimesh), {} unique trimeshes {:.0} MiB | nearest instance <150 m: {} {:.0} MiB, 150-300 m: {} {:.0} MiB, 300-600 m: {} {:.0} MiB, >600 m: {} {:.0} MiB",
        shapes.len(),
        mib(tot),
        buckets[0].0,
        mib(buckets[0].1),
        buckets[1].0,
        mib(buckets[1].1),
        buckets[2].0,
        mib(buckets[2].1),
        buckets[3].0,
        mib(buckets[3].1)
    );
    info!("ram census mimalloc: {}", mimalloc_stats());
    info!("ram census meshes by holder (count, MiB): {}", top(m_groups, 12));
    info!("ram census images by holder (count, MiB): {}", top(i_groups, 12));
}

/// Perf-2: who holds the mesh / material / image assets (every 15 s with the census): the live
/// entities (parked ones too), the tier loader (active and warm tiers' glbs and prepared parts),
/// the material library, the texture streamer, and the rest by asset path. After an area round
/// trip the rest is what nothing on screen or in the loader needs.
pub(crate) fn holders(world: &mut World) {
    use bevy::ecs::{entity_disabling::Disabled, query::Allow};
    use bevy::gltf::{Gltf, GltfMesh};
    use std::collections::HashSet;
    let now = world.resource::<Time<Real>>().elapsed_secs();
    let mut last = world.get_resource_or_insert_with(HolderClock::default);
    if now - last.0 < 15.0 {
        return;
    }
    last.0 = now;
    let t0 = std::time::Instant::now();
    let e_mesh: HashSet<AssetId<Mesh>> = world.query_filtered::<&Mesh3d, Allow<Disabled>>().iter(world).map(|m| m.id()).collect();
    let e_mat: HashSet<AssetId<StandardMaterial>> =
        world.query_filtered::<&MeshMaterial3d<StandardMaterial>, Allow<Disabled>>().iter(world).map(|m| m.id()).collect();
    let (mut t_mesh, mut w_mesh, mut w_mat) = (HashSet::new(), HashSet::new(), HashSet::<AssetId<StandardMaterial>>::new());
    if let Some(t) = world.get_resource::<crate::world::tier::Tiers>() {
        t_mesh = t.active_mesh_ids();
        for (_, set) in t.warm_mesh_sets() {
            w_mesh.extend(set);
        }
        let (ag, wg, wm) = t.census_holders();
        w_mat.extend(wm);
        let (gltfs, gm) = (world.resource::<Assets<Gltf>>(), world.resource::<Assets<GltfMesh>>());
        let prim = |ids: &[AssetId<Gltf>], out: &mut HashSet<AssetId<Mesh>>| {
            for g in ids.iter().filter_map(|id| gltfs.get(*id)) {
                for m in g.meshes.iter().filter_map(|h| gm.get(h)) {
                    out.extend(m.primitives.iter().map(|p| p.mesh.id()));
                }
            }
        };
        prim(&ag, &mut t_mesh);
        prim(&wg, &mut w_mesh);
    }
    let lib_mat = crate::hlmaterial::built_material_ids(world);
    let server = world.resource::<AssetServer>().clone();
    let (meshes, mats, images) = (world.resource::<Assets<Mesh>>(), world.resource::<Assets<StandardMaterial>>(), world.resource::<Assets<Image>>());
    let mut m_other: HashMap<String, (usize, usize)> = HashMap::new();
    let (mut m_e, mut m_t, mut m_w, mut m_o) = (0, 0, 0, 0);
    for (id, m) in meshes.iter() {
        if e_mesh.contains(&id) {
            m_e += 1;
        } else if t_mesh.contains(&id) {
            m_t += 1;
        } else if w_mesh.contains(&id) {
            m_w += 1;
        } else {
            m_o += 1;
            let e = m_other.entry(group(&server, id)).or_default();
            e.0 += 1;
            e.1 += mesh_cpu_bytes(m).max(1);
        }
    }
    let mut mat_imgs: HashSet<AssetId<Image>> = HashSet::new();
    let (mut s_e, mut s_l, mut s_w, mut s_o) = (0, 0, 0, 0);
    for (id, m) in mats.iter() {
        mat_imgs.extend(crate::texstream::tex_fields(m).into_iter().flatten().map(Handle::id));
        if e_mat.contains(&id) {
            s_e += 1;
        } else if lib_mat.contains(&id) {
            s_l += 1;
        } else if w_mat.contains(&id) {
            s_w += 1;
        } else {
            s_o += 1;
        }
    }
    let ts = world.get_resource::<crate::texstream::TexStream>();
    let mut i_other: HashMap<String, (usize, usize)> = HashMap::new();
    let (mut i_m, mut i_s, mut i_o) = (0, 0, 0);
    for (id, img) in images.iter() {
        if mat_imgs.contains(&id) {
            i_m += 1;
        } else if ts.is_some_and(|t| t.owns(id)) {
            i_s += 1;
        } else {
            i_o += 1;
            let e = i_other.entry(group(&server, id)).or_default();
            e.0 += 1;
            e.1 += img.data.as_ref().map_or(1, |d| d.len().max(1));
        }
    }
    info!(
        "ram census holders t={now:.0}s: meshes {} = entities {m_e} + tier parts/glbs {m_t} + warm tiers {m_w} + other {m_o} | standard materials {} = entities {s_e} + library {s_l} + warm tiers {s_w} + other {s_o} | images {} = in a standard material {i_m} + streamer-only {i_s} + other {i_o} | {:.1} ms",
        meshes.len(),
        mats.len(),
        images.len(),
        t0.elapsed().as_secs_f32() * 1000.0
    );
    info!("ram census holders other meshes (count, MiB): {}", top_n(m_other, 10));
    info!("ram census holders other images (count, MiB): {}", top_n(i_other, 10));
}

#[derive(Resource, Default)]
struct HolderClock(f32);

/// [`top`] that keeps zero-byte groups (counts matter here).
fn top_n(map: HashMap<String, (usize, usize)>, n: usize) -> String {
    let mut v: Vec<_> = map.into_iter().collect();
    v.sort_by(|a, b| b.1.0.cmp(&a.1.0));
    v.iter().take(n).map(|(k, (c, b))| format!("{k} {c}x {:.0}", mib(*b))).collect::<Vec<_>>().join(", ")
}

/// mimalloc's own counters (reserved / committed / purged ...): how much of the commit outside
/// the live Rust heap the allocator itself holds.
#[cfg(not(feature = "system-alloc"))]
fn mimalloc_stats() -> String {
    use std::os::raw::{c_char, c_void};
    unsafe extern "C" {
        fn mi_stats_print_out(out: Option<unsafe extern "C" fn(*const c_char, *mut c_void)>, arg: *mut c_void);
    }
    unsafe extern "C" fn sink(msg: *const c_char, arg: *mut c_void) {
        // SAFETY: `arg` is the `String` below; mimalloc passes a NUL-terminated line.
        let out = unsafe { &mut *(arg as *mut String) };
        out.push_str(&unsafe { std::ffi::CStr::from_ptr(msg) }.to_string_lossy());
    }
    let mut out = String::new();
    // SAFETY: plain C call; `sink` only appends to `out`, which outlives the call.
    unsafe { mi_stats_print_out(Some(sink), &mut out as *mut String as *mut c_void) };
    out.lines()
        .filter(|l| ["reserved", "committed", "reset", "purged", "pages", "segments", "abandoned", "heap stats", "touched", "process"].iter().any(|k| l.contains(k)))
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join(" | ")
}

#[cfg(feature = "system-alloc")]
fn mimalloc_stats() -> String {
    String::new()
}

fn process_mem() -> (usize, usize) {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let mut s = System::new();
    let pid = Pid::from_u32(std::process::id());
    s.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), false, ProcessRefreshKind::nothing().with_memory());
    s.process(pid).map_or((0, 0), |p| (p.memory() as usize, p.virtual_memory() as usize))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::asset::RenderAssetUsages;
    use bevy::mesh::{Indices, PrimitiveTopology};

    #[test]
    fn mesh_cpu_bytes_counts_attributes_and_indices() {
        let mut m = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
        m.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0f32; 3]; 4]);
        m.insert_indices(Indices::U16(vec![0, 1, 2, 2, 1, 3]));
        assert_eq!(mesh_cpu_bytes(&m), 4 * 12 + 6 * 2);
    }

    #[test]
    fn census_system_initialises_in_world() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()));
        app.init_asset::<Mesh>().init_asset::<Image>().init_asset::<AnimationClip>();
        app.add_systems(Last, census);
        app.update();
    }

    #[test]
    fn holders_census_runs_in_world() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()));
        app.init_asset::<Mesh>().init_asset::<Image>().init_asset::<StandardMaterial>();
        app.insert_resource(HolderClock(-100.0));
        let mesh = app.world_mut().resource_mut::<Assets<Mesh>>().add(Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default()));
        let mat = app.world_mut().resource_mut::<Assets<StandardMaterial>>().add(StandardMaterial::default());
        app.world_mut().spawn((Mesh3d(mesh), MeshMaterial3d(mat)));
        app.add_systems(Last, holders);
        app.update();
        assert!(app.world().resource::<HolderClock>().0 > -100.0);
    }
}
