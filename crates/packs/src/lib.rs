// SPDX-License-Identifier: AGPL-3.0-or-later
//! OpenHL content packs: the one validator the client and the server share
//! (`docs/design/content-packs.md` §8).
//!
//! Bytes in, canonical bytes out. Every asset is parsed strictly, checked against [`Limits`] and
//! rebuilt into OpenHL's own canonical form ([`disarm`]); only those rebuilt bytes may reach the
//! GPU, the audio device or the cache. [`load_canonical`] is the strict reader for the cache.
//! No I/O, no Bevy, no `unsafe`.

#![forbid(unsafe_code)]

mod bytes;
mod crc;

pub mod audio;
pub mod canon;
#[cfg(feature = "host")]
pub mod host;
pub mod image;
pub mod limits;
pub mod manifest;
pub mod model;
pub mod ogg;
/// Generated test inputs for other crates' tests (never in a shipped build).
#[cfg(feature = "testkit")]
pub mod testkit;

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

pub use canon::{DISARM_VERSION, HEADER_LEN};
pub use limits::Limits;

/// The four asset kinds a pack may carry (§1.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Image,
    Sound,
    Music,
    Model,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Image, Kind::Sound, Kind::Music, Kind::Model];

    /// The manifest spelling (`"image"`, ...).
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Image => "image",
            Kind::Sound => "sound",
            Kind::Music => "music",
            Kind::Model => "model",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// The byte in the canonical record header.
    pub fn code(self) -> u8 {
        match self {
            Kind::Image => 1,
            Kind::Sound => 2,
            Kind::Music => 3,
            Kind::Model => 4,
        }
    }

    pub fn from_code(c: u8) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.code() == c)
    }

    /// The client cache's file extension for this kind's canonical record (§3.3).
    pub fn cache_ext(self) -> &'static str {
        match self {
            Kind::Image => "ohli",
            Kind::Sound => "ohls",
            Kind::Music => "ogg",
            Kind::Model => "ohlm",
        }
    }

    /// The largest original file of this kind.
    pub fn file_max(self, limits: &Limits) -> u64 {
        match self {
            Kind::Image => limits.image_file_max,
            Kind::Sound => limits.sound_file_max,
            Kind::Music => limits.music_file_max,
            Kind::Model => limits.model_file_max,
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

macro_rules! rules {
    ($($(#[$m:meta])* $v:ident = $id:literal,)*) => {
        /// Why an asset or a manifest was rejected. `id()` is stable: logs, tests and hosts may
        /// match on it.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum Rule { $($(#[$m])* $v,)* }

        impl Rule {
            pub const ALL: &'static [Rule] = &[$(Rule::$v,)*];

            pub fn id(self) -> &'static str {
                match self { $(Rule::$v => $id,)* }
            }
        }
    };
}

rules! {
    /// The original file is larger than its kind allows.
    FileTooLarge = "file.too-large",
    /// The file ends inside a structure.
    Truncated = "file.truncated",
    /// Bytes after the format's last structure (polyglots, appended archives).
    TrailingBytes = "file.trailing-bytes",
    /// The caller's deadline passed or it cancelled the run.
    Deadline = "deadline",
    /// A decoder panicked (caught by [`validate_with_panic_guard`]).
    Panic = "panic",
    /// A canonical record's header or layout is wrong (cache read path).
    CanonicalHeader = "canonical.header",
    PngSignature = "png.signature",
    PngChunk = "png.chunk",
    PngCrc = "png.crc",
    PngHeader = "png.header",
    PngDimensions = "png.dimensions",
    PngApng = "png.apng",
    PngCriticalChunk = "png.critical-chunk",
    PngDecode = "png.decode",
    OggPage = "ogg.page",
    OggCrc = "ogg.crc",
    OggStream = "ogg.stream",
    OggNotVorbis = "ogg.not-vorbis",
    OggPacketSize = "ogg.packet-size",
    VorbisHeader = "vorbis.header",
    VorbisChannels = "vorbis.channels",
    VorbisSampleRate = "vorbis.sample-rate",
    VorbisBlocksize = "vorbis.blocksize",
    VorbisSetup = "vorbis.setup",
    VorbisDecode = "vorbis.decode",
    VorbisGranule = "vorbis.granule",
    AudioDuration = "audio.duration",
    GlbHeader = "glb.header",
    GlbChunk = "glb.chunk",
    GltfJson = "gltf.json",
    GltfExtension = "gltf.extension",
    GltfUri = "gltf.uri",
    GltfUnsupported = "gltf.unsupported",
    GltfLimit = "gltf.limit",
    GltfIndex = "gltf.index",
    GltfAccessor = "gltf.accessor",
    GltfBufferView = "gltf.buffer-view",
    GltfAttribute = "gltf.attribute",
    GltfValue = "gltf.value",
    GltfNode = "gltf.node",
    GltfImage = "gltf.image",
    GltfMaterial = "gltf.material",
    ManifestJson = "manifest.json",
    ManifestField = "manifest.field",
    ManifestId = "manifest.id",
    ManifestName = "manifest.name",
    ManifestOrder = "manifest.order",
    ManifestHash = "manifest.hash",
    ManifestSize = "manifest.size",
    ManifestLimit = "manifest.limit",
    /// A host file path breaks the folder rules (`host` feature).
    PackPath = "pack.path",
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// A rejection: the stable rule and one plain sentence a host can act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reject {
    pub rule: Rule,
    pub detail: String,
}

impl Reject {
    pub fn new(rule: Rule, detail: impl Into<String>) -> Reject {
        Reject { rule, detail: detail.into() }
    }
}

impl fmt::Display for Reject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} [{}]", self.detail, self.rule.id())
    }
}

impl std::error::Error for Reject {}

pub(crate) fn reject<T>(rule: Rule, detail: impl Into<String>) -> Result<T, Reject> {
    Err(Reject::new(rule, detail))
}

/// A cooperative deadline the validators poll inside their loops. A run past it, or after the
/// cancel flag is set, is rejected with [`Rule::Deadline`].
#[derive(Clone, Debug, Default)]
pub struct Deadline {
    at: Option<Instant>,
    cancel: Option<Arc<AtomicBool>>,
}

impl Deadline {
    /// No deadline (tests, tools).
    pub fn none() -> Deadline {
        Deadline::default()
    }

    /// Expires `budget` from now (callers use `limits.asset_deadline`).
    pub fn after(budget: Duration) -> Deadline {
        Deadline { at: Instant::now().checked_add(budget), cancel: None }
    }

    /// Also stops when `flag` becomes true (e.g. the player left the loading screen).
    pub fn with_cancel(mut self, flag: Arc<AtomicBool>) -> Deadline {
        self.cancel = Some(flag);
        self
    }

    pub fn check(&self) -> Result<(), Reject> {
        if let Some(flag) = &self.cancel
            && flag.load(Ordering::Relaxed)
        {
            return reject(Rule::Deadline, "validation was cancelled");
        }
        if let Some(at) = self.at
            && Instant::now() >= at
        {
            return reject(Rule::Deadline, "validation took longer than its time budget");
        }
        Ok(())
    }
}

/// Facts about a disarmed asset, for `pack check`, the manifest and logs.
#[derive(Clone, Debug, PartialEq)]
pub enum Info {
    Image { width: u32, height: u32 },
    Sound { rate: u32, channels: u8, frames: u32 },
    Music { rate: u32, channels: u8, frames: u64 },
    Model {
        vertices: u32,
        triangles: u32,
        primitives: u32,
        materials: u32,
        images: u32,
        bounds: [[f32; 3]; 2],
        /// Extensions listed in `extensionsUsed` that were ignored (`pack check` prints a warn line).
        ignored_extensions: Vec<String>,
    },
}

impl Info {
    /// Seconds of audio, for sounds and music.
    pub fn duration_secs(&self) -> Option<f64> {
        match *self {
            Info::Sound { rate, frames, .. } => Some(f64::from(frames) / f64::from(rate)),
            Info::Music { rate, frames, .. } => Some(frames as f64 / f64::from(rate)),
            _ => None,
        }
    }
}

/// A disarmed asset: the canonical record (16-byte header + payload, what the cache stores).
#[derive(Clone, Debug, PartialEq)]
pub struct Canonical {
    pub kind: Kind,
    pub bytes: Vec<u8>,
    pub info: Info,
}

impl Canonical {
    /// The payload after the record header: a PNG for images, raw PCM for sounds, an Ogg Vorbis
    /// stream for music, `OHLM` for models.
    pub fn payload(&self) -> &[u8] {
        self.bytes.get(HEADER_LEN..).unwrap_or(&[])
    }
}

/// A canonical record read back from the cache, ready for the engine.
#[derive(Clone, Debug, PartialEq)]
pub enum Loaded {
    Image(image::Rgba8),
    Sound(audio::Pcm),
    Music(audio::MusicStream),
    Model(model::Model),
}

/// The whole pipeline for one original file: parse strictly, check every limit, rebuild into the
/// canonical record. Pure: no I/O, no globals.
pub fn disarm(kind: Kind, original: &[u8], limits: &Limits, deadline: &Deadline) -> Result<Canonical, Reject> {
    let max = kind.file_max(limits);
    if original.len() as u64 > max {
        return reject(Rule::FileTooLarge, format!("{} bytes: a {kind} file is at most {max} bytes", original.len()));
    }
    deadline.check()?;
    let (payload, info) = match kind {
        Kind::Image => image::disarm(original, limits, deadline)?,
        Kind::Sound => audio::disarm_sound(original, limits, deadline)?,
        Kind::Music => audio::disarm_music(original, limits, deadline)?,
        Kind::Model => model::disarm(original, limits, deadline)?,
    };
    Ok(Canonical { kind, bytes: canon::wrap(kind, &payload), info })
}

/// The cache read path: checks the record header (magic, [`DISARM_VERSION`], kind, length) and
/// re-checks every limit on the payload.
pub fn load_canonical(kind: Kind, record: &[u8], limits: &Limits) -> Result<Loaded, Reject> {
    let payload = canon::unwrap(kind, record)?;
    match kind {
        Kind::Image => image::load_canonical(payload, limits).map(Loaded::Image),
        Kind::Sound => audio::load_sound(payload, limits).map(Loaded::Sound),
        Kind::Music => audio::load_music(payload, limits).map(Loaded::Music),
        Kind::Model => model::load_canonical(payload, limits).map(Loaded::Model),
    }
}

/// Runs `f` and turns a panic into a [`Rule::Panic`] rejection. Callers wrap every
/// [`disarm`] / [`load_canonical`] / [`manifest::parse`] call in it (the release build unwinds).
/// A stack overflow or an allocation failure still aborts; the validators prevent both with
/// iterative walks, depth caps and size checks before every allocation.
pub fn validate_with_panic_guard<T>(f: impl FnOnce() -> Result<T, Reject>) -> Result<T, Reject> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(payload) => {
            let msg = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_owned());
            reject(Rule::Panic, format!("the validator panicked: {msg}"))
        }
    }
}

/// SHA-256 of `bytes` (manifest hashes, cache keys).
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Lowercase hex, as the manifest and the blob URLs spell hashes.
pub fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(char::from(HEX[usize::from(b >> 4)]));
        s.push(char::from(HEX[usize::from(b & 15)]));
    }
    s
}

/// Parses 64 lowercase hex characters (uppercase is rejected: one spelling per hash).
pub fn parse_sha256_hex(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return None;
    }
    let nib = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = (nib(*b.get(2 * i)?)? << 4) | nib(*b.get(2 * i + 1)?)?;
    }
    Some(out)
}

/// The client cache key (§3.3): SHA-256 of `"openhl-pack" ‖ DISARM_VERSION (LE) ‖ kind ‖
/// original_sha256`. Server strings never name a cache file.
pub fn cache_key(kind: Kind, original_sha256: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"openhl-pack");
    h.update(DISARM_VERSION.to_le_bytes());
    h.update([kind.code()]);
    h.update(original_sha256);
    h.finalize().into()
}
