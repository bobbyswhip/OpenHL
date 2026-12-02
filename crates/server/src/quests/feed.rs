//! Game events → the quest engine (docs/design/rp-loop.md §3.2). The engine never trusts a
//! client: every [`Ev`] comes from something the server itself resolved. Most are read from
//! hooks other systems already publish, so their files don't change:
//!
//! | Event | Source |
//! |---|---|
//! | `Collect` | `persist::CollectibleClaimed` (pages, statues, tables, balloons, moths) |
//! | `Chest`, `KeyCaught`, `TokenDeposit` | `persist::ChestClaimed` (`dungeon:*`, `flying_key:*`, `house_token:*`) |
//! | `Defeat` | `enemies::LootDrops` + `CombatXpEvents` (cursors, never drained; everyone who hurt it within 2 min) |
//! | `DuelWin` | `combat::KnockedOut` between two players (one credit per pair per `quests.duel_repeat_s`) |
//! | `Spell` | `combat::PendingHits` after the gate (`HitGate` → `HitApply`): a player's spell on an enemy / player |
//! | `Capture`, `Consume` | `gathering::CaptureOutcome`, `inventory::PotionUsed` |
//! | `Place`, `Region` | positions vs HL's location volumes (`school::SchoolData`) and the world cells, 2 Hz |
//! | `FlooDiscover`, `FlooTravel`, `EnterDungeon` | `floo::Discovered`, `FlooFx::arriving`, `PlayerWorld` changes |
//! | `Attend`, `ExamPassed`, `Detention` | the `school::Student` record (lessons attended, Year, detentions served) |
//! | `Harvest`, `Brew`, `Buy`, `TrialSolved` | marked one-line hooks ("quests hook") in gathering, inventory, collectibles |

use std::collections::{HashMap, HashSet};

use avian3d::prelude::*;
use bevy::prelude::*;
use shared::{
    combat::PlayerId,
    net::{FlooFx, PlayerWorld},
};

use super::model::{Area, Ev, Target};
use crate::{ServerPlayer, ServerSettings, school::Student};

/// Hooks in other modules push here (`bus.push(player entity, event)`); `Res` access, so a
/// hook needs no exclusive borrow.
#[derive(Resource, Default)]
pub struct GameBus(std::sync::Mutex<(Vec<(Entity, Ev)>, HashSet<usize>)>);

impl GameBus {
    pub fn push(&self, player: Entity, ev: Ev) {
        if let Ok(mut q) = self.0.lock() {
            q.0.push((player, ev));
        }
    }
    /// rc115: one happening credited to several players (one defeat, several students). Each gets the event; the
    /// ones after the first are marked echoes. One lock, so the group stays contiguous when other systems push
    /// at the same time; a shared goal counts it once ([`counted_once`]).
    pub fn push_shared(&self, players: &[Entity], ev: Ev) {
        if let Ok(mut q) = self.0.lock() {
            for (k, &p) in players.iter().enumerate() {
                let i = q.0.len();
                q.0.push((p, ev.clone()));
                if k > 0 {
                    q.1.insert(i);
                }
            }
        }
    }
    pub fn drain(&self) -> Vec<(Entity, Ev)> {
        self.drain_marked().0
    }
    /// The events, and the indices of those that are echoes ([`Self::push_echo`]).
    pub fn drain_marked(&self) -> (Vec<(Entity, Ev)>, HashSet<usize>) {
        self.0.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
    }
}

/// rc116: which of `n` drained events move a shared goal. A group is an event and the echoes right after it
/// ([`GameBus::push_shared`]); it counts once, on its first event whose player is `ready` (processed this frame).
/// So a defeat still counts when the first credited student is mid-login or gone; a group with nobody ready
/// counts nowhere (nobody is credited either).
pub fn counted_once(n: usize, echoes: &HashSet<usize>, ready: impl Fn(usize) -> bool) -> Vec<bool> {
    let mut out = vec![false; n];
    let mut open = false;
    for (i, c) in out.iter_mut().enumerate() {
        if !echoes.contains(&i) {
            open = true;
        }
        if open && ready(i) {
            *c = true;
            open = false;
        }
    }
    out
}

/// A hook for other modules: push if quests are running (`None`: no quests plugin).
pub fn emit(bus: Option<&GameBus>, player: Entity, ev: Ev) {
    if let Some(b) = bus {
        b.push(player, ev);
    }
}

/// The world cell's area for a point.
pub fn area_at(settings: &ServerSettings, pos: Vec3, world: Option<&PlayerWorld>) -> (Option<String>, Area) {
    let in_dungeon = world.is_some_and(|w| !crate::dungeons::in_overland(w));
    let key = settings.world.as_ref().and_then(|w| w.cell_at(pos).map(|c| w.regions[c].key.clone()));
    let area = Area::of_region(key.as_deref(), in_dungeon);
    (key, area)
}

/// HL enemy id + our art kind → the challenge family.
pub fn family_of(kind: &str, enemy: &str) -> &'static str {
    let e = enemy.to_ascii_lowercase();
    match kind {
        k if k.starts_with("goblin") => "goblin",
        "spider" | "acromantula" | "spiderling" => "spider",
        "troll" => "troll",
        "wolf" => "wolf",
        "inferi" => "inferius",
        "dugbog" => "dugbog",
        "darkwizard" | "rookwood" if e.contains("extortionist") => "ashwinder",
        "darkwizard" | "rookwood" if e.contains("poacher") => "poacher",
        "darkwizard" | "rookwood" => "darkwizard",
        k if k.starts_with("tombprotector") => "guardian",
        _ if e.starts_with("dw_") => "darkwizard",
        _ => "beast",
    }
}

/// HL's named foes and bosses (`Named_*`, `*Boss*`, Rookwood, Ranrok, the tomb guardian boss).
pub fn is_named(kind: &str, enemy: &str) -> bool {
    let e = enemy.to_ascii_lowercase();
    e.starts_with("named_") || e.contains("boss") || matches!(kind, "rookwood" | "goblin_ranrok" | "tombprotector_boss")
}

/// Chest-claim id → the event it is (`None`: not a player action, e.g. our own quest rewards).
pub fn chest_event(id: &str) -> Vec<Ev> {
    if id.starts_with(shared::flykeys::CLAIM_PREFIX) {
        vec![Ev::KeyCaught]
    } else if id.starts_with("house_token:") {
        vec![Ev::TokenDeposit(1)]
    } else if id.starts_with("dungeon:") {
        vec![Ev::Chest { dungeon: true }]
    } else if id.starts_with("quest:") || id.starts_with("house_chest:") || id.starts_with(crate::school::house::NURSE_PREFIX) {
        vec![]
    } else {
        vec![Ev::Chest { dungeon: false }]
    }
}

#[derive(Resource, Default)]
pub struct FeedState {
    loot_cursor: usize,
    dmg_cursor: usize,
    /// Creature instance → (attacker pid → last hit, real s).
    hurt: HashMap<u64, HashMap<u64, f32>>,
    /// (winner, loser) → last credited duel (real s).
    duels: HashMap<(Entity, Entity), f32>,
    next_presence: f32,
}

/// `enemies.rs` trims its hook vectors past these (`drain(..half)`), like `school::xp`.
const LOOT_HALF: usize = 128;
const DMG_HALF: usize = 256;

fn cursor(cur: &mut usize, len: usize, half: usize) -> usize {
    if len < *cur {
        *cur = cur.saturating_sub(half).min(len);
    }
    *cur
}

/// rc76 (A1): quest duel wins come only from formal duels (`OPENHL_FORMAL_DUELS_ONLY=0`: any knock-out).
pub fn formal_duels_only() -> bool {
    shared::social::env_on("OPENHL_FORMAL_DUELS_ONLY")
}

/// Messages and hook vectors → events.
#[allow(clippy::too_many_arguments)]
pub fn feed_hooks(
    time: Res<Time<Real>>,
    bus: Res<GameBus>,
    settings: Res<ServerSettings>,
    mut st: ResMut<FeedState>,
    (mut found, mut chests, mut kos): (MessageReader<crate::persist::CollectibleClaimed>, MessageReader<crate::persist::ChestClaimed>, MessageReader<crate::combat::KnockedOut>),
    (mut captures, mut potions): (MessageReader<crate::gathering::CaptureOutcome>, MessageReader<crate::inventory::PotionUsed>),
    (loot, dmg): (Option<Res<crate::enemies::LootDrops>>, Option<Res<crate::enemies::CombatXpEvents>>),
    players: Query<(Entity, &PlayerId, &Position, Option<&PlayerWorld>), With<ServerPlayer>>,
) {
    let now = time.elapsed_secs();
    let area_of = |e: Entity| players.get(e).ok().map(|(_, _, p, w)| area_at(&settings, p.0, w).1).unwrap_or(Area::Overland);
    for c in found.read() {
        bus.push(c.player, Ev::Collect { kind: c.kind.clone(), area: area_of(c.player) });
    }
    for c in chests.read() {
        for ev in chest_event(&c.id) {
            bus.push(c.player, ev);
        }
    }
    for ko in kos.read() {
        // rc76 (launch audit A1): only a formal duel (`groups`) is a duel win; a plain knock-out of a
        // stranger pays nothing (`OPENHL_FORMAL_DUELS_ONLY=0`: any player knock-out counts, rc75).
        if formal_duels_only() {
            continue;
        }
        let (Some(killer), true) = (ko.killer, players.contains(ko.victim)) else { continue };
        if killer == ko.victim || !players.contains(killer) {
            continue;
        }
        let key = (killer, ko.victim);
        if st.duels.get(&key).is_some_and(|t| now - t < super::tuning::DUEL_REPEAT_S.get()) {
            continue;
        }
        st.duels.insert(key, now);
        bus.push(killer, Ev::DuelWin);
    }
    st.duels.retain(|_, t| now - *t < 3600.0);
    for c in captures.read() {
        if let crate::gathering::CaptureOutcome::Captured { player, species, .. } = c {
            bus.push(*player, Ev::Capture { species: species.clone() });
        }
    }
    for p in potions.read() {
        bus.push(p.player, Ev::Consume { item: p.item.clone() });
    }
    // Kills: everyone who hurt the creature in the last two minutes, plus the final hit.
    let st = &mut *st;
    if let Some(dmg) = dmg {
        let start = cursor(&mut st.dmg_cursor, dmg.0.len(), DMG_HALF);
        for d in &dmg.0[start..] {
            st.hurt.entry(d.instance).or_default().insert(d.attacker, now);
        }
        st.dmg_cursor = dmg.0.len();
    }
    if let Some(loot) = loot {
        let start = cursor(&mut st.loot_cursor, loot.0.len(), LOOT_HALF);
        for drop in &loot.0[start..] {
            let mut who: HashSet<u64> = st.hurt.remove(&drop.instance).unwrap_or_default().into_iter().filter(|(_, t)| now - t < 120.0).map(|(p, _)| p).collect();
            if drop.credit != 0 {
                who.insert(drop.credit);
            }
            // Social pass: study group mates near the kill share its credit.
            if !who.is_empty() {
                let bodies: Vec<(u64, Vec3, PlayerWorld)> = players.iter().map(|(_, pid, p, w)| (pid.0, p.0, w.cloned().unwrap_or_default())).collect();
                who.extend(crate::groups::credit_mates(&who, drop.feet, &drop.world, &bodies));
            }
            let area = if crate::dungeons::in_overland(&drop.world) { area_at(&settings, drop.feet, None).1 } else { Area::Dungeon };
            let ev = Ev::Defeat { family: family_of(&drop.kind, &drop.enemy).into(), enemy: drop.enemy.clone(), named: is_named(&drop.kind, &drop.enemy), area };
            // One defeat: every credited student gets the event; a shared goal counts it once.
            let credited: Vec<Entity> = players.iter().filter(|(_, pid, _, _)| who.contains(&pid.0)).map(|(e, ..)| e).collect();
            bus.push_shared(&credited, ev);
        }
        st.loot_cursor = loot.0.len();
    }
    st.hurt.retain(|_, m| m.values().any(|t| now - t < 300.0));
}

/// A player's spells that landed on an enemy or another player (after the gate: a cancelled hit
/// doesn't count). Runs between `combat::HitGate` and `HitApply` in every schedule hits use.
pub fn feed_hits(bus: Res<GameBus>, hits: Res<crate::combat::PendingHits>, players: Query<(Entity, &PlayerId), With<ServerPlayer>>) {
    for h in hits.0.iter().filter(|h| !h.cancelled && h.attacker_is_player) {
        let (Some(spell), Some(att)) = (h.spell, h.attacker_id) else { continue };
        let Some((e, _)) = players.iter().find(|(_, p)| p.0 == att) else { continue };
        let target = if h.victim_is_player { Target::Player } else { Target::Enemy };
        bus.push(e, Ev::Spell { spell: shared::school::spell_key(spell).into(), target });
    }
}

/// What a player looked like at the last presence pass.
#[derive(Component, Default)]
pub struct Seen {
    region: Option<String>,
    places: HashSet<usize>,
    floo: Option<HashSet<String>>,
    arriving: Option<u32>,
    world: Option<PlayerWorld>,
    /// (subject key, lessons total) per subject-year, Year, detentions served.
    lessons: Option<HashMap<(String, u8), i64>>,
    year: Option<u8>,
    served: Option<u32>,
}

/// Places the active catalog mentions (indices into `SchoolData::places`), to keep the volume
/// test cheap.
#[derive(Resource, Default)]
pub struct WatchedPlaces(pub Vec<usize>);

/// Positions and records → presence events, every half second.
#[allow(clippy::too_many_arguments)]
pub fn feed_presence(
    mut commands: Commands,
    time: Res<Time<Real>>,
    bus: Res<GameBus>,
    settings: Res<ServerSettings>,
    mut st: ResMut<FeedState>,
    school: Option<Res<crate::school::SchoolData>>,
    watched: Res<WatchedPlaces>,
    mut players: Query<(Entity, &Position, Option<&PlayerWorld>, Option<&crate::floo::Discovered>, Option<&FlooFx>, Option<&Student>, Option<&mut Seen>), With<ServerPlayer>>,
) {
    let now = time.elapsed_secs();
    if now < st.next_presence {
        return;
    }
    st.next_presence = now + 0.5;
    for (e, pos, world, disc, fx, student, seen) in &mut players {
        let Some(mut seen) = seen else {
            commands.entity(e).insert(Seen::default());
            continue;
        };
        let (key, area) = area_at(&settings, pos.0, world);
        if key != seen.region {
            if let Some(k) = &key
                && seen.region.is_some()
            {
                bus.push(e, Ev::Region { key: k.clone(), area });
            } else if let Some(k) = &key {
                // First pass after login: still counts for "be in Hogsmeade" style goals.
                bus.push(e, Ev::Region { key: k.clone(), area });
            }
            seen.region = key;
        }
        // HL location volumes (overland frame only).
        if let Some(school) = school.as_deref()
            && world.is_none_or(crate::dungeons::in_overland)
        {
            let inside: HashSet<usize> = watched.0.iter().copied().filter(|&i| school.places.get(i).is_some_and(|p| p.contains(pos.0, 0.5))).collect();
            for &i in inside.difference(&seen.places) {
                bus.push(e, Ev::Place(school.places[i].id.clone()));
            }
            seen.places = inside;
        }
        if let Some(d) = disc {
            match &seen.floo {
                Some(old) => {
                    for n in d.0.difference(old) {
                        bus.push(e, Ev::FlooDiscover { name: n.clone() });
                    }
                }
                None => {}
            }
            if seen.floo.as_ref().is_none_or(|o| o.len() != d.0.len()) {
                seen.floo = Some(d.0.clone());
            }
        }
        if let Some(fx) = fx {
            if seen.arriving.is_some_and(|a| fx.arriving > a) {
                bus.push(e, Ev::FlooTravel { to: String::new() });
            }
            seen.arriving = Some(fx.arriving);
        }
        let w = world.cloned().unwrap_or_default();
        if seen.world.as_ref().is_some_and(|old| *old != w)
            && let PlayerWorld::Dungeon(key) = &w
        {
            bus.push(e, Ev::EnterDungeon { key: key.clone() });
        }
        seen.world = Some(w);
        if let Some(s) = student.filter(|s| s.loaded) {
            let now_lessons: HashMap<(String, u8), i64> = s.subjects.iter().map(|((sub, y), r)| ((sub.key().to_owned(), *y), r.total)).collect();
            if let Some(old) = &seen.lessons {
                for (k, n) in &now_lessons {
                    if *n > old.get(k).copied().unwrap_or(0) {
                        bus.push(e, Ev::Attend { subject: k.0.clone() });
                    }
                }
            }
            seen.lessons = Some(now_lessons);
            if seen.year.is_some_and(|y| s.year > y) {
                bus.push(e, Ev::ExamPassed { year: s.year });
            }
            seen.year = Some(s.year);
            if seen.served.is_some_and(|n| s.detentions_served > n) {
                bus.push(e, Ev::Detention);
            }
            seen.served = Some(s.detentions_served);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_follow_hl_ids() {
        assert_eq!(family_of("goblin_melee", "GoblinMeleeKL"), "goblin");
        assert_eq!(family_of("darkwizard", "DW_Extortionist_Grunt"), "ashwinder");
        assert_eq!(family_of("darkwizard", "DW_Poacher_Mage"), "poacher");
        assert_eq!(family_of("darkwizard", "DW_Thief_Soldier"), "darkwizard");
        assert_eq!(family_of("wolf", "DW_Wolf"), "wolf");
        assert_eq!(family_of("acromantula", "SpiderAccromantula"), "spider");
        assert_eq!(family_of("inferi", "Inferius"), "inferius");
        assert!(is_named("troll", "Named_Troll_River_1") && is_named("rookwood", "DW_VictorRookwood") && !is_named("troll", "Troll_Forest"));
    }

    #[test]
    fn chest_claims_map_to_events() {
        assert_eq!(chest_event("flying_key:SUB_Library_TECH:Cab"), vec![Ev::KeyCaught]);
        assert_eq!(chest_event(&shared::flykeys::deposit_claim(3)), vec![Ev::TokenDeposit(1)]);
        assert_eq!(chest_event("dungeon:Cav_Dungeon_03:Chest_1#2"), vec![Ev::Chest { dungeon: true }]);
        assert_eq!(chest_event("BP_Chest_Small_12"), vec![Ev::Chest { dungeon: false }]);
        assert!(chest_event("quest:daily_page@d1").is_empty() && chest_event("house_chest:reward").is_empty());
        assert!(chest_event(&crate::school::house::nurse_claim(1_800_000_000)).is_empty(), "the nurse's Wiggenweld opens no chest");
    }

    /// rc76 (A1): by default a plain knock-out is no duel win (only `groups`' formal duels emit one).
    #[test]
    fn knock_outs_are_not_duel_wins() {
        if std::env::var_os("OPENHL_FORMAL_DUELS_ONLY").is_none() {
            assert!(formal_duels_only());
        }
    }

    #[test]
    fn hook_cursor_follows_trims() {
        let mut c = 200;
        assert_eq!(cursor(&mut c, 129, LOOT_HALF), 72);
        let mut c = 10;
        assert_eq!(cursor(&mut c, 12, LOOT_HALF), 10);
    }

    /// rc116: a shared defeat is one group on the bus and counts once, on its first student who is processed.
    #[test]
    fn a_shared_defeat_counts_on_the_first_ready_student() {
        let ev = Ev::Defeat { family: "ashwinder".into(), enemy: "DW_Extortionist_Grunt".into(), named: false, area: Area::Overland };
        let [a, b, c, x, d] = [1, 2, 3, 4, 5].map(Entity::from_bits);
        let bus = GameBus::default();
        bus.push_shared(&[a, b, c], ev.clone());
        bus.push(x, Ev::DuelWin);
        bus.push_shared(&[d], ev.clone());
        bus.push_shared(&[], ev);
        let (events, echoes) = bus.drain_marked();
        assert_eq!(events.iter().map(|e| e.0).collect::<Vec<_>>(), [a, b, c, x, d]);
        assert_eq!(echoes, HashSet::from([1, 2]));
        let ready = |skip: &[Entity]| counted_once(events.len(), &echoes, |i| !skip.contains(&events[i].0));
        assert_eq!(ready(&[]), [true, false, false, true, true]);
        assert_eq!(ready(&[a]), [false, true, false, true, true], "the lead mid-login: the next mate counts it");
        assert_eq!(ready(&[a, b]), [false, false, true, true, true]);
        assert_eq!(ready(&[a, b, c]), [false, false, false, true, true], "nobody ready: not counted, the next group is its own");
        assert!(bus.drain_marked().1.is_empty(), "the marks drain with the events");
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((feed_hooks, feed_hits, feed_presence));
        // Missing resources are fine at initialise time; the queries must not conflict.
        s.initialize(&mut world).unwrap();
    }
}
