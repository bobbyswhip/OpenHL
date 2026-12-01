//! Polish pass: the Tuesday Duelling Club bracket (progression.md §5.3; social.md §4).
//!
//! HL's `ActivityDefinition` row `DuelingClub` meets at `HOG_ViaductCourtyard` at 19:00. On the game
//! Tuesday (`groups.club_day`), students enter with `/duel club` until the draw at
//! `groups.club_draw_hhmm` (19:30, the end of HL's club hour). At the draw, the entrants standing at
//! the venue are seeded by their Crossed Wands rating and fight a single-elimination bracket of
//! formal duels (best of three, rated, no wagers), round by round, on the duel code: the yield line,
//! the ring and privacy all apply. A duellist who isn't at the venue `groups.club_show_s` after their
//! match is called loses it by walkover. The champion's house gets `groups.club_champion_points`
//! and the "Duelling Club Champion" title, the runner-up's `groups.club_finalist_points`.
//!
//! The bracket lives in memory (one night lasts minutes); the points and the title are stored as
//! usual. Escape: `OPENHL_DUEL_CLUB=0` (no bracket; `/duel club` says the club is closed).

use bevy::prelude::*;

pub const CHAMPION_TITLE: &str = "Duelling Club Champion";

pub fn enabled() -> bool {
    shared::social::env_on("OPENHL_DUEL_CLUB")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entrant {
    pub id: u64,
    pub chr: i64,
    pub acct: i64,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MatchState {
    /// Called at `since` (real s); waiting for both at the venue.
    Waiting { since: f32 },
    Fighting,
    /// Over: the winner (`None`: neither turned up).
    Done(Option<u64>),
}

/// One match: `a` is the higher seed; `b` is `None` for a bye.
#[derive(Clone, Debug, PartialEq)]
pub struct Match {
    pub a: u64,
    pub b: Option<u64>,
    pub state: MatchState,
}

impl Match {
    pub fn winner(&self) -> Option<u64> {
        match self.state {
            MatchState::Done(w) => w,
            _ => None,
        }
    }
    pub fn loser(&self) -> Option<u64> {
        let w = self.winner()?;
        if w == self.a { self.b } else { Some(self.a) }
    }
}

/// An award the night owes: (player id, house points, the champion's title, idempotency key).
pub type Award = (u64, i32, bool, String);

/// Tonight's club.
#[derive(Resource, Default, Debug)]
pub struct Club {
    /// The game day (`GameClock::days`) the entrants signed up for.
    pub night: Option<u32>,
    pub entrants: Vec<Entrant>,
    /// The bracket is running: those still in, in seed order.
    pub running: bool,
    pub round: u8,
    pub matches: Vec<Match>,
    /// Game days whose club already met (opened / drawn), so each happens once.
    pub announced: Option<u32>,
    pub drawn: Option<u32>,
    pub awards: Vec<Award>,
}

impl Club {
    /// Enters `e` for `night` (one character per account). The entry count, or why not.
    pub fn enter(&mut self, night: u32, e: Entrant, max: usize) -> Result<usize, &'static str> {
        if self.night != Some(night) {
            self.night = Some(night);
            self.entrants.clear();
        }
        if self.entrants.iter().any(|x| x.id == e.id) {
            return Err("You're already entered.");
        }
        if e.acct != 0 && self.entrants.iter().any(|x| x.acct == e.acct) {
            return Err("Another character of your account is entered.");
        }
        if self.entrants.len() >= max {
            return Err("The bracket is full tonight.");
        }
        self.entrants.push(e);
        Ok(self.entrants.len())
    }

    pub fn leave(&mut self, id: u64) -> bool {
        let n = self.entrants.len();
        self.entrants.retain(|x| x.id != id);
        n != self.entrants.len()
    }

    pub fn in_bracket(&self, id: u64) -> bool {
        self.running && self.matches.iter().any(|m| m.a == id || m.b == Some(id))
    }
}

/// One round's matches from those still in, in seed order: the top seed takes the bye when the
/// count is odd, then the best remaining meets the worst.
pub fn pair_round(alive: &[u64], now: f32) -> Vec<Match> {
    let mut rest: Vec<u64> = alive.to_vec();
    let mut out = vec![];
    if rest.len() % 2 == 1 {
        let a = rest.remove(0);
        out.push(Match { a, b: None, state: MatchState::Done(Some(a)) });
    }
    let n = rest.len();
    for i in 0..n / 2 {
        out.push(Match { a: rest[i], b: Some(rest[n - 1 - i]), state: MatchState::Waiting { since: now } });
    }
    out
}

/// The round's winners in seed order, once every match is over.
pub fn round_winners(matches: &[Match], seeds: &[u64]) -> Option<Vec<u64>> {
    if !matches.iter().all(|m| matches!(m.state, MatchState::Done(_))) {
        return None;
    }
    let won: Vec<u64> = matches.iter().filter_map(Match::winner).collect();
    let mut out: Vec<u64> = seeds.iter().copied().filter(|s| won.contains(s)).collect();
    // Seeds missing from `seeds` (shouldn't happen) keep the matches' order.
    out.extend(won.into_iter().filter(|w| !seeds.contains(w)));
    Some(out)
}

/// A waiting match, judged now: both present → fight; past the show time → walkover to whoever is
/// there (neither: nobody advances); else keep waiting.
pub fn call(m: &Match, a_here: bool, b_here: bool, now: f32, show_s: f32) -> MatchState {
    let MatchState::Waiting { since } = m.state else { return m.state };
    if a_here && b_here {
        return MatchState::Fighting;
    }
    if now - since < show_s {
        return m.state;
    }
    MatchState::Done(match (a_here, b_here) {
        (true, _) => Some(m.a),
        (_, true) => m.b,
        _ => None,
    })
}

/// A fought match's result: the duel's winner, or the higher seed on a draw.
pub fn settle(m: &Match, winner: Option<u64>) -> MatchState {
    MatchState::Done(Some(winner.unwrap_or(m.a)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(id: u64, acct: i64) -> Entrant {
        Entrant { id, chr: id as i64 * 10, acct, name: format!("p{id}") }
    }

    #[test]
    fn entries_once_per_account_and_night() {
        let mut c = Club::default();
        assert_eq!(c.enter(3, e(1, 1), 4), Ok(1));
        assert_eq!(c.enter(3, e(1, 1), 4), Err("You're already entered."));
        assert_eq!(c.enter(3, e(2, 1), 4), Err("Another character of your account is entered."));
        for i in 2..=4 {
            c.enter(3, e(i, i as i64), 4).unwrap();
        }
        assert_eq!(c.enter(3, e(9, 9), 4), Err("The bracket is full tonight."));
        assert!(c.leave(4) && !c.leave(4));
        // A new night starts a new list.
        assert_eq!(c.enter(4, e(1, 1), 4), Ok(1));
    }

    #[test]
    fn a_five_seed_bracket_runs_to_a_champion() {
        // Seeds 1..5 (1 best). Round 1: 1 has the bye; 2 v 5, 3 v 4.
        let seeds = [1, 2, 3, 4, 5];
        let mut r = pair_round(&seeds, 0.0);
        assert_eq!(r.iter().map(|m| (m.a, m.b)).collect::<Vec<_>>(), vec![(1, None), (2, Some(5)), (3, Some(4))]);
        assert_eq!(r[0].winner(), Some(1));
        assert_eq!(round_winners(&r, &seeds), None, "still fighting");
        // 5 isn't there after the show time: walkover to 2. 3 and 4 fight; 4 wins; a draw goes to the higher seed.
        assert_eq!(call(&r[1], true, false, 10.0, 60.0), MatchState::Waiting { since: 0.0 });
        r[1].state = call(&r[1], true, false, 61.0, 60.0);
        assert_eq!(r[1].winner(), Some(2));
        r[2].state = call(&r[2], true, true, 5.0, 60.0);
        assert_eq!(r[2].state, MatchState::Fighting);
        r[2].state = settle(&r[2], Some(4));
        assert_eq!(r[2].loser(), Some(3));
        let alive = round_winners(&r, &seeds).unwrap();
        assert_eq!(alive, vec![1, 2, 4]);
        // Round 2: 1 bye, 2 v 4 drawn → 2.
        let mut r = pair_round(&alive, 100.0);
        r[1].state = settle(&r[1], None);
        let alive = round_winners(&r, &seeds).unwrap();
        assert_eq!(alive, vec![1, 2]);
        // The final: neither turns up → no champion.
        let mut r = pair_round(&alive, 200.0);
        r[0].state = call(&r[0], false, false, 300.0, 60.0);
        assert_eq!(round_winners(&r, &seeds), Some(vec![]));
    }
}
