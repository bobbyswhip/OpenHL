// SPDX-License-Identifier: AGPL-3.0-or-later
//! Server-side pack folder rules (§7.1), feature `host`. Still pure: the server walks the folder
//! (no symlinks, canonicalised paths) and hands each relative path and `pack.toml`'s text here.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::manifest::{Collision, valid_name, valid_pack_id, valid_version};
use crate::{Kind, Limits, Reject, Rule, reject};

/// `pack.toml`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackToml {
    pub pack: PackSection,
    /// Per-model options, keyed by logical name.
    #[serde(default)]
    pub models: BTreeMap<String, ModelOptions>,
    /// Static props spawned at server start.
    #[serde(default)]
    pub place: Vec<Place>,
    /// Region music overrides.
    #[serde(default)]
    pub region_music: Vec<RegionMusic>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackSection {
    pub id: String,
    pub version: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelOptions {
    #[serde(default)]
    pub collision: Collision,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    pub model: String,
    /// World metres.
    pub pos: [f32; 3],
    /// Degrees.
    #[serde(default)]
    pub yaw: f32,
    #[serde(default)]
    pub collide: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegionMusic {
    pub region: String,
    pub track: String,
}

/// Parses and checks `pack.toml` (names against the grammar; which names exist is checked by the
/// server once the folder is scanned).
pub fn parse_pack_toml(text: &str, limits: &Limits) -> Result<PackToml, Reject> {
    let t: PackToml = toml::from_str(text).map_err(|e| Reject::new(Rule::ManifestField, format!("pack.toml: {e}")))?;
    if !valid_pack_id(&t.pack.id) {
        return reject(Rule::ManifestId, format!("pack.toml: id {:?} must match ^[a-z0-9][a-z0-9-]{{0,47}}$", t.pack.id));
    }
    if !valid_version(&t.pack.version, limits) {
        return reject(Rule::ManifestField, format!("pack.toml: version must be 1..={} printable ASCII characters", limits.version_len_max));
    }
    for name in t.models.keys().chain(t.place.iter().map(|p| &p.model)).chain(t.region_music.iter().map(|r| &r.track)) {
        if !valid_name(name) {
            return reject(Rule::ManifestName, format!("pack.toml: {name:?} breaks the logical-name rule {}", crate::manifest::NAME_RULE));
        }
    }
    for p in &t.place {
        if !p.pos.iter().chain(std::iter::once(&p.yaw)).all(|v| v.is_finite()) {
            return reject(Rule::ManifestField, format!("pack.toml: place {:?} has a non-finite position or yaw", p.model));
        }
    }
    Ok(t)
}

/// Maps a path relative to the pack folder (`/`-separated) to its kind and logical name:
/// `models/fair/carousel.glb` -> (`Model`, `fair/carousel`). `Ok(None)` for files outside the four
/// kind folders (`pack.toml`, notes) which the server ignores with a warning.
pub fn asset_path(rel: &str) -> Result<Option<(Kind, String)>, Reject> {
    let Some((top, rest)) = rel.split_once('/') else { return Ok(None) };
    let (kind, ext) = match top {
        "models" => (Kind::Model, ".glb"),
        "sounds" => (Kind::Sound, ".ogg"),
        "music" => (Kind::Music, ".ogg"),
        "images" => (Kind::Image, ".png"),
        _ => return Ok(None),
    };
    let Some(name) = rest.strip_suffix(ext) else {
        return reject(Rule::PackPath, format!("{rel}: {top}/ holds only {ext} files"));
    };
    if !valid_name(name) {
        return reject(Rule::PackPath, format!("{rel}: name {name:?} breaks the logical-name rule {}", crate::manifest::NAME_RULE));
    }
    Ok(Some((kind, name.to_owned())))
}
