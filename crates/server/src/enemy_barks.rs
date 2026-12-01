//! Enemy combat barks (docs/design/enemies.md "Combat voice"): HL's own `VO_Enemy_*` / `VO_Spell_*`
//! dialogue events, spoken by the enemy at the moment HL fires them: spotting a player
//! (`VO_Enemy_Alert_SenseSomething`, `VO_Enemy_Aggro`), signature moves, taunts between attacks, reactions to being levitated / disarmed / thawed, to the player
//! blocking or dodging, landing a blow, an ally going down, losing the target.
//!
//! - **Separate from the parked ambient chatter** (`voices.rs`, `OPENHL_NPC_CHATTER`): its own switch,
//!   [`shared::enemy::combat_barks_enabled`] (`OPENHL_COMBAT_BARKS=0` off) and `enemy.barks`.
//! - **Lines**: [`hlassets::vo_events`] maps each event to every enemy voice's lip-sync lines
//!   (built in a background thread at start; until it is ready nobody barks). The enemy gets the
//!   ordinary replicated [`NpcSpeech`]; clients resolve and play it like any NPC line (positional,
//!   occlusion-filtered, lip-synced, subtitled) — no new wire type.
//! - **Voices**: dark wizards speak with one of HL's four `darkwizardmale*` voices, goblins with
//!   `goblingeneric*` (stable per body), Rookwood with his own, Ranrok with `ranrak`. Beasts, trolls,
//!   inferi and guardians have no dialogue voice in HL (their vocals are creature SFX).
//! - **Cooldowns**: HL fires these natively (no data table holds their cooldowns), so ours are
//!   properties: one voice at a time per enemy group, a gap per body, a per-group cooldown per
//!   event, and nobody barks without a player in earshot.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use avian3d::prelude::Position;
use bevy::prelude::*;
use lightyear::prelude::LocalTimeline;
use shared::{
    combat::{PlayerId, Spell},
    enemy::Creature,
    net::{NpcSpeech, PlayerWorld},
};

use crate::{ServerPlayer, enemies::EnemyBrain};

/// `enemy.*` bark properties (docs/properties/enemy.md).
pub mod tuning {
    shared::tunables! {
        prefix = "enemy";
        /// Enemy combat barks (HL's `VO_Enemy_*` / `VO_Spell_*` lines). `OPENHL_COMBAT_BARKS=0` also
        /// turns them off. Independent of the parked ambient NPC chatter.
        #[prop()]
        pub static BARKS: bool = true;
        /// A body speaks again only this long after its last line ended.
        #[prop(unit = "s", min = 0.0)]
        pub static BARK_GAP_S: f32 = 4.0;
        /// Incantations (`VO_Spell_*`) may follow sooner (HL shouts most spells it casts).
        #[prop(unit = "s", min = 0.0)]
        pub static BARK_CAST_GAP_S: f32 = 1.5;
        /// Only one member of an enemy group speaks at a time; the next may start this long after a
        /// line ended.
        #[prop(unit = "s", min = 0.0)]
        pub static BARK_GROUP_GAP_S: f32 = 0.6;
        /// Nobody barks unless a player is this close.
        #[prop(unit = "m", min = 0.0)]
        pub static BARK_RANGE_M: f32 = 45.0;
        /// Taunts between attacks: a group taunts at most this often.
        #[prop(unit = "s", min = 0.0)]
        pub static BARK_TAUNT_GAP_S: f32 = 12.0;
        /// HL's patrol chatter (`VO_enemy_patrol*`) while a camp is idle. Off by default: the owner
        /// parked idle NPC chatter; this is the only non-combat enemy line.
        #[prop()]
        pub static BARK_PATROL: bool = false;
        /// Ranrok speaks his own recorded fight lines (spotting, taunts, enraged, efforts). Off: he
        /// stays silent (HL's `VO_Enemy_*` events have no lines in his voice).
        #[prop()]
        pub static RANROK_BARKS: bool = true;
    }
}
pub use tuning::*;

/// A moment HL voices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Bark {
    /// Awareness half-way: "what was that?" (`VO_Enemy_Alert_SenseSomething`).
    Sense,
    /// Awareness lost again without a fight (`VO_Enemy_LoseAware`).
    LoseAware,
    /// Spotted / engaging (`VO_Enemy_Aggro`).
    Aggro,
    /// Found the target again after losing it (`VO_Enemy_ReacquireAggro`).
    Reacquire,
    /// Between attacks (`VO_Enemy_Taunt`).
    Taunt,
    /// The incantation of the spell it is casting (`VO_Spell_<Spell>`). HL records these for the
    /// player and companions only (no enemy voice has a line), so for enemies this stays silent
    /// unless a voice gains lines; their casts are voiced by the client's spell-effort emote.
    Cast(Spell),
    /// Raising Protego (`VO_Spell_Protego`).
    Protego,
    /// A signature move (`VO_extortionist_specialmove` / `VO_poacher_specialmove` / `VO_poacher_incendio`).
    Special,
    /// The player blocked its blow (`VO_Enemy_Blocked_Avatar`).
    Blocked,
    /// The player rolled out of it (`VO_Enemy_avatar_diverolled`).
    PlayerDodged,
    /// Its blow landed (`VO_Enemy_avatar_damaged`).
    PlayerHurt,
    /// Its attack missed (`VO_enemy_attack_fail`).
    AttackFail,
    /// Its target was levitated / petrified by someone (`VO_Enemy_Avatar_Levitated` / `_Petrificus`).
    PlayerLevitated,
    PlayerPetrified,
    /// It knocked a player out (`VO_enemy_kills_avatar`).
    KilledPlayer,
    /// It dodged a spell (`VO_enemy_dodge_success`).
    Dodged,
    /// Statuses on itself: levitated, disarmed, flipped, thawed out, cursed, imperiused (and free
    /// again), turned back from an object.
    Levitated,
    Disarmed,
    Flipped,
    Thawed,
    Tortured,
    Imperiused,
    ImperioFree,
    Untransformed,
    /// An ally fell (`VO_Enemy_Witness_Comrade_Death`).
    ComradeDown,
    /// Lost the target (`VO_Enemy_TargetLost`) / gave up and went home (`VO_Enemy_LoseInterest`).
    TargetLost,
    LoseInterest,
    /// A named boss breaking off (`VO_Boss_EscapeTaunt`).
    BossEscape,
    /// Idle patrol chatter (`VO_enemy_patrol*`, [`BARK_PATROL`]).
    Patrol,
    /// A player's Ancient Magic in flight nearby (`VO_Enemy_Witness_Avatar_AMSpell`).
    WitnessAncient,
    /// Held up by Levioso for a while (`VO_Enemy_levitated_sustained`).
    LevitatedSustained,
}

impl Bark {
    /// HL's dialogue event for this moment, spoken by enemy `def` (`EnemyDefinition.EnemyID`).
    pub fn event(self, def: &str) -> Option<&'static str> {
        let d = def.to_ascii_lowercase();
        Some(match self {
            Bark::Sense => "VO_Enemy_Alert_SenseSomething",
            Bark::LoseAware => "VO_Enemy_LoseAware",
            Bark::Aggro => "VO_Enemy_Aggro",
            Bark::Reacquire => "VO_Enemy_ReacquireAggro",
            Bark::Taunt => "VO_Enemy_Taunt",
            Bark::Cast(s) => spell_event(s)?,
            Bark::Protego => "VO_Spell_Protego",
            Bark::Special if d.contains("poacher") => "VO_poacher_specialmove",
            Bark::Special if d.contains("extortionist") => "VO_extortionist_specialmove",
            Bark::Special => return None,
            Bark::Blocked => "VO_Enemy_Blocked_Avatar",
            Bark::PlayerDodged => "VO_Enemy_avatar_diverolled",
            Bark::PlayerHurt => "VO_Enemy_avatar_damaged",
            Bark::AttackFail => "VO_enemy_attack_fail",
            Bark::PlayerLevitated => "VO_Enemy_Avatar_Levitated",
            Bark::PlayerPetrified => "VO_Enemy_Avatar_Petrificus",
            Bark::KilledPlayer => "VO_enemy_kills_avatar",
            Bark::Dodged => "VO_enemy_dodge_success",
            Bark::Levitated => "VO_enemy_levitated",
            Bark::Disarmed => "VO_Enemy_Hit_Expelliarmus",
            Bark::Flipped => "VO_Enemy_Hit_Flipendo",
            Bark::Thawed => "VO_enemy_thawed",
            Bark::Tortured => "VO_Enemy_Hit_crucio",
            Bark::Imperiused => "VO_Enemy_Hit_imperio",
            Bark::ImperioFree => "VO_Enemy_Imperio_Recover",
            Bark::Untransformed => "VO_Enemy_Transorm_Recover",
            Bark::ComradeDown => "VO_Enemy_Witness_Comrade_Death",
            Bark::TargetLost => "VO_Enemy_TargetLost",
            Bark::LoseInterest => "VO_Enemy_LoseInterest",
            Bark::BossEscape => "VO_Boss_EscapeTaunt",
            Bark::Patrol if d.contains("poacher") => "VO_Enemy_patrol_Poachers",
            Bark::Patrol if d.contains("extortionist") => "VO_Enemy_patrol_ash",
            Bark::Patrol => "VO_enemy_patrol",
            Bark::WitnessAncient => "VO_Enemy_Witness_Avatar_AMSpell",
            Bark::LevitatedSustained => "VO_Enemy_levitated_sustained",
        })
    }

    /// Per enemy group, the same bark waits this long (s) before anyone repeats it.
    fn group_cooldown(self) -> f32 {
        match self {
            Bark::Cast(_) | Bark::Protego => 0.0,
            Bark::Taunt => BARK_TAUNT_GAP_S.get(),
            Bark::Aggro | Bark::Reacquire => 10.0,
            Bark::Sense | Bark::LoseAware => 8.0,
            Bark::ComradeDown => 5.0,
            Bark::TargetLost | Bark::LoseInterest => 15.0,
            Bark::Patrol => 40.0,
            Bark::BossEscape => 60.0,
            Bark::WitnessAncient => 20.0,
            _ => 6.0,
        }
    }

    /// May interrupt the group's one-at-a-time rule (it reacts to something that just happened).
    fn urgent(self) -> bool {
        matches!(self, Bark::Aggro | Bark::ComradeDown | Bark::KilledPlayer | Bark::Levitated | Bark::Thawed | Bark::Disarmed | Bark::Flipped | Bark::Tortured | Bark::Imperiused)
    }
}

/// HL's incantation event for an enemy spell (`None`: HL voices no incantation, e.g. Basic Cast).
pub fn spell_event(s: Spell) -> Option<&'static str> {
    Some(match s {
        Spell::Stupefy => "VO_Spell_Stupefy",
        Spell::Confringo => "VO_Spell_Confringo",
        Spell::Levioso => "VO_Spell_Levioso",
        Spell::Petrificus => "VO_Spell_Petrificus",
        Spell::Depulso => "VO_Spell_Depulso",
        Spell::Diffindo => "VO_Spell_Diffindo",
        Spell::Incendio => "VO_Spell_Incendio",
        Spell::Expelliarmus => "VO_Spell_Expelliarmus",
        Spell::Glacius => "VO_Spell_Glacius",
        Spell::Descendo => "VO_Spell_Descendo",
        Spell::Flipendo => "VO_Spell_Flipendo",
        Spell::Accio => "VO_Spell_Accio",
        Spell::Bombarda => "VO_Spell_Bombarda",
        _ => return None,
    })
}

/// Every event a bark can use (what the catalog is built for).
fn all_events() -> Vec<&'static str> {
    let mut v = vec![
        "VO_Enemy_Alert_SenseSomething",
        "VO_Enemy_LoseAware",
        "VO_Enemy_Aggro",
        "VO_Enemy_ReacquireAggro",
        "VO_Enemy_Taunt",
        "VO_Spell_Protego",
        "VO_poacher_specialmove",
        "VO_extortionist_specialmove",
        "VO_poacher_incendio",
        "VO_Enemy_Blocked_Avatar",
        "VO_Enemy_avatar_diverolled",
        "VO_Enemy_avatar_damaged",
        "VO_enemy_attack_fail",
        "VO_Enemy_Avatar_Levitated",
        "VO_Enemy_Avatar_Petrificus",
        "VO_enemy_kills_avatar",
        "VO_enemy_dodge_success",
        "VO_enemy_levitated",
        "VO_Enemy_Hit_Expelliarmus",
        "VO_Enemy_Hit_Flipendo",
        "VO_enemy_thawed",
        "VO_Enemy_Hit_crucio",
        "VO_Enemy_Hit_imperio",
        "VO_Enemy_Imperio_Recover",
        "VO_Enemy_Transorm_Recover",
        "VO_Enemy_Witness_Comrade_Death",
        "VO_Enemy_TargetLost",
        "VO_Enemy_LoseInterest",
        "VO_Boss_EscapeTaunt",
        "VO_Enemy_patrol_Poachers",
        "VO_Enemy_patrol_ash",
        "VO_enemy_patrol",
        "VO_Enemy_Witness_Avatar_AMSpell",
        "VO_Enemy_levitated_sustained",
    ];
    v.extend(Spell::ALL.iter().filter_map(|s| spell_event(*s)));
    v
}

/// Ranrok's own combat lines. HL voices his fight (`RanrakDragon`) from mission dialogue, not from
/// the `VO_Enemy_*` events (his voice has 0 lines in any of them), so these are his Rackham's-vault
/// fight lines (`ranrak_10189..10206`, subtitles checked with `enemy_vo_probe lines ranrak`), by
/// moment: (bark, [(line, lip-sync length incl. HL's tail, s)]).
pub const RANROK_LINES: &[(Bark, &[(&str, f32)])] = &[
    // Challenges.
    (Bark::Aggro, &[("ranrak_10190", 3.37), ("ranrak_10192", 4.27), ("ranrak_10198", 3.50)]),
    (Bark::Reacquire, &[("ranrak_10198", 3.50), ("ranrak_10190", 3.37)]),
    // Taunts.
    (Bark::Taunt, &[("ranrak_10191", 5.57), ("ranrak_10194", 5.93), ("ranrak_10195", 5.33), ("ranrak_10196", 7.17), ("ranrak_10197", 8.20)]),
    // Enraged lines.
    (Bark::BossEscape, &[("ranrak_10193", 3.63), ("ranrak_10199", 5.23), ("ranrak_10200", 6.30), ("ranrak_10201", 6.43)]),
    // Efforts: "(angry grunt)" / "(grunt)" / "(growl)".
    (Bark::Blocked, &[("ranrak_10202", 2.37), ("ranrak_10206", 1.00)]),
    (Bark::Levitated, &[("ranrak_10203", 3.03), ("ranrak_10204", 2.90)]),
    (Bark::Flipped, &[("ranrak_10206", 1.00), ("ranrak_10202", 2.37)]),
    (Bark::Disarmed, &[("ranrak_10204", 2.90)]),
    (Bark::Thawed, &[("ranrak_10203", 3.03)]),
    // Victory line.
    (Bark::KilledPlayer, &[("ranrak_10205", 2.67)]),
];

/// Ranrok's lines for `b` ([`RANROK_LINES`]).
pub fn ranrok_lines(b: Bark) -> Option<&'static [(&'static str, f32)]> {
    RANROK_LINES.iter().find(|(k, _)| *k == b).map(|(_, v)| *v)
}

/// HL's dialogue voices the barks can use (lip-sync speaker folders).
const VOICES: [&str; 9] = ["darkwizardmalea", "darkwizardmaleb", "darkwizardmalec", "darkwizardmaled", "goblingenerica", "goblingenericb", "goblingenericc", "victorrookwood", "ranrak"];

/// The voice an enemy body speaks with (stable for its id), `None` for kinds HL gives no dialogue.
pub fn voice_for(kind: &str, id: u64) -> Option<&'static str> {
    let pick = |n: usize| (id.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 33) as usize % n;
    match kind {
        "rookwood" => Some("victorrookwood"),
        "goblin_ranrok" => Some("ranrak"),
        // The three generic dark-wizard meshes are men; HL's two female voices go unused.
        "darkwizard" => Some(VOICES[pick(4)]),
        k if k.starts_with("goblin") => Some(VOICES[4 + pick(3)]),
        _ => None,
    }
}

/// Barks raised this frame (by the brain), spoken by [`speak_barks`].
#[derive(Resource, Default)]
pub struct BarkQueue(pub Vec<(Entity, Bark)>);

impl BarkQueue {
    pub fn push(&mut self, e: Entity, b: Bark) {
        if self.0.len() < 256 {
            self.0.push((e, b));
        }
    }
}

/// event -> voice -> lines, once the background build is done.
#[derive(Resource, Clone, Default)]
pub struct BarkCatalog(Arc<Mutex<Option<hlassets::vo_events::EventLines>>>);

pub struct EnemyBarksPlugin(pub Option<Arc<hlassets::provider::Provider>>);

impl Plugin for EnemyBarksPlugin {
    fn build(&self, app: &mut App) {
        let catalog = BarkCatalog::default();
        app.init_resource::<BarkQueue>().insert_resource(catalog.clone()).add_systems(Update, speak_barks);
        if !shared::enemy::combat_barks_enabled() {
            info!("enemy barks: off (OPENHL_COMBAT_BARKS=0)");
            return;
        }
        let Some(p) = self.0.clone() else {
            info!("enemy barks: off (no direct game install on this server)");
            return;
        };
        let slot = catalog.0.clone();
        let spawned = std::thread::Builder::new().name("enemy-barks".into()).spawn(move || {
            let t = std::time::Instant::now();
            let sfx = match hlassets::locate::find_install().and_then(|i| hlassets::sfx::SfxCache::open(&i)) {
                Ok(s) => s,
                Err(e) => {
                    warn!("enemy barks: audio paks unreadable ({e:#}); enemies stay silent");
                    return;
                }
            };
            let events = all_events();
            match hlassets::vo_events::event_lines(&p, &sfx, "en-us", &VOICES, &events) {
                Ok(lines) => {
                    let mut cover: Vec<String> = VOICES
                        .iter()
                        .map(|v| {
                            let (ev, n) = lines.values().filter_map(|m| m.get(*v)).fold((0, 0), |(e, n), l| (e + 1, n + l.len()));
                            format!("{v} {ev} events/{n} lines")
                        })
                        .collect();
                    cover.sort();
                    let missing: Vec<&str> = events.iter().copied().filter(|e| !lines.contains_key(*e)).collect();
                    info!("enemy barks: catalog ready in {:.1} s: {}; no lines for {} events ({})", t.elapsed().as_secs_f32(), cover.join(", "), missing.len(), missing.join(", "));
                    *slot.lock().unwrap() = Some(lines);
                }
                Err(e) => warn!("enemy barks: catalog failed ({e:#}); enemies stay silent"),
            }
        });
        if let Err(e) = spawned {
            warn!("enemy barks: no worker thread ({e})");
        }
    }
}

#[derive(Default)]
struct BarkState {
    body_next: HashMap<Entity, f32>,
    group_next: HashMap<usize, f32>,
    group_event: HashMap<(usize, Bark), f32>,
    last_line: HashMap<(String, &'static str), String>,
    rng: u64,
    spoken: u32,
    no_line: u32,
    held: u32,
    next_log: f32,
}

impl BarkState {
    fn rand(&mut self, n: usize) -> usize {
        self.rng = self.rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.rng >> 33) as usize) % n.max(1)
    }
}

/// Whether bark `b` from body `e` (group `g`) may start at `now`; also the reason it can't.
fn may_speak(st: &BarkState, e: Entity, g: usize, b: Bark, now: f32) -> Result<(), &'static str> {
    let cast = matches!(b, Bark::Cast(_) | Bark::Protego);
    if st.body_next.get(&e).is_some_and(|t| now < *t) && !(cast && st.body_next.get(&e).is_some_and(|t| now >= *t - BARK_GAP_S.get() + BARK_CAST_GAP_S.get())) {
        return Err("body gap");
    }
    if !b.urgent() && !cast && st.group_next.get(&g).is_some_and(|t| now < *t) {
        return Err("group speaking");
    }
    if st.group_event.get(&(g, b)).is_some_and(|t| now < *t) {
        return Err("event cooldown");
    }
    Ok(())
}

fn speak_barks(
    mut commands: Commands,
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    mut queue: ResMut<BarkQueue>,
    catalog: Res<BarkCatalog>,
    bodies: Query<(&Creature, &PlayerId, &Position, &PlayerWorld, &EnemyBrain)>,
    players: Query<(&Position, &PlayerWorld), With<ServerPlayer>>,
    mut st: Local<BarkState>,
) {
    let now = time.elapsed_secs();
    if now >= st.next_log && st.spoken + st.no_line + st.held > 0 {
        st.next_log = now + 30.0;
        info!("enemy barks: {} spoken, {} with no HL line for that voice, {} held by cooldowns", st.spoken, st.no_line, st.held);
    }
    if queue.0.is_empty() {
        return;
    }
    let todo = std::mem::take(&mut queue.0);
    if !shared::enemy::combat_barks_enabled() || !BARKS.get() {
        return;
    }
    let guard = catalog.0.lock().unwrap();
    let Some(lines) = guard.as_ref() else { return };
    if st.rng == 0 {
        st.rng = 0x2545_F491_4F6C_DD1D;
    }
    let tick = timeline.tick().0;
    for (e, b) in todo {
        let Ok((c, pid, pos, world, brain)) = bodies.get(e) else { continue };
        if b == Bark::Patrol && !BARK_PATROL.get() {
            continue;
        }
        let range = BARK_RANGE_M.get();
        if !players.iter().any(|(p, w)| w == world && p.0.distance(pos.0) < range) {
            continue;
        }
        let Some(voice) = voice_for(&c.kind, pid.0) else { continue };
        let g = brain.spawner();
        // Ranrok speaks his own fight lines (no `VO_Enemy_*` event has any for him).
        let own: Option<Vec<hlassets::vo_events::EventLine>> = (voice == "ranrak" && RANROK_BARKS.get())
            .then(|| ranrok_lines(b))
            .flatten()
            .map(|v| v.iter().map(|(id, secs)| hlassets::vo_events::EventLine { id: (*id).to_owned(), secs: *secs }).collect());
        let Some(event) = b.event(&c.def).or(own.as_ref().map(|_| "ranrok")) else { continue };
        if let Err(_why) = may_speak(&st, e, g, b, now) {
            st.held += 1;
            continue;
        }
        let Some(pool) = own.as_ref().or_else(|| lines.get(event).and_then(|m| m.get(voice))).filter(|v| !v.is_empty()) else {
            st.no_line += 1;
            continue;
        };
        let key = (voice.to_owned(), event);
        let mut i = st.rand(pool.len());
        if pool.len() > 1 && st.last_line.get(&key).is_some_and(|l| *l == pool[i].id) {
            i = (i + 1) % pool.len();
        }
        let line = pool[i].clone();
        st.last_line.insert(key, line.id.clone());
        st.body_next.insert(e, now + line.secs + BARK_GAP_S.get());
        st.group_next.insert(g, now + line.secs + BARK_GROUP_GAP_S.get());
        st.group_event.insert((g, b), now + b.group_cooldown());
        st.spoken += 1;
        debug!("enemy barks: {} ({voice}) {event} -> {} ({:.1} s)", c.def, line.id, line.secs);
        commands.entity(e).try_insert(NpcSpeech { line: line.id, since_tick: tick, duration: line.secs });
    }
    st.body_next.retain(|_, t| now < *t + 30.0);
    st.group_event.retain(|_, t| now < *t);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_hls() {
        assert_eq!(Bark::Aggro.event("DW_Poacher_Grunt"), Some("VO_Enemy_Aggro"));
        assert_eq!(Bark::Special.event("DW_Poacher_Captain"), Some("VO_poacher_specialmove"));
        assert_eq!(Bark::Special.event("GoblinMelee"), None);
        assert_eq!(Bark::Cast(Spell::Confringo).event("x"), Some("VO_Spell_Confringo"));
        assert_eq!(Bark::Cast(Spell::BasicCast).event("x"), None, "no incantation for Basic Cast");
        assert_eq!(Bark::Patrol.event("DW_Extortionist_Grunt"), Some("VO_Enemy_patrol_ash"));
        let all = all_events();
        assert!(all.contains(&"VO_Spell_Stupefy") && all.contains(&"VO_Enemy_Witness_Comrade_Death"));
    }

    #[test]
    fn voices_stable_and_by_family() {
        assert_eq!(voice_for("darkwizard", 42), voice_for("darkwizard", 42));
        assert!(voice_for("darkwizard", 7).is_some_and(|v| v.starts_with("darkwizardmale")));
        assert!(voice_for("goblin_mage", 7).is_some_and(|v| v.starts_with("goblingeneric")));
        assert_eq!(voice_for("rookwood", 1), Some("victorrookwood"));
        assert_eq!(voice_for("troll", 1), None);
        let spread: std::collections::HashSet<_> = (0..40u64).filter_map(|i| voice_for("darkwizard", i)).collect();
        assert!(spread.len() >= 3, "voices vary across a camp: {spread:?}");
    }

    #[test]
    fn cooldowns_gate_speech() {
        let mut st = BarkState::default();
        let e = Entity::from_bits(1 << 32 | 5);
        let f = Entity::from_bits(1 << 32 | 6);
        assert!(may_speak(&st, e, 0, Bark::Taunt, 0.0).is_ok());
        st.body_next.insert(e, 5.0);
        st.group_next.insert(0, 3.0);
        st.group_event.insert((0, Bark::Taunt), 12.0);
        assert!(may_speak(&st, e, 0, Bark::Aggro, 1.0).is_err(), "body gap");
        assert!(may_speak(&st, f, 0, Bark::Sense, 1.0).is_err(), "one voice per group");
        assert!(may_speak(&st, f, 0, Bark::ComradeDown, 1.0).is_ok(), "urgent reactions cut in");
        assert!(may_speak(&st, f, 0, Bark::Taunt, 6.0).is_err(), "taunt cooldown");
        assert!(may_speak(&st, f, 0, Bark::Taunt, 12.5).is_ok());
        // An incantation only needs the shorter cast gap.
        assert!(may_speak(&st, e, 0, Bark::Cast(Spell::Stupefy), 1.0 + BARK_GAP_S.get() - BARK_CAST_GAP_S.get() + 0.6).is_ok());
    }

    /// Ranrok's own fight lines cover the moments a boss is heard most, and the new HL events.
    #[test]
    fn ranrok_and_new_events() {
        for b in [Bark::Aggro, Bark::Taunt, Bark::BossEscape, Bark::KilledPlayer] {
            let v = ranrok_lines(b).unwrap_or_else(|| panic!("{b:?}"));
            assert!(v.iter().all(|(id, s)| id.starts_with("ranrak_") && *s > 0.5 && *s < 10.0));
        }
        assert_eq!(ranrok_lines(Bark::Sense), None, "no line: he stays silent");
        assert_eq!(voice_for("goblin_ranrok", 3), Some("ranrak"));
        assert_eq!(Bark::WitnessAncient.event("DW_Poacher_Grunt"), Some("VO_Enemy_Witness_Avatar_AMSpell"));
        assert_eq!(Bark::LevitatedSustained.event("GoblinMelee"), Some("VO_Enemy_levitated_sustained"));
        let all = all_events();
        assert!(all.contains(&"VO_Enemy_Witness_Avatar_AMSpell") && all.contains(&"VO_Enemy_levitated_sustained"));
    }

    #[test]
    fn speak_barks_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(speak_barks);
        s.initialize(&mut w);
    }
}
