//! `vo_index.json` (`hlconv vo`, docs/design/M4c-voices.md): line id -> speaker/ogg/lipsync/subtitle.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::Context;
use bevy::prelude::Resource;
use serde::Deserialize;

#[derive(Deserialize, Debug, Clone)]
struct IndexJson {
    format: u32,
    #[expect(dead_code)] // informational (stderr summary at build time); not needed at runtime
    locale: String,
    lines: HashMap<String, LineJson>,
}

#[derive(Deserialize, Debug, Clone)]
struct LineJson {
    speaker: String,
    /// Relative to [`VoiceIndex::dir`]; absent when this line's audio couldn't be resolved
    /// (`hlconv vo`'s duration-match heuristic — see VoiceExport.cs).
    ogg: Option<String>,
    /// Relative to [`VoiceIndex::dir`].
    lipsync: Option<String>,
    subtitle: Option<String>,
    duration_ms: Option<f64>,
}

/// One playable line.
#[derive(Debug, Clone)]
pub struct VoiceLine {
    pub speaker: String,
    /// Absolute path (kira reads files directly, no asset server involved).
    pub ogg: Option<PathBuf>,
    /// Path relative to [`VoiceIndex::dir`] — the `voiceclip://` asset source is rooted there
    /// ([`crate::voice::register_source`]), so a loader wants `format!("voiceclip://{lipsync}")`.
    pub lipsync: Option<String>,
    pub subtitle: Option<String>,
    pub duration_s: f32,
}

/// Loaded `vo_index.json`, keyed by `LineID` (e.g. `abrahamronen_10668`).
#[derive(Resource, Debug, Clone)]
pub struct VoiceIndex {
    /// Folder holding `vo_index.json` (media/lipsync paths are relative to it).
    #[allow(dead_code)] // kept for callers/tests that need to resolve a path themselves
    pub dir: PathBuf,
    lines: HashMap<String, VoiceLine>,
}

impl VoiceIndex {
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join("vo_index.json");
        let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let j: IndexJson = serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        anyhow::ensure!(j.format == 1, "vo_index.json format {} (expected 1)", j.format);
        let lines = j
            .lines
            .into_iter()
            .map(|(id, l)| {
                (
                    id,
                    VoiceLine {
                        speaker: l.speaker,
                        ogg: l.ogg.map(|p| dir.join(p)),
                        lipsync: l.lipsync,
                        subtitle: l.subtitle,
                        duration_s: (l.duration_ms.unwrap_or(0.0) / 1000.0) as f32,
                    },
                )
            })
            .collect();
        Ok(Self { dir: dir.to_path_buf(), lines })
    }

    /// `<cache>\<build>\vo` (where `hlconv vo` writes by default).
    pub fn default_dir() -> anyhow::Result<PathBuf> {
        let install = hlassets::locate::find_install().context("finding the game install (for the cache build id)")?;
        Ok(hlassets::locate::cache_dir(&install.build_id)?.join("vo"))
    }

    /// An index filled at runtime instead of from `vo_index.json`: lines resolved natively from
    /// the install as NPCs speak them (`net::voices`), lip-sync paths relative to `dir`.
    pub fn empty(dir: &Path) -> Self {
        Self { dir: dir.to_path_buf(), lines: HashMap::new() }
    }

    pub fn insert(&mut self, line_id: String, line: VoiceLine) {
        self.lines.insert(line_id, line);
    }

    pub fn line(&self, line_id: &str) -> Option<&VoiceLine> {
        self.lines.get(line_id)
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    #[allow(dead_code)] // pairs with `len` (clippy::len_without_is_empty)
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}
