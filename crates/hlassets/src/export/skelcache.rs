//! Native skeletal files on disk (phase 3 of docs/design/runtime-assets.md): skeletal meshes,
//! skeletons and animations decoded from the install and written in hlconv's glb + sidecar
//! forms wherever a consumer reads them, rig by rig.
//!
//! **Rigs are all-or-nothing.** A rig is everything bound to one `USkeleton` (meshes and
//! clips). Native and hlconv files must never be mixed on one rig (bone-scale conventions
//! differ, see [`super::skeletal`]), so [`export_rig`] decodes every file of a rig in memory
//! first and writes nothing unless all of them decode; callers then keep hlconv's files for
//! the whole rig as the fallback.
//!
//! Native files carry `hlassets_skel` in their sidecar ([`is_native`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::skeletal::{self as sk, SKEL_FORMAT};
use crate::decode::skeletalmesh::{self, Options};
use crate::decode::{anim, skeleton};
use crate::provider::Provider;
use crate::zen::Object;

/// Whether `json` (a sidecar) was written by the current native exporter.
pub fn is_native(json: &Path) -> bool {
    std::fs::read(json)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .is_some_and(|v| v["hlassets_skel"].as_u64() == Some(SKEL_FORMAT as u64))
}

/// One file of a rig: the package to decode, the glb to write (its sidecar goes next to it as
/// `.json`), and for clips an optional skeleton override (hlconv `--skeleton`).
#[derive(Clone, Debug)]
pub struct RigFile {
    pub package: String,
    pub glb: PathBuf,
    pub skeleton: Option<String>,
}

/// A decoded file ready to write: (glb bytes, sidecar bytes, skeleton object path, class).
pub struct Decoded {
    pub glb: Vec<u8>,
    pub sidecar: Vec<u8>,
    pub skeleton: String,
    pub class: String,
}

/// Decodes one package (skeletal mesh LOD0 with morph targets, skeleton, or animation).
pub fn decode_file(p: &Provider, package: &str, skeleton_override: Option<&str>) -> Result<Decoded> {
    decode_file_opts(p, package, skeleton_override, true, 0)
}

/// [`decode_file`], optionally without a skeletal mesh's morph targets: a crowd of NPC heads
/// can't afford them (HL heads carry up to ~290 facial morphs; Bevy keeps them in a per-mesh
/// texture of vertices × targets — hundreds of MB of VRAM per head — and refuses more than 256).
///
/// `lod`: which of the mesh's LODs with data (0 = the first; past the last = the last) — HL's own
/// crowd LODs for far NPCs (docs/design/npc-schedules.md §5).
pub fn decode_file_opts(p: &Provider, package: &str, skeleton_override: Option<&str>, morphs: bool, lod: usize) -> Result<Decoded> {
    let h = p.header_by_path(package)?;
    let class = h.main_export().map(|i| p.class_name(&h, i)).unwrap_or_default();
    let (glb, side, skel) = match class.as_str() {
        "SkeletalMesh" => {
            let m = skeletalmesh::decode(p, package, Options { lod0_only: lod == 0, morphs })?;
            let lod = m.lods.get(lod).or(m.lods.last()).with_context(|| format!("{package}: no LOD with data ({:?})", m.skipped_lods))?;
            let glb = sk::mesh_glb(&m, lod, morphs);
            let side = sk::mesh_sidecar(&m, &[(lod.index, format!("{}.glb", m.name), lod)], morphs);
            (glb, side, m.skeleton_path.clone().unwrap_or_default())
        }
        "Skeleton" => {
            let s = skeleton::decode(p, package)?;
            (sk::skeleton_glb(&s), sk::skeleton_sidecar(&s), s.object_path())
        }
        "AnimSequence" => {
            let (seq, s, clip) = anim::decode_with_skeleton(p, package, skeleton_override)?;
            (sk::anim_glb(&seq, &s, &clip), sk::anim_sidecar(&seq, &s, &clip), s.object_path())
        }
        other => bail!("{package}: {other} is not a skeletal mesh, skeleton or animation"),
    };
    Ok(Decoded { glb, sidecar: serde_json::to_vec_pretty(&side)?, skeleton: skel, class })
}

/// The skeleton a package binds to (`<package>.<object>`), from its tagged properties only.
pub fn skeleton_of(p: &Provider, package: &str) -> Option<String> {
    let h = p.header_by_path(package).ok()?;
    let i = h.main_export()?;
    if p.class_name(&h, i) == "Skeleton" {
        return Some(format!("{}.{}", h.path, h.exports[i].name));
    }
    let o = Object::load(p, h, i).ok()?;
    let r = o.resolve(p, o.props.object("Skeleton")?);
    Some(format!("{}.{}", p.obj_package_path(r)?, p.obj_name(r)?))
}

/// [`super::world::write_atomic`]: a temp name unique per process + write (a shared `.part` name let
/// the client and a local server, or two threads, truncate each other's temp mid-rename: a torn file).
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    super::world::write_atomic(path, bytes).map(|_| ())
}

/// Writes a decoded file: the glb, then its sidecar (the "native" marker, so written last).
pub fn write_decoded(glb: &Path, d: &Decoded) -> Result<u64> {
    write_atomic(glb, &d.glb)?;
    write_atomic(&glb.with_extension("json"), &d.sidecar)?;
    Ok((d.glb.len() + d.sidecar.len()) as u64)
}

/// Decodes every file of a rig and writes them only if all decoded; files already native are
/// skipped. Returns the bytes written.
pub fn export_rig(p: &Provider, files: &[RigFile]) -> Result<u64> {
    use rayon::prelude::*;
    let todo: Vec<&RigFile> = files.iter().filter(|f| !(f.glb.is_file() && is_native(&f.glb.with_extension("json")))).collect();
    let decoded: Vec<Result<Decoded>> = todo.par_iter().map(|f| decode_file(p, &f.package, f.skeleton.as_deref()).with_context(|| f.package.clone())).collect();
    let mut ok = Vec::with_capacity(decoded.len());
    for d in decoded {
        ok.push(d?);
    }
    let mut bytes = 0;
    for (f, d) in todo.iter().zip(&ok) {
        bytes += write_decoded(&f.glb, d)?;
    }
    Ok(bytes)
}

fn name_index(p: &Provider) -> &'static HashMap<String, Vec<String>> {
    static IX: OnceLock<HashMap<String, Vec<String>>> = OnceLock::new();
    IX.get_or_init(|| {
        let mut m: HashMap<String, Vec<String>> = HashMap::new();
        for (_, path, is_map) in p.packages() {
            if is_map {
                continue;
            }
            let short = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
            m.entry(short).or_default().push(path.to_owned());
        }
        m
    })
}

/// A package by its leaf name (case-insensitive): the first whose path starts with one of
/// `prefer` (in order), else the first found. `None` when no package has that name.
pub fn find_package(p: &Provider, name: &str, prefer: &[&str]) -> Option<String> {
    let c = name_index(p).get(&name.to_ascii_lowercase())?;
    prefer
        .iter()
        .find_map(|pre| c.iter().find(|x| x.to_ascii_lowercase().starts_with(&pre.to_ascii_lowercase())).cloned())
        .or_else(|| c.first().cloned())
}

/// `<package>.<object>` → (package, object); a bare package path names its main export.
fn split_object_path(path: &str) -> (&str, Option<&str>) {
    let slash = path.rfind('/').map_or(0, |i| i + 1);
    match path[slash..].find('.') {
        Some(d) => (&path[..slash + d], Some(&path[slash + d + 1..])),
        None => (path, None),
    }
}

/// Material JSONs (hlconv's M1 format, [`super::material_json`]) for every material slot the
/// sidecar of the native skeletal mesh `glb` lists, written into `dir` (`<material>.json`)
/// unless already there, each after its parameter textures (KTX2 + sidecar, [`write_texture`]).
/// Returns the files written and what failed.
pub fn write_materials(p: &Provider, glb: &Path, dir: &Path) -> Result<(Vec<String>, Vec<String>)> {
    let side: Value = serde_json::from_slice(&std::fs::read(glb.with_extension("json")).with_context(|| format!("sidecar of {}", glb.display()))?)?;
    let (mut written, mut failed) = (vec![], vec![]);
    for m in side["materials"].as_array().into_iter().flatten() {
        let (Some(name), Some(path)) = (m["name"].as_str(), m["material"].as_str()) else { continue };
        let file = format!("{name}.json");
        if written.contains(&file) {
            continue;
        }
        if dir.join(&file).is_file() {
            // An earlier version (or a killed run) can leave the JSON without its textures
            // (the wand's `MI_Wands_Wand01_Var2.json` in the owner's cache had none of its
            // four, so every wand drew white): "already there" means its textures too.
            repair_textures(p, &dir.join(&file), dir, name, &mut written, &mut failed);
            continue;
        }
        write_material(p, name, path, dir, &mut written, &mut failed)?;
    }
    Ok((written, failed))
}

/// One material JSON (`<dir>\<name>.json`, hlconv's M1 format) decoded from `path` (`<package>` or
/// `<package>.<object>`), after its parameter textures; files written go to `written`, decode and
/// texture failures to `failed`. Also for a material no mesh slot names (a broom's house variant).
pub fn write_material(p: &Provider, name: &str, path: &str, dir: &Path, written: &mut Vec<String>, failed: &mut Vec<String>) -> Result<()> {
    let file = format!("{name}.json");
    let decoded = (|| {
        let (pkg, obj) = split_object_path(path);
        let h = p.header_by_path(pkg)?;
        let index = obj.and_then(|o| h.exports.iter().position(|e| e.name.eq_ignore_ascii_case(o))).or_else(|| h.main_export()).context("no exports")?;
        crate::decode::material::decode(p, crate::zen::ObjRef::Export { pkg: h.id, index: index as u32 })
    })();
    match decoded {
        Ok(mat) => {
            let json = super::material_json(&mat);
            // Its parameter textures first (the client maps a parameter only when its texture
            // is on disk, as the world exporter and hlconv's `--deps` write them together),
            // then the master's own coverage mask ([`coverage_textures`]).
            let params = mat.textures.iter().filter_map(|(_, t, _)| t.clone());
            for t in params.chain(coverage_textures(&json)).collect::<Vec<_>>() {
                let t = &t;
                let (pkg, obj) = split_object_path(t);
                let leaf = obj.unwrap_or_else(|| pkg.rsplit('/').next().unwrap_or(pkg));
                if dir.join(format!("{leaf}.ktx2")).is_file() || !pkg.starts_with("/Game/") {
                    continue;
                }
                match write_texture(p, pkg, dir) {
                    Ok(files) => written.extend(files),
                    Err(e) => failed.push(format!("{name}: texture {t}: {e:#}")),
                }
            }
            // The material JSON last: its presence marks the material (and its textures) done.
            write_atomic(&dir.join(&file), &serde_json::to_vec_pretty(&json)?)?;
            written.push(file);
        }
        Err(e) => failed.push(format!("{name} ({path}): {e:#}")),
    }
    Ok(())
}

/// Writes the parameter textures an existing material JSON lists that aren't in `dir` yet.
fn repair_textures(p: &Provider, json: &Path, dir: &Path, name: &str, written: &mut Vec<String>, failed: &mut Vec<String>) {
    let Some(v) = std::fs::read(json).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return };
    let params = v["textures"].as_object().into_iter().flatten().filter_map(|(_, t)| t["texture"].as_str().map(str::to_owned));
    for t in params.chain(coverage_textures(&v)).collect::<Vec<_>>() {
        let t = t.as_str();
        let (pkg, obj) = split_object_path(t);
        let leaf = obj.unwrap_or_else(|| pkg.rsplit('/').next().unwrap_or(pkg));
        if (dir.join(format!("{leaf}.ktx2")).is_file() && dir.join(format!("{leaf}.json")).is_file()) || !pkg.starts_with("/Game/") {
            continue;
        }
        match write_texture(p, pkg, dir) {
            Ok(files) => written.extend(files),
            Err(e) => failed.push(format!("{name}: texture {t}: {e:#}")),
        }
    }
}

/// OpenHL texture-protocol pass (`OPENHL_EXPORT_COVERAGE=0`: none): the coverage masks a
/// translucent / masked material samples from its master, not from a parameter. `MM_Eyelash`
/// reads `T_Eyelash_A` inside its graph and `MI_HUM_N_Heads_Eyelash*` set no texture at all, so
/// writing parameter textures alone left the lash cards without coverage (the client drew them as a
/// uniform 22 % film). For a material JSON (hlconv's M1 format) whose effective blend mode is
/// translucent or masked and that has no `_A` parameter texture: every `/Game/` texture its base
/// material references whose name ends `_A` (the client's `hlmaterial` alpha rule picks the first).
pub fn coverage_textures(m: &Value) -> Vec<String> {
    if std::env::var("OPENHL_EXPORT_COVERAGE").is_ok_and(|v| v.trim() == "0") {
        return vec![];
    }
    let is_a = |t: &str| t.rsplit(['/', '.']).next().is_some_and(|l| l.to_ascii_uppercase().ends_with("_A"));
    let chain = m["chain"].as_array().map(Vec::as_slice).unwrap_or_default();
    // Instance overrides first (child first), then the base material's own mode.
    let blend = chain
        .iter()
        .find_map(|c| c["overrides"]["BlendMode"].as_str())
        .or_else(|| chain.iter().find_map(|c| c["BlendMode"].as_str()))
        .unwrap_or("BLEND_Opaque");
    if !matches!(blend, "BLEND_Translucent" | "BLEND_Masked") {
        return vec![];
    }
    if m["textures"].as_object().into_iter().flatten().filter_map(|(_, t)| t["texture"].as_str()).any(is_a) {
        return vec![];
    }
    chain
        .iter()
        .flat_map(|c| c["referenced_textures"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .filter(|t| t.starts_with("/Game/") && is_a(t))
        .map(str::to_owned)
        .collect()
}

/// A texture package decoded and written into `dir` the way hlconv / the world exporter write
/// textures: `<name>.ktx2` (+ `__orm` / `__ao` / `__alpha` variants) and the `<name>.json`
/// sidecar, the sidecar last (it marks the texture complete). Returns the files written.
pub fn write_texture(p: &Provider, package: &str, dir: &Path) -> Result<Vec<String>> {
    let t = crate::decode::texture::decode(p, package)?;
    // Loaded whole (characters, props): every level kept, zstd from cache v14.
    let out = super::texture::export_with(&t, &super::texture::cache_opts(false))?;
    let mut files = vec![];
    for (f, b) in &out.files {
        write_atomic(&dir.join(f), b)?;
        files.push(f.clone());
    }
    let side = format!("{}.json", t.name);
    write_atomic(&dir.join(&side), &serde_json::to_vec_pretty(&out.sidecar)?)?;
    files.push(side);
    Ok(files)
}

/// The package for a converted file: its hlconv sidecar's `path` when there is one (hlconv's
/// file names are free-form), else by package name (the file stem, then without hlconv's
/// `anim_` / `mesh_` / `skeleton_` scratch prefixes). Ambiguous names prefer `prefer` (a path
/// prefix, e.g. the skeleton's folder), then `/Game/Animation`, then `/Game/RiggedObjects`.
pub fn package_for(p: &Provider, glb: &Path, prefer: Option<&str>) -> Option<String> {
    if let Some(v) = std::fs::read(glb.with_extension("json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        && let Some(path) = v["path"].as_str()
        && p.package_id(path).is_some()
    {
        return Some(path.to_owned());
    }
    let stem = glb.file_stem()?.to_string_lossy().into_owned();
    let mut names = vec![stem.clone()];
    for pre in ["anim_", "mesh_", "skeleton_"] {
        if let Some(s) = stem.strip_prefix(pre) {
            names.push(s.to_owned());
        }
    }
    let ix = name_index(p);
    for n in names {
        let Some(c) = ix.get(&n.to_ascii_lowercase()) else { continue };
        let pick = |pre: &str| c.iter().find(|x| x.to_ascii_lowercase().starts_with(&pre.to_ascii_lowercase())).cloned();
        return prefer.and_then(pick).or_else(|| pick("/Game/Animation/")).or_else(|| pick("/Game/RiggedObjects/")).or_else(|| c.first().cloned());
    }
    None
}

#[cfg(test)]
mod coverage_tests {
    use super::coverage_textures;
    use serde_json::json;

    /// `MI_HUM_N_Heads_EyelashAvatar` (no texture parameter, translucent `MM_Eyelash`): the master's
    /// `T_Eyelash_A` is exported; an opaque master's `_A` references (`MM_Skin`'s diseased mask) and a
    /// material with its own `_A` parameter (eye occlusion) export nothing extra.
    #[test]
    fn coverage_from_translucent_master_only() {
        let lash = json!({
            "chain": [
                {"name": "MI_HUM_N_Heads_EyelashAvatar", "overrides": {}},
                {"name": "MM_Eyelash", "BlendMode": "BLEND_Translucent", "referenced_textures": [
                    "/Engine/EngineMaterials/DefaultNormal",
                    "/Game/Environment/Hogwarts/Textures/T_Canvas_N",
                    "/Game/RiggedObjects/MasterMaterials/BaseTexture/EyeLash/T_Eyelash_A"
                ]}
            ],
            "textures": {}
        });
        assert_eq!(coverage_textures(&lash), vec!["/Game/RiggedObjects/MasterMaterials/BaseTexture/EyeLash/T_Eyelash_A".to_owned()]);
        let skin = json!({
            "chain": [{"name": "MI_Young_F_Head"}, {"name": "MM_Skin", "referenced_textures": ["/Game/RiggedObjects/MasterMaterials/BaseTexture/Diseased/T_HUM_Head_DiseasedGrow_A"]}],
            "textures": {}
        });
        assert!(coverage_textures(&skin).is_empty());
        let occ = json!({
            "chain": [{"name": "MI_HUM_N_Heads_EyeOcclusion"}, {"name": "MM_Eye_Occlusion", "BlendMode": "BLEND_Translucent", "referenced_textures": ["/Game/X/T_Other_A"]}],
            "textures": {"AO Texture": {"texture": "/Game/RiggedObjects/MasterMaterials/MasterTextures_DoNotModify/EyeAO/T_HUM_Head_EyeShadow_A"}}
        });
        assert!(coverage_textures(&occ).is_empty());
        // An instance that overrides an opaque master to translucent counts as translucent.
        let ov = json!({
            "chain": [{"name": "MI", "overrides": {"BlendMode": "BLEND_Masked"}}, {"name": "MM", "referenced_textures": ["/Game/X/T_Mask_A"]}],
            "textures": {}
        });
        assert_eq!(coverage_textures(&ov), vec!["/Game/X/T_Mask_A".to_owned()]);
    }
}
