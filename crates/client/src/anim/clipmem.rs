//! Constant tracks of animation clips collapsed as their glbs are read (docs/design/hardware-scaling.md §7.7).
//!
//! The clip exporter writes translation, rotation and scale for every animated bone at every frame.
//! Most of those tracks never change (bone lengths, unit scales: 254 of the 345 MiB of keyframes the
//! resident sets held), and Bevy's glTF loader kept each as a keyframe curve (4 B of time and 12 or
//! 16 B of value per key). As each animation set's glb is read on the IO pool, [`collapse`] points
//! every track whose keys are all bit-identical at its first key alone; the loader makes a one-key
//! track a constant curve, the same value at every time. One track reaching the clip's end stays
//! whole, so the clip's length does not change. `OPENHL_ANIM_COLLAPSE=0`: clips load as written.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use serde_json::Value;

/// `OPENHL_ANIM_COLLAPSE=0`: animation clips keep every key of their constant tracks.
pub(crate) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_ANIM_COLLAPSE").map_or(true, |v| v.trim() != "0"))
}

/// Keyframe bytes of a clip file as Bevy holds them: each track of two keys or more is a time and
/// a value per key (a one-key track is a constant curve with no key storage).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct KeyBytes {
    /// As written.
    pub before: u64,
    /// As loaded.
    pub after: u64,
}

/// [`KeyBytes`] of every clip file read so far, by asset path (`animset0://file.glb`).
static READ: Mutex<Option<HashMap<String, KeyBytes>>> = Mutex::new(None);

/// What the read of `path` held, if it was read and understood.
pub(crate) fn key_bytes(path: &str) -> Option<KeyBytes> {
    READ.lock().ok()?.as_ref()?.get(path).copied()
}

/// The asset reader's hook for animation-set sources: a `.glb` read from `source` comes back with
/// its constant tracks collapsed (unless switched off), and its key bytes are recorded.
pub(crate) fn on_read(source: &str, path: &Path, bytes: Vec<u8>) -> Vec<u8> {
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("glb")) {
        return bytes;
    }
    let Some(c) = collapse(&bytes) else { return bytes };
    let on = enabled();
    let kb = if on { c.bytes } else { KeyBytes { before: c.bytes.before, after: c.bytes.before } };
    let key = format!("{source}://{}", path.to_string_lossy().replace('\\', "/"));
    if let Ok(mut m) = READ.lock() {
        m.get_or_insert_with(HashMap::new).insert(key, kb);
    }
    match c.glb {
        Some(g) if on => g,
        _ => bytes,
    }
}

/// A clip glb after [`collapse`].
pub(crate) struct Collapsed {
    /// The rewritten file; `None` when no track was constant.
    pub glb: Option<Vec<u8>>,
    pub bytes: KeyBytes,
}

const JSON_CHUNK: u32 = 0x4E4F_534A;
const FLOAT: u64 = 5126;

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

/// One float accessor's elements in the binary chunk.
struct Acc {
    off: usize,
    stride: usize,
    size: usize,
    count: usize,
    comps: usize,
}

impl Acc {
    fn read(doc: &Value, bin: &[u8], i: usize) -> Option<Acc> {
        let a = doc["accessors"].get(i)?;
        if a["componentType"].as_u64() != Some(FLOAT) || a.get("sparse").is_some() || a["normalized"].as_bool() == Some(true) {
            return None;
        }
        let comps = match a["type"].as_str()? {
            "SCALAR" => 1,
            "VEC3" => 3,
            "VEC4" => 4,
            _ => return None,
        };
        let count = a["count"].as_u64()? as usize;
        let v = doc["bufferViews"].get(a["bufferView"].as_u64()? as usize)?;
        // A glb's buffer 0 is its binary chunk.
        if v["buffer"].as_u64() != Some(0) || count == 0 {
            return None;
        }
        let size = comps * 4;
        let (view_off, view_len) = (v["byteOffset"].as_u64().unwrap_or(0) as usize, v["byteLength"].as_u64()? as usize);
        let off = view_off + a["byteOffset"].as_u64().unwrap_or(0) as usize;
        let stride = v["byteStride"].as_u64().map_or(size, |s| s as usize).max(size);
        let end = off + stride * (count - 1) + size;
        (end <= view_off + view_len && end <= bin.len()).then_some(Acc { off, stride, size, count, comps })
    }

    fn elem<'a>(&self, bin: &'a [u8], k: usize) -> &'a [u8] {
        &bin[self.off + k * self.stride..][..self.size]
    }

    /// The first float of element `k`.
    fn f32_at(&self, bin: &[u8], k: usize) -> f32 {
        f32::from_le_bytes(self.elem(bin, k)[..4].try_into().unwrap_or_default())
    }

    /// Every element bit-identical to the first.
    fn constant(&self, bin: &[u8]) -> bool {
        let first = self.elem(bin, 0);
        (1..self.count).all(|k| self.elem(bin, k) == first)
    }

    /// Bytes per key in Bevy's curve: a time and a `Vec3` / `Quat` (morph weights: a float each).
    fn key_bytes(&self) -> u64 {
        4 + match self.comps {
            4 => 16,
            3 => 12,
            n => 4 * n as u64,
        }
    }
}

/// One sampler as read.
struct Sampler {
    input: usize,
    output: usize,
    keys: usize,
    key_bytes: u64,
    /// First and last key time.
    start: f32,
    end: f32,
    /// Every key the same (to collapse).
    constant: bool,
}

/// Rewrites a clip glb so each animation track whose keys are all bit-identical has one key, which
/// Bevy's glTF loader turns into a constant curve. Per animation, a track reaching the latest key
/// time stays whole, so the clip's duration is unchanged. Cubic-spline tracks and anything but
/// plain float accessors are left alone. `None`: not a glb this understands (served as it is).
pub(crate) fn collapse(glb: &[u8]) -> Option<Collapsed> {
    if glb.get(0..4)? != b"glTF" || u32_at(glb, 4)? != 2 || u32_at(glb, 16)? != JSON_CHUNK {
        return None;
    }
    let json_len = u32_at(glb, 12)? as usize;
    let json = glb.get(20..20 + json_len)?;
    let rest = &glb[20 + json_len..];
    // The binary chunk, when there is one, follows the JSON.
    let bin: &[u8] = match (u32_at(rest, 0), u32_at(rest, 4)) {
        (Some(n), Some(0x004E_4942)) => rest.get(8..8 + n as usize)?,
        _ => &[],
    };
    let mut doc: Value = serde_json::from_slice(json).ok()?;
    let mut bytes = KeyBytes::default();
    // (animation, sampler, input, output, first time) of every track to collapse.
    let mut collapse: Vec<(usize, usize, usize, usize, f32)> = vec![];
    for (ai, anim) in doc["animations"].as_array().into_iter().flatten().enumerate() {
        let mut samplers: Vec<Option<Sampler>> = vec![];
        for s in anim["samplers"].as_array().into_iter().flatten() {
            let (Some(input), Some(output)) = (s["input"].as_u64(), s["output"].as_u64()) else {
                samplers.push(None);
                continue;
            };
            let (input, output) = (input as usize, output as usize);
            let read = Acc::read(&doc, bin, input).zip(Acc::read(&doc, bin, output));
            samplers.push(read.filter(|(i, o)| i.comps == 1 && o.count >= i.count).map(|(i, o)| Sampler {
                input,
                output,
                keys: i.count,
                key_bytes: o.key_bytes(),
                start: i.f32_at(bin, 0),
                end: i.f32_at(bin, i.count - 1),
                constant: i.count >= 2 && o.count == i.count && o.comps >= 3 && s["interpolation"].as_str().is_none_or(|m| m != "CUBICSPLINE") && o.constant(bin),
            }));
        }
        // The clip's duration is its latest key over the tracks with keys to interpolate.
        let tracks = || samplers.iter().flatten().filter(|s| s.keys >= 2);
        let duration = tracks().map(|s| s.end).fold(f32::NEG_INFINITY, f32::max);
        if !tracks().any(|s| !s.constant && s.end == duration)
            && let Some(keep) = samplers.iter_mut().flatten().find(|s| s.constant && s.end == duration)
        {
            keep.constant = false;
        }
        for c in anim["channels"].as_array().into_iter().flatten() {
            let Some(Some(s)) = c["sampler"].as_u64().and_then(|i| samplers.get(i as usize)) else { continue };
            if s.keys >= 2 {
                let b = s.keys as u64 * s.key_bytes;
                bytes.before += b;
                if !s.constant {
                    bytes.after += b;
                }
            }
        }
        collapse.extend(samplers.iter().enumerate().filter_map(|(si, s)| s.as_ref().filter(|s| s.constant).map(|s| (ai, si, s.input, s.output, s.start))));
    }
    if collapse.is_empty() {
        return Some(Collapsed { glb: None, bytes });
    }
    // One one-key accessor per input and per output, appended (the originals stay for the tracks
    // that keep them). An animation input carries its bounds: the one key's time.
    let accessors = doc["accessors"].as_array_mut()?;
    let mut one: HashMap<usize, usize> = HashMap::new();
    let mut first_key = |i: usize, time: Option<f32>| -> Option<usize> {
        if let Some(&n) = one.get(&i) {
            return Some(n);
        }
        let mut a = accessors.get(i)?.clone();
        let o = a.as_object_mut()?;
        o.insert("count".into(), 1.into());
        o.remove("name");
        o.remove("min");
        o.remove("max");
        if let Some(t) = time {
            o.insert("min".into(), vec![t].into());
            o.insert("max".into(), vec![t].into());
        }
        accessors.push(a);
        one.insert(i, accessors.len() - 1);
        Some(accessors.len() - 1)
    };
    let mut rewired = vec![];
    for &(ai, si, input, output, start) in &collapse {
        rewired.push((ai, si, first_key(input, Some(start))?, first_key(output, None)?));
    }
    for (ai, si, input, output) in rewired {
        let s = &mut doc["animations"][ai]["samplers"][si];
        s["input"] = input.into();
        s["output"] = output.into();
    }
    let mut js = serde_json::to_vec(&doc).ok()?;
    while js.len() % 4 != 0 {
        js.push(b' ');
    }
    let total = 20 + js.len() + rest.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&u32::try_from(total).ok()?.to_le_bytes());
    out.extend_from_slice(&u32::try_from(js.len()).ok()?.to_le_bytes());
    out.extend_from_slice(&JSON_CHUNK.to_le_bytes());
    out.extend_from_slice(&js);
    out.extend_from_slice(rest);
    Some(Collapsed { glb: Some(out), bytes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::prelude::*;
    use serde_json::json;

    /// A clip glb: node 1 (`bone`, under `root`) with one track per `(path, times, values)`.
    fn glb(tracks: &[(&str, &[f32], &[&[f32]])]) -> Vec<u8> {
        let (mut bin, mut views, mut accs, mut samplers, mut channels) = (vec![], vec![], vec![], vec![], vec![]);
        let mut put = |bin: &mut Vec<u8>, data: Vec<f32>, ty: &str, count: usize, bounds: Option<(f32, f32)>| {
            views.push(json!({"buffer": 0, "byteOffset": bin.len(), "byteLength": data.len() * 4}));
            bin.extend(data.iter().flat_map(|f| f.to_le_bytes()));
            let mut a = json!({"bufferView": views.len() - 1, "componentType": 5126, "count": count, "type": ty});
            if let Some((lo, hi)) = bounds {
                a["min"] = json!([lo]);
                a["max"] = json!([hi]);
            }
            accs.push(a);
            accs.len() - 1
        };
        for (path, times, values) in tracks {
            let i = put(&mut bin, times.to_vec(), "SCALAR", times.len(), Some((times[0], times[times.len() - 1])));
            let ty = if values[0].len() == 4 { "VEC4" } else { "VEC3" };
            let o = put(&mut bin, values.iter().flat_map(|v| v.iter().copied()).collect(), ty, values.len(), None);
            samplers.push(json!({"input": i, "output": o, "interpolation": "LINEAR"}));
            channels.push(json!({"sampler": samplers.len() - 1, "target": {"node": 1, "path": path}}));
        }
        let doc = json!({
            "asset": {"version": "2.0"}, "scene": 0, "scenes": [{"nodes": [0]}],
            "nodes": [{"name": "root", "children": [1]}, {"name": "bone"}],
            "buffers": [{"byteLength": bin.len()}], "bufferViews": views, "accessors": accs,
            "animations": [{"name": "clip", "samplers": samplers, "channels": channels}],
        });
        let mut js = serde_json::to_vec(&doc).unwrap();
        while js.len() % 4 != 0 {
            js.push(b' ');
        }
        let mut out = vec![];
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&((28 + js.len() + bin.len()) as u32).to_le_bytes());
        out.extend_from_slice(&(js.len() as u32).to_le_bytes());
        out.extend_from_slice(&JSON_CHUNK.to_le_bytes());
        out.extend_from_slice(&js);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        out.extend_from_slice(&bin);
        out
    }

    fn doc_of(glb: &[u8]) -> Value {
        let n = u32_at(glb, 12).unwrap() as usize;
        serde_json::from_slice(&glb[20..20 + n]).unwrap()
    }

    /// Key counts of each sampler's (input, output).
    fn counts(doc: &Value) -> Vec<(u64, u64)> {
        let acc = |i: &Value| doc["accessors"][i.as_u64().unwrap() as usize]["count"].as_u64().unwrap();
        doc["animations"][0]["samplers"].as_array().unwrap().iter().map(|s| (acc(&s["input"]), acc(&s["output"]))).collect()
    }

    const T3: &[f32] = &[0.0, 0.5, 1.0];
    const UP: &[f32] = &[0.0, 0.2, 0.0];
    const ONE: &[f32] = &[1.0, 1.0, 1.0];

    fn turning() -> [Vec<f32>; 3] {
        [0.0f32, 0.3, 0.6].map(|a| Quat::from_rotation_y(a).to_array().to_vec())
    }

    /// The bone's length and scale never change; its rotation does. The two constant tracks keep
    /// one key, the rotation all three; collapsing again changes nothing.
    #[test]
    fn constant_tracks_keep_one_key() {
        let r = turning();
        let file = glb(&[("translation", T3, &[UP, UP, UP]), ("rotation", T3, &[&r[0], &r[1], &r[2]]), ("scale", T3, &[ONE, ONE, ONE])]);
        let c = collapse(&file).unwrap();
        assert_eq!(c.bytes, KeyBytes { before: 3 * 16 + 3 * 20 + 3 * 16, after: 3 * 20 });
        let out = c.glb.expect("rewritten");
        let doc = doc_of(&out);
        assert_eq!(counts(&doc), [(1, 1), (3, 3), (1, 1)]);
        // The one-key input carries its bounds.
        let s0 = &doc["animations"][0]["samplers"][0];
        assert_eq!(doc["accessors"][s0["input"].as_u64().unwrap() as usize]["max"], json!([0.0]));
        let again = collapse(&out).unwrap();
        assert!(again.glb.is_none());
        assert_eq!(again.bytes, KeyBytes { before: 60, after: 60 });
    }

    /// HL's broom clips are one still pose: every track constant. One stays whole so the clip keeps
    /// its length; the same when the only moving track ends before the clip does.
    #[test]
    fn a_clip_keeps_its_length() {
        let still = glb(&[("translation", &[0.0, 0.1, 0.2], &[UP, UP, UP]), ("scale", &[0.0, 0.1, 0.2], &[ONE, ONE, ONE])]);
        let c = collapse(&still).unwrap();
        assert_eq!(c.bytes, KeyBytes { before: 96, after: 48 });
        assert_eq!(counts(&doc_of(&c.glb.unwrap())), [(3, 3), (1, 1)]);
        let r = turning();
        let short = glb(&[("rotation", &[0.0, 0.25, 0.5], &[&r[0], &r[1], &r[2]]), ("scale", T3, &[ONE, ONE, ONE]), ("translation", T3, &[UP, UP, UP])]);
        let c = collapse(&short).unwrap();
        assert_eq!(counts(&doc_of(&c.glb.unwrap())), [(3, 3), (3, 3), (1, 1)], "the scale track ends the clip and stays");
    }

    /// Nothing constant: the file is served as it is. Not a glb: not touched, nothing recorded.
    #[test]
    fn other_files_pass_through() {
        let r = turning();
        let moving = glb(&[("rotation", T3, &[&r[0], &r[1], &r[2]])]);
        let c = collapse(&moving).unwrap();
        assert!(c.glb.is_none());
        assert_eq!(c.bytes, KeyBytes { before: 60, after: 60 });
        assert!(collapse(b"not a glb at all, just text").is_none());
        assert_eq!(on_read("animsettest", Path::new("a.glb"), b"glTF??".to_vec()), b"glTF??");
        assert_eq!(key_bytes("animsettest://a.glb"), None);
        let still = glb(&[("scale", T3, &[ONE, ONE, ONE]), ("translation", T3, &[UP, UP, UP])]);
        assert_eq!(on_read("animsettest", Path::new("sub\\b.json"), still.clone()), still, "only glbs");
        let read = on_read("animsettest", Path::new("sub\\b.glb"), still.clone());
        assert_eq!(read != still, enabled());
        assert_eq!(key_bytes("animsettest://sub/b.glb"), Some(KeyBytes { before: 96, after: if enabled() { 48 } else { 96 } }));
    }

    /// Bevy's glTF loader over a whole and a collapsed file: the same clip length and the same
    /// value from every track at every time.
    fn loaded_clips(dir: &Path, files: &[String]) -> Vec<AnimationClip> {
        use bevy::asset::{AssetMetaCheck, AssetPlugin};
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin { file_path: dir.to_string_lossy().into_owned(), meta_check: AssetMetaCheck::Never, ..default() },
            bevy::image::ImagePlugin::default(),
            bevy::mesh::MeshPlugin,
            bevy::scene::ScenePlugin,
            bevy::world_serialization::WorldSerializationPlugin,
            bevy::animation::AnimationPlugin,
            bevy::gltf::GltfPlugin::default(),
        ));
        app.init_asset::<StandardMaterial>();
        app.finish();
        app.cleanup();
        let server = app.world().resource::<AssetServer>().clone();
        let handles: Vec<Handle<Gltf>> = files.iter().map(|f| server.load(f.clone())).collect();
        let t0 = std::time::Instant::now();
        while !handles.iter().all(|h| server.is_loaded_with_dependencies(h) || server.load_state(h).is_failed()) && t0.elapsed().as_secs() < 60 {
            app.update();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let gltfs = app.world().resource::<Assets<Gltf>>();
        let clips = app.world().resource::<Assets<AnimationClip>>();
        handles
            .iter()
            .zip(files)
            .map(|(h, f)| clips.get(&gltfs.get(h).unwrap_or_else(|| panic!("{f} did not load")).animations[0]).unwrap().clone())
            .collect()
    }

    /// (tracks, constant tracks of `b`) after checking `b` poses like `a` at 240 Hz across the clip.
    fn same_clip(a: &AnimationClip, b: &AnimationClip, what: &str) -> (usize, usize) {
        assert_eq!(a.duration(), b.duration(), "{what}: length");
        assert_eq!(a.curves().len(), b.curves().len(), "{what}: targets");
        let (mut n, mut constant) = (0, 0);
        let steps = (a.duration() * 240.0).ceil() as usize + 2;
        for (id, ca) in a.curves() {
            let cb = &b.curves()[id];
            assert_eq!(ca.len(), cb.len(), "{what}");
            for (x, y) in ca.iter().zip(cb) {
                assert!(x.0.evaluator_id() == y.0.evaluator_id(), "{what}");
                n += 1;
                constant += usize::from(!y.0.domain().has_finite_end());
                for k in 0..=steps {
                    let t = k as f32 / 240.0 - 0.002;
                    let (p, q) = (x.0.sample_clamped(t), y.0.sample_clamped(t));
                    if let (Some(p), Some(q)) = (p.downcast_ref::<Vec3>(), q.downcast_ref::<Vec3>()) {
                        assert!(p.abs_diff_eq(*q, 1e-6), "{what} at {t}: {p} vs {q}");
                    } else if let (Some(p), Some(q)) = (p.downcast_ref::<Quat>(), q.downcast_ref::<Quat>()) {
                        assert!(p.dot(*q).abs() > 1.0 - 1e-6, "{what} at {t}: {p} vs {q}");
                    } else {
                        panic!("{what}: a track of another type");
                    }
                }
            }
        }
        (n, constant)
    }

    #[test]
    fn the_loader_poses_a_collapsed_clip_the_same() {
        let dir = std::env::temp_dir().join(format!("openhl-clipmem-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let r = turning();
        let mut files: Vec<(String, Vec<u8>)> = vec![
            ("bone".into(), glb(&[("translation", T3, &[UP, UP, UP]), ("rotation", T3, &[&r[0], &r[1], &r[2]]), ("scale", T3, &[ONE, ONE, ONE])])),
            ("still".into(), glb(&[("translation", &[0.0, 0.1, 0.2], &[UP, UP, UP]), ("scale", &[0.0, 0.1, 0.2], &[ONE, ONE, ONE])])),
        ];
        // Real clips when this machine has the converted ones: the first biped clips and the broom's.
        for set in ["biped", "broom"] {
            if let Some((d, names)) = real_clips(set) {
                for f in names.iter().take(3) {
                    files.push((format!("{set}_{f}"), std::fs::read(d.join(f)).unwrap()));
                }
            }
        }
        let mut names = vec![];
        for (name, bytes) in &files {
            let c = collapse(bytes).unwrap();
            std::fs::write(dir.join(format!("w_{name}.glb")), bytes).unwrap();
            std::fs::write(dir.join(format!("c_{name}.glb")), c.glb.as_deref().unwrap_or(bytes)).unwrap();
            names.push(format!("w_{name}.glb"));
            names.push(format!("c_{name}.glb"));
        }
        let clips = loaded_clips(&dir, &names);
        for (i, (name, _)) in files.iter().enumerate() {
            let (n, constant) = same_clip(&clips[2 * i], &clips[2 * i + 1], name);
            println!("{name}: {n} tracks, {constant} constant once collapsed, {:.2} s", clips[2 * i].duration());
            assert!(constant > 0 || name == "bone", "{name}: nothing collapsed");
        }
        for n in &names {
            let _ = std::fs::remove_file(dir.join(n));
        }
        let _ = std::fs::remove_dir(&dir);
    }

    /// This machine's converted clip folder of `set` and its clip files (`None`: not converted here).
    fn real_clips(set: &str) -> Option<(std::path::PathBuf, Vec<String>)> {
        let d = super::super::def::load(set).ok()?;
        let install = hlassets::locate::find_install().ok()?;
        let cache = hlassets::locate::cache_dir(&install.build_id).ok()?;
        let rel = d.clip_dir.strip_prefix(shared::paths::openhl_home()?).ok()?.to_path_buf();
        let mut rts: Vec<std::path::PathBuf> = std::fs::read_dir(&cache).ok()?.flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("rt"))).collect();
        rts.sort();
        let files: Vec<String> = d.def.clips.iter().map(|c| c.file.clone()).collect();
        let dir = rts.into_iter().map(|rt| rt.join("skel").join(&rel)).find(|p| files.iter().all(|f| p.join(f).is_file()))?;
        Some((dir, files))
    }

    /// The measurement behind this module (prints; skipped without converted clips): the keyframe
    /// bytes of the sets loaded for the whole session, each clip file once.
    #[test]
    fn resident_sets_measured() {
        let (mut seen, mut total, mut ms) = (std::collections::HashSet::new(), KeyBytes::default(), 0.0);
        for set in ["biped", "npc", "ghost", "broom", "hippogriff", "graphorn", "thestral"] {
            let Some((dir, files)) = real_clips(set) else {
                println!("{set}: no converted clips on this machine");
                continue;
            };
            let mut kb = KeyBytes::default();
            for f in &files {
                let bytes = std::fs::read(dir.join(f)).unwrap();
                let t = std::time::Instant::now();
                let c = collapse(&bytes).unwrap_or_else(|| panic!("{f}: not understood"));
                ms += t.elapsed().as_secs_f64() * 1000.0;
                kb.before += c.bytes.before;
                kb.after += c.bytes.after;
                if seen.insert(dir.join(f)) {
                    total.before += c.bytes.before;
                    total.after += c.bytes.after;
                }
            }
            println!("{set}: {} clips, keyframes {:.1} MiB -> {:.1} MiB", files.len(), kb.before as f64 / 1048576.0, kb.after as f64 / 1048576.0);
        }
        if seen.is_empty() {
            return;
        }
        println!("resident: {} distinct clip files, keyframes {:.1} MiB -> {:.1} MiB; collapse {:.1} ms in all", seen.len(), total.before as f64 / 1048576.0, total.after as f64 / 1048576.0, ms);
        assert!(total.after * 2 < total.before);
    }
}
