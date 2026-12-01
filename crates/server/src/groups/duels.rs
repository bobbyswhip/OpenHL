//! Formal duels, the pure part (progression.md §5.3, fun review backlog "the Duelling Club ring"):
//! HL's Crossed Wands rules. A challenge, an accept, a ring between the two; rounds end when a
//! duellist is beaten (their health reaches the yield line: nobody is knocked out, so a duel never
//! sets the Dark flag, costs house points or pays PvP XP); first to the round count wins.
//!
//! Rated duels and wagers happen only at Lucan Brattleby's Crossed Wands club (HL's
//! `ActivityDefinition` row `DuelingClub` meets at `HOG_ViaductCourtyard`), never between two
//! characters of one account, and a pair is rated at most once a day.

use std::collections::HashMap;

use bevy::prelude::*;

/// A challenge waits this long (s).
pub const CHALLENGE_S: f32 = 60.0;
/// Outside the ring this long forfeits (s).
pub const OUT_OF_RING_S: f32 = 3.0;
/// The pause between rounds (s): hits between the two are cancelled, both are healed.
pub const ROUND_PAUSE_S: f32 = 3.0;
/// HL's venue for Lucan's club.
pub const VENUE: &str = "HOG_ViaductCourtyard";
/// A rating starts here (Elo).
pub const START_RATING: i32 = 1000;

#[derive(Clone, Debug, PartialEq)]
pub struct Challenge {
    pub from: u64,
    pub to: u64,
    pub rounds: u8,
    pub stake: u32,
    pub at: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Duel {
    /// The two duellists' player ids and bodies.
    pub ids: [u64; 2],
    pub bodies: [Entity; 2],
    pub names: [String; 2],
    /// (character, account) of each (0 when not persisted).
    pub chars: [(i64, i64); 2],
    pub rounds: u8,
    pub score: [u8; 2],
    /// Each side's escrowed stake (debited on accept).
    pub stake: u32,
    pub rated: bool,
    pub centre: Vec3,
    pub ring: f32,
    pub started: f32,
    /// When each left the ring (None = inside).
    pub out_since: [Option<f32>; 2],
    /// Hits between them are cancelled until then (between rounds).
    pub pause_until: f32,
    /// Each side's `CombatState::duel` before the duel (restored after).
    pub prev_flag: [bool; 2],
    /// A side yielded (`/duel forfeit`).
    pub forfeit: Option<usize>,
}

impl Duel {
    pub fn side(&self, id: u64) -> Option<usize> {
        self.ids.iter().position(|i| *i == id)
    }

    pub fn opponent(&self, id: u64) -> Option<u64> {
        self.side(id).map(|s| self.ids[1 - s])
    }

    /// Side `loser` lost a round: the winner of the duel when it is over.
    pub fn round_lost(&mut self, loser: usize, now: f32) -> Option<usize> {
        let w = 1 - loser;
        self.score[w] = self.score[w].saturating_add(1);
        self.pause_until = now + ROUND_PAUSE_S;
        (self.score[w] >= self.rounds).then_some(w)
    }
}

/// Every challenge and duel in progress.
#[derive(Resource, Default, Debug)]
pub struct Duels {
    /// Challengee → challenge.
    pub challenges: HashMap<u64, Challenge>,
    pub duels: Vec<Duel>,
    /// Account pair → when it was last rated (real Unix s).
    pub rated_pairs: HashMap<(i64, i64), i64>,
    /// The Crossed Wands standings: character → row.
    pub ladder: HashMap<i64, LadderEntry>,
    /// Winner–loser pairs → when the quest feed last counted a duel win between them (real s).
    pub quest_wins: HashMap<(u64, u64), f32>,
    /// Polish pass: duels that just ended, (ids, winner side; `None` = drawn), for the Duelling
    /// Club bracket (drained every frame).
    pub results: Vec<([u64; 2], Option<usize>)>,
    pub loaded: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LadderEntry {
    pub name: String,
    pub rating: i32,
    pub wins: u32,
    pub losses: u32,
}

impl Duels {
    pub fn duel_of(&self, id: u64) -> Option<&Duel> {
        self.duels.iter().find(|d| d.side(id).is_some())
    }

    pub fn duel_of_mut(&mut self, id: u64) -> Option<&mut Duel> {
        self.duels.iter_mut().find(|d| d.side(id).is_some())
    }

    /// Are `a` and `b` duelling each other?
    pub fn pair(&self, a: u64, b: u64) -> bool {
        self.duel_of(a).is_some_and(|d| d.opponent(a) == Some(b))
    }

    /// May this pair be rated now (different accounts, not rated in the last day)?
    pub fn may_rate(&self, a: i64, b: i64, now: i64) -> bool {
        a != b && a > 0 && b > 0 && self.rated_pairs.get(&key(a, b)).is_none_or(|t| now - t >= 86_400)
    }

    pub fn standings(&self, n: usize) -> Vec<(i64, &LadderEntry)> {
        let mut v: Vec<(i64, &LadderEntry)> = self.ladder.iter().map(|(c, e)| (*c, e)).collect();
        v.sort_by(|a, b| b.1.rating.cmp(&a.1.rating).then(b.1.wins.cmp(&a.1.wins)).then(a.1.name.cmp(&b.1.name)));
        v.truncate(n);
        v
    }
}

/// rc101 (progression.md §7.1): Exceptional potions are banned in rated PvP. Why player `id` may not drink `item`
/// now (`None`: they may).
pub fn potion_refusal(duels: &Duels, id: u64, item: &str) -> Option<&'static str> {
    (shared::inventory::exceptional_base(item).is_some() && duels.duel_of(id).is_some_and(|d| d.rated)).then_some("Exceptional potions are banned in rated duels")
}

pub fn key(a: i64, b: i64) -> (i64, i64) {
    (a.min(b), a.max(b))
}

/// What a duellist's hit may still take: the damage that leaves them at the yield line, and whether
/// this hit beats them (ends the round).
pub fn clamp_to_yield(hp: f32, amount: f32, yield_hp: f32) -> (f32, bool) {
    if amount <= 0.0 {
        return (amount, false);
    }
    if hp - amount > yield_hp {
        (amount, false)
    } else {
        ((hp - yield_hp).max(0.0), true)
    }
}

/// Elo: the new ratings of a winner and a loser (`k`: the step).
pub fn elo(winner: i32, loser: i32, k: f32) -> (i32, i32) {
    let expect = 1.0 / (1.0 + 10f32.powf((loser - winner) as f32 / 400.0));
    let d = (k * (1.0 - expect)).round() as i32;
    let d = d.max(1);
    (winner + d, loser - d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn duel(rounds: u8) -> Duel {
        Duel {
            ids: [1, 2],
            bodies: [Entity::PLACEHOLDER; 2],
            names: ["A".into(), "B".into()],
            chars: [(11, 101), (12, 102)],
            rounds,
            score: [0, 0],
            stake: 10,
            rated: true,
            centre: Vec3::ZERO,
            ring: 12.0,
            started: 0.0,
            out_since: [None; 2],
            pause_until: 0.0,
            prev_flag: [false; 2],
            forfeit: None,
        }
    }

    #[test]
    fn nobody_is_knocked_out() {
        assert_eq!(clamp_to_yield(80.0, 20.0, 10.0), (20.0, false));
        assert_eq!(clamp_to_yield(25.0, 20.0, 10.0), (15.0, true), "the hit stops at the yield line");
        assert_eq!(clamp_to_yield(10.0, 20.0, 10.0), (0.0, true));
        assert_eq!(clamp_to_yield(30.0, 0.0, 10.0), (0.0, false), "a shield-held hit");
    }

    #[test]
    fn rounds_and_the_winner() {
        let mut d = duel(2);
        assert_eq!(d.round_lost(1, 5.0), None);
        assert_eq!(d.score, [1, 0]);
        assert_eq!(d.pause_until, 5.0 + ROUND_PAUSE_S);
        assert_eq!(d.round_lost(0, 10.0), None);
        assert_eq!(d.round_lost(0, 15.0), Some(1));
        assert_eq!(d.score, [1, 2]);
        let mut one = duel(1);
        assert_eq!(one.round_lost(0, 1.0), Some(1));
        assert_eq!(one.opponent(1), Some(2));
        assert_eq!(one.opponent(3), None);
    }

    #[test]
    fn exceptional_potions_are_banned_in_rated_duels() {
        let mut ds = Duels::default();
        assert_eq!(potion_refusal(&ds, 1, "Edurus_Exceptional"), None, "no duel");
        ds.duels.push(duel(1));
        assert_eq!(potion_refusal(&ds, 1, "Edurus_Exceptional"), Some("Exceptional potions are banned in rated duels"));
        assert!(potion_refusal(&ds, 2, "WoundCleaning_Exceptional").is_some(), "either duellist");
        assert_eq!(potion_refusal(&ds, 1, "Edurus"), None, "HL's own potion is fine");
        assert_eq!(potion_refusal(&ds, 3, "Edurus_Exceptional"), None, "a bystander");
        ds.duels[0].rated = false;
        assert_eq!(potion_refusal(&ds, 1, "Edurus_Exceptional"), None, "an unrated duel allows them");
    }

    #[test]
    fn ratings_and_pairs() {
        let (w, l) = elo(1000, 1000, 24.0);
        assert_eq!((w, l), (1012, 988));
        let (w, l) = elo(1400, 1000, 24.0);
        assert!(w - 1400 >= 1 && w - 1400 < 12, "an expected win moves little: {w}");
        assert_eq!(w - 1400, 1000 - l);
        let mut ds = Duels::default();
        assert!(!ds.may_rate(5, 5, 0), "one account's two characters are never rated");
        assert!(!ds.may_rate(0, 5, 0), "unpersisted players aren't rated");
        assert!(ds.may_rate(5, 6, 0));
        ds.rated_pairs.insert(key(6, 5), 100);
        assert!(!ds.may_rate(5, 6, 1000), "once a day a pair");
        assert!(ds.may_rate(5, 6, 100 + 86_400));
        ds.duels.push(duel(1));
        assert!(ds.pair(1, 2) && ds.pair(2, 1) && !ds.pair(1, 3));
        ds.ladder.insert(1, LadderEntry { name: "A".into(), rating: 1010, wins: 1, losses: 0 });
        ds.ladder.insert(2, LadderEntry { name: "B".into(), rating: 1100, wins: 3, losses: 1 });
        assert_eq!(ds.standings(5).iter().map(|r| r.0).collect::<Vec<_>>(), vec![2, 1]);
    }
}
