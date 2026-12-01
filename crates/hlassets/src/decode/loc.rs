//! HL's localized strings: the game's own key → text dictionaries, `main-<lang>.bin` (UI,
//! items, quests, names) and `sub-<lang>.bin` (subtitles) in
//! `Phoenix/Content/Localization/WIN64/` (legacy paks). HL's widgets carry a
//! `LocalizationKey` (`Menu_Buy_Items` → "Buy") and its item ids double as keys
//! (`Back_001_Common` → "Traditional School Robe", `<id>_desc` → its description); the
//! engine `.locres` files only hold a handful of engine strings.
//!
//! Format (`AVAFDICT 2.0`, reverse-engineered from the retail files):
//! ```text
//! 0x00  magic, 16 UTF-16 code units ("AVAFDICT 2.0    ")
//! 0x20  u64 entry count N
//! 0x28  u64 offset of the record table (0x48)
//! 0x30  u64 (offset of the table's last records; unused)
//! 0x38  u64 offset of the string blob
//! 0x40  u64 size of the string blob
//! 0x48  2N records { u64 offset into the blob, u32 byte length }: key, value, key, value, ...
//! blob  UTF-8 strings, not NUL-terminated
//! ```

use std::collections::HashMap;

use anyhow::{Context, Result, ensure};

use crate::provider::Provider;
use crate::reader::Reader;

/// Languages HL ships (`main-<code>.bin`).
pub const LANGUAGES: &[&str] = &["enus", "dede", "frfr", "itit", "eses", "esmx", "ptbr", "plpl", "ruru", "jajp", "kokr", "zhcn", "zhtw", "arae"];

/// One language's strings (main + subtitles).
#[derive(Clone, Debug, Default)]
pub struct LocDict {
    pub lang: String,
    pub map: HashMap<String, String>,
    /// Lowercased key → key (HL's widgets don't always match the dictionary's key case).
    lower: HashMap<String, String>,
}

impl LocDict {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.map.get(key).or_else(|| self.lower.get(&key.to_ascii_lowercase()).and_then(|k| self.map.get(k))).map(String::as_str)
    }
    pub fn len(&self) -> usize {
        self.map.len()
    }
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Parses one `AVAFDICT 2.0` file into `out`.
pub fn parse_into(bytes: &[u8], out: &mut HashMap<String, String>) -> Result<usize> {
    ensure!(bytes.len() >= 0x48, "dictionary too short");
    let magic: Vec<u16> = bytes[..32].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    let magic = String::from_utf16_lossy(&magic);
    ensure!(magic.starts_with("AVAFDICT"), "not an AVAFDICT file ({magic:?})");
    let mut r = Reader::at(bytes, 0x20);
    let n = r.u64()? as usize;
    let table = r.u64()? as usize;
    let _tail = r.u64()?;
    let blob = r.u64()? as usize;
    let blob_len = r.u64()? as usize;
    ensure!(blob.checked_add(blob_len).is_some_and(|e| e <= bytes.len()), "string blob out of range");
    ensure!(table.checked_add(n.saturating_mul(24)).is_some_and(|e| e <= blob), "record table out of range ({n} entries)");
    let blob = &bytes[blob..blob + blob_len];
    let s = |rec: usize| -> Result<String> {
        let mut r = Reader::at(bytes, table + rec * 12);
        let off = r.u64()? as usize;
        let len = r.u32()? as usize;
        let b = blob.get(off..off + len).with_context(|| format!("record {rec} out of range"))?;
        Ok(String::from_utf8_lossy(b).into_owned())
    };
    for i in 0..n {
        out.insert(s(2 * i)?, s(2 * i + 1)?);
    }
    Ok(n)
}

/// The language to use: `OPENHL_LANG` (`enus`, `de-de`, `ru`...), else English.
pub fn preferred_language() -> String {
    std::env::var("OPENHL_LANG")
        .ok()
        .map(|l| l.to_ascii_lowercase().replace(['-', '_'], ""))
        .and_then(|l| LANGUAGES.iter().find(|c| **c == l || c.starts_with(&l)).map(|c| c.to_string()))
        .unwrap_or_else(|| "enus".into())
}

/// Loads `main-<lang>.bin` and `sub-<lang>.bin` from the install.
pub fn load(p: &Provider, lang: &str) -> Result<LocDict> {
    let mut map = HashMap::new();
    let main = format!("Phoenix/Content/Localization/WIN64/main-{lang}.bin");
    let n = parse_into(&p.read_pak_file(&main)?, &mut map).with_context(|| main.clone())?;
    let sub = format!("Phoenix/Content/Localization/WIN64/sub-{lang}.bin");
    // Subtitles are optional for UI use; main strings win on a clash.
    if let Ok(b) = p.read_pak_file(&sub) {
        let mut subs = HashMap::new();
        if parse_into(&b, &mut subs).is_ok() {
            for (k, v) in subs {
                map.entry(k).or_insert(v);
            }
        }
    }
    ensure!(n > 0, "{main} is empty");
    let lower = map.keys().map(|k| (k.to_ascii_lowercase(), k.clone())).collect();
    Ok(LocDict { lang: lang.to_owned(), map, lower })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synthetic_dict() {
        let pairs = [("Menu_Buy_Items", "Buy"), ("Back_001_Common", "Traditional School Robe")];
        let mut blob = vec![];
        let mut recs = vec![];
        for (k, v) in pairs {
            for s in [k, v] {
                recs.push((blob.len() as u64, s.len() as u32));
                blob.extend_from_slice(s.as_bytes());
            }
        }
        let mut b: Vec<u8> = "AVAFDICT 2.0    ".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let table = 0x48u64;
        let blob_off = table + recs.len() as u64 * 12;
        for v in [pairs.len() as u64, table, 0, blob_off, blob.len() as u64] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        for (o, l) in recs {
            b.extend_from_slice(&o.to_le_bytes());
            b.extend_from_slice(&l.to_le_bytes());
        }
        b.extend_from_slice(&blob);
        let mut m = HashMap::new();
        assert_eq!(parse_into(&b, &mut m).unwrap(), 2);
        assert_eq!(m["Menu_Buy_Items"], "Buy");
        assert_eq!(m["Back_001_Common"], "Traditional School Robe");
    }
}
