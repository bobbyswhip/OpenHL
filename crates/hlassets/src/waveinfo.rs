//! HL's own line → dialogue-media table: `WwiseAudio/windows/<locale>/waveinfo.bin` (docs/design/M4c-voices.md
//! "WEM resolution"; found 2026-10-11 while chasing the 34 %-right duration pairing).
//!
//! Dialogue banks hold one bare `Sound` per line and both the Sound ids and the media ids are Wwise's
//! 30-bit GUID hashes (every one of the install's 53,644 `.wem` ids is below 2^30), so no name can ever
//! hash to them. The game resolves a `LineID` through this file instead: a `WINF` header then a key-sorted
//! array of 24-byte records `{ key, media id, Sound (HIRC node) id, duration ms, lead-in ms, flag }`, where
//! `key` is the 32-bit base-131 polynomial string hash ([`line_key`], the classic "BKDR" hash) of the
//! **lowercase** line id. The same line id is also written into each `.wem` as a RIFF `LIST`/`adtl`/`labl`
//! marker ([`wem_label`]), which is how the table was confirmed: on the 250-line transcript-verified truth set
//! the table resolves 249 lines to the transcribed media and the 250th to a media whose own label is the line
//! (the truth row, not the table, was wrong). Every line of every speaker checked resolves, each to a distinct
//! media that sits in that speaker's bank, and the record's Sound id is the bank's Sound for that media.
//!
//! Record field 4 (0–1,176 ms, "lead-in") is not used yet; field 5 is 1 for ~70 % of records and 0 for the
//! rest (meaning not established; both kinds resolve to real media).

use std::collections::HashMap;

use anyhow::{Result, bail, ensure};

/// `waveinfo.bin` magic.
pub const MAGIC: &[u8; 4] = b"WINF";
const HEADER: usize = 20;
const RECORD: usize = 24;

/// The 32-bit base-131 polynomial hash of the lowercase line id: `h = h * 131 + byte`, from 0.
/// (`line_key("aesopsharp_10720") == 0x0c7b_d64d`.)
pub fn line_key(line_id: &str) -> u32 {
    line_id.bytes().fold(0u32, |h, b| h.wrapping_mul(131).wrapping_add(u32::from(b.to_ascii_lowercase())))
}

/// One `waveinfo.bin` record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    /// [`line_key`] of the line id.
    pub key: u32,
    /// The `.wem` beside the speaker's dialogue bank (`<locale>/<media_id>.wem`).
    pub media_id: u32,
    /// The bank's `Sound` HIRC object that plays it.
    pub node_id: u32,
    /// Media length (ms).
    pub duration_ms: u32,
    /// Lead-in before speech (ms), by the look of its range; not relied on.
    pub lead_ms: u32,
    pub flag: u32,
}

/// A parsed `waveinfo.bin`: every non-empty record, keyed by [`Record::key`].
#[derive(Clone, Debug, Default)]
pub struct WaveInfo {
    pub version: u32,
    by_key: HashMap<u32, Record>,
}

impl WaveInfo {
    /// Parses the file: `WINF`, u32 version, u32 record count, 2 × u32 (unknown, constant per file), then
    /// `count` × 24-byte records; all-zero records are empty slots (666 of 46,575 in en-us) and skipped.
    pub fn parse(b: &[u8]) -> Result<WaveInfo> {
        ensure!(b.len() >= HEADER && &b[0..4] == MAGIC, "not a waveinfo.bin (no WINF magic)");
        let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let version = u32_at(4);
        let count = u32_at(8) as usize;
        ensure!(b.len() >= HEADER + count * RECORD, "waveinfo.bin: {count} records need {} bytes, file has {}", HEADER + count * RECORD, b.len());
        let mut by_key = HashMap::with_capacity(count);
        for i in 0..count {
            let o = HEADER + i * RECORD;
            let r = Record { key: u32_at(o), media_id: u32_at(o + 4), node_id: u32_at(o + 8), duration_ms: u32_at(o + 12), lead_ms: u32_at(o + 16), flag: u32_at(o + 20) };
            if r.key == 0 && r.media_id == 0 && r.node_id == 0 {
                continue;
            }
            by_key.insert(r.key, r);
        }
        if by_key.is_empty() && count > 0 {
            bail!("waveinfo.bin: {count} records, all empty");
        }
        Ok(WaveInfo { version, by_key })
    }

    /// The record for a line id (any case).
    pub fn get(&self, line_id: &str) -> Option<&Record> {
        self.by_key.get(&line_key(line_id))
    }

    pub fn len(&self) -> usize {
        self.by_key.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }

    pub fn records(&self) -> impl Iterator<Item = &Record> {
        self.by_key.values()
    }

    /// Mounted path of a locale's table, given any file in that locale folder (a dialogue bank's path).
    pub fn path_beside(bank_path: &str) -> String {
        let dir = bank_path.rsplit_once('/').map_or("", |(d, _)| d);
        format!("{dir}/waveinfo.bin")
    }
}

/// The line id a dialogue `.wem` carries in its RIFF `LIST` (`adtl` / `labl`) chunk, if any.
pub fn wem_label(wem: &[u8]) -> Option<String> {
    if wem.len() < 12 || &wem[0..4] != b"RIFF" || &wem[8..12] != b"WAVE" {
        return None;
    }
    let u32_at = |o: usize| wem.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let mut o = 12;
    while o + 8 <= wem.len() {
        let size = u32_at(o + 4)?;
        let body = o + 8;
        if &wem[o..o + 4] == b"LIST" && wem.get(body..body + 4) == Some(b"adtl") {
            let end = (body + size).min(wem.len());
            let mut p = body + 4;
            while p + 8 <= end {
                let n = u32_at(p + 4)?;
                if &wem[p..p + 4] == b"labl" && n > 4 && p + 12 <= end {
                    // u32 cue id, then a NUL-terminated string.
                    let text = &wem[p + 12..(p + 8 + n).min(end)];
                    let text = &text[..text.iter().position(|&c| c == 0).unwrap_or(text.len())];
                    let s = String::from_utf8_lossy(text).trim().to_owned();
                    if !s.is_empty() {
                        return Some(s);
                    }
                }
                p += 8 + n + (n & 1);
            }
        }
        o = body + size + (size & 1);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_is_base_131_over_the_lowercase_id() {
        // Values read straight out of en-us/waveinfo.bin for these lines.
        assert_eq!(line_key("aesopsharp_10720"), 0x0c7b_d64d);
        assert_eq!(line_key("aesopsharp_10721"), 0x0c7b_d64e);
        assert_eq!(line_key("eleazarfig_13197"), 0x3a59_47b2);
        assert_eq!(line_key("EleazarFig_13197"), line_key("eleazarfig_13197"));
        assert_eq!(line_key(""), 0);
    }

    fn file(records: &[Record]) -> Vec<u8> {
        let mut b = MAGIC.to_vec();
        b.extend_from_slice(&261u32.to_le_bytes());
        b.extend_from_slice(&(records.len() as u32).to_le_bytes());
        b.extend_from_slice(&[0u8; 8]);
        for r in records {
            for v in [r.key, r.media_id, r.node_id, r.duration_ms, r.lead_ms, r.flag] {
                b.extend_from_slice(&v.to_le_bytes());
            }
        }
        b
    }

    #[test]
    fn parses_records_and_skips_empty_slots() {
        let empty = Record { key: 0, media_id: 0, node_id: 0, duration_ms: 0, lead_ms: 0, flag: 0 };
        let a = Record { key: line_key("x_1"), media_id: 10, node_id: 20, duration_ms: 3164, lead_ms: 200, flag: 1 };
        let b = Record { key: line_key("x_2"), media_id: 11, node_id: 21, duration_ms: 480, lead_ms: 0, flag: 0 };
        let w = WaveInfo::parse(&file(&[empty, empty, a, b])).unwrap();
        assert_eq!(w.version, 261);
        assert_eq!(w.len(), 2);
        assert_eq!(w.get("X_1"), Some(&a));
        assert_eq!(w.get("x_2").map(|r| r.duration_ms), Some(480));
        assert_eq!(w.get("x_3"), None);
        assert!(WaveInfo::parse(b"RIFF\0\0\0\0").is_err());
        assert!(WaveInfo::parse(&file(&[])[..HEADER - 1]).is_err());
        let mut short = file(&[a]);
        short.truncate(HEADER + 10);
        assert!(WaveInfo::parse(&short).is_err());
        assert_eq!(WaveInfo::path_beside("../../../phoenix/content/wwiseaudio/windows/en-us/dialogue_x.bnk"), "../../../phoenix/content/wwiseaudio/windows/en-us/waveinfo.bin");
    }

    #[test]
    fn wem_label_reads_the_adtl_labl_marker() {
        // RIFF/WAVE with a `fmt `, a `cue `, a LIST/adtl/labl ("guardian1_10326", odd length padded) and data.
        let mut w = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        w.extend_from_slice(&4u32.to_le_bytes());
        w.extend_from_slice(&[0u8; 4]);
        w.extend_from_slice(b"cue ");
        w.extend_from_slice(&4u32.to_le_bytes());
        w.extend_from_slice(&1u32.to_le_bytes());
        let label = b"guardian1_10326\0";
        let labl_len = 4 + label.len();
        let list_len = 4 + 8 + labl_len + (labl_len & 1);
        w.extend_from_slice(b"LIST");
        w.extend_from_slice(&(list_len as u32).to_le_bytes());
        w.extend_from_slice(b"adtl");
        w.extend_from_slice(b"labl");
        w.extend_from_slice(&(labl_len as u32).to_le_bytes());
        w.extend_from_slice(&1u32.to_le_bytes());
        w.extend_from_slice(label);
        if labl_len & 1 == 1 {
            w.push(0);
        }
        w.extend_from_slice(b"data");
        w.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(wem_label(&w).as_deref(), Some("guardian1_10326"));
        assert_eq!(wem_label(b"RIFF\0\0\0\0WAVEdata\0\0\0\0"), None);
        assert_eq!(wem_label(b"OggS"), None);
    }
}
