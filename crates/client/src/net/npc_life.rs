//! Living NPCs (docs/design/living-npcs.md): what each NPC body animates and looks at, from the
//! server's replicated task (`Npc::task`) and the shared ambient clock. Pure functions, so every
//! client given the same bodies at the same clock picks the same clips, turns and gazes.
//!
//! - **Great Hall meals** (seated `Eat`): diners side by side on a bench form table groups of 2-3.
//!   Each group takes turns on the shared clock: in a talking turn one diner talks to a neighbour
//!   with HL's table talk loops (`StuM_STN_SIT_TableBench_Talk_L/_R/_LRFwd`, `StuF_..._Talk`,
//!   `_Eat_Talk`) while the others look up at them (`Eat_Look`) or eat on, all looking at the
//!   speaker; quiet turns are eating. Every diner cycles HL's eat variations
//!   (`SDA_Animations_GreatHallTable_Update`: `Eat_Generic_V0n`, napkin, drink).
//! - **Standing conversations** (`Talk`): talkers within `npclife.talk_group_m` (chained) are one
//!   group. Three or four hold HL's per-slot group conversation (`HU_STN_STND_3P_FS_Conversation`,
//!   `HUM_STN_STND_4P_FS_Conversation_Shady`), phase-locked so the slots play in step; two, or five
//!   and more, take speaking turns (`HU_STN_STND_Conv_Talk` / `_Conv_Listen`). Listeners look at the
//!   speaker; the speaker looks at one listener after another.
//!   Idle standers who have stood still a moment (`npclife.stand_settle_secs`) join standers near
//!   them, so people standing together talk instead of standing apart. Listeners of two-person and
//!   large conversations take HL's idle breaks now and then (`npclife.stand_break_*`); someone
//!   standing truly alone stands in HL's idle with its idle breaks (`anim::runtime::idle_fidgets`).
//! - **Across the aisle** (Great Hall): back-to-back diners of adjacent tables sometimes sit turned
//!   round chatting (HL `SDA_Animations_Across_Isle_Chat_GreatHall`: `StuM/StuF_STN_SIT_TableBench_180_*`,
//!   whose root is turned 180 degrees), looking at each other (`npclife.aisle_*`).
//! - **Glances**: anyone without a conversation partner to look at glances at a player within
//!   `npclife.glance_m` in front of them, now and then.
//! - **Benches** (`Sit` outside class): HL's bench idles in turn; **shopkeepers** standing at their
//!   place: HL's counter actions in turn.
//! - **Startled** (`React`, round 2): one of HL's `DragonFight_React_*` one-shots by stable key,
//!   from its start; **ground sitting** (`GroundSit`): HL's `FreeSit_Bored` / `_Observe` loops in
//!   turn (`npclife.sit_pick_secs`).
//! - Everything else: the task's single clip (`NpcTask::overlay`), browse breaks as before.

use bevy::prelude::*;
use shared::ambient::{NpcKind, NpcTask, life_tuning as tune};

/// Eye height above the feet, standing and seated (look-at targets).
pub const STAND_EYES: f32 = 1.6;
pub const SEAT_EYES: f32 = 1.15;
/// Eye height of someone sitting on the ground (HL's `FreeSit_*`).
pub const GROUND_EYES: f32 = 0.8;
/// HL's reaction one-shots `React` picks from (`assets/animsets/npc.ron`).
pub const REACT_CLIPS: [&str; 6] = ["react_scared_1", "react_scared_2", "react_small_1", "react_small_2", "react_stepback_1", "react_stepback_2"];
/// How long a browsing NPC looks up from its browse loop for a fidget.
pub const BROWSE_BREAK_S: f64 = 4.5;

/// One NPC body as the client sees it.
#[derive(Clone, Debug)]
pub struct Body {
    /// Stable per-body key (the same on every client).
    pub key: u64,
    pub feet: Vec3,
    /// Facing about +Y (forward = -Z rotated by it).
    pub yaw: f32,
    pub task: NpcTask,
    pub kind: NpcKind,
    pub female: bool,
    pub moving: bool,
    /// Its activity is a lesson (classroom seats keep the plain seat pose).
    pub in_class: bool,
    /// It has stood still at least `npclife.stand_settle_secs` (not just pausing on a walk).
    pub settled: bool,
}

impl Body {
    pub fn eyes(&self) -> Vec3 {
        self.feet
            + Vec3::Y
                * match self.task {
                    _ if self.moving => STAND_EYES,
                    NpcTask::GroundSit => GROUND_EYES,
                    t if t.seated() => SEAT_EYES,
                    _ => STAND_EYES,
                }
    }
}

/// What a body does now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choice {
    /// Overlay to hold (`a|b`: the first the set has); `None` = the plain state machine.
    pub hold: Option<String>,
    /// Seconds into the held clip (wrapped by its span) on the shared clock.
    pub phase: f64,
    /// A browse break: play this `idle_fidget_<k>` as the browse loop fades.
    pub fidget: Option<u64>,
    /// World point the head turns to.
    pub look: Option<Vec3>,
    /// Share of the full turn toward `look`.
    pub look_weight: f32,
    /// For the `npc-anim` log.
    pub role: &'static str,
    /// The held clip turns the body round (HL's `_180` aisle clips): the head turns from the
    /// body's back, not its front.
    pub turned: bool,
}

fn mix(a: u64, b: u64) -> u64 {
    let mut z = a ^ b.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn unit(h: u64) -> f64 {
    (h >> 11) as f64 / (1u64 << 53) as f64
}

/// A cycle on the shared clock for `key`: its length is between `lo` and `hi` (by key), its start
/// offset by key. Returns (cycle index, seconds into it, length).
fn cycle(t: f64, key: u64, lo: f32, hi: f32) -> (u64, f64, f64) {
    let (lo, hi) = (lo.min(hi) as f64, lo.max(hi) as f64);
    let len = (lo + unit(mix(key, 1)) * (hi - lo)).max(0.5);
    let x = t.max(0.0) + unit(mix(key, 2)) * len;
    let n = (x / len).floor();
    (n as u64, x - n * len, len)
}

fn forward(yaw: f32) -> Vec3 {
    Quat::from_rotation_y(yaw) * Vec3::NEG_Z
}

fn right(yaw: f32) -> Vec3 {
    Quat::from_rotation_y(yaw) * Vec3::X
}

/// Connected groups of `members` (indices into `bodies`) under `near`, each sorted by key, the
/// groups ordered by their smallest key.
fn components(bodies: &[Body], members: &[usize], near: impl Fn(&Body, &Body) -> bool) -> Vec<Vec<usize>> {
    let mut parent: Vec<usize> = (0..members.len()).collect();
    fn find(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    for a in 0..members.len() {
        for b in (a + 1)..members.len() {
            if near(&bodies[members[a]], &bodies[members[b]]) {
                let (ra, rb) = (find(&mut parent, a), find(&mut parent, b));
                if ra != rb {
                    parent[ra] = rb;
                }
            }
        }
    }
    let mut groups: std::collections::BTreeMap<usize, Vec<usize>> = Default::default();
    for a in 0..members.len() {
        let r = find(&mut parent, a);
        groups.entry(r).or_default().push(members[a]);
    }
    let mut out: Vec<Vec<usize>> = groups.into_values().collect();
    for g in &mut out {
        g.sort_by_key(|&i| bodies[i].key);
    }
    out.sort_by_key(|g| bodies[g[0]].key);
    out
}

/// A group's stable id (its members' keys).
fn group_id(bodies: &[Body], g: &[usize]) -> u64 {
    let mut keys: Vec<u64> = g.iter().map(|&i| bodies[i].key).collect();
    keys.sort_unstable();
    keys.iter().fold(0x51_7cc1_b727_220a, |h, k| mix(h, *k))
}

/// Table groups: rows of diners side by side on a bench (same facing, within
/// `npclife.meal_neighbour_m`), ordered left to right as they sit and cut into groups of at most
/// `npclife.meal_group_max`, as even as possible.
pub fn meal_groups(bodies: &[Body]) -> Vec<Vec<usize>> {
    meal_groups_except(bodies, &vec![false; bodies.len()])
}

/// [`meal_groups`] without the diners marked in `skip` (turned round across the aisle).
fn meal_groups_except(bodies: &[Body], skip: &[bool]) -> Vec<Vec<usize>> {
    let diners: Vec<usize> = (0..bodies.len()).filter(|&i| bodies[i].task == NpcTask::Eat && !bodies[i].moving && !skip[i]).collect();
    let reach = tune::MEAL_NEIGHBOUR_M.get();
    let rows = components(bodies, &diners, |a, b| {
        a.feet.with_y(0.0).distance(b.feet.with_y(0.0)) < reach && (a.feet.y - b.feet.y).abs() < 0.5 && forward(a.yaw).dot(forward(b.yaw)) > 0.8
    });
    let max = tune::MEAL_GROUP_MAX.get().max(2) as usize;
    let mut out = vec![];
    for mut row in rows {
        let r = right(bodies[row[0]].yaw);
        row.sort_by(|&a, &b| bodies[a].feet.dot(r).total_cmp(&bodies[b].feet.dot(r)).then(bodies[a].key.cmp(&bodies[b].key)));
        let k = row.len().div_ceil(max);
        let (base, extra) = (row.len() / k, row.len() % k);
        let mut at = 0;
        for g in 0..k {
            let n = base + usize::from(g < extra);
            out.push(row[at..at + n].to_vec());
            at += n;
        }
    }
    out
}

/// Aisle pairs: two diners back to back across the aisle between adjacent tables (opposite
/// facings, each behind the other within `npclife.aisle_reach_m`, not off to the side), matched
/// nearest first; each diner in at most one pair.
pub fn aisle_pairs(bodies: &[Body]) -> Vec<(usize, usize)> {
    let reach = tune::AISLE_REACH_M.get();
    let diners: Vec<usize> = (0..bodies.len()).filter(|&i| bodies[i].task == NpcTask::Eat && !bodies[i].moving && bodies[i].kind != NpcKind::Ghost).collect();
    let mut cands = vec![];
    for (x, &a) in diners.iter().enumerate() {
        for &b in &diners[x + 1..] {
            let (p, q) = (&bodies[a], &bodies[b]);
            if forward(p.yaw).dot(forward(q.yaw)) > -0.8 || (p.feet.y - q.feet.y).abs() > 0.5 {
                continue;
            }
            let d = (q.feet - p.feet).with_y(0.0);
            // Behind `p` (and so behind `q` too: they face opposite ways), not across a table.
            let behind = -d.dot(forward(p.yaw));
            if (0.6..reach).contains(&behind) && d.dot(right(p.yaw)).abs() < 0.7 {
                cands.push((d.length(), p.key.min(q.key), a, b));
            }
        }
    }
    cands.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));
    let mut used = vec![false; bodies.len()];
    let mut out = vec![];
    for (_, _, a, b) in cands {
        if !used[a] && !used[b] {
            used[a] = true;
            used[b] = true;
            out.push(if bodies[a].key < bodies[b].key { (a, b) } else { (b, a) });
        }
    }
    out.sort_by_key(|&(a, _)| bodies[a].key);
    out
}

/// Is `b` an idle stander who joins standers near it (a settled, standing person, not at work)?
fn idle_joiner(b: &Body) -> bool {
    b.task == NpcTask::Idle && b.settled && !b.moving && !b.in_class && matches!(b.kind, NpcKind::Student | NpcKind::Staff | NpcKind::Townsperson)
}

/// Standing conversations: talkers (and settled idle standers, [`idle_joiner`]) within
/// `npclife.talk_group_m` of each other, chained. A lone idle stander is no conversation.
pub fn talk_groups(bodies: &[Body]) -> Vec<Vec<usize>> {
    let talkers: Vec<usize> = (0..bodies.len())
        .filter(|&i| (bodies[i].task == NpcTask::Talk && !bodies[i].moving && bodies[i].kind != NpcKind::Ghost) || idle_joiner(&bodies[i]))
        .collect();
    let reach = tune::TALK_GROUP_M.get();
    let mut out = components(bodies, &talkers, |a, b| a.feet.distance(b.feet) < reach);
    out.retain(|g| g.len() > 1 || bodies[g[0]].task == NpcTask::Talk);
    out
}

/// A listener's idle break (HL's `Hu_BM_IdleBreak_LF_*`, every `npclife.stand_break_*` seconds
/// on its own clock, for [`BROWSE_BREAK_S`]): the fidget to play, if it is in one now.
fn stand_break(b: &Body, t: f64) -> Option<u64> {
    let (n, into, _) = cycle(t, mix(b.key, 0x1B), tune::STAND_BREAK_MIN_SECS.get(), tune::STAND_BREAK_MAX_SECS.get());
    (into < BROWSE_BREAK_S).then(|| 1 + mix(b.key, n ^ 0xF1D) % 7)
}

/// A listener's choice: HL's listen loop, or an idle break now and then; looking at `at` either way.
fn listen(b: &Body, t: f64, at: Vec3, role: &'static str) -> Choice {
    match stand_break(b, t) {
        Some(k) => Choice { hold: None, fidget: Some(k), look: Some(at), look_weight: 1.0, role: "listen-break", ..default() },
        None => Choice { hold: Some("task_talk_listen|task_talk".into()), phase: t + unit(b.key) * 60.0, look: Some(at), look_weight: 1.0, role, ..default() },
    }
}

/// One aisle pair's stretch: both sit turned round to each other (an `aisle_*` clip each, looking at
/// the other), or `None` while they face their tables.
fn aisle_pair(bodies: &[Body], (a, b): (usize, usize), t: f64) -> Option<[Choice; 2]> {
    let pid = mix(bodies[a].key, bodies[b].key);
    let (n, into, _) = cycle(t, pid, tune::AISLE_TURN_MIN_SECS.get(), tune::AISLE_TURN_MAX_SECS.get());
    if unit(mix(pid, n.wrapping_mul(7) + 3)) >= tune::AISLE_SHARE.get() as f64 {
        return None;
    }
    let pick = |i: usize, other: usize| {
        let d = &bodies[i];
        let v = mix(d.key, n) % if d.female { 3 } else { 4 };
        let hold = if d.female { format!("aisle_f{}|dine_look_f|task_eat_f|task_eat", v + 1) } else { format!("aisle_m{}|dine_look_m|task_eat_m|task_eat", v + 1) };
        Choice { hold: Some(hold), phase: into + unit(mix(d.key, n ^ 0xA15)) * 20.0, look: Some(bodies[other].eyes()), look_weight: 1.0, role: "aisle", turned: true, ..default() }
    };
    Some([pick(a, b), pick(b, a)])
}

fn g(female: bool, m: &str, f: &str) -> String {
    if female { f.to_owned() } else { m.to_owned() }
}

/// A diner's own eating action (HL's Great Hall table variations), changing every
/// `meal_pick_*` seconds: (overlay, seconds into it).
fn dine_pick(b: &Body, t: f64) -> (String, f64) {
    let (n, into, _) = cycle(t, mix(b.key, 0xD1), tune::MEAL_PICK_MIN_SECS.get(), tune::MEAL_PICK_MAX_SECS.get());
    let r = mix(b.key, n) % 100;
    let name = match (b.female, r) {
        (false, 0..=29) => "dine_eat1_m|task_eat_m|task_eat",
        (false, 30..=59) => "dine_eat2_m|task_eat_m|task_eat",
        (false, 60..=79) => "task_eat_m|task_eat",
        (false, 80..=91) => "dine_look_m|task_eat_m|task_eat",
        (false, _) => "dine_napkin_m|task_eat_m|task_eat",
        (true, 0..=29) => "dine_eat1_f|task_eat_f|task_eat",
        (true, 30..=59) => "dine_eat2_f|task_eat_f|task_eat",
        (true, 60..=77) => "task_eat_f|task_eat",
        (true, 78..=89) => "dine_drink_f|task_eat_f|task_eat",
        (true, _) => "dine_look_f|task_eat_f|task_eat",
    };
    // Into the clip by a per-pick offset, so two diners on the same variation aren't in step.
    (name.to_owned(), into + unit(mix(b.key, n ^ 0x77)) * 30.0)
}

/// One table group's turn: (member index → choice).
fn dine_group(bodies: &[Body], group: &[usize], t: f64, out: &mut [Choice]) {
    let gid = group_id(bodies, group);
    let (n, into, _) = cycle(t, gid, tune::MEAL_TURN_MIN_SECS.get(), tune::MEAL_TURN_MAX_SECS.get());
    let talking = group.len() >= 2 && unit(mix(gid, n.wrapping_mul(3) + 11)) < tune::MEAL_TALK_SHARE.get() as f64;
    if !talking {
        for &i in group {
            let (hold, phase) = dine_pick(&bodies[i], t);
            out[i] = Choice { hold: Some(hold), phase, role: "eat", ..default() };
        }
        return;
    }
    let si = (mix(gid, n.wrapping_mul(3) + 12) % group.len() as u64) as usize;
    let speaker = group[si];
    // The neighbour addressed: at an end of the row the only one, else either side.
    let ai = if si == 0 {
        1
    } else if si + 1 == group.len() || mix(gid, n ^ 0x5A) & 1 == 0 {
        si - 1
    } else {
        si + 1
    };
    let addressee = group[ai];
    let sp = &bodies[speaker];
    let on_right = (bodies[addressee].feet - sp.feet).dot(right(sp.yaw)) > 0.0;
    let v = mix(gid, n.wrapping_mul(3) + 13) % 3;
    let talk = match (sp.female, v) {
        (false, 0) if on_right => "dine_talk_r_m|dine_talk_m|task_eat_m|task_eat",
        (false, 0) => "dine_talk_l_m|dine_talk_m|task_eat_m|task_eat",
        (false, 1) => "dine_talk_m|task_eat_m|task_eat",
        (false, _) => "dine_talk_fwd_m|dine_talk_m|task_eat_m|task_eat",
        (true, 0) => "dine_talk_f|task_eat_f|task_eat",
        (true, 1) => "dine_talk_fwd_f|dine_talk_f|task_eat_f|task_eat",
        (true, _) => "dine_eattalk_f|dine_talk_f|task_eat_f|task_eat",
    };
    out[speaker] = Choice {
        hold: Some(talk.to_owned()),
        phase: into + unit(mix(gid, n ^ 0x33)) * 20.0,
        look: Some(bodies[addressee].eyes()),
        look_weight: 1.0,
        role: "meal-talk",
        ..default()
    };
    for &i in group.iter().filter(|&&i| i != speaker) {
        let b = &bodies[i];
        let (hold, phase) = if unit(mix(b.key, n.wrapping_mul(5) + 1)) < tune::MEAL_LISTEN_LOOK_SHARE.get() as f64 {
            (g(b.female, "dine_look_m|task_eat_m|task_eat", "dine_look_f|task_eat_f|task_eat"), into + unit(mix(b.key, n)) * 15.0)
        } else {
            dine_pick(b, t)
        };
        out[i] = Choice { hold: Some(hold), phase, look: Some(sp.eyes()), look_weight: 1.0, role: "meal-listen", ..default() };
    }
}

/// One standing conversation.
fn talk_group(bodies: &[Body], group: &[usize], t: f64, out: &mut [Choice]) {
    if group.len() < 2 {
        let i = group[0];
        let b = &bodies[i];
        // The server put it in `Talk` because someone stands with it (in any task): talk with them —
        // turns of talking and listening on its own clock, looking at them.
        // Its company may stand a little further off than a circle's members (a talk station's
        // other place, a browser at the next stall).
        let reach = tune::TALK_GROUP_M.get() * 1.5;
        let partner = (0..bodies.len())
            .filter(|&j| j != i && bodies[j].kind != NpcKind::Ghost && !bodies[j].moving && bodies[j].feet.distance(b.feet) < reach)
            .min_by(|&x, &y| bodies[x].feet.distance(b.feet).total_cmp(&bodies[y].feet.distance(b.feet)));
        out[i] = match partner {
            Some(j) => {
                let (n, _, _) = cycle(t, mix(b.key, 0x7A1C), tune::TALK_TURN_MIN_SECS.get(), tune::TALK_TURN_MAX_SECS.get());
                if mix(b.key, n) & 1 == 0 {
                    Choice { hold: Some("task_talk_speak|task_talk".into()), phase: t + unit(b.key) * 60.0, look: Some(bodies[j].eyes()), look_weight: 1.0, role: "talk-partner", ..default() }
                } else {
                    listen(b, t, bodies[j].eyes(), "talk-partner")
                }
            }
            // Nobody to talk to: HL's idle stance with its idle breaks (`anim::runtime::idle_fidgets`),
            // glancing at passers-by — not a conversation loop talking to the air.
            None => Choice { hold: None, role: "stand", ..default() },
        };
        return;
    }
    let gid = group_id(bodies, group);
    let (n, into, _) = cycle(t, gid, tune::TALK_TURN_MIN_SECS.get(), tune::TALK_TURN_MAX_SECS.get());
    let speaker = group[(mix(gid, n) % group.len() as u64) as usize];
    let listeners: Vec<usize> = group.iter().copied().filter(|&i| i != speaker).collect();
    // The speaker turns from one listener to the next every ~3.5 s.
    let addressee = listeners[((mix(gid, n ^ 0x99) + (into / 3.5) as u64) % listeners.len() as u64) as usize];
    let slots = (3..=4).contains(&group.len());
    let weight = if slots { tune::SLOT_LOOK_WEIGHT.get() } else { 1.0 };
    for (slot, &i) in group.iter().enumerate() {
        let b = &bodies[i];
        let look = if i == speaker { bodies[addressee].eyes() } else { bodies[speaker].eyes() };
        out[i] = if slots {
            // HL's per-slot clips are one choreography: every member at the same clip time.
            Choice { hold: Some(format!("task_{}p_a{}|task_talk", group.len(), slot + 1)), phase: t, look: Some(look), look_weight: weight, role: "talk-slot", ..default() }
        } else if i == speaker {
            Choice { hold: Some("task_talk_speak|task_talk".into()), phase: t + unit(b.key) * 60.0, look: Some(look), look_weight: weight, role: "talk-speak", ..default() }
        } else {
            listen(b, t, look, "talk-listen")
        };
    }
}

/// A glance at a passing player lasts at most this long (s), whatever `npclife.glance_share` of the
/// cycle is: a longer look reads as a stare (trailer6, 2026-12-02).
pub const GLANCE_MAX_S: f64 = 2.0;
/// At most this many NPCs glance at the same player at once (the nearest): a whole crowd turning
/// its heads to one passer-by is uncanny.
pub const GLANCERS_PER_PLAYER: usize = 2;

/// The nearest player in front of `b` within `npclife.glance_m` (its index in `players`), during
/// `b`'s glance window.
fn glance(b: &Body, players: &[Vec3], t: f64) -> Option<usize> {
    let reach = tune::GLANCE_M.get();
    if reach <= 0.0 {
        return None;
    }
    let eyes = b.eyes();
    let fwd = forward(b.yaw);
    let (i, _) = players
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            let d = (**p - eyes).with_y(0.0);
            d.length() < reach && d.length() > 0.3 && fwd.dot(d.normalize()) > -0.2
        })
        .min_by(|a, b| a.1.distance_squared(eyes).total_cmp(&b.1.distance_squared(eyes)))?;
    let c = tune::GLANCE_CYCLE_SECS.get();
    let (_, into, len) = cycle(t, mix(b.key, 0x61A), c, c * 1.4);
    (into < (len * tune::GLANCE_SHARE.get() as f64).min(GLANCE_MAX_S)).then_some(i)
}

/// What every body does at shared-clock time `t` (seconds); `players` are players' eye points.
pub fn choose(bodies: &[Body], players: &[Vec3], t: f64) -> Vec<Choice> {
    let mut out = vec![Choice::default(); bodies.len()];
    let mut done = vec![false; bodies.len()];
    for pair in aisle_pairs(bodies) {
        if let Some([a, b]) = aisle_pair(bodies, pair, t) {
            (out[pair.0], out[pair.1]) = (a, b);
            (done[pair.0], done[pair.1]) = (true, true);
        }
    }
    let turned = done.clone();
    for group in meal_groups_except(bodies, &turned) {
        dine_group(bodies, &group, t, &mut out);
        group.iter().for_each(|&i| done[i] = true);
    }
    for group in talk_groups(bodies) {
        talk_group(bodies, &group, t, &mut out);
        group.iter().for_each(|&i| done[i] = true);
    }
    // Glances: (player, distance, body) for everyone free to look up, then only the nearest
    // `GLANCERS_PER_PLAYER` per player do.
    let mut glances: Vec<(usize, f32, usize)> = vec![];
    for (i, b) in bodies.iter().enumerate() {
        if !done[i] {
            out[i] = single(b, t);
        }
        if out[i].look.is_none()
            && b.kind != NpcKind::Ghost
            && let Some(p) = glance(b, players, t)
        {
            glances.push((p, players[p].distance(b.eyes()), i));
        }
    }
    glances.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut taken = (usize::MAX, 0);
    for (p, _, i) in glances {
        taken = if taken.0 == p { (p, taken.1 + 1) } else { (p, 1) };
        if taken.1 <= GLANCERS_PER_PLAYER {
            out[i].look = Some(players[p]);
            out[i].look_weight = 1.0;
        }
    }
    out
}

/// A body on its own: its task's clip, with HL's variations where they exist.
fn single(b: &Body, t: f64) -> Choice {
    if b.moving {
        return Choice { hold: None, role: "walk", ..default() };
    }
    match b.task {
        NpcTask::Browse | NpcTask::Idle if b.kind == NpcKind::Vendor => {
            let p = tune::VENDOR_PICK_SECS.get();
            let (n, into, _) = cycle(t, mix(b.key, 0xF0), p * 0.7, p * 1.3);
            let name = match mix(b.key, n) % 4 {
                0 => "vend_lean|task_browse",
                1 => "vend_ledger|task_browse",
                2 => "vend_tea|task_drink|task_browse",
                _ => "task_clean|task_browse",
            };
            Choice { hold: Some(name.into()), phase: into, role: "vendor", ..default() }
        }
        NpcTask::Browse if b.kind != NpcKind::Ghost => {
            // HL's browse loop is nearly still (a long look at a planter or a shelf): every 12-20 s
            // the browser looks up from it for a few seconds and plays one of the LF idle fidgets.
            let cycle = 12.0 + (b.key % 9) as f64;
            let shifted = t + (b.key % 997) as f64 * 0.37;
            if shifted.rem_euclid(cycle) < BROWSE_BREAK_S {
                let n = (shifted / cycle).floor() as u64;
                Choice { hold: None, fidget: Some(1 + (b.key ^ n.wrapping_mul(0x9e37_79b9)) % 7), role: "browse-break", ..default() }
            } else {
                Choice { hold: b.task.overlay(b.female).map(str::to_owned), role: "browse", ..default() }
            }
        }
        NpcTask::Sit if !b.in_class && b.kind != NpcKind::Ghost => {
            let p = tune::SIT_PICK_SECS.get();
            let (n, into, _) = cycle(t, mix(b.key, 0xB3), p * 0.7, p * 1.3);
            let name = match mix(b.key, n) % 3 {
                0 => "sit_bench_idle",
                1 => "sit_bench_look",
                _ => "sit_bench_read",
            };
            Choice { hold: Some(name.into()), phase: into, role: "bench", ..default() }
        }
        // Round 2: startled by a spell landing beside it: one of HL's reaction one-shots from its
        // start (held, so it ends on its last frame until the task changes and it fades).
        NpcTask::React if b.kind != NpcKind::Ghost => {
            let clip = REACT_CLIPS[(mix(b.key, 0x5EAC) % REACT_CLIPS.len() as u64) as usize];
            Choice { hold: Some(format!("{clip}|spell_flinch_bck")), phase: 0.0, role: "react", ..default() }
        }
        // Round 2: sitting on the ground, HL's prop-free free-sit loops in turn.
        NpcTask::GroundSit if b.kind != NpcKind::Ghost => {
            let p = tune::SIT_PICK_SECS.get();
            let (n, into, _) = cycle(t, mix(b.key, 0x6D5), p * 0.7, p * 1.3);
            let name = match (mix(b.key, n) % 2, b.female) {
                (0, false) => "groundsit_bored_m|groundsit_observe_m|task_browse",
                (_, false) => "groundsit_observe_m|groundsit_bored_m|task_browse",
                (0, true) => "groundsit_bored_f|groundsit_observe_f|task_browse",
                (_, true) => "groundsit_observe_f|groundsit_bored_f|task_browse",
            };
            Choice { hold: Some(name.into()), phase: into + unit(mix(b.key, 0x6D6)) * 20.0, role: "groundsit", ..default() }
        }
        _ => Choice { hold: b.task.overlay(b.female).map(str::to_owned), phase: unit(b.key) * 30.0, role: "task", ..default() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(key: u64, x: f32, z: f32, yaw: f32, task: NpcTask) -> Body {
        Body { key, feet: Vec3::new(x, 0.0, z), yaw, task, kind: NpcKind::Student, female: key % 2 == 0, moving: false, in_class: false, settled: true }
    }

    /// A bench of seven diners facing -Z, 0.65 m apart, and a second bench facing them across the
    /// table: two rows, cut into groups of 3, 2, 2 (as even as possible), left to right.
    #[test]
    fn meal_groups_follow_benches() {
        let mut b: Vec<Body> = (0..7).map(|i| body(100 + i, i as f32 * 0.65, 0.0, 0.0, NpcTask::Eat)).collect();
        b.extend((0..3).map(|i| body(200 + i, i as f32 * 0.65, -1.6, std::f32::consts::PI, NpcTask::Eat)));
        let groups = meal_groups(&b);
        let sizes: Vec<usize> = groups.iter().map(Vec::len).collect();
        assert_eq!(sizes.iter().sum::<usize>(), 10);
        assert!(sizes.iter().all(|&s| (2..=3).contains(&s)), "{sizes:?}");
        // Members of a group are neighbours on one bench.
        for g in &groups {
            for w in g.windows(2) {
                assert!(b[w[0]].feet.distance(b[w[1]].feet) < 0.7, "{g:?}");
            }
        }
    }

    /// Every diner always has a clip (never frozen), the choices are the same for the same clock
    /// and change over time; in a talking turn the speaker looks at a neighbour and the rest at it.
    #[test]
    fn diners_eat_talk_and_listen() {
        let b: Vec<Body> = (0..3).map(|i| body(10 + i, i as f32 * 0.65, 0.0, 0.0, NpcTask::Eat)).collect();
        let mut talked = false;
        let mut seen = std::collections::HashSet::new();
        for k in 0..400 {
            let t = 1000.0 + k as f64 * 1.5;
            let c = choose(&b, &[], t);
            assert_eq!(c, choose(&b, &[], t), "deterministic");
            for x in &c {
                assert!(x.hold.is_some(), "a diner holds a clip");
                seen.insert(x.hold.clone().unwrap());
            }
            if let Some(s) = c.iter().position(|x| x.role == "meal-talk") {
                talked = true;
                for (i, x) in c.iter().enumerate().filter(|(i, _)| *i != s) {
                    assert_eq!(x.role, "meal-listen");
                    assert_eq!(x.look, Some(b[s].eyes()), "listener {i} looks at the speaker");
                }
                let target = c[s].look.unwrap();
                assert!(b.iter().enumerate().any(|(i, d)| i != s && d.eyes() == target && d.feet.distance(b[s].feet) < 0.7));
            }
        }
        assert!(talked, "someone talks at the table");
        assert!(seen.len() >= 6, "variety of clips: {seen:?}");
    }

    /// A lone diner (no neighbour) still eats and changes what it does.
    #[test]
    fn lone_diner_varies() {
        let b = vec![body(7, 0.0, 0.0, 0.0, NpcTask::Eat)];
        let picks: std::collections::HashSet<String> = (0..200).map(|k| choose(&b, &[], k as f64 * 5.0)[0].hold.clone().unwrap()).collect();
        assert!(picks.len() >= 3, "{picks:?}");
    }

    /// Three talkers in a circle play HL's 3-person slot clips at the same clip time; a pair takes
    /// turns, the listener looking at the speaker.
    #[test]
    fn conversations_sync_and_take_turns() {
        let b = vec![body(1, 0.0, 0.0, 0.0, NpcTask::Talk), body(2, 1.2, 0.0, 0.0, NpcTask::Talk), body(3, 0.6, 1.0, 0.0, NpcTask::Talk)];
        let c = choose(&b, &[], 500.0);
        let holds: Vec<&str> = c.iter().map(|x| x.hold.as_deref().unwrap()).collect();
        assert_eq!(holds, ["task_3p_a1|task_talk", "task_3p_a2|task_talk", "task_3p_a3|task_talk"]);
        assert!(c.iter().all(|x| x.phase == 500.0));
        let pair = vec![body(1, 0.0, 0.0, 0.0, NpcTask::Talk), body(2, 1.1, 0.0, 0.0, NpcTask::Talk)];
        let mut speakers = std::collections::HashSet::new();
        for k in 0..60 {
            let c = choose(&pair, &[], k as f64 * 4.0);
            let s = c.iter().position(|x| x.role == "talk-speak").expect("one speaker");
            assert!(["talk-listen", "listen-break"].contains(&c[1 - s].role), "{}", c[1 - s].role);
            assert_eq!(c[1 - s].look, Some(pair[s].eyes()), "the listener looks at the speaker, in a break too");
            speakers.insert(s);
        }
        assert_eq!(speakers.len(), 2, "roles swap");
    }

    /// A talker whose company isn't talking (another task) still talks to it: turns of talking and
    /// listening, looking at it, also a little further off than a circle (4 m); truly alone, HL's
    /// idle stance (no held clip: the idle breaks of `anim::runtime` play).
    #[test]
    fn lone_talker_talks_to_company() {
        let mut b = vec![body(1, 0.0, 0.0, 0.0, NpcTask::Talk), body(2, 1.0, 0.0, 0.0, NpcTask::Browse)];
        let roles: std::collections::HashSet<String> = (0..80).filter_map(|k| choose(&b, &[], k as f64 * 3.0)[0].hold.clone()).collect();
        assert!(roles.contains("task_talk_speak|task_talk") && roles.contains("task_talk_listen|task_talk"), "{roles:?}");
        assert_eq!(choose(&b, &[], 5.0)[0].look, Some(b[1].eyes()));
        b[1].feet = Vec3::new(4.0, 0.0, 0.0);
        assert_eq!(choose(&b, &[], 5.0)[0].look, Some(b[1].eyes()), "company 4 m off");
        b[1].feet = Vec3::new(9.0, 0.0, 0.0);
        let c = choose(&b, &[], 5.0)[0].clone();
        assert_eq!((c.role, c.hold), ("stand", None));
    }

    /// Listeners take HL's idle breaks now and then (a fidget as the listen loop fades), at a
    /// natural rate (every 7-13 s for 4.5 s), still looking at the speaker.
    #[test]
    fn listeners_take_idle_breaks() {
        let pair = vec![body(1, 0.0, 0.0, 0.0, NpcTask::Talk), body(2, 1.1, 0.0, 0.0, NpcTask::Talk)];
        let (mut breaks, mut listening, mut prev) = (0, 0, false);
        let mut fidgets = std::collections::HashSet::new();
        for k in 0..1200 {
            let c = choose(&pair, &[], 2000.0 + k as f64 * 0.5);
            let x = &c[0];
            let now = x.role == "listen-break";
            if now {
                assert!(x.hold.is_none() && x.look == Some(pair[1].eyes()));
                fidgets.insert(x.fidget.expect("a fidget"));
                if !prev {
                    breaks += 1;
                }
            }
            listening += usize::from(now || x.role == "talk-listen");
            prev = now;
        }
        // 600 s, about half of it listening: one break per ~10 s of listening.
        assert!(listening > 200, "{listening}");
        let per_min = breaks as f64 / (listening as f64 * 0.5 / 60.0);
        assert!((2.0..10.0).contains(&per_min), "{breaks} breaks in {listening} listening samples ({per_min:.1}/min)");
        assert!(fidgets.len() >= 4, "{fidgets:?}");
    }

    /// Idle standers who have settled join a conversation with each other (and with talkers);
    /// one just pausing on its walk (not settled) or standing alone does not.
    #[test]
    fn idle_standers_converse() {
        let mut b = vec![body(1, 0.0, 0.0, 0.0, NpcTask::Idle), body(2, 1.4, 0.0, 0.0, NpcTask::Idle)];
        assert_eq!(talk_groups(&b), vec![vec![0, 1]]);
        let c = choose(&b, &[], 50.0);
        assert!(c.iter().all(|x| x.look.is_some() && x.role != "task"), "{c:?}");
        b[1].settled = false;
        assert!(talk_groups(&b).is_empty(), "a passer-by pausing isn't a partner");
        b.truncate(1);
        assert!(talk_groups(&b).is_empty());
        assert_eq!(choose(&b, &[], 50.0)[0].role, "task");
    }

    /// Two back-to-back benches of adjacent tables (1.65 m apart, facing away from each other) pair
    /// up across the aisle; diners facing each other across a table (3.3 m) never do. A pair sits
    /// turned round (an `aisle_*` clip, `turned`) part of the time, looking at each other, and the
    /// rest of the time eats with its table.
    #[test]
    fn aisle_pairs_turn_round() {
        use std::f32::consts::PI;
        // Bench A at x=0 facing -X (yaw 90 deg), bench B at x=1.65 facing +X, table C across from A
        // at x=-3.3 facing +X.
        let mut b: Vec<Body> = (0..3).map(|i| body(10 + i, 0.0, i as f32 * 0.7, PI / 2.0, NpcTask::Eat)).collect();
        b.extend((0..3).map(|i| body(20 + i, 1.65, i as f32 * 0.7 + 0.1, -PI / 2.0, NpcTask::Eat)));
        b.extend((0..3).map(|i| body(30 + i, -3.3, i as f32 * 0.7, -PI / 2.0, NpcTask::Eat)));
        let pairs = aisle_pairs(&b);
        assert_eq!(pairs, vec![(0, 3), (1, 4), (2, 5)], "A pairs with B seat by seat, never with C");
        let (mut turned, mut samples) = (0, 0);
        for k in 0..2000 {
            let t = 100.0 + k as f64 * 0.5;
            let c = choose(&b, &[], t);
            for &(x, y) in &pairs {
                samples += 1;
                if c[x].turned {
                    turned += 1;
                    assert!(c[y].turned && c[x].role == "aisle" && c[y].role == "aisle", "both turn round together");
                    assert!(c[x].hold.as_deref().unwrap().starts_with("aisle_"));
                    assert_eq!((c[x].look, c[y].look), (Some(b[y].eyes()), Some(b[x].eyes())));
                } else {
                    assert!(!c[y].turned && c[x].hold.as_deref().is_some_and(|h| !h.starts_with("aisle_")));
                }
            }
            assert!(c[6..].iter().all(|x| !x.turned), "table C stays at its table");
        }
        let share = turned as f64 / samples as f64;
        assert!((0.12..0.5).contains(&share), "{share}");
    }


    /// A player close in front gets glanced at part of the time; one behind never.
    #[test]
    fn glances_at_players_in_front() {
        let b = vec![body(5, 0.0, 0.0, 0.0, NpcTask::Browse)];
        let front = Vec3::new(0.5, 1.6, -2.0);
        let looks = (0..400).filter(|k| choose(&b, &[front], *k as f64 * 0.5)[0].look == Some(front)).count();
        assert!(looks > 40 && looks < 300, "{looks}");
        let behind = Vec3::new(0.0, 1.6, 2.5);
        assert!((0..400).all(|k| choose(&b, &[behind], k as f64 * 0.5)[0].look.is_none()));
    }

    /// trailer6: a glance is brief (never more than `GLANCE_MAX_S` in a row), and a crowd standing
    /// round one player never turns its heads to them all at once (at most `GLANCERS_PER_PLAYER`).
    #[test]
    fn glances_are_brief_and_never_a_whole_crowd() {
        let player = Vec3::new(0.0, 1.6, 0.0);
        // Ten browsers in a ring 2.5 m round the player, each facing them.
        let ring: Vec<Body> = (0..10)
            .map(|k| {
                let a = k as f32 * std::f32::consts::TAU / 10.0;
                let (x, z) = (2.5 * a.sin(), 2.5 * a.cos());
                // Facing the centre: forward (-Z rotated by yaw) = -(x, z).
                body(100 + k, x, z, x.atan2(z), NpcTask::Browse)
            })
            .collect();
        let (mut longest, mut run, mut any) = (0.0f64, 0.0f64, false);
        for s in 0..2400 {
            let t = s as f64 * 0.05;
            let c = choose(&ring, &[player], t);
            let n = c.iter().filter(|c| c.look == Some(player)).count();
            assert!(n <= GLANCERS_PER_PLAYER, "{n} glance at once at t {t}");
            any |= n > 0;
            run = if c[0].look == Some(player) { run + 0.05 } else { 0.0 };
            longest = longest.max(run);
        }
        assert!(any, "someone glances now and then");
        assert!(longest <= GLANCE_MAX_S + 0.1, "a {longest:.1} s look is a stare");
    }

    /// Round 2: a startled body plays one of HL's reaction clips from its start (stable per key);
    /// ground sitters hold HL's free-sit loops by gender, in turn, with the eyes low.
    #[test]
    fn react_and_ground_sit() {
        let b = vec![body(3, 0.0, 0.0, 0.0, NpcTask::React)];
        let c = choose(&b, &[], 100.0);
        assert_eq!(c[0].role, "react");
        assert_eq!(c[0].phase, 0.0);
        assert!(REACT_CLIPS.iter().any(|r| c[0].hold.as_deref().unwrap().starts_with(r)));
        assert_eq!(choose(&b, &[], 101.3)[0].hold, c[0].hold, "the same clip through the reaction");
        let picks: std::collections::HashSet<String> = (0..40).map(|k| choose(&[body(k, 0.0, 0.0, 0.0, NpcTask::React)], &[], 0.0)[0].hold.clone().unwrap()).collect();
        assert!(picks.len() >= 4, "{picks:?}");
        // A reacting body never joins a conversation.
        assert!(talk_groups(&[body(1, 0.0, 0.0, 0.0, NpcTask::React), body(2, 1.0, 0.0, 0.0, NpcTask::Idle)]).is_empty());
        let (m, f) = (body(7, 0.0, 0.0, 0.0, NpcTask::GroundSit), body(8, 0.0, 0.0, 0.0, NpcTask::GroundSit));
        assert!(choose(std::slice::from_ref(&m), &[], 5.0)[0].hold.as_deref().unwrap().starts_with("groundsit_") && choose(std::slice::from_ref(&m), &[], 5.0)[0].hold.as_deref().unwrap().contains("_m|"));
        assert!(choose(std::slice::from_ref(&f), &[], 5.0)[0].hold.as_deref().unwrap().contains("_f|"));
        let holds: std::collections::HashSet<String> = (0..60).map(|k| choose(std::slice::from_ref(&m), &[], k as f64 * 10.0)[0].hold.clone().unwrap()).collect();
        assert_eq!(holds.len(), 2, "bored and observe in turn: {holds:?}");
        assert!((m.eyes().y - GROUND_EYES).abs() < 1e-6);
    }

    #[test]
    fn benches_and_vendors_vary() {
        let bench = vec![body(9, 0.0, 0.0, 0.0, NpcTask::Sit)];
        let s: std::collections::HashSet<String> = (0..300).filter_map(|k| choose(&bench, &[], k as f64 * 3.0)[0].hold.clone()).collect();
        assert_eq!(s.len(), 3, "{s:?}");
        let mut class = bench.clone();
        class[0].in_class = true;
        assert_eq!(choose(&class, &[], 10.0)[0].hold, None, "class seats keep the seat pose");
        let mut vendor = vec![body(4, 0.0, 0.0, 0.0, NpcTask::Browse)];
        vendor[0].kind = NpcKind::Vendor;
        let v: std::collections::HashSet<String> = (0..300).filter_map(|k| choose(&vendor, &[], k as f64 * 3.0)[0].hold.clone()).collect();
        assert!(v.len() >= 3, "{v:?}");
    }
}
