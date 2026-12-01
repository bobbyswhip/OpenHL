//! rc76 (owner rulings, 2026-11-14): two school rules with the house-points and detention consequences
//! the curfew already uses.
//!
//! - **The castle is a safe zone** ([`castle_gate`], [`castle_intervene`]): inside Hogwarts castle (the
//!   regions in [`CASTLE_SAFE_REGIONS`]: every `hwi_*` interior but the grotto and the groundskeeper's hut,
//!   plus the halls, towers and courtyards inside the walls; never the grounds, bridges, boathouse,
//!   greenhouses' outside, the Forest, Hogsmeade or a dungeon) a player's hit on another player does
//!   nothing. A professor steps in: the first offence of a real (UTC) day stuns and disarms the attacker
//!   for [`CASTLE_STUN_S`] with a warning (toast and owl), the second costs [`CASTLE_HP`] house points
//!   and a Trophy Room detention, the third and later [`CASTLE_HP`] × 2 and two detentions. Everyone
//!   within [`CASTLE_WITNESS_M`] reads that the professor stopped it. Formal duels (both agreed) still
//!   land; lessons stay protected everywhere (`conduct::lesson_gate`). `OPENHL_CASTLE_SAFE=0`: off.
//! - **Truancy** ([`truancy`]): a student online for the whole of one of their own timetabled classes
//!   who never joins it has missed it. The first miss of a real week is a warning by owl, the second
//!   costs [`TRUANCY_HP`] house points, the third and later also a detention. Nobody is barred from
//!   going anywhere. `OPENHL_TRUANCY=0`: off. A slot open while the student is in any lesson is attended; rc122: one
//!   whose bell rings within [`TRUANCY_LEAD_MIN`] of their last lesson doesn't count; rc124: at most
//!   [`TRUANCY_PER_GAME_DAY`] misses of one game day count.

use std::collections::{HashMap, HashSet};

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{
    combat::CombatState,
    net::{PlayerName, PlayerWorld},
    school::*,
};

use super::{SchoolData, Student, data::house_name, event, house::HouseLedger};
use crate::store::school::SchoolOp;
use crate::{ServerPlayer, ServerSettings, persist::Persisted, store::Store};

pub mod tuning {
    shared::tunables! {
        prefix = "school";
        /// The castle's safe regions (HL world regions): `name`, `prefix*`, `-excluded`. Grounds, bridges,
        /// the boathouse, Hogsmeade, the Forest and dungeons are not in it.
        #[prop()]
        pub static CASTLE_SAFE_REGIONS: String = "hwi_*,-hwi_grotto_int,-hwi_groundskeepersquarters_int,hw_entrancehall,hw_greathall,hw_grandstaircase_master,hw_grandstaircasetower,hw_library_master,hw_northhall,hw_westhall,hw_hospitalwing,hw_quadcourtyard,hw_quadeasthall,hw_quadnorthhall,hw_quadsouthhall,hw_clocktowercourtyard,hw_transfigurationcourtyard,hw_viaductcourtyard,hw_viaductentrance,hw_centraltower,hw_clocktower,hw_belltowers,hw_astronomytower,hw_dadatower_master,hw_facultytower_master,hw_gryffindortower_master,hw_ravenclawtower,hw_northtower".to_owned();
        /// A safe region's box counts only when it is at most this wide (m): a few of HL's region boxes span the
        /// whole map (`hwi_northtower_int` 8 km, `hwi_sanctum_int`, `hw_belltowers` 5.8 km); the castle's own
        /// interiors are under 250 m.
        #[prop(unit = "m", min = 0.0)]
        pub static CASTLE_BOX_MAX_M: f32 = 400.0;
        /// How long a first offender is stunned and disarmed (s).
        #[prop(unit = "s", min = 0.0)]
        pub static CASTLE_STUN_S: f32 = 3.0;
        /// House points a second offence costs (a third and later: twice this).
        #[prop(min = 0.0)]
        pub static CASTLE_HP: i32 = 10;
        /// Hits within this of an attacker's last offence are the same offence (s).
        #[prop(unit = "s", min = 0.0)]
        pub static CASTLE_OFFENCE_GAP_S: f32 = 10.0;
        /// Who reads that a professor stopped it (m).
        #[prop(unit = "m", min = 0.0)]
        pub static CASTLE_WITNESS_M: f32 = 25.0;
        /// House points a second missed class in a real week costs (a third and later: also a detention).
        #[prop(min = 0.0)]
        pub static TRUANCY_HP: i32 = 5;
        /// A student must be online by this many game minutes into a class for missing it to count.
        #[prop(min = 0.0)]
        pub static TRUANCY_GRACE_MIN: u16 = 10;
        /// rc80: a class counts only for a student online at least this many game minutes before its bell (time to
        /// walk there; the early-bird window). A new character spawning just before a bell isn't truant. rc122: and out of
        /// any lesson as long (a class whose bell rings as a lesson ends isn't a miss).
        #[prop(min = 0.0)]
        pub static TRUANCY_LEAD_MIN: u16 = 20;
        /// rc124: at most this many missed classes of one game day count as truancy (the first misses of the day; later
        /// ones cost nothing). A game day is 48 real minutes at the default clock, so an hour spent out of class counted
        /// every class of the day (rc123: 5 truancies, -20 points, 3 detentions in an hour). 0: every miss counts (rc123).
        #[prop(min = 0.0)]
        pub static TRUANCY_PER_GAME_DAY: u32 = 1;
        /// rc132: at most this many missed classes of one real week count as truancy (later ones cost nothing); 0: no cap.
        /// A student out of class for 2 h a day has about 15 counted a week (-70 points, 12 detentions).
        #[prop(min = 0.0)]
        pub static TRUANCY_WEEK_MAX: u32 = 0;
    }
}

/// rc124: the truancy count, per character and real week (the warning / points / detention ladder) and per game day
/// ([`TRUANCY_PER_GAME_DAY`]).
#[derive(Default)]
pub struct Misses {
    week: HashMap<(i64, i64), u32>,
    day: HashMap<(i64, u32), u32>,
}

impl Misses {
    /// A miss by `ch` in real week `week` on game day `day`: the week's miss number if it counts, `None` past the day's cap
    /// (`cap` 0: no cap).
    pub fn record(&mut self, ch: i64, week: i64, day: u32, cap: u32) -> Option<u32> {
        let today = self.day.entry((ch, day)).or_insert(0);
        if cap > 0 && *today >= cap {
            return None;
        }
        *today += 1;
        let n = self.week.entry((ch, week)).or_insert(0);
        *n += 1;
        Some(*n)
    }

    /// rc132: the misses of `ch` counted in real week `week`.
    pub fn week_count(&self, ch: i64, week: i64) -> u32 {
        self.week.get(&(ch, week)).copied().unwrap_or(0)
    }

    /// Drops weeks before `week` and game days before `day - 1`.
    pub fn prune(&mut self, week: i64, day: u32) {
        self.week.retain(|(_, w), _| *w >= week);
        self.day.retain(|(_, d), _| *d + 1 >= day);
    }
}

/// rc80: truancy starts after the student's first lesson, waits for them to have had time to get there
/// (`TRUANCY_LEAD_MIN`) and decides only once the lesson's late-join window has closed (a late joiner attended). `OPENHL_TRUANCY_FAIR=0`: rc77's rule (online
/// by the grace, decided at the class's end).
pub fn truancy_fair() -> bool {
    shared::social::env_on("OPENHL_TRUANCY_FAIR")
}

/// The game minutes after a class's end that still count as attending it (late joiners), under the rc80 rule.
fn late_min() -> u32 {
    if truancy_fair() { super::lessons::LATE_JOIN_MIN } else { 0 }
}
pub use tuning::*;

/// rc122: `OPENHL_TRUANCY_AFTER_LESSON=0`: a slot whose bell rings just after the student's lesson ended counts (rc80-121:
/// a 10:00 lesson ends about 13:45, and History of Magic at 14:00 was a miss).
pub fn truancy_after_lesson() -> bool {
    shared::social::env_on("OPENHL_TRUANCY_AFTER_LESSON")
}

/// rc122: has a student last in a lesson at `last_lesson_abs` (game days × 1440 + minutes) had `TRUANCY_LEAD_MIN` to walk to a
/// slot starting at `start_abs`? A slot open while they are in a lesson is attended anyway.
pub fn free_for_bell(last_lesson_abs: Option<u32>, start_abs: u32) -> bool {
    last_lesson_abs.is_none_or(|t| t + TRUANCY_LEAD_MIN.get() as u32 <= start_abs)
}

/// rc133: the first bell (game days × 1440 + minutes) whose class a student online since `since_abs`, last in a lesson at
/// `last_lesson_abs`, would be truant from: [`slot_counts`] and [`free_for_bell`] as one bound. 0 under rc77's rule (any bell may
/// count), `u32::MAX` before their first lesson (none does).
pub fn truancy_from(fair: bool, schooled: bool, since_abs: u32, last_lesson_abs: Option<u32>) -> u32 {
    if !fair {
        return 0;
    }
    if !schooled {
        return u32::MAX;
    }
    let lead = TRUANCY_LEAD_MIN.get() as u32;
    let after = if truancy_after_lesson() { last_lesson_abs.map_or(0, |t| t + lead) } else { 0 };
    (since_abs + lead).max(after)
}

pub fn castle_safe() -> bool {
    shared::social::env_on("OPENHL_CASTLE_SAFE")
}

pub fn truancy_on() -> bool {
    shared::social::env_on("OPENHL_TRUANCY")
}

/// Is region `key` in the safe list (`name`, `prefix*`, `-excluded`)?
pub fn safe_region(key: &str, list: &str) -> bool {
    let mut hit = false;
    for e in list.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let (neg, pat) = match e.strip_prefix('-') {
            Some(p) => (true, p),
            None => (false, e),
        };
        let m = match pat.strip_suffix('*') {
            Some(p) => key.starts_with(p),
            None => key == pat,
        };
        if m && neg {
            return false;
        }
        hit |= m;
    }
    hit
}

/// How far up a roof over a body is looked for (m): the Great Hall's ceiling is the castle's highest.
const ROOF_M: f32 = 60.0;

/// `OPENHL_CASTLE_ROOF=0`: rc76's rule (the cell, or any safe region's box, holds the feet).
pub fn roof_rule() -> bool {
    shared::social::env_on("OPENHL_CASTLE_ROOF")
}

/// rc77: the place a body is most specifically in: the smallest castle wing or interior box holding its feet
/// (HL's coarse streaming clusters `hw_cluster_*`, seasonal copies and boxes wider than [`CASTLE_BOX_MAX_M`]
/// skipped).
pub fn specific_region(w: &shared::worldcol::WorldIndex, feet: Vec3) -> Option<&str> {
    let max = CASTLE_BOX_MAX_M.get();
    let vol = |b: (Vec3, Vec3)| (b.1 - b.0).max(Vec3::splat(0.01)).element_product();
    w.regions
        .iter()
        .filter(|r| matches!(r.kind.as_str(), "castle_wing" | "interior") && !r.key.starts_with("hw_cluster_") && !r.key.contains('@'))
        .filter_map(|r| r.bounds.filter(|b| (b.1 - b.0).with_y(0.0).max_element() <= max && shared::worldcol::aabb_dist(feet, *b) <= 0.0).map(|b| (r.key.as_str(), vol(b))))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|x| x.0)
}

/// rc77: inside the castle = the most specific place is a safe region, and either a courtyard or under a roof.
/// HL's region boxes are loose (a hall's or a tower's box takes in the bridges, the greenhouses and the
/// grounds by its walls), so rc76's "any safe box holds the feet" made the suspension, stone and viaduct
/// bridges and the grounds by the west wall safe; a roof is what the halls have and the grounds don't.
pub fn castle_rule(specific: Option<&str>, list: &str, roofed: bool) -> bool {
    specific.is_some_and(|k| safe_region(k, list) && (k.contains("courtyard") || roofed))
}

/// Is a body at `feet` (in this cell and world) inside the castle's safe zone? `roofed`: is there something
/// over this spot ([`ROOF_M`] up)?
pub fn in_castle(server: &ServerSettings, cell: Option<usize>, world: Option<&PlayerWorld>, feet: Vec3, roofed: impl Fn(Vec3) -> bool) -> bool {
    if matches!(world, Some(PlayerWorld::Dungeon(_))) {
        return false;
    }
    let Some(w) = server.world.as_ref() else { return false };
    let list = CASTLE_SAFE_REGIONS.get();
    if roof_rule() {
        let specific = specific_region(w, feet);
        return specific.is_some_and(|k| safe_region(k, &list)) && castle_rule(specific, &list, roofed(feet));
    }
    // rc76: the streaming cell, else any safe region's box.
    if cell.and_then(|c| w.regions.get(c)).is_some_and(|r| safe_region(&r.key, &list)) {
        return true;
    }
    let max = CASTLE_BOX_MAX_M.get();
    w.regions.iter().any(|r| r.bounds.is_some_and(|b| (b.1 - b.0).with_y(0.0).max_element() <= max && shared::worldcol::aabb_dist(feet, b) <= 0.0) && safe_region(&r.key, &list))
}

/// Player hits stopped in the castle this frame: (attacker, victim).
#[derive(Resource, Default)]
pub struct CastleOffences(pub Vec<(Entity, Entity)>);

/// Cancels a player's hit on another player when either is inside the castle (formal duels excepted).
pub fn castle_gate(
    mut pending: ResMut<crate::combat::PendingHits>,
    mut offences: ResMut<CastleOffences>,
    server: Res<ServerSettings>,
    duels: Option<Res<crate::groups::duels::Duels>>,
    bodies: Query<(&ServerPlayer, Option<&PlayerWorld>)>,
    spatial: avian3d::prelude::SpatialQuery,
    characters: Query<Entity, With<shared::Character>>,
) {
    if pending.0.is_empty() {
        return;
    }
    let filter = avian3d::prelude::SpatialQueryFilter::from_excluded_entities(characters.iter().collect::<Vec<_>>());
    // Non-solid, as the curfew's sight rays: HL's interior shells are closed meshes.
    let roofed = |p: Vec3| spatial.cast_ray(p + Vec3::Y * 1.0, Dir3::Y, ROOF_M, false, &filter).is_some();
    let inside = |e: Entity, at: Option<Vec3>| at.is_some_and(|p| bodies.get(e).is_ok_and(|(sp, w)| in_castle(&server, sp.cell, w, p, roofed)));
    for hit in pending.0.iter_mut().filter(|h| h.victim_is_player && h.attacker_is_player && !h.cancelled) {
        let Some(a) = hit.attacker.filter(|a| *a != hit.victim) else { continue };
        if let (Some(d), Some(att)) = (duels.as_deref(), hit.attacker_id)
            && d.duel_of(hit.victim_id).is_some_and(|x| x.opponent(hit.victim_id) == Some(att))
        {
            continue;
        }
        if inside(hit.victim, Some(hit.victim_pos)) || inside(a, hit.attacker_pos) {
            hit.cancelled = true;
            offences.0.push((a, hit.victim));
        }
    }
}

/// The step an offence is: 1 warning, 2 points and a detention, 3+ more of both.
pub fn castle_step(day_offences: u32) -> u32 {
    day_offences.max(1)
}

/// An owl from the school (Owl Post's letter rows, like the Daily Prophet's).
pub fn owl(store: Option<&Store>, ids: Option<&mut crate::owlpost::MailIds>, character: i64, from: &str, text: String) {
    let (Some(store), Some(ids)) = (store, ids) else { return };
    if character <= 0 || !crate::owlpost::enabled() {
        return;
    }
    let row = crate::store::trade::MailRow { id: ids.mint(), sender_id: None, sender_name: from.to_owned(), recipient_id: character, kind: "school".to_owned(), text, sent_at: crate::store::now(), deliver_at: crate::store::now(), ..Default::default() };
    store.exec(move |r| {
        if let Err(e) = r.commit_mail(0, character, None, &crate::store::trade::MailOp::Issue(row.clone()), crate::store::now()) {
            error!("school: an owl to character {character} not stored: {e:#}");
        }
    });
}

/// The store ops of a step: rc122, a discipline row first (kind `castle` / `truancy`, the reason as its place), which
/// the store's detentions hang off (rc76-121 sent detentions alone: the commit failed, its house points with it).
#[allow(clippy::too_many_arguments)]
fn punish_ops(ledger: &mut HouseLedger, stu: &mut Student, hp: i32, detentions: u32, kind: &str, reason: &str, by: &str, idem: &str, unix: i64) -> Vec<SchoolOp> {
    let mut ops = vec![SchoolOp::Discipline { week: utc_week(unix), kind: kind.into(), by: by.into(), location: reason.into(), ladder_step: 0, hp_delta: -hp, fine: 0 }];
    if hp > 0 {
        ops.push(ledger.award(stu, -hp, reason, by, format!("{idem}:hp")));
    }
    for i in 0..detentions {
        ops.push(SchoolOp::Detention { kind: "trophies".into(), due_at: unix + DETENTION_DUE_S.get(), refund_hp: hp / 2 });
        if stu.ids.is_none() {
            let id = -(unix + i as i64 + 1);
            stu.detentions.push(crate::store::school::DetentionRow { id, discipline_id: id, kind: "trophies".into(), assigned_at: unix, due_at: unix + DETENTION_DUE_S.get(), refund_hp: hp / 2 });
        }
    }
    ops
}

/// Detentions and house points for a step (shared with truancy): returns the line for the student.
#[allow(clippy::too_many_arguments)]
fn punish(commands: &mut Commands, store: Option<&Store>, ledger: &mut HouseLedger, e: Entity, stu: &mut Student, hp: i32, detentions: u32, kind: &str, reason: &str, by: &str, idem: &str) -> String {
    let ops = punish_ops(ledger, stu, hp, detentions, kind, reason, by, idem, crate::store::now());
    stu.dirty = true;
    super::commit(store, stu, None, ops);
    if detentions > 0 && stu.ids.is_some() {
        super::reload(commands, store, e, stu);
    }
    let mut parts = vec![];
    if hp > 0 {
        parts.push(format!("{:+} points from {}", -hp, house_name(stu.house)));
    }
    if detentions > 0 {
        parts.push(if detentions == 1 { "a detention in the Trophy Room".to_owned() } else { format!("{detentions} detentions in the Trophy Room") });
    }
    parts.join(", ")
}

/// The professor who steps in: the nearest embodied professor, else one of the school's by turn.
fn professor_near(data: &SchoolData, npcs: &Query<(&shared::net::Npc, &Position)>, at: Vec3, salt: u64) -> String {
    let profs: Vec<&super::data::WatcherDef> = data.watchers.iter().filter(|w| w.kind == super::data::WatcherKind::Professor).collect();
    npcs.iter()
        .filter_map(|(n, p)| profs.iter().find(|w| w.id == n.character).map(|w| (w.name.clone(), p.0.distance(at))))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|x| x.0)
        .or_else(|| (!profs.is_empty()).then(|| profs[(salt as usize) % profs.len()].name.clone()))
        .unwrap_or_else(|| "A professor".to_owned())
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn castle_intervene(
    mut commands: Commands,
    time: Res<Time<Real>>,
    timeline: Res<lightyear::prelude::LocalTimeline>,
    data: Res<SchoolData>,
    (store, mut ids): (Option<Res<Store>>, Option<ResMut<crate::owlpost::MailIds>>),
    mut ledger: ResMut<HouseLedger>,
    mut offences: ResMut<CastleOffences>,
    mut last: Local<HashMap<Entity, f32>>,
    mut count: Local<HashMap<(i64, i64), u32>>,
    mut players: Query<(Entity, &PlayerName, &ServerPlayer, &Position, &mut Student, Option<&mut CombatState>, Option<&Persisted>)>,
    npcs: Query<(&shared::net::Npc, &Position)>,
    mut tx: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
) {
    if offences.0.is_empty() {
        return;
    }
    let now = time.elapsed_secs();
    let tick = timeline.tick().0;
    let day = utc_day(crate::store::now());
    let mut seen: HashSet<Entity> = HashSet::new();
    let mut witness: Vec<(Vec3, String, Entity)> = vec![];
    for (a, v) in std::mem::take(&mut offences.0) {
        if !seen.insert(a) || last.get(&a).is_some_and(|t| now - t < CASTLE_OFFENCE_GAP_S.get()) {
            continue;
        }
        last.insert(a, now);
        let victim = players.get(v).map(|p| p.1.0.clone()).unwrap_or_default();
        let Ok((e, name, sp, pos, mut stu, cs, persisted)) = players.get_mut(a) else { continue };
        let key = (persisted.map_or(-(e.to_bits() as i64), |p| p.character_id), day);
        let n = count.entry(key).or_insert(0);
        *n += 1;
        let step = castle_step(*n);
        let prof = professor_near(&data, &npcs, pos.0, e.to_bits() ^ day as u64);
        let line = match step {
            1 => {
                if let Some(mut c) = cs {
                    let until = tick + (CASTLE_STUN_S.get() * shared::movement::TICK_HZ as f32) as u32;
                    c.stun_until = c.stun_until.max(until);
                    c.disarm_until = c.disarm_until.max(until);
                }
                owl(store.as_deref(), ids.as_deref_mut(), key.0, &prof, format!("Duelling in the corridors is forbidden. Consider this your one warning for today. — {prof}"));
                format!("{prof} disarms you: \"No duelling in the castle! That is your warning.\"")
            }
            2 => format!("{prof}: \"Again? Detention.\" {}", punish(&mut commands, store.as_deref(), &mut ledger, e, &mut stu, CASTLE_HP.get(), 1, "castle", "attacking a student in the castle", &prof, &format!("castle:{}:{day}:2", key.0))),
            _ => format!("{prof}: \"That is quite enough.\" {}", punish(&mut commands, store.as_deref(), &mut ledger, e, &mut stu, CASTLE_HP.get() * 2, 2, "castle", "attacking a student in the castle", &prof, &format!("castle:{}:{day}:{step}", key.0))),
        };
        info!("school: {prof} stops {} attacking {victim} in the castle (offence {step} today)", name.0);
        event(&mut tx, sp.link, SchoolEventKind::Caught, line, 0);
        witness.push((pos.0, format!("{prof} stopped {} attacking {victim}.", name.0), a));
    }
    for (at, text, who) in witness {
        for (e, _, sp, pos, ..) in &players {
            if e != who && pos.0.distance(at) <= CASTLE_WITNESS_M.get() {
                event(&mut tx, sp.link, SchoolEventKind::Info, text.clone(), 0);
            }
        }
    }
    count.retain(|(_, d), _| *d >= day);
}

/// One class slot a student was online for: (seen in time, joined), when it ends and its classes. rc77: a slot
/// is a start time of the student's Year; the timetable runs alternatives side by side (Year 1: Charms and
/// Potions at 12:00, Astronomy and Defence at 13:00) and a student attends one, so a skipped slot is one miss
/// (rc76 counted each class: a warning and -5 points for one skipped hour).
#[derive(Default, Clone)]
pub struct Mark {
    in_time: bool,
    joined: bool,
    end: u16,
    subjects: Vec<&'static str>,
    /// rc77: the last game time (hhmm) the student was seen connected in this slot.
    last: u16,
    /// rc77: dropped (parked body, a silent link): never a miss. rc76 punished a client that had died
    /// mid-class, its body still in the world until the 30 s silence unlink and the 60 s park.
    away: bool,
}

/// rc77: a link silent this long (s) counts as gone for truancy.
const AWAY_QUIET_S: f32 = 10.0;

/// rc80: does a class slot starting at `start_abs` (game days × 1440 + minutes) count for a student first seen at
/// `since_abs`, `now_min` minutes into today? The fair rule: after their first lesson, online `TRUANCY_LEAD_MIN`
/// before the bell. rc77: online by `TRUANCY_GRACE_MIN` into the class.
pub fn slot_counts(fair: bool, schooled: bool, since_abs: u32, start_abs: u32, now_min: u32) -> bool {
    if fair {
        schooled && since_abs + TRUANCY_LEAD_MIN.get() as u32 <= start_abs
    } else {
        now_min <= start_abs % 1440 + TRUANCY_GRACE_MIN.get() as u32
    }
}

/// Is a slot that has just ended a miss? Only when it ran out naturally (the clock at or past its end, the
/// same day; an admin `/time` jump back or forward drops it) with the student there from its start
/// (grace [`TRUANCY_GRACE_MIN`]) to its last minutes, connected throughout and never in it.
/// rc80: `late` game minutes after the end still let the student join (the lesson's late window); the miss is
/// decided when they have run out, with the student connected until then.
pub fn is_miss(m: &Mark, same_day: bool, hhmm: u16, late: u32) -> bool {
    let mins = |t: u16| (t / 100) as u32 * 60 + (t % 100) as u32;
    let close = mins(m.end) + late;
    let grace = TRUANCY_GRACE_MIN.get() as u32;
    same_day && !m.joined && !m.away && m.in_time && mins(hhmm) >= close && mins(m.last) + grace >= close && mins(hhmm) <= close + grace
}

impl Mark {
    /// "Charms" / "Charms or Potions".
    fn what(&self) -> String {
        self.subjects.join(" or ")
    }
}

/// The truancy step of the `n`th miss of a week: (house points, detentions, warning only).
pub fn truancy_step(n: u32) -> (i32, u32) {
    match n {
        0 | 1 => (0, 0),
        2 => (TRUANCY_HP.get(), 0),
        _ => (TRUANCY_HP.get(), 1),
    }
}

/// Present or excused for a class this tick: in a lesson, serving a detention right now (rc77: a detention
/// merely pending excused every class until it was served, so the third miss's detention cancelled the
/// fourth's), or holding the infirmary pass.
pub fn excused(in_lesson: bool, serving_detention: bool, pass_until: f32, now: f32) -> bool {
    in_lesson || serving_detention || pass_until > now
}

/// Is `hhmm` inside the class window (start inclusive, end exclusive)?
fn in_class(c: &super::data::ClassDef, day: u8, hhmm: u16) -> bool {
    c.days & (1 << day) != 0 && hhmm >= c.start && hhmm < c.end
}

/// The core class slots of `year` running now: (start, latest end, subjects), one per start time.
pub fn slots(classes: &[super::data::ClassDef], year: u8, day: u8, hhmm: u16) -> Vec<(u16, u16, Vec<&'static str>)> {
    let mut out: Vec<(u16, u16, Vec<&'static str>)> = vec![];
    for c in classes.iter().filter(|c| c.year == year && !c.elective && in_class(c, day, hhmm)) {
        match out.iter_mut().find(|s| s.0 == c.start) {
            Some(s) => {
                s.1 = s.1.max(c.end);
                if !s.2.contains(&c.subject.name()) {
                    s.2.push(c.subject.name());
                }
            }
            None => out.push((c.start, c.end, vec![c.subject.name()])),
        }
    }
    out
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn truancy(
    mut commands: Commands,
    time: Res<Time<Real>>,
    clock: Res<crate::clock::GameClock>,
    data: Res<SchoolData>,
    (store, mut ids): (Option<Res<Store>>, Option<ResMut<crate::owlpost::MailIds>>),
    mut ledger: ResMut<HouseLedger>,
    curfew: Option<Res<super::curfew::Curfew>>,
    mut next: Local<f32>,
    // rc77: keyed by the slot's start (rc76: by class activity, the first timetable row of that name).
    mut marks: Local<HashMap<(Entity, u16, u32), Mark>>,
    mut misses: Local<Misses>,
    // rc80: when each body was first seen this session (game days × 1440 + minutes); rc122: and when it was last in a lesson.
    mut online: Local<HashMap<Entity, (u32, Option<u32>)>>,
    mut players: Query<(Entity, &PlayerName, &ServerPlayer, &mut Student, Option<&Persisted>)>,
    away: (Query<(), With<crate::session::Parked>>, Option<Res<crate::session::QuietLinks>>),
    mut tx: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
) {
    if time.elapsed_secs() < *next {
        return;
    }
    *next = time.elapsed_secs() + 1.0;
    let hhmm = clock.hhmm();
    let mins = |t: u16| (t / 100) as u32 * 60 + (t % 100) as u32;
    let (fair, late) = (truancy_fair(), late_min());
    let now_abs = clock.days * 1440 + mins(hhmm);
    online.retain(|e, _| players.contains(*e));
    for (e, _, sp, mut st, _) in &mut players {
        if !st.loaded || !st.gated || st.graduated_at.is_some() {
            continue;
        }
        let seen = online.entry(e).or_insert((now_abs, None));
        if st.in_lesson.is_some() {
            seen.1 = Some(now_abs);
        }
        let (since, last_lesson) = *seen;
        let gone = away.0.contains(e) || away.1.as_deref().is_some_and(|q| q.quiet_for(sp.link, AWAY_QUIET_S));
        // rc80: a new student who has never been to a lesson hasn't learnt the bell yet (walk w1: a warning owl and
        // -5 house points in a character's first 13 minutes, idle at the spawn).
        let schooled = st.subjects.values().any(|r| r.total > 0);
        // rc133: for the guide, the first bell a miss would count at (out of lessons, so the value settles once a lesson ends).
        let from = truancy_from(fair, schooled, since, last_lesson);
        if st.in_lesson.is_none() && st.truancy_from != from {
            st.truancy_from = from;
        }
        for (start, end, subjects) in slots(&data.classes, st.year, clock.day, hhmm) {
            let start_abs = clock.days * 1440 + mins(start);
            let in_time = slot_counts(fair, schooled, since, start_abs, mins(hhmm)) && (!truancy_after_lesson() || free_for_bell(last_lesson, start_abs));
            marks.entry((e, start, clock.days)).or_insert_with(|| Mark { in_time, end, subjects, ..default() });
        }
        // Every slot of today still open: running, or in its late-join window.
        let present = excused(st.in_lesson.is_some(), curfew.as_deref().is_some_and(|c| c.serving(e)), st.pass_until, time.elapsed_secs());
        for ((_, start, _), m) in marks.iter_mut().filter(|((me, _, d), _)| *me == e && *d == clock.days) {
            if hhmm < *start || mins(hhmm) >= mins(m.end) + late {
                continue;
            }
            if gone {
                m.away = true;
                continue;
            }
            m.last = hhmm;
            if present {
                m.joined = true;
            }
        }
    }
    // Classes over (and their late windows): who was there throughout and never came.
    let week = utc_week(crate::store::now());
    let done: Vec<(Entity, u16, u32)> = marks
        .iter()
        .filter(|((e, start, d), m)| !players.contains(*e) || *d != clock.days || hhmm < *start || mins(hhmm) >= mins(m.end) + late)
        .map(|(k, _)| *k)
        .collect();
    for k in done {
        let Some(m) = marks.remove(&k) else { continue };
        if !is_miss(&m, k.2 == clock.days, hhmm, late) {
            continue;
        }
        let Ok((e, name, sp, mut st, p)) = players.get_mut(k.0) else { continue };
        let what = m.what();
        let ch = p.map_or(-(e.to_bits() as i64), |p| p.character_id);
        let week_max = TRUANCY_WEEK_MAX.get();
        if week_max > 0 && misses.week_count(ch, week) >= week_max {
            info!("school: {} missed {what} (not counted: this week's truancy already counted)", name.0);
            continue;
        }
        let Some(n) = misses.record(ch, week, k.2, TRUANCY_PER_GAME_DAY.get()) else {
            info!("school: {} missed {what} (not counted: today's truancy already counted)", name.0);
            continue;
        };
        let (hp, det) = truancy_step(n);
        let head = format!("Head of {}", house_name(st.house));
        let text = if hp == 0 && det == 0 {
            owl(store.as_deref(), ids.as_deref_mut(), ch, &head, format!("You were not in {what} today. Lessons are not optional. Consider this a warning."));
            format!("You missed {what}: a warning owl from your Head of House")
        } else {
            let cost = punish(&mut commands, store.as_deref(), &mut ledger, e, &mut st, hp, det, "truancy", &format!("missed {what}"), &head, &format!("truancy:{ch}:{week}:{n}"));
            format!("You missed {what} again: {cost}")
        };
        info!("school: {} missed {what} (truancy {} this week)", name.0, n);
        event(&mut tx, sp.link, SchoolEventKind::Detention, text, -hp);
    }
    misses.prune(week, clock.days);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn castle_regions() {
        let l = CASTLE_SAFE_REGIONS.get();
        for k in ["hwi_greathall_int", "hwi_gryffindorcommonroom_int", "hwi_potionsclassroom_int", "hw_quadcourtyard", "hw_entrancehall"] {
            assert!(safe_region(k, &l), "{k} is the castle");
        }
        for k in ["hw_grounds", "hw_boathouse", "hw_greenhouses", "hwi_grotto_int", "hwi_groundskeepersquarters_int", "hm_village", "hw_suspensionbridge", "fo_forest"] {
            assert!(!safe_region(k, &l), "{k} is not");
        }
        assert_eq!(castle_step(0), 1);
        assert_eq!(truancy_step(1), (0, 0), "a warning first");
        assert_eq!(truancy_step(2).1, 0);
        assert_eq!(truancy_step(3).1, 1);
        // rc77: a pending detention is no excuse; serving one, a lesson or the infirmary pass is.
        assert!(!excused(false, false, 0.0, 10.0), "holding an unserved detention");
        assert!(excused(false, true, 0.0, 10.0) && excused(true, false, 0.0, 10.0) && excused(false, false, 11.0, 10.0));
    }

    /// rc77: the most specific place decides, and halls need a roof (live run s2: rc76 stopped hits on the suspension and
    /// stone bridges, whose own boxes sit inside halls' and towers' boxes, and on the grounds by the west wall).
    #[test]
    fn castle_needs_the_specific_place_and_a_roof() {
        use shared::worldcol::{Region, WorldIndex};
        let reg = |key: &str, kind: &str, lo: [f32; 3], hi: [f32; 3]| Region { key: key.into(), kind: kind.into(), always_loaded: false, bounds: Some((Vec3::from(lo), Vec3::from(hi))), detail: None };
        let w = WorldIndex {
            dir: Default::default(),
            regions: vec![
                reg("hw_cluster_a", "castle_wing", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
                reg("hwi_greathall_int", "interior", [0.0, 0.0, 0.0], [60.0, 40.0, 90.0]),
                reg("hw_suspensionbridge", "castle_wing", [100.0, -10.0, 0.0], [140.0, 1.0, 35.0]),
                reg("hwi_dada_int", "interior", [80.0, -20.0, -20.0], [170.0, 20.0, 60.0]),
                reg("hw_quadcourtyard", "castle_wing", [200.0, 0.0, 0.0], [260.0, 30.0, 60.0]),
                reg("hw_viaductbridge@winter", "castle_wing", [0.0, 0.0, 0.0], [5.0, 5.0, 5.0]),
            ],
            player_start: None,
            origin_ue_cm: [0.0; 3],
        };
        let l = CASTLE_SAFE_REGIONS.get();
        let at = |p: [f32; 3], roof: bool| castle_rule(specific_region(&w, Vec3::from(p)), &l, roof);
        assert_eq!(specific_region(&w, Vec3::new(3.0, 3.0, 3.0)), Some("hwi_greathall_int"), "the coarse cluster and seasonal copies are skipped");
        assert!(at([3.0, 3.0, 3.0], true), "the Great Hall under its ceiling");
        assert!(!at([120.0, 0.0, 10.0], true), "the bridge's own box is the most specific, inside a classroom's");
        assert!(!at([90.0, 0.0, 50.0], false), "an interior's box out in the open");
        assert!(at([90.0, 0.0, 50.0], true), "under that interior's roof");
        assert!(at([230.0, 1.0, 30.0], false), "a courtyard is open to the sky");
        assert!(!at([500.0, 0.0, 0.0], true), "nowhere near the castle");
    }

    /// rc77 (live run s3): a miss needs the class to run out with the student connected to its end. rc76 punished
    /// a client killed mid-class (its body lingered until the silence unlink) and everyone online when an admin
    /// `/time` moved the clock back across a class start.
    #[test]
    fn a_miss_needs_the_whole_class() {
        let m = Mark { in_time: true, end: 1130, last: 1129, ..default() };
        assert!(is_miss(&m, true, 1130, 0), "there throughout, never came");
        assert!(!is_miss(&Mark { joined: true, ..m.clone() }, true, 1130, 0));
        assert!(!is_miss(&Mark { away: true, ..m.clone() }, true, 1130, 0), "the client died or the body parked");
        assert!(!is_miss(&Mark { last: 1105, ..m.clone() }, true, 1130, 0), "gone before the end");
        assert!(!is_miss(&m, true, 1058, 0), "the clock went back");
        assert!(!is_miss(&m, true, 1400, 0), "the clock jumped well past the end");
        assert!(!is_miss(&m, false, 1130, 0), "another day");
        assert!(!is_miss(&Mark { in_time: false, ..m.clone() }, true, 1130, 0), "joined the game late");
    }

    /// rc80 (new-player walk w1: a character made 4 game minutes before a bell had a warning owl 70 s later): the
    /// late-join window still counts as attending, and the miss is decided only when it has closed.
    #[test]
    fn late_joiners_are_not_truant() {
        let m = Mark { in_time: true, end: 1130, last: 1129, ..default() };
        assert!(!is_miss(&m, true, 1130, 30), "the late window is still open at the end");
        assert!(is_miss(&Mark { last: 1159, ..m.clone() }, true, 1200, 30), "there through the late window, never came");
        assert!(!is_miss(&Mark { last: 1159, joined: true, ..m.clone() }, true, 1200, 30), "joined late: attended");
        assert!(!is_miss(&Mark { last: 1135, ..m.clone() }, true, 1200, 30), "left during the late window");
    }

    /// rc80: a new student (no lesson yet) and one who logged in just before the bell don't count.
    #[test]
    fn a_slot_needs_the_bell_learnt_and_time_to_walk() {
        let lead = TRUANCY_LEAD_MIN.get() as u32;
        let start = 1440 + 12 * 60;
        assert!(slot_counts(true, true, start - lead, start, 12 * 60), "online from the lead");
        assert!(!slot_counts(true, true, start - 4, start, 12 * 60), "logged in 4 game minutes before the bell");
        assert!(!slot_counts(true, false, start - 600, start, 12 * 60), "never been to a lesson");
        assert!(slot_counts(false, false, start - 4, start, 12 * 60 + 5), "rc77: online by the grace");
    }

    /// rc122 (bot run t1: a 10:00 lesson ran to 13:44, and History of Magic at 14:00 was the next miss): a bell within the
    /// lead of the student's lesson ending doesn't count; one after it does, as does a skipped day.
    #[test]
    fn a_bell_right_after_a_lesson_is_not_a_miss() {
        let lead = TRUANCY_LEAD_MIN.get() as u32;
        let day = 1440;
        assert!(!free_for_bell(Some(day + 13 * 60 + 44), day + 14 * 60), "16 game minutes after the lesson");
        assert!(free_for_bell(Some(day + 13 * 60 + 44), day + 15 * 60), "Flying, 76 minutes after");
        assert!(free_for_bell(Some(day + 14 * 60 - lead), day + 14 * 60), "exactly the lead");
        assert!(free_for_bell(None, day + 10 * 60), "no lesson this session");
        assert!(free_for_bell(Some(13 * 60 + 44), day + 10 * 60), "yesterday's lesson");
    }

    /// rc133: `truancy_from` is exactly the bell from which `slot_counts` and `free_for_bell` both hold.
    #[test]
    fn truancy_from_is_the_first_counted_bell() {
        let day = 1440;
        for since in [day + 9 * 60, day + 9 * 60 + 50, day + 13 * 60] {
            for last in [None, Some(day + 9 * 60 + 30), Some(day + 13 * 60 + 44), Some(day + 15 * 60)] {
                let from = truancy_from(true, true, since, last);
                for start in (day + 9 * 60..day + 17 * 60).step_by(5) {
                    let counts = slot_counts(true, true, since, start, start % 1440) && free_for_bell(last, start);
                    assert_eq!(start >= from, counts, "since {since} last {last:?} bell {start}");
                }
            }
        }
        assert_eq!(truancy_from(true, false, day, None), u32::MAX, "no bell counts before the first lesson");
        assert_eq!(truancy_from(false, true, day, None), 0, "rc77's rule: any bell may count");
    }

    /// rc77: classes side by side are one slot (a skipped hour is one miss, not one per class).
    #[test]
    fn concurrent_classes_are_one_slot() {
        use super::super::data::ClassDef;
        let row = |subject, year, start, end, elective| ClassDef { activity: format!("{subject:?}{year}{start}"), elective, subject, year, start, end, days: 0b0111110, place: 0 };
        let classes = vec![row(Subject::Charms, 1, 1200, 1300, false), row(Subject::Potions, 1, 1200, 1300, false), row(Subject::Herbology, 1, 1100, 1200, false), row(Subject::Charms, 2, 1200, 1300, false), row(Subject::Potions, 3, 1200, 1300, true)];
        let s = slots(&classes, 1, 1, 1230);
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].0, s[0].1), (1200, 1300));
        assert_eq!(Mark { subjects: s[0].2.clone(), ..default() }.what(), format!("{} or {}", Subject::Charms.name(), Subject::Potions.name()));
        assert_eq!(slots(&classes, 1, 1, 1130).len(), 1, "Herbology alone");
        assert!(slots(&classes, 1, 0, 1230).is_empty(), "not on this day");
        assert!(slots(&classes, 3, 1, 1230).is_empty(), "electives are not counted");
    }

    /// rc122 (first-hour run rc121: "store: school failed: detention without a discipline row" from the 3rd miss, the
    /// commit and its house points lost): every step's detention and points are on record.
    #[test]
    fn punishments_persist() {
        use crate::store::Repo;
        use shared::appearance::House;
        let dir = crate::store::tests::scratch("rc122-truancy");
        std::fs::create_dir_all(&dir).unwrap();
        let mut r = crate::store::sqlite::SqliteRepo::open(&dir.join("store.db")).unwrap();
        let a = r.create_account("ada", "h", 1).unwrap().unwrap();
        let c = r.save_character(a.id, "Ada", &shared::appearance::Appearance::default(), 1).unwrap().unwrap();
        r.commit_school(a.id, c, None, &[SchoolOp::Ensure { house: "Gryffindor".into() }], 1).unwrap();
        let mut st = Student::new(House::Gryffindor, true, Some((a.id, c)));
        let mut ledger = HouseLedger::default();
        let now = crate::store::now();
        for n in 2..=4 {
            let (hp, det) = truancy_step(n);
            let ops = punish_ops(&mut ledger, &mut st, hp, det, "truancy", "missed Flying", "Head of Gryffindor", &format!("truancy:{c}:1:{n}"), now);
            r.commit_school(a.id, c, None, &ops, now).expect("a truancy step commits");
        }
        // The castle's third offence: two detentions on one discipline row.
        let ops = punish_ops(&mut ledger, &mut st, CASTLE_HP.get() * 2, 2, "castle", "attacking a student in the castle", "Professor Weasley", &format!("castle:{c}:1:3"), now);
        assert_eq!(r.commit_school(a.id, c, None, &ops, now).expect("a castle step commits").len(), 3, "a discipline row and two detentions");
        let mut back = Student::new(House::Gryffindor, true, Some((a.id, c)));
        back.apply_save(r.load_school(c, now).unwrap());
        assert_eq!(back.detentions.len(), 4, "misses 3 and 4, and the castle's two");
        assert_eq!(back.hp_term, -3 * TRUANCY_HP.get() - 2 * CASTLE_HP.get(), "every step's points");
    }

    /// rc124 (rc123 four-player run: a hunter out of class for an hour had 5 truancies, -20 points and 3 detentions): with
    /// the cap only the first miss of a game day counts; 0 is the old ladder, every miss counting.
    #[test]
    fn one_truancy_per_game_day() {
        // A game day of five missed classes, then the next game day's first two.
        let run = |cap: u32| {
            let mut m = Misses::default();
            let mut out = vec![];
            for (day, n) in [(10u32, 5), (11, 2)] {
                for _ in 0..n {
                    out.push(m.record(7, 3, day, cap));
                }
            }
            out
        };
        assert_eq!(run(1), vec![Some(1), None, None, None, None, Some(2), None], "one a game day");
        assert_eq!(run(0), (1..=7).map(Some).collect::<Vec<_>>(), "0: every miss, as rc123");
        assert_eq!(run(2), vec![Some(1), Some(2), None, None, None, Some(3), Some(4)]);
        // Cost of that real hour and a bit: a warning and -5, no detention (rc123: -20 and 3 detentions for 5 misses).
        let cost = |v: &[Option<u32>]| v.iter().flatten().fold((0, 0), |(hp, d), n| (hp + truancy_step(*n).0, d + truancy_step(*n).1));
        assert_eq!(cost(&run(1)), (TRUANCY_HP.get(), 0));
        assert_eq!(cost(&run(0)), (6 * TRUANCY_HP.get(), 5));
        // Another character and a new week count apart; old days are dropped.
        let mut m = Misses::default();
        assert_eq!(m.record(7, 3, 10, 1), Some(1));
        assert_eq!(m.record(8, 3, 10, 1), Some(1));
        assert_eq!(m.record(7, 4, 11, 1), Some(1), "a new real week starts the ladder again");
        m.prune(4, 12);
        assert!(m.day.keys().all(|(_, d)| *d >= 11) && m.week.keys().all(|(_, w)| *w >= 4));
    }

    /// rc132: `school.truancy_week_max` stops the ladder for the rest of the real week (the check `truancy` makes
    /// before recording); a new week counts again.
    #[test]
    fn a_week_cap_stops_the_ladder() {
        let mut m = Misses::default();
        let counted = |m: &mut Misses, week: i64, day: u32, cap: u32| (cap == 0 || m.week_count(7, week) < cap).then(|| m.record(7, week, day, 1)).flatten();
        let week: Vec<Option<u32>> = (0..10u32).map(|d| counted(&mut m, 3, d, 4)).collect();
        assert_eq!(week, vec![Some(1), Some(2), Some(3), Some(4), None, None, None, None, None, None]);
        assert_eq!(counted(&mut m, 4, 20, 4), Some(1), "the next week");
        let mut m = Misses::default();
        assert_eq!((0..10u32).filter_map(|d| counted(&mut m, 3, d, 0)).count(), 10, "0: no cap");
        assert_eq!(TRUANCY_WEEK_MAX.get(), 0, "off by default");
    }

    #[test]
    fn systems_initialise() {
        let mut w = World::new();
        let mut a = IntoSystem::into_system(castle_gate);
        a.initialize(&mut w);
        let mut b = IntoSystem::into_system(castle_intervene);
        b.initialize(&mut w);
        let mut c = IntoSystem::into_system(truancy);
        c.initialize(&mut w);
    }
}
