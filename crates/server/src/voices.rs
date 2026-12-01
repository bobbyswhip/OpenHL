//! **PARKED, OFF BY DEFAULT (owner decision 2026-10-04):** none of this runs unless
//! `OPENHL_NPC_CHATTER=1` (`shared::ambient::npc_chatter_enabled`; docs/design/npc-schedules.md §5b
//! "Parked"). Don't re-enable or tune it until the owner reopens it.
//!
//! NPC speech the way Hogwarts Legacy does it (docs/design/npc-schedules.md §5b): the server
//! decides who says which of HL's own voice lines and when; each line goes onto the speaking NPC
//! as a replicated [`NpcSpeech`], so every client in the room hears the same line from the same
//! tick (the client resolves `LineID` → audio, lip-sync, subtitle from its own install).
//!
//! - **Ambient conversations, not random chatter.** NPCs the schedule has put in conversation
//!   (`NpcTask::Talk`: social stations, crowd groups, free-time pairs) form groups; when a player is
//!   near a group it holds a back-and-forth: one member tells a run of consecutive lines from its
//!   voice (HL records each archetype's part of an eavesdrop conversation as a consecutive run of
//!   line ids), the others answer with short interjections from their own voices between the turns.
//!   At most [`MAX_CONVERSATIONS`] near a player, one per ~12 m area, a cooldown per group.
//! - **Barks are rare and contextual**: a greeting (or a comment on the time of day, the weather or
//!   the player's house, from the lines that talk about them) when a player passes within
//!   [`GREET_M`] — once per player and NPC every [`GREET_AGAIN_S`]; a reaction when a spell lands
//!   within [`REACT_M`]. Strict per-NPC and per-area cooldowns and a global cap of
//!   [`BARKS_PER_MIN`] per player.
//! - **Voices** match the NPC: named characters with their own voice folder greet in it (the rest
//!   of their folder is story dialogue); everyone else speaks with one of HL's ambient archetype
//!   voices (`t3student<house><gender><n>`, `adult<gender><x>`, `child<gender>...`), stable per
//!   character — the same speakers HL's eavesdrop conversations cast (`EavesdropCharacters`).
//! - Idle NPCs never speak on their own.
//!
//! The catalog (speaker → lines with use, context and length) is read from the install in a
//! background thread at start (`hlassets::vo`); until it is ready nobody speaks.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};

use avian3d::prelude::Position;
use bevy::prelude::*;
use hlassets::vo::{LineUse, tag};
use lightyear::prelude::LocalTimeline;
use shared::{
    Character,
    ambient::{NpcKind, NpcTask, hash01},
    appearance::{Appearance, Gender, House},
    net::{Npc, NpcSpeech},
};

use crate::{
    ServerPlayer,
    clock::GameClock,
    combat::{WorldSpellCone, WorldSpellHit},
    weather::WeatherDirector,
};

/// Conversations start only while a player is this close to the group.
const LISTEN_M: f32 = 10.0;
/// …and stop once no player is within this distance.
const LISTEN_STOP_M: f32 = 16.0;
/// NPCs this close in `Talk` form one conversation group.
const GROUP_M: f32 = 3.0;
/// Most conversations running near one player.
const MAX_CONVERSATIONS: usize = 2;
/// A group talks again only after this long (s).
const GROUP_AGAIN_S: f32 = 75.0;
/// One new conversation per ~12 m area this often (s).
const AREA_CONVERSATION_S: f32 = 25.0;
/// A player this close gets greeted.
const GREET_M: f32 = 2.5;
/// The same NPC greets the same player again only after this long (s).
const GREET_AGAIN_S: f32 = 600.0;
/// NPCs this close to a spell's impact / a cone spell react.
const REACT_M: f32 = 6.0;
/// Barks (greetings, comments, reactions) started near one player per minute, at most.
const BARKS_PER_MIN: usize = 3;
/// Locale of the voice lines (en-us is the build's VO language).
const LOCALE: &str = "en-us";

/// One usable line.
#[derive(Clone, Debug)]
struct Line {
    id: String,
    /// The line number (`<speaker>_<n>`): consecutive numbers are consecutive lines of one part.
    n: u32,
    duration: f32,
    usage: LineUse,
    tags: u16,
}

/// Speaker folder → its usable lines (sorted by number).
#[derive(Resource, Clone, Default)]
pub struct VoiceCatalog(Arc<Mutex<Option<HashMap<String, Vec<Line>>>>>);

pub struct VoicesPlugin(pub Option<Arc<hlassets::provider::Provider>>);

impl Plugin for VoicesPlugin {
    fn build(&self, app: &mut App) {
        let catalog = VoiceCatalog::default();
        // OWNER DECISION 2026-10-04: ambient speech is parked, off unless `OPENHL_NPC_CHATTER=1`
        // (`shared::ambient::npc_chatter_enabled`, docs/design/npc-schedules.md §5b "Parked").
        // No catalog, no scheduling: nobody gets an `NpcSpeech`.
        if !shared::ambient::npc_chatter_enabled() {
            info!("voices: ambient NPC speech is off (parked; OPENHL_NPC_CHATTER=1 re-enables it)");
            app.insert_resource(catalog).init_resource::<VoiceState>();
            return;
        }
        if let Some(p) = self.0.clone() {
            let slot = catalog.0.clone();
            std::thread::spawn(move || {
                let t = std::time::Instant::now();
                let dict = hlassets::decode::loc::load(&p, "enus").map_err(|e| warn!("voices: no subtitle dictionary ({e:#}); every line counts as chatter")).ok();
                let mut map = HashMap::new();
                let mut counts: HashMap<LineUse, usize> = HashMap::new();
                for s in hlassets::vo::speakers(&p, LOCALE) {
                    let ambient = is_ambient_voice(&s);
                    let mut v: Vec<Line> = hlassets::vo::lipsync_lines(&p, &s, LOCALE)
                        .into_iter()
                        .filter_map(|(id, pkg)| {
                            let duration = hlassets::vo::anim_length(&p, &pkg)?;
                            let n = id.rsplit('_').next()?.parse().ok()?;
                            let text = dict.as_ref().and_then(|d| d.get(&id)).unwrap_or("");
                            let usage = hlassets::vo::line_use(text, duration);
                            let tags = hlassets::vo::line_tags(text);
                            // Named voices: only their greetings (the rest is story dialogue).
                            ((0.4..=7.5).contains(&duration) && (ambient || usage == LineUse::Greeting)).then_some(Line { id, n, duration, usage, tags })
                        })
                        .collect();
                    v.sort_by_key(|l| l.n);
                    for l in &v {
                        *counts.entry(l.usage).or_default() += 1;
                    }
                    if !v.is_empty() {
                        map.insert(s, v);
                    }
                }
                info!(
                    "voices: {} speakers ({} ambient); lines: {} conversation, {} interjections, {} greetings, {} reactions; in {:.1} s",
                    map.len(),
                    map.keys().filter(|s| is_ambient_voice(s)).count(),
                    counts.get(&LineUse::Chatter).unwrap_or(&0),
                    counts.get(&LineUse::Interjection).unwrap_or(&0),
                    counts.get(&LineUse::Greeting).unwrap_or(&0),
                    counts.get(&LineUse::Reaction).unwrap_or(&0),
                    t.elapsed().as_secs_f32()
                );
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(map);
            });
        } else {
            warn!("voices: no game install on the server; NPCs stay silent");
        }
        app.insert_resource(catalog).init_resource::<VoiceState>().add_systems(Update, (spell_reactions, speak, log_speech).chain());
    }
}

/// HL's ambient (archetype) voices: crowd students, adults and children.
fn is_ambient_voice(s: &str) -> bool {
    s.starts_with("t3student") || s.starts_with("adultmale") || s.starts_with("adultfemale") || s.starts_with("childmale") || s.starts_with("childfemale")
}

/// The voice a character speaks with (stable per character id), among `available`: its own
/// folder if it has one (greetings only), else an archetype of its kind, gender and house.
pub fn voice_for(id: &str, kind: NpcKind, gender: Gender, house: House, available: &[&str]) -> Option<String> {
    let own = id.to_ascii_lowercase();
    if available.contains(&own.as_str()) && !is_ambient_voice(&own) {
        return Some(own);
    }
    let g = if gender == Gender::Female { "female" } else { "male" };
    let female = gender == Gender::Female;
    let prefix = match kind {
        NpcKind::Student => format!("t3student{}{g}", house.key()),
        NpcKind::Child => format!("child{g}"),
        NpcKind::Ghost | NpcKind::HouseElf | NpcKind::Goblin => return None,
        _ => format!("adult{g}"),
    };
    let mut pool: Vec<&&str> = available.iter().filter(|s| s.starts_with(&prefix)).collect();
    if pool.is_empty() && kind == NpcKind::Student {
        // A house without its own archetype voices: any student voice of that gender.
        pool = available.iter().filter(|s| s.starts_with("t3student") && s.contains("female") == female).collect();
    }
    pool.sort();
    let n = pool.len();
    (n > 0).then(|| pool[(hash01(id) * n as f32) as usize % n].to_string())
}

/// A conversation in progress: who says what next.
struct Conversation {
    /// Group key (smallest member character id).
    key: String,
    members: Vec<Entity>,
    queue: VecDeque<(Entity, String, f32)>,
    next_at: f32,
    centre: Vec3,
}

#[derive(Default)]
struct NpcVoice {
    voice: Option<String>,
    last_line: Option<String>,
    /// Player entity → when this NPC last greeted them.
    greeted: HashMap<Entity, f32>,
    next_react: f32,
    /// Busy speaking until (s).
    busy_until: f32,
}

#[derive(Resource, Default)]
struct VoiceState {
    npcs: HashMap<Entity, NpcVoice>,
    conversations: Vec<Conversation>,
    /// Group key → when it may talk again.
    group_next: HashMap<String, f32>,
    /// ~12 m cell → when the last conversation / bark started there.
    area_conv: HashMap<(i32, i32, i32), f32>,
    area_bark: HashMap<(i32, i32, i32), f32>,
    /// Player → bark start times in the last minute.
    barks: HashMap<Entity, VecDeque<f32>>,
    /// Spell impacts / cone origins to react to.
    alarms: Vec<Vec3>,
    rng: u64,
    next: f32,
    /// Lines started this minute: (conversation turns, interjections, greetings, comments, reactions).
    minute: [u32; 5],
    conversations_started: u32,
}

impl VoiceState {
    fn rand(&mut self) -> f32 {
        // SplitMix64.
        self.rng = self.rng.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32
    }
    fn pick<'a>(&mut self, v: &[&'a Line]) -> Option<&'a Line> {
        if v.is_empty() {
            return None;
        }
        let i = (self.rand() * v.len() as f32) as usize % v.len();
        Some(v[i])
    }
}

fn cell(p: Vec3) -> (i32, i32, i32) {
    ((p.x / 12.0).floor() as i32, (p.y / 4.0).floor() as i32, (p.z / 12.0).floor() as i32)
}

fn spell_reactions(mut hits: MessageReader<WorldSpellHit>, mut cones: MessageReader<WorldSpellCone>, mut st: ResMut<VoiceState>) {
    let new: Vec<Vec3> = hits.read().map(|h| h.pos).chain(cones.read().map(|c| c.origin + c.dir.normalize_or_zero() * c.range * 0.5)).collect();
    st.alarms.extend(new);
}

/// A story run of `voice`: 3–6 consecutive lines (consecutive numbers) starting at a random line.
fn story(st: &mut VoiceState, lines: &[Line]) -> Vec<Line> {
    let talk: Vec<usize> = (0..lines.len()).filter(|&i| lines[i].usage == LineUse::Chatter).collect();
    for _ in 0..6 {
        let Some(&start) = talk.get((st.rand() * talk.len() as f32) as usize % talk.len().max(1)) else { break };
        let want = 3 + (st.rand() * 4.0) as usize;
        let mut run = vec![lines[start].clone()];
        let mut i = start;
        while run.len() < want && i + 1 < lines.len() && lines[i + 1].n == lines[i].n + 1 && lines[i + 1].usage != LineUse::Greeting {
            i += 1;
            run.push(lines[i].clone());
        }
        if run.len() >= 2 {
            return run;
        }
    }
    // Fallback: the first run of at least two consecutive lines.
    for &start in &talk {
        if lines.get(start + 1).is_some_and(|x| x.n == lines[start].n + 1 && x.usage != LineUse::Greeting) {
            return lines[start..(start + 2)].to_vec();
        }
    }
    vec![]
}

fn speak(
    mut commands: Commands,
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    catalog: Res<VoiceCatalog>,
    clock: Option<Res<GameClock>>,
    weather: Option<Res<WeatherDirector>>,
    mut st: ResMut<VoiceState>,
    players: Query<(Entity, &Position, Option<&Appearance>), (With<ServerPlayer>, With<Character>)>,
    npcs: Query<(Entity, &Npc, &Position, Option<&Appearance>)>,
) {
    let now = time.elapsed_secs();
    let tick = timeline.tick().0;
    let guard = catalog.0.lock().unwrap_or_else(|e| e.into_inner());
    let Some(cat) = guard.as_ref() else { return };
    let st = &mut *st;

    // 1. Running conversations: the next line when it's due; stop when nobody listens any more.
    let ears: Vec<(Entity, Vec3, Option<House>)> = players.iter().map(|(e, p, a)| (e, p.0, a.map(|a| a.house))).collect();
    let mut i = 0;
    while i < st.conversations.len() {
        let c = &st.conversations[i];
        let heard = ears.iter().any(|(_, p, _)| p.distance(c.centre) <= LISTEN_STOP_M);
        let alive = c.members.iter().all(|m| npcs.get(*m).is_ok_and(|(_, n, ..)| n.task == NpcTask::Talk));
        if c.queue.is_empty() || !heard || !alive {
            let c = st.conversations.swap_remove(i);
            let again = GROUP_AGAIN_S + st.rand() * GROUP_AGAIN_S;
            st.group_next.insert(c.key, now + again);
            continue;
        }
        if now >= c.next_at {
            let c = &mut st.conversations[i];
            let Some((e, line, duration)) = c.queue.pop_front() else { continue };
            c.next_at = now + duration + 0.3;
            commands.entity(e).try_insert(NpcSpeech { line, since_tick: tick, duration });
            if let Some(v) = st.npcs.get_mut(&e) {
                v.busy_until = now + duration;
            }
        }
        i += 1;
    }

    if now < st.next {
        return;
    }
    st.next = now + 0.5;
    if ears.is_empty() {
        st.alarms.clear();
        return;
    }
    let available: Vec<&str> = cat.keys().map(String::as_str).collect();
    // Voices of NPCs near players (assigned once).
    let near: Vec<(Entity, &Npc, Vec3, f32)> = npcs
        .iter()
        .filter(|(_, n, ..)| n.kind != NpcKind::Ghost)
        .filter_map(|(e, n, p, a)| {
            let d = ears.iter().map(|(_, x, _)| x.distance(p.0)).fold(f32::MAX, f32::min);
            if d > LISTEN_STOP_M {
                return None;
            }
            let v = st.npcs.entry(e).or_default();
            if v.voice.is_none() {
                let (g, h) = a.map_or((Gender::Male, House::Gryffindor), |a| (a.gender, a.house));
                v.voice = voice_for(&n.character, n.kind, g, h, &available);
            }
            Some((e, n, p.0, d))
        })
        .collect();
    st.npcs.retain(|e, _| npcs.contains(*e));
    let speaking = |st: &VoiceState, e: Entity| st.npcs.get(&e).is_some_and(|v| v.busy_until > now) || st.conversations.iter().any(|c| c.members.contains(&e));

    // 2. New conversations among groups the schedule put in `Talk`.
    let talkers: Vec<&(Entity, &Npc, Vec3, f32)> = near.iter().filter(|(_, n, _, d)| n.task == NpcTask::Talk && *d <= LISTEN_M).collect();
    let mut used: Vec<Entity> = vec![];
    for t in &talkers {
        if used.contains(&t.0) || speaking(st, t.0) {
            continue;
        }
        let group: Vec<&&(Entity, &Npc, Vec3, f32)> = talkers.iter().filter(|o| o.2.distance(t.2) <= GROUP_M && !speaking(st, o.0)).take(4).collect();
        used.extend(group.iter().map(|g| g.0));
        if group.len() < 2 {
            continue;
        }
        let centre = group.iter().map(|g| g.2).sum::<Vec3>() / group.len() as f32;
        let key = group.iter().map(|g| g.1.character.as_str()).min().unwrap_or_default().to_owned();
        let running_near = |st: &VoiceState, p: Vec3| st.conversations.iter().filter(|c| c.centre.distance(p) < LISTEN_STOP_M).count();
        if st.group_next.get(&key).is_some_and(|t| now < *t)
            || st.area_conv.get(&cell(centre)).is_some_and(|t| now - *t < AREA_CONVERSATION_S)
            || ears.iter().any(|(_, p, _)| p.distance(centre) <= LISTEN_M && running_near(st, *p) >= MAX_CONVERSATIONS)
        {
            continue;
        }
        // The teller: a member with conversation lines; the others interject.
        let teller = (st.rand() * group.len() as f32) as usize % group.len();
        let Some(tv) = st.npcs.get(&group[teller].0).and_then(|v| v.voice.clone()) else { continue };
        let Some(lines) = cat.get(&tv) else { continue };
        let run = story(st, lines);
        if run.is_empty() {
            continue;
        }
        let mut queue = VecDeque::new();
        for (k, l) in run.iter().enumerate() {
            queue.push_back((group[teller].0, l.id.clone(), l.duration));
            if k + 1 < run.len() && st.rand() < 0.55 {
                let li = (st.rand() * (group.len() - 1) as f32) as usize % (group.len() - 1);
                let listener = group.iter().enumerate().filter(|(j, _)| *j != teller).nth(li).map(|(_, g)| g.0);
                if let Some(le) = listener
                    && let Some(lv) = st.npcs.get(&le).and_then(|v| v.voice.clone())
                    && let Some(ll) = cat.get(&lv)
                {
                    let inter: Vec<&Line> = ll.iter().filter(|x| x.usage == LineUse::Interjection).collect();
                    if let Some(x) = st.pick(&inter) {
                        queue.push_back((le, x.id.clone(), x.duration));
                    }
                }
            }
        }
        st.minute[0] += run.len() as u32;
        st.minute[1] += (queue.len() - run.len()) as u32;
        st.conversations_started += 1;
        st.area_conv.insert(cell(centre), now);
        st.conversations.push(Conversation { key, members: group.iter().map(|g| g.0).collect(), queue, next_at: now + 0.5, centre });
    }

    // 3. Barks: reactions to spells, greetings / contextual comments when passing close.
    let alarms = std::mem::take(&mut st.alarms);
    let minute = clock.as_ref().map_or(720.0, |c| c.minutes);
    let (rain, snow) = weather.as_ref().map_or((0.0, 0.0), |w| (w.state.rain, w.state.snow));
    for (pe, ppos, phouse) in &ears {
        let q = st.barks.entry(*pe).or_default();
        while q.front().is_some_and(|t| now - *t > 60.0) {
            q.pop_front();
        }
        if q.len() >= BARKS_PER_MIN {
            continue;
        }
        // Reaction: the NPC closest to a spell landing near this player.
        let mut bark: Option<(Entity, &str, LineUse)> = None;
        for a in alarms.iter().filter(|a| a.distance(*ppos) < LISTEN_M) {
            let who = near
                .iter()
                .filter(|(e, _, p, _)| p.distance(*a) <= REACT_M && !speaking(st, *e) && st.npcs.get(e).is_some_and(|v| now >= v.next_react))
                .min_by(|x, y| x.2.distance(*a).total_cmp(&y.2.distance(*a)));
            if let Some((e, ..)) = who {
                bark = Some((*e, "", LineUse::Reaction));
                break;
            }
        }
        // Greeting / comment: someone the player passes close to.
        if bark.is_none() {
            let who = near.iter().find(|(e, n, p, _)| {
                p.distance(*ppos) <= GREET_M
                    && !n.task.seated()
                    && !speaking(st, *e)
                    && st.npcs.get(e).is_some_and(|v| v.greeted.get(pe).is_none_or(|t| now - *t > GREET_AGAIN_S))
            });
            if let Some((e, ..)) = who {
                if let Some(v) = st.npcs.get_mut(e) {
                    v.greeted.insert(*pe, now);
                }
                // HL: most passers-by say nothing; some greet, some comment.
                if st.rand() < 0.35 {
                    bark = Some((*e, "", LineUse::Greeting));
                }
            }
        }
        let Some((e, _, usage)) = bark else { continue };
        let Some(pos) = near.iter().find(|n| n.0 == e).map(|n| n.2) else { continue };
        if st.area_bark.get(&cell(pos)).is_some_and(|t| now - *t < 12.0) {
            continue;
        }
        let Some(voice) = st.npcs.get(&e).and_then(|v| v.voice.clone()) else { continue };
        let Some(lines) = cat.get(&voice) else { continue };
        // Context the line may talk about: the time of day, the weather, the player's house.
        let mut ctx = if minute < 11.0 * 60.0 && minute >= 5.0 * 60.0 {
            tag::MORNING
        } else if minute >= 17.0 * 60.0 && minute < 21.0 * 60.0 {
            tag::EVENING
        } else if !(5.0 * 60.0..21.0 * 60.0).contains(&minute) {
            tag::NIGHT
        } else {
            0
        };
        if rain > 0.2 {
            ctx |= tag::RAIN;
        }
        if snow > 0.2 {
            ctx |= tag::SNOW | tag::COLD;
        }
        if let Some(h) = phouse {
            ctx |= tag::HOUSE << House::ALL.iter().position(|x| x == h).unwrap_or(0);
        }
        let last = st.npcs.get(&e).and_then(|v| v.last_line.clone());
        let pool: Vec<&Line> = match usage {
            LineUse::Reaction => {
                let r: Vec<&Line> = lines.iter().filter(|l| l.usage == LineUse::Reaction).collect();
                if r.is_empty() { lines.iter().filter(|l| l.usage == LineUse::Interjection).collect() } else { r }
            }
            _ => {
                // A comment on the context when the voice has one (and a coin says so), else a greeting.
                let c: Vec<&Line> = lines.iter().filter(|l| l.tags & ctx != 0 && l.usage != LineUse::Interjection && l.duration <= 4.5).collect();
                if !c.is_empty() && st.rand() < 0.4 { c } else { lines.iter().filter(|l| l.usage == LineUse::Greeting).collect() }
            }
        };
        let pool: Vec<&Line> = pool.into_iter().filter(|l| Some(&l.id) != last.as_ref()).collect();
        let Some(l) = st.pick(&pool) else { continue };
        let kind = match (usage, l.usage) {
            (LineUse::Reaction, _) => 4,
            (_, LineUse::Greeting) => 2,
            _ => 3,
        };
        st.minute[kind] += 1;
        st.area_bark.insert(cell(pos), now);
        st.barks.entry(*pe).or_default().push_back(now);
        if let Some(v) = st.npcs.get_mut(&e) {
            v.last_line = Some(l.id.clone());
            v.busy_until = now + l.duration;
            if usage == LineUse::Reaction {
                v.next_react = now + 30.0;
            }
        }
        commands.entity(e).try_insert(NpcSpeech { line: l.id.clone(), since_tick: tick, duration: l.duration });
    }
}

/// `voices: per minute | ...` — the speech rate the owner hears (docs/design/npc-schedules.md §5b).
fn log_speech(time: Res<Time<Real>>, mut next: Local<f32>, mut st: ResMut<VoiceState>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 60.0;
    let m = std::mem::take(&mut st.minute);
    info!(
        "voices: last minute: {} conversation lines + {} interjections ({} conversations started, {} running), {} greetings, {} comments, {} reactions",
        m[0], m[1], st.conversations_started, st.conversations.len(), m[2], m[3], m[4]
    );
    st.conversations_started = 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_by_identity_kind_gender_house() {
        let avail = ["t3studentgryffindormale1", "t3studentgryffindormale2", "t3studentravenclawfemale1", "adultfemalea", "adultmalea", "adultmaleb", "mirabelgarlick"];
        let v = voice_for("SomeBoy", NpcKind::Student, Gender::Male, House::Gryffindor, &avail).unwrap();
        assert!(v.starts_with("t3studentgryffindormale"));
        assert_eq!(voice_for("SomeBoy", NpcKind::Student, Gender::Male, House::Gryffindor, &avail), Some(v));
        assert_eq!(voice_for("Her", NpcKind::Student, Gender::Female, House::Ravenclaw, &avail).as_deref(), Some("t3studentravenclawfemale1"));
        assert!(voice_for("Shopkeeper", NpcKind::Townsperson, Gender::Male, House::Gryffindor, &avail).unwrap().starts_with("adultmale"));
        assert_eq!(voice_for("Nick", NpcKind::Ghost, Gender::Male, House::Gryffindor, &avail), None);
        assert_eq!(voice_for("MirabelGarlick", NpcKind::Staff, Gender::Female, House::Gryffindor, &avail).as_deref(), Some("mirabelgarlick"));
        assert!(voice_for("Huff", NpcKind::Student, Gender::Female, House::Hufflepuff, &avail).is_some_and(|v| v.contains("female")));
    }

    #[test]
    fn stories_are_consecutive_runs() {
        let l = |n: u32, u| Line { id: format!("x_{n}"), n, duration: 2.0, usage: u, tags: 0 };
        let lines = vec![l(10000, LineUse::Chatter), l(10001, LineUse::Chatter), l(10002, LineUse::Interjection), l(10003, LineUse::Chatter), l(10010, LineUse::Chatter)];
        let mut st = VoiceState::default();
        for _ in 0..20 {
            let r = story(&mut st, &lines);
            assert!(r.len() >= 2);
            assert!(r.windows(2).all(|w| w[1].n == w[0].n + 1));
        }
    }
}
