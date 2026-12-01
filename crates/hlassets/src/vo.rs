//! HL's voice lines, natively (docs/design/M4c-voices.md, docs/design/npc-schedules.md "Voices"):
//! the runtime replacement for `hlconv vo`'s index, one speaker at a time.
//!
//! - **Lines** are discovered asset-tree-first: every lip-sync `AnimSequence`
//!   `/Game/Animation/LipSync/<locale>/<speaker>/anim_<speaker>_<id>` is a line `<speaker>_<id>`,
//!   its `SequenceLength` the line's duration.
//! - **Audio**: the speaker's dialogue bank `<locale>/dialogue_<speaker>.bnk` holds one bare Sound per
//!   line (no Event, GUID-hashed ids), and HL's real line → media join is the locale's
//!   `waveinfo.bin` ([`crate::waveinfo`]): a table keyed by a base-131 hash of the line id giving the
//!   media id, its Sound and its length. [`speaker_lines`] resolves every line through it
//!   (`VoLine::joined`); on the 250-line transcript-verified truth set that is 100 % right. Only a line
//!   the table does not know (none seen) falls back to pairing by **duration** plus the bank's scene
//!   grouping ([`match_lines`]), whose gap over [`LOW_CONFIDENCE_MS`] is flagged; that heuristic was
//!   about 34 % right on the same set, because the lip-sync `SequenceLength` runs [`LIPSYNC_PAD_S`]
//!   (+/- [`PAD_SD_S`]) longer than the media and a speaker's lines are dense in length. Coverage of
//!   both paths is logged per speaker.
//! - **Subtitles**: `DEV_SGX_Line_Overrides` transcripts (sparse: ~4k of ~31k lines).
//!
//! Engine-neutral: callers play the `.ogg` (`SfxCache::ogg_path_in`) and load the lip-sync clip
//! through the skeletal cache themselves.

use std::collections::HashMap;

use anyhow::Result;

use crate::{
    props::Value,
    provider::Provider,
    sfx::SfxCache,
    waveinfo::WaveInfo,
    wwise::Obj,
    zen::Object,
};

/// A duration match further off than this is kept but flagged.
pub const LOW_CONFIDENCE_MS: f32 = 250.0;

/// How much longer a line's lip-sync `SequenceLength` is than its audio, typically (s). Measured on
/// 250 lines whose audio was identified by transcript: mean 0.43 s, sd [`PAD_SD_S`], never negative.
pub const LIPSYNC_PAD_S: f32 = 0.43;
/// Spread of the lip-sync-minus-audio length (s).
pub const PAD_SD_S: f32 = 0.14;
/// Cost of a line leaving its scene group for another, in squared-sd units (see [`match_lines`]).
const GROUP_JUMP_COST: f32 = 4.0;
/// A line/group length disagreement is capped at this many squared sds, so one odd line cannot drag its neighbours.
const LENGTH_COST_CAP: f32 = 9.0;

/// One voice line of a speaker.
#[derive(Clone, Debug, PartialEq)]
pub struct VoLine {
    /// `LineID`, e.g. `abrahamronen_10668`.
    pub id: String,
    /// The lip-sync `AnimSequence` package.
    pub lipsync: String,
    /// Its length (s).
    pub duration: f32,
    /// The paired dialogue-bank media, and how far its length was from the line's (ms, after the
    /// expected [`LIPSYNC_PAD_S`]).
    pub media: Option<(u32, f32)>,
    /// `true` when `media` came from HL's own `waveinfo.bin` table (a certain join); `false` when it
    /// was paired by duration ([`match_lines`]) or there is no media.
    pub joined: bool,
}

impl VoLine {
    /// A duration-paired line whose length gap exceeds [`LOW_CONFIDENCE_MS`]; never a joined one.
    pub fn low_confidence(&self) -> bool {
        !self.joined && self.media.is_some_and(|(_, d)| d > LOW_CONFIDENCE_MS)
    }
}

/// Every lip-sync line package of `speaker` (lowercase registry id, e.g. `t3studentgryffindormale1`)
/// in `locale`: (line id, package path), sorted by id.
pub fn lipsync_lines(p: &Provider, speaker: &str, locale: &str) -> Vec<(String, String)> {
    let prefix = format!("/game/animation/lipsync/{}/{}/anim_", locale.to_ascii_lowercase(), speaker.to_ascii_lowercase());
    let mut v: Vec<(String, String)> = p
        .packages()
        .filter(|(_, path, _)| path.to_ascii_lowercase().starts_with(&prefix))
        .filter_map(|(_, path, _)| {
            let leaf = path.rsplit('/').next()?;
            Some((leaf.strip_prefix("anim_").unwrap_or(leaf).to_ascii_lowercase(), path.to_owned()))
        })
        .collect();
    v.sort();
    v
}

/// The speakers with lip-sync lines in `locale` (lowercase folder names).
pub fn speakers(p: &Provider, locale: &str) -> Vec<String> {
    let prefix = format!("/game/animation/lipsync/{}/", locale.to_ascii_lowercase());
    let mut v: Vec<String> = p
        .packages()
        .filter_map(|(_, path, _)| {
            let l = path.to_ascii_lowercase();
            let rest = l.strip_prefix(&prefix)?;
            Some(rest.split('/').next()?.to_owned())
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

/// An `AnimSequence`'s `SequenceLength` (s).
pub fn anim_length(p: &Provider, package: &str) -> Option<f32> {
    let h = p.header_by_path(package).ok()?;
    let i = h.main_export()?;
    let o = Object::load(p, h, i).ok()?;
    match o.props.get("SequenceLength")? {
        Value::Float(f) => Some(*f),
        Value::Double(d) => Some(*d as f32),
        _ => None,
    }
}

/// A Wwise RIFF `.wem`'s length (s) from its header: `fmt ` sample rate and the Vorbis sample
/// count (`vorb` chunk, or the extended `fmt ` of newer banks), else PCM data size.
pub fn wem_duration(wem: &[u8]) -> Option<f32> {
    if wem.len() < 12 || &wem[0..4] != b"RIFF" || &wem[8..12] != b"WAVE" {
        return None;
    }
    let u16_at = |o: usize| wem.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |o: usize| wem.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (mut fmt, mut vorb, mut data) = (None, None, None);
    let mut o = 12;
    while o + 8 <= wem.len() {
        let id = &wem[o..o + 4];
        let size = u32_at(o + 4)? as usize;
        match id {
            b"fmt " => fmt = Some((o + 8, size)),
            b"vorb" => vorb = Some(o + 8),
            b"data" => data = Some(size),
            _ => {}
        }
        o += 8 + size + (size & 1);
    }
    let (f, fsize) = fmt?;
    let codec = u16_at(f)?;
    let channels = u16_at(f + 2)?.max(1) as u32;
    let rate = u32_at(f + 4)?;
    if rate == 0 {
        return None;
    }
    let samples = match (codec, vorb) {
        (0xFFFF, Some(v)) => u32_at(v)?,
        // Newer Wwise: the Vorbis header sits inside an extended `fmt ` (0x42 bytes).
        (0xFFFF, None) if fsize >= 0x1C => u32_at(f + 0x18)?,
        // PCM (16-bit).
        (1 | 0xFFFE, _) => data? as u32 / (2 * channels),
        _ => return None,
    };
    Some(samples as f32 / rate as f32)
}

/// Pairs lines with media by raw duration alone, closest pairs first (each used once): line id →
/// (media id, |difference| ms). The naive baseline: it ignores [`LIPSYNC_PAD_S`] and the bank's scene
/// grouping and so mispaired most lines; [`speaker_lines`] uses [`match_lines`].
pub fn match_durations(lines: &[(String, f32)], media: &[(u32, f32)]) -> HashMap<String, (u32, f32)> {
    let mut pairs: Vec<(f32, usize, usize)> = Vec::with_capacity(lines.len() * media.len().min(64));
    for (li, (_, ld)) in lines.iter().enumerate() {
        for (mi, (_, md)) in media.iter().enumerate() {
            pairs.push(((ld - md).abs() * 1000.0, li, mi));
        }
    }
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut used_l, mut used_m) = (vec![false; lines.len()], vec![false; media.len()]);
    let mut out = HashMap::new();
    for (d, li, mi) in pairs {
        if used_l[li] || used_m[mi] {
            continue;
        }
        used_l[li] = true;
        used_m[mi] = true;
        out.insert(lines[li].0.clone(), (media[mi].0, d));
    }
    out
}

/// The number a line id ends in (`eleazarfig_11595` -> 11595), for ordering a speaker's lines.
fn line_number(id: &str) -> u64 {
    id.rsplit('_').next().and_then(|n| n.parse().ok()).unwrap_or(u64::MAX)
}

/// Greedy closest-first pairing of the given line and media indices (each used once), after taking the
/// expected [`LIPSYNC_PAD_S`] off every line length. Fills `out` (line -> media) and `used`.
fn pair_closest(lines: &[(String, f32)], media: &[(u32, f32, u32)], li: &[usize], mi: &[usize], out: &mut HashMap<usize, usize>, used: &mut [bool]) {
    let mut pairs: Vec<(f32, usize, usize)> = Vec::with_capacity(li.len() * mi.len());
    for &l in li {
        for &m in mi {
            if !used[m] {
                pairs.push(((lines[l].1 - LIPSYNC_PAD_S - media[m].1).abs(), l, m));
            }
        }
    }
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    for (_, l, m) in pairs {
        if out.contains_key(&l) || used[m] {
            continue;
        }
        out.insert(l, m);
        used[m] = true;
    }
}

/// Pairs a speaker's lines with its dialogue-bank media: line id -> (media id, |length difference| ms,
/// after the expected [`LIPSYNC_PAD_S`]). `media` is (media id, length s, parent node id).
///
/// Length alone cannot do it (see the module docs), so each line is first placed in a scene
/// group: lines in id order walk the groups with a Viterbi pass, staying in a group is free and leaving
/// it costs [`GROUP_JUMP_COST`], and a line fits a group by how well some media in it matches the
/// line's length. Inside a group, lines then take its media closest-first; whatever a group could not
/// absorb (more lines than media) is paired closest-first against the media left over.
pub fn match_lines(lines: &[(String, f32)], media: &[(u32, f32, u32)]) -> HashMap<String, (u32, f32)> {
    if lines.is_empty() || media.is_empty() {
        return HashMap::new();
    }
    let mut groups: Vec<u32> = media.iter().map(|m| m.2).collect();
    groups.sort_unstable();
    groups.dedup();
    let gidx = |g: u32| groups.binary_search(&g).unwrap_or(0);
    let mut gmedia: Vec<Vec<usize>> = vec![vec![]; groups.len()];
    for (i, m) in media.iter().enumerate() {
        gmedia[gidx(m.2)].push(i);
    }
    let mut order: Vec<usize> = (0..lines.len()).collect();
    order.sort_by(|&a, &b| line_number(&lines[a].0).cmp(&line_number(&lines[b].0)).then_with(|| lines[a].0.cmp(&lines[b].0)));

    let (n, g) = (order.len(), groups.len());
    let mut cost = vec![0f32; g];
    let mut back = vec![0u32; n * g];
    let mut em = vec![0f32; g];
    for (r, &li) in order.iter().enumerate() {
        em.fill(LENGTH_COST_CAP);
        for m in media {
            let z = (lines[li].1 - LIPSYNC_PAD_S - m.1) / PAD_SD_S;
            let e = &mut em[gidx(m.2)];
            *e = e.min(z * z);
        }
        if r == 0 {
            cost.copy_from_slice(&em);
            continue;
        }
        let (best, best_cost) = cost.iter().copied().enumerate().min_by(|a, b| a.1.total_cmp(&b.1)).unwrap_or((0, 0.0));
        let jump = best_cost + GROUP_JUMP_COST;
        for k in 0..g {
            if cost[k] <= jump {
                back[r * g + k] = k as u32;
            } else {
                back[r * g + k] = best as u32;
                cost[k] = jump;
            }
            cost[k] += em[k];
        }
    }
    let mut cur = cost.iter().copied().enumerate().min_by(|a, b| a.1.total_cmp(&b.1)).map_or(0, |x| x.0);
    let mut line_group = vec![0usize; n];
    for r in (0..n).rev() {
        line_group[r] = cur;
        cur = back[r * g + cur] as usize;
    }

    let mut by_group: Vec<Vec<usize>> = vec![vec![]; g];
    for (r, &li) in order.iter().enumerate() {
        by_group[line_group[r]].push(li);
    }
    let (mut asg, mut used) = (HashMap::new(), vec![false; media.len()]);
    for (k, ls) in by_group.iter().enumerate() {
        pair_closest(lines, media, ls, &gmedia[k], &mut asg, &mut used);
    }
    let left_l: Vec<usize> = (0..lines.len()).filter(|l| !asg.contains_key(l)).collect();
    let left_m: Vec<usize> = (0..media.len()).filter(|&m| !used[m]).collect();
    pair_closest(lines, media, &left_l, &left_m, &mut asg, &mut used);
    asg.into_iter().map(|(l, m)| (lines[l].0.clone(), (media[m].0, (lines[l].1 - LIPSYNC_PAD_S - media[m].1).abs() * 1000.0))).collect()
}

/// The locale's `waveinfo.bin` ([`crate::waveinfo`]), read from beside `bank` (the loose files of a
/// locale folder are reachable through [`SfxCache::bank_bytes`] by exact mounted path).
pub fn waveinfo_for(sfx: &SfxCache, bank: &crate::sfx::LoadedBank) -> Result<WaveInfo> {
    let path = WaveInfo::path_beside(&bank.path);
    WaveInfo::parse(&sfx.bank_bytes(&path)?)
}

/// A speaker's lines with their media (`sfx` for the dialogue bank; `None` → no audio pairing).
///
/// Every line is first resolved through the locale's `waveinfo.bin` (HL's own join, see the module
/// docs; the record must name a Sound or media the speaker's bank actually has). Whatever the table
/// cannot place — or every line, if the table is missing — is paired by duration against the media
/// the join left over ([`match_lines`]). Per-speaker coverage of both paths is logged on stderr.
pub fn speaker_lines(p: &Provider, sfx: Option<&SfxCache>, speaker: &str, locale: &str) -> Result<Vec<VoLine>> {
    let found = lipsync_lines(p, speaker, locale);
    let lines: Vec<(String, f32, String)> = found.into_iter().filter_map(|(id, pkg)| anim_length(p, &pkg).map(|d| (id, d, pkg))).collect();
    let mut joined: HashMap<String, (u32, f32)> = HashMap::new();
    let mut matches = HashMap::new();
    if let Some(sfx) = sfx {
        let bank = sfx.dialogue_bank(locale, speaker)?;
        // (media id, parent scene node), one per media id; and the bank's Sound ids.
        let mut ids: Vec<(u32, u32)> = vec![];
        let mut nodes: Vec<u32> = vec![];
        for (id, o) in &bank.bank.objects {
            if let Obj::Sound(s) = o {
                ids.push((s.source_id, s.base.parent));
                nodes.push(*id);
            }
        }
        ids.sort_unstable();
        ids.dedup_by_key(|x| x.0);
        nodes.sort_unstable();
        let has_media = |m: u32| ids.binary_search_by_key(&m, |x| x.0).is_ok();

        // `OPENHL_VO_NO_WAVEINFO=1` (dev): measure the duration fallback alone (`vo_truth_eval`).
        let table = if std::env::var_os("OPENHL_VO_NO_WAVEINFO").is_some() {
            None
        } else {
            match waveinfo_for(sfx, &bank) {
                Ok(t) => Some(t),
                Err(e) => {
                    eprintln!("vo: {speaker}: no usable waveinfo.bin beside {} ({e:#}); pairing every line by duration", bank.path);
                    None
                }
            }
        };
        let mut unknown_to_bank = 0usize;
        if let Some(t) = &table {
            for (id, duration, _) in &lines {
                let Some(r) = t.get(id) else { continue };
                if !(has_media(r.media_id) || nodes.binary_search(&r.node_id).is_ok()) {
                    unknown_to_bank += 1;
                    continue;
                }
                let gap = (duration - LIPSYNC_PAD_S - r.duration_ms as f32 / 1000.0).abs() * 1000.0;
                joined.insert(id.clone(), (r.media_id, gap));
            }
        }
        // Duration fallback over what the join left: its lines against the media no joined line took.
        // Not for a family bank (`SfxCache::family_dialogue_bank_path`): its free media are other
        // voices' lines, so a length match there would put the wrong voice in this one's mouth.
        let family = !bank.path.to_ascii_lowercase().ends_with(&format!("dialogue_{}.bnk", speaker.to_ascii_lowercase()));
        let left: Vec<(String, f32)> = lines.iter().filter(|(id, ..)| !joined.contains_key(id)).map(|(id, d, _)| (id.clone(), *d)).collect();
        if !left.is_empty() && !family {
            let taken: std::collections::HashSet<u32> = joined.values().map(|m| m.0).collect();
            let mut media: Vec<(u32, f32, u32)> = vec![];
            for (id, parent) in ids.iter().filter(|(m, _)| !taken.contains(m)) {
                if let Ok(w) = sfx.media_bytes(&bank, *id)
                    && let Some(d) = wem_duration(&w)
                {
                    media.push((*id, d, *parent));
                }
            }
            matches = match_lines(&left, &media);
        }
        eprintln!(
            "vo: {speaker}: {} lines, {} joined via waveinfo.bin, {} paired by duration, {} without media{}",
            lines.len(),
            joined.len(),
            matches.len(),
            lines.len() - joined.len() - matches.len(),
            if unknown_to_bank > 0 { format!(" ({unknown_to_bank} table hits named media/Sounds this bank lacks)") } else { String::new() }
        );
    }
    Ok(lines
        .into_iter()
        .map(|(id, duration, lipsync)| match joined.get(&id) {
            Some(&m) => VoLine { media: Some(m), joined: true, id, lipsync, duration },
            None => VoLine { media: matches.get(&id).copied(), joined: false, id, lipsync, duration },
        })
        .collect())
}

/// What a line is good for, from its subtitle text (HL's dictionary covers every voiced line):
/// the server picks greetings when a player comes close, reactions after a spell lands nearby,
/// chatter otherwise (docs/design/npc-schedules.md "Voices").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LineUse {
    Greeting,
    Reaction,
    /// A line of an ambient conversation (a turn of the story / argument).
    Chatter,
    /// A listener's short interjection ("Mm.", "What?", "Really?", "(chuckles)") between turns.
    Interjection,
}

/// Context a line talks about (bit flags), for contextual barks: time of day, weather, a house.
pub mod tag {
    pub const MORNING: u16 = 1;
    pub const EVENING: u16 = 2;
    pub const NIGHT: u16 = 4;
    pub const RAIN: u16 = 8;
    pub const SNOW: u16 = 16;
    pub const COLD: u16 = 32;
    /// `HOUSE << i` for house i (Gryffindor, Hufflepuff, Ravenclaw, Slytherin).
    pub const HOUSE: u16 = 64;
}

/// The context tags of a line's text (see [`tag`]).
pub fn line_tags(text: &str) -> u16 {
    let t = text.to_ascii_lowercase();
    let w = |k: &str| t.split(|c: char| !c.is_ascii_alphabetic()).any(|x| x == k);
    let mut f = 0;
    if w("morning") || w("breakfast") {
        f |= tag::MORNING;
    }
    if w("evening") || w("dinner") || w("supper") {
        f |= tag::EVENING;
    }
    if w("night") || w("tonight") || w("curfew") || w("bedtime") {
        f |= tag::NIGHT;
    }
    if w("rain") || w("raining") || w("wet") || w("drizzle") || w("umbrella") {
        f |= tag::RAIN;
    }
    if w("snow") || w("snowing") || w("snowball") {
        f |= tag::SNOW;
    }
    if w("cold") || w("freezing") || w("chilly") {
        f |= tag::COLD;
    }
    for (i, h) in ["gryffindor", "hufflepuff", "ravenclaw", "slytherin"].iter().enumerate() {
        if t.contains(h) {
            f |= tag::HOUSE << i;
        }
    }
    f
}

/// Classifies a line by its text and length.
pub fn line_use(text: &str, duration: f32) -> LineUse {
    let t = text.trim().to_ascii_lowercase();
    let starts = |p: &str| t.starts_with(p) && t[p.len()..].chars().next().is_none_or(|c| !c.is_ascii_alphabetic());
    const GREET: [&str; 12] = ["hello", "hi", "hey there", "morning", "good morning", "good afternoon", "good evening", "evening", "afternoon", "greetings", "welcome", "good day"];
    if GREET.iter().any(|g| starts(g)) && duration <= 4.0 {
        return LineUse::Greeting;
    }
    const REACT: [&str; 16] = ["what", "watch it", "watch out", "careful", "ow", "oi", "hey", "stop", "whoa", "blimey", "merlin", "good heavens", "look out", "ah", "oh", "honestly"];
    if duration <= 2.5 && (t.ends_with('!') || t.ends_with('?')) && REACT.iter().any(|g| starts(g)) {
        return LineUse::Reaction;
    }
    let words = t.split_whitespace().filter(|w| w.chars().any(|c| c.is_ascii_alphabetic())).count();
    if duration <= 1.8 && (words <= 3 || t.starts_with('(')) {
        return LineUse::Interjection;
    }
    LineUse::Chatter
}

/// `DEV_SGX_Line_Overrides` transcripts for `locale` (line id → text; the manual transcript wins).
pub fn transcripts(db: &rusqlite::Connection, locale: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(mut st) = db.prepare("SELECT LineID, Language, ManualTranscript, OriginalTranscript FROM DEV_SGX_Line_Overrides") else { return out };
    let rows = st.query_map([], |r| {
        Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?))
    });
    let lang = locale.split('-').next().unwrap_or(locale).to_ascii_lowercase();
    if let Ok(rows) = rows {
        for (id, l, manual, orig) in rows.flatten() {
            let (Some(id), Some(l)) = (id, l) else { continue };
            if !l.to_ascii_lowercase().starts_with(&lang) {
                continue;
            }
            if let Some(t) = manual.filter(|t| !t.trim().is_empty()).or(orig.filter(|t| !t.trim().is_empty())) {
                out.insert(id.to_ascii_lowercase(), t);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closest_pairs_first() {
        let lines = vec![("a".to_owned(), 1.0), ("b".to_owned(), 2.0), ("c".to_owned(), 5.0)];
        let media = vec![(10, 2.05), (11, 0.98), (12, 9.0)];
        let m = match_durations(&lines, &media);
        assert_eq!(m["a"].0, 11);
        assert_eq!(m["b"].0, 10);
        assert_eq!(m["c"].0, 12);
        assert!(m["c"].1 > LOW_CONFIDENCE_MS);
    }

    #[test]
    fn scene_grouping_beats_length_alone() {
        // Two scenes with near-identical short lines: A = {2.0, 3.5} s, B = {2.05, 5.0} s. Lip-sync runs
        // LIPSYNC_PAD_S long. Line 100's audio is B's 2.05 s, but A's 2.0 s is the closer length; its
        // neighbour 101 (5.0 s) can only be B, so 100 belongs to B too. Line 103 (A's 2.0 s) is the
        // other near-tie.
        let media = vec![(10, 2.0, 1), (11, 3.5, 1), (12, 2.05, 2), (13, 5.0, 2)];
        let lines = vec![
            ("x_100".to_owned(), 2.05 + LIPSYNC_PAD_S - 0.05),
            ("x_101".to_owned(), 5.0 + LIPSYNC_PAD_S),
            ("x_102".to_owned(), 3.5 + LIPSYNC_PAD_S),
            ("x_103".to_owned(), 2.0 + LIPSYNC_PAD_S + 0.02),
        ];
        let m = match_lines(&lines, &media);
        assert_eq!(m["x_100"].0, 12, "scene neighbour 101 pins line 100 to scene B");
        assert_eq!(m["x_101"].0, 13);
        assert_eq!(m["x_102"].0, 11);
        assert_eq!(m["x_103"].0, 10);
    }

    #[test]
    fn lipsync_padding_is_taken_off_and_every_media_used_once() {
        // One scene: lengths are the media's plus the pad, so every gap is ~0 (not ~430 ms) and
        // nothing is flagged low-confidence.
        let media = vec![(1, 1.0, 7), (2, 4.0, 7), (3, 9.0, 7)];
        let lines = vec![("s_1".to_owned(), 9.0 + LIPSYNC_PAD_S), ("s_2".to_owned(), 1.0 + LIPSYNC_PAD_S), ("s_3".to_owned(), 4.0 + LIPSYNC_PAD_S)];
        let m = match_lines(&lines, &media);
        assert_eq!((m["s_1"].0, m["s_2"].0, m["s_3"].0), (3, 1, 2));
        assert!(m.values().all(|(_, gap)| *gap < 1.0), "{m:?}");
        let mut ids: Vec<u32> = m.values().map(|v| v.0).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 3);
    }

    #[test]
    fn more_lines_than_media_and_empty_inputs() {
        let media = vec![(1, 2.0, 1)];
        let lines = vec![("a_1".to_owned(), 2.5), ("a_2".to_owned(), 2.4)];
        let m = match_lines(&lines, &media);
        assert_eq!(m.len(), 1, "one media serves one line");
        assert!(match_lines(&[], &media).is_empty());
        assert!(match_lines(&lines, &[]).is_empty());
    }

    #[test]
    fn joined_lines_are_never_low_confidence() {
        let l = VoLine { id: "a_1".into(), lipsync: String::new(), duration: 5.0, media: Some((1, 900.0)), joined: true };
        assert!(!l.low_confidence());
        let l = VoLine { joined: false, ..l };
        assert!(l.low_confidence());
        let l = VoLine { media: None, ..l };
        assert!(!l.low_confidence());
    }

    /// HL's `waveinfo.bin` join against a real install (skipped without one): every Sound of a speaker's
    /// bank has a record whose media is that Sound's source, and the media's own RIFF `labl` is a line
    /// id that hashes to the record's key and resolves back to the same media.
    #[test]
    fn waveinfo_join_matches_bank_and_wem_labels() {
        let Ok(install) = crate::locate::find_install() else { return };
        let Ok(sfx) = SfxCache::open(&install) else { return };
        let bank = sfx.dialogue_bank("en-us", "aesopsharp").expect("aesopsharp dialogue bank");
        let table = waveinfo_for(&sfx, &bank).expect("waveinfo.bin beside the bank");
        assert!(table.len() > 40_000, "{} records", table.len());
        let by_node: HashMap<u32, &crate::waveinfo::Record> = table.records().map(|r| (r.node_id, r)).collect();
        let (mut sounds, mut checked) = (0, 0);
        // Sorted, so the same Sounds are label-checked on every run (labels vary in case, e.g.
        // `AesopSharp_00434-03`; `line_key` lowercases).
        let mut objects: Vec<_> = bank.bank.objects.iter().collect();
        objects.sort_by_key(|(id, _)| **id);
        for (id, o) in objects {
            let Obj::Sound(s) = o else { continue };
            sounds += 1;
            let r = by_node.get(id).unwrap_or_else(|| panic!("Sound {id} has no waveinfo record"));
            assert_eq!(r.media_id, s.source_id, "Sound {id}");
            if checked < 100_000 {
                let wem = sfx.media_bytes(&bank, s.source_id).expect("media");
                let label = crate::waveinfo::wem_label(&wem).expect("labl marker");
                assert!(label.to_ascii_lowercase().starts_with("aesopsharp_"), "{label}");
                assert_eq!(crate::waveinfo::line_key(&label), r.key, "{label}");
                assert_eq!(table.get(&label).map(|x| x.media_id), Some(s.source_id));
                let dur = wem_duration(&wem).expect("duration");
                assert!((dur - r.duration_ms as f32 / 1000.0).abs() < 0.2, "{label}: wem {dur} s vs table {} ms", r.duration_ms);
                checked += 1;
            }
        }
        assert!(sounds > 100 && checked == sounds, "{sounds} sounds, {checked} checked");
    }

    #[test]
    fn line_uses() {
        assert_eq!(line_use("Hello there.", 1.2), LineUse::Greeting);
        assert_eq!(line_use("Good morning!", 1.0), LineUse::Greeting);
        assert_eq!(line_use("Hiking is fun.", 2.0), LineUse::Chatter);
        assert_eq!(line_use("What?", 1.2), LineUse::Reaction);
        assert_eq!(line_use("Watch it!", 0.9), LineUse::Reaction);
        assert_eq!(line_use("What a fun game.", 1.8), LineUse::Chatter);
        assert_eq!(line_use("Mm.", 0.8), LineUse::Interjection);
        assert_eq!(line_use("(chuckles)", 1.0), LineUse::Interjection);
        assert_eq!(line_use("Precisely.", 1.1), LineUse::Interjection);
        assert_ne!(line_use("The greenhouse door sticks whenever it rains.", 3.2), LineUse::Interjection);
        assert_eq!(line_tags("Bit chilly this morning, isn't it?"), tag::MORNING | tag::COLD);
        assert_eq!(line_tags("Typical Slytherin."), tag::HOUSE << 3);
        assert_eq!(line_use("Whatever you say?", 2.0), LineUse::Chatter);
        assert_eq!(line_use("Oh, how exciting!", 3.3), LineUse::Chatter);
    }

    #[test]
    fn wem_vorbis_and_pcm_lengths() {
        // RIFF/WAVE with a 0x42-byte Vorbis `fmt ` (sample count at +0x18) and a PCM one.
        let mut w = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        w.extend_from_slice(&0x42u32.to_le_bytes());
        let mut f = vec![0u8; 0x42];
        f[0..2].copy_from_slice(&0xFFFFu16.to_le_bytes());
        f[2..4].copy_from_slice(&1u16.to_le_bytes());
        f[4..8].copy_from_slice(&48_000u32.to_le_bytes());
        f[0x18..0x1C].copy_from_slice(&96_000u32.to_le_bytes());
        w.extend_from_slice(&f);
        assert_eq!(wem_duration(&w), Some(2.0));
        let mut pcm = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        pcm.extend_from_slice(&16u32.to_le_bytes());
        let mut f = vec![0u8; 16];
        f[0..2].copy_from_slice(&1u16.to_le_bytes());
        f[2..4].copy_from_slice(&2u16.to_le_bytes());
        f[4..8].copy_from_slice(&24_000u32.to_le_bytes());
        pcm.extend_from_slice(&f);
        pcm.extend_from_slice(b"data");
        pcm.extend_from_slice(&96_000u32.to_le_bytes());
        pcm.extend(std::iter::repeat_n(0u8, 8));
        assert_eq!(wem_duration(&pcm), Some(1.0));
    }
}
