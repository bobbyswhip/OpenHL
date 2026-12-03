//! UE4.27 zen packages (IoStore `ExportBundleData` chunks): summary, name map,
//! import/export maps, export bundles, graph data (imported packages), and
//! object resolution across packages.
//!
//! Layout (`EIoStoreTocVersion` 3 era, pre-UE5 `FPackageSummary`):
//! ```text
//! FPackageSummary (64 B) | name map (inline headers) | import map (u64 FPackageObjectIndex)
//! | export map (72 B entries) | export bundles (headers + entries) | graph data
//! | export data, in bundle order | "end of file" bulk payloads
//! ```
//! Format reference: CUE4Parse `IoPackage`, `FExportMapEntry`, `FPackageObjectIndex`
//! (Apache-2.0), reimplemented; see THIRD_PARTY.md.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail, ensure};

use crate::iostore::chunk_type;
use crate::props::{self, Properties};
use crate::provider::{Provider, chunk_key};
use crate::reader::Reader;

/// `EObjectFlags` we care about.
pub mod flags {
    pub const RF_PUBLIC: u32 = 0x1;
    pub const RF_CLASS_DEFAULT_OBJECT: u32 = 0x10;
    pub const RF_ARCHETYPE_OBJECT: u32 = 0x20;
}

/// `FPackageObjectIndex` raw value that means "none".
pub const INVALID_INDEX: u64 = u64::MAX;

const SUMMARY_SIZE: usize = 64;
const EXPORT_ENTRY_SIZE: usize = 72;

/// One `FExportMapEntry` plus where its serialized bytes live in the chunk.
#[derive(Debug, Clone)]
pub struct Export {
    pub name: String,
    pub cooked_serial_offset: u64,
    pub serial_size: u64,
    pub outer: u64,
    pub class: u64,
    pub super_: u64,
    pub template: u64,
    pub global_import: u64,
    pub flags: u32,
    pub filter: u8,
    /// Offset of the export's bytes in the package chunk (`u64::MAX` = never serialized).
    pub data_offset: u64,
}

impl Export {
    pub fn is_template(&self) -> bool {
        self.name.starts_with("Default__") || self.flags & (flags::RF_CLASS_DEFAULT_OBJECT | flags::RF_ARCHETYPE_OBJECT) != 0
    }
    pub fn is_cdo(&self) -> bool {
        self.flags & flags::RF_CLASS_DEFAULT_OBJECT != 0
    }
}

/// Everything before the export data of a zen package.
#[derive(Debug)]
pub struct PackageHeader {
    pub id: u64,
    /// Game path from the container's directory index (`/Game/...`).
    pub path: String,
    /// Package name from the summary (normally equals `path`).
    pub name: String,
    pub package_flags: u32,
    pub cooked_header_size: u32,
    pub names: Vec<String>,
    pub imports: Vec<u64>,
    pub exports: Vec<Export>,
    pub imported_packages: Vec<u64>,
    /// End of the export data = start of "end of file" bulk payloads in the chunk.
    pub bulk_data_start: u64,
    /// Total chunk length.
    pub chunk_len: u64,
}

/// Bytes the provider's parsed-header cache may hold (an estimate, [`PackageHeader::approx_bytes`]):
/// `OPENHL_HEADER_CACHE_MIB`, default 256 MiB.
pub fn header_cache_budget() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_HEADER_CACHE_MIB").ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|v| *v > 0).unwrap_or(256) << 20)
}

impl PackageHeader {
    /// Heap bytes this header holds, roughly (strings with their allocation overhead).
    pub fn approx_bytes(&self) -> usize {
        let s = |x: &String| x.capacity() + 40;
        std::mem::size_of::<Self>()
            + s(&self.path)
            + s(&self.name)
            + self.names.iter().map(s).sum::<usize>()
            + self.exports.iter().map(|e| std::mem::size_of::<Export>() + s(&e.name)).sum::<usize>()
            + (self.imports.len() + self.imported_packages.len()) * 8
    }

    /// First export named like the package (the asset), else the first public one, else 0.
    pub fn main_export(&self) -> Option<usize> {
        let short = self.path.rsplit('/').next().unwrap_or(&self.path);
        self.exports
            .iter()
            .position(|e| e.name.eq_ignore_ascii_case(short) && e.outer == INVALID_INDEX)
            .or_else(|| self.exports.iter().position(|e| e.flags & flags::RF_PUBLIC != 0 && !e.is_template()))
            .or(if self.exports.is_empty() { None } else { Some(0) })
    }
}

/// A resolved object reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ObjRef {
    Null,
    /// Export `index` of package `pkg`.
    Export { pkg: u64, index: u32 },
    /// Script (native) object: `FPackageObjectIndex` of the global script object table.
    Script(u64),
    /// A package import that could not be found (package missing from the install).
    Unresolved(u64),
}

#[derive(Default)]
pub struct ZenCache {
    /// Parsed headers, and an estimate of the bytes they hold (see [`header_cache_budget`]).
    headers: Mutex<(HashMap<u64, Arc<PackageHeader>>, usize)>,
    /// Global import index (`FPackageObjectIndex`, package-import type) → (package, export).
    global_imports: Mutex<HashMap<u64, (u64, u32)>>,
    /// Packages whose exports are registered in `global_imports`.
    registered: Mutex<std::collections::HashSet<u64>>,
}

/// Name batch with inline 2-byte headers (UE4.26/4.27 package name maps and the global name chunk).
pub fn load_name_batch(buf: &[u8], pos: usize, count: usize) -> Result<Vec<String>> {
    let mut r = Reader::at(buf, pos);
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let h = r.arr::<2>()?;
        let utf16 = h[0] & 0x80 != 0;
        let len = (((h[0] & 0x7F) as usize) << 8) | h[1] as usize;
        if utf16 {
            if r.pos % 2 == 1 {
                r.pos += 1;
            }
            let raw = r.take(len * 2)?;
            let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            out.push(String::from_utf16_lossy(&units));
        } else {
            out.push(String::from_utf8_lossy(r.take(len)?).into_owned());
        }
    }
    Ok(out)
}

/// `FMappedName` → string (package names; global names when flagged).
fn mapped_name(provider: &Provider, names: &[String], index_and_type: u32, number: u32) -> String {
    let idx = (index_and_type & 0x3FFF_FFFF) as usize;
    let global = (index_and_type >> 30) != 0;
    let base = if global { provider.global.names.get(idx) } else { names.get(idx) };
    let base = base.map_or("<bad name>", String::as_str);
    if number == 0 { base.to_owned() } else { format!("{base}_{}", number - 1) }
}

/// Parses a package header from the first bytes of its chunk (`buf` must hold at least the header).
fn parse_header(provider: &Provider, id: u64, buf: &[u8], chunk_len: u64) -> Result<PackageHeader> {
    let mut r = Reader::new(buf);
    let name_idx = r.u32()?;
    let name_num = r.u32()?;
    r.skip(8)?; // SourceName
    let package_flags = r.u32()?;
    let cooked_header_size = r.u32()?;
    let mut off = || -> Result<usize> { Ok(usize::try_from(r.i32()?)?) };
    let name_map_names_offset = off()?;
    let _name_map_names_size = off()?;
    let _name_map_hashes_offset = off()?;
    let name_map_hashes_size = off()?;
    let import_map_offset = off()?;
    let export_map_offset = off()?;
    let export_bundles_offset = off()?;
    let graph_data_offset = off()?;
    let graph_data_size = off()?;
    ensure!(
        import_map_offset <= export_map_offset
            && export_map_offset <= export_bundles_offset
            && export_bundles_offset <= graph_data_offset
            && graph_data_offset.checked_add(graph_data_size).is_some_and(|e| e <= buf.len()),
        "inconsistent package summary"
    );
    let name_count = (name_map_hashes_size / 8).saturating_sub(1);
    let names = load_name_batch(buf, name_map_names_offset, name_count)?;
    let name = mapped_name(provider, &names, name_idx, name_num);

    let import_count = (export_map_offset - import_map_offset) / 8;
    let mut r = Reader::at(buf, import_map_offset);
    let imports = (0..import_count).map(|_| r.u64()).collect::<Result<Vec<_>>>()?;

    let export_count = (export_bundles_offset - export_map_offset) / EXPORT_ENTRY_SIZE;
    let mut exports = Vec::with_capacity(export_count);
    for i in 0..export_count {
        let mut r = Reader::at(buf, export_map_offset + i * EXPORT_ENTRY_SIZE);
        let cooked_serial_offset = r.u64()?;
        let serial_size = r.u64()?;
        let n_idx = r.u32()?;
        let n_num = r.u32()?;
        let outer = r.u64()?;
        let class = r.u64()?;
        let super_ = r.u64()?;
        let template = r.u64()?;
        let global_import = r.u64()?;
        let flags = r.u32()?;
        let filter = r.u8()?;
        exports.push(Export {
            name: mapped_name(provider, &names, n_idx, n_num),
            cooked_serial_offset,
            serial_size,
            outer,
            class,
            super_,
            template,
            global_import,
            flags,
            filter,
            data_offset: u64::MAX,
        });
    }

    // Export bundles: headers until their entry counts account for the remaining space.
    let mut r = Reader::at(buf, export_bundles_offset);
    let mut remaining = (graph_data_offset - export_bundles_offset) / 8;
    let mut found = 0usize;
    let mut bundles = vec![];
    while found < remaining {
        remaining -= 1;
        let first = r.u32()? as usize;
        let count = r.u32()? as usize;
        found += count;
        bundles.push((first, count));
    }
    ensure!(found == remaining, "export bundle count mismatch ({found} != {remaining})");
    let entries = (0..found).map(|_| Ok((r.u32()? as usize, r.u32()?))).collect::<Result<Vec<_>>>()?;
    let mut offset = (graph_data_offset + graph_data_size) as u64;
    for (first, count) in bundles {
        for &(local, command) in entries.get(first..first + count).context("bad export bundle range")? {
            if command != 1 {
                continue; // ExportCommandType_Create
            }
            let e = exports.get_mut(local).context("bundle entry names a missing export")?;
            e.data_offset = offset;
            offset += e.serial_size;
        }
    }

    // Graph data: imported packages (id + arcs).
    let mut r = Reader::at(buf, graph_data_offset);
    let n = r.count(12)?;
    let mut imported_packages = Vec::with_capacity(n);
    for _ in 0..n {
        imported_packages.push(r.u64()?);
        let arcs = r.count(8)?;
        r.skip(arcs * 8)?;
    }
    // The summary's package name carries the cook-time casing (what hlconv/CUE4Parse print);
    // the directory index can differ in folder case.
    let path = if name.starts_with('/') { name.clone() } else { provider.package_path(id).map(str::to_owned).unwrap_or_else(|| name.clone()) };
    Ok(PackageHeader {
        id,
        path,
        name,
        package_flags,
        cooked_header_size,
        names,
        imports,
        exports,
        imported_packages,
        bulk_data_start: offset,
        chunk_len,
    })
}

impl Provider {
    fn package_key(id: u64) -> crate::provider::ChunkKey {
        chunk_key(id, 0, chunk_type::EXPORT_BUNDLE_DATA)
    }

    /// Parsed header of a package (cached).
    pub fn header(&self, id: u64) -> Result<Arc<PackageHeader>> {
        if let Some(h) = self.zen.headers.lock().unwrap().0.get(&id) {
            return Ok(h.clone());
        }
        let h = Arc::new(self.header_uncached(id)?);
        let mut c = self.zen.headers.lock().unwrap();
        // Bounded: a first run's conversion touches tens of thousands of packages, and keeping
        // every header held 2.6 GB of the cold load's 8 GB heap. Past the budget the cache starts
        // over (any header is parsed again on demand; holders keep their `Arc`s).
        let size = h.approx_bytes();
        if c.1 + size > header_cache_budget() {
            c.0.clear();
            c.1 = 0;
        }
        if c.0.insert(id, h.clone()).is_none() {
            c.1 += size;
        }
        Ok(h)
    }

    /// Parsed header of a package, not cached (for one-off sweeps over thousands of
    /// packages, e.g. the M4b encounter-volume scan, that must not grow the cache).
    pub fn header_uncached(&self, id: u64) -> Result<PackageHeader> {
        let key = Self::package_key(id);
        let chunk_len = self.chunk_len(&key).with_context(|| format!("package {id:016x} ({:?})", self.package_path(id)))?;
        let summary = self.read_chunk_range(&key, 0, SUMMARY_SIZE as u64)?;
        // GraphDataOffset / GraphDataSize (see parse_header for the field order).
        let mut r = Reader::at(&summary, 52);
        let graph_off = r.i32()? as u64;
        let graph_size = r.i32()? as u64;
        let buf = self.read_chunk_range(&key, 0, graph_off + graph_size)?;
        parse_header(self, id, &buf, chunk_len).with_context(|| format!("parsing header of {}", self.package_path(id).unwrap_or("?")))
    }

    /// Header of a package by game path.
    pub fn header_by_path(&self, path: &str) -> Result<Arc<PackageHeader>> {
        let id = self.package_id(path).with_context(|| format!("package not found: {path}"))?;
        self.header(id)
    }

    /// Drops cached headers (memory bound for long runs).
    pub fn clear_header_cache(&self) {
        *self.zen.headers.lock().unwrap() = Default::default();
    }

    /// Serialized bytes of one export.
    pub fn export_bytes(&self, h: &PackageHeader, index: usize) -> Result<Vec<u8>> {
        let e = h.exports.get(index).context("export index out of range")?;
        ensure!(e.data_offset != u64::MAX, "export {} is not serialized", e.name);
        self.read_chunk_range(&Self::package_key(h.id), e.data_offset, e.serial_size)
    }

    /// Bytes `[offset, offset+len)` of the package chunk itself ("end of file" bulk payloads).
    pub fn package_range(&self, h: &PackageHeader, offset: u64, len: u64) -> Result<Vec<u8>> {
        self.read_chunk_range(&Self::package_key(h.id), offset, len)
    }

    // ------------------------------------------------------------------ resolution

    fn register_exports(&self, h: &PackageHeader) {
        if !self.zen.registered.lock().unwrap().insert(h.id) {
            return;
        }
        let mut g = self.zen.global_imports.lock().unwrap();
        for (i, e) in h.exports.iter().enumerate() {
            if e.global_import != INVALID_INDEX {
                g.entry(e.global_import).or_insert((h.id, i as u32));
            }
        }
    }

    /// Resolves an `FPackageObjectIndex` seen in package `h`.
    pub fn resolve(&self, h: &PackageHeader, index: u64) -> ObjRef {
        if index == INVALID_INDEX {
            return ObjRef::Null;
        }
        match index >> 62 {
            0 => ObjRef::Export { pkg: h.id, index: index as u32 },
            1 => ObjRef::Script(index),
            2 => {
                if let Some(&(pkg, i)) = self.zen.global_imports.lock().unwrap().get(&index) {
                    return ObjRef::Export { pkg, index: i };
                }
                for &p in &h.imported_packages {
                    if self.zen.registered.lock().unwrap().contains(&p) {
                        continue;
                    }
                    let Ok(ih) = self.header(p) else { continue };
                    self.register_exports(&ih);
                    if let Some(&(pkg, i)) = self.zen.global_imports.lock().unwrap().get(&index) {
                        return ObjRef::Export { pkg, index: i };
                    }
                }
                ObjRef::Unresolved(index)
            }
            _ => ObjRef::Null,
        }
    }

    /// Resolves a serialized `FPackageIndex` (in export data of `h`).
    pub fn resolve_package_index(&self, h: &PackageHeader, i: i32) -> ObjRef {
        match i.cmp(&0) {
            std::cmp::Ordering::Equal => ObjRef::Null,
            std::cmp::Ordering::Greater => ObjRef::Export { pkg: h.id, index: (i - 1) as u32 },
            std::cmp::Ordering::Less => match h.imports.get((-(i as i64) - 1) as usize) {
                Some(&v) => self.resolve(h, v),
                None => ObjRef::Null,
            },
        }
    }

    /// Short object name.
    pub fn obj_name(&self, r: ObjRef) -> Option<String> {
        match r {
            ObjRef::Export { pkg, index } => self.header(pkg).ok()?.exports.get(index as usize).map(|e| e.name.clone()),
            ObjRef::Script(v) => self.global.script_objects.get(&v).map(|s| s.name.clone()),
            _ => None,
        }
    }

    /// Package game path of an export reference (`/Game/...`, the package's own name casing);
    /// script objects give `/Script/<Module>`.
    pub fn obj_package_path(&self, r: ObjRef) -> Option<String> {
        match r {
            ObjRef::Export { pkg, .. } => self.header(pkg).ok().map(|h| h.path.clone()).or_else(|| self.package_path(pkg).map(str::to_owned)),
            ObjRef::Script(mut v) => {
                // Walk to the outermost script object (the /Script/Module package).
                for _ in 0..16 {
                    let s = self.global.script_objects.get(&v)?;
                    if s.outer == INVALID_INDEX {
                        return Some(s.name.clone());
                    }
                    v = s.outer;
                }
                None
            }
            _ => None,
        }
    }

    /// Class name of an export (`StaticMeshComponent`, `BP_Foo_C`, ...).
    pub fn class_name(&self, h: &PackageHeader, index: usize) -> String {
        let e = &h.exports[index];
        self.obj_name(self.resolve(h, e.class)).unwrap_or_else(|| "?".into())
    }

    /// Class chain of an export, most derived first, up to and including the
    /// first native (script) class. Blueprint classes are followed through
    /// their `SuperIndex`.
    pub fn class_chain(&self, h: &PackageHeader, index: usize) -> Vec<String> {
        let mut out = vec![];
        let mut cur = self.resolve(h, h.exports[index].class);
        for _ in 0..32 {
            match cur {
                ObjRef::Script(v) => {
                    if let Some(s) = self.global.script_objects.get(&v) {
                        out.push(s.name.clone());
                    }
                    break;
                }
                ObjRef::Export { pkg, index } => {
                    let Ok(ch) = self.header(pkg) else { break };
                    let Some(e) = ch.exports.get(index as usize) else { break };
                    out.push(e.name.clone());
                    cur = self.resolve(&ch, e.super_);
                }
                _ => break,
            }
        }
        out
    }

    /// Outer of an export (`Null` = the package).
    pub fn outer_of(&self, r: ObjRef) -> ObjRef {
        match r {
            ObjRef::Export { pkg, index } => match self.header(pkg) {
                Ok(h) => h.exports.get(index as usize).map_or(ObjRef::Null, |e| self.resolve(&h, e.outer)),
                Err(_) => ObjRef::Null,
            },
            _ => ObjRef::Null,
        }
    }

    /// Reads the tagged properties of an export. Returns the properties and the
    /// reader position after them (and after the object GUID for non-CDOs), i.e.
    /// where class-specific native data starts.
    pub fn export_properties(&self, h: &PackageHeader, index: usize) -> Result<(Properties, Vec<u8>, usize)> {
        let bytes = self.export_bytes(h, index)?;
        let mut r = Reader::new(&bytes);
        let props = props::read_tagged(&mut r, &h.names).with_context(|| format!("properties of {}", h.exports[index].name))?;
        if !h.exports[index].is_cdo() && r.remaining() >= 4 {
            let has_guid = r.u32()?;
            if has_guid != 0 {
                r.skip(16)?;
            }
        }
        let pos = r.pos;
        Ok((props, bytes, pos))
    }
}

/// A loaded object: its package header, export index and tagged properties
/// (plus the raw bytes so class-specific decoders can continue after them).
#[derive(Clone)]
pub struct Object {
    pub header: Arc<PackageHeader>,
    pub index: usize,
    pub props: Arc<Properties>,
    pub bytes: Arc<Vec<u8>>,
    /// Offset in `bytes` where native (class-specific) data starts.
    pub native_pos: usize,
}

impl Object {
    pub fn load(p: &Provider, header: Arc<PackageHeader>, index: usize) -> Result<Object> {
        if index >= header.exports.len() {
            bail!("export {index} out of range in {}", header.path);
        }
        let (props, bytes, native_pos) = p.export_properties(&header, index)?;
        Ok(Object { header, index, props: Arc::new(props), bytes: Arc::new(bytes), native_pos })
    }

    pub fn load_ref(p: &Provider, r: ObjRef) -> Result<Object> {
        match r {
            ObjRef::Export { pkg, index } => Object::load(p, p.header(pkg)?, index as usize),
            other => bail!("not an export: {other:?}"),
        }
    }

    pub fn export(&self) -> &Export {
        &self.header.exports[self.index]
    }
    pub fn name(&self) -> &str {
        &self.export().name
    }
    pub fn obj_ref(&self) -> ObjRef {
        ObjRef::Export { pkg: self.header.id, index: self.index as u32 }
    }
    pub fn resolve(&self, p: &Provider, package_index: i32) -> ObjRef {
        p.resolve_package_index(&self.header, package_index)
    }
    /// Template (archetype) of this export, if it is an export object.
    pub fn template(&self, p: &Provider) -> ObjRef {
        match p.resolve(&self.header, self.export().template) {
            r @ ObjRef::Export { .. } => r,
            _ => ObjRef::Null,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_batch_ascii_and_utf16() {
        let mut b = vec![0u8, 3];
        b.extend_from_slice(b"abc");
        b.extend_from_slice(&[0x80, 2]); // utf16, len 2, at odd offset 5 → pad to 6
        b.push(0);
        b.extend_from_slice(&[b'h', 0, b'i', 0]);
        let n = load_name_batch(&b, 0, 2).unwrap();
        assert_eq!(n, vec!["abc".to_string(), "hi".to_string()]);
    }

    #[test]
    #[ignore]
    fn real_cube_header() {
        let p = crate::provider::tests::real();
        let h = p.header_by_path("/Engine/BasicShapes/Cube").unwrap();
        println!("{} names={} imports={} exports={} imported_pkgs={}", h.name, h.names.len(), h.imports.len(), h.exports.len(), h.imported_packages.len());
        for (i, e) in h.exports.iter().enumerate() {
            println!("  #{i} {} class={} size={} at {}", e.name, p.class_name(&h, i), e.serial_size, e.data_offset);
        }
        let main = h.main_export().unwrap();
        assert_eq!(p.class_name(&h, main), "StaticMesh");
        let o = Object::load(&p, h.clone(), main).unwrap();
        println!("{:#?}", o.props);
    }

    /// The header size estimate grows with what a header holds (the cache's budget counts it).
    #[test]
    fn header_size_estimate_counts_names_and_exports() {
        let h = |names: usize, exports: usize| PackageHeader {
            id: 1,
            path: "/Game/A".into(),
            name: "/Game/A".into(),
            package_flags: 0,
            cooked_header_size: 0,
            names: (0..names).map(|i| format!("Name_{i:04}")).collect(),
            imports: vec![0; 3],
            exports: (0..exports).map(|i| Export { name: format!("E{i}"), cooked_serial_offset: 0, serial_size: 0, outer: 0, class: 0, super_: 0, template: 0, global_import: 0, flags: 0, filter: 0, data_offset: 0 }).collect(),
            imported_packages: vec![],
            bulk_data_start: 0,
            chunk_len: 0,
        };
        let small = h(10, 1).approx_bytes();
        let big = h(1000, 50).approx_bytes();
        assert!(big > small * 20, "{small} {big}");
        assert!(big > 1000 * (9 + 40), "every name string counted: {big}");
        assert!(header_cache_budget() >= 1 << 20);
    }
}
