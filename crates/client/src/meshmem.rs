//! Mesh memory (docs/design/hardware-scaling.md §6): the main-world copy of a world mesh is
//! released once it is on the GPU and its load-time readers are done.
//!
//! Bevy keeps a `MAIN_WORLD | RENDER_WORLD` mesh twice: the asset in `Assets<Mesh>` and the
//! vertex / index slabs on the GPU. The world's pool meshes (tier glbs) were ~620 MiB of the
//! Rust heap at the castle spawn, read again only by a few rare paths. A released mesh is a
//! standard render-world-only mesh (`RenderAssetUsages::RENDER_WORLD`, data extracted, Bevy's
//! `final_aabb` kept): its handle, its GPU copy and every entity drawing it are untouched, and no
//! asset event is sent (nothing is uploaded again).
//!
//! What stays of a released mesh ([`Facts`]): its vertex layout (an empty mesh with the same
//! attributes, topology and index width, shared per layout: pipeline warm-up and `hlmaterial`
//! read it), its sizes (VRAM accounting), its texel density (texture streaming) and its first
//! vertex colour (`MM_MaskedProxies` picks its texture set from it).
//!
//! A reader that needs the vertices of a released mesh later (a trimesh collider built when the
//! player comes near, a mirrored copy for another tier, a translucent merge, a path ribbon) reads
//! them from the glb again ([`read`] on the main thread, [`ThawRef`] on a task): the same loader
//! code, so the same data.
//!
//! Who asks: `world::tier` for a tier's meshes once it is spawned and its colliders are built
//! ([`MeshMem::release_when_idle`]), and for mirrored copies ([`MeshMem::release_unread`]).
//! Held back: meshes `hlmaterial` may still change (vertex colours it has not judged yet, a
//! pending tangent fix) until their first material is applied ([`MeshMem::material_applied`]);
//! translucent merge sources ([`MeshMem::keep`]); skinned / morphed / non-indexed meshes.
//!
//! `OPENHL_MESH_RELEASE=0` keeps every copy (A/B). The glitch tagger picks against mesh
//! triangles, so `OPENHL_GLITCH_TAGGER=1` keeps them too. `OPENHL_MESH_THAW_CHECK=1` (dev) reads
//! every mesh back from its glb before releasing it and compares it with the live copy.

use std::{
    borrow::Cow,
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

use bevy::{
    asset::{AssetPath, RenderAssetUsages},
    mesh::{Indices, PrimitiveTopology, VertexAttributeValues},
    platform::{
        collections::{HashMap, HashSet},
        time::Instant,
    },
    prelude::*,
};

pub struct MeshMemPlugin;

impl Plugin for MeshMemPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<MeshMem>();
        if enabled() {
            app.add_systems(First, release_step);
        }
    }

    /// (After every plugin is built: the render app exists by now, if this app has one.)
    #[cfg(not(target_arch = "wasm32"))]
    fn finish(&self, app: &mut App) {
        use bevy::render::{ExtractSchedule, RenderApp, render_asset::AssetExtractionSystems};
        if !enabled() {
            return;
        }
        let extracted = app.world().resource::<MeshMem>().extracted.clone();
        if let Some(render) = app.get_sub_app_mut(RenderApp) {
            render.insert_resource(extracted).add_systems(ExtractSchedule, note_extracted.after(AssetExtractionSystems));
        }
    }
}

/// Meshes the render world took a copy of, as reported by the extraction itself: a mesh is only
/// released once the copy of its latest version is known to exist (never on timing alone: an
/// extraction that did not run would leave the mesh on no side at all).
#[derive(Resource, Clone, Default)]
struct Extracted(Arc<std::sync::Mutex<Vec<AssetId<Mesh>>>>);

#[cfg(not(target_arch = "wasm32"))]
fn note_extracted(assets: Res<bevy::render::render_asset::ExtractedAssets<bevy::render::mesh::RenderMesh>>, out: Res<Extracted>) {
    if !assets.extracted.is_empty() {
        out.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend(assets.extracted.iter().map(|(id, _)| *id));
    }
}

/// `OPENHL_MESH_RELEASE=0` (or the glitch tagger): nothing is released.
pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_MESH_RELEASE").map_or(true, |v| v.trim() != "0") && !std::env::var("OPENHL_GLITCH_TAGGER").is_ok_and(|v| v.trim() == "1"))
}

fn thaw_check() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_MESH_THAW_CHECK").is_ok_and(|v| v.trim() == "1"))
}

/// Whether a mesh's vertex data is in the main world (false: extracted to the render world;
/// Bevy's plain accessors panic on it).
pub fn readable(m: &Mesh) -> bool {
    m.try_attributes().is_ok()
}

/// Frames between the last known change of a mesh and its release: an asset event queued after
/// `PostUpdate` is sent (and extracted) one frame late.
const SETTLE_FRAMES: u32 = 3;
/// Main-thread time per frame for releases (the texel density walks every triangle once).
const BUDGET_MS: f32 = 2.0;

/// What is kept of a released mesh.
pub struct Facts {
    /// An empty mesh with the released one's attributes, topology and index width.
    pub layout: Arc<Mesh>,
    pub vertices: u32,
    pub vertex_size: u32,
    pub indices: u32,
    /// `texstream`'s metres per UV unit.
    pub density: f32,
    /// Red of the first HL vertex colour (`hlmaterial::proxy_variant`).
    pub vc0: Option<u8>,
}

impl Facts {
    /// The mesh's size as the client's VRAM accounting counts it.
    pub fn gpu_bytes(&self) -> u64 {
        self.vertices as u64 * self.vertex_size as u64 + self.indices as u64 * 4
    }

    fn of(m: &Mesh, layouts: &mut HashMap<String, Arc<Mesh>>) -> Facts {
        let mut key = format!("{:?}/{}", m.primitive_topology(), m.indices().map_or(0, |i| if matches!(i, Indices::U16(_)) { 16 } else { 32 }));
        for (a, _) in m.attributes() {
            key.push_str(&format!("/{}:{:?}", a.name, a.format));
        }
        let layout = layouts
            .entry(key)
            .or_insert_with(|| {
                let mut s = Mesh::new(m.primitive_topology(), RenderAssetUsages::default());
                for (a, v) in m.attributes() {
                    s.insert_attribute(*a, empty_like(v));
                }
                match m.indices() {
                    Some(Indices::U16(_)) => s.insert_indices(Indices::U16(vec![])),
                    Some(Indices::U32(_)) => s.insert_indices(Indices::U32(vec![])),
                    None => {}
                }
                Arc::new(s)
            })
            .clone();
        #[cfg(not(target_arch = "wasm32"))]
        let vc0 = match m.attribute(crate::hlmaterial::layers::ATTRIBUTE_HL_VC) {
            Some(VertexAttributeValues::Unorm8x4(v)) => v.first().map(|c| c[0]),
            _ => None,
        };
        #[cfg(target_arch = "wasm32")]
        let vc0 = None;
        Facts {
            layout,
            vertices: m.count_vertices() as u32,
            vertex_size: m.get_vertex_size() as u32,
            indices: m.indices().map_or(0, |i| i.len() as u32),
            #[cfg(not(target_arch = "wasm32"))]
            density: crate::texstream::mesh_density(m),
            #[cfg(target_arch = "wasm32")]
            density: 0.0,
            vc0,
        }
    }
}

fn empty_like(v: &VertexAttributeValues) -> VertexAttributeValues {
    use VertexAttributeValues as V;
    macro_rules! empty {
        ($($n:ident),*) => { match v { $(V::$n(_) => V::$n(Vec::new()),)* } };
    }
    empty!(
        Uint8, Uint8x2, Uint8x4, Sint8, Sint8x2, Sint8x4, Unorm8, Unorm8x2, Unorm8x4, Snorm8, Snorm8x2, Snorm8x4, Uint16, Uint16x2, Uint16x4, Sint16, Sint16x2, Sint16x4, Unorm16, Unorm16x2, Unorm16x4, Snorm16, Snorm16x2, Snorm16x4, Float16, Float16x2, Float16x4, Float32, Float32x2, Float32x3, Float32x4, Uint32, Uint32x2, Uint32x3, Uint32x4, Sint32, Sint32x2, Sint32x3, Sint32x4, Float64, Float64x2, Float64x3, Float64x4, Unorm10_10_10_2, Unorm8x4Bgra
    )
}

/// A mesh the release applies to: an uploaded, indexed triangle list of plain vertices. Skinned
/// and morphed meshes stay (their readers: cloth, body surfaces, faces, joint compaction).
pub fn releasable(m: &Mesh) -> bool {
    readable(m)
        && m.asset_usage.contains(RenderAssetUsages::RENDER_WORLD)
        && m.primitive_topology() == PrimitiveTopology::TriangleList
        && !m.has_morph_targets()
        && !m.contains_attribute(Mesh::ATTRIBUTE_JOINT_INDEX)
        && !m.contains_attribute(Mesh::ATTRIBUTE_JOINT_WEIGHT)
        && matches!(m.attribute(Mesh::ATTRIBUTE_POSITION), Some(VertexAttributeValues::Float32x3(_)))
        && m.indices().is_some()
}

/// `hlmaterial` may still change this mesh when its first material is applied.
fn awaits_material(m: &Mesh) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    let vc = m.contains_attribute(crate::hlmaterial::layers::ATTRIBUTE_HL_VC);
    #[cfg(target_arch = "wasm32")]
    let vc = false;
    vc || crate::hlmaterial::needs_fix(m)
}

#[derive(Resource, Default)]
pub struct MeshMem {
    facts: HashMap<AssetId<Mesh>, Facts>,
    layouts: HashMap<String, Arc<Mesh>>,
    /// (mesh, frame it was queued, read back from its glb when needed).
    queue: VecDeque<(AssetId<Mesh>, u32, bool)>,
    /// Asked for, waiting for their first material.
    waiting: HashMap<AssetId<Mesh>, bool>,
    asked: HashSet<AssetId<Mesh>>,
    applied: HashSet<AssetId<Mesh>>,
    keep: HashSet<AssetId<Mesh>>,
    /// Mirrored copies by source mesh (shared by every tier).
    flips: HashMap<AssetId<Mesh>, AssetId<Mesh>>,
    /// ...and the source of each (a released copy is read back as its source, mirrored).
    flip_src: HashMap<AssetId<Mesh>, AssetId<Mesh>>,
    /// Added or modified, and the render world has not reported its copy of that version yet.
    dirty: HashSet<AssetId<Mesh>>,
    extracted: Extracted,
    frame: u32,
    released: u64,
    released_bytes: u64,
    stayed: u64,
    mismatched: u64,
}

impl MeshMem {
    /// The tier is done reading this pool mesh: release it once nothing can change it any more.
    /// It must be a glb primitive (readers that need it later read the glb again).
    pub fn release_when_idle(&mut self, id: AssetId<Mesh>) {
        self.ask(id, true);
    }

    /// As [`Self::release_when_idle`] for a mesh made in code whose vertices nothing reads again
    /// (a mirrored copy).
    pub fn release_unread(&mut self, id: AssetId<Mesh>) {
        self.ask(id, false);
    }

    fn ask(&mut self, id: AssetId<Mesh>, from_glb: bool) {
        if enabled() && self.asked.insert(id) {
            self.queue.push_back((id, self.frame, from_glb));
        }
    }

    /// This mesh is read again and again (a translucent merge source): it stays.
    pub fn keep(&mut self, id: AssetId<Mesh>) {
        self.keep.insert(id);
    }

    /// `hlmaterial` applied a material to an entity drawing this mesh: its tangent fix and its
    /// vertex-colour decision are made.
    pub fn material_applied(&mut self, id: AssetId<Mesh>) {
        if self.applied.insert(id)
            && let Some(from_glb) = self.waiting.remove(&id)
        {
            self.queue.push_back((id, self.frame, from_glb));
        }
    }

    pub fn facts(&self, id: AssetId<Mesh>) -> Option<&Facts> {
        self.facts.get(&id)
    }

    /// The mirrored copy of `src` some tier already made, if it is still loaded.
    pub fn flip(&mut self, meshes: &mut Assets<Mesh>, src: AssetId<Mesh>) -> Option<Handle<Mesh>> {
        if !enabled() {
            return None;
        }
        let h = self.flips.get(&src).and_then(|f| meshes.get_strong_handle(*f));
        if h.is_none() {
            self.flips.remove(&src);
        }
        h
    }

    pub fn note_flip(&mut self, src: AssetId<Mesh>, flipped: AssetId<Mesh>) {
        self.flips.insert(src, flipped);
        self.flip_src.insert(flipped, src);
    }

    fn forget(&mut self, id: AssetId<Mesh>) {
        self.facts.remove(&id);
        self.waiting.remove(&id);
        self.asked.remove(&id);
        self.applied.remove(&id);
        self.keep.remove(&id);
        self.flips.remove(&id);
        self.flip_src.remove(&id);
        self.dirty.remove(&id);
    }

    /// Releases `id` now if it qualifies. `Some(true)`: released.
    fn try_release(&mut self, meshes: &mut Assets<Mesh>, server: Option<&AssetServer>, id: AssetId<Mesh>, from_glb: bool) -> Option<bool> {
        let m = meshes.get(id)?;
        if self.keep.contains(&id) || !releasable(m) || (from_glb && server.is_none_or(|s| thaw_ref(s, id).is_none())) {
            return Some(false);
        }
        if awaits_material(m) && !self.applied.contains(&id) {
            self.waiting.insert(id, from_glb);
            return None;
        }
        // Its latest version is not in the render world yet: later.
        if self.dirty.contains(&id) {
            self.queue.push_back((id, self.frame, from_glb));
            return None;
        }
        if from_glb
            && thaw_check()
            && let Some(s) = server
            && !same_data(m, thaw_ref(s, id).and_then(|t| t.mesh()).as_ref())
        {
            self.mismatched += 1;
            warn!("meshmem: {:?} read back from its glb differs from the loaded mesh: kept", s.get_path(id.untyped()));
            return Some(false);
        }
        let facts = Facts::of(m, &mut self.layouts);
        let bytes = cpu_bytes(m);
        let m = meshes.get_mut_untracked(id)?;
        if m.take_gpu_data().is_err() {
            return Some(false);
        }
        m.asset_usage = RenderAssetUsages::RENDER_WORLD;
        self.released += 1;
        self.released_bytes += bytes;
        self.facts.insert(id, facts);
        Some(true)
    }
}

/// `OPENHL_MESH_THAW_CHECK`: every attribute the live mesh has, and its indices, equal the copy
/// read back from the glb (which may have attributes `hlmaterial` dropped since).
fn same_data(live: &Mesh, thawed: Option<&Mesh>) -> bool {
    let Some(t) = thawed else { return false };
    let ix = |m: &Mesh| m.indices().map(|i| i.iter().collect::<Vec<usize>>());
    live.attributes().all(|(a, v)| t.attribute(a.id).is_some_and(|w| w.get_bytes() == v.get_bytes())) && ix(live) == ix(t)
}

/// Glb reads for released meshes: [count, microseconds] in a frame ([`read`]: a mirrored copy, a
/// merge, a ribbon, a grass template) and on collider tasks ([`ThawRef::geometry`]).
static THAWS_FRAME: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static THAWS_TASK: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Bytes of a mesh's main-world data (0 once it moved to the render world).
fn cpu_bytes(m: &Mesh) -> u64 {
    let Ok(attrs) = m.try_attributes() else { return 0 };
    let ix = match m.try_indices() {
        Ok(Indices::U16(v)) => v.len() * 2,
        Ok(Indices::U32(v)) => v.len() * 4,
        Err(_) => 0,
    };
    (attrs.map(|(_, v)| v.get_bytes().len()).sum::<usize>() + ix) as u64
}

fn release_step(
    mut mem: ResMut<MeshMem>,
    mut meshes: ResMut<Assets<Mesh>>,
    server: Option<Res<AssetServer>>,
    mut events: MessageReader<AssetEvent<Mesh>>,
    time: Res<Time<Real>>,
    mut logged: Local<(f32, u64, u64)>,
) {
    let mem = &mut *mem;
    mem.frame += 1;
    let meshes = meshes.bypass_change_detection();
    for e in events.read() {
        match e {
            AssetEvent::Unused { id } | AssetEvent::Removed { id } => mem.forget(*id),
            AssetEvent::Added { id } => {
                mem.dirty.insert(*id);
            }
            AssetEvent::Modified { id } => {
                mem.dirty.insert(*id);
                // A released mesh given new data (a reload): it is an ordinary mesh again.
                if mem.facts.contains_key(id) && meshes.get(*id).is_some_and(readable) {
                    mem.facts.remove(id);
                    mem.asked.remove(id);
                }
            }
            _ => {}
        }
    }
    // (After the events: an event read here was extracted at the end of the frame that sent it.)
    for id in mem.extracted.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).drain(..) {
        mem.dirty.remove(&id);
    }
    let t0 = Instant::now();
    while let Some(&(id, since, from_glb)) = mem.queue.front() {
        if mem.frame < since + SETTLE_FRAMES || t0.elapsed().as_secs_f32() * 1000.0 > BUDGET_MS {
            break;
        }
        mem.queue.pop_front();
        match mem.try_release(meshes, server.as_deref(), id, from_glb) {
            Some(false) => mem.stayed += 1,
            Some(true) | None => {}
        }
    }
    let now = time.elapsed_secs();
    let thaws = THAWS_FRAME[0].load(Relaxed) + THAWS_TASK[0].load(Relaxed);
    if now - logged.0 > 10.0 && (logged.1, logged.2) != (mem.released, thaws) {
        *logged = (now, mem.released, thaws);
        let waiting: u64 = mem.waiting.keys().filter_map(|id| meshes.get(*id)).map(cpu_bytes).sum();
        info!(
            "meshmem: {} mesh(es) released so far ({:.0} MiB of main-memory copies) | {} released now, {} queued, {} waiting for their first material ({:.0} MiB), {} not releasable or kept | read from their glb again: {} in a frame ({:.0} ms), {} on collider tasks ({:.0} ms){}",
            mem.released,
            mem.released_bytes as f64 / 1048576.0,
            mem.facts.len(),
            mem.queue.len(),
            mem.waiting.len(),
            waiting as f64 / 1048576.0,
            mem.stayed,
            THAWS_FRAME[0].load(Relaxed),
            THAWS_FRAME[1].load(Relaxed) as f64 / 1000.0,
            THAWS_TASK[0].load(Relaxed),
            THAWS_TASK[1].load(Relaxed) as f64 / 1000.0,
            if thaw_check() { format!(" | thaw check: {} mismatch(es)", mem.mismatched) } else { String::new() }
        );
    }
}

/// The mesh to read a layout from (attributes present, topology, index width, morph targets):
/// the mesh itself while its data is in the main world, else what was kept of it.
pub fn layout<'a>(meshes: &'a Assets<Mesh>, mem: Option<&'a MeshMem>, id: AssetId<Mesh>) -> Option<&'a Mesh> {
    let m = meshes.get(id)?;
    if readable(m) { Some(m) } else { mem.and_then(|x| x.facts(id)).map(|f| &*f.layout) }
}

/// Vertex + index bytes of a mesh as the VRAM accounting counts them (indices at 4 B), released
/// or not. 0 for a mesh that is not loaded.
pub fn gpu_bytes(meshes: &Assets<Mesh>, mem: Option<&MeshMem>, id: AssetId<Mesh>) -> u64 {
    match meshes.get(id) {
        Some(m) if readable(m) => m.count_vertices() as u64 * m.get_vertex_size() + m.indices().map_or(0, |i| i.len() as u64 * 4),
        Some(_) => mem.and_then(|x| x.facts(id)).map_or(0, Facts::gpu_bytes),
        None => 0,
    }
}

/// The mesh with its vertices: itself, or (released) read from its glb again; a released
/// mirrored copy is its source read that way, mirrored. `None`: not loaded, or render-world-only
/// with no glb behind it.
pub fn read<'a>(meshes: &'a Assets<Mesh>, mem: Option<&MeshMem>, server: &AssetServer, id: AssetId<Mesh>) -> Option<Cow<'a, Mesh>> {
    read_with(meshes, mem, id, &|id| {
        let t0 = Instant::now();
        let out = thaw_ref(server, id).and_then(|r| r.mesh());
        note_thaw(&THAWS_FRAME, t0);
        out
    })
}

/// [`read`] with the glb read as a function (tests).
fn read_with<'a>(meshes: &'a Assets<Mesh>, mem: Option<&MeshMem>, id: AssetId<Mesh>, from_glb: &dyn Fn(AssetId<Mesh>) -> Option<Mesh>) -> Option<Cow<'a, Mesh>> {
    let m = meshes.get(id)?;
    if readable(m) {
        return Some(Cow::Borrowed(m));
    }
    #[cfg(not(target_arch = "wasm32"))]
    let flip = mem.and_then(|x| x.flip_src.get(&id)).map(|src| read_with(meshes, mem, *src, from_glb).map(|m| crate::world::tier::flipped_mesh(&m)));
    #[cfg(target_arch = "wasm32")]
    let flip: Option<Option<Mesh>> = None;
    let mut out = match flip {
        Some(m) => m?,
        None => from_glb(id)?,
    };
    // As its GPU copy is now: without the attributes `hlmaterial` dropped after the load (a glb
    // still has its vertex colours). A copy with another vertex layout would be drawn by
    // pipelines of its own.
    if let Some(f) = mem.and_then(|x| x.facts(id)) {
        let dropped: Vec<_> = out.attributes().filter(|(a, _)| !f.layout.contains_attribute(a.id)).map(|(a, _)| a.id).collect();
        for a in dropped {
            out.remove_attribute(a);
        }
    }
    Some(Cow::Owned(out))
}

/// Where a glb primitive's data comes from; usable on any thread.
#[derive(Clone)]
pub struct ThawRef {
    server: AssetServer,
    path: AssetPath<'static>,
    mesh: usize,
    prim: usize,
}

/// `Mesh<m>/Primitive<p>` (bevy_gltf's label of a primitive's mesh asset).
fn parse_label(label: &str) -> Option<(usize, usize)> {
    let (m, p) = label.split_once('/')?;
    Some((m.strip_prefix("Mesh")?.parse().ok()?, p.strip_prefix("Primitive")?.parse().ok()?))
}

pub fn thaw_ref(server: &AssetServer, id: AssetId<Mesh>) -> Option<ThawRef> {
    let path = server.get_path(id.untyped())?;
    let (mesh, prim) = parse_label(path.label()?)?;
    Some(ThawRef { server: server.clone(), path: path.into_owned(), mesh, prim })
}

impl ThawRef {
    #[cfg(not(target_arch = "wasm32"))]
    fn bytes(&self) -> Option<Vec<u8>> {
        let src = self.server.get_source(self.path.source()).ok()?;
        let mut bytes = Vec::new();
        bevy::tasks::block_on(async {
            use bevy::asset::io::Reader;
            let mut r = src.reader().read(self.path.path()).await.ok()?;
            r.read_to_end(&mut bytes).await.ok()
        })?;
        Some(bytes)
    }

    /// (The web viewer loads no world tiers: nothing is released there.)
    #[cfg(target_arch = "wasm32")]
    fn bytes(&self) -> Option<Vec<u8>> {
        let _ = (&self.server, &self.path);
        None
    }

    /// The mesh as the loader and the tier's prepare pass made it.
    pub fn mesh(&self) -> Option<Mesh> {
        mesh_from_glb(&self.bytes()?, self.mesh, self.prim)
    }

    /// Positions and triangle indices only (trimesh colliders; called on their build task).
    pub fn geometry(&self) -> Option<(Vec<[f32; 3]>, Vec<u32>)> {
        let t = Instant::now();
        let out = geometry_from_glb(&self.bytes()?, self.mesh, self.prim);
        note_thaw(&THAWS_TASK, t);
        out
    }
}

fn note_thaw(to: &[AtomicU64; 2], t: Instant) {
    to[0].fetch_add(1, Relaxed);
    to[1].fetch_add(t.elapsed().as_micros() as u64, Relaxed);
}

/// The glb's document and its buffers (a glb has one, its binary chunk).
fn open_glb(bytes: &[u8]) -> Option<(bevy::gltf::gltf::Document, Vec<Vec<u8>>)> {
    let g = bevy::gltf::gltf::Gltf::from_slice(bytes).ok()?;
    if g.document.buffers().len() != 1 {
        return None;
    }
    Some((g.document, vec![g.blob?]))
}

fn mesh_from_glb(bytes: &[u8], mesh: usize, prim: usize) -> Option<Mesh> {
    let (doc, buffers) = open_glb(bytes)?;
    let p = doc.meshes().nth(mesh)?.primitives().nth(prim)?;
    let mut m = crate::hlmaterial::rebuild_primitive(&p, &buffers, &Default::default(), false)?;
    #[cfg(not(target_arch = "wasm32"))]
    crate::world::tier::prepare_pool_mesh(&mut m);
    Some(m)
}

fn geometry_from_glb(bytes: &[u8], mesh: usize, prim: usize) -> Option<(Vec<[f32; 3]>, Vec<u32>)> {
    let (doc, buffers) = open_glb(bytes)?;
    let p = doc.meshes().nth(mesh)?.primitives().nth(prim)?;
    let reader = p.reader(|b| buffers.get(b.index()).map(Vec::as_slice));
    Some((reader.read_positions()?.collect(), reader.read_indices()?.into_u32().collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-triangle glb: POSITION, NORMAL, TEXCOORD_0, u32 indices.
    fn glb() -> Vec<u8> {
        let pos: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 3.0, 0.0]];
        let nrm: [[f32; 3]; 3] = [[0.0, 0.0, 1.0]; 3];
        let uv: [[f32; 2]; 3] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        let idx: [u32; 3] = [0, 1, 2];
        let mut bin: Vec<u8> = vec![];
        bin.extend(pos.iter().flatten().flat_map(|f| f.to_le_bytes()));
        bin.extend(nrm.iter().flatten().flat_map(|f| f.to_le_bytes()));
        bin.extend(uv.iter().flatten().flat_map(|f| f.to_le_bytes()));
        bin.extend(idx.iter().flat_map(|i| i.to_le_bytes()));
        let mut json = serde_json::json!({
            "asset": {"version": "2.0"},
            "buffers": [{"byteLength": bin.len()}],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 36},
                {"buffer": 0, "byteOffset": 36, "byteLength": 36},
                {"buffer": 0, "byteOffset": 72, "byteLength": 24},
                {"buffer": 0, "byteOffset": 96, "byteLength": 12}
            ],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0.0, 0.0, 0.0], "max": [2.0, 3.0, 0.0]},
                {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3"},
                {"bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC2"},
                {"bufferView": 3, "componentType": 5125, "count": 3, "type": "SCALAR"}
            ],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2}, "indices": 3}]}]
        })
        .to_string()
        .into_bytes();
        while json.len() % 4 != 0 {
            json.push(b' ');
        }
        let mut out = vec![];
        out.extend(b"glTF");
        out.extend(2u32.to_le_bytes());
        out.extend(((12 + 8 + json.len() + 8 + bin.len()) as u32).to_le_bytes());
        out.extend((json.len() as u32).to_le_bytes());
        out.extend(b"JSON");
        out.extend(&json);
        out.extend((bin.len() as u32).to_le_bytes());
        out.extend(b"BIN\0");
        out.extend(&bin);
        out
    }

    #[test]
    fn labels_parse() {
        assert_eq!(parse_label("Mesh3/Primitive12"), Some((3, 12)));
        assert_eq!(parse_label("Mesh3"), None);
        assert_eq!(parse_label("Scene0"), None);
    }

    /// A released mesh keeps its handle, layout, sizes and bounds; its data is gone from the main
    /// world and no asset event says so (nothing is uploaded again).
    #[test]
    fn release_keeps_the_facts_and_sends_no_event() {
        let mut meshes = Assets::<Mesh>::default();
        let src = mesh_from_glb(&glb(), 0, 0).expect("the test glb loads");
        assert!(releasable(&src));
        let (verts, bytes) = (src.count_vertices(), src.count_vertices() as u64 * src.get_vertex_size() + 12);
        let names: Vec<&str> = src.attributes().map(|(a, _)| a.name).collect();
        let h = meshes.add(src);
        let mut mem = MeshMem::default();
        // (no asset server: as a mesh made in code)
        assert_eq!(mem.try_release(&mut meshes, None, h.id(), true), Some(false), "a glb mesh needs its glb to come back");
        assert_eq!(mem.try_release(&mut meshes, None, h.id(), false), Some(true));
        let m = meshes.get(&h).unwrap();
        assert!(!readable(m));
        assert_eq!(m.asset_usage, RenderAssetUsages::RENDER_WORLD);
        assert!(m.final_aabb.is_some(), "bounds survive (culling, proxies)");
        let f = mem.facts(h.id()).unwrap();
        assert_eq!((f.vertices as usize, f.indices), (verts, 3));
        assert_eq!(gpu_bytes(&meshes, Some(&mem), h.id()), bytes);
        let l = layout(&meshes, Some(&mem), h.id()).unwrap();
        assert_eq!(l.attributes().map(|(a, _)| a.name).collect::<Vec<_>>(), names);
        assert_eq!(l.count_vertices(), 0);
        assert!(matches!(l.indices(), Some(Indices::U16(v)) if v.is_empty()), "the prepare pass narrowed the indices");
        assert!(f.density > 0.0);
        // Released once: asking again changes nothing.
        assert_eq!(mem.try_release(&mut meshes, None, h.id(), false), Some(false));
    }

    /// Meshes `hlmaterial` may still change wait for their first material; kept ones stay.
    #[test]
    fn waits_for_the_first_material_and_honours_keep() {
        let mut meshes = Assets::<Mesh>::default();
        let mut m = mesh_from_glb(&glb(), 0, 0).unwrap();
        m.insert_attribute(crate::hlmaterial::layers::ATTRIBUTE_HL_VC, VertexAttributeValues::Unorm8x4(vec![[7u8, 0, 0, 255]; 3]));
        let h = meshes.add(m);
        let kept = meshes.add(mesh_from_glb(&glb(), 0, 0).unwrap());
        let mut mem = MeshMem::default();
        mem.keep(kept.id());
        assert_eq!(mem.try_release(&mut meshes, None, kept.id(), false), Some(false));
        assert_eq!(mem.try_release(&mut meshes, None, h.id(), false), None, "vertex colours not judged yet");
        assert!(readable(meshes.get(&h).unwrap()));
        mem.material_applied(h.id());
        assert_eq!(mem.queue.len(), 1, "queued again by its first material");
        assert_eq!(mem.try_release(&mut meshes, None, h.id(), false), Some(true));
        assert_eq!(mem.facts(h.id()).unwrap().vc0, Some(7));
        // Skinned meshes are never released.
        let mut s = mesh_from_glb(&glb(), 0, 0).unwrap();
        s.insert_attribute(Mesh::ATTRIBUTE_JOINT_INDEX, VertexAttributeValues::Uint16x4(vec![[0; 4]; 3]));
        assert!(!releasable(&s));
    }

    /// A released mirrored copy has no glb of its own: it reads back as its source, mirrored (what
    /// the wind proxies of mirrored tier parts ask for), whether the source is released or not.
    #[test]
    fn a_released_mirrored_copy_reads_back_from_its_source() {
        let mut meshes = Assets::<Mesh>::default();
        let src = meshes.add(mesh_from_glb(&glb(), 0, 0).unwrap());
        let flipped = crate::world::tier::flipped_mesh(meshes.get(&src).unwrap());
        let want: Vec<usize> = flipped.indices().unwrap().iter().collect();
        assert_eq!(want, vec![0, 2, 1]);
        let flip = meshes.add(flipped);
        let mut mem = MeshMem::default();
        mem.note_flip(src.id(), flip.id());
        assert_eq!(mem.try_release(&mut meshes, None, flip.id(), false), Some(true));
        let no_glb = |_: AssetId<Mesh>| None;
        let back = read_with(&meshes, Some(&mem), flip.id(), &no_glb).expect("from its readable source");
        assert_eq!(back.indices().unwrap().iter().collect::<Vec<_>>(), want);
        // The source released too: the glb gives it back.
        assert_eq!(mem.try_release(&mut meshes, None, src.id(), false), Some(true));
        assert!(read_with(&meshes, Some(&mem), flip.id(), &no_glb).is_none());
        let from_glb = |id: AssetId<Mesh>| (id == src.id()).then(|| mesh_from_glb(&glb(), 0, 0).unwrap());
        let back = read_with(&meshes, Some(&mem), flip.id(), &from_glb).expect("from its source's glb");
        assert_eq!(back.indices().unwrap().iter().collect::<Vec<_>>(), want);
        // Without the table (or for any other render-world-only mesh) there is nothing to read.
        assert!(read_with(&meshes, None, flip.id(), &no_glb).is_none());
    }

    /// What comes back has the layout of the GPU copy: an attribute dropped after the load (HL's
    /// vertex colours, by `hlmaterial`) is still in the glb but not in what is read from it.
    #[test]
    fn a_read_back_mesh_has_the_released_layout() {
        let vc = crate::hlmaterial::layers::ATTRIBUTE_HL_VC;
        let with_vc = || {
            let mut m = mesh_from_glb(&glb(), 0, 0).unwrap();
            m.insert_attribute(vc, VertexAttributeValues::Unorm8x4(vec![[7u8, 0, 0, 255]; 3]));
            m
        };
        let mut meshes = Assets::<Mesh>::default();
        // Released after its colours were dropped: the glb's copy loses them too.
        let dropped = meshes.add(mesh_from_glb(&glb(), 0, 0).unwrap());
        // Released with its colours (a material reads them): they come back.
        let kept = meshes.add(with_vc());
        let mut mem = MeshMem::default();
        mem.material_applied(kept.id());
        assert_eq!(mem.try_release(&mut meshes, None, dropped.id(), false), Some(true));
        assert_eq!(mem.try_release(&mut meshes, None, kept.id(), false), Some(true));
        let from_glb = |_: AssetId<Mesh>| Some(with_vc());
        assert!(!read_with(&meshes, Some(&mem), dropped.id(), &from_glb).unwrap().contains_attribute(vc));
        assert!(read_with(&meshes, Some(&mem), kept.id(), &from_glb).unwrap().contains_attribute(vc));
        let names = |m: &Mesh| m.attributes().map(|(a, _)| a.name).collect::<Vec<_>>();
        assert_eq!(names(&read_with(&meshes, Some(&mem), dropped.id(), &from_glb).unwrap()), names(&layout(&meshes, Some(&mem), dropped.id()).unwrap()));
    }

    /// Reading a glb again gives the loader's mesh, and the collider path its raw triangles.
    #[test]
    fn a_glb_reads_back_the_same() {
        let a = mesh_from_glb(&glb(), 0, 0).unwrap();
        let b = mesh_from_glb(&glb(), 0, 0).unwrap();
        assert!(same_data(&a, Some(&b)));
        let (pos, idx) = geometry_from_glb(&glb(), 0, 0).unwrap();
        assert_eq!(idx, vec![0, 1, 2]);
        let Some(VertexAttributeValues::Float32x3(p)) = a.attribute(Mesh::ATTRIBUTE_POSITION) else { panic!("positions") };
        assert_eq!(&pos, p);
        assert!(mesh_from_glb(&glb(), 0, 1).is_none() && geometry_from_glb(&glb(), 1, 0).is_none());
        let mut c = b.clone();
        c.insert_indices(Indices::U16(vec![0, 2, 1]));
        assert!(!same_data(&a, Some(&c)));
    }
}
