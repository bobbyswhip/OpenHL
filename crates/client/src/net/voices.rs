//! NPC voices on the client (docs/design/npc-schedules.md "Voices"): the server's replicated
//! [`NpcSpeech`] → HL's own line, played on the NPC through the M4c voice module
//! (`voice::Speak`: positional audio, lip-sync on the face bones, `SubtitleNow`).
//!
//! Lines are resolved from the install on a worker thread the first time a speaker is heard
//! (`hlassets::vo`: its lip-sync lines, duration-matched to its dialogue bank's media — about
//! 10 s per speaker, cached for the session), then each line's Ogg is converted once
//! (`SfxCache::ogg_path_in`, cached on disk) and its lip-sync clip is decoded on load through the
//! skeletal cache (`voiceclip://lipsync/<speaker>/anim_<line>.glb`, hinted to its package). A line
//! that arrives too late (more than [`LATE_S`] after it started) isn't played.

// Bevy systems take their queries as parameters.
#![allow(clippy::type_complexity)]

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Mutex,
        mpsc::{Receiver, Sender, channel},
    },
};

use bevy::prelude::*;
use lightyear::prelude::{LocalTimeline, client::Remote};
use shared::{movement::TICK_HZ, net::NpcSpeech};

use super::{RenderTick, avatar::RemoteAvatar};
use crate::voice::{Speak, index::VoiceIndex, index::VoiceLine};

/// Lines starting longer ago than this aren't played (s).
const LATE_S: f32 = 1.5;
const LOCALE: &str = "en-us";

/// The voice cache dir (`voiceclip://` root): `<rt>/vo`, next to the skeletal props cache.
pub fn vo_dir() -> Option<PathBuf> {
    Some(crate::skel_native::props_dir()?.parent()?.join("vo"))
}

pub struct NpcVoicePlugin;

impl Plugin for NpcVoicePlugin {
    fn build(&self, app: &mut App) {
        let Some(dir) = vo_dir() else {
            warn!("voices: no runtime cache dir; NPCs stay silent");
            return;
        };
        let (job_tx, job_rx) = channel::<String>();
        let (res_tx, res_rx) = channel::<(String, Option<VoiceLine>)>();
        let worker_dir = dir.clone();
        std::thread::Builder::new()
            .name("npc-voices".into())
            .spawn(move || worker(worker_dir, job_rx, res_tx))
            .map_err(|e| error!("voices: worker thread: {e}"))
            .ok();
        app.insert_resource(Jobs { tx: Mutex::new(job_tx), rx: Mutex::new(res_rx), asked: HashSet::new(), failed: HashSet::new(), waiting: HashMap::new() })
            .add_systems(Update, (npc_speech, collect_lines).chain().in_set(super::NetSet));
    }
}

#[derive(Resource)]
struct Jobs {
    tx: Mutex<Sender<String>>,
    rx: Mutex<Receiver<(String, Option<VoiceLine>)>>,
    asked: HashSet<String>,
    failed: HashSet<String>,
    /// Line → (replicated NPC, start tick) waiting for its line to resolve.
    waiting: HashMap<String, Vec<(Entity, u32)>>,
}

/// The server clock (ticks), as the NPC timings use it.
fn now_tick(render: &RenderTick, timeline: Option<&LocalTimeline>) -> f32 {
    if render.0 > 0.0 { render.0 } else { timeline.map_or(0.0, |t| t.tick().0 as f32) }
}

/// The SFX module's one-ray occlusion test for a speaker (`voice::Speak::occluded`).
/// `OPENHL_VOICE_OCCLUSION=0`: never occluded.
#[derive(bevy::ecs::system::SystemParam)]
struct Occlusion<'w, 's> {
    spatial: avian3d::prelude::SpatialQuery<'w, 's>,
    cams: Query<'w, 's, &'static GlobalTransform, With<Camera3d>>,
    bodies: Query<'w, 's, Entity, (With<shared::Locomotion>, Without<ChildOf>)>,
    sensors: Query<'w, 's, Entity, With<avian3d::prelude::Sensor>>,
    transforms: Query<'w, 's, &'static GlobalTransform>,
}

impl Occlusion<'_, '_> {
    fn of(&self, speaker: Entity) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var("OPENHL_VOICE_OCCLUSION").map_or(true, |v| v != "0")) {
            return false;
        }
        let (Some(cam), Ok(at)) = (self.cams.iter().next(), self.transforms.get(speaker)) else { return false };
        let filter = avian3d::prelude::SpatialQueryFilter::from_excluded_entities(self.bodies.iter().chain(self.sensors.iter()))
            .with_mask(avian3d::prelude::LayerMask(!super::creature_proxy::PROXY_LAYER) & crate::world::colliders::WITHOUT_BLOCKERS);
        crate::sfx::occluded(&self.spatial, &filter, cam.translation(), at.translation() + Vec3::Y * 0.3)
    }
}

fn npc_speech(
    render: Res<RenderTick>,
    timeline: Option<Res<LocalTimeline>>,
    mut jobs: ResMut<Jobs>,
    index: Option<Res<VoiceIndex>>,
    speech: Query<(Entity, &NpcSpeech, Has<shared::enemy::Creature>), (Changed<NpcSpeech>, With<Remote>)>,
    avatars: Query<(Entity, &RemoteAvatar)>,
    children: Query<&Children>,
    rigs: Query<(), With<crate::anim::AnimSm>>,
    mut speak: MessageWriter<Speak>,
    occlusion: Occlusion,
) {
    // Ambient speech is parked (owner decision 2026-10-04): a server with `OPENHL_NPC_CHATTER=1`
    // still isn't heard by a client without it (`shared::ambient::npc_chatter_enabled`).
    // Enemy combat barks are separate (`shared::enemy::combat_barks_enabled`, `OPENHL_COMBAT_BARKS`).
    let (chatter, barks) = (shared::ambient::npc_chatter_enabled(), shared::enemy::combat_barks_enabled());
    if !chatter && !barks {
        return;
    }
    let Some(index) = index else { return };
    let tick = now_tick(&render, timeline.as_deref());
    for (e, s, creature) in &speech {
        if !(if creature { barks } else { chatter }) {
            continue;
        }
        let late = (tick - s.since_tick as f32) / TICK_HZ as f32;
        if late > LATE_S {
            continue;
        }
        if index.line(&s.line).is_some() {
            if let Some(rig) = speaker_of(e, &avatars, &children, &rigs) {
                speak.write(Speak { speaker: rig, line_id: s.line.clone(), occluded: occlusion.of(rig) });
            }
            continue;
        }
        if jobs.failed.contains(&s.line) {
            continue;
        }
        jobs.waiting.entry(s.line.clone()).or_default().push((e, s.since_tick));
        if jobs.asked.insert(s.line.clone()) {
            let _ = jobs.tx.lock().map(|tx| tx.send(s.line.clone()));
        }
    }
}

fn collect_lines(
    render: Res<RenderTick>,
    timeline: Option<Res<LocalTimeline>>,
    mut jobs: ResMut<Jobs>,
    index: Option<ResMut<VoiceIndex>>,
    speech: Query<&NpcSpeech>,
    avatars: Query<(Entity, &RemoteAvatar)>,
    children: Query<&Children>,
    rigs: Query<(), With<crate::anim::AnimSm>>,
    mut speak: MessageWriter<Speak>,
    occlusion: Occlusion,
) {
    let Some(mut index) = index else { return };
    let done: Vec<(String, Option<VoiceLine>)> = jobs.rx.lock().map(|rx| rx.try_iter().collect()).unwrap_or_default();
    if done.is_empty() {
        return;
    }
    let tick = now_tick(&render, timeline.as_deref());
    for (id, line) in done {
        jobs.asked.remove(&id);
        let waiting = jobs.waiting.remove(&id).unwrap_or_default();
        let Some(line) = line else {
            jobs.failed.insert(id);
            continue;
        };
        index.insert(id.clone(), line);
        for (e, since) in waiting {
            // Still this NPC's line, and not too late to start.
            let current = speech.get(e).is_ok_and(|s| s.line == id && s.since_tick == since);
            if current
                && (tick - since as f32) / TICK_HZ as f32 <= LATE_S + 1.0
                && let Some(rig) = speaker_of(e, &avatars, &children, &rigs)
            {
                speak.write(Speak { speaker: rig, line_id: id.clone(), occluded: occlusion.of(rig) });
            }
        }
    }
}

/// The entity that speaks for replicated NPC `npc`: its animated rig (the voice module layers the
/// lip-sync on that rig's animation set and places the sound at it), else its avatar.
fn speaker_of(npc: Entity, avatars: &Query<(Entity, &RemoteAvatar)>, children: &Query<&Children>, rigs: &Query<(), With<crate::anim::AnimSm>>) -> Option<Entity> {
    let (av, _) = avatars.iter().find(|(_, a)| a.data == npc)?;
    Some(children.iter_descendants(av).find(|d| rigs.contains(*d)).unwrap_or(av))
}

/// Resolves line ids to playable lines, one speaker's index at a time (blocking work: pak reads,
/// Wwise parsing, Vorbis conversion).
fn worker(dir: PathBuf, jobs: Receiver<String>, out: Sender<(String, Option<VoiceLine>)>) {
    let install = match hlassets::locate::find_install() {
        Ok(i) => i,
        Err(e) => {
            warn!("voices: no game install ({e:#}); NPCs stay silent");
            return;
        }
    };
    let Some(provider) = crate::world::direct::provider().map_or_else(|| crate::world::direct::shared_provider().ok(), Some) else {
        warn!("voices: cannot open the game install; NPCs stay silent");
        return;
    };
    let sfx = match hlassets::sfx::SfxCache::open(&install) {
        Ok(s) => s,
        Err(e) => {
            warn!("voices: audio paks unreadable ({e:#}); NPCs stay silent");
            return;
        }
    };
    let transcripts = hlassets::gamedb::GameDb::open(&install).map(|db| hlassets::vo::transcripts(db.conn(), LOCALE)).unwrap_or_default();
    let mut speakers: HashMap<String, HashMap<String, hlassets::vo::VoLine>> = HashMap::new();
    for id in jobs {
        // `<speaker>_<number>`.
        let Some((speaker, _)) = id.rsplit_once('_') else {
            let _ = out.send((id, None));
            continue;
        };
        let lines = speakers.entry(speaker.to_owned()).or_insert_with(|| {
            let t = std::time::Instant::now();
            match hlassets::vo::speaker_lines(&provider, Some(&sfx), speaker, LOCALE) {
                Ok(v) => {
                    info!("voices: {speaker}: {} lines ({} with audio) in {:.1} s", v.len(), v.iter().filter(|l| l.media.is_some()).count(), t.elapsed().as_secs_f32());
                    v.into_iter().map(|l| (l.id.clone(), l)).collect()
                }
                Err(e) => {
                    warn!("voices: {speaker}: {e:#}");
                    HashMap::new()
                }
            }
        });
        let Some(l) = lines.get(&id) else {
            let _ = out.send((id, None));
            continue;
        };
        let ogg = l.media.and_then(|(m, _)| {
            let bank = sfx.dialogue_bank(LOCALE, speaker).ok()?;
            sfx.ogg_path_in(&bank, m, LOCALE).map_err(|e| warn!("voices: {id}: {e:#}")).ok()
        });
        let leaf = l.lipsync.rsplit('/').next().unwrap_or(&l.lipsync);
        let rel = format!("lipsync/{speaker}/{leaf}.glb");
        crate::skel_native::hint_mesh(&dir.join(&rel), &l.lipsync);
        let line = VoiceLine { speaker: speaker.to_owned(), ogg, lipsync: Some(rel), subtitle: transcripts.get(&id).cloned(), duration_s: l.duration };
        if out.send((id, Some(line))).is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `npc_speech` / `collect_lines` (now with the occlusion param and creature barks) initialise.
    #[test]
    fn speech_systems_initialise() {
        let mut w = World::new();
        let mut a = IntoSystem::into_system(npc_speech);
        a.initialize(&mut w);
        let mut b = IntoSystem::into_system(collect_lines);
        b.initialize(&mut w);
    }
}
