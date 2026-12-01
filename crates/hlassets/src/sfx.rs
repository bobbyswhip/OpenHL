//! On-demand SFX (docs/design/sfx.md): finds a Wwise SFX/ambience/UI/spell/door bank straight in
//! the retail paks, parses it with [`crate::wwise`], and converts whatever media it needs to Ogg
//! Vorbis the first time something asks for it — cached under the per-build `rt` runtime cache
//! like every other on-demand asset ([`crate::cache`]), never through hlconv/CUE4Parse at
//! runtime. Engine-neutral (no Bevy, no kira): the client plays the returned `.ogg` paths itself.

use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};

use crate::locate::Install;
use crate::wwise::{Bank, Obj};

/// SFX/ambience/music/UI media and banks all sit flat here (no locale subfolder, unlike VO's
/// per-language layout — confirmed in docs/research/audio-music.md §1).
const MEDIA_DIR: &str = "Phoenix/Content/WwiseAudio/windows/";

/// A minimal index of the legacy (non-IoStore) retail paks, built once. All Wwise content lives
/// there (confirmed live), so this avoids mounting the full IoStore provider just for audio.
struct LegacyIndex {
    paks: Vec<PathBuf>,
    /// Lowercased mounted path -> (pak index, entry name as stored in that pak's index).
    files: HashMap<String, (usize, String)>,
}

impl LegacyIndex {
    fn build(paks_dir: &Path) -> Result<LegacyIndex> {
        let paks = crate::pak::retail_paks(paks_dir)?;
        let mut files = HashMap::new();
        for (i, p) in paks.iter().enumerate() {
            let mut r = BufReader::new(File::open(p)?);
            let pak = repak::PakBuilder::new().reader(&mut r).with_context(|| format!("pak index {}", p.display()))?;
            let mount = pak.mount_point().to_owned();
            for f in pak.files() {
                files.entry(format!("{mount}{f}").to_ascii_lowercase()).or_insert((i, f));
            }
        }
        Ok(LegacyIndex { paks, files })
    }

    fn has(&self, path: &str) -> bool {
        self.files.contains_key(&path.to_ascii_lowercase())
    }

    fn read(&self, path: &str) -> Result<Vec<u8>> {
        let key = path.to_ascii_lowercase();
        let (i, name) = self.files.get(&key).with_context(|| format!("{path} not in any retail pak"))?;
        let p = &self.paks[*i];
        let mut r = BufReader::new(File::open(p)?);
        let pak = repak::PakBuilder::new().reader(&mut r)?;
        pak.get(name, &mut r).with_context(|| format!("extracting {name} from {}", p.display()))
    }
}

pub struct LoadedBank {
    /// Full mounted path (`Phoenix/Content/WwiseAudio/windows/<name>_akb.bnk`).
    pub path: String,
    pub bank: Bank,
}

impl LoadedBank {
    /// Numeric event id -> the media ids it ultimately `Play`s, applying `states` (a Wwise
    /// state/switch group id -> value map, e.g. the current footstep surface) at any
    /// `SwitchContainer` along the way and `pick` (given a playlist length, return which index)
    /// at any `RandomSequenceContainer`.
    pub fn event_media(&self, event_id: u32, states: &HashMap<u32, u32>, pick: &mut dyn FnMut(usize) -> usize) -> Vec<u32> {
        let Some(Obj::Event(ev)) = self.bank.objects.get(&event_id) else { return vec![] };
        let mut out = vec![];
        for a in &ev.actions {
            if let Some(Obj::EventAction(ea)) = self.bank.objects.get(a) {
                // Play (high byte 0x04).
                if ea.action_type & 0xFF00 == 0x0400 {
                    self.resolve(ea.target, states, pick, &mut out, 0);
                }
            }
        }
        out
    }

    /// Same walk as [`Self::event_media`], starting directly from a container/Sound id (for
    /// banks whose object of interest has no wrapping Event — common for simple per-prop banks).
    pub fn resolve_media(&self, root: u32, states: &HashMap<u32, u32>, pick: &mut dyn FnMut(usize) -> usize) -> Vec<u32> {
        let mut out = vec![];
        self.resolve(root, states, pick, &mut out, 0);
        out
    }

    fn resolve(&self, id: u32, states: &HashMap<u32, u32>, pick: &mut dyn FnMut(usize) -> usize, out: &mut Vec<u32>, depth: u32) {
        if depth > 16 {
            return; // guards against cyclic/malformed data
        }
        match self.bank.objects.get(&id) {
            Some(Obj::Sound(s)) => out.push(s.source_id),
            Some(Obj::ActorMixer(a) | Obj::LayerContainer(a)) => {
                for &c in &a.children {
                    self.resolve(c, states, pick, out, depth + 1);
                }
            }
            Some(Obj::RandomSequenceContainer(r)) => {
                if !r.playlist.is_empty() {
                    let i = pick(r.playlist.len()) % r.playlist.len();
                    self.resolve(r.playlist[i].play_id, states, pick, out, depth + 1);
                }
            }
            Some(Obj::SwitchContainer(sw)) => {
                let value = states.get(&sw.group_id).copied().unwrap_or(sw.default_switch);
                let pkg = sw
                    .packages
                    .iter()
                    .find(|p| p.switch_id == value)
                    .or_else(|| sw.packages.iter().find(|p| p.switch_id == sw.default_switch))
                    // No state set and no usable default (the portraits murmur's switch has default 0
                    // against two packages): the first package that holds anything, not silence.
                    .or_else(|| sw.packages.iter().find(|p| !p.node_ids.is_empty()));
                if let Some(pkg) = pkg {
                    for &n in &pkg.node_ids {
                        self.resolve(n, states, pick, out, depth + 1);
                    }
                }
            }
            _ => {}
        }
    }
}

/// The parsed banks by name, least recently used dropped past a byte budget (rc93: the client's
/// ambience emitters prefetch banks by distance, so the set no longer only grows; a dropped bank a
/// caller still holds stays alive in its `Arc`, the next `bank()` parses it again).
#[derive(Default)]
struct BankLru {
    map: HashMap<String, (Arc<LoadedBank>, u64, u64)>,
    tick: u64,
    bytes: u64,
}

impl BankLru {
    fn get(&mut self, name: &str) -> Option<Arc<LoadedBank>> {
        self.tick += 1;
        let t = self.tick;
        self.map.get_mut(name).map(|e| {
            e.2 = t;
            e.0.clone()
        })
    }
    /// Inserts `name` and drops the least recently used others while over `budget` bytes (0 = no limit).
    fn insert(&mut self, name: &str, bank: Arc<LoadedBank>, size: u64, budget: u64) {
        self.tick += 1;
        if let Some(old) = self.map.insert(name.to_owned(), (bank, size, self.tick)) {
            self.bytes -= old.1;
        }
        self.bytes += size;
        while budget > 0 && self.bytes > budget && self.map.len() > 1 {
            let Some(victim) = self.map.iter().filter(|(k, _)| k.as_str() != name).min_by_key(|(_, e)| e.2).map(|(k, _)| k.clone()) else { break };
            if let Some(e) = self.map.remove(&victim) {
                self.bytes -= e.1;
            }
        }
    }
}

/// `OPENHL_SFX_BANK_CACHE_MB` (default 192; 0 = keep every parsed bank, before rc93): the parsed-bank
/// cache's budget in bank-file megabytes.
pub fn bank_cache_budget() -> u64 {
    static V: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SFX_BANK_CACHE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(192) * 1024 * 1024)
}

pub struct SfxCache {
    legacy: LegacyIndex,
    cache_dir: PathBuf,
    banks: Mutex<BankLru>,
    /// [`SfxCache::loop_region`] per media, once read.
    loops: Mutex<HashMap<u32, Option<(f64, f64)>>>,
}

impl SfxCache {
    pub fn open(install: &Install) -> Result<SfxCache> {
        // Loose SFX media sits in Oodle-compressed legacy pak entries (pakchunk0/1); harmless to
        // call even when a specific bank turns out not to need it.
        let _ = crate::oodle::load();
        let legacy = LegacyIndex::build(&install.paks_dir).context("indexing retail paks for SFX")?;
        let mut cache_dir = crate::locate::cache_dir(&install.build_id)?.join("rt").join("sfx");
        // rc86: conversions with the packet-framing check live apart from the older ones (some of
        // which are HL's low-rate layers decoded to noise, see `wwise::vorbis::packet_check_enabled`).
        if crate::wwise::vorbis::packet_check_enabled() {
            cache_dir = cache_dir.join("v2");
        }
        std::fs::create_dir_all(&cache_dir)?;
        Ok(SfxCache { legacy, cache_dir, banks: Mutex::new(BankLru::default()), loops: Mutex::new(HashMap::new()) })
    }

    /// The loop region (seconds, end exclusive) of a converted media from its `.wem`'s `smpl`
    /// chunk ([`crate::wwise::smpl_loop`]), recorded beside the cached Ogg at conversion. `None`:
    /// the whole file loops. `OPENHL_SFX_LOOP_POINTS=0`: always `None` (rc85 behaviour).
    pub fn loop_region(&self, media_id: u32) -> Option<(f64, f64)> {
        if std::env::var("OPENHL_SFX_LOOP_POINTS").is_ok_and(|v| v.trim() == "0") {
            return None;
        }
        if let Some(v) = self.loops.lock().unwrap().get(&media_id) {
            return *v;
        }
        let v = std::fs::read_to_string(self.cache_dir.join(format!("{media_id}.loop"))).ok().and_then(|s| {
            let n: Vec<f64> = s.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            (n.len() == 3 && n[2] > 0.0 && n[1] > n[0]).then(|| (n[0] / n[2], n[1] / n[2]))
        });
        // Only remembered once the Ogg exists (the sidecar is written with it).
        if self.cache_dir.join(format!("{media_id}.ogg")).exists() {
            self.loops.lock().unwrap().insert(media_id, v);
        }
        v
    }

    /// Finds and parses a bank by name (`"footsteps"`, `"footsteps_akb"`, `"footsteps_akb.bnk"`,
    /// or a full mounted path) — cached for the life of this `SfxCache`.
    pub fn bank(&self, name: &str) -> Result<Arc<LoadedBank>> {
        if let Some(b) = self.banks.lock().unwrap().get(name) {
            return Ok(b);
        }
        let path = self.resolve_bank_path(name)?;
        let bytes = self.legacy.read(&path)?;
        let bank = Bank::parse(&bytes).with_context(|| format!("parsing {path}"))?;
        if !bank.errors.is_empty() {
            eprintln!("sfx: {path}: {} object(s) failed to decode (first: {})", bank.errors.len(), bank.errors[0]);
        }
        let loaded = Arc::new(LoadedBank { path, bank });
        self.banks.lock().unwrap().insert(name, loaded.clone(), bytes.len() as u64, bank_cache_budget());
        Ok(loaded)
    }

    /// Whether `name` is parsed and cached now (no loading).
    pub fn bank_cached(&self, name: &str) -> bool {
        self.banks.lock().unwrap().map.contains_key(name)
    }

    /// (banks cached, their file bytes).
    pub fn bank_cache_stats(&self) -> (usize, u64) {
        let b = self.banks.lock().unwrap();
        (b.map.len(), b.bytes)
    }

    /// A bank's raw file bytes (research: HIRC types `Bank::parse` does not decode).
    pub fn bank_bytes(&self, name: &str) -> Result<Vec<u8>> {
        let path = self.resolve_bank_path(name)?;
        self.legacy.read(&path)
    }

    fn resolve_bank_path(&self, name: &str) -> Result<String> {
        if self.legacy.has(name) {
            return Ok(name.to_string());
        }
        let lower = name.to_ascii_lowercase();
        let stem = lower.strip_suffix(".bnk").unwrap_or(&lower);
        // "footsteps", "footsteps_akb" and "footsteps_akb.bnk" (or a full path) all resolve.
        let mut candidates = vec![format!("{stem}.bnk")];
        if !stem.ends_with("_akb") {
            candidates.push(format!("{stem}_akb.bnk"));
        }
        for want in &candidates {
            let direct = format!("{}{want}", MEDIA_DIR.to_ascii_lowercase());
            if self.legacy.has(&direct) {
                return Ok(direct);
            }
        }
        for want in &candidates {
            let suffix = format!("/{want}");
            if let Some(k) = self.legacy.files.keys().find(|k| k.ends_with(&suffix)) {
                return Ok(k.clone());
            }
        }
        bail!("no SFX bank matches {name:?}")
    }

    /// Lists every bank path under the SFX media dir whose filename contains `substring`
    /// (case-insensitive) — for the `openhl sfx --list` debug command and for bulk ambience
    /// loading by area.
    pub fn find_banks(&self, substring: &str) -> Vec<String> {
        let needle = substring.to_ascii_lowercase();
        let mut v: Vec<String> = self
            .legacy
            .files
            .keys()
            .filter(|k| k.starts_with(&MEDIA_DIR.to_ascii_lowercase()) && k.ends_with(".bnk") && k.contains(&needle))
            .cloned()
            .collect();
        v.sort();
        v
    }

    /// The event in `loaded` named `want` (case-insensitive), using the install's own
    /// `/Game/WWise/Events/**` asset paths scoped to `keyword` for name recovery
    /// ([`crate::wwise::names`]). `provider` is the caller's already-open IoStore provider (SFX
    /// itself only needs the legacy paks, so this is the one place a caller must supply one).
    pub fn find_event(&self, loaded: &LoadedBank, provider: &crate::provider::Provider, keyword: &str, want: &str) -> Option<u32> {
        let names = crate::wwise::names::scan(provider.packages(), keyword);
        loaded
            .bank
            .objects
            .iter()
            .filter(|(_, o)| matches!(o, Obj::Event(_)))
            .find_map(|(id, _)| names.get(id).filter(|n| n.eq_ignore_ascii_case(want)).map(|_| *id))
    }

    /// Legacy-pak file paths containing `substring` (case-insensitive) — research.
    pub fn find_files(&self, substring: &str) -> Vec<String> {
        let n = substring.to_ascii_lowercase();
        let mut v: Vec<String> = self.legacy.files.keys().filter(|k| k.contains(&n)).cloned().collect();
        v.sort();
        v
    }

    /// Every Wwise bank in the retail paks (mounted paths, any folder or locale).
    pub fn all_banks(&self) -> Vec<String> {
        let mut v: Vec<String> = self.legacy.files.keys().filter(|k| k.contains("/wwiseaudio/") && k.ends_with(".bnk")).cloned().collect();
        v.sort();
        v
    }

    /// Media for HL dialogue event `event` (e.g. `emote_react_pain_grunt_short`, decoded from
    /// `dialogue_events.bnk`) as spoken by the speaker whose bank is `speaker` (e.g.
    /// `dialogue_emote_goblin`): one of the event's leaves that bank holds, picked by `pick`.
    pub fn dialogue_media(&self, speaker: &LoadedBank, event: &str, pick: &mut dyn FnMut(usize) -> usize) -> Option<Vec<u32>> {
        let events = self.bank("dialogue_events").ok()?;
        let Some(Obj::DialogueEvent(d)) = events.bank.objects.get(&crate::wwise::names::fnv(event)) else { return None };
        let lines: Vec<u32> = d.leaves.iter().copied().filter(|l| speaker.bank.objects.contains_key(l)).collect();
        if lines.is_empty() {
            return None;
        }
        let line = lines[pick(lines.len()) % lines.len()];
        let media = speaker.resolve_media(line, &HashMap::new(), pick);
        (!media.is_empty()).then_some(media)
    }

    /// A locale's dialogue bank (`.../WwiseAudio/windows/<locale>/dialogue_<speaker>.bnk`,
    /// docs/design/M4c-voices.md), e.g. `dialogue_bank("en-us", "abrahamronen")`; VO keeps a
    /// per-language layout unlike SFX.
    pub fn dialogue_bank(&self, locale: &str, speaker: &str) -> Result<Arc<LoadedBank>> {
        let suffix = format!("/{}/dialogue_{}.bnk", locale.to_ascii_lowercase(), speaker.to_ascii_lowercase());
        let path = match self.legacy.files.keys().find(|k| k.ends_with(&suffix)).cloned() {
            Some(p) => p,
            None => self.family_dialogue_bank_path(locale, speaker).with_context(|| format!("no dialogue bank {suffix}"))?,
        };
        self.bank(&path)
    }

    /// HL keeps every voice of an archetype family in one bank: the dark wizards'
    /// `darkwizardmalea..d` / `darkwizardfemalea..b` lines (combat barks included) all play from
    /// `<locale>/dialogue_darkwizard.bnk`, the goblins' `goblingenerica..c` from `dialogue_goblin.bnk`.
    /// For a speaker with no bank of its own: the locale's bank whose name is the longest proper
    /// prefix (at least 4 letters) of the speaker. `OPENHL_VO_FAMILY_BANK=0` turns this off (a
    /// speaker without its own bank then has no audio, as before).
    pub fn family_dialogue_bank_path(&self, locale: &str, speaker: &str) -> Option<String> {
        if std::env::var("OPENHL_VO_FAMILY_BANK").is_ok_and(|v| v == "0") {
            return None;
        }
        let dir = format!("/{}/dialogue_", locale.to_ascii_lowercase());
        let sp = speaker.to_ascii_lowercase();
        self.legacy
            .files
            .keys()
            .filter_map(|k| {
                let name = k.rsplit_once(&dir)?.1.strip_suffix(".bnk")?;
                (name.len() >= 4 && name.len() < sp.len() && sp.starts_with(name) && !name.contains('/')).then(|| (name.len(), k.clone()))
            })
            .max_by_key(|(n, _)| *n)
            .map(|(_, k)| k)
    }

    /// A media file's `.wem` bytes: loose next to the bank (VO media sits in its locale folder
    /// beside the dialogue banks), else embedded in the bank.
    pub fn media_bytes(&self, loaded: &LoadedBank, media_id: u32) -> Result<Vec<u8>> {
        let dir = loaded.path.rsplit_once('/').map_or("", |(d, _)| d);
        let loose = format!("{dir}/{media_id}.wem");
        if self.legacy.has(&loose) {
            return self.legacy.read(&loose);
        }
        match loaded.bank.embedded_media(media_id) {
            Some(d) => Ok(d.to_vec()),
            None => bail!("media {media_id} not found loose or embedded in {}", loaded.path),
        }
    }

    /// [`Self::ogg_path`] for a dialogue bank's media (loose beside the bank), cached under
    /// `<rt>/sfx/<subdir>/` (VO: the locale).
    pub fn ogg_path_in(&self, loaded: &LoadedBank, media_id: u32, subdir: &str) -> Result<PathBuf> {
        let dir = self.cache_dir.join(subdir);
        let out = dir.join(format!("{media_id}.ogg"));
        if out.exists() {
            return Ok(out);
        }
        std::fs::create_dir_all(&dir)?;
        let wem = self.media_bytes(loaded, media_id)?;
        let (ogg, _) = crate::wwise::vorbis::to_ogg(&wem).with_context(|| format!("converting media {media_id}"))?;
        let tmp = dir.join(format!("{media_id}.ogg.tmp"));
        std::fs::write(&tmp, &ogg)?;
        std::fs::rename(&tmp, &out)?;
        Ok(out)
    }

    /// Whether `media_id` is converted already ([`SfxCache::ogg_path`] would not convert or read
    /// anything: rc93, the client's main thread asks before starting a loop).
    pub fn ogg_cached(&self, _loaded: &LoadedBank, media_id: u32) -> bool {
        self.cache_dir.join(format!("{media_id}.ogg")).exists()
    }

    /// The cached Ogg path for `media_id` (converting from its `.wem` on first use). The media
    /// is read loose if the paks have it (HL's convention for SFX, same as music), else from the
    /// bank's own embedded `DATA` chunk.
    pub fn ogg_path(&self, loaded: &LoadedBank, media_id: u32) -> Result<PathBuf> {
        let out = self.cache_dir.join(format!("{media_id}.ogg"));
        if out.exists() {
            return Ok(out);
        }
        // Loose beside the bank first (the paks mount at `../../../` or at the content dir, and the
        // media sits in the same pak as its bank's mount: ambience `Hill_Play`, `Meadow_Play`, bats ... were
        // "not found" because only the second spelling was tried), then the plain content path.
        let beside = loaded.path.rsplit_once('/').map(|(d, _)| format!("{d}/{media_id}.wem"));
        let loose = format!("{MEDIA_DIR}{media_id}.wem");
        let found = beside.iter().chain(std::iter::once(&loose)).find(|p| self.legacy.has(p)).cloned().or_else(|| {
            // Emote banks (`dialogue_emote_*`) sit in `windows/` with their media in a locale folder:
            // the English one, else any (first use only; the Ogg is cached).
            let suffix = format!("/{media_id}.wem");
            let mut hits: Vec<&String> = self.legacy.files.keys().filter(|k| k.ends_with(&suffix)).collect();
            hits.sort_by_key(|k| !k.contains("/en-us/"));
            hits.first().map(|k| (*k).clone())
        });
        let wem = if let Some(p) = found {
            self.legacy.read(&p)?
        } else if let Some(d) = loaded.bank.embedded_media(media_id) {
            d.to_vec()
        } else {
            bail!("media {media_id} not found loose or embedded in {}", loaded.path);
        };
        let (ogg, peak) = crate::wwise::vorbis::to_ogg(&wem).with_context(|| format!("converting media {media_id}"))?;
        eprintln!("sfx: converted media {media_id} ({} bytes wem -> {} bytes ogg, peak {peak:.3})", wem.len(), ogg.len());
        if let Some((start, end, rate)) = crate::wwise::smpl_loop(&wem) {
            std::fs::write(self.cache_dir.join(format!("{media_id}.loop")), format!("{start} {end} {rate}"))?;
        }
        let tmp = self.cache_dir.join(format!("{media_id}.ogg.tmp"));
        std::fs::write(&tmp, &ogg)?;
        std::fs::rename(&tmp, &out)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc93: past the byte budget the least recently used bank goes; a recent get keeps one.
    #[test]
    fn bank_cache_drops_the_least_recently_used() {
        let mk = |id: u32| Arc::new(LoadedBank { path: format!("b{id}"), bank: Bank { id, version: 141, objects: HashMap::new(), didx: HashMap::new(), data: vec![], errors: vec![], census: HashMap::new() } });
        let mut lru = BankLru::default();
        lru.insert("a", mk(1), 40, 100);
        lru.insert("b", mk(2), 40, 100);
        assert!(lru.get("a").is_some(), "a is now the most recent");
        lru.insert("c", mk(3), 40, 100);
        assert!(lru.map.contains_key("a") && lru.map.contains_key("c") && !lru.map.contains_key("b"));
        assert_eq!(lru.bytes, 80);
        // A bank bigger than the budget still stays (the one just loaded is never dropped).
        lru.insert("huge", mk(4), 500, 100);
        assert_eq!(lru.map.len(), 1);
        // Budget 0: no limit.
        let mut all = BankLru::default();
        for (i, k) in ["x", "y", "z"].iter().enumerate() {
            all.insert(k, mk(i as u32), 1000, 0);
        }
        assert_eq!(all.map.len(), 3);
    }

    /// HL's goblin pain grunt resolves to a real line and its media converts. Skipped without an install.
    #[test]
    fn goblin_pain_grunt_resolves() {
        let Ok(install) = crate::locate::find_install() else { return };
        let Ok(cache) = SfxCache::open(&install) else { return };
        let events = cache.bank("dialogue_events").expect("dialogue_events bank");
        let n = events.bank.objects.values().filter(|o| matches!(o, Obj::DialogueEvent(_))).count();
        assert!(n > 4000, "dialogue events decoded: {n} (errors {:?})", events.bank.errors.first());
        let goblin = cache.bank("dialogue_emote_goblin").expect("goblin emote bank");
        let mut k = 0usize;
        let media = cache.dialogue_media(&goblin, "emote_react_pain_grunt_short", &mut |len| {
            k += 1;
            k % len.max(1)
        });
        let media = media.expect("a goblin pain line");
        let ogg = cache.ogg_path(&goblin, media[0]).expect("media converts");
        assert!(ogg.exists());
    }

    /// The retail footstep bank's own distance rules reach the client: `Foot_Impact` resolves to a
    /// `Sound` whose actor-mixer chain carries an `Attenuation` with a real, falling dry-volume
    /// curve in UE centimetres (the 4000 cm / -65 dB object confirmed byte-for-byte in `wwise`),
    /// and the parse leaves no decode errors behind. Skipped without an install.
    #[test]
    fn footstep_attenuation_is_read_from_the_retail_bank() {
        let Ok(install) = crate::locate::find_install() else { return };
        let Ok(cache) = SfxCache::open(&install) else { return };
        let steps = cache.bank("footsteps_akb").expect("footsteps bank");
        assert!(steps.bank.errors.is_empty(), "footsteps_akb decode errors: {:?}", &steps.bank.errors[..steps.bank.errors.len().min(3)]);
        let prop = steps.bank.attenuation_prop_id().expect("some node names an Attenuation");
        let event = crate::wwise::names::fnv("Foot_Impact");
        let mut k = 0usize;
        let media = steps.event_media(event, &HashMap::new(), &mut |len| {
            k += 1;
            k % len.max(1)
        });
        assert!(!media.is_empty(), "Foot_Impact resolves to media");
        let sound = steps.bank.sound_for_media(media[0]).expect("the media's Sound object");
        let att = steps.bank.attenuation_of(sound).unwrap_or_else(|| panic!("attenuation (prop id {prop}) on the footstep chain"));
        let curve = att.volume_curve().expect("a dry-volume curve");
        assert!(curve.len() >= 2);
        let max_cm = att.max_distance_cm().unwrap();
        assert!(max_cm >= 1000.0, "max distance {max_cm} cm");
        let near = att.volume_db(100.0).unwrap();
        let far = att.volume_db(max_cm).unwrap();
        assert!(near > -3.0 && far < -60.0, "near {near} dB, far {far} dB");
        let mut last = f32::MAX;
        for i in 0..=40 {
            let v = att.volume_db(max_cm * i as f32 / 40.0).unwrap();
            assert!(v <= last + 1e-3, "volume never rises with distance");
            last = v;
        }
        assert!(att.lpf_at(max_cm).is_some_and(|l| l > 0.0), "the footstep attenuation low-passes with distance");
        eprintln!("footsteps: attenuation prop {prop}, max {max_cm} cm, {:.1} dB / LPF {:.0} at 10 m, {:.1} dB at 25 m, instances {:?}", att.volume_db(1000.0).unwrap(), att.lpf_at(1000.0).unwrap_or(0.0), att.volume_db(2500.0).unwrap(), steps.bank.max_instances_of(sound));
    }
}
