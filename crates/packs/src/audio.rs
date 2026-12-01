// SPDX-License-Identifier: AGPL-3.0-or-later
//! `sound` and `music`: Ogg Vorbis (§1.2, §2.1).
//!
//! Both run the strict Ogg walk, parse the identification header themselves (channels, rate,
//! block sizes, before any decoder state exists), pre-scan the setup header's codebooks against a
//! memory budget, then decode every packet once with symphonia's Vorbis decoder (the one kira
//! plays with). Granule positions must agree with what the decoder produced.
//!
//! * sound -> raw PCM: `rate u32, channels u8, frames u32`, then interleaved `i16` (LE).
//! * music -> an Ogg Vorbis stream this crate writes: rebuilt identification header, an empty
//!   comment header (vendor `OpenHL`), the validated setup header, the validated audio packets
//!   re-paged with recomputed granules. Remuxed, not re-encoded (there is no pure-Rust encoder).

use symphonia_codec_vorbis::VorbisDecoder;
use symphonia_core::codecs::audio::well_known::CODEC_ID_VORBIS;
use symphonia_core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use symphonia_core::packet::PacketRef;
use symphonia_core::units::{Duration as SymDuration, Timestamp};

use crate::bytes::{Cur, Put};
use crate::ogg::{self, PageWriter};
use crate::{Deadline, Info, Limits, Reject, Rule, reject};

/// Decoded sound: interleaved samples, `frames * channels` of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pcm {
    pub rate: u32,
    pub channels: u8,
    pub frames: u32,
    pub samples: Vec<i16>,
}

/// Canonical music: an Ogg Vorbis stream for kira's streaming decoder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MusicStream {
    pub rate: u32,
    pub channels: u8,
    pub frames: u64,
    pub ogg: Vec<u8>,
}

/// The serial number of every canonical music stream.
pub const CANONICAL_SERIAL: u32 = 0x4F48_4C50; // "OHLP"
const VENDOR: &[u8] = b"OpenHL";

#[derive(Clone, Copy, Debug)]
struct Ident {
    channels: u8,
    rate: u32,
    bs0: u8,
    bs1: u8,
}

struct Decoded<'a> {
    ident: Ident,
    setup: &'a [u8],
    /// Non-empty audio packets with the stream position after each.
    audio: Vec<(&'a [u8], u64)>,
    /// The final granule: decoded frames minus the end trim.
    frames: u64,
    pcm: Option<Vec<i16>>,
}

pub(crate) fn disarm_sound(bytes: &[u8], limits: &Limits, deadline: &Deadline) -> Result<(Vec<u8>, Info), Reject> {
    let stream = ogg::walk(bytes, limits, deadline)?;
    let d = decode(&stream, limits, limits.sound_secs_max, "sound", true, deadline)?;
    let frames = u32::try_from(d.frames).map_err(|_| Reject::new(Rule::AudioDuration, "sound is too long"))?;
    let pcm = d.pcm.unwrap_or_default();
    let n = d.frames as usize * usize::from(d.ident.channels);
    let samples = pcm.get(..n).ok_or_else(|| Reject::new(Rule::VorbisGranule, "fewer decoded samples than the granule claims"))?;
    let mut out = Vec::with_capacity(9 + samples.len() * 2);
    out.put_u32(d.ident.rate);
    out.put_u8(d.ident.channels);
    out.put_u32(frames);
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    Ok((out, Info::Sound { rate: d.ident.rate, channels: d.ident.channels, frames }))
}

pub(crate) fn disarm_music(bytes: &[u8], limits: &Limits, deadline: &Deadline) -> Result<(Vec<u8>, Info), Reject> {
    let stream = ogg::walk(bytes, limits, deadline)?;
    let d = decode(&stream, limits, limits.music_secs_max, "music", false, deadline)?;
    let mut w = PageWriter::new(CANONICAL_SERIAL, bytes.len() + 4096);
    w.packet(&ident_bytes(d.ident), 0);
    w.flush(false);
    w.packet(&comment_bytes(), 0);
    w.packet(d.setup, 0);
    w.flush(false);
    let last = d.audio.len().saturating_sub(1);
    for (i, (data, pos)) in d.audio.iter().enumerate() {
        w.packet(data, if i == last { d.frames } else { *pos });
    }
    let out = w.finish();
    Ok((out, Info::Music { rate: d.ident.rate, channels: d.ident.channels, frames: d.frames }))
}

pub(crate) fn load_sound(payload: &[u8], limits: &Limits) -> Result<Pcm, Reject> {
    let mut c = Cur::new(payload, Rule::CanonicalHeader, "canonical sound");
    let rate = c.u32le()?;
    let channels = c.u8()?;
    let frames = c.u32le()?;
    check_format(channels, rate, limits).map_err(|e| Reject::new(Rule::CanonicalHeader, e.detail))?;
    if frames == 0 || u64::from(frames) > u64::from(limits.sound_secs_max) * u64::from(rate) {
        return reject(Rule::CanonicalHeader, format!("canonical sound: {frames} frames is out of range"));
    }
    let n = frames as usize * usize::from(channels);
    if c.remaining() != n * 2 {
        return reject(Rule::CanonicalHeader, format!("canonical sound: {} sample bytes, expected {}", c.remaining(), n * 2));
    }
    let raw = c.take(n * 2)?;
    let samples = raw.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
    Ok(Pcm { rate, channels, frames, samples })
}

/// Structural check of canonical music (the cache verified its hash; no second full decode).
pub(crate) fn load_music(payload: &[u8], limits: &Limits) -> Result<MusicStream, Reject> {
    let deadline = Deadline::none();
    let stream = ogg::walk(payload, limits, &deadline)?;
    let bad = |what: &str| Reject::new(Rule::CanonicalHeader, format!("canonical music: {what}"));
    if stream.serial != CANONICAL_SERIAL {
        return Err(bad("wrong serial"));
    }
    let p = &stream.packets;
    let (Some(id), Some(comment), Some(setup), Some(first_audio)) = (p.first(), p.get(1), p.get(2), p.get(3)) else {
        return Err(bad("fewer than four packets"));
    };
    let ident = parse_ident(&id.data, limits)?;
    if *id.data != ident_bytes(ident)[..] || *comment.data != comment_bytes()[..] {
        return Err(bad("headers are not the ones this crate writes"));
    }
    if id.last_page != 0 || comment.first_page != 1 || !first_audio.starts_page || first_audio.first_page != setup.last_page + 1 {
        return Err(bad("header pages are not laid out canonically"));
    }
    prescan_setup(&setup.data, limits)?;
    let frames = stream.pages.last().map(|pg| pg.granule).unwrap_or(0);
    check_duration(frames, ident.rate, limits.music_secs_max, "music")?;
    if p.iter().skip(3).any(|pk| pk.data.is_empty()) {
        return Err(bad("empty audio packet"));
    }
    Ok(MusicStream { rate: ident.rate, channels: ident.channels, frames, ogg: payload.to_vec() })
}

fn decode<'a>(
    stream: &'a ogg::Stream<'a>,
    limits: &Limits,
    max_secs: u32,
    what: &str,
    keep_pcm: bool,
    deadline: &Deadline,
) -> Result<Decoded<'a>, Reject> {
    let p = &stream.packets;
    let Some(id) = p.first() else { return reject(Rule::OggStream, "empty Ogg stream") };
    if id.data.starts_with(b"OpusHead") {
        return reject(Rule::OggNotVorbis, "Ogg Opus: only Ogg Vorbis is allowed");
    }
    if id.data.starts_with(b"\x7fFLAC") || id.data.starts_with(b"Speex   ") || id.data.starts_with(b"\x80theora") {
        return reject(Rule::OggNotVorbis, "this Ogg stream is not Vorbis: only Ogg Vorbis is allowed");
    }
    if !id.data.starts_with(b"\x01vorbis") {
        return reject(Rule::OggNotVorbis, "the first packet is not a Vorbis identification header");
    }
    let ident = parse_ident(&id.data, limits)?;
    if id.last_page != 0 || p.get(1).is_some_and(|c| c.first_page == 0) {
        return reject(Rule::OggStream, "the identification header must be alone on the first page");
    }

    // Duration from the last page, before any decoding.
    let final_granule = stream.pages.last().map(|pg| pg.granule).unwrap_or(0);
    check_duration(final_granule, ident.rate, max_secs, what)?;

    let Some(comment) = p.get(1) else { return reject(Rule::VorbisHeader, "missing comment header") };
    check_comment(&comment.data, limits)?;
    let Some(setup) = p.get(2) else { return reject(Rule::VorbisHeader, "missing setup header") };
    if !setup.data.starts_with(b"\x05vorbis") {
        return reject(Rule::VorbisHeader, "the third packet is not a Vorbis setup header");
    }
    prescan_setup(&setup.data, limits)?;
    let Some(first_audio) = p.get(3) else { return reject(Rule::AudioDuration, "no audio packets") };
    if !first_audio.starts_page {
        return reject(Rule::OggStream, "audio must start on a fresh page after the setup header");
    }
    for (i, pg) in stream.pages.iter().enumerate() {
        if pg.last_packet.is_some_and(|k| k < 3) && pg.granule != 0 {
            return reject(Rule::VorbisGranule, format!("header page {i} has granule {}, not 0", pg.granule));
        }
    }

    let mut extra = Vec::with_capacity(id.data.len() + setup.data.len());
    extra.extend_from_slice(&id.data);
    extra.extend_from_slice(&setup.data);
    let mut params = AudioCodecParameters::new();
    params.for_codec(CODEC_ID_VORBIS).with_extra_data(extra.into_boxed_slice());
    let mut dec = VorbisDecoder::try_new(&params, &AudioDecoderOptions::default())
        .map_err(|e| Reject::new(Rule::VorbisSetup, format!("setup header: {e}")))?;

    let ch = usize::from(ident.channels);
    let frames_cap = u64::from(max_secs) * u64::from(ident.rate) + (1u64 << ident.bs1);
    let mut pcm: Vec<i16> = Vec::new();
    let mut scratch: Vec<f32> = Vec::new();
    let mut total = 0u64;
    let mut last_frames = 0u64;
    let mut audio: Vec<(&[u8], u64)> = Vec::with_capacity(p.len().saturating_sub(3));
    // Stream position after each packet index (for the granule check).
    let mut pos_after: Vec<u64> = vec![0; p.len()];

    for (i, pk) in p.iter().enumerate().skip(3) {
        if i % 64 == 0 {
            deadline.check()?;
        }
        if !pk.data.is_empty() {
            let pref = PacketRef::new(0, Timestamp::new(0), SymDuration::new(0), &pk.data);
            let buf = dec.decode_ref(&pref).map_err(|e| Reject::new(Rule::VorbisDecode, format!("audio packet {}: {e}", i - 3)))?;
            let frames = buf.frames();
            if frames > 0 {
                if buf.num_planes() != ch {
                    return reject(Rule::VorbisDecode, "decoder produced the wrong number of channels");
                }
                total += frames as u64;
                last_frames = frames as u64;
                if total > frames_cap {
                    return reject(Rule::AudioDuration, format!("{what} decodes to more than {max_secs} s"));
                }
                if keep_pcm {
                    let n = frames * ch;
                    scratch.clear();
                    scratch.resize(n, 0.0);
                    buf.copy_to_slice_interleaved::<f32, _>(&mut scratch[..]);
                    pcm.extend(scratch.iter().map(|&x| (x.clamp(-1.0, 1.0) * 32767.0).round() as i16));
                }
            }
            audio.push((&pk.data[..], total));
        }
        if let Some(slot) = pos_after.get_mut(i) {
            *slot = total;
        }
    }
    if audio.is_empty() || total == 0 {
        return reject(Rule::AudioDuration, format!("{what} has no audio"));
    }

    // Granules: every page but the last equals the decoded position; the last may trim the end
    // by at most the last packet's frames.
    let last_page = stream.pages.len().saturating_sub(1);
    for (i, pg) in stream.pages.iter().enumerate() {
        let Some(k) = pg.last_packet else { continue };
        if k < 3 {
            continue;
        }
        let pos = pos_after.get(k).copied().unwrap_or(0);
        if i == last_page {
            if pg.granule > total || pg.granule < total - last_frames {
                return reject(
                    Rule::VorbisGranule,
                    format!("final granule {} does not match the {total} decoded frames", pg.granule),
                );
            }
        } else if pg.granule != pos {
            return reject(Rule::VorbisGranule, format!("page {i} claims granule {}, the audio is at {pos}", pg.granule));
        }
    }
    if stream.pages.last().and_then(|pg| pg.last_packet) != Some(p.len() - 1) {
        return reject(Rule::OggStream, "the last packet does not end on the last page");
    }
    Ok(Decoded { ident, setup: &setup.data, audio, frames: final_granule, pcm: keep_pcm.then_some(pcm) })
}

fn check_duration(frames: u64, rate: u32, max_secs: u32, what: &str) -> Result<(), Reject> {
    if frames == ogg::NO_GRANULE || frames > u64::from(max_secs) * u64::from(rate) {
        let secs = if frames == ogg::NO_GRANULE { f64::INFINITY } else { frames as f64 / f64::from(rate) };
        return reject(Rule::AudioDuration, format!("{secs:.1} s: {what} is at most {max_secs} s"));
    }
    Ok(())
}

fn check_format(channels: u8, rate: u32, limits: &Limits) -> Result<(), Reject> {
    if channels == 0 || channels > limits.audio_channels_max {
        return reject(Rule::VorbisChannels, format!("{channels} channels: audio is mono or stereo"));
    }
    if !limits.audio_rates.contains(&rate) {
        return reject(Rule::VorbisSampleRate, format!("{rate} Hz: the sample rate must be one of {:?}", limits.audio_rates));
    }
    Ok(())
}

fn parse_ident(data: &[u8], limits: &Limits) -> Result<Ident, Reject> {
    if data.len() != 30 {
        return reject(Rule::VorbisHeader, format!("identification header has {} bytes, not 30", data.len()));
    }
    let mut c = Cur::new(data, Rule::VorbisHeader, "identification header");
    if c.take(7)? != b"\x01vorbis" {
        return reject(Rule::VorbisHeader, "bad identification header signature");
    }
    if c.u32le()? != 0 {
        return reject(Rule::VorbisHeader, "unknown Vorbis version");
    }
    let channels = c.u8()?;
    let rate = c.u32le()?;
    let _bitrates = c.take(12)?;
    let bs = c.u8()?;
    let framing = c.u8()?;
    check_format(channels, rate, limits)?;
    let (bs0, bs1) = (bs & 0x0F, bs >> 4);
    if !(6..=13).contains(&bs0) || !(6..=13).contains(&bs1) || bs0 > bs1 {
        return reject(Rule::VorbisBlocksize, format!("block size exponents {bs0}/{bs1} are outside 6..=13 or out of order"));
    }
    if framing != 1 {
        return reject(Rule::VorbisHeader, "identification header framing bit is not set");
    }
    Ok(Ident { channels, rate, bs0, bs1 })
}

fn ident_bytes(id: Ident) -> Vec<u8> {
    let mut v = Vec::with_capacity(30);
    v.extend_from_slice(b"\x01vorbis");
    v.put_u32(0);
    v.put_u8(id.channels);
    v.put_u32(id.rate);
    v.extend_from_slice(&[0; 12]);
    v.put_u8((id.bs1 << 4) | id.bs0);
    v.put_u8(1);
    v
}

fn comment_bytes() -> Vec<u8> {
    let mut v = Vec::with_capacity(7 + 4 + VENDOR.len() + 5);
    v.extend_from_slice(b"\x03vorbis");
    v.put_u32(VENDOR.len() as u32);
    v.extend_from_slice(VENDOR);
    v.put_u32(0);
    v.put_u8(1);
    v
}

/// The comment header is never kept; it must still be well formed and small.
fn check_comment(data: &[u8], limits: &Limits) -> Result<(), Reject> {
    if data.len() > limits.vorbis_comment_max {
        return reject(Rule::VorbisHeader, format!("comment header of {} bytes: at most {}", data.len(), limits.vorbis_comment_max));
    }
    let mut c = Cur::new(data, Rule::VorbisHeader, "comment header");
    if c.take(7)? != b"\x03vorbis" {
        return reject(Rule::VorbisHeader, "the second packet is not a Vorbis comment header");
    }
    let vendor = c.u32le()? as usize;
    c.take(vendor)?;
    let n = c.u32le()?;
    for _ in 0..n {
        let len = c.u32le()? as usize;
        c.take(len)?;
    }
    if c.u8()? & 1 != 1 {
        return reject(Rule::VorbisHeader, "comment header framing bit is not set");
    }
    Ok(())
}

/// LSB-first bit reader (Vorbis bit packing).
struct Bits<'a> {
    b: &'a [u8],
    pos: u64,
}

impl Bits<'_> {
    fn read(&mut self, n: u32) -> Result<u32, Reject> {
        let mut v = 0u32;
        for i in 0..n {
            let byte = self.b.get((self.pos / 8) as usize).copied();
            let Some(byte) = byte else { return reject(Rule::VorbisSetup, "setup header ends early") };
            v |= u32::from((byte >> (self.pos % 8)) & 1) << i;
            self.pos += 1;
        }
        Ok(v)
    }

    fn skip(&mut self, n: u64) -> Result<(), Reject> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.b.len() as u64 * 8);
        match end {
            Some(e) => {
                self.pos = e;
                Ok(())
            }
            None => reject(Rule::VorbisSetup, "setup header ends early"),
        }
    }
}

fn ilog(v: u32) -> u32 {
    32 - v.leading_zeros()
}

/// Largest r with r^dims <= entries.
fn lookup1_values(entries: u32, dims: u32) -> u64 {
    if dims == 0 {
        return 0;
    }
    let (mut lo, mut hi) = (0u64, u64::from(entries));
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let fits = mid.checked_pow(dims).is_some_and(|p| p <= u64::from(entries));
        if fits { lo = mid } else { hi = mid - 1 }
    }
    lo
}

/// Walks the codebooks of the setup header and bounds what the decoder will allocate for them.
fn prescan_setup(data: &[u8], limits: &Limits) -> Result<(), Reject> {
    if data.len() > limits.ogg_packet_max || !data.starts_with(b"\x05vorbis") {
        return reject(Rule::VorbisSetup, "bad setup header");
    }
    let mut bits = Bits { b: data.get(7..).unwrap_or(&[]), pos: 0 };
    let count = bits.read(8)? + 1;
    let (mut entries_total, mut vq_total) = (0u64, 0u64);
    for book in 0..count {
        if bits.read(24)? != 0x56_4342 {
            return reject(Rule::VorbisSetup, format!("codebook {book}: bad sync pattern"));
        }
        let dims = bits.read(16)?;
        let entries = bits.read(24)?;
        if dims == 0 || dims > 32 || entries > 128 * 1024 {
            return reject(Rule::VorbisSetup, format!("codebook {book}: {entries} entries x {dims} dimensions is out of range"));
        }
        entries_total += u64::from(entries);
        if entries_total > limits.vorbis_codebook_entries_max {
            return reject(Rule::VorbisSetup, format!("codebooks hold more than {} entries", limits.vorbis_codebook_entries_max));
        }
        if bits.read(1)? == 0 {
            let sparse = bits.read(1)? == 1;
            for _ in 0..entries {
                if !sparse || bits.read(1)? == 1 {
                    bits.read(5)?;
                }
            }
        } else {
            // Ordered lengths: runs of 1, 2, 3, ... bits. A codeword longer than 32 bits trips an
            // assertion inside the decoder (found by the mutation loop), so it is refused here.
            let mut len = bits.read(5)? + 1;
            let mut cur = 0u32;
            while cur < entries {
                if len > 32 {
                    return reject(Rule::VorbisSetup, format!("codebook {book}: code lengths over 32 bits"));
                }
                let num = bits.read(ilog(entries - cur))?;
                cur = cur.saturating_add(num);
                if cur > entries {
                    return reject(Rule::VorbisSetup, format!("codebook {book}: ordered lengths overrun the entries"));
                }
                len += 1;
            }
        }
        let lookup = bits.read(4)?;
        match lookup {
            0 => {}
            1 | 2 => {
                bits.skip(64)?;
                let value_bits = u64::from(bits.read(4)? + 1);
                bits.skip(1)?;
                let values = if lookup == 1 { lookup1_values(entries, dims) } else { u64::from(entries) * u64::from(dims) };
                bits.skip(values.saturating_mul(value_bits))?;
                vq_total += u64::from(entries) * u64::from(dims);
                if vq_total > limits.vorbis_vq_values_max {
                    return reject(Rule::VorbisSetup, format!("codebook lookup tables hold more than {} values", limits.vorbis_vq_values_max));
                }
            }
            _ => return reject(Rule::VorbisSetup, format!("codebook {book}: lookup type {lookup}")),
        }
    }
    Ok(())
}
