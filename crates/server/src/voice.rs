//! M9 voice chat relay (docs/design/M9-voice-chat.md §4). The server never decodes audio: it
//! takes each link's [`VoiceUp`] frames, checks they come from a placed player bound to that link,
//! rate-limits and size-caps them, and forwards a [`VoiceDown`] (stamped with the speaker's own
//! server-assigned `PlayerId`) to every other placed player in the same world, within
//! [`VOICE_RANGE_M`], who hasn't muted the speaker ([`shared::voice::audible`]).
//!
//! rc111: and whose clients would play it (HL's rooms and portals, `voice_rooms`): a pair the
//! room model makes silent for sure (behind shut castle doors two rooms away, a wall with no
//! doorway) is not sent; `voice.room_cull` (docs/properties/voice.md).
//!
//! Console: `/vmute <name>` / `/vunmute <name>` (server-wide moderation), `/voice` (stats now).

use std::collections::{HashMap, HashSet};

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use shared::{
    net::{PlayerName, PlayerWorld},
    voice::{Earshot, RateLimiter, Silenced, VOICE_RANGE_M, VoiceChannel, VoiceDown, VoiceMute, VoiceUp, audible},
};

use crate::{ClientInfo, ServerPlayer, ServerSettings, voice_rooms::VoiceRooms};

/// This module's tunables as `voice.*` properties (docs/properties/voice.md).
pub mod tuning {
    shared::tunables! {
        prefix = "voice";
        /// rc111: the relay does not send a talker's voice to a listener HL's rooms and portals make silent for sure (another room two or more doorways away behind doors the server holds shut, a wall with no doorway, a doorway path past the voice range). Rooms next door, doorways with no server door state, plain view within 25 m and worlds without HL room data are always relayed. `false`: the 40 m range alone (rc110).
        #[prop()]
        pub static ROOM_CULL: bool = false;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

pub struct VoicePlugin;

impl Plugin for VoicePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<VoiceCommands>().init_resource::<Relay>().init_resource::<VoiceRooms>().add_systems(Update, (crate::voice_rooms::drive, relay, commands, log_stats).chain());
        info!("voice: relay on (range {VOICE_RANGE_M} m, unreliable channel, server never decodes)");
    }
}

/// Console lines for this module (`/vmute`, `/vunmute`, `/voice`), queued by `main::console`.
#[derive(Resource, Default)]
pub struct VoiceCommands(pub Vec<String>);

#[derive(Default, Clone, Debug)]
struct SpeakerStats {
    frames_in: u32,
    relayed: u32,
    dropped_rate: u32,
    dropped_size: u32,
    dropped_server_mute: u32,
    /// Frames nobody was allowed to hear (everyone out of range / muted / elsewhere).
    no_listener: u32,
    out_of_range: u32,
    listener_muted: u32,
    other_world: u32,
    /// rc111: copies not sent because the room model makes the pair silent.
    room_culled: u32,
    /// rc111: Opus bytes in the copies relayed out of this talker's frames.
    relayed_bytes: u64,
    /// rc111: as a listener: copies (and Opus bytes) sent to this link, and from how many talkers.
    received: u32,
    received_bytes: u64,
    talkers_heard: HashSet<u64>,
}

#[derive(Default)]
struct LinkVoice {
    limiter: RateLimiter,
    /// Speakers (PlayerId) this link's player muted.
    muted: HashSet<u64>,
    stats: SpeakerStats,
}

#[derive(Resource, Default)]
struct Relay {
    links: HashMap<Entity, LinkVoice>,
    /// `/vmute`: PlayerIds whose voice the server drops for everyone.
    server_muted: HashSet<u64>,
    next_log: f32,
}

fn world_key(w: &PlayerWorld) -> &str {
    match w {
        PlayerWorld::Overland => "overland",
        PlayerWorld::Dungeon(k) => k.as_str(),
    }
}

/// M07: the most players one listener can have muted.
const MAX_MUTES: usize = 512;

fn relay(
    time: Res<Time>,
    mut state: ResMut<Relay>,
    // Optional: lightyear inserts a link's receiver on the first message of that type.
    mut ups: Query<(Entity, Option<&mut MessageReceiver<VoiceUp>>, Option<&mut MessageReceiver<VoiceMute>>, &ClientInfo), With<ClientOf>>,
    mut downs: Query<&mut MessageSender<VoiceDown>, With<ClientOf>>,
    players: Query<(&ServerPlayer, &Position, &PlayerWorld)>,
    mut rooms: ResMut<VoiceRooms>,
) {
    let now = time.elapsed_secs();
    // Everyone who can speak or listen right now: link -> (player id, where).
    let mut who: Vec<(Entity, u64, Vec3, &PlayerWorld, bool)> = vec![];
    let mut incoming: Vec<(Entity, VoiceUp)> = vec![];
    for (link, rx, mutes, info) in &mut ups {
        let entry = state.links.entry(link).or_default();
        // M07: a bounded number per frame, and a bounded mute list (a flood can't grow it).
        for m in mutes.into_iter().flat_map(|mut m| m.receive().take(8).collect::<Vec<_>>()) {
            if m.muted {
                if entry.muted.len() >= MAX_MUTES {
                    continue;
                }
                entry.muted.insert(m.target);
            } else {
                entry.muted.remove(&m.target);
            }
            info!("voice: {} {} player {:#x}", info.name.as_deref().unwrap_or("?"), if m.muted { "muted" } else { "unmuted" }, m.target);
        }
        let frames: Vec<VoiceUp> = rx.map(|mut r| r.receive().collect()).unwrap_or_default();
        let Some((sp, pos, world)) = info.player.and_then(|p| players.get(p).ok()) else {
            continue; // not joined yet: frames are dropped silently
        };
        who.push((link, sp.peer.to_bits(), pos.0, world, sp.placed));
        incoming.extend(frames.into_iter().map(|f| (link, f)));
    }
    // Forget links that are gone.
    let live: HashSet<Entity> = ups.iter().map(|(e, ..)| e).collect();
    state.links.retain(|e, _| live.contains(e));
    rooms.retain(&who.iter().map(|w| w.1).collect());

    for (link, frame) in incoming {
        let Some(&(_, id, pos, world, placed)) = who.iter().find(|w| w.0 == link) else { continue };
        let server_muted = state.server_muted.contains(&id);
        let Some(entry) = state.links.get_mut(&link) else { continue };
        entry.stats.frames_in += 1;
        // Only frames our encoder could have made are relayed (docs/design/security.md).
        if !shared::voice::valid_frame(&frame.opus) {
            entry.stats.dropped_size += 1;
            continue;
        }
        if !entry.limiter.allow(now) {
            entry.stats.dropped_rate += 1;
            continue;
        }
        if server_muted {
            entry.stats.dropped_server_mute += 1;
            continue;
        }
        let speaker = Earshot { id, pos, world: world_key(world), placed };
        let mut sent = 0;
        let mut culled = 0;
        let mut got: Vec<Entity> = vec![];
        let mut why: Vec<Silenced> = vec![];
        for &(l_link, l_id, l_pos, l_world, l_placed) in &who {
            let listener = Earshot { id: l_id, pos: l_pos, world: world_key(l_world), placed: l_placed };
            let muted = state.links.get(&l_link).is_some_and(|l| l.muted.contains(&id));
            match audible(&speaker, &listener, muted) {
                Ok(()) if !rooms.relay(world_key(world), (id, pos + Vec3::Y * 0.6), (l_id, l_pos + Vec3::Y * 0.6), now) => culled += 1,
                Ok(()) => {
                    if let Ok(mut tx) = downs.get_mut(l_link) {
                        got.push(l_link);
                        tx.send::<VoiceChannel>(VoiceDown { speaker: id, seq: frame.seq, end: frame.end, opus: frame.opus.clone() });
                        sent += 1;
                    }
                }
                Err(Silenced::SelfListener) => {}
                Err(w) => why.push(w),
            }
        }
        let bytes = frame.opus.len() as u64;
        for l in got {
            if let Some(e) = state.links.get_mut(&l) {
                e.stats.received += 1;
                e.stats.received_bytes += bytes;
                e.stats.talkers_heard.insert(id);
            }
        }
        let Some(entry) = state.links.get_mut(&link) else { continue };
        entry.stats.relayed += sent;
        entry.stats.relayed_bytes += bytes * sent as u64;
        entry.stats.room_culled += culled;
        if sent == 0 {
            entry.stats.no_listener += 1;
        }
        for w in why {
            match w {
                Silenced::OutOfRange => entry.stats.out_of_range += 1,
                Silenced::Muted => entry.stats.listener_muted += 1,
                Silenced::OtherWorld => entry.stats.other_world += 1,
                _ => {}
            }
        }
    }
}

fn commands(mut cmds: ResMut<VoiceCommands>, mut state: ResMut<Relay>, players: Query<(&PlayerName, &ServerPlayer)>, mut force_log: Local<bool>) {
    for line in std::mem::take(&mut cmds.0) {
        let mut words = line.split_whitespace();
        let cmd = words.next().unwrap_or_default();
        let name = words.next();
        let target = name.and_then(|n| players.iter().find(|(p, _)| p.0.eq_ignore_ascii_case(n))).map(|(p, sp)| (p.0.clone(), sp.peer.to_bits()));
        match (cmd, target) {
            ("/vmute", Some((n, id))) => {
                state.server_muted.insert(id);
                println!("voice: {n} is muted for everyone");
            }
            ("/vunmute", Some((n, id))) => {
                state.server_muted.remove(&id);
                println!("voice: {n} can talk again");
            }
            ("/voice", _) => *force_log = true,
            _ => println!("usage: /vmute <name> | /vunmute <name> | /voice"),
        }
    }
    if std::mem::take(&mut *force_log) {
        state.next_log = 0.0;
    }
}

/// Per speaker every `--stats` s, only when something happened.
fn log_stats(time: Res<Time>, settings: Res<ServerSettings>, mut state: ResMut<Relay>, infos: Query<&ClientInfo, With<ClientOf>>) {
    let now = time.elapsed_secs();
    if now < state.next_log {
        return;
    }
    state.next_log = now + settings.stats_every;
    for (link, v) in state.links.iter_mut() {
        let s = std::mem::take(&mut v.stats);
        if s.frames_in == 0 && s.received == 0 {
            continue;
        }
        let name = infos.get(*link).ok().and_then(|i| i.name.clone()).unwrap_or_else(|| "?".into());
        info!(
            "voice {name}: {} frames in, {} relayed copies ({} B) | dropped: rate {} size {} server-mute {} | no listener {} | per-listener filtered: out of range {}, muted {}, other world {}, room-silent {} | received {} copies ({} B) from {} talker(s){}",
            s.frames_in,
            s.relayed,
            s.relayed_bytes,
            s.dropped_rate,
            s.dropped_size,
            s.dropped_server_mute,
            s.no_listener,
            s.out_of_range,
            s.listener_muted,
            s.other_world,
            s.room_culled,
            s.received,
            s.received_bytes,
            s.talkers_heard.len(),
            if v.muted.is_empty() { String::new() } else { format!(" | has muted {} player(s)", v.muted.len()) }
        );
    }
}
