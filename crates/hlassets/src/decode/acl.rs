//! ACL (Animation Compression Library 2.1, MIT) decompression through the native bridge
//! (native/acl_bridge.cpp, built by build.rs). Hogwarts Legacy compresses its skeletal
//! animations with UE's ACL plugin (`FACLCompressedAnimData`); the buffer is ACL's own
//! `compressed_tracks`, which this decodes at every sample.

use anyhow::{Result, bail, ensure};

unsafe extern "C" {
    fn openhl_acl_check(buf: *const u8, len: u32) -> i32;
    fn openhl_acl_info(buf: *const u8, track_type: *mut u32, num_tracks: *mut u32, num_samples: *mut u32, sample_rate: *mut f32, duration: *mut f32, version: *mut u32, default_scale: *mut i32);
    fn openhl_acl_set_default_scale(buf: *mut u8, scale: u32);
    fn openhl_acl_decode_pose(buf: *const u8, bind: *const f32, out: *mut f32);
    fn openhl_acl_decode_floats(buf: *const u8, out: *mut f32);
}

/// `acl::compressed_tracks_version16::v02_01_99` (first version storing the default scale).
const VERSION_WITH_DEFAULT_SCALE: u32 = 8;
/// `acl::track_type8::qvvf` / `float1f`.
pub const TRACK_QVVF: u32 = 12;
pub const TRACK_FLOAT1: u32 = 0;

/// One bone-local transform: rotation (x, y, z, w), translation, scale (UE space, cm).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
#[repr(C)]
pub struct Xform {
    pub rot: [f32; 4],
    pub trans: [f32; 3],
    pub scale: [f32; 3],
}

impl Xform {
    pub const IDENTITY: Xform = Xform { rot: [0.0, 0.0, 0.0, 1.0], trans: [0.0; 3], scale: [1.0; 3] };
}

#[derive(Clone, Debug)]
pub struct Info {
    pub track_type: u32,
    pub num_tracks: usize,
    pub num_samples: usize,
    pub sample_rate: f32,
    pub duration: f32,
    pub version: u32,
    pub default_scale: i32,
}

/// A compressed-tracks buffer copied to 16-byte alignment (ACL's requirement).
pub struct Tracks {
    words: Vec<u128>,
    len: usize,
    pub info: Info,
}

impl Tracks {
    pub fn new(bytes: &[u8]) -> Result<Tracks> {
        ensure!(bytes.len() >= 32, "ACL buffer too small ({} bytes)", bytes.len());
        let mut words = vec![0u128; bytes.len().div_ceil(16)];
        // SAFETY: `words` spans at least `bytes.len()` bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), words.as_mut_ptr().cast::<u8>(), bytes.len()) };
        let mut t = Tracks { words, len: bytes.len(), info: Info { track_type: 0, num_tracks: 0, num_samples: 0, sample_rate: 0.0, duration: 0.0, version: 0, default_scale: -1 } };
        // SAFETY: aligned buffer of `len` bytes; the bridge only reads within the stream's own size, which it checks.
        let rc = unsafe { openhl_acl_check(t.ptr(), t.len as u32) };
        if rc != 0 {
            bail!("invalid ACL compressed tracks (check {rc})");
        }
        let (mut ty, mut nt, mut ns, mut sr, mut d, mut v, mut ds) = (0u32, 0u32, 0u32, 0f32, 0f32, 0u32, 0i32);
        // SAFETY: validated buffer; out-pointers are locals.
        unsafe { openhl_acl_info(t.ptr(), &mut ty, &mut nt, &mut ns, &mut sr, &mut d, &mut v, &mut ds) };
        t.info = Info { track_type: ty, num_tracks: nt as usize, num_samples: ns as usize, sample_rate: sr, duration: d, version: v, default_scale: ds };
        Ok(t)
    }

    fn ptr(&self) -> *const u8 {
        self.words.as_ptr().cast()
    }

    /// ACL 2.0 streams don't record the default scale; UE's plugin used 1, or 0 for additive clips.
    pub fn fix_default_scale(&mut self, additive: bool) {
        if self.info.track_type == TRACK_QVVF && self.info.version < VERSION_WITH_DEFAULT_SCALE {
            let s = u32::from(!additive);
            // SAFETY: validated qvvf buffer; the header lies within it.
            unsafe { openhl_acl_set_default_scale(self.words.as_mut_ptr().cast(), s) };
            self.info.default_scale = s as i32;
        }
    }

    /// Every transform track at every sample (`[track][sample]`); `bind` gives each track's
    /// default (bind pose) values for sub-tracks the stream doesn't store.
    pub fn decode_pose(&self, bind: &[Xform]) -> Result<Vec<Vec<Xform>>> {
        let (nt, ns) = (self.info.num_tracks, self.info.num_samples);
        ensure!(self.info.track_type == TRACK_QVVF, "not a transform track stream (type {})", self.info.track_type);
        ensure!(bind.len() == nt, "bind pose has {} tracks, stream {nt}", bind.len());
        let mut out = vec![Xform::IDENTITY; nt * ns];
        // SAFETY: `bind` holds nt records and `out` nt*ns records of 10 floats (repr(C) Xform).
        unsafe { openhl_acl_decode_pose(self.ptr(), bind.as_ptr().cast(), out.as_mut_ptr().cast()) };
        Ok(out.chunks(ns.max(1)).map(<[Xform]>::to_vec).take(nt).collect())
    }

    /// Every scalar track at every sample (`[track][sample]`).
    pub fn decode_floats(&self) -> Result<Vec<Vec<f32>>> {
        let (nt, ns) = (self.info.num_tracks, self.info.num_samples);
        ensure!(self.info.track_type == TRACK_FLOAT1, "not a float1 track stream (type {})", self.info.track_type);
        let mut out = vec![0f32; nt * ns];
        // SAFETY: `out` holds nt*ns floats.
        unsafe { openhl_acl_decode_floats(self.ptr(), out.as_mut_ptr()) };
        Ok(out.chunks(ns.max(1)).map(<[f32]>::to_vec).take(nt).collect())
    }
}
