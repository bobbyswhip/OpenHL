//! HL's interactive music -> `music_graph.json` + `music/<id>.ogg` (docs/design/M5b-music.md),
//! natively: a port of `tools/hlconv/src/MusicExport.cs` (with [`bank`] = `MusicBank.cs` and
//! [`names`] = `MusicNames.cs`), so a player's client builds its own music cache from their own
//! install with no hlconv. Output is written in hlconv's exact JSON form ([`json`]) so it can be
//! compared byte-for-byte with an hlconv-written cache.
//!
//! Writes, under the output folder (default `<cache>\<build>\music`):
//! - `music/<id>.ogg`: every referenced Wwise-Vorbis media repacked losslessly to Ogg Vorbis
//!   ([`crate::wwise::vorbis`]); incremental: an existing `.ogg` is kept (its header is re-read
//!   for the graph), so an interrupted export resumes where it stopped;
//! - `music_names.json`: the name-recovery coverage report;
//! - `music_graph.json`: written last, atomically: its presence means the export finished.

pub mod bank;
pub mod json;
pub mod names;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use rayon::prelude::*;

use bank::{Fade, MusicBank, MusicNode, Obj as B, PlaylistItem, TrackSource};
use json::{J, Obj, round};

pub const BANK_PATH: &str = "Phoenix/Content/WwiseAudio/windows/music_akb.bnk";
pub const MEDIA_DIR: &str = "Phoenix/Content/WwiseAudio/windows/";
/// Segment marker ids Wwise uses for the entry and exit cues.
pub const ENTRY_CUE: u32 = 43573010;
pub const EXIT_CUE: u32 = 1539036744;
pub const GRAPH_FILE: &str = "music_graph.json";

/// Retail container files (top level of `Paks`, `*_P` patches/mods skipped, exactly the set
/// hlconv mounts): every file path for name recovery, plus legacy pak reads for the bank/media.
pub struct Sources {
    paks: Vec<(PathBuf, repak::PakReader)>,
    /// Lowercased `Phoenix/Content/...` path -> (pak index, entry name in that pak).
    files: HashMap<String, (usize, String)>,
    /// Every file path (`Phoenix/Content/...`, original case) in container-name order.
    pub all_paths: Vec<String>,
}

fn strip_mount(p: &str) -> &str {
    let mut p = p;
    while let Some(s) = p.strip_prefix("../") {
        p = s;
    }
    p.trim_start_matches('/')
}

impl Sources {
    pub fn open(paks_dir: &Path) -> Result<Sources> {
        let _ = crate::oodle::load();
        let mut conts: Vec<PathBuf> = std::fs::read_dir(paks_dir)
            .with_context(|| format!("listing {}", paks_dir.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file())
            .filter(|p| {
                let n = p.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
                (n.ends_with(".pak") && !n.ends_with("_p.pak")) || (n.ends_with(".utoc") && !n.ends_with("_p.utoc"))
            })
            .collect();
        conts.sort_by_key(|p| p.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase());
        let mut s = Sources { paks: vec![], files: HashMap::new(), all_paths: vec![] };
        for c in conts {
            let is_pak = c.extension().is_some_and(|x| x.eq_ignore_ascii_case("pak"));
            if is_pak {
                let mut r = BufReader::new(File::open(&c).with_context(|| format!("opening {}", c.display()))?);
                let pak = repak::PakBuilder::new().reader(&mut r).with_context(|| format!("pak index {}", c.display()))?;
                let mount = pak.mount_point().to_owned();
                let i = s.paks.len();
                for f in pak.files() {
                    let full = strip_mount(&format!("{mount}{f}")).to_owned();
                    s.files.entry(full.to_ascii_lowercase()).or_insert((i, f));
                    s.all_paths.push(full);
                }
                s.paks.push((c, pak));
            } else {
                let toc = crate::iostore::read_toc(&c)?;
                s.all_paths.extend(toc.files.iter().map(|f| strip_mount(&f.path).to_owned()));
            }
        }
        Ok(s)
    }

    pub fn has(&self, path: &str) -> bool {
        self.files.contains_key(&path.to_ascii_lowercase())
    }

    pub fn read(&self, path: &str) -> Result<Vec<u8>> {
        let (i, name) = self.files.get(&path.to_ascii_lowercase()).with_context(|| format!("{path} not in any retail pak"))?;
        let (p, pak) = &self.paks[*i];
        let mut r = BufReader::new(File::open(p)?);
        pak.get(name, &mut r).with_context(|| format!("extracting {name} from {}", p.display()))
    }
}

/// Sample rate / channels (identification header) and length (last page granule) of an Ogg
/// Vorbis file (`OggInfo` in MusicExport.cs).
#[derive(Clone, Copy, Debug, Default)]
pub struct OggInfo {
    pub rate: i32,
    pub channels: u8,
    pub samples: i64,
    pub bytes: u64,
}

impl OggInfo {
    pub fn read(path: &Path) -> Result<OggInfo> {
        let mut f = File::open(path)?;
        let len = f.metadata()?.len();
        let mut head = vec![0u8; len.min(4096) as usize];
        f.read_exact(&mut head)?;
        let (mut rate, mut ch) = (0, 0);
        if head.len() > 27 && &head[..4] == b"OggS" {
            let p = 27 + head[26] as usize;
            if p + 16 <= head.len() && head[p] == 1 {
                ch = head[p + 11];
                rate = i32::from_le_bytes(head[p + 12..p + 16].try_into().unwrap());
            }
        }
        let tl = len.min(65536) as usize;
        let mut tail = vec![0u8; tl];
        f.seek(SeekFrom::End(-(tl as i64)))?;
        f.read_exact(&mut tail)?;
        let mut samples = 0;
        if tl >= 27 {
            for i in (0..=tl - 27).rev() {
                if &tail[i..i + 4] == b"OggS" {
                    samples = i64::from_le_bytes(tail[i + 6..i + 14].try_into().unwrap());
                    break;
                }
            }
        }
        Ok(OggInfo { rate, channels: ch, samples, bytes: len })
    }
}

/// Export settings (`hlconv music` flags).
#[derive(Clone, Debug)]
pub struct Options {
    /// Re-convert media even when its `.ogg` exists.
    pub force: bool,
    /// Convert at most this many new files (testing).
    pub limit: usize,
    /// Conversion threads (default: half the cores, 1..=8, like hlconv).
    pub threads: usize,
    /// PhoenixGameData.sqlite for name recovery (default `<out>/../PhoenixGameData.sqlite`).
    pub game_db: Option<PathBuf>,
    /// Extra word lists (one candidate name per line).
    pub words: Vec<PathBuf>,
}

impl Default for Options {
    fn default() -> Self {
        let cpus = std::thread::available_parallelism().map_or(2, |n| n.get());
        Options { force: false, limit: usize::MAX, threads: (cpus / 2).clamp(1, 8), game_db: None, words: vec![] }
    }
}

/// What an export did (hlconv's summary line, plus the essentials as fields).
pub struct Summary {
    pub ok: bool,
    pub converted: usize,
    pub failed: usize,
    pub missing: usize,
    pub media: usize,
    pub ogg_bytes: u64,
    pub seconds: f64,
    pub json: J,
}

/// Progress callback: (phase, done, total).
pub type Progress<'a> = &'a (dyn Fn(&str, usize, usize) + Sync);

fn sync_name(s: u32) -> String {
    match s {
        0 => "immediate".into(),
        1 => "next_grid".into(),
        2 => "next_bar".into(),
        3 => "next_beat".into(),
        4 => "next_marker".into(),
        5 => "next_user_marker".into(),
        6 => "entry_marker".into(),
        7 => "exit_marker".into(),
        _ => format!("sync_{s}"),
    }
}

fn fade_json(f: &Fade) -> J {
    Obj::new().put("time_ms", f.time_ms).put("curve", f.curve).put("offset_ms", f.offset_ms).j()
}

fn kind_name(t: u8) -> &'static str {
    if t == 1 { "state" } else { "switch" }
}

fn common(m: &MusicNode, id: u32, kind: &str, name: Option<&String>, extra: Vec<(String, J)>) -> J {
    let mut d = Obj::new()
        .put("id", id)
        .put("kind", kind)
        .put("name", name.cloned())
        .put("parent", m.base.parent)
        .put("children", m.children.clone())
        .put("volume_db", m.base.prop(0))
        .put(
            "meter",
            Obj::new()
                .put("tempo", m.meter.tempo)
                .put("beats_per_bar", m.meter.beats_per_bar)
                .put("beat_value", m.meter.beat_value)
                .put("grid_period_ms", m.meter.grid_period_ms)
                .put("grid_offset_ms", m.meter.grid_offset_ms)
                .j(),
        );
    if !m.stingers.is_empty() {
        let v: Vec<J> = m
            .stingers
            .iter()
            .map(|s| Obj::new().put("trigger", s.trigger).put("segment", s.segment).put("sync", sync_name(s.sync)).put("dont_repeat_ms", s.dont_repeat_ms).j())
            .collect();
        d = d.put("stingers", J::A(v));
    }
    if !m.rules.is_empty() {
        let v: Vec<J> = m
            .rules
            .iter()
            .map(|r| {
                let entry = match r.entry {
                    1 => "same_time",
                    2 => "random_marker",
                    3 => "random_user_marker",
                    4 => "last_exit_position",
                    _ => "entry_marker",
                };
                let t = r.transition.as_ref().map(|t| {
                    Obj::new()
                        .put("segment", t.segment)
                        .put("fade_in", fade_json(&t.fade_in))
                        .put("fade_out", fade_json(&t.fade_out))
                        .put("play_pre_entry", t.play_pre_entry)
                        .put("play_post_exit", t.play_post_exit)
                        .j()
                });
                Obj::new()
                    .put("src", r.src.clone())
                    .put("dst", r.dst.clone())
                    .put("src_fade", fade_json(&r.src_fade))
                    .put("sync", sync_name(r.src_sync))
                    .put("play_post_exit", r.play_post_exit)
                    .put("dst_fade", fade_json(&r.dst_fade))
                    .put("entry", entry)
                    .opt("jump_to", (r.jump_to != 0).then_some(r.jump_to))
                    .put("play_pre_entry", r.play_pre_entry)
                    .opt("transition", t)
                    .j()
            })
            .collect();
        d = d.put("rules", J::A(v));
    }
    if !m.base.state_groups.is_empty() {
        let v: Vec<J> = m.base.state_groups.iter().map(|(g, s)| Obj::new().put("group", *g).put("states", s.clone()).j()).collect();
        d = d.put("state_props", J::A(v));
    }
    if !m.base.rtpcs.is_empty() {
        d = d.put("rtpcs", rtpcs_json(&m.base.rtpcs));
    }
    for (k, v) in extra {
        // A later key replaces an earlier one in place (C# dictionary indexer).
        match d.0.iter_mut().find(|e| e.0 == k) {
            Some(e) => e.1 = v,
            None => d.0.push((k, v)),
        }
    }
    d.j()
}

fn rtpcs_json(r: &[(u32, u32)]) -> J {
    J::A(r.iter().map(|(a, p)| Obj::new().put("rtpc", *a).put("param", *p).j()).collect())
}

fn playlist_tree(items: &[PlaylistItem], i: &mut usize) -> J {
    let it = &items[*i];
    *i += 1;
    let mut kids = vec![];
    let mut c = 0;
    while c < it.num_children && *i < items.len() {
        kids.push(playlist_tree(items, i));
        c += 1;
    }
    let ty = match it.rs_type {
        0 => "sequence_continuous",
        1 => "sequence_step",
        2 => "random_continuous",
        3 => "random_step",
        _ => "segment",
    };
    Obj::new()
        .opt("segment", (it.segment != 0).then_some(it.segment))
        .put("type", ty)
        .put("loop", it.looping)
        .put("weight", f64::from(it.weight) / 1000.0)
        .put("avoid_repeat", it.avoid_repeat)
        .put("shuffle", it.shuffle)
        .opt("children", (!kids.is_empty()).then_some(J::A(kids)))
        .j()
}

fn action_json(a: &bank::Action) -> J {
    let o = Obj::new();
    let target = |k: &str| Obj::new().put("kind", k).put("code", a.action_type).put("target", a.target).j();
    match a.action_type & 0xFF00 {
        0x1200 => o.put("kind", "set_state").put("code", a.action_type).put("group", a.group).put("value", a.value).j(),
        0x1900 => o.put("kind", "set_switch").put("code", a.action_type).put("group", a.group).put("value", a.value).j(),
        0x0400 => target("play"),
        0x0100 => target("stop"),
        0x0200 => target("pause"),
        0x0300 => target("resume"),
        0x1D00 => target("trigger"),
        0x2100 => target("play_event"),
        _ => target("other"),
    }
}

fn cov_json((n, t): (usize, usize)) -> J {
    let pct = if t == 0 { 0.0 } else { round(100.0 * n as f64 / t as f64, 1) };
    let pct = if t == 0 { J::I(0) } else { J::F64(pct) };
    Obj::new().put("named", n).put("total", t).put("pct", pct).j()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("renaming to {}", path.display()))
}

/// The music media a fresh export would convert (`.wem` from the paks, else the bank's DATA).
fn read_wem(src: &Sources, bank: &MusicBank, id: u32) -> Result<Vec<u8>> {
    let p = format!("{MEDIA_DIR}{id}.wem");
    if src.has(&p) {
        return src.read(&p);
    }
    if let Some(d) = bank.embedded_media(id) {
        return Ok(d.to_vec());
    }
    bail!("media {id}.wem not in the paks or the bank")
}

/// `hlconv music --out <out_dir>`, natively. `log` gets hlconv's stderr lines.
pub fn export(paks_dir: &Path, out_dir: &Path, opts: &Options, progress: Progress, log: &(dyn Fn(String) + Sync)) -> Result<Summary> {
    let t0 = Instant::now();
    let ogg_dir = out_dir.join("music");
    std::fs::create_dir_all(&ogg_dir).with_context(|| format!("creating {}", ogg_dir.display()))?;
    progress("reading the music bank", 0, 1);
    let src = Sources::open(paks_dir)?;
    let bytes = src.read(BANK_PATH)?;
    let bank = MusicBank::parse(&bytes)?;
    for e in &bank.errors {
        log(format!("music: {e}"));
    }
    log(format!("music: bank {} v{}, {} objects decoded, {} errors", bank.bank_id, bank.version, bank.objects.len(), bank.errors.len()));

    let objs = &bank.objects;
    let music: Vec<(u32, &B)> = objs.iter().filter(|(_, o)| o.music().is_some()).map(|(i, o)| (*i, o)).collect();
    let tracks: Vec<(u32, &bank::Track)> = objs.iter().filter_map(|(i, o)| if let B::Track(t) = o { Some((*i, t)) } else { None }).collect();
    let events: Vec<(u32, &Vec<u32>)> = objs.iter().filter_map(|(i, o)| if let B::Event(a) = o { Some((*i, a)) } else { None }).collect();
    let actions: Vec<(u32, &bank::Action)> = objs.iter().filter_map(|(i, o)| if let B::Action(a) = o { Some((*i, a)) } else { None }).collect();
    let action_by_id: HashMap<u32, &bank::Action> = actions.iter().map(|(i, a)| (*i, *a)).collect();

    // ------------------------------------------------ state groups / ids to name
    let mut group_kind: HashMap<u32, &'static str> = HashMap::new();
    let mut group_values: HashMap<u32, BTreeSet<u32>> = HashMap::new();
    let mut group_order: Vec<u32> = vec![];
    let mut val = |g: u32, v: u32, kind: &'static str| {
        group_kind.entry(g).or_insert(kind);
        let set = group_values.entry(g).or_insert_with(|| {
            group_order.push(g);
            BTreeSet::new()
        });
        if v != 0 {
            set.insert(v);
        }
    };
    for (_, a) in &actions {
        if a.action_type & 0xFF00 == 0x1200 {
            val(a.group, a.value, "state");
        }
        if a.action_type & 0xFF00 == 0x1900 {
            val(a.group, a.value, "switch");
        }
    }
    for (_, o) in &music {
        if let B::Switch(_, s) = o {
            let paths = s.paths();
            for lvl in 0..s.groups.len() {
                let kind = kind_name(s.group_types[lvl]);
                val(s.groups[lvl], 0, kind);
                for p in &paths {
                    val(s.groups[lvl], p.keys[lvl], kind);
                }
            }
        }
    }
    for (_, o) in &music {
        for (g, sts) in &o.music().unwrap().base.state_groups {
            for v in sts {
                val(*g, *v, "state");
            }
        }
    }
    for (_, t) in &tracks {
        if let Some(ts) = &t.switch {
            for v in &ts.assoc {
                val(ts.group, *v, kind_name(ts.group_type));
            }
        }
    }

    let mut triggers: HashSet<u32> = music.iter().flat_map(|(_, o)| o.music().unwrap().stingers.iter().map(|s| s.trigger)).collect();
    for (_, a) in &actions {
        if a.action_type & 0xFF00 == 0x1D00 {
            triggers.insert(a.target);
        }
    }
    let rtpcs: HashSet<u32> = music
        .iter()
        .flat_map(|(_, o)| o.music().unwrap().base.rtpcs.iter())
        .chain(tracks.iter().flat_map(|(_, t)| t.base.rtpcs.iter()))
        .map(|r| r.0)
        .collect();
    let event_ids: HashSet<u32> = events.iter().map(|e| e.0).collect();
    let value_ids: HashSet<u32> = group_values.values().flatten().copied().collect();
    let mut targets: HashSet<u32> = event_ids.clone();
    targets.extend(group_values.keys());
    targets.extend(&value_ids);
    targets.extend(&triggers);
    targets.extend(&rtpcs);
    targets.remove(&0);

    // ------------------------------------------------ names
    progress("recovering names", 0, 1);
    let mut dict = names::Dictionary::default();
    dict.add_paths(src.all_paths.iter().map(String::as_str));
    let db_path = opts.game_db.clone().unwrap_or_else(|| out_dir.parent().unwrap_or(out_dir).join("PhoenixGameData.sqlite"));
    let db_used = db_path.is_file();
    if db_used {
        dict.add_database(&std::fs::read(&db_path).with_context(|| format!("reading {}", db_path.display()))?);
    } else {
        log(format!("music: no game db at {} (names from pak paths + vocabulary only)", db_path.display()));
    }
    for w in names::GENERIC.split(' ').filter(|w| !w.is_empty()) {
        dict.add(w, "vocabulary");
    }
    for f in &opts.words {
        for line in std::fs::read_to_string(f)?.lines() {
            dict.add(line.trim(), "--words");
        }
    }
    let recovered = names::recover(&dict, &targets, &mut |s| log(format!("music: names {s}")));
    let nm = &recovered.names;
    let name = |id: u32| nm.get(&id);
    let cov = |ids: &mut dyn Iterator<Item = u32>| -> (usize, usize) {
        let l: HashSet<u32> = ids.filter(|i| *i != 0).collect();
        (l.iter().filter(|i| nm.contains_key(i)).count(), l.len())
    };

    // ------------------------------------------------ media
    let mut sources: BTreeMap<u32, &TrackSource> = BTreeMap::new();
    for (_, t) in &tracks {
        for s in &t.sources {
            sources.entry(s.media).or_insert(s);
        }
    }
    let mut todo: Vec<u32> = sources.keys().copied().filter(|m| opts.force || !ogg_dir.join(format!("{m}.ogg")).is_file()).collect();
    todo.truncate(opts.limit);
    let convert_log_path = ogg_dir.join("_convert.json");
    let convert_log: Mutex<BTreeMap<String, String>> = Mutex::new(
        std::fs::read_to_string(&convert_log_path).ok().and_then(|s| serde_json::from_str(s.trim_start_matches('\u{feff}')).ok()).unwrap_or_default(),
    );
    let failed: Mutex<BTreeMap<u32, String>> = Mutex::new(BTreeMap::new());
    let converted = AtomicUsize::new(0);
    let bytes_in = AtomicU64::new(0);
    let total = todo.len();
    if total > 0 {
        log(format!("music: converting {total} media file(s) on {} thread(s)", opts.threads));
        progress("converting music", 0, total);
        let pool = rayon::ThreadPoolBuilder::new().num_threads(opts.threads.max(1)).thread_name(|i| format!("music-export-{i}")).build()?;
        let done = AtomicUsize::new(0);
        pool.install(|| {
            todo.par_iter().for_each(|&m| {
                let r = (|| -> Result<String> {
                    let wem = read_wem(&src, &bank, m)?;
                    bytes_in.fetch_add(wem.len() as u64, Ordering::Relaxed);
                    let (ogg, books, peak) = crate::wwise::vorbis::to_ogg_music(&wem)?;
                    write_atomic(&ogg_dir.join(format!("{m}.ogg")), &ogg)?;
                    Ok(format!("{books} peak {peak:.3}"))
                })();
                match r {
                    Ok(s) => {
                        convert_log.lock().unwrap().insert(m.to_string(), s);
                        converted.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) => {
                        failed.lock().unwrap().insert(m, format!("{e:#}"));
                    }
                }
                let d = done.fetch_add(1, Ordering::Relaxed) + 1;
                progress("converting music", d, total);
            });
        });
    }
    let convert_log = convert_log.into_inner().unwrap();
    let failed = failed.into_inner().unwrap();
    if !convert_log.is_empty() {
        let o = J::O(convert_log.iter().map(|(k, v)| (k.clone(), J::S(v.clone()))).collect());
        write_atomic(&convert_log_path, json::to_string(&o).as_bytes())?;
    }
    let mut codebooks: Vec<(String, usize)> = vec![];
    for v in convert_log.values() {
        let k = v.split(' ').next().unwrap_or("").to_owned();
        match codebooks.iter_mut().find(|c| c.0 == k) {
            Some(c) => c.1 += 1,
            None => codebooks.push((k, 1)),
        }
    }
    let mut media: Vec<(String, J)> = vec![];
    let (mut bytes_out, mut missing) = (0u64, 0usize);
    for (&m, s) in &sources {
        let ogg = ogg_dir.join(format!("{m}.ogg"));
        if ogg.is_file() {
            let info = OggInfo::read(&ogg).with_context(|| format!("reading {}", ogg.display()))?;
            bytes_out += info.bytes;
            let dur = if info.rate > 0 { round(info.samples as f64 * 1000.0 / f64::from(info.rate), 3) } else { 0.0 };
            media.push((
                m.to_string(),
                Obj::new()
                    .put("file", format!("music/{m}.ogg"))
                    .put("rate", info.rate)
                    .put("channels", info.channels)
                    .put("samples", info.samples)
                    .put("duration_ms", dur)
                    .put("bytes", info.bytes)
                    .put("stream", s.stream)
                    .j(),
            ));
        } else {
            missing += 1;
            let err = failed.get(&m).cloned().unwrap_or_else(|| "not converted (--limit)".into());
            media.push((m.to_string(), Obj::new().put("error", err).j()));
        }
    }

    // ------------------------------------------------ graph
    progress("writing the music graph", 0, 1);
    let mut sorted: Vec<&(u32, B)> = objs.iter().collect();
    sorted.sort_by_key(|o| o.0);
    let mut nodes = vec![];
    for (id, o) in sorted {
        let id = *id;
        match o {
            B::Segment(m, dur, markers) => {
                let entry = markers.iter().find(|k| k.id == ENTRY_CUE).map_or(0.0, |k| k.pos_ms);
                let exit = markers.iter().find(|k| k.id == EXIT_CUE).map_or(*dur, |k| k.pos_ms);
                let mk: Vec<J> = markers
                    .iter()
                    .map(|k| Obj::new().put("id", k.id).put("pos_ms", k.pos_ms).opt("name", (!k.name.is_empty()).then(|| k.name.clone())).j())
                    .collect();
                let extra = vec![
                    ("duration_ms".into(), J::F64(*dur)),
                    ("entry_ms".into(), J::F64(entry)),
                    ("exit_ms".into(), J::F64(exit)),
                    ("markers".into(), J::A(mk)),
                ];
                nodes.push(common(m, id, "segment", name(id), extra));
            }
            B::RanSeq(m, pl) => {
                let root = if pl.is_empty() { J::Null } else { playlist_tree(pl, &mut 0) };
                nodes.push(common(m, id, "playlist", name(id), vec![("playlist".into(), root)]));
            }
            B::Switch(m, s) => {
                let paths: Vec<J> = s.paths().into_iter().map(|p| Obj::new().put("keys", p.keys).put("node", p.node).put("weight", p.weight).j()).collect();
                let extra = vec![
                    ("groups".into(), J::from(s.groups.clone())),
                    ("group_types".into(), J::A(s.group_types.iter().map(|t| J::from(kind_name(*t))).collect())),
                    ("mode".into(), J::from(if s.mode == 1 { "weighted" } else { "best_match" })),
                    ("continue_playback".into(), J::Bool(s.continue_playback)),
                    ("paths".into(), J::A(paths)),
                ];
                nodes.push(common(m, id, "switch", name(id), extra));
            }
            B::Track(t) => {
                let clips: Vec<J> = t
                    .clips
                    .iter()
                    .map(|c| {
                        Obj::new()
                            .put("subtrack", c.sub_track)
                            .put("media", c.media)
                            .put("play_at_ms", c.play_at_ms)
                            .put("begin_trim_ms", c.begin_trim_ms)
                            .put("end_trim_ms", c.end_trim_ms)
                            .put("src_duration_ms", c.src_duration_ms)
                            .j()
                    })
                    .collect();
                let tt = match t.track_type {
                    1 => "random",
                    2 => "sequence",
                    3 => "switch",
                    _ => "normal",
                };
                let sw = t.switch.as_ref().map(|s| {
                    Obj::new().put("group", s.group).put("group_type", kind_name(s.group_type)).put("default", s.default).put("assoc", s.assoc.clone()).j()
                });
                nodes.push(
                    Obj::new()
                        .put("id", id)
                        .put("kind", "track")
                        .put("parent", t.base.parent)
                        .put("volume_db", t.base.prop(0))
                        .put("track_type", tt)
                        .put("subtracks", t.sub_tracks)
                        .put("clips", J::A(clips))
                        .put("automation", (t.automation_count > 0).then_some(t.automation_count))
                        .put("switch", sw)
                        .put("lookahead_ms", t.lookahead_ms)
                        .put("rtpcs", (!t.base.rtpcs.is_empty()).then(|| rtpcs_json(&t.base.rtpcs)))
                        .j(),
                );
            }
            _ => {}
        }
    }
    let mut roots: Vec<u32> = music
        .iter()
        .filter(|(_, o)| {
            let p = o.music().unwrap().base.parent;
            p == 0 || bank.get(p).is_none()
        })
        .map(|(i, _)| *i)
        .collect();
    roots.sort();
    let mut name_list: Vec<(&u32, &String)> = nm.iter().collect();
    name_list.sort_by_key(|kv| *kv.0);
    let mut gids: Vec<u32> = group_values.keys().copied().collect();
    gids.sort();
    let mut ev_sorted = events.clone();
    ev_sorted.sort_by_key(|e| e.0);
    let graph = Obj::new()
        .put("format", 1u32)
        .put("bank", Obj::new().put("path", BANK_PATH).put("id", bank.bank_id).put("version", bank.version).put("bytes", bytes.len()).j())
        .put("roots", roots.clone())
        .put("names", J::O(name_list.iter().map(|(k, v)| (k.to_string(), J::S((*v).clone()))).collect()))
        .put(
            "state_groups",
            J::A(
                gids.iter()
                    .map(|g| {
                        Obj::new()
                            .put("id", *g)
                            .opt("name", name(*g).cloned())
                            .put("kind", group_kind[g])
                            .put("values", group_values[g].iter().copied().collect::<Vec<u32>>())
                            .j()
                    })
                    .collect(),
            ),
        )
        .put(
            "events",
            J::A(
                ev_sorted
                    .iter()
                    .map(|(id, acts)| {
                        Obj::new()
                            .put("id", *id)
                            .opt("name", name(*id).cloned())
                            .put("actions", J::A(acts.iter().filter_map(|a| action_by_id.get(a)).map(|a| action_json(a)).collect()))
                            .j()
                    })
                    .collect(),
            ),
        )
        .put("nodes", J::A(nodes))
        .put("media", J::O(media))
        .j();

    // ------------------------------------------------ names report
    let mut used_in: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    let mut use_id = |id: u32, wh: String| {
        if id == 0 || nm.contains_key(&id) {
            return;
        }
        let l = used_in.entry(id).or_default();
        if l.len() < 6 {
            l.push(wh);
        }
    };
    let label = |id: u32| name(id).cloned().unwrap_or_else(|| id.to_string());
    for (sid, o) in &music {
        if let B::Switch(_, s) = o {
            for p in s.paths() {
                for lvl in 0..s.groups.len() {
                    use_id(p.keys[lvl], format!("switch {sid} {} -> {}", label(s.groups[lvl]), p.node));
                }
            }
        }
    }
    for (eid, acts) in &events {
        for a in acts.iter().filter_map(|a| action_by_id.get(a)) {
            if a.group != 0 {
                use_id(a.value, format!("event {} sets {}", label(*eid), label(a.group)));
            }
        }
    }
    let how_count = |h: &str| recovered.how.values().filter(|v| **v == h).count();
    let mut combo: Vec<(u32, &String)> = recovered.how.iter().filter(|kv| *kv.1 == "combo").map(|kv| (*kv.0, &nm[kv.0])).collect();
    combo.sort_by_key(|c| c.0);
    let mut alts: Vec<(&u32, &Vec<String>)> = recovered.alternates.iter().collect();
    alts.sort_by_key(|a| *a.0);
    let mut by_group: Vec<u32> = group_order.clone();
    by_group.sort_by(|a, b| group_values[b].len().cmp(&group_values[a].len())); // stable, like OrderByDescending
    let mut unnamed_events: Vec<u32> = event_ids.iter().copied().filter(|e| !nm.contains_key(e)).collect();
    unnamed_events.sort();
    let coverage_core = |o: Obj| {
        o.put("events", cov_json(cov(&mut event_ids.iter().copied())))
            .put("state_groups", cov_json(cov(&mut group_values.keys().copied())))
            .put("state_values", cov_json(cov(&mut value_ids.iter().copied())))
            .put("triggers", cov_json(cov(&mut triggers.iter().copied())))
            .put("rtpcs", cov_json(cov(&mut rtpcs.iter().copied())))
    };
    let report = Obj::new()
        .put(
            "dictionary",
            Obj::new()
                .put("words", dict.words.len())
                .put("sources", J::O(dict.source_counts.iter().map(|(k, n)| (k.clone(), J::from(*n))).collect()))
                .put("game_db", db_used.then(|| db_path.display().to_string()))
                .j(),
        )
        .put("candidates_hashed", recovered.candidates)
        .put("expected_chance_collisions", round(recovered.expected_false, 1))
        .put("matched", Obj::new().put("exact", how_count("exact")).put("combo", how_count("combo")).j())
        .put("combo_names", J::O(combo.iter().map(|(k, v)| (k.to_string(), J::S((*v).clone()))).collect()))
        .put("alternates", J::O(alts.iter().map(|(k, v)| (k.to_string(), J::from((*v).clone()))).collect()))
        .put(
            "coverage",
            coverage_core(Obj::new())
                .put(
                    "by_group",
                    J::A(
                        by_group
                            .iter()
                            .map(|g| {
                                Obj::new()
                                    .put("group", *g)
                                    .opt("name", name(*g).cloned())
                                    .put("named", group_values[g].iter().filter(|v| nm.contains_key(v)).count())
                                    .put("values", group_values[g].len())
                                    .j()
                            })
                            .collect(),
                    ),
                )
                .j(),
        )
        .put(
            "unnamed_groups",
            J::A(
                group_order
                    .iter()
                    .filter(|g| !nm.contains_key(g))
                    .map(|g| Obj::new().put("id", *g).put("values", group_values[g].iter().map(|v| label(*v)).take(12).collect::<Vec<_>>()).j())
                    .collect(),
            ),
        )
        .put("unnamed_values", J::O(used_in.iter().map(|(k, v)| (k.to_string(), J::from(v.clone()))).collect()))
        .put("unnamed_events", unnamed_events)
        .j();
    write_atomic(&out_dir.join("music_names.json"), json::to_string(&report).as_bytes())?;
    // Last: its presence marks a finished export.
    write_atomic(&out_dir.join(GRAPH_FILE), json::to_string(&graph).as_bytes())?;

    let segment_ms: f64 = music.iter().filter_map(|(_, o)| if let B::Segment(_, d, _) = o { Some(*d) } else { None }).sum();
    let ok = bank.errors.is_empty() && failed.is_empty();
    let seconds = t0.elapsed().as_secs_f64();
    let mut census: Vec<(&u8, &usize)> = bank.census.iter().collect();
    census.sort_by_key(|c| *c.0);
    let count = |f: fn(&B) -> bool| music.iter().filter(|(_, o)| f(*o)).count();
    let summary = Obj::new()
        .put("ok", ok)
        .put("out_dir", out_dir.display().to_string())
        .put(
            "bank",
            Obj::new()
                .put("id", bank.bank_id)
                .put("version", bank.version)
                .put("census", J::O(census.iter().map(|(k, v)| (k.to_string(), J::from(**v))).collect()))
                .j(),
        )
        .put(
            "nodes",
            Obj::new()
                .put("switches", count(|o| matches!(o, B::Switch(..))))
                .put("playlists", count(|o| matches!(o, B::RanSeq(..))))
                .put("segments", count(|o| matches!(o, B::Segment(..))))
                .put("tracks", tracks.len())
                .put("events", events.len())
                .put("roots", roots)
                .j(),
        )
        .put(
            "media",
            Obj::new()
                .put("referenced", sources.len())
                .put("converted", converted.load(Ordering::Relaxed))
                .put("failed", failed.len())
                .put("missing", missing)
                .put("codebooks", J::O(codebooks.iter().map(|(k, n)| (k.clone(), J::from(*n))).collect()))
                .put("wem_mib", round(bytes_in.load(Ordering::Relaxed) as f64 / 1048576.0, 1))
                .put("ogg_mib", round(bytes_out as f64 / 1048576.0, 1))
                .j(),
        )
        .put("names", coverage_core(Obj::new()).j())
        .put("segment_hours", round(segment_ms / 3600000.0, 2))
        .put("seconds", round(seconds, 1))
        .j();
    for (id, err) in failed.iter().take(20) {
        log(format!("music: media {id}: {err}"));
    }
    Ok(Summary {
        ok,
        converted: converted.load(Ordering::Relaxed),
        failed: failed.len(),
        missing,
        media: sources.len(),
        ogg_bytes: bytes_out,
        seconds,
        json: summary,
    })
}

/// `<cache>\<build>\music` for an install.
pub fn default_dir(install: &crate::locate::Install) -> Result<PathBuf> {
    Ok(crate::locate::cache_dir(&install.build_id)?.join("music"))
}

/// True once an export has finished in `dir`.
pub fn is_ready(dir: &Path) -> bool {
    dir.join(GRAPH_FILE).is_file()
}

/// The player-facing entry point: if `<cache>\<build>\music` has no finished graph, builds it
/// (and its media) from the install, resuming any earlier partial run. Returns the folder.
/// `threads` = conversion threads (0 = [`Options::default`]: half the cores, at most 8).
/// About 15 s and 2.6 GB for HL's 1,094 music files on 8 threads.
pub fn ensure(install: &crate::locate::Install, threads: usize, progress: Progress, log: &(dyn Fn(String) + Sync)) -> Result<PathBuf> {
    let dir = default_dir(install)?;
    if is_ready(&dir) {
        return Ok(dir);
    }
    // Name recovery reads the game DB from the cache; extract it first if this cache has none yet.
    if let Err(e) = crate::gamedb::GameDb::open(install) {
        log(format!("music: game db unavailable ({e:#}); names from file paths only"));
    }
    let mut opts = Options::default();
    if threads > 0 {
        opts.threads = threads;
    }
    let s = export(&install.paks_dir, &dir, &opts, progress, log)?;
    log(format!(
        "music: exported {} media ({} converted, {} failed, {:.0} MB) in {:.0} s",
        s.media,
        s.converted,
        s.failed,
        s.ogg_bytes as f64 / 1e6,
        s.seconds
    ));
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compares two JSON trees; records differing paths.
    fn diff(a: &serde_json::Value, b: &serde_json::Value, path: String, out: &mut Vec<String>) {
        use serde_json::Value as V;
        match (a, b) {
            (V::Object(x), V::Object(y)) => {
                for (k, va) in x {
                    match y.get(k) {
                        Some(vb) => diff(va, vb, format!("{path}.{k}"), out),
                        None => out.push(format!("{path}.{k}: only in ours")),
                    }
                }
                for k in y.keys().filter(|k| !x.contains_key(*k)) {
                    out.push(format!("{path}.{k}: only in reference"));
                }
            }
            (V::Array(x), V::Array(y)) if x.len() == y.len() => {
                for (i, (va, vb)) in x.iter().zip(y).enumerate() {
                    diff(va, vb, format!("{path}[{i}]"), out);
                }
            }
            (V::Number(x), V::Number(y)) if x.as_f64() == y.as_f64() => {}
            _ if a == b => {}
            _ => out.push(format!("{path}: ours {a} vs reference {b}")),
        }
    }

    /// The native export against an hlconv-written cache (read only). Opt-in:
    /// `OPENHL_MUSIC_TEST_OUT=<scratch dir>` (never the real cache), optional
    /// `OPENHL_MUSIC_REF=<hlconv music dir>` (default `%LOCALAPPDATA%\OpenHL\cache\<build>\music`),
    /// `OPENHL_MUSIC_TEST_LIMIT=<n>` (convert at most n media).
    #[test]
    #[ignore]
    fn matches_hlconv_reference() {
        let Some(out) = std::env::var_os("OPENHL_MUSIC_TEST_OUT").map(PathBuf::from) else {
            eprintln!("set OPENHL_MUSIC_TEST_OUT to a scratch folder");
            return;
        };
        let install = crate::locate::find_install().unwrap();
        let reference = std::env::var_os("OPENHL_MUSIC_REF").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("OpenHL").join("cache").join(&install.build_id).join("music")
        });
        assert!(!out.starts_with(&reference) && !reference.starts_with(&out), "the test output must not be the reference folder");
        let mut opts = Options { game_db: Some(reference.parent().unwrap().join("PhoenixGameData.sqlite")), ..Options::default() };
        if let Some(n) = std::env::var("OPENHL_MUSIC_TEST_LIMIT").ok().and_then(|s| s.parse().ok()) {
            opts.limit = n;
        }
        if let Some(n) = std::env::var("OPENHL_MUSIC_TEST_THREADS").ok().and_then(|s| s.parse().ok()) {
            opts.threads = n;
        }
        let last = Mutex::new(Instant::now());
        let progress = |what: &str, d: usize, n: usize| {
            let mut l = last.lock().unwrap();
            if l.elapsed().as_secs_f32() > 10.0 || d == n {
                *l = Instant::now();
                eprintln!("  {what} {d}/{n}");
            }
        };
        let s = export(&install.paks_dir, &out, &opts, &progress, &|l| eprintln!("{l}")).unwrap();
        eprintln!("{}", json::to_string(&s.json));
        let ours = std::fs::read(out.join(GRAPH_FILE)).unwrap();
        let theirs = std::fs::read(reference.join(GRAPH_FILE)).unwrap();
        if ours == theirs {
            eprintln!("music_graph.json: BYTE-IDENTICAL ({} bytes)", ours.len());
            return;
        }
        let a: serde_json::Value = serde_json::from_slice(&ours).unwrap();
        let b: serde_json::Value = serde_json::from_slice(&theirs).unwrap();
        let mut d = vec![];
        diff(&a, &b, String::new(), &mut d);
        // Name differences that are case only (hlconv's pick among case variants follows its
        // container enumeration order) are reported separately.
        let (case_only, rest): (Vec<_>, Vec<_>) = d.into_iter().partition(|l| {
            l.split_once(": ours ").and_then(|(_, r)| r.split_once(" vs reference ")).is_some_and(|(x, y)| x != y && x.eq_ignore_ascii_case(y))
        });
        eprintln!("music_graph.json: {} vs {} bytes; {} case-only name differences, {} other differences", ours.len(), theirs.len(), case_only.len(), rest.len());
        for l in case_only.iter().take(40) {
            eprintln!("  case: {l}");
        }
        for l in rest.iter().take(80) {
            eprintln!("  DIFF: {l}");
        }
        let media_only = rest.iter().all(|l| l.starts_with(".media.") && opts.limit != usize::MAX);
        assert!(rest.is_empty() || media_only, "{} semantic differences", rest.len());
    }
}
