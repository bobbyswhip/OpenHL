//! Material bind group management for bindless resources.
//!
//! In bindless mode, Bevy's renderer groups materials into bind groups. This
//! allocator manages each bind group, assigning slots to materials as
//! appropriate.

use crate::Material;
use bevy_derive::{Deref, DerefMut};
use bevy_ecs::{
    resource::Resource,
    system::{Commands, Res},
};
use bevy_platform::collections::{HashMap, HashSet};
use bevy_reflect::{prelude::ReflectDefault, Reflect};
use bevy_render::render_resource::{BindlessSlabResourceLimit, PipelineCache};
use bevy_render::{
    render_resource::{
        BindGroup, BindGroupEntry, BindGroupLayoutDescriptor, BindingNumber, BindingResource,
        BindingResources, BindlessDescriptor, BindlessIndex, BindlessIndexTableDescriptor,
        BindlessResourceType, Buffer, BufferBinding, BufferDescriptor, BufferId,
        BufferInitDescriptor, BufferUsages, CompareFunction, FilterMode, MipmapFilterMode,
        OwnedBindingResource, PreparedBindGroup, RawBufferVec, Sampler, SamplerDescriptor,
        SamplerId, TextureView, TextureViewDimension, TextureViewId, UnpreparedBindGroup,
        WgpuSampler, WgpuTextureView,
    },
    renderer::{RenderDevice, RenderQueue},
    settings::WgpuFeatures,
    texture::FallbackImage,
};
use bevy_utils::{default, TypeIdMap};
use bytemuck::{Pod, Zeroable};
use core::hash::Hash;
use core::{cmp::Ordering, iter, mem, ops::Range};
use tracing::{error, trace};

#[derive(Resource, Deref, DerefMut, Default)]
pub struct MaterialBindGroupAllocators(TypeIdMap<MaterialBindGroupAllocator>);

/// OpenHL patch (VRAM leak diagnosis): what the material allocators hold.
#[derive(Clone, Copy, Debug, Default)]
pub struct MaterialAllocatorStats {
    /// Bindless slabs, live materials in them, and texture views their arrays hold.
    pub slabs: u32,
    pub live_materials: u32,
    pub slab_textures: u32,
    /// Of `slab_textures`: views whose id `live` does not know (their GpuImage is gone, so the
    /// slab array is what keeps the texture alive), and the most-referenced such view's count.
    pub stale_views: u32,
    pub stale_max_refs: u32,
    /// Non-bindless bind groups alive (one per material).
    pub direct_groups: u32,
}

impl MaterialBindGroupAllocators {
    /// OpenHL patch: totals over every material type (see [`MaterialAllocatorStats`]).
    pub fn openhl_stats(&self, live: &dyn Fn(TextureViewId) -> bool) -> MaterialAllocatorStats {
        let mut s = MaterialAllocatorStats::default();
        for a in self.0.values() {
            match a {
                MaterialBindGroupAllocator::Bindless(b) => {
                    for slab in &b.slabs {
                        s.slabs += 1;
                        s.live_materials += slab.live_allocation_count;
                        s.slab_textures += slab.textures.values().map(|t| t.len).sum::<u32>();
                        for arr in slab.textures.values() {
                            for b in arr.bindings.iter().flatten() {
                                if !live(b.resource.id()) {
                                    s.stale_views += 1;
                                    s.stale_max_refs = s.stale_max_refs.max(b.ref_count);
                                }
                            }
                        }
                    }
                }
                MaterialBindGroupAllocator::NonBindless(n) => {
                    s.direct_groups += n.bind_groups.iter().filter(|g| g.is_some()).count() as u32;
                }
            }
        }
        s
    }
}

/// OpenHL patch: materials whose binding moved on re-prepare (their mesh instances must
/// re-extract; drained by `render::mesh::openhl_reextract_rebound`), and the running count.
pub static OPENHL_REBOUND: std::sync::Mutex<Vec<bevy_asset::UntypedAssetId>> = std::sync::Mutex::new(Vec::new());
pub static OPENHL_REBOUND_TOTAL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// OpenHL patch: modified bindless materials updated in place (no slab invalidation), running count.
pub static OPENHL_INPLACE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// OpenHL patch (RC35 red-patch hunt, diagnostics only; `OPENHL_INPLACE_DIAG=1` in the client fills
/// the watch list, empty = nothing is logged): the render frame the client's probe last counted,
/// and the material ids whose re-prepare decisions (in place / same slot / moved) are logged.
pub static OPENHL_DIAG_FRAME: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static OPENHL_WATCH_ON: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub static OPENHL_WATCH: std::sync::Mutex<Vec<bevy_asset::UntypedAssetId>> = std::sync::Mutex::new(Vec::new());

/// OpenHL patch (RC35 diagnostics): the data hashes are only kept with `OPENHL_INPLACE_DIAG=1`.
fn openhl_diag_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_INPLACE_DIAG").is_ok_and(|v| v == "1"))
}

fn openhl_watched(id: bevy_asset::UntypedAssetId) -> bool {
    OPENHL_WATCH_ON.load(core::sync::atomic::Ordering::Relaxed) && OPENHL_WATCH.lock().is_ok_and(|w| w.contains(&id))
}

/// OpenHL patch (RC35 diagnostics): FNV-1a of a data element.
fn openhl_hash(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, x| (h ^ u64::from(*x)).wrapping_mul(0x0100_0000_01b3))
}
/// OpenHL patch (render lead v13, render-70 hunt): `SetMaterialBindGroup` draws skipped, by
/// reason: no material instance, no allocator, material not prepared, no slab, slab has no bind
/// group. Cumulative; the client's vram audit logs them.
pub static OPENHL_MATBG_SKIPS: [core::sync::atomic::AtomicU64; 5] = [const { core::sync::atomic::AtomicU64::new(0) }; 5];
fn openhl_skip(i: usize) {
    OPENHL_MATBG_SKIPS[i].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}
/// [`openhl_skip`] for material.rs.
pub(crate) fn openhl_note_matbg_skip(i: usize) {
    openhl_skip(i);
}

/// OpenHL patch (render-36 B diagnostics, read and reset by the client's `views:` census):
/// [point/spot shadow light-frames reused from the cache, rendered, mesh instances sent back for
/// re-extraction, of which for a missing vertex slice, then (RC4 hall, `views + specialize`
/// 0.3 -> 40 ms) main-pass material specialization: entities specialized, entities left pending
/// (retried next frame), cache entries despecialized, view-wide wipes].
pub static OPENHL_DIAG: [core::sync::atomic::AtomicU64; 13] = [const { core::sync::atomic::AtomicU64::new(0) }; 13];

/// OpenHL diag: adds the wall time of a scope to `OPENHL_DIAG[idx]` (ns). 8 = prepare_lights,
/// 9 = check_views_lights_need_specialization, 10 = specialize_shadows, 11 = specialize_material_meshes
/// (RC4 hall: `views + specialize` is bimodal, 0.4 ms or 30-50 ms; which system is it?).
/// 12 = orphan point/spot light shadow views despawned (`OPENHL_SHADOW_VIEW_SWEEP`).
pub struct OpenhlTimer(pub usize, pub std::time::Instant);

impl OpenhlTimer {
    pub fn new(idx: usize) -> Self {
        Self(idx, std::time::Instant::now())
    }
}

impl Drop for OpenhlTimer {
    fn drop(&mut self) {
        crate::OPENHL_DIAG[self.0].fetch_add(self.1.elapsed().as_nanos() as u64, core::sync::atomic::Ordering::Relaxed);
    }
}

/// Records a material whose binding moved (also used by the non-bindless path in `material.rs`).
pub fn openhl_note_rebound(material: bevy_asset::UntypedAssetId) {
    OPENHL_REBOUND_TOTAL.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    if let Ok(mut v) = OPENHL_REBOUND.lock() {
        v.push(material);
    }
}

/// OpenHL patch: the index of the bindless index table (ranges sorted by start, disjoint)
/// containing `bindless_index`. Public so the client can test it (vendored crates can't run
/// their own tests here).
pub fn openhl_find_index_table(
    ranges: impl IntoIterator<Item = Range<u32>>,
    bindless_index: u32,
) -> Option<usize> {
    let ranges: smallvec::SmallVec<[Range<u32>; 4]> = ranges.into_iter().collect();
    ranges
        .binary_search_by(|r| {
            if bindless_index < r.start {
                Ordering::Greater
            } else if bindless_index >= r.end {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        })
        .ok()
}

/// OpenHL patch (render-12 leak audit): one bindless material type's slabs, cross-checked
/// against [`crate::RenderMaterialBindings`]. A material slot that references a stale view
/// (its GpuImage is gone) is either *mapped* (the render world still lists the material: it
/// was never re-prepared, e.g. stuck in `RetryNextUpdate`) or an *orphan* (nothing lists the
/// slot, so nothing will ever free it).
#[derive(Clone, Debug, Default)]
pub struct MaterialTypeAudit {
    pub type_id: Option<core::any::TypeId>,
    pub slabs: u32,
    pub live_materials: u32,
    /// `RenderMaterialBindings` entries of this type that point into a bindless slab.
    pub mapped_materials: u32,
    pub views: u32,
    pub stale_views: u32,
    /// Stale views by reference count: 1, 2..=4, 5..=64, more.
    pub stale_refs: [u32; 4],
    pub stale_slots_mapped: u32,
    pub stale_slots_orphan: u32,
    /// Up to 4 mapped materials holding stale views (so the caller can check its retry queue).
    pub stale_examples: Vec<bevy_asset::UntypedAssetId>,
    /// OpenHL (v13): per slab, (class, live materials, has a bind group).
    pub slab_classes: Vec<(u8, u32, bool)>,
}

impl MaterialBindGroupAllocators {
    /// OpenHL patch (RC35 diagnostics): [`MaterialBindlessSlab::openhl_probe_slot`] for a
    /// material type's binding (None: not a bindless allocator or no such slab).
    pub fn openhl_probe(&self, type_id: core::any::TypeId, binding: MaterialBindingId) -> Option<String> {
        let MaterialBindGroupAllocator::Bindless(b) = self.0.get(&type_id)? else { return None };
        b.slabs.get(binding.group.0 as usize).map(|s| s.openhl_probe_slot(binding.slot))
    }

    /// OpenHL patch (rc37fix red-patch hunt, diagnostics only: called by the client's
    /// `OPENHL_INPLACE_DIAG=1` probe, nothing else changes): [`MaterialBindlessSlab::openhl_probe_slot`]
    /// over EVERY bound bindless material. Returns (materials checked, materials with a BAD binding,
    /// up to `max` example lines).
    pub fn openhl_audit_all_slots(&self, bindings: &crate::RenderMaterialBindings, max: usize) -> (u32, u32, Vec<String>) {
        let (mut checked, mut bad, mut lines) = (0u32, 0u32, vec![]);
        for (id, b) in bindings.iter() {
            let Some(MaterialBindGroupAllocator::Bindless(a)) = self.0.get(&id.type_id()) else { continue };
            let Some(slab) = a.slabs.get(b.group.0 as usize) else { continue };
            checked += 1;
            let line = slab.openhl_probe_slot(b.slot);
            if line.contains("BAD") || line.contains("NO SIGNATURE") {
                bad += 1;
                if lines.len() < max {
                    lines.push(format!("{id:?} slab {} slot {}: {line}", b.group.0, b.slot.0));
                }
            }
        }
        (checked, bad, lines)
    }

    /// OpenHL patch: [`MaterialTypeAudit`] per bindless material type. `bindings` is every
    /// `(material id, binding)` in `RenderMaterialBindings`; `live` says whether a view belongs
    /// to a live GpuImage (or a fallback image).
    pub fn openhl_audit(
        &self,
        bindings: &crate::RenderMaterialBindings,
        live: &dyn Fn(TextureViewId) -> bool,
    ) -> Vec<MaterialTypeAudit> {
        let mut by_slot: HashMap<(core::any::TypeId, u32, u32), bevy_asset::UntypedAssetId> =
            HashMap::default();
        for (id, b) in bindings.iter() {
            by_slot.insert((id.type_id(), b.group.0, b.slot.0), *id);
        }
        let mut out = vec![];
        for (type_id, a) in self.0.iter() {
            let MaterialBindGroupAllocator::Bindless(b) = a else { continue };
            let mut t = MaterialTypeAudit { type_id: Some(*type_id), ..default() };
            for (g, slab) in b.slabs.iter().enumerate() {
                t.slabs += 1;
                t.slab_classes.push((slab.openhl_class, slab.live_allocation_count, slab.bind_group.is_some()));
                t.live_materials += slab.live_allocation_count;
                for arr in slab.textures.values() {
                    for x in arr.bindings.iter().flatten() {
                        t.views += 1;
                        if !live(x.resource.id()) {
                            t.stale_views += 1;
                            t.stale_refs[match x.ref_count {
                                0..=1 => 0,
                                2..=4 => 1,
                                5..=64 => 2,
                                _ => 3,
                            }] += 1;
                        }
                    }
                }
                let high = slab.live_allocation_count + slab.free_slots.len() as u32;
                let free: HashSet<u32> = slab.free_slots.iter().map(|s| s.0).collect();
                for slot in 0..high {
                    if free.contains(&slot) {
                        continue;
                    }
                    let key = (*type_id, g as u32, slot);
                    let mapped = by_slot.get(&key).copied();
                    if mapped.is_some() {
                        t.mapped_materials += 1;
                    }
                    let mut holds_stale = false;
                    for (i, ty) in b.bindless_descriptor.resources.iter().enumerate() {
                        let Some(arr) = slab.textures.get(ty) else { continue };
                        let idx = BindlessIndex(i as u32);
                        let Some(table) = slab.get_bindless_index_table(idx) else { continue };
                        if (slot as usize + 1) * table.table_length() as usize > table.buffer.values().len() {
                            continue;
                        }
                        let Some(rs) = table.get_binding(MaterialBindGroupSlot(slot), idx) else { continue };
                        if let Some(Some(x)) = arr.bindings.get(rs as usize)
                            && !live(x.resource.id())
                        {
                            holds_stale = true;
                            break;
                        }
                    }
                    if holds_stale {
                        match mapped {
                            Some(id) => {
                                t.stale_slots_mapped += 1;
                                if t.stale_examples.len() < 4 {
                                    t.stale_examples.push(id);
                                }
                            }
                            None => t.stale_slots_orphan += 1,
                        }
                    }
                }
            }
            out.push(t);
        }
        out
    }
}

/// A resource that places materials into bind groups and tracks their
/// resources.
///
/// Internally, Bevy has separate allocators for bindless and non-bindless
/// materials. This resource provides a common interface to the specific
/// allocator in use.
pub enum MaterialBindGroupAllocator {
    /// The allocator used when the material is bindless.
    Bindless(Box<MaterialBindGroupBindlessAllocator>),
    /// The allocator used when the material is non-bindless.
    NonBindless(Box<MaterialBindGroupNonBindlessAllocator>),
}

/// The allocator that places bindless materials into bind groups and tracks
/// their resources.
pub struct MaterialBindGroupBindlessAllocator {
    /// The label of the bind group allocator to use for allocated buffers.
    label: &'static str,
    /// The slabs, each of which contains a bind group.
    slabs: Vec<MaterialBindlessSlab>,
    /// The layout of the bind groups that we produce.
    bind_group_layout: BindGroupLayoutDescriptor,
    /// Information about the bindless resources in the material.
    ///
    /// We use this information to create and maintain bind groups.
    bindless_descriptor: BindlessDescriptor,

    /// Dummy buffers that we use to fill empty slots in buffer binding arrays.
    ///
    /// There's one fallback buffer for each buffer in the bind group, each
    /// appropriately sized. Each buffer contains one uninitialized element of
    /// the applicable type.
    fallback_buffers: HashMap<BindlessIndex, Buffer>,

    /// The maximum number of resources that can be stored in a slab.
    ///
    /// This corresponds to `SLAB_CAPACITY` in the `#[bindless(SLAB_CAPACITY)]`
    /// attribute, when deriving `AsBindGroup`.
    slab_capacity: u32,
}

/// A single bind group and the bookkeeping necessary to allocate into it.
pub struct MaterialBindlessSlab {
    /// The current bind group, if it's up to date.
    ///
    /// If this is `None`, then the bind group is dirty and needs to be
    /// regenerated.
    bind_group: Option<BindGroup>,

    /// The GPU-accessible buffers that hold the mapping from binding index to
    /// bindless slot.
    ///
    /// This is conventionally assigned to bind group binding 0, but it can be
    /// changed using the `#[bindless(index_table(binding(B)))]` attribute on
    /// `AsBindGroup`.
    ///
    /// Because the slab binary searches this table, the entries within must be
    /// sorted by bindless index.
    bindless_index_tables: Vec<MaterialBindlessIndexTable>,

    /// The binding arrays containing samplers.
    samplers: HashMap<BindlessResourceType, MaterialBindlessBindingArray<Sampler>>,
    /// The binding arrays containing textures.
    textures: HashMap<BindlessResourceType, MaterialBindlessBindingArray<TextureView>>,
    /// The binding arrays containing buffers.
    buffers: HashMap<BindlessIndex, MaterialBindlessBindingArray<Buffer>>,
    /// The buffers that contain plain old data (i.e. the structure-level
    /// `#[data]` attribute of `AsBindGroup`).
    data_buffers: HashMap<BindlessIndex, MaterialDataBuffer>,

    /// A list of free slot IDs.
    free_slots: Vec<MaterialBindGroupSlot>,
    /// The total number of materials currently allocated in this slab.
    live_allocation_count: u32,
    /// The total number of resources currently allocated in the binding arrays.
    allocated_resource_count: u32,
    /// OpenHL patch (render lead v12, in-place material updates): per live slot, the material's
    /// non-data resources as (bindless index, resource id), sorted. A modified material whose
    /// resources are unchanged only rewrites its data in place (see
    /// [`MaterialBindlessSlab::openhl_update_in_place`]).
    openhl_signatures: HashMap<u32, Vec<(u32, BindingResourceId, u64)>>,
    /// OpenHL patch (RC35 diagnostics): per (slot, bindless index) the hash of the data last
    /// written for it (allocate or in place); bind groups built so far and the GPU buffers (index
    /// tables, then data buffers) the current one was built with.
    openhl_data_hash: HashMap<(u32, u32), u64>,
    openhl_bg_gen: u64,
    openhl_bg_buffers: Vec<bevy_render::render_resource::BufferId>,
    /// OpenHL patch (render lead v13, slab classes): which passes bind this slab, see
    /// [`openhl_slab_class`]. Materials only go into slabs of their own class.
    openhl_class: u8,
}

/// OpenHL patch (render lead v13, render-70 regression test, called from the client's tests):
/// drives the bindless allocator with resource-less materials of mixed classes and checks that
/// every allocation lands in a slab of its class, that a re-prepare with a different class keeps
/// the material's binding (sticky class, no move), and that an emptied slab is reused.
#[doc(hidden)]
pub fn openhl_slab_class_selftest() -> Result<(), String> {
    let mut alloc = MaterialBindGroupAllocator::Bindless(Box::new(MaterialBindGroupBindlessAllocator {
        label: "selftest",
        slabs: vec![],
        bind_group_layout: BindGroupLayoutDescriptor::new("selftest", &[]),
        bindless_descriptor: BindlessDescriptor { resources: Default::default(), buffers: Default::default(), index_tables: Default::default() },
        fallback_buffers: HashMap::default(),
        slab_capacity: 4,
    }));
    let layout = BindGroupLayoutDescriptor::new("selftest", &[]);
    let ub = || UnpreparedBindGroup { bindings: BindingResources(vec![]) };
    let class_of = |alloc: &MaterialBindGroupAllocator, id: MaterialBindingId| match alloc {
        MaterialBindGroupAllocator::Bindless(b) => b.slabs[id.group.0 as usize].openhl_class,
        MaterialBindGroupAllocator::NonBindless(_) => 255,
    };
    let mut ids = vec![];
    for (i, class) in [0u8, 1, 2, 0, 1, 2, 0, 0, 1].into_iter().enumerate() {
        let id = alloc.openhl_allocate_unprepared_class(ub(), &layout, class);
        if class_of(&alloc, id) != class {
            return Err(format!("material {i} of class {class} landed in a class {} slab", class_of(&alloc, id)));
        }
        ids.push((id, class));
    }
    // Distinct (slab, slot) per live material.
    let mut seen: HashSet<(u32, u32)> = HashSet::default();
    for (id, _) in &ids {
        if !seen.insert((id.group.0, id.slot.0)) {
            return Err(format!("two materials share slab {} slot {}", id.group.0, id.slot.0));
        }
    }
    // Re-prepare with another class: same binding (sticky), no move.
    let mat = bevy_asset::UntypedAssetId::Uuid { type_id: core::any::TypeId::of::<()>(), uuid: Default::default() };
    for (id, class) in ids.clone() {
        let new = alloc.openhl_reallocate_unprepared(id, mat, ub(), &layout, (class + 1) % 3);
        if new != id {
            return Err(format!("re-prepare with a new class moved {id:?} -> {new:?}"));
        }
    }
    // Free every class-2 material; its emptied slab is reused by the next allocation of class 0.
    let slabs_before = match &alloc { MaterialBindGroupAllocator::Bindless(b) => b.slabs.len(), _ => 0 };
    for (id, class) in &ids {
        if *class == 2 {
            alloc.free(*id);
        }
    }
    for _ in 0..2 {
        let id = alloc.openhl_allocate_unprepared_class(ub(), &layout, 0);
        if class_of(&alloc, id) != 0 {
            return Err("class-0 allocation in a slab of another class".into());
        }
    }
    let slabs_after = match &alloc { MaterialBindGroupAllocator::Bindless(b) => b.slabs.len(), _ => 0 };
    if slabs_after > slabs_before + 1 {
        return Err(format!("emptied slab not reused: {slabs_before} -> {slabs_after} slabs"));
    }
    Ok(())
}

/// OpenHL patch (render lead v13): slab classes. wgpu-core merges every texture view of a bound
/// slab into the pass's usage scope, once per pass (render-64: ~90k views a frame, ~3 ms of the
/// render thread). A slab is bound by every pass that draws any of its materials, so mixing
/// kinds made the shadow cascades and the transparent pass merge the whole opaque world's slabs.
/// Classes keep apart: 0 = opaque whose shadows / depth prepass don't read the material
/// (prepass + opaque only), 1 = opaque-phase materials whose shadows do (alpha mask,
/// alpha-to-coverage, wind twins: + cascades), 2 = transparent-phase (transparent + cascades).
/// A pure performance partition: every pass still binds whatever slab a material is in.
/// On by default since render-71 D (with the sticky class on re-prepare: NPCs complete, 0
/// skipped draws; render-70's missing pieces were class-driven moves). `OPENHL_SLAB_CLASSES=0`
/// puts everything in class 0 (one pool, as before).
pub fn openhl_slab_class(alpha_mode: bevy_material::AlphaMode, shadow_reads_material: bool) -> u8 {
    use bevy_material::AlphaMode;
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*V.get_or_init(|| std::env::var("OPENHL_SLAB_CLASSES").map_or(true, |v| v != "0")) {
        return 0;
    }
    match alpha_mode {
        AlphaMode::Blend | AlphaMode::Premultiplied | AlphaMode::Add | AlphaMode::Multiply => 2,
        AlphaMode::Mask(_) | AlphaMode::AlphaToCoverage => 1,
        AlphaMode::Opaque => u8::from(shadow_reads_material),
    }
}

/// A GPU-accessible buffer that holds the mapping from binding index to
/// bindless slot.
///
/// This is conventionally assigned to bind group binding 0, but it can be
/// changed by altering the [`Self::binding_number`], which corresponds to the
/// `#[bindless(index_table(binding(B)))]` attribute in `AsBindGroup`.
struct MaterialBindlessIndexTable {
    /// The buffer containing the mappings.
    buffer: RetainedRawBufferVec<u32>,
    /// The range of bindless indices that this bindless index table covers.
    ///
    /// If this range is M..N, then the field at index $i$ maps to bindless
    /// index $i$ + M. The size of this table is N - M.
    ///
    /// This corresponds to the `#[bindless(index_table(range(M..N)))]`
    /// attribute in `AsBindGroup`.
    index_range: Range<BindlessIndex>,
    /// The binding number that this index table is assigned to in the shader.
    binding_number: BindingNumber,
}

/// A single binding array for storing bindless resources and the bookkeeping
/// necessary to allocate into it.
struct MaterialBindlessBindingArray<R>
where
    R: GetBindingResourceId,
{
    /// The number of the binding that we attach this binding array to.
    binding_number: BindingNumber,
    /// A mapping from bindless slot index to the resource stored in that slot,
    /// if any.
    bindings: Vec<Option<MaterialBindlessBinding<R>>>,
    /// The type of resource stored in this binding array.
    resource_type: BindlessResourceType,
    /// Maps a resource ID to the slot in which it's stored.
    ///
    /// This is essentially the inverse mapping of [`Self::bindings`].
    resource_to_slot: HashMap<BindingResourceId, u32>,
    /// A list of free slots in [`Self::bindings`] that contain no binding.
    free_slots: Vec<u32>,
    /// The number of allocated objects in this binding array.
    len: u32,
}

/// A single resource (sampler, texture, or buffer) in a binding array.
///
/// Resources hold a reference count, which specifies the number of materials
/// currently allocated within the slab that refer to this resource. When the
/// reference count drops to zero, the resource is freed.
struct MaterialBindlessBinding<R>
where
    R: GetBindingResourceId,
{
    /// The sampler, texture, or buffer.
    resource: R,
    /// The number of materials currently allocated within the containing slab
    /// that use this resource.
    ref_count: u32,
}

/// The allocator that stores bind groups for non-bindless materials.
pub struct MaterialBindGroupNonBindlessAllocator {
    /// The label of the bind group allocator to use for allocated buffers.
    label: &'static str,
    /// A mapping from [`MaterialBindGroupIndex`] to the bind group allocated in
    /// each slot.
    bind_groups: Vec<Option<MaterialNonBindlessAllocatedBindGroup>>,
    /// The bind groups that are dirty and need to be prepared.
    ///
    /// To prepare the bind groups, call
    /// [`MaterialBindGroupAllocator::prepare_bind_groups`].
    to_prepare: HashSet<MaterialBindGroupIndex>,
    /// A list of free bind group indices.
    free_indices: Vec<MaterialBindGroupIndex>,
}

/// A single bind group that a [`MaterialBindGroupNonBindlessAllocator`] is
/// currently managing.
enum MaterialNonBindlessAllocatedBindGroup {
    /// An unprepared bind group.
    ///
    /// The allocator prepares all outstanding unprepared bind groups when
    /// [`MaterialBindGroupNonBindlessAllocator::prepare_bind_groups`] is
    /// called.
    Unprepared {
        /// The unprepared bind group, including extra data.
        bind_group: UnpreparedBindGroup,
        /// The layout of that bind group.
        layout: BindGroupLayoutDescriptor,
    },
    /// A bind group that's already been prepared.
    Prepared {
        bind_group: PreparedBindGroup,
        #[expect(dead_code, reason = "These buffers are only referenced by bind groups")]
        uniform_buffers: Vec<Buffer>,
    },
}

/// Dummy instances of various resources that we fill unused slots in binding
/// arrays with.
#[derive(Resource)]
pub struct FallbackBindlessResources {
    /// A dummy filtering sampler.
    filtering_sampler: Sampler,
    /// A dummy non-filtering sampler.
    non_filtering_sampler: Sampler,
    /// A dummy comparison sampler.
    comparison_sampler: Sampler,
}

/// The `wgpu` ID of a single bindless or non-bindless resource.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum BindingResourceId {
    /// A buffer.
    Buffer(BufferId),
    /// A texture view, with the given dimension.
    TextureView(TextureViewDimension, TextureViewId),
    /// A sampler.
    Sampler(SamplerId),
    /// A buffer containing plain old data.
    ///
    /// This corresponds to the `#[data]` structure-level attribute on
    /// `AsBindGroup`.
    DataBuffer,
}

/// OpenHL patch: a material's binding shape and resources, sorted by bindless index: every
/// binding (data bindings included, as `DataBuffer` with their size) with its resource id and, for
/// samplers, the sampler binding type (Codex review A3: an in-place update must match the slot's
/// exact binding shape, not just its non-data resources).
fn openhl_signature(unprepared: &UnpreparedBindGroup) -> Vec<(u32, BindingResourceId, u64)> {
    let mut v: Vec<(u32, BindingResourceId, u64)> = unprepared
        .bindings
        .iter()
        .map(|(i, r)| {
            let extra = match r {
                OwnedBindingResource::Data(d) => d.len() as u64,
                OwnedBindingResource::Sampler(t, _) => match t {
                    bevy_render::render_resource::SamplerBindingType::Filtering => 1,
                    bevy_render::render_resource::SamplerBindingType::NonFiltering => 2,
                    bevy_render::render_resource::SamplerBindingType::Comparison => 3,
                },
                _ => 0,
            };
            (*i, BindingResourceId::from(r), extra)
        })
        .collect();
    v.sort_unstable_by_key(|(i, _, _)| *i);
    v
}

/// OpenHL patch switch: `OPENHL_MATERIAL_INPLACE=0` turns the in-place path off (every modified
/// bindless material is freed and re-allocated, invalidating its slab's bind group). That is the
/// t11a1 patch's behaviour (old slab preferred, rebound tracking), not fully stock Bevy.
fn openhl_material_inplace() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_MATERIAL_INPLACE").map_or(true, |v| v != "0"))
}

/// A temporary list of references to `wgpu` bindless resources.
///
/// We need this because the `wgpu` bindless API takes a slice of references.
/// Thus we need to create intermediate vectors of bindless resources in order
/// to satisfy `wgpu`'s lifetime requirements.
enum BindingResourceArray<'a> {
    /// A list of bindings.
    Buffers(Vec<BufferBinding<'a>>),
    /// A list of texture views.
    TextureViews(Vec<&'a WgpuTextureView>),
    /// A list of samplers.
    Samplers(Vec<&'a WgpuSampler>),
}

/// The location of a material (either bindless or non-bindless) within the
/// slabs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable, Reflect)]
#[reflect(Clone, Default)]
#[repr(C)]
pub struct MaterialBindingId {
    /// The index of the bind group (slab) where the GPU data is located.
    pub group: MaterialBindGroupIndex,
    /// The slot within that bind group.
    ///
    /// Non-bindless materials will always have a slot of 0.
    pub slot: MaterialBindGroupSlot,
}

/// The index of each material bind group.
///
/// In bindless mode, each bind group contains multiple materials. In
/// non-bindless mode, each bind group contains only one material.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable, Reflect, Deref, DerefMut,
)]
#[reflect(Default, Clone, PartialEq, Hash)]
#[repr(C)]
pub struct MaterialBindGroupIndex(pub u32);

impl From<u32> for MaterialBindGroupIndex {
    fn from(value: u32) -> Self {
        MaterialBindGroupIndex(value)
    }
}

/// The index of the slot containing material data within each material bind
/// group.
///
/// In bindless mode, this slot is needed to locate the material data in each
/// bind group, since multiple materials are packed into a single slab. In
/// non-bindless mode, this slot is always 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable, Reflect, Deref, DerefMut)]
#[reflect(Default, Clone, PartialEq)]
#[repr(C)]
pub struct MaterialBindGroupSlot(pub u32);

/// The CPU/GPU synchronization state of a buffer that we maintain.
///
/// Currently, the only buffer that we maintain is the
/// [`MaterialBindlessIndexTable`].
enum BufferDirtyState {
    /// The buffer is currently synchronized between the CPU and GPU.
    Clean,
    /// The buffer hasn't been created yet.
    NeedsReserve,
    /// The buffer exists on both CPU and GPU, but the GPU data is out of date.
    NeedsUpload,
}

/// Information that describes a potential allocation of an
/// [`UnpreparedBindGroup`] into a slab.
struct BindlessAllocationCandidate {
    /// A map that, for every resource in the [`UnpreparedBindGroup`] that
    /// already existed in this slab, maps bindless index of that resource to
    /// its slot in the appropriate binding array.
    pre_existing_resources: HashMap<BindlessIndex, u32>,
    /// Stores the number of free slots that are needed to satisfy this
    /// allocation.
    needed_free_slots: u32,
}

/// A trait that allows fetching the [`BindingResourceId`] from a
/// [`BindlessResourceType`].
///
/// This is used when freeing bindless resources, in order to locate the IDs
/// assigned to each resource so that they can be removed from the appropriate
/// maps.
trait GetBindingResourceId {
    /// Returns the [`BindingResourceId`] for this resource.
    ///
    /// `resource_type` specifies this resource's type. This is used for
    /// textures, as a `wgpu` [`TextureView`] doesn't store enough information
    /// itself to determine its dimension.
    fn binding_resource_id(&self, resource_type: BindlessResourceType) -> BindingResourceId;
}

/// The public interface to a slab, which represents a single bind group.
pub struct MaterialSlab<'a>(MaterialSlabImpl<'a>);

/// The actual implementation of a material slab.
///
/// This has bindless and non-bindless variants.
enum MaterialSlabImpl<'a> {
    /// The implementation of the slab interface we use when the slab
    /// is bindless.
    Bindless(&'a MaterialBindlessSlab),
    /// The implementation of the slab interface we use when the slab
    /// is non-bindless.
    NonBindless(MaterialNonBindlessSlab<'a>),
}

/// A single bind group that the [`MaterialBindGroupNonBindlessAllocator`]
/// manages.
enum MaterialNonBindlessSlab<'a> {
    /// A slab that has a bind group.
    Prepared(&'a PreparedBindGroup),
    /// A slab that doesn't yet have a bind group.
    Unprepared,
}

/// Manages an array of untyped plain old data on GPU and allocates individual
/// slots within that array.
///
/// This supports the `#[data]` attribute of `AsBindGroup`.
struct MaterialDataBuffer {
    /// The number of the binding that we attach this storage buffer to.
    binding_number: BindingNumber,
    /// The actual data.
    ///
    /// Note that this is untyped (`u8`); the actual aligned size of each
    /// element is given by [`Self::aligned_element_size`];
    buffer: RetainedRawBufferVec<u8>,
    /// The size of each element in the buffer, including padding and alignment
    /// if any.
    aligned_element_size: u32,
    /// A list of free slots within the buffer.
    free_slots: Vec<u32>,
    /// The actual number of slots that have been allocated.
    len: u32,
}

/// A buffer containing plain old data, already packed into the appropriate GPU
/// format, and that can be updated incrementally.
///
/// This structure exists in order to encapsulate the lazy update
/// ([`BufferDirtyState`]) logic in a single place.
#[derive(Deref, DerefMut)]
struct RetainedRawBufferVec<T>
where
    T: Pod,
{
    /// The contents of the buffer.
    #[deref]
    buffer: RawBufferVec<T>,
    /// Whether the contents of the buffer have been uploaded to the GPU.
    dirty: BufferDirtyState,
}

/// The size of the buffer that we assign to unused buffer slots, in bytes.
///
/// This is essentially arbitrary, as it doesn't seem to matter to `wgpu` what
/// the size is.
const DEFAULT_BINDLESS_FALLBACK_BUFFER_SIZE: u64 = 16;

impl From<u32> for MaterialBindGroupSlot {
    fn from(value: u32) -> Self {
        MaterialBindGroupSlot(value)
    }
}

impl From<MaterialBindGroupSlot> for u32 {
    fn from(value: MaterialBindGroupSlot) -> Self {
        value.0
    }
}

impl<'a> From<&'a OwnedBindingResource> for BindingResourceId {
    fn from(value: &'a OwnedBindingResource) -> Self {
        match *value {
            OwnedBindingResource::Buffer(ref buffer) => BindingResourceId::Buffer(buffer.id()),
            OwnedBindingResource::Data(_) => BindingResourceId::DataBuffer,
            OwnedBindingResource::TextureView(ref texture_view_dimension, ref texture_view) => {
                BindingResourceId::TextureView(*texture_view_dimension, texture_view.id())
            }
            OwnedBindingResource::Sampler(_, ref sampler) => {
                BindingResourceId::Sampler(sampler.id())
            }
        }
    }
}

impl GetBindingResourceId for Buffer {
    fn binding_resource_id(&self, _: BindlessResourceType) -> BindingResourceId {
        BindingResourceId::Buffer(self.id())
    }
}

impl GetBindingResourceId for Sampler {
    fn binding_resource_id(&self, _: BindlessResourceType) -> BindingResourceId {
        BindingResourceId::Sampler(self.id())
    }
}

impl GetBindingResourceId for TextureView {
    fn binding_resource_id(&self, resource_type: BindlessResourceType) -> BindingResourceId {
        let texture_view_dimension = match resource_type {
            BindlessResourceType::Texture1d => TextureViewDimension::D1,
            BindlessResourceType::Texture2d => TextureViewDimension::D2,
            BindlessResourceType::Texture2dArray => TextureViewDimension::D2Array,
            BindlessResourceType::Texture3d => TextureViewDimension::D3,
            BindlessResourceType::TextureCube => TextureViewDimension::Cube,
            BindlessResourceType::TextureCubeArray => TextureViewDimension::CubeArray,
            _ => panic!("Resource type is not a texture"),
        };
        BindingResourceId::TextureView(texture_view_dimension, self.id())
    }
}

impl MaterialBindGroupAllocator {
    /// Creates a new [`MaterialBindGroupAllocator`] managing the data for a
    /// single material.
    pub fn new(
        render_device: &RenderDevice,
        label: &'static str,
        bindless_descriptor: Option<BindlessDescriptor>,
        bind_group_layout: BindGroupLayoutDescriptor,
        slab_capacity: Option<BindlessSlabResourceLimit>,
    ) -> MaterialBindGroupAllocator {
        if let Some(bindless_descriptor) = bindless_descriptor {
            MaterialBindGroupAllocator::Bindless(Box::new(MaterialBindGroupBindlessAllocator::new(
                render_device,
                label,
                bindless_descriptor,
                bind_group_layout,
                slab_capacity,
            )))
        } else {
            MaterialBindGroupAllocator::NonBindless(Box::new(
                MaterialBindGroupNonBindlessAllocator::new(label),
            ))
        }
    }

    /// Returns the slab with the given index, if one exists.
    pub fn get(&self, group: MaterialBindGroupIndex) -> Option<MaterialSlab<'_>> {
        match *self {
            MaterialBindGroupAllocator::Bindless(ref bindless_allocator) => bindless_allocator
                .get(group)
                .map(|bindless_slab| MaterialSlab(MaterialSlabImpl::Bindless(bindless_slab))),
            MaterialBindGroupAllocator::NonBindless(ref non_bindless_allocator) => {
                non_bindless_allocator.get(group).map(|non_bindless_slab| {
                    MaterialSlab(MaterialSlabImpl::NonBindless(non_bindless_slab))
                })
            }
        }
    }

    /// Allocates an [`UnpreparedBindGroup`] and returns the resulting binding ID.
    ///
    /// This method should generally be preferred over
    /// [`Self::allocate_prepared`], because this method supports both bindless
    /// and non-bindless bind groups. Only use [`Self::allocate_prepared`] if
    /// you need to prepare the bind group yourself.
    pub fn allocate_unprepared(
        &mut self,
        unprepared_bind_group: UnpreparedBindGroup,
        bind_group_layout: &BindGroupLayoutDescriptor,
    ) -> MaterialBindingId {
        self.openhl_allocate_unprepared_class(unprepared_bind_group, bind_group_layout, 0)
    }

    /// OpenHL patch: [`Self::allocate_unprepared`] into a slab of the given class
    /// ([`openhl_slab_class`]; ignored by non-bindless allocators).
    pub fn openhl_allocate_unprepared_class(
        &mut self,
        unprepared_bind_group: UnpreparedBindGroup,
        bind_group_layout: &BindGroupLayoutDescriptor,
        class: u8,
    ) -> MaterialBindingId {
        match *self {
            MaterialBindGroupAllocator::Bindless(
                ref mut material_bind_group_bindless_allocator,
            ) => material_bind_group_bindless_allocator.allocate_unprepared(unprepared_bind_group, class),
            MaterialBindGroupAllocator::NonBindless(
                ref mut material_bind_group_non_bindless_allocator,
            ) => material_bind_group_non_bindless_allocator
                .allocate_unprepared(unprepared_bind_group, (*bind_group_layout).clone()),
        }
    }

    /// OpenHL patch (t11a1 model flicker): re-prepares a modified material. Stock Bevy freed the
    /// old binding and allocated anew in the *first* slab with room, so a modified material
    /// could move slab/slot. GPU-built mesh instances cache their `MaterialBindingId` at
    /// extraction and are not re-extracted when only the material asset changes, so they kept
    /// sampling the old slot (another material's textures once it is reused). The texture-leak
    /// fix made slabs regain room, which made moves common. Now the old slab is tried first (its
    /// free list is LIFO, so the material gets its own slot back); a binding that still moves
    /// is queued in [`OPENHL_REBOUND`] so its mesh instances re-extract.
    pub fn openhl_reallocate_unprepared(
        &mut self,
        old: MaterialBindingId,
        material: bevy_asset::UntypedAssetId,
        unprepared_bind_group: UnpreparedBindGroup,
        bind_group_layout: &BindGroupLayoutDescriptor,
        class: u8,
    ) -> MaterialBindingId {
        // OpenHL patch (render lead v13, render-70 fix): the class is sticky. A re-prepared
        // material keeps its slab's class even if its alpha mode changed (NPC fade-ins go Blend ->
        // opaque, layered cloth turns masked once its textures load), so a modify never moves it
        // for class reasons and moves stay as rare as before classes (render-70: class-driven
        // moves left NPC pieces and the Great Hall banners undrawn). Classes are a performance
        // partition only, so a material in a slab of another class still draws correctly.
        let class = match *self {
            MaterialBindGroupAllocator::Bindless(ref a) => a.slabs.get(old.group.0 as usize).map_or(class, |s| s.openhl_class),
            MaterialBindGroupAllocator::NonBindless(_) => class,
        };
        // OpenHL patch (render lead v12): unchanged resources = rewrite the data in place.
        if openhl_material_inplace()
            && let MaterialBindGroupAllocator::Bindless(ref mut a) = *self
            && let Some(slab) = a.slabs.get_mut(old.group.0 as usize)
            && slab.openhl_class == class
            && slab.openhl_update_in_place(old.slot, &unprepared_bind_group)
        {
            OPENHL_INPLACE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            if openhl_watched(material) {
                bevy_log::info!("inplace-diag f{}: {:?} updated in place at slab {} slot {}", OPENHL_DIAG_FRAME.load(core::sync::atomic::Ordering::Relaxed), material, old.group.0, old.slot.0);
            }
            return old;
        }
        self.free(old);
        let new = match *self {
            MaterialBindGroupAllocator::Bindless(ref mut a) => {
                a.allocate_unprepared_preferring(unprepared_bind_group, old.group, class)
            }
            MaterialBindGroupAllocator::NonBindless(ref mut a) => {
                a.allocate_unprepared(unprepared_bind_group, (*bind_group_layout).clone())
            }
        };
        if new != old {
            openhl_note_rebound(material);
        }
        if openhl_watched(material) {
            bevy_log::info!(
                "inplace-diag f{}: {:?} re-allocated: slab {} slot {} -> slab {} slot {}{}",
                OPENHL_DIAG_FRAME.load(core::sync::atomic::Ordering::Relaxed),
                material,
                old.group.0,
                old.slot.0,
                new.group.0,
                new.slot.0,
                if new != old { " (MOVED, rebound queued)" } else { "" }
            );
        }
        new
    }

    /// Places a pre-prepared bind group into a slab.
    ///
    /// For bindless materials, the allocator internally manages the bind
    /// groups, so calling this method will panic if this is a bindless
    /// allocator. Only non-bindless allocators support this method.
    ///
    /// It's generally preferred to use [`Self::allocate_unprepared`], because
    /// that method supports both bindless and non-bindless allocators. Only use
    /// this method if you need to prepare the bind group yourself.
    pub fn allocate_prepared(
        &mut self,
        prepared_bind_group: PreparedBindGroup,
    ) -> MaterialBindingId {
        match *self {
            MaterialBindGroupAllocator::Bindless(_) => {
                panic!(
                    "Bindless resources are incompatible with implementing `as_bind_group` \
                     directly; implement `unprepared_bind_group` instead or disable bindless"
                )
            }
            MaterialBindGroupAllocator::NonBindless(ref mut non_bindless_allocator) => {
                non_bindless_allocator.allocate_prepared(prepared_bind_group)
            }
        }
    }

    /// Deallocates the material with the given binding ID.
    ///
    /// Any resources that are no longer referenced are removed from the slab.
    pub fn free(&mut self, material_binding_id: MaterialBindingId) {
        match *self {
            MaterialBindGroupAllocator::Bindless(
                ref mut material_bind_group_bindless_allocator,
            ) => material_bind_group_bindless_allocator.free(material_binding_id),
            MaterialBindGroupAllocator::NonBindless(
                ref mut material_bind_group_non_bindless_allocator,
            ) => material_bind_group_non_bindless_allocator.free(material_binding_id),
        }
    }

    /// Recreates any bind groups corresponding to slabs that have been modified
    /// since last calling [`MaterialBindGroupAllocator::prepare_bind_groups`].
    pub fn prepare_bind_groups(
        &mut self,
        render_device: &RenderDevice,
        pipeline_cache: &PipelineCache,
        fallback_bindless_resources: &FallbackBindlessResources,
        fallback_image: &FallbackImage,
    ) {
        match *self {
            MaterialBindGroupAllocator::Bindless(
                ref mut material_bind_group_bindless_allocator,
            ) => material_bind_group_bindless_allocator.prepare_bind_groups(
                render_device,
                pipeline_cache,
                fallback_bindless_resources,
                fallback_image,
            ),
            MaterialBindGroupAllocator::NonBindless(
                ref mut material_bind_group_non_bindless_allocator,
            ) => material_bind_group_non_bindless_allocator
                .prepare_bind_groups(render_device, pipeline_cache),
        }
    }

    /// Uploads the contents of all buffers that this
    /// [`MaterialBindGroupAllocator`] manages to the GPU.
    ///
    /// Non-bindless allocators don't currently manage any buffers, so this
    /// method only has an effect for bindless allocators.
    pub fn write_buffers(&mut self, render_device: &RenderDevice, render_queue: &RenderQueue) {
        match *self {
            MaterialBindGroupAllocator::Bindless(
                ref mut material_bind_group_bindless_allocator,
            ) => material_bind_group_bindless_allocator.write_buffers(render_device, render_queue),
            MaterialBindGroupAllocator::NonBindless(_) => {
                // Not applicable.
            }
        }
    }

    /// Get number of allocated slabs for bindless material, returns 0 if it is
    /// [`Self::NonBindless`].
    pub fn slab_count(&self) -> usize {
        match self {
            Self::Bindless(bless) => bless.slabs.len(),
            Self::NonBindless(_) => 0,
        }
    }

    /// Get total size of slabs allocated for bindless material, returns 0 if it is
    /// [`Self::NonBindless`].
    pub fn slabs_size(&self) -> usize {
        match self {
            Self::Bindless(bless) => bless
                .slabs
                .iter()
                .flat_map(|slab| {
                    slab.data_buffers
                        .iter()
                        .map(|(_, buffer)| buffer.buffer.len())
                })
                .sum(),
            Self::NonBindless(_) => 0,
        }
    }

    /// Get number of bindless material allocations in slabs, returns 0 if it is
    /// [`Self::NonBindless`].
    pub fn allocations(&self) -> u64 {
        match self {
            Self::Bindless(bless) => bless
                .slabs
                .iter()
                .map(|slab| u64::from(slab.allocated_resource_count))
                .sum(),
            Self::NonBindless(_) => 0,
        }
    }
}

impl MaterialBindlessIndexTable {
    /// Creates a new [`MaterialBindlessIndexTable`] for a single slab.
    fn new(
        bindless_index_table_descriptor: &BindlessIndexTableDescriptor,
    ) -> MaterialBindlessIndexTable {
        // Preallocate space for one bindings table, so that there will always be a buffer.
        let mut buffer = RetainedRawBufferVec::new(BufferUsages::STORAGE);
        for _ in *bindless_index_table_descriptor.indices.start
            ..*bindless_index_table_descriptor.indices.end
        {
            buffer.push(0);
        }

        MaterialBindlessIndexTable {
            buffer,
            index_range: bindless_index_table_descriptor.indices.clone(),
            binding_number: bindless_index_table_descriptor.binding_number,
        }
    }

    /// Returns the bindings in the binding index table.
    ///
    /// If the current [`MaterialBindlessIndexTable::index_range`] is M..N, then
    /// element *i* of the returned binding index table contains the slot of the
    /// bindless resource with bindless index *i* + M.
    fn get(&self, slot: MaterialBindGroupSlot) -> &[u32] {
        let struct_size = *self.index_range.end as usize - *self.index_range.start as usize;
        let start = struct_size * slot.0 as usize;
        &self.buffer.values()[start..(start + struct_size)]
    }

    /// Returns a single binding from the binding index table.
    fn get_binding(
        &self,
        slot: MaterialBindGroupSlot,
        bindless_index: BindlessIndex,
    ) -> Option<u32> {
        if bindless_index < self.index_range.start || bindless_index >= self.index_range.end {
            return None;
        }
        self.get(slot)
            .get((*bindless_index - *self.index_range.start) as usize)
            .copied()
    }

    fn table_length(&self) -> u32 {
        self.index_range.end.0 - self.index_range.start.0
    }

    /// Updates the binding index table for a single material.
    ///
    /// The `allocated_resource_slots` map contains a mapping from the
    /// [`BindlessIndex`] of each resource that the material references to the
    /// slot that that resource occupies in the appropriate binding array. This
    /// method serializes that map into a binding index table that the shader
    /// can read.
    fn set(
        &mut self,
        slot: MaterialBindGroupSlot,
        allocated_resource_slots: &HashMap<BindlessIndex, u32>,
    ) {
        let table_len = self.table_length() as usize;
        let range = (slot.0 as usize * table_len)..((slot.0 as usize + 1) * table_len);
        while self.buffer.len() < range.end {
            self.buffer.push(0);
        }

        for (&bindless_index, &resource_slot) in allocated_resource_slots {
            if self.index_range.contains(&bindless_index) {
                self.buffer.set(
                    *bindless_index + range.start as u32 - *self.index_range.start,
                    resource_slot,
                );
            }
        }

        // Mark the buffer as needing to be recreated, in case we grew it.
        self.buffer.dirty = BufferDirtyState::NeedsReserve;
    }

    /// Returns the [`BindGroupEntry`] for the index table itself.
    fn bind_group_entry(&self) -> BindGroupEntry<'_> {
        BindGroupEntry {
            binding: *self.binding_number,
            resource: self
                .buffer
                .buffer()
                .expect("Bindings buffer must exist")
                .as_entire_binding(),
        }
    }
}

impl<T> RetainedRawBufferVec<T>
where
    T: Pod,
{
    /// Creates a new empty [`RetainedRawBufferVec`] supporting the given
    /// [`BufferUsages`].
    fn new(buffer_usages: BufferUsages) -> RetainedRawBufferVec<T> {
        RetainedRawBufferVec {
            buffer: RawBufferVec::new(buffer_usages),
            dirty: BufferDirtyState::NeedsUpload,
        }
    }

    /// Recreates the GPU backing buffer if needed.
    fn prepare(&mut self, render_device: &RenderDevice) {
        match self.dirty {
            BufferDirtyState::Clean | BufferDirtyState::NeedsUpload => {}
            BufferDirtyState::NeedsReserve => {
                let capacity = self.buffer.len();
                self.buffer.reserve(capacity, render_device);
                self.dirty = BufferDirtyState::NeedsUpload;
            }
        }
    }

    /// Writes the current contents of the buffer to the GPU if necessary.
    fn write(&mut self, render_device: &RenderDevice, render_queue: &RenderQueue) {
        match self.dirty {
            BufferDirtyState::Clean => {}
            BufferDirtyState::NeedsReserve | BufferDirtyState::NeedsUpload => {
                self.buffer.write_buffer(render_device, render_queue);
                self.dirty = BufferDirtyState::Clean;
            }
        }
    }
}

impl MaterialBindGroupBindlessAllocator {
    /// Creates a new [`MaterialBindGroupBindlessAllocator`] managing the data
    /// for a single bindless material.
    fn new(
        render_device: &RenderDevice,
        label: &'static str,
        bindless_descriptor: BindlessDescriptor,
        bind_group_layout: BindGroupLayoutDescriptor,
        slab_capacity: Option<BindlessSlabResourceLimit>,
    ) -> MaterialBindGroupBindlessAllocator {
        let fallback_buffers = bindless_descriptor
            .buffers
            .iter()
            .map(|bindless_buffer_descriptor| {
                (
                    bindless_buffer_descriptor.bindless_index,
                    render_device.create_buffer(&BufferDescriptor {
                        label: Some("bindless fallback buffer"),
                        size: match bindless_buffer_descriptor.size {
                            Some(size) => size as u64,
                            None => DEFAULT_BINDLESS_FALLBACK_BUFFER_SIZE,
                        },
                        usage: BufferUsages::STORAGE,
                        mapped_at_creation: false,
                    }),
                )
            })
            .collect();

        MaterialBindGroupBindlessAllocator {
            label,
            slabs: vec![],
            bind_group_layout,
            bindless_descriptor,
            fallback_buffers,
            slab_capacity: slab_capacity
                .expect("Non-bindless materials should use the non-bindless allocator")
                .resolve(),
        }
    }

    /// Allocates the resources for a single material into a slab and returns
    /// the resulting ID.
    ///
    /// The returned [`MaterialBindingId`] can later be used to fetch the slab
    /// that was used.
    ///
    /// This function can't fail. If all slabs are full, then a new slab is
    /// created, and the material is allocated into it.
    fn allocate_unprepared(
        &mut self,
        mut unprepared_bind_group: UnpreparedBindGroup,
        class: u8,
    ) -> MaterialBindingId {
        for (slab_index, slab) in self.slabs.iter_mut().enumerate() {
            // OpenHL patch (slab classes): only slabs of the material's class. Review (v13 item 7):
            // an empty slab of another class is taken over (slabs never shrink, so otherwise
            // each class keeps its own peak). It holds no live material and its bind group was
            // dropped when it emptied, so nothing still refers to it by class.
            if slab.openhl_class != class {
                if slab.live_allocation_count != 0 {
                    continue;
                }
                slab.openhl_class = class;
            }
            trace!("Trying to allocate in slab {}", slab_index);
            match slab.try_allocate(unprepared_bind_group, self.slab_capacity) {
                Ok(slot) => {
                    return MaterialBindingId {
                        group: MaterialBindGroupIndex(slab_index as u32),
                        slot,
                    };
                }
                Err(bind_group) => unprepared_bind_group = bind_group,
            }
        }

        let group = MaterialBindGroupIndex(self.slabs.len() as u32);
        let mut slab = MaterialBindlessSlab::new(&self.bindless_descriptor);
        slab.openhl_class = class;
        self.slabs.push(slab);

        // Allocate into the newly-pushed slab.
        let Ok(slot) = self
            .slabs
            .last_mut()
            .expect("We just pushed a slab")
            .try_allocate(unprepared_bind_group, self.slab_capacity)
        else {
            panic!("An allocation into an empty slab should always succeed")
        };

        MaterialBindingId { group, slot }
    }

    /// OpenHL patch: [`Self::allocate_unprepared`], trying `prefer` first.
    fn allocate_unprepared_preferring(
        &mut self,
        mut unprepared_bind_group: UnpreparedBindGroup,
        prefer: MaterialBindGroupIndex,
        class: u8,
    ) -> MaterialBindingId {
        if let Some(slab) = self.slabs.get_mut(prefer.0 as usize)
            && slab.openhl_class == class
        {
            match slab.try_allocate(unprepared_bind_group, self.slab_capacity) {
                Ok(slot) => return MaterialBindingId { group: prefer, slot },
                Err(b) => unprepared_bind_group = b,
            }
        }
        self.allocate_unprepared(unprepared_bind_group, class)
    }

    /// Deallocates the material with the given binding ID.
    ///
    /// Any resources that are no longer referenced are removed from the slab.
    fn free(&mut self, material_binding_id: MaterialBindingId) {
        self.slabs
            .get_mut(material_binding_id.group.0 as usize)
            .expect("Slab should exist")
            .free(material_binding_id.slot, &self.bindless_descriptor);
    }

    /// Returns the slab with the given bind group index.
    ///
    /// A [`MaterialBindGroupIndex`] can be fetched from a
    /// [`MaterialBindingId`].
    fn get(&self, group: MaterialBindGroupIndex) -> Option<&MaterialBindlessSlab> {
        self.slabs.get(group.0 as usize)
    }

    /// Recreates any bind groups corresponding to slabs that have been modified
    /// since last calling
    /// [`MaterialBindGroupBindlessAllocator::prepare_bind_groups`].
    fn prepare_bind_groups(
        &mut self,
        render_device: &RenderDevice,
        pipeline_cache: &PipelineCache,
        fallback_bindless_resources: &FallbackBindlessResources,
        fallback_image: &FallbackImage,
    ) {
        for slab in &mut self.slabs {
            slab.prepare(
                render_device,
                pipeline_cache,
                self.label,
                &self.bind_group_layout,
                fallback_bindless_resources,
                &self.fallback_buffers,
                fallback_image,
                &self.bindless_descriptor,
                self.slab_capacity,
            );
        }
    }

    /// Writes any buffers that we're managing to the GPU.
    ///
    /// Currently, this only consists of the bindless index tables.
    fn write_buffers(&mut self, render_device: &RenderDevice, render_queue: &RenderQueue) {
        for slab in &mut self.slabs {
            slab.write_buffer(render_device, render_queue);
        }
    }
}

impl MaterialBindlessSlab {
    /// Attempts to allocate the given unprepared bind group in this slab.
    ///
    /// If the allocation succeeds, this method returns the slot that the
    /// allocation was placed in. If the allocation fails because the slab was
    /// full, this method returns the unprepared bind group back to the caller
    /// so that it can try to allocate again.
    fn try_allocate(
        &mut self,
        unprepared_bind_group: UnpreparedBindGroup,
        slot_capacity: u32,
    ) -> Result<MaterialBindGroupSlot, UnpreparedBindGroup> {
        // Locate pre-existing resources, and determine how many free slots we need.
        let Some(allocation_candidate) = self.check_allocation(&unprepared_bind_group) else {
            return Err(unprepared_bind_group);
        };

        // Check to see if we have enough free space.
        //
        // As a special case, note that if *nothing* is allocated in this slab,
        // then we always allow a material to be placed in it, regardless of the
        // number of bindings the material has. This is so that, if the
        // platform's maximum bindless count is set too low to hold even a
        // single material, we can still place each material into a separate
        // slab instead of failing outright.
        if self.allocated_resource_count > 0
            && self.allocated_resource_count + allocation_candidate.needed_free_slots
                > slot_capacity
        {
            trace!("Slab is full, can't allocate");
            return Err(unprepared_bind_group);
        }

        // OK, we can allocate in this slab. Assign a slot ID.
        let slot = match self.free_slots.pop() {
            Some(slot) => slot,
            None => {
                // The material bind group slot is packed into 16 bits on
                // the GPU, so spill to a new slab before we would overflow.
                if self.live_allocation_count > 0xFFFF {
                    trace!("Slab material bind group slot would overflow, can't allocate");
                    return Err(unprepared_bind_group);
                }
                MaterialBindGroupSlot(self.live_allocation_count)
            }
        };

        // Bump the live allocation count.
        self.live_allocation_count += 1;

        // OpenHL patch (in-place material updates): remember the slot's resources.
        self.openhl_signatures.insert(slot.0, openhl_signature(&unprepared_bind_group));
        // OpenHL patch (RC35 diagnostics): the data written for the slot.
        for (i, r) in unprepared_bind_group.bindings.iter().filter(|_| openhl_diag_on()) {
            if let OwnedBindingResource::Data(d) = r {
                self.openhl_data_hash.insert((slot.0, *i), openhl_hash(d));
            }
        }

        // Insert the resources into the binding arrays.
        let allocated_resource_slots =
            self.insert_resources(unprepared_bind_group.bindings, allocation_candidate);

        // Serialize the allocated resource slots.
        for bindless_index_table in &mut self.bindless_index_tables {
            bindless_index_table.set(slot, &allocated_resource_slots);
        }

        // Invalidate the cached bind group.
        self.bind_group = None;

        Ok(slot)
    }

    /// Gathers the information needed to determine whether the given unprepared
    /// bind group can be allocated in this slab.
    fn check_allocation(
        &self,
        unprepared_bind_group: &UnpreparedBindGroup,
    ) -> Option<BindlessAllocationCandidate> {
        let mut allocation_candidate = BindlessAllocationCandidate {
            pre_existing_resources: HashMap::default(),
            needed_free_slots: 0,
        };

        for &(bindless_index, ref owned_binding_resource) in unprepared_bind_group.bindings.iter() {
            let bindless_index = BindlessIndex(bindless_index);
            match *owned_binding_resource {
                OwnedBindingResource::Buffer(ref buffer) => {
                    let Some(binding_array) = self.buffers.get(&bindless_index) else {
                        error!(
                            "Binding array wasn't present for buffer at index {:?}",
                            bindless_index
                        );
                        return None;
                    };
                    match binding_array.find(BindingResourceId::Buffer(buffer.id())) {
                        Some(slot) => {
                            allocation_candidate
                                .pre_existing_resources
                                .insert(bindless_index, slot);
                        }
                        None => allocation_candidate.needed_free_slots += 1,
                    }
                }

                OwnedBindingResource::Data(_) => {
                    // The size of a data buffer is unlimited.
                }

                OwnedBindingResource::TextureView(texture_view_dimension, ref texture_view) => {
                    let bindless_resource_type = BindlessResourceType::from(texture_view_dimension);
                    match self
                        .textures
                        .get(&bindless_resource_type)
                        .expect("Missing binding array for texture")
                        .find(BindingResourceId::TextureView(
                            texture_view_dimension,
                            texture_view.id(),
                        )) {
                        Some(slot) => {
                            allocation_candidate
                                .pre_existing_resources
                                .insert(bindless_index, slot);
                        }
                        None => {
                            allocation_candidate.needed_free_slots += 1;
                        }
                    }
                }

                OwnedBindingResource::Sampler(sampler_binding_type, ref sampler) => {
                    let bindless_resource_type = BindlessResourceType::from(sampler_binding_type);
                    match self
                        .samplers
                        .get(&bindless_resource_type)
                        .expect("Missing binding array for sampler")
                        .find(BindingResourceId::Sampler(sampler.id()))
                    {
                        Some(slot) => {
                            allocation_candidate
                                .pre_existing_resources
                                .insert(bindless_index, slot);
                        }
                        None => {
                            allocation_candidate.needed_free_slots += 1;
                        }
                    }
                }
            }
        }

        Some(allocation_candidate)
    }

    /// Inserts the given [`BindingResources`] into this slab.
    ///
    /// Returns a table that maps the bindless index of each resource to its
    /// slot in its binding array.
    fn insert_resources(
        &mut self,
        mut binding_resources: BindingResources,
        allocation_candidate: BindlessAllocationCandidate,
    ) -> HashMap<BindlessIndex, u32> {
        let mut allocated_resource_slots = HashMap::default();

        for (bindless_index, owned_binding_resource) in binding_resources.drain(..) {
            let bindless_index = BindlessIndex(bindless_index);

            let pre_existing_slot = allocation_candidate
                .pre_existing_resources
                .get(&bindless_index);

            // Otherwise, we need to insert it anew.
            let binding_resource_id = BindingResourceId::from(&owned_binding_resource);
            let increment_allocated_resource_count = match owned_binding_resource {
                OwnedBindingResource::Buffer(buffer) => {
                    let slot = self
                        .buffers
                        .get_mut(&bindless_index)
                        .expect("Buffer binding array should exist")
                        .insert(binding_resource_id, buffer);
                    allocated_resource_slots.insert(bindless_index, slot);

                    if let Some(pre_existing_slot) = pre_existing_slot {
                        assert_eq!(*pre_existing_slot, slot);

                        false
                    } else {
                        true
                    }
                }
                OwnedBindingResource::Data(data) => {
                    if pre_existing_slot.is_some() {
                        panic!("Data buffers can't be deduplicated")
                    }

                    let slot = self
                        .data_buffers
                        .get_mut(&bindless_index)
                        .expect("Data buffer binding array should exist")
                        .insert(&data);
                    allocated_resource_slots.insert(bindless_index, slot);
                    false
                }
                OwnedBindingResource::TextureView(texture_view_dimension, texture_view) => {
                    let bindless_resource_type = BindlessResourceType::from(texture_view_dimension);
                    let slot = self
                        .textures
                        .get_mut(&bindless_resource_type)
                        .expect("Texture array should exist")
                        .insert(binding_resource_id, texture_view);
                    allocated_resource_slots.insert(bindless_index, slot);

                    if let Some(pre_existing_slot) = pre_existing_slot {
                        assert_eq!(*pre_existing_slot, slot);

                        false
                    } else {
                        true
                    }
                }
                OwnedBindingResource::Sampler(sampler_binding_type, sampler) => {
                    let bindless_resource_type = BindlessResourceType::from(sampler_binding_type);
                    let slot = self
                        .samplers
                        .get_mut(&bindless_resource_type)
                        .expect("Sampler should exist")
                        .insert(binding_resource_id, sampler);
                    allocated_resource_slots.insert(bindless_index, slot);

                    if let Some(pre_existing_slot) = pre_existing_slot {
                        assert_eq!(*pre_existing_slot, slot);

                        false
                    } else {
                        true
                    }
                }
            };

            // Bump the allocated resource count.
            if increment_allocated_resource_count {
                self.allocated_resource_count += 1;
            }
        }

        allocated_resource_slots
    }

    /// Removes the material allocated in the given slot, with the given
    /// descriptor, from this slab.
    fn free(&mut self, slot: MaterialBindGroupSlot, bindless_descriptor: &BindlessDescriptor) {
        // Loop through each binding.
        for (bindless_index, bindless_resource_type) in
            bindless_descriptor.resources.iter().enumerate()
        {
            let bindless_index = BindlessIndex::from(bindless_index as u32);
            let Some(bindless_index_table) = self.get_bindless_index_table(bindless_index) else {
                continue;
            };
            let Some(bindless_binding) = bindless_index_table.get_binding(slot, bindless_index)
            else {
                continue;
            };

            // Free the binding. If the resource in question was anything other
            // than a data buffer, then it has a reference count and
            // consequently we need to decrement it.
            let decrement_allocated_resource_count = match *bindless_resource_type {
                BindlessResourceType::None => false,
                BindlessResourceType::Buffer => self
                    .buffers
                    .get_mut(&bindless_index)
                    .expect("Buffer should exist with that bindless index")
                    .remove(bindless_binding),
                BindlessResourceType::DataBuffer => {
                    self.data_buffers
                        .get_mut(&bindless_index)
                        .expect("Data buffer should exist with that bindless index")
                        .remove(bindless_binding);
                    false
                }
                BindlessResourceType::SamplerFiltering
                | BindlessResourceType::SamplerNonFiltering
                | BindlessResourceType::SamplerComparison => self
                    .samplers
                    .get_mut(bindless_resource_type)
                    .expect("Sampler array should exist")
                    .remove(bindless_binding),
                BindlessResourceType::Texture1d
                | BindlessResourceType::Texture2d
                | BindlessResourceType::Texture2dArray
                | BindlessResourceType::Texture3d
                | BindlessResourceType::TextureCube
                | BindlessResourceType::TextureCubeArray => self
                    .textures
                    .get_mut(bindless_resource_type)
                    .expect("Texture array should exist")
                    .remove(bindless_binding),
            };

            // If the slot is now free, decrement the allocated resource
            // count.
            if decrement_allocated_resource_count {
                self.allocated_resource_count -= 1;
            }
        }

        // Invalidate the cached bind group.
        self.bind_group = None;

        // Release the slot ID.
        if let Some(sig) = self.openhl_signatures.remove(&slot.0) {
            for (i, _, _) in sig {
                self.openhl_data_hash.remove(&(slot.0, i));
            }
        }
        self.free_slots.push(slot);
        self.live_allocation_count -= 1;
    }

    /// OpenHL patch (render lead v12; render-67: four flipbook paintings (`objects/video.rs`
    /// steps `uv_transform`) modified their StandardMaterial ~7 times a second each, and every
    /// modification freed and re-allocated the slot, invalidating the whole slab's bind group:
    /// the 2.6k-texture StandardMaterial and 1.9k-texture LayersExt slabs were rebuilt ~0.8x a
    /// frame, ~2.4 ms prepare + ~3.5 ms create bind group on the render thread).
    ///
    /// If `unprepared` references exactly the resources the slot already holds (same bindless
    /// indices, same buffer / texture view / sampler ids), only its plain-data bindings change:
    /// they are copied over the slot's existing data elements (same size, so the data buffer is
    /// not reallocated) and uploaded on the next `write_buffer`. The binding arrays, the index
    /// tables and the bind group stay exactly as they are, which is what a free + re-allocate
    /// into the same slot would have rebuilt them to. The signature covers the whole binding
    /// shape (data bindings and their sizes, sampler types), so the data elements resolved below
    /// are the slot's own. Mesh instances are still marked changed by the caller's usual path;
    /// only the slot move / rebound is avoided. Returns false (nothing touched) otherwise.
    fn openhl_update_in_place(&mut self, slot: MaterialBindGroupSlot, unprepared: &UnpreparedBindGroup) -> bool {
        if self.openhl_signatures.get(&slot.0) != Some(&openhl_signature(unprepared)) {
            return false;
        }
        // Resolve every data binding's element slot first, so a miss leaves the slab untouched.
        let mut writes = Vec::new();
        for (bindless_index, resource) in unprepared.bindings.iter() {
            let OwnedBindingResource::Data(data) = resource else { continue };
            let bindless_index = BindlessIndex(*bindless_index);
            let Some(element) = self.bindless_index_tables.iter().find_map(|t| t.get_binding(slot, bindless_index)) else {
                return false;
            };
            let Some(buffer) = self.data_buffers.get(&bindless_index) else { return false };
            let size = buffer.aligned_element_size as usize;
            let end = (element as usize + 1) * size;
            if data.len() != size || buffer.buffer.values().len() < end {
                return false;
            }
            writes.push((bindless_index, element as usize * size, data));
        }
        for (bindless_index, _, data) in writes.iter().filter(|_| openhl_diag_on()) {
            self.openhl_data_hash.insert((slot.0, bindless_index.0), openhl_hash(data));
        }
        for (bindless_index, start, data) in writes {
            let buffer = self.data_buffers.get_mut(&bindless_index).expect("checked above");
            buffer.buffer.values_mut()[start..start + data.len()].copy_from_slice(data);
            if matches!(buffer.buffer.dirty, BufferDirtyState::Clean) {
                buffer.buffer.dirty = BufferDirtyState::NeedsUpload;
            }
        }
        true
    }

    /// Recreates the bind group and bindless index table buffer if necessary.
    fn prepare(
        &mut self,
        render_device: &RenderDevice,
        pipeline_cache: &PipelineCache,
        label: &'static str,
        bind_group_layout: &BindGroupLayoutDescriptor,
        fallback_bindless_resources: &FallbackBindlessResources,
        fallback_buffers: &HashMap<BindlessIndex, Buffer>,
        fallback_image: &FallbackImage,
        bindless_descriptor: &BindlessDescriptor,
        slab_capacity: u32,
    ) {
        // Create the bindless index table buffers if needed.
        for bindless_index_table in &mut self.bindless_index_tables {
            bindless_index_table.buffer.prepare(render_device);
        }

        // Create any data buffers we were managing if necessary.
        for data_buffer in self.data_buffers.values_mut() {
            data_buffer.buffer.prepare(render_device);
        }

        // Create the bind group if needed.
        self.prepare_bind_group(
            render_device,
            pipeline_cache,
            label,
            bind_group_layout,
            fallback_bindless_resources,
            fallback_buffers,
            fallback_image,
            bindless_descriptor,
            slab_capacity,
        );
    }

    /// Recreates the bind group if this slab has been changed since the last
    /// time we created it.
    fn prepare_bind_group(
        &mut self,
        render_device: &RenderDevice,
        pipeline_cache: &PipelineCache,
        label: &'static str,
        bind_group_layout: &BindGroupLayoutDescriptor,
        fallback_bindless_resources: &FallbackBindlessResources,
        fallback_buffers: &HashMap<BindlessIndex, Buffer>,
        fallback_image: &FallbackImage,
        bindless_descriptor: &BindlessDescriptor,
        slab_capacity: u32,
    ) {
        // If the bind group is clean, then do nothing.
        if self.bind_group.is_some() {
            return;
        }

        // Determine whether we need to pad out our binding arrays with dummy
        // resources.
        let required_binding_array_size = if render_device
            .features()
            .contains(WgpuFeatures::PARTIALLY_BOUND_BINDING_ARRAY)
        {
            None
        } else {
            Some(slab_capacity)
        };

        let binding_resource_arrays = self.create_binding_resource_arrays(
            fallback_bindless_resources,
            fallback_buffers,
            fallback_image,
            bindless_descriptor,
            required_binding_array_size,
        );

        let mut bind_group_entries: Vec<_> = self
            .bindless_index_tables
            .iter()
            .map(|bindless_index_table| bindless_index_table.bind_group_entry())
            .collect();

        for &(&binding, ref binding_resource_array) in binding_resource_arrays.iter() {
            bind_group_entries.push(BindGroupEntry {
                binding,
                resource: match *binding_resource_array {
                    BindingResourceArray::Buffers(ref buffer_bindings) => {
                        BindingResource::BufferArray(&buffer_bindings[..])
                    }
                    BindingResourceArray::TextureViews(ref texture_views) => {
                        BindingResource::TextureViewArray(&texture_views[..])
                    }
                    BindingResourceArray::Samplers(ref samplers) => {
                        BindingResource::SamplerArray(&samplers[..])
                    }
                },
            });
        }

        // Create bind group entries for any data buffers we're managing.
        for data_buffer in self.data_buffers.values() {
            bind_group_entries.push(BindGroupEntry {
                binding: *data_buffer.binding_number,
                resource: data_buffer
                    .buffer
                    .buffer()
                    .expect("Backing data buffer must have been uploaded by now")
                    .as_entire_binding(),
            });
        }

        self.bind_group = Some(render_device.create_bind_group(
            Some(label),
            &pipeline_cache.get_bind_group_layout(bind_group_layout),
            &bind_group_entries,
        ));
        // OpenHL patch (RC35 diagnostics): which GPU buffers this bind group binds.
        self.openhl_bg_gen += 1;
        self.openhl_bg_buffers = self.openhl_current_buffers();
    }

    /// OpenHL patch (RC35 diagnostics): the index tables' then the data buffers' current GPU
    /// buffers (data buffers in bindless-index order).
    fn openhl_current_buffers(&self) -> Vec<bevy_render::render_resource::BufferId> {
        let mut data: Vec<_> = self.data_buffers.iter().collect();
        data.sort_by_key(|(i, _)| i.0);
        self.bindless_index_tables
            .iter()
            .filter_map(|t| t.buffer.buffer().map(|b| b.id()))
            .chain(data.into_iter().filter_map(|(_, d)| d.buffer.buffer().map(|b| b.id())))
            .collect()
    }

    /// OpenHL patch (RC35 diagnostics): a material slot's state, one line: the bind group (built?,
    /// generation, built against the current buffers?), then per bindless binding of the slot's
    /// signature the index-table value and whether it still points at that resource (texture
    /// views: the array slot holds the same view; data: the CPU element's hash equals the last
    /// data written for the slot).
    fn openhl_probe_slot(&self, slot: MaterialBindGroupSlot) -> String {
        use core::fmt::Write;
        let mut out = format!(
            "class {} bg {} gen {} buffers {} live {} |",
            self.openhl_class,
            self.bind_group.is_some(),
            self.openhl_bg_gen,
            if self.openhl_bg_buffers == self.openhl_current_buffers() { "same" } else { "REPLACED-SINCE-BG" },
            self.live_allocation_count
        );
        let Some(sig) = self.openhl_signatures.get(&slot.0) else {
            out.push_str(" NO SIGNATURE (slot not live)");
            return out;
        };
        let (mut ok, mut bad) = (0u32, vec![]);
        for (i, rid, _) in sig {
            let bi = BindlessIndex(*i);
            let v = self.get_bindless_index_table(bi).and_then(|t| t.get_binding(slot, bi));
            match (rid, v) {
                (_, None) => bad.push(format!("#{i} not in table")),
                (BindingResourceId::TextureView(dim, _), Some(v)) => {
                    let ty = BindlessResourceType::from(*dim);
                    let at = self.textures.get(&ty).and_then(|a| a.bindings.get(v as usize)).and_then(|b| b.as_ref()).map(|b| b.resource.binding_resource_id(ty));
                    if at.as_ref() == Some(rid) {
                        ok += 1;
                    } else {
                        bad.push(format!("tex #{i}->{v} holds {:?} not {:?}", at, rid));
                    }
                }
                (BindingResourceId::DataBuffer, Some(v)) => {
                    let Some(d) = self.data_buffers.get(&bi) else {
                        bad.push(format!("data #{i} no buffer"));
                        continue;
                    };
                    let size = d.aligned_element_size as usize;
                    let bytes = d.buffer.values().get(v as usize * size..(v as usize + 1) * size);
                    let h = bytes.map(openhl_hash);
                    let want = self.openhl_data_hash.get(&(slot.0, *i)).copied();
                    if h.is_some() && h == want {
                        ok += 1;
                    } else {
                        bad.push(format!("data #{i}->elem {v} hash {:?} want {:?} dirty {}", h, want, !matches!(d.buffer.dirty, BufferDirtyState::Clean)));
                    }
                    let _ = write!(out, " d#{i}=e{v}");
                }
                _ => ok += 1,
            }
        }
        let _ = write!(out, " ok {ok}");
        for b in bad {
            let _ = write!(out, " | BAD {b}");
        }
        out
    }

    /// Writes any buffers that we're managing to the GPU.
    ///
    /// Currently, this consists of the bindless index table plus any data
    /// buffers we're managing.
    fn write_buffer(&mut self, render_device: &RenderDevice, render_queue: &RenderQueue) {
        for bindless_index_table in &mut self.bindless_index_tables {
            bindless_index_table
                .buffer
                .write(render_device, render_queue);
        }

        for data_buffer in self.data_buffers.values_mut() {
            data_buffer.buffer.write(render_device, render_queue);
        }
    }

    /// Converts our binding arrays into binding resource arrays suitable for
    /// passing to `wgpu`.
    fn create_binding_resource_arrays<'a>(
        &'a self,
        fallback_bindless_resources: &'a FallbackBindlessResources,
        fallback_buffers: &'a HashMap<BindlessIndex, Buffer>,
        fallback_image: &'a FallbackImage,
        bindless_descriptor: &'a BindlessDescriptor,
        required_binding_array_size: Option<u32>,
    ) -> Vec<(&'a u32, BindingResourceArray<'a>)> {
        let mut binding_resource_arrays = vec![];

        // Build sampler bindings.
        self.create_sampler_binding_resource_arrays(
            &mut binding_resource_arrays,
            fallback_bindless_resources,
            bindless_descriptor,
            required_binding_array_size,
        );

        // Build texture bindings.
        self.create_texture_binding_resource_arrays(
            &mut binding_resource_arrays,
            fallback_image,
            bindless_descriptor,
            required_binding_array_size,
        );

        // Build buffer bindings.
        self.create_buffer_binding_resource_arrays(
            &mut binding_resource_arrays,
            fallback_buffers,
            bindless_descriptor,
            required_binding_array_size,
        );

        binding_resource_arrays
    }

    /// Accumulates sampler binding arrays into binding resource arrays suitable
    /// for passing to `wgpu`.
    fn create_sampler_binding_resource_arrays<'a, 'b>(
        &'a self,
        binding_resource_arrays: &'b mut Vec<(&'a u32, BindingResourceArray<'a>)>,
        fallback_bindless_resources: &'a FallbackBindlessResources,
        bindless_descriptor: &'a BindlessDescriptor,
        required_binding_array_size: Option<u32>,
    ) {
        // We have one binding resource array per sampler type.
        for (bindless_resource_type, fallback_sampler) in [
            (
                BindlessResourceType::SamplerFiltering,
                &fallback_bindless_resources.filtering_sampler,
            ),
            (
                BindlessResourceType::SamplerNonFiltering,
                &fallback_bindless_resources.non_filtering_sampler,
            ),
            (
                BindlessResourceType::SamplerComparison,
                &fallback_bindless_resources.comparison_sampler,
            ),
        ] {
            // Skip resource types not used by this material.
            if !bindless_descriptor
                .resources
                .contains(&bindless_resource_type)
            {
                continue;
            }

            let mut sampler_bindings = vec![];

            match self.samplers.get(&bindless_resource_type) {
                Some(sampler_bindless_binding_array) => {
                    for maybe_bindless_binding in sampler_bindless_binding_array.bindings.iter() {
                        match *maybe_bindless_binding {
                            Some(ref bindless_binding) => {
                                sampler_bindings.push(&*bindless_binding.resource);
                            }
                            None => sampler_bindings.push(&**fallback_sampler),
                        }
                    }
                }

                None => {
                    // Fill with a single fallback sampler.
                    sampler_bindings.push(&**fallback_sampler);
                }
            }

            if let Some(required_binding_array_size) = required_binding_array_size {
                sampler_bindings.extend(iter::repeat_n(
                    &**fallback_sampler,
                    required_binding_array_size as usize - sampler_bindings.len(),
                ));
            }

            let binding_number = bindless_resource_type
                .binding_number()
                .expect("Sampler bindless resource type must have a binding number");

            binding_resource_arrays.push((
                &**binding_number,
                BindingResourceArray::Samplers(sampler_bindings),
            ));
        }
    }

    /// Accumulates texture binding arrays into binding resource arrays suitable
    /// for passing to `wgpu`.
    fn create_texture_binding_resource_arrays<'a, 'b>(
        &'a self,
        binding_resource_arrays: &'b mut Vec<(&'a u32, BindingResourceArray<'a>)>,
        fallback_image: &'a FallbackImage,
        bindless_descriptor: &'a BindlessDescriptor,
        required_binding_array_size: Option<u32>,
    ) {
        for (bindless_resource_type, fallback_image) in [
            (BindlessResourceType::Texture1d, &fallback_image.d1),
            (BindlessResourceType::Texture2d, &fallback_image.d2),
            (
                BindlessResourceType::Texture2dArray,
                &fallback_image.d2_array,
            ),
            (BindlessResourceType::Texture3d, &fallback_image.d3),
            (BindlessResourceType::TextureCube, &fallback_image.cube),
            (
                BindlessResourceType::TextureCubeArray,
                &fallback_image.cube_array,
            ),
        ] {
            // Skip texture types that this material doesn't use.
            if !bindless_descriptor
                .resources
                .contains(&bindless_resource_type)
            {
                continue;
            }

            let mut texture_bindings = vec![];

            let binding_number = bindless_resource_type
                .binding_number()
                .expect("Texture bindless resource type must have a binding number");

            match self.textures.get(&bindless_resource_type) {
                Some(texture_bindless_binding_array) => {
                    for maybe_bindless_binding in texture_bindless_binding_array.bindings.iter() {
                        match *maybe_bindless_binding {
                            Some(ref bindless_binding) => {
                                texture_bindings.push(&*bindless_binding.resource);
                            }
                            None => texture_bindings.push(&*fallback_image.texture_view),
                        }
                    }
                }

                None => {
                    // Fill with a single fallback image.
                    texture_bindings.push(&*fallback_image.texture_view);
                }
            }

            if let Some(required_binding_array_size) = required_binding_array_size {
                texture_bindings.extend(iter::repeat_n(
                    &*fallback_image.texture_view,
                    required_binding_array_size as usize - texture_bindings.len(),
                ));
            }

            binding_resource_arrays.push((
                binding_number,
                BindingResourceArray::TextureViews(texture_bindings),
            ));
        }
    }

    /// Accumulates buffer binding arrays into binding resource arrays suitable
    /// for `wgpu`.
    fn create_buffer_binding_resource_arrays<'a, 'b>(
        &'a self,
        binding_resource_arrays: &'b mut Vec<(&'a u32, BindingResourceArray<'a>)>,
        fallback_buffers: &'a HashMap<BindlessIndex, Buffer>,
        bindless_descriptor: &'a BindlessDescriptor,
        required_binding_array_size: Option<u32>,
    ) {
        for bindless_buffer_descriptor in bindless_descriptor.buffers.iter() {
            let Some(buffer_bindless_binding_array) =
                self.buffers.get(&bindless_buffer_descriptor.bindless_index)
            else {
                // This is OK, because index buffers are present in
                // `BindlessDescriptor::buffers` but not in
                // `BindlessDescriptor::resources`.
                continue;
            };

            let fallback_buffer = fallback_buffers
                .get(&bindless_buffer_descriptor.bindless_index)
                .expect("Fallback buffer should exist");

            let mut buffer_bindings: Vec<_> = buffer_bindless_binding_array
                .bindings
                .iter()
                .map(|maybe_bindless_binding| {
                    let buffer = match *maybe_bindless_binding {
                        None => fallback_buffer,
                        Some(ref bindless_binding) => &bindless_binding.resource,
                    };
                    BufferBinding {
                        buffer,
                        offset: 0,
                        size: None,
                    }
                })
                .collect();

            if let Some(required_binding_array_size) = required_binding_array_size {
                buffer_bindings.extend(iter::repeat_n(
                    BufferBinding {
                        buffer: fallback_buffer,
                        offset: 0,
                        size: None,
                    },
                    required_binding_array_size as usize - buffer_bindings.len(),
                ));
            }

            binding_resource_arrays.push((
                &*buffer_bindless_binding_array.binding_number,
                BindingResourceArray::Buffers(buffer_bindings),
            ));
        }
    }

    /// Returns the [`BindGroup`] corresponding to this slab, if it's been
    /// prepared.
    fn bind_group(&self) -> Option<&BindGroup> {
        self.bind_group.as_ref()
    }

    /// Returns the bindless index table containing the given bindless index.
    fn get_bindless_index_table(
        &self,
        bindless_index: BindlessIndex,
    ) -> Option<&MaterialBindlessIndexTable> {
        // OpenHL patch (render-13 texture leak): stock Bevy's comparator was inverted
        // (`Less` for a table *above* the index), so with two tables (every bindless
        // `ExtendedMaterial`: base 0..N + extension M..K) a base index was never found and
        // `free` skipped the base's textures, samplers and data slot: their refcounts never
        // dropped, the views (and their GPU textures) lived forever and slabs only filled up.
        let table_index = openhl_find_index_table(
            self.bindless_index_tables
                .iter()
                .map(|t| *t.index_range.start..*t.index_range.end),
            *bindless_index,
        )?;
        self.bindless_index_tables.get(table_index)
    }
}

impl<R> MaterialBindlessBindingArray<R>
where
    R: GetBindingResourceId,
{
    /// Creates a new [`MaterialBindlessBindingArray`] with the given binding
    /// number, managing resources of the given type.
    fn new(
        binding_number: BindingNumber,
        resource_type: BindlessResourceType,
    ) -> MaterialBindlessBindingArray<R> {
        MaterialBindlessBindingArray {
            binding_number,
            bindings: vec![],
            resource_type,
            resource_to_slot: HashMap::default(),
            free_slots: vec![],
            len: 0,
        }
    }

    /// Returns the slot corresponding to the given resource, if that resource
    /// is located in this binding array.
    ///
    /// If the resource isn't in this binding array, this method returns `None`.
    fn find(&self, binding_resource_id: BindingResourceId) -> Option<u32> {
        self.resource_to_slot.get(&binding_resource_id).copied()
    }

    /// Inserts a bindless resource into a binding array and returns the index
    /// of the slot it was inserted into.
    fn insert(&mut self, binding_resource_id: BindingResourceId, resource: R) -> u32 {
        match self.resource_to_slot.entry(binding_resource_id) {
            bevy_platform::collections::hash_map::Entry::Occupied(o) => {
                let slot = *o.get();

                self.bindings[slot as usize]
                    .as_mut()
                    .expect("A slot in the resource_to_slot map should have a value")
                    .ref_count += 1;

                slot
            }
            bevy_platform::collections::hash_map::Entry::Vacant(v) => {
                let slot = self.free_slots.pop().unwrap_or(self.len);
                v.insert(slot);

                if self.bindings.len() < slot as usize + 1 {
                    self.bindings.resize_with(slot as usize + 1, || None);
                }
                debug_assert!(self.bindings[slot as usize].is_none());
                self.bindings[slot as usize] = Some(MaterialBindlessBinding::new(resource));

                self.len += 1;
                slot
            }
        }
    }

    /// Removes a reference to an object from the slot.
    ///
    /// If the reference count dropped to 0 and the object was freed, this
    /// method returns true. If the object was still referenced after removing
    /// it, returns false.
    fn remove(&mut self, slot: u32) -> bool {
        let maybe_binding = &mut self.bindings[slot as usize];
        let binding = maybe_binding
            .as_mut()
            .expect("Attempted to free an already-freed binding");

        binding.ref_count -= 1;
        if binding.ref_count != 0 {
            return false;
        }

        let binding_resource_id = binding.resource.binding_resource_id(self.resource_type);
        self.resource_to_slot.remove(&binding_resource_id);

        *maybe_binding = None;
        self.free_slots.push(slot);
        self.len -= 1;
        true
    }
}

impl<R> MaterialBindlessBinding<R>
where
    R: GetBindingResourceId,
{
    /// Creates a new [`MaterialBindlessBinding`] for a freshly-added resource.
    ///
    /// The reference count is initialized to 1.
    fn new(resource: R) -> MaterialBindlessBinding<R> {
        MaterialBindlessBinding {
            resource,
            ref_count: 1,
        }
    }
}

/// Returns true if the material will *actually* use bindless resources or false
/// if it won't.
///
/// This takes the platform support (or lack thereof) for bindless resources
/// into account.
pub fn material_uses_bindless_resources<M>(render_device: &RenderDevice) -> bool
where
    M: Material,
{
    M::bindless_slot_count().is_some_and(|bindless_slot_count| {
        M::bindless_supported(render_device) && bindless_slot_count.resolve() > 1
    })
}

impl MaterialBindlessSlab {
    /// Creates a new [`MaterialBindlessSlab`] for a material with the given
    /// bindless descriptor.
    ///
    /// We use this when no existing slab could hold a material to be allocated.
    fn new(bindless_descriptor: &BindlessDescriptor) -> MaterialBindlessSlab {
        let mut buffers = HashMap::default();
        let mut samplers = HashMap::default();
        let mut textures = HashMap::default();
        let mut data_buffers = HashMap::default();

        for (bindless_index, bindless_resource_type) in
            bindless_descriptor.resources.iter().enumerate()
        {
            let bindless_index = BindlessIndex(bindless_index as u32);
            match *bindless_resource_type {
                BindlessResourceType::None => {}
                BindlessResourceType::Buffer => {
                    let binding_number = bindless_descriptor
                        .buffers
                        .iter()
                        .find(|bindless_buffer_descriptor| {
                            bindless_buffer_descriptor.bindless_index == bindless_index
                        })
                        .expect(
                            "Bindless buffer descriptor matching that bindless index should be \
                             present",
                        )
                        .binding_number;
                    buffers.insert(
                        bindless_index,
                        MaterialBindlessBindingArray::new(binding_number, *bindless_resource_type),
                    );
                }
                BindlessResourceType::DataBuffer => {
                    // Copy the data in.
                    let buffer_descriptor = bindless_descriptor
                        .buffers
                        .iter()
                        .find(|bindless_buffer_descriptor| {
                            bindless_buffer_descriptor.bindless_index == bindless_index
                        })
                        .expect(
                            "Bindless buffer descriptor matching that bindless index should be \
                             present",
                        );
                    data_buffers.insert(
                        bindless_index,
                        MaterialDataBuffer::new(
                            buffer_descriptor.binding_number,
                            buffer_descriptor
                                .size
                                .expect("Data buffers should have a size")
                                as u32,
                        ),
                    );
                }
                BindlessResourceType::SamplerFiltering
                | BindlessResourceType::SamplerNonFiltering
                | BindlessResourceType::SamplerComparison => {
                    samplers.insert(
                        *bindless_resource_type,
                        MaterialBindlessBindingArray::new(
                            *bindless_resource_type.binding_number().unwrap(),
                            *bindless_resource_type,
                        ),
                    );
                }
                BindlessResourceType::Texture1d
                | BindlessResourceType::Texture2d
                | BindlessResourceType::Texture2dArray
                | BindlessResourceType::Texture3d
                | BindlessResourceType::TextureCube
                | BindlessResourceType::TextureCubeArray => {
                    textures.insert(
                        *bindless_resource_type,
                        MaterialBindlessBindingArray::new(
                            *bindless_resource_type.binding_number().unwrap(),
                            *bindless_resource_type,
                        ),
                    );
                }
            }
        }

        let bindless_index_tables = bindless_descriptor
            .index_tables
            .iter()
            .map(MaterialBindlessIndexTable::new)
            .collect();

        MaterialBindlessSlab {
            bind_group: None,
            bindless_index_tables,
            samplers,
            textures,
            buffers,
            data_buffers,
            free_slots: vec![],
            live_allocation_count: 0,
            allocated_resource_count: 0,
            openhl_signatures: HashMap::default(),
            openhl_data_hash: HashMap::default(),
            openhl_bg_gen: 0,
            openhl_bg_buffers: vec![],
            openhl_class: 0,
        }
    }
}

pub fn init_fallback_bindless_resources(mut commands: Commands, render_device: Res<RenderDevice>) {
    commands.insert_resource(FallbackBindlessResources {
        filtering_sampler: render_device.create_sampler(&SamplerDescriptor {
            label: Some("fallback filtering sampler"),
            ..default()
        }),
        non_filtering_sampler: render_device.create_sampler(&SamplerDescriptor {
            label: Some("fallback non-filtering sampler"),
            mag_filter: FilterMode::Nearest,
            min_filter: FilterMode::Nearest,
            mipmap_filter: MipmapFilterMode::Nearest,
            ..default()
        }),
        comparison_sampler: render_device.create_sampler(&SamplerDescriptor {
            label: Some("fallback comparison sampler"),
            compare: Some(CompareFunction::Always),
            ..default()
        }),
    });
}

impl MaterialBindGroupNonBindlessAllocator {
    /// Creates a new [`MaterialBindGroupNonBindlessAllocator`] managing the
    /// bind groups for a single non-bindless material.
    fn new(label: &'static str) -> MaterialBindGroupNonBindlessAllocator {
        MaterialBindGroupNonBindlessAllocator {
            label,
            bind_groups: vec![],
            to_prepare: HashSet::default(),
            free_indices: vec![],
        }
    }

    /// Inserts a bind group, either unprepared or prepared, into this allocator
    /// and returns a [`MaterialBindingId`].
    ///
    /// The returned [`MaterialBindingId`] can later be used to fetch the bind
    /// group.
    fn allocate(&mut self, bind_group: MaterialNonBindlessAllocatedBindGroup) -> MaterialBindingId {
        let group_id = self
            .free_indices
            .pop()
            .unwrap_or(MaterialBindGroupIndex(self.bind_groups.len() as u32));
        if self.bind_groups.len() < *group_id as usize + 1 {
            self.bind_groups
                .resize_with(*group_id as usize + 1, || None);
        }

        if matches!(
            bind_group,
            MaterialNonBindlessAllocatedBindGroup::Unprepared { .. }
        ) {
            self.to_prepare.insert(group_id);
        }

        self.bind_groups[*group_id as usize] = Some(bind_group);

        MaterialBindingId {
            group: group_id,
            slot: default(),
        }
    }

    /// Inserts an unprepared bind group into this allocator and returns a
    /// [`MaterialBindingId`].
    fn allocate_unprepared(
        &mut self,
        unprepared_bind_group: UnpreparedBindGroup,
        bind_group_layout: BindGroupLayoutDescriptor,
    ) -> MaterialBindingId {
        self.allocate(MaterialNonBindlessAllocatedBindGroup::Unprepared {
            bind_group: unprepared_bind_group,
            layout: bind_group_layout,
        })
    }

    /// Inserts an prepared bind group into this allocator and returns a
    /// [`MaterialBindingId`].
    fn allocate_prepared(&mut self, prepared_bind_group: PreparedBindGroup) -> MaterialBindingId {
        self.allocate(MaterialNonBindlessAllocatedBindGroup::Prepared {
            bind_group: prepared_bind_group,
            uniform_buffers: vec![],
        })
    }

    /// Deallocates the bind group with the given binding ID.
    fn free(&mut self, binding_id: MaterialBindingId) {
        debug_assert_eq!(binding_id.slot, MaterialBindGroupSlot(0));
        debug_assert!(self.bind_groups[*binding_id.group as usize].is_some());
        self.bind_groups[*binding_id.group as usize] = None;
        self.to_prepare.remove(&binding_id.group);
        self.free_indices.push(binding_id.group);
    }

    /// Returns a wrapper around the bind group with the given index.
    fn get(&self, group: MaterialBindGroupIndex) -> Option<MaterialNonBindlessSlab<'_>> {
        self.bind_groups[group.0 as usize]
            .as_ref()
            .map(|bind_group| match bind_group {
                MaterialNonBindlessAllocatedBindGroup::Prepared { bind_group, .. } => {
                    MaterialNonBindlessSlab::Prepared(bind_group)
                }
                MaterialNonBindlessAllocatedBindGroup::Unprepared { .. } => {
                    MaterialNonBindlessSlab::Unprepared
                }
            })
    }

    /// Prepares any as-yet unprepared bind groups that this allocator is
    /// managing.
    ///
    /// Unprepared bind groups can be added to this allocator with
    /// [`Self::allocate_unprepared`]. Such bind groups will defer being
    /// prepared until the next time this method is called.
    fn prepare_bind_groups(
        &mut self,
        render_device: &RenderDevice,
        pipeline_cache: &PipelineCache,
    ) {
        for bind_group_index in mem::take(&mut self.to_prepare) {
            let Some(MaterialNonBindlessAllocatedBindGroup::Unprepared {
                bind_group: unprepared_bind_group,
                layout: bind_group_layout,
            }) = mem::take(&mut self.bind_groups[*bind_group_index as usize])
            else {
                panic!("Allocation didn't exist or was already prepared");
            };

            // Pack any `Data` into uniform buffers.
            let mut uniform_buffers = vec![];
            for (index, binding) in unprepared_bind_group.bindings.iter() {
                let OwnedBindingResource::Data(ref owned_data) = *binding else {
                    continue;
                };
                let label = format!("material uniform data {}", *index);
                let uniform_buffer = render_device.create_buffer_with_data(&BufferInitDescriptor {
                    label: Some(&label),
                    contents: &owned_data.0,
                    usage: BufferUsages::COPY_DST | BufferUsages::UNIFORM,
                });
                uniform_buffers.push(uniform_buffer);
            }

            // Create bind group entries.
            let mut bind_group_entries = vec![];
            let mut uniform_buffers_iter = uniform_buffers.iter();
            for (index, binding) in unprepared_bind_group.bindings.iter() {
                match *binding {
                    OwnedBindingResource::Data(_) => {
                        bind_group_entries.push(BindGroupEntry {
                            binding: *index,
                            resource: uniform_buffers_iter
                                .next()
                                .expect("We should have created uniform buffers for each `Data`")
                                .as_entire_binding(),
                        });
                    }
                    _ => bind_group_entries.push(BindGroupEntry {
                        binding: *index,
                        resource: binding.get_binding(),
                    }),
                }
            }

            // Create the bind group.
            let bind_group = render_device.create_bind_group(
                self.label,
                &pipeline_cache.get_bind_group_layout(&bind_group_layout),
                &bind_group_entries,
            );

            self.bind_groups[*bind_group_index as usize] =
                Some(MaterialNonBindlessAllocatedBindGroup::Prepared {
                    bind_group: PreparedBindGroup {
                        bindings: unprepared_bind_group.bindings,
                        bind_group,
                    },
                    uniform_buffers,
                });
        }
    }
}

impl<'a> MaterialSlab<'a> {
    /// Returns the [`BindGroup`] corresponding to this slab, if it's been
    /// prepared.
    ///
    /// You can prepare bind groups by calling
    /// [`MaterialBindGroupAllocator::prepare_bind_groups`]. If the bind group
    /// isn't ready, this method returns `None`.
    pub fn bind_group(&self) -> Option<&'a BindGroup> {
        match self.0 {
            MaterialSlabImpl::Bindless(material_bindless_slab) => {
                material_bindless_slab.bind_group()
            }
            MaterialSlabImpl::NonBindless(MaterialNonBindlessSlab::Prepared(
                prepared_bind_group,
            )) => Some(&prepared_bind_group.bind_group),
            MaterialSlabImpl::NonBindless(MaterialNonBindlessSlab::Unprepared) => None,
        }
    }
}

impl MaterialDataBuffer {
    /// Creates a new [`MaterialDataBuffer`] managing a buffer of elements of
    /// size `aligned_element_size` that will be bound to the given binding
    /// number.
    fn new(binding_number: BindingNumber, aligned_element_size: u32) -> MaterialDataBuffer {
        MaterialDataBuffer {
            binding_number,
            buffer: RetainedRawBufferVec::new(BufferUsages::STORAGE),
            aligned_element_size,
            free_slots: vec![],
            len: 0,
        }
    }

    /// Allocates a slot for a new piece of data, copies the data into that
    /// slot, and returns the slot ID.
    ///
    /// The size of the piece of data supplied to this method must equal the
    /// [`Self::aligned_element_size`] provided to [`MaterialDataBuffer::new`].
    fn insert(&mut self, data: &[u8]) -> u32 {
        // Make sure the data is of the right length.
        debug_assert_eq!(data.len(), self.aligned_element_size as usize);

        // Grab a slot.
        let slot = self.free_slots.pop().unwrap_or(self.len);

        // Calculate the range we're going to copy to.
        let start = slot as usize * self.aligned_element_size as usize;
        let end = (slot as usize + 1) * self.aligned_element_size as usize;

        // Resize the buffer if necessary.
        if self.buffer.len() < end {
            self.buffer.reserve_internal(end);
        }
        while self.buffer.values().len() < end {
            self.buffer.push(0);
        }

        // Copy in the data.
        self.buffer.values_mut()[start..end].copy_from_slice(data);

        // Mark the buffer dirty, and finish up.
        self.len += 1;
        self.buffer.dirty = BufferDirtyState::NeedsReserve;
        slot
    }

    /// Marks the given slot as free.
    fn remove(&mut self, slot: u32) {
        self.free_slots.push(slot);
        self.len -= 1;
    }
}
