// SPDX-License-Identifier: AGPL-3.0-or-later
//! Seeded mutation loops over valid samples of every kind, under a counting allocator.
//!
//! Invariants for every input: no panic (a panic fails this test), `Ok` or a clean `Err`, peak
//! heap growth under the kind's budget, and for every accepted input: the canonical record loads
//! back and re-disarms to identical bytes. One `#[test]` so the allocator counts one thread.
//! `PACKS_MUTATIONS=<n>` raises the per-kind iteration count.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use common::*;
use packs::{Deadline, Kind, Limits, Loaded, disarm, load_canonical, manifest};

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// The crate itself forbids `unsafe`; a global allocator cannot be written without it, so the
// counting allocator lives only in this test binary.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        unsafe { System.dealloc(p, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, layout: Layout, new: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, layout, new) };
        if !q.is_null() {
            if new > layout.size() {
                let now = CURRENT.fetch_add(new - layout.size(), Ordering::Relaxed) + new - layout.size();
                PEAK.fetch_max(now, Ordering::Relaxed);
            } else {
                CURRENT.fetch_sub(layout.size() - new, Ordering::Relaxed);
            }
        }
        q
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// Peak heap growth while `f` runs.
fn peak_of<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let r = f();
    (r, PEAK.load(Ordering::Relaxed).saturating_sub(base))
}

const MIB: usize = 1 << 20;
const L: Limits = Limits::DEFAULT;

struct Stats {
    runs: usize,
    accepted: usize,
    max_peak: usize,
}

fn check_one(kind: Kind, input: &[u8], budget: usize, st: &mut Stats) {
    let (r, peak) = peak_of(|| disarm(kind, input, &L, &Deadline::none()));
    st.runs += 1;
    st.max_peak = st.max_peak.max(peak);
    assert!(peak <= budget, "{kind}: peak {peak} bytes over the {budget}-byte budget for a {}-byte input", input.len());
    if let Ok(c) = r {
        st.accepted += 1;
        let loaded = load_canonical(kind, &c.bytes, &L).unwrap_or_else(|e| panic!("{kind}: canonical record does not load: {e}"));
        match (kind, loaded) {
            (Kind::Image, Loaded::Image(_)) | (Kind::Music, Loaded::Music(_)) => {
                let again = disarm(kind, c.payload(), &L, &Deadline::none()).unwrap();
                assert_eq!(again.bytes, c.bytes, "{kind}: canonical form is not a fixed point");
            }
            (Kind::Model, Loaded::Model(m)) => assert_eq!(packs::model::encode(&m).unwrap(), c.payload()),
            (Kind::Sound, Loaded::Sound(p)) => assert_eq!(p.samples.len(), p.frames as usize * p.channels as usize),
            _ => panic!("wrong loaded kind"),
        }
        // Mutated canonical records must never panic the cache reader either.
        let mut rng = Rng::new(input.len() as u64);
        for _ in 0..4 {
            let m = mutate(&mut rng, &c.bytes);
            let _ = load_canonical(kind, &m, &L);
        }
    }
}

fn iterations() -> usize {
    std::env::var("PACKS_MUTATIONS").ok().and_then(|s| s.parse().ok()).unwrap_or(20_000)
}

fn mutation_loop(kind: Kind, seeds: &[Vec<u8>], fix: fn(&mut [u8]), budget: usize, seed: u64) -> Stats {
    let mut st = Stats { runs: 0, accepted: 0, max_peak: 0 };
    let mut rng = Rng::new(seed);
    for s in seeds {
        check_one(kind, s, budget, &mut st);
    }
    for i in 0..iterations() {
        let base = &seeds[i % seeds.len()];
        let mut m = mutate(&mut rng, base);
        // Half the time repair checksums so mutations reach the decoders.
        if i % 2 == 0 {
            fix(&mut m);
        }
        check_one(kind, &m, budget, &mut st);
    }
    st
}

fn no_fix(_: &mut [u8]) {}

#[test]
fn mutations_never_panic_and_stay_within_budget() {
    // Bombs first. A 65535 x 65535 header is refused before any pixel buffer exists.
    let tiny = png_raw(ihdr(65535, 65535, 8, 6, 0), &[], &[0; 5], &[]);
    let (r, peak) = peak_of(|| disarm(Kind::Image, &tiny, &L, &Deadline::none()));
    assert_eq!(r.unwrap_err().rule, packs::Rule::PngDimensions);
    assert!(peak < 64 << 10, "65535x65535 header allocated {peak} bytes");
    // A legal 2048 x 2048 inflate bomb (16 MiB of pixels from a few KiB) is decoded once.
    let zeros = vec![0u8; 2048 * 2048 * 4];
    let bomb = png_encode(2048, 2048, png::ColorType::Rgba, png::BitDepth::Eight, &zeros, None, None);
    drop(zeros);
    let (r, peak) = peak_of(|| disarm(Kind::Image, &bomb, &L, &Deadline::none()));
    assert!(r.is_ok());
    assert!(peak <= 64 * MIB, "2048x2048 bomb peak {peak}");
    println!("2048x2048 inflate bomb: peak {} MiB", peak / MIB);
    // The same header over one row of data fails without growing past the declared size.
    let short = png_raw(ihdr(2048, 2048, 8, 6, 0), &[], &[0u8; 8193], &[]);
    let (r, peak) = peak_of(|| disarm(Kind::Image, &short, &L, &Deadline::none()));
    assert!(r.is_err());
    assert!(peak <= 40 * MIB, "short 2048x2048 peak {peak}");
    // A Vorbis codebook bomb (200 books of 128K x 32 VQ values, ~16 MiB each in the decoder) is
    // refused by the pre-scan before the decoder allocates.
    let setup = vorbis_setup_with(&[(131072, 32, 1); 200]);
    let s = VorbisSpec::default();
    let mut rng = Rng::new(9);
    let audio: Vec<Vec<u8>> = (0..4).map(|_| vorbis_audio_packet(&mut rng, 2, 200)).collect();
    let b = vorbis_file_from(&s, &vorbis_ident(2, 22050, 8, 8), &vorbis_comment(b"x", &[]), &setup, &audio);
    let (r, peak) = peak_of(|| disarm(Kind::Sound, &b, &L, &Deadline::none()));
    assert_eq!(r.unwrap_err().rule, packs::Rule::VorbisSetup);
    assert!(peak < MIB, "codebook bomb peak {peak}");

    // Images: RGBA, palette, grey 16, interlaced.
    let images = vec![
        png_rgba(8, 8),
        png_encode(5, 3, png::ColorType::Indexed, png::BitDepth::Four, &[0x01, 0x20, 0x10, 0x12, 0x01, 0x20, 0x20, 0x12, 0x00], Some(&[1, 2, 3, 4, 5, 6, 7, 8, 9]), Some(&[0x10])),
        png_encode(3, 2, png::ColorType::Grayscale, png::BitDepth::Sixteen, &[1; 12], None, None),
        png_raw(ihdr(2, 2, 8, 6, 1), &[], &[0, 1, 2, 3, 4, 0, 5, 6, 7, 8, 0, 9, 10, 11, 12, 13, 14, 15, 16, 0, 1, 2, 3, 4, 5, 6, 7, 8], &[]),
    ];
    // A 2048 x 2048 image is 16 MiB of RGBA; decoder rows, the conversion and the encoder stay
    // within 4x that.
    let st = mutation_loop(Kind::Image, &images, png_fix_crcs, 64 * MIB, 1);
    println!("image: {} runs, {} accepted, peak {} KiB", st.runs, st.accepted, st.max_peak >> 10);

    let extra_book = {
        let s = VorbisSpec { packets: 5, ..Default::default() };
        let mut rng = Rng::new(21);
        let audio: Vec<Vec<u8>> = (0..5).map(|_| vorbis_audio_packet(&mut rng, 2, 120)).collect();
        vorbis_file_from(&s, &vorbis_ident(2, 22050, 8, 8), &vorbis_comment(b"v", &[b"A=b"]), &vorbis_setup_with(&[(16, 2, 1), (8, 1, 2)]), &audio)
    };
    let sounds = vec![
        vorbis_file(&VorbisSpec { packets: 12, per_page: 4, ..Default::default() }),
        vorbis_file(&VorbisSpec { channels: 1, packets: 6, per_page: 6, trim: 20, rate: 48000, ..Default::default() }),
        extra_book,
    ];
    // 30 s of 48 kHz stereo PCM is 5.5 MiB.
    let st = mutation_loop(Kind::Sound, &sounds, ogg_fix_crcs, 32 * MIB, 2);
    println!("sound: {} runs, {} accepted, peak {} KiB", st.runs, st.accepted, st.max_peak >> 10);
    let st = mutation_loop(Kind::Music, &sounds, ogg_fix_crcs, 32 * MIB, 3);
    println!("music: {} runs, {} accepted, peak {} KiB", st.runs, st.accepted, st.max_peak >> 10);

    let tree = {
        let mut g = textured_triangle();
        g.json["nodes"] = serde_json::json!([
            {"matrix": [1,0,0,0, 0,1,0,0, 0,0,1,0, 0,5,0,1], "children": [1, 2]},
            {"mesh": 0, "scale": [-1.0, 1.0, 1.0]},
            {"mesh": 0, "rotation": [0.0, 0.0, 0.0, 1.0], "translation": [0, 0, -3]}
        ]);
        g.json["extensionsUsed"] = serde_json::json!(["KHR_materials_unlit"]);
        g.json["materials"][0]["extensions"] = serde_json::json!({"KHR_materials_unlit": {}});
        g.build()
    };
    let models = vec![triangle().build(), textured_triangle().build(), tree];
    let st = mutation_loop(Kind::Model, &models, no_fix, 64 * MIB, 4);
    println!("model: {} runs, {} accepted, peak {} KiB", st.runs, st.accepted, st.max_peak >> 10);

    // Manifests.
    let good = br#"{"format":1,"validator":1,"id":"p","version":"1","bytes":30,"entries":[{"name":"a","kind":"model","sha256":"0101010101010101010101010101010101010101010101010101010101010101","size":10,"bounds":[[0,0,0],[1,1,1]],"collision":"box"},{"name":"b/c","kind":"sound","sha256":"0202020202020202020202020202020202020202020202020202020202020202","size":20}]}"#;
    assert!(manifest::parse(good, &L).is_ok());
    let mut rng = Rng::new(5);
    let mut accepted = 0;
    for _ in 0..iterations() {
        let m = mutate(&mut rng, good);
        let (r, peak) = peak_of(|| manifest::parse(&m, &L));
        assert!(peak <= 4 * MIB, "manifest peak {peak}");
        if let Ok(man) = r {
            accepted += 1;
            assert_eq!(manifest::parse(&man.to_json(), &L).unwrap(), man);
        }
    }
    println!("manifest: {} runs, {accepted} accepted", iterations());
}
