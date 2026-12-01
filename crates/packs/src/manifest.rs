// SPDX-License-Identifier: AGPL-3.0-or-later
//! The pack manifest (§3.1): JSON the server builds at start and serves byte for byte.
//!
//! Strict: unknown keys and duplicate keys reject the whole manifest; entries must be sorted by
//! name with no duplicates (an entry's position is its `u16` pack index on the wire); names
//! follow the logical-name grammar and are never used as file names. An entry with an unknown
//! `kind` (a newer server) is kept as [`EntryKind::Unknown`] so indices stay aligned, and skipped
//! by the client.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{Kind, Limits, Reject, Rule, hex, parse_sha256_hex, reject};

pub const FORMAT: u32 = 1;

#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    /// The server's `DISARM_VERSION`; informational (logged only).
    pub validator: u16,
    pub id: String,
    pub version: String,
    /// Sum of every entry's size.
    pub bytes: u64,
    pub entries: Vec<Entry>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub kind: EntryKind,
    pub sha256: [u8; 32],
    pub size: u64,
    /// Models only: model-space bounds computed by the validator.
    pub bounds: Option<[[f32; 3]; 2]>,
    /// Models only.
    pub collision: Collision,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Known(Kind),
    /// A kind this build does not know (a newer server): skipped, index kept.
    Unknown(String),
}

impl EntryKind {
    pub fn known(&self) -> Option<Kind> {
        match self {
            EntryKind::Known(k) => Some(*k),
            EntryKind::Unknown(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Collision {
    #[default]
    None,
    Box,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    format: u32,
    validator: u16,
    id: String,
    version: String,
    bytes: u64,
    entries: Vec<RawEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEntry {
    name: String,
    kind: String,
    sha256: String,
    size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bounds: Option<[[f32; 3]; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    collision: Option<Collision>,
}

/// Parses and validates manifest bytes.
pub fn parse(json: &[u8], limits: &Limits) -> Result<Manifest, Reject> {
    if json.len() as u64 > limits.manifest_max {
        return reject(Rule::ManifestLimit, format!("manifest of {} bytes: at most {}", json.len(), limits.manifest_max));
    }
    if !crate::bytes::json_depth_ok(json, 8) {
        return reject(Rule::ManifestJson, "manifest JSON nests deeper than 8 levels");
    }
    let raw: RawManifest = serde_json::from_slice(json).map_err(|e| Reject::new(Rule::ManifestJson, format!("manifest JSON: {e}")))?;
    if raw.format != FORMAT {
        return reject(Rule::ManifestField, format!("manifest format {}: this build reads format {FORMAT}", raw.format));
    }
    if raw.entries.len() as u64 > u64::from(limits.pack_entries_max) {
        return reject(Rule::ManifestLimit, format!("{} entries: at most {}", raw.entries.len(), limits.pack_entries_max));
    }
    // Only models may spell out `collision`; remember who did before the entries are converted.
    let collision_explicit: Vec<bool> = raw.entries.iter().map(|e| e.collision.is_some()).collect();
    let entries = raw
        .entries
        .into_iter()
        .map(|e| {
            let kind = match Kind::parse(&e.kind) {
                Some(k) => EntryKind::Known(k),
                None => EntryKind::Unknown(e.kind),
            };
            let sha256 = parse_sha256_hex(&e.sha256)
                .ok_or_else(|| Reject::new(Rule::ManifestHash, format!("entry {:?}: sha256 must be 64 lowercase hex characters", e.name)))?;
            Ok(Entry { name: e.name, kind, sha256, size: e.size, bounds: e.bounds, collision: e.collision.unwrap_or_default() })
        })
        .collect::<Result<Vec<_>, Reject>>()?;
    let m = Manifest { validator: raw.validator, id: raw.id, version: raw.version, bytes: raw.bytes, entries };
    validate(&m, limits, &collision_explicit)?;
    Ok(m)
}

impl Manifest {
    /// Builds a manifest from unsorted entries (server start): sorts by name, sums sizes,
    /// validates, and returns it with the exact JSON bytes to serve.
    pub fn build(id: &str, version: &str, mut entries: Vec<Entry>, limits: &Limits) -> Result<(Manifest, Vec<u8>), Reject> {
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let bytes = entries.iter().try_fold(0u64, |acc, e| acc.checked_add(e.size)).unwrap_or(u64::MAX);
        let m = Manifest { validator: crate::DISARM_VERSION, id: id.to_owned(), version: version.to_owned(), bytes, entries };
        let json = m.to_json();
        // The built bytes must pass the client's parser.
        let back = parse(&json, limits)?;
        Ok((back, json))
    }

    /// The canonical JSON for this manifest.
    pub fn to_json(&self) -> Vec<u8> {
        let raw = RawManifest {
            format: FORMAT,
            validator: self.validator,
            id: self.id.clone(),
            version: self.version.clone(),
            bytes: self.bytes,
            entries: self
                .entries
                .iter()
                .map(|e| RawEntry {
                    name: e.name.clone(),
                    kind: match &e.kind {
                        EntryKind::Known(k) => k.as_str().to_owned(),
                        EntryKind::Unknown(s) => s.clone(),
                    },
                    sha256: hex(&e.sha256),
                    size: e.size,
                    bounds: e.bounds,
                    collision: (e.collision != Collision::None).then_some(e.collision),
                })
                .collect(),
        };
        serde_json::to_vec(&raw).unwrap_or_default()
    }

    /// The pack index of a logical name (entries are sorted, so this is a binary search).
    pub fn index_of(&self, name: &str) -> Option<u16> {
        self.entries.binary_search_by(|e| e.name.as_str().cmp(name)).ok().and_then(|i| u16::try_from(i).ok())
    }
}

fn validate(m: &Manifest, limits: &Limits, collision_explicit: &[bool]) -> Result<(), Reject> {
    if !valid_pack_id(&m.id) {
        return reject(Rule::ManifestId, format!("pack id {:?} must match ^[a-z0-9][a-z0-9-]{{0,47}}$", m.id));
    }
    if !valid_version(&m.version, limits) {
        return reject(Rule::ManifestField, format!("version must be 1..={} printable ASCII characters", limits.version_len_max));
    }
    let mut total = 0u64;
    let mut by_hash: BTreeMap<[u8; 32], (&EntryKind, u64)> = BTreeMap::new();
    let mut prev: Option<&str> = None;
    for (i, e) in m.entries.iter().enumerate() {
        if !valid_name(&e.name) {
            return reject(Rule::ManifestName, format!("entry {i}: name {:?} breaks the logical-name rule {NAME_RULE}", e.name));
        }
        if let Some(p) = prev
            && p >= e.name.as_str()
        {
            let why = if p == e.name { "duplicate name" } else { "entries are not sorted by name" };
            return reject(Rule::ManifestOrder, format!("entry {i} {:?}: {why}", e.name));
        }
        prev = Some(&e.name);
        let max = match &e.kind {
            EntryKind::Known(k) => k.file_max(limits),
            EntryKind::Unknown(s) => {
                if s.is_empty() || s.len() > 32 || !s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_') {
                    return reject(Rule::ManifestField, format!("entry {:?}: kind {s:?} is not a kind name", e.name));
                }
                limits.pack_total_max
            }
        };
        if e.size == 0 || e.size > max {
            return reject(Rule::ManifestSize, format!("entry {:?}: size {} is outside 1..={max}", e.name, e.size));
        }
        let is_model = e.kind == EntryKind::Known(Kind::Model);
        match (&e.bounds, is_model) {
            (None, true) => return reject(Rule::ManifestField, format!("model entry {:?} has no bounds", e.name)),
            (Some(_), false) if e.kind.known().is_some() => {
                return reject(Rule::ManifestField, format!("entry {:?}: only models have bounds", e.name));
            }
            (Some(b), _) => {
                let ext = limits.model_extent_m;
                let ok = b.iter().flatten().all(|v| v.is_finite() && v.abs() <= ext) && (0..3).all(|c| b[0][c] <= b[1][c]);
                if !ok {
                    return reject(Rule::ManifestField, format!("entry {:?}: bounds must be finite, within +-{ext} m, min <= max", e.name));
                }
            }
            (None, false) => {}
        }
        if !is_model && collision_explicit.get(i).copied().unwrap_or(false) && e.kind.known().is_some() {
            return reject(Rule::ManifestField, format!("entry {:?}: only models have collision", e.name));
        }
        if let Some((k, size)) = by_hash.get(&e.sha256) {
            if **k != e.kind {
                return reject(Rule::ManifestHash, format!("entry {:?}: the same file is listed under two kinds", e.name));
            }
            if *size != e.size {
                return reject(Rule::ManifestHash, format!("entry {:?}: the same hash is listed with two sizes", e.name));
            }
        } else {
            by_hash.insert(e.sha256, (&e.kind, e.size));
        }
        total = total.saturating_add(e.size);
    }
    if total > limits.pack_total_max {
        return reject(Rule::ManifestLimit, format!("pack total {total} bytes: at most {}", limits.pack_total_max));
    }
    if total != m.bytes {
        return reject(Rule::ManifestSize, format!("manifest says {} bytes, the entries sum to {total}", m.bytes));
    }
    Ok(())
}

pub const NAME_RULE: &str = "^[a-z0-9][a-z0-9_-]{0,31}(/[a-z0-9][a-z0-9_-]{0,31}){0,3}$";

/// Segments that are device names on Windows; refused so a name can never be mistaken for one.
const RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4",
    "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// The logical-name grammar ([`NAME_RULE`]), plus no Windows device names as segments.
pub fn valid_name(s: &str) -> bool {
    let segs: Vec<&str> = s.split('/').collect();
    if segs.is_empty() || segs.len() > 4 {
        return false;
    }
    segs.iter().all(|seg| {
        let b = seg.as_bytes();
        let first_ok = b.first().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
        first_ok
            && b.len() <= 32
            && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
            && !RESERVED.contains(seg)
    })
}

/// `^[a-z0-9][a-z0-9-]{0,47}$`, the plugin id rule.
pub fn valid_pack_id(s: &str) -> bool {
    let b = s.as_bytes();
    b.first().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && b.len() <= 48
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// Display text: printable ASCII only (no control characters, no bidi tricks).
pub fn valid_version(s: &str, limits: &Limits) -> bool {
    !s.is_empty() && s.len() <= limits.version_len_max && s.bytes().all(|b| (0x20..=0x7E).contains(&b))
}
