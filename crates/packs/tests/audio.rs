// SPDX-License-Identifier: AGPL-3.0-or-later
mod common;

use common::*;
use packs::{Deadline, Info, Kind, Limits, Loaded, Rule, disarm, load_canonical};

const L: Limits = Limits::DEFAULT;

fn run(kind: Kind, bytes: &[u8]) -> Result<packs::Canonical, packs::Reject> {
    disarm(kind, bytes, &L, &Deadline::none())
}

fn rule(kind: Kind, bytes: &[u8]) -> Rule {
    match run(kind, bytes) {
        Ok(_) => panic!("accepted a stream that must be rejected"),
        Err(e) => e.rule,
    }
}

fn pcm(bytes: &[u8]) -> packs::audio::Pcm {
    let c = run(Kind::Sound, bytes).unwrap_or_else(|e| panic!("rejected: {e}"));
    match load_canonical(Kind::Sound, &c.bytes, &L).unwrap() {
        Loaded::Sound(p) => p,
        _ => unreachable!(),
    }
}

#[test]
fn sound_decodes_to_bounded_pcm() {
    for channels in [1u8, 2] {
        let s = VorbisSpec { channels, ..Default::default() };
        let p = pcm(&vorbis_file(&s));
        assert_eq!(p.rate, 22050);
        assert_eq!(p.channels, channels);
        assert_eq!(u64::from(p.frames), vorbis_frames(&s));
        assert_eq!(p.samples.len(), p.frames as usize * channels as usize);
        assert!(p.samples.iter().any(|&x| x != 0), "decoded audio is silent");
    }
}

#[test]
fn sound_end_trim_follows_the_final_granule() {
    let s = VorbisSpec { trim: 50, ..Default::default() };
    let p = pcm(&vorbis_file(&s));
    assert_eq!(u64::from(p.frames), vorbis_frames(&s) - 50);
    // Trimming more than the last packet holds is a lie about the stream.
    let s = VorbisSpec { trim: 200, ..Default::default() };
    assert_eq!(rule(Kind::Sound, &vorbis_file(&s)), Rule::VorbisGranule);
}

#[test]
fn every_allowed_rate_is_accepted() {
    for rate in [22050, 24000, 32000, 44100, 48000] {
        let s = VorbisSpec { rate, packets: 6, ..Default::default() };
        assert_eq!(pcm(&vorbis_file(&s)).rate, rate);
    }
}

#[test]
fn canonical_sound_reader_round_trips() {
    let c = run(Kind::Sound, &vorbis_file(&VorbisSpec::default())).unwrap();
    let Loaded::Sound(p) = load_canonical(Kind::Sound, &c.bytes, &L).unwrap() else { unreachable!() };
    let mut payload = Vec::new();
    payload.extend_from_slice(&p.rate.to_le_bytes());
    payload.push(p.channels);
    payload.extend_from_slice(&p.frames.to_le_bytes());
    for s in &p.samples {
        payload.extend_from_slice(&s.to_le_bytes());
    }
    assert_eq!(payload, c.payload());
    // Strict: one byte short, one byte long, bad rate, zero frames.
    let mut b = c.bytes.clone();
    b.pop();
    assert_eq!(load_canonical(Kind::Sound, &b, &L).unwrap_err().rule, Rule::CanonicalHeader);
    let mut short = c.payload().to_vec();
    short.pop();
    let rec = packs::canon::wrap(Kind::Sound, &short);
    assert_eq!(load_canonical(Kind::Sound, &rec, &L).unwrap_err().rule, Rule::CanonicalHeader);
    let mut bad = c.payload().to_vec();
    bad[0..4].copy_from_slice(&11025u32.to_le_bytes());
    assert_eq!(load_canonical(Kind::Sound, &packs::canon::wrap(Kind::Sound, &bad), &L).unwrap_err().rule, Rule::CanonicalHeader);
    let mut zero = c.payload().to_vec();
    zero[5..9].copy_from_slice(&0u32.to_le_bytes());
    assert_eq!(load_canonical(Kind::Sound, &packs::canon::wrap(Kind::Sound, &zero), &L).unwrap_err().rule, Rule::CanonicalHeader);
}

#[test]
fn music_is_remuxed_idempotently() {
    let s = VorbisSpec { packets: 300, per_page: 37, trim: 10, ..Default::default() };
    let src = vorbis_file(&s);
    let c = run(Kind::Music, &src).unwrap();
    assert_eq!(c.info, Info::Music { rate: 22050, channels: 2, frames: vorbis_frames(&s) - 10 });
    // Canonical music is a fixed point of disarm.
    let again = run(Kind::Music, c.payload()).unwrap();
    assert_eq!(again.bytes, c.bytes);
    // The remuxed stream carries the same audio packets: as a sound it decodes identically.
    assert_eq!(pcm(c.payload()), pcm(&src));
    // It is a canonical stream: our serial, our empty comment header.
    assert!(c.payload().windows(6).any(|w| w == b"OpenHL"));
    assert!(!c.payload().windows(7).any(|w| w == b"TITLE=x"));
    let Loaded::Music(m) = load_canonical(Kind::Music, &c.bytes, &L).unwrap() else { unreachable!() };
    assert_eq!((m.rate, m.channels, m.frames), (22050, 2, vorbis_frames(&s) - 10));
    assert_eq!(m.ogg, c.payload());
}

#[test]
fn canonical_music_reader_is_strict() {
    let src = vorbis_file(&VorbisSpec::default());
    // An original (non-canonical) Ogg inside a correct record header.
    let rec = packs::canon::wrap(Kind::Music, &src);
    assert_eq!(load_canonical(Kind::Music, &rec, &L).unwrap_err().rule, Rule::CanonicalHeader);
    let c = run(Kind::Music, &src).unwrap();
    let mut b = c.bytes.clone();
    let n = b.len();
    b[n - 1] ^= 1; // breaks the last page's CRC
    assert_eq!(load_canonical(Kind::Music, &b, &L).unwrap_err().rule, Rule::OggCrc);
}

#[test]
fn truncated_at_every_prefix_is_rejected() {
    let src = vorbis_file(&VorbisSpec { packets: 5, per_page: 2, ..Default::default() });
    for n in 0..src.len() {
        for kind in [Kind::Sound, Kind::Music] {
            assert!(run(kind, &src[..n]).is_err(), "prefix {n} accepted");
        }
    }
}

#[test]
fn page_structure_attacks() {
    let s = VorbisSpec::default();
    let src = vorbis_file(&s);
    // Bad CRC.
    let mut b = src.clone();
    b[40] ^= 1;
    assert_eq!(rule(Kind::Sound, &b), Rule::OggCrc);
    // Junk between pages (after the first page).
    let first = 27 + 1 + 30;
    let mut b = src.clone();
    b.splice(first..first, b"junk".iter().copied());
    assert_eq!(rule(Kind::Sound, &b), Rule::OggPage);
    // Junk after the EOS page; a ZIP tail.
    let mut b = src.clone();
    b.extend_from_slice(b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0");
    assert_eq!(rule(Kind::Sound, &b), Rule::TrailingBytes);
    // Chained streams: a second complete stream after EOS.
    let mut b = src.clone();
    b.extend(vorbis_file(&VorbisSpec { serial: 99, ..Default::default() }));
    let e = run(Kind::Music, &b).unwrap_err();
    assert_eq!(e.rule, Rule::OggStream);
    assert!(e.detail.contains("chained"), "{e}");
    // A page of a second serial interleaved.
    let mut b = src.clone();
    b.splice(first..first, ogg_page(0, 0, 0xBAD, 1, &[b"x"]));
    assert_eq!(rule(Kind::Sound, &b), Rule::OggStream);
    // A second BOS mid-stream.
    let mut b = ogg_page(0x02, 0, s.serial, 0, &[&vorbis_ident(2, 22050, 8, 8)]);
    b.extend(ogg_page(0x02, 0, s.serial, 1, &[&vorbis_comment(b"x", &[]), &vorbis_setup()]));
    assert_eq!(rule(Kind::Sound, &b), Rule::OggStream);
    // No EOS on the last page.
    let mut b = ogg_page(0x02, 0, s.serial, 0, &[&vorbis_ident(2, 22050, 8, 8)]);
    b.extend(ogg_page(0, 0, s.serial, 1, &[&vorbis_comment(b"x", &[]), &vorbis_setup()]));
    assert_eq!(rule(Kind::Sound, &b), Rule::OggStream);
    // Not Ogg at all.
    assert_eq!(rule(Kind::Sound, b"RIFF\0\0\0\0WAVEfmt "), Rule::OggPage);
    // Sequence gap.
    let mut b = ogg_page(0x02, 0, 1, 0, &[&vorbis_ident(2, 22050, 8, 8)]);
    b.extend(ogg_page(0x04, 0, 1, 5, &[&vorbis_comment(b"x", &[]), &vorbis_setup()]));
    assert_eq!(rule(Kind::Sound, &b), Rule::OggPage);
    // The identification header shares its page.
    let mut b = ogg_page(0x02, 0, 1, 0, &[&vorbis_ident(2, 22050, 8, 8), &vorbis_comment(b"x", &[])]);
    b.extend(ogg_page(0x04, 0, 1, 1, &[&vorbis_setup()]));
    assert_eq!(rule(Kind::Sound, &b), Rule::OggStream);
}

fn with_ident(ident: Vec<u8>) -> Vec<u8> {
    let s = VorbisSpec::default();
    let mut rng = Rng::new(1);
    let audio: Vec<Vec<u8>> = (0..8).map(|_| vorbis_audio_packet(&mut rng, 2, 200)).collect();
    vorbis_file_from(&s, &ident, &vorbis_comment(b"x", &[]), &vorbis_setup(), &audio)
}

#[test]
fn absurd_identification_headers() {
    assert_eq!(rule(Kind::Sound, &with_ident(vorbis_ident(0, 22050, 8, 8))), Rule::VorbisChannels);
    assert_eq!(rule(Kind::Sound, &with_ident(vorbis_ident(8, 22050, 8, 8))), Rule::VorbisChannels);
    assert_eq!(rule(Kind::Music, &with_ident(vorbis_ident(255, 48000, 8, 8))), Rule::VorbisChannels);
    for rate in [0, 1, 11025, 44101, 96000, 384000, u32::MAX] {
        assert_eq!(rule(Kind::Sound, &with_ident(vorbis_ident(2, rate, 8, 8))), Rule::VorbisSampleRate, "{rate} Hz");
    }
    for (b0, b1) in [(5, 8), (8, 14), (15, 15), (0, 0), (11, 8)] {
        assert_eq!(rule(Kind::Sound, &with_ident(vorbis_ident(2, 22050, b0, b1))), Rule::VorbisBlocksize, "{b0}/{b1}");
    }
    let mut v = vorbis_ident(2, 22050, 8, 8);
    v[7] = 1; // version
    assert_eq!(rule(Kind::Sound, &with_ident(v)), Rule::VorbisHeader);
    let mut v = vorbis_ident(2, 22050, 8, 8);
    v[29] = 0; // framing
    assert_eq!(rule(Kind::Sound, &with_ident(v)), Rule::VorbisHeader);
    let mut v = vorbis_ident(2, 22050, 8, 8);
    v.push(0); // 31 bytes
    assert_eq!(rule(Kind::Sound, &with_ident(v)), Rule::VorbisHeader);
}

#[test]
fn not_vorbis() {
    let mut opus_head = b"OpusHead".to_vec();
    opus_head.extend_from_slice(&[1, 2, 0x38, 1, 0x80, 0xBB, 0, 0, 0, 0, 0]);
    let mut b = ogg_page(0x02, 0, 7, 0, &[&opus_head]);
    b.extend(ogg_page(0, 0, 7, 1, &[b"OpusTags\0\0\0\0\0\0\0\0"]));
    b.extend(ogg_page(0x04, 960, 7, 2, &[&[0xFC, 0xFF, 0xFE]]));
    let e = run(Kind::Sound, &b).unwrap_err();
    assert_eq!(e.rule, Rule::OggNotVorbis);
    assert!(e.detail.contains("Opus"), "{e}");
    let mut flac = ogg_page(0x02, 0, 7, 0, &[b"\x7fFLAC\x01\x00\x00\x01fLaC"]);
    flac.extend(ogg_page(0x04, 0, 7, 1, &[b"x"]));
    assert_eq!(rule(Kind::Music, &flac), Rule::OggNotVorbis);
}

#[test]
fn granule_lies() {
    let s = VorbisSpec::default();
    let mut rng = Rng::new(s.seed);
    let audio: Vec<Vec<u8>> = (0..s.packets).map(|_| vorbis_audio_packet(&mut rng, 2, 200)).collect();
    let id = vorbis_ident(2, 22050, 8, 8);
    let cm = vorbis_comment(b"x", &[]);
    let st = vorbis_setup();
    // Final granule claiming ten hours: rejected before decoding.
    let mut b = ogg_page(0x02, 0, 1, 0, &[&id]);
    b.extend(ogg_page(0, 0, 1, 1, &[&cm, &st]));
    let refs: Vec<&[u8]> = audio.iter().map(|p| &p[..]).collect();
    b.extend(ogg_page(0x04, 36000 * 22050, 1, 2, &refs));
    let e = run(Kind::Music, &b).unwrap_err();
    assert_eq!(e.rule, Rule::AudioDuration, "{e}");
    // A final granule beyond the decoded audio (but under the limit).
    let mut b = ogg_page(0x02, 0, 1, 0, &[&id]);
    b.extend(ogg_page(0, 0, 1, 1, &[&cm, &st]));
    b.extend(ogg_page(0x04, 22050 * 5, 1, 2, &refs));
    assert_eq!(rule(Kind::Sound, &b), Rule::VorbisGranule);
    // An intermediate page whose granule disagrees with the audio.
    let mut b = ogg_page(0x02, 0, 1, 0, &[&id]);
    b.extend(ogg_page(0, 0, 1, 1, &[&cm, &st]));
    b.extend(ogg_page(0, 999_999, 1, 2, &refs[..10]));
    b.extend(ogg_page(0x04, vorbis_frames(&s), 1, 3, &refs[10..]));
    assert_eq!(rule(Kind::Sound, &b), Rule::VorbisGranule);
    // Header pages must carry granule 0.
    let mut b = ogg_page(0x02, 5, 1, 0, &[&id]);
    b.extend(ogg_page(0, 0, 1, 1, &[&cm, &st]));
    b.extend(ogg_page(0x04, vorbis_frames(&s), 1, 2, &refs));
    assert_eq!(rule(Kind::Sound, &b), Rule::VorbisGranule);
}

#[test]
fn duration_limits() {
    // 31 s of real audio at 22050 Hz (1024-frame packets): sound is at most 30 s.
    let s = VorbisSpec { bs: 11, packets: (31 * 22050 / 1024) + 2, per_page: 64, ..Default::default() };
    let e = run(Kind::Sound, &vorbis_file(&s)).unwrap_err();
    assert_eq!(e.rule, Rule::AudioDuration);
    assert!(e.detail.contains("at most 30 s"), "{e}");
    // ... but fine as music.
    assert!(run(Kind::Music, &vorbis_file(&s)).is_ok());
    // 601 s of music: rejected from the final granule, before decoding.
    let s = VorbisSpec { bs: 11, packets: (601 * 22050 / 1024) + 2, per_page: 200, ..Default::default() };
    let e = run(Kind::Music, &vorbis_file(&s)).unwrap_err();
    assert_eq!(e.rule, Rule::AudioDuration);
    assert!(e.detail.contains("at most 600 s"), "{e}");
    // No audio packets at all.
    let mut b = ogg_page(0x02, 0, 1, 0, &[&vorbis_ident(2, 22050, 8, 8)]);
    b.extend(ogg_page(0x04, 0, 1, 1, &[&vorbis_comment(b"x", &[]), &vorbis_setup()]));
    assert_eq!(rule(Kind::Sound, &b), Rule::AudioDuration);
}

#[test]
fn oversized_headers() {
    let s = VorbisSpec::default();
    let mut rng = Rng::new(3);
    let audio: Vec<Vec<u8>> = (0..8).map(|_| vorbis_audio_packet(&mut rng, 2, 200)).collect();
    let id = vorbis_ident(2, 22050, 8, 8);
    // A 1 MB comment header (spans many pages): over the packet limit.
    let big = vec![b'a'; 1 << 20];
    let comment = vorbis_comment(b"x", &[&big]);
    let mut b = ogg_page(0x02, 0, 1, 0, &[&id]);
    for (seq, (i, piece)) in (1..).zip(comment.chunks(255 * 255).enumerate()) {
        let last = i == comment.len().div_ceil(255 * 255) - 1;
        let mut lacing = vec![255u8; piece.len() / 255];
        if last {
            lacing.push((piece.len() % 255) as u8);
        }
        let flags = if i > 0 { 1 } else { 0 };
        let g = if last { 0 } else { u64::MAX };
        b.extend(ogg_page_raw(flags, g, 1, seq, &lacing, piece));
    }
    assert_eq!(rule(Kind::Sound, &b), Rule::OggPacketSize);
    // A 40 KiB comment header is fine (and dropped).
    let mid = vorbis_comment(b"x", &[&vec![b'b'; 40 << 10]]);
    let c = run(Kind::Music, &vorbis_file_from(&s, &id, &mid, &vorbis_setup(), &audio)).unwrap();
    assert!(c.bytes.len() < 2000);
    // Codebook bomb: lookup tables of 3 x (128K entries x 32 dimensions) from a few bytes.
    let setup = vorbis_setup_with(&[(131072, 32, 1), (131072, 32, 1), (131072, 32, 1)]);
    assert!(setup.len() < 200);
    let e = run(Kind::Sound, &vorbis_file_from(&s, &id, &vorbis_comment(b"x", &[]), &setup, &audio)).unwrap_err();
    assert_eq!(e.rule, Rule::VorbisSetup, "{e}");
    // Too many entries in one codebook, or zero dimensions.
    for book in [(131073, 1, 0), (16, 0, 0), (16, 33, 0)] {
        let setup = vorbis_setup_with(&[book]);
        assert_eq!(rule(Kind::Sound, &vorbis_file_from(&s, &id, &vorbis_comment(b"x", &[]), &setup, &audio)), Rule::VorbisSetup, "{book:?}");
    }
    // A codebook within budget is fine.
    let setup = vorbis_setup_with(&[(1024, 2, 1)]);
    assert!(run(Kind::Sound, &vorbis_file_from(&s, &id, &vorbis_comment(b"x", &[]), &setup, &audio)).is_ok());
}

#[test]
fn bad_audio_packets() {
    let s = VorbisSpec::default();
    let id = vorbis_ident(2, 22050, 8, 8);
    let mut rng = Rng::new(5);
    let mut audio: Vec<Vec<u8>> = (0..8).map(|_| vorbis_audio_packet(&mut rng, 2, 200)).collect();
    audio[4] = vec![0x01, 0xFF]; // header-type bit set: not an audio packet
    assert_eq!(rule(Kind::Sound, &vorbis_file_from(&s, &id, &vorbis_comment(b"x", &[]), &vorbis_setup(), &audio)), Rule::VorbisDecode);
    // Setup header rejected by the decoder (garbage after the codebooks).
    let mut setup = vorbis_setup();
    let n = setup.len();
    setup[n - 3] = 0xFF;
    setup[n - 2] = 0xFF;
    let r = rule(Kind::Sound, &vorbis_file_from(&s, &id, &vorbis_comment(b"x", &[]), &setup, &audio));
    assert!(matches!(r, Rule::VorbisSetup), "{r:?}");
}

#[test]
fn codeword_longer_than_32_bits_is_refused_before_the_decoder() {
    // Regression (mutation loop): an ordered codebook whose last run gets length 33 tripped
    // `assert!(len <= 32)` inside symphonia's codebook builder.
    let setup = vorbis_setup_custom(1, |w| {
        w.put(0x564342, 24);
        w.put(1, 16);
        w.put(2, 24);
        w.put(1, 1); // ordered
        w.put(31, 5); // first length 32
        w.put(0, 2); // no entries of length 32
        w.put(2, 2); // both entries length 33
        w.put(0, 4); // no lookup
    });
    let s = VorbisSpec::default();
    let mut rng = Rng::new(11);
    let audio: Vec<Vec<u8>> = (0..4).map(|_| vorbis_audio_packet(&mut rng, 2, 200)).collect();
    let b = vorbis_file_from(&s, &vorbis_ident(2, 22050, 8, 8), &vorbis_comment(b"x", &[]), &setup, &audio);
    let e = run(Kind::Sound, &b).unwrap_err();
    assert_eq!(e.rule, Rule::VorbisSetup, "{e}");
}
