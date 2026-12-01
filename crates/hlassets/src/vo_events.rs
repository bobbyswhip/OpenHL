//! HL's combat barks as voice lines (docs/design/enemies.md "Combat voice"): which of a voice's
//! lip-sync lines a Wwise **DialogueEvent** (`VO_Enemy_Aggro`, `VO_Enemy_Taunt`,
//! `VO_Enemy_Witness_Comrade_Death`, ...) can play.
//!
//! HL fires these events natively (the names are compiled into the game binary) with the speaker as
//! the event's one argument; the decision tree's leaves are bare `Sound`s in the speaker family's
//! dialogue bank (`<locale>/dialogue_darkwizard.bnk` holds all six dark-wizard voices). The join to a
//! speaker is HL's own `waveinfo.bin` (a line id -> the bank `Sound` / media that plays it, see
//! [`crate::waveinfo`]): a voice's line belongs to an event when its record names one of the event's
//! leaves. The result is ordinary `LineID`s (`darkwizardmalea_12345`), so whoever plays them uses the
//! usual voice path (positional audio, lip-sync, subtitle).

use std::collections::HashMap;

use anyhow::Result;

use crate::{
    provider::Provider,
    sfx::SfxCache,
    vo::{LIPSYNC_PAD_S, lipsync_lines, waveinfo_for},
    wwise::{Obj, names::fnv},
};

/// One playable bark line.
#[derive(Clone, Debug, PartialEq)]
pub struct EventLine {
    /// `LineID`, e.g. `darkwizardmalea_12345`.
    pub id: String,
    /// Its length (s): the media's, plus the usual lip-sync tail ([`LIPSYNC_PAD_S`]).
    pub secs: f32,
}

/// event -> voice -> lines.
pub type EventLines = HashMap<String, HashMap<String, Vec<EventLine>>>;

/// The lines each of `voices` (lip-sync speaker folders, any case) has for each of `events`
/// (DialogueEvent names, any case). Voices without a dialogue bank (own or family) or without a
/// `waveinfo.bin` beside it are skipped; events not in `dialogue_events.bnk` simply get no lines.
pub fn event_lines(p: &Provider, sfx: &SfxCache, locale: &str, voices: &[&str], events: &[&str]) -> Result<EventLines> {
    let ev_bank = sfx.bank("dialogue_events")?;
    // Each event's leaf node ids.
    let leaves: Vec<(&str, Vec<u32>)> = events
        .iter()
        .filter_map(|e| match ev_bank.bank.objects.get(&fnv(e)) {
            Some(Obj::DialogueEvent(d)) => Some((*e, d.leaves.clone())),
            _ => None,
        })
        .collect();
    let mut out: EventLines = HashMap::new();
    for v in voices {
        let Ok(bank) = sfx.dialogue_bank(locale, v) else { continue };
        let Ok(table) = waveinfo_for(sfx, &bank) else { continue };
        // Leaf node -> events, and the same by its media id (a record names either).
        let mut by_node: HashMap<u32, Vec<&str>> = HashMap::new();
        let mut by_media: HashMap<u32, Vec<&str>> = HashMap::new();
        for (e, ls) in &leaves {
            for l in ls {
                if let Some(o) = bank.bank.objects.get(l) {
                    by_node.entry(*l).or_default().push(e);
                    if let Obj::Sound(s) = o {
                        by_media.entry(s.source_id).or_default().push(e);
                    }
                }
            }
        }
        if by_node.is_empty() {
            continue;
        }
        for (id, _) in lipsync_lines(p, v, locale) {
            let Some(r) = table.get(&id) else { continue };
            let Some(evs) = by_node.get(&r.node_id).or_else(|| by_media.get(&r.media_id)) else { continue };
            for e in evs {
                out.entry((*e).to_owned())
                    .or_default()
                    .entry(v.to_ascii_lowercase())
                    .or_default()
                    .push(EventLine { id: id.clone(), secs: r.duration_ms as f32 / 1000.0 + LIPSYNC_PAD_S });
            }
        }
    }
    Ok(out)
}
