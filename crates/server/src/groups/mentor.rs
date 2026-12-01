//! Mentoring, the pure part (fun review backlog #11, progression.md §6.3 / §8.4): a Year 5+ student
//! mentors a Year 1-2 student of another account. When the mentee reaches a milestone while the
//! mentor is online and in their study group, the mentor's house gets points (capped a week) and,
//! after enough milestones, the mentor earns the "Mentor" title.
//!
//! Anti-abuse:
//! - mentor and mentee are different accounts; one mentor per mentee **account** at a time; a mentor
//!   takes at most `groups.mentor_max` mentees;
//! - each milestone pays once per mentee **account** (`account_claims` `mentee:<milestone>`), so
//!   re-rolled or alt Year 1s pay nothing again;
//! - the mentor must be online and in the mentee's study group (a parked alt can't farm);
//! - `groups.mentor_week_cap` house points a week per mentor, inside the house's own weekly cap.

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;

use crate::quests::model::Ev;

/// A mentee's milestones (`Ev`s from the quest feed).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Milestone {
    FirstLesson,
    FirstFloo,
    FirstDungeonChest,
    FirstCommission,
    FirstCapture,
    YearExam,
}

impl Milestone {
    pub const ALL: [Milestone; 6] = [Milestone::FirstLesson, Milestone::FirstFloo, Milestone::FirstDungeonChest, Milestone::FirstCommission, Milestone::FirstCapture, Milestone::YearExam];

    pub fn key(self) -> &'static str {
        match self {
            Milestone::FirstLesson => "lesson",
            Milestone::FirstFloo => "floo",
            Milestone::FirstDungeonChest => "dungeon_chest",
            Milestone::FirstCommission => "commission",
            Milestone::FirstCapture => "capture",
            Milestone::YearExam => "exam",
        }
    }

    /// For the toasts: "{mentee} {label}".
    pub fn label(self) -> &'static str {
        match self {
            Milestone::FirstLesson => "attended a lesson",
            Milestone::FirstFloo => "travelled by Floo",
            Milestone::FirstDungeonChest => "opened a dungeon chest",
            Milestone::FirstCommission => "filled a shopkeeper's commission",
            Milestone::FirstCapture => "caught a beast",
            Milestone::YearExam => "passed an exam",
        }
    }

    /// The account claim this milestone writes (`account_claims`, migration 16).
    pub fn claim(self) -> String {
        format!("mentee:{}", self.key())
    }

    pub fn of(ev: &Ev) -> Option<Milestone> {
        Some(match ev {
            Ev::Attend { .. } => Milestone::FirstLesson,
            Ev::FlooTravel { .. } => Milestone::FirstFloo,
            Ev::Chest { dungeon: true } => Milestone::FirstDungeonChest,
            Ev::Deliver { .. } => Milestone::FirstCommission,
            Ev::Capture { .. } => Milestone::FirstCapture,
            Ev::ExamPassed { .. } => Milestone::YearExam,
            _ => return None,
        })
    }
}

/// One mentoring pact (store migration 17 `mentorships`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pact {
    pub mentee_char: i64,
    pub mentee_acct: i64,
    pub mentor_char: i64,
    pub mentor_acct: i64,
    pub since: i64,
}

/// A mentor's earnings (`mentor_credit`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Credit {
    pub week: i64,
    pub week_points: i32,
    pub paid: u32,
}

/// The rules' tunables, read once per use from the `groups.*` properties.
#[derive(Clone, Copy, Debug)]
pub struct MentorRules {
    pub mentor_min_year: u8,
    pub mentee_max_year: u8,
    pub max_mentees: usize,
    pub points: i32,
    pub week_cap: i32,
    pub title_at: u32,
}

/// Every pact, every mentor's credit and the mentee accounts' paid milestones.
#[derive(Resource, Default, Debug)]
pub struct MentorBook {
    pub pacts: Vec<Pact>,
    pub credit: HashMap<i64, Credit>,
    /// (mentee account, claim id) already paid.
    pub claimed: HashSet<(i64, String)>,
    /// Mentee character → (mentor character, offered at, real s).
    pub offers: HashMap<i64, (i64, f32)>,
    pub loaded: bool,
}

impl MentorBook {
    pub fn mentor_of(&self, mentee_char: i64) -> Option<&Pact> {
        self.pacts.iter().find(|p| p.mentee_char == mentee_char)
    }

    pub fn mentees_of(&self, mentor_char: i64) -> Vec<&Pact> {
        self.pacts.iter().filter(|p| p.mentor_char == mentor_char).collect()
    }

    /// May `mentor` (character, account, Year) mentor `mentee` (character, account, Year)?
    pub fn can_pair(&self, r: &MentorRules, mentor: (i64, i64, u8), mentee: (i64, i64, u8)) -> Result<(), &'static str> {
        if mentor.1 == mentee.1 {
            return Err("You can't mentor a character of your own account.");
        }
        if mentor.2 < r.mentor_min_year {
            return Err("Mentors are Year 5 students or older.");
        }
        if mentee.2 > r.mentee_max_year {
            return Err("Mentoring is for first- and second-years.");
        }
        if self.pacts.iter().any(|p| p.mentee_acct == mentee.1) {
            return Err("They have a mentor already.");
        }
        if self.pacts.iter().any(|p| p.mentor_char == mentee.0) {
            return Err("They are a mentor themselves.");
        }
        if self.mentees_of(mentor.0).len() >= r.max_mentees {
            return Err("You mentor as many students as you can already.");
        }
        Ok(())
    }

    /// A milestone of `mentee_char` (its account `mentee_acct`) in week `week`, with its mentor
    /// present (online, in the mentee's study group): the house points to pay the mentor (0 = the
    /// week's cap is reached; the milestone still counts toward the title) and whether the title is
    /// earned now. `None`: no pact, or this account was already paid for this milestone.
    pub fn milestone(&mut self, r: &MentorRules, mentee_char: i64, mentee_acct: i64, m: Milestone, week: i64) -> Option<(i64, i32, bool)> {
        let mentor = self.mentor_of(mentee_char)?.mentor_char;
        if !self.claimed.insert((mentee_acct, m.claim())) {
            return None;
        }
        let c = self.credit.entry(mentor).or_default();
        if c.week != week {
            c.week = week;
            c.week_points = 0;
        }
        let pts = r.points.min(r.week_cap - c.week_points).max(0);
        c.week_points += pts;
        c.paid += 1;
        Some((mentor, pts, c.paid == r.title_at))
    }

    /// Ends the pact of `mentee_char`, if any.
    pub fn end(&mut self, mentee_char: i64) -> Option<Pact> {
        let i = self.pacts.iter().position(|p| p.mentee_char == mentee_char)?;
        Some(self.pacts.remove(i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: MentorRules = MentorRules { mentor_min_year: 5, mentee_max_year: 2, max_mentees: 2, points: 3, week_cap: 30, title_at: 5 };

    fn pact(mentee: i64, mentee_acct: i64, mentor: i64, mentor_acct: i64) -> Pact {
        Pact { mentee_char: mentee, mentee_acct, mentor_char: mentor, mentor_acct, since: 0 }
    }

    #[test]
    fn who_may_mentor_whom() {
        let mut b = MentorBook::default();
        assert_eq!(b.can_pair(&R, (1, 10, 5), (2, 10, 1)), Err("You can't mentor a character of your own account."));
        assert_eq!(b.can_pair(&R, (1, 10, 4), (2, 20, 1)), Err("Mentors are Year 5 students or older."));
        assert_eq!(b.can_pair(&R, (1, 10, 6), (2, 20, 3)), Err("Mentoring is for first- and second-years."));
        assert_eq!(b.can_pair(&R, (1, 10, 6), (2, 20, 2)), Ok(()));
        b.pacts.push(pact(2, 20, 1, 10));
        // One mentor per mentee ACCOUNT: an alt of the same account can't take a second mentor.
        assert_eq!(b.can_pair(&R, (5, 50, 7), (3, 20, 1)), Err("They have a mentor already."));
        b.pacts.push(pact(4, 40, 1, 10));
        assert_eq!(b.can_pair(&R, (1, 10, 6), (6, 60, 1)), Err("You mentor as many students as you can already."));
    }

    #[test]
    fn milestones_pay_once_per_account_within_the_cap() {
        let mut b = MentorBook::default();
        b.pacts.push(pact(2, 20, 1, 10));
        assert_eq!(b.milestone(&R, 2, 20, Milestone::FirstFloo, 100), Some((1, 3, false)));
        assert_eq!(b.milestone(&R, 2, 20, Milestone::FirstFloo, 100), None, "once per account");
        // A re-rolled character of the same account, mentored again: the claim stays.
        b.end(2);
        b.pacts.push(pact(3, 20, 1, 10));
        assert_eq!(b.milestone(&R, 3, 20, Milestone::FirstFloo, 100), None);
        // No pact: nothing.
        assert_eq!(b.milestone(&R, 9, 90, Milestone::FirstFloo, 100), None);
        // The week's cap: 30 points = 10 milestones; the 11th pays 0 but still counts.
        let mut b = MentorBook::default();
        for i in 0..12 {
            b.pacts.push(pact(100 + i, 200 + i, 1, 10));
        }
        let mut total = 0;
        let mut title = 0;
        for i in 0..12 {
            let (_, pts, t) = b.milestone(&R, 100 + i, 200 + i, Milestone::FirstLesson, 7).unwrap();
            total += pts;
            title += t as u32;
        }
        assert_eq!(total, 30);
        assert_eq!(title, 1, "the title once, at the 5th");
        assert_eq!(b.credit[&1].paid, 12);
        // A new week: the cap resets.
        assert_eq!(b.milestone(&R, 100, 200, Milestone::FirstFloo, 8).map(|m| m.1), Some(3));
    }

    #[test]
    fn events_map_to_milestones() {
        assert_eq!(Milestone::of(&Ev::FlooTravel { to: String::new() }), Some(Milestone::FirstFloo));
        assert_eq!(Milestone::of(&Ev::Chest { dungeon: false }), None);
        assert_eq!(Milestone::of(&Ev::Chest { dungeon: true }), Some(Milestone::FirstDungeonChest));
        assert_eq!(Milestone::of(&Ev::KeyCaught), None);
        assert_eq!(Milestone::ALL.iter().map(|m| m.key()).collect::<HashSet<_>>().len(), 6);
    }
}
