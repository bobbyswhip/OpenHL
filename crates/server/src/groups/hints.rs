//! Polish pass: "What next?" knows mentoring (social pass hand-off; fun review backlog 11).
//!
//! [`hints`] turns one player's mentoring situation into guide suggestions, placed by
//! `quests::guide::suggest` with the economy's chores:
//! - a mentor's offer waiting: accept it;
//! - a mentee whose mentor is online but not in their study group (and the mentor, the other way
//!   round): group up, since milestones only pay inside the group;
//! - a Year 5+ with room for a mentee, near a Year 1-2 of another account who has none: offer.
//!
//! Escape: `OPENHL_GUIDE_SOCIAL=0` (no mentoring suggestions).

use bevy::prelude::*;
use shared::{net::PlayerWorld, quests::Suggestion};

use super::{Who, mentor::MentorBook, mentor::MentorRules, party::Groups};

/// At most this many mentoring suggestions at once.
pub const MAX_HINTS: usize = 2;
/// A Year 1-2 this close (same world) is worth an offer.
pub const OFFER_NEAR_M: f32 = 60.0;

pub fn enabled() -> bool {
    shared::social::env_on("OPENHL_GUIDE_SOCIAL")
}

/// On a player: the mentoring suggestions of the last pass (read by the quest guide).
#[derive(Component, Default, Clone, Debug, PartialEq)]
pub struct SocialHints(pub Vec<Suggestion>);

fn near(me: &Who, w: &Who) -> (Option<Vec3>, String) {
    if w.world == me.world {
        (Some(w.feet), format!("{:.0} m away", w.feet.distance(me.feet)))
    } else if w.world == PlayerWorld::Overland {
        (None, "out in the world".to_owned())
    } else {
        (None, "in a dungeon".to_owned())
    }
}

/// `me`'s mentoring suggestions, most pressing first (`roster`: everyone online).
pub fn hints(book: &MentorBook, groups: &Groups, r: &MentorRules, roster: &[Who], me: &Who, week_points: i32) -> Vec<Suggestion> {
    let mut out = vec![];
    if me.chr == 0 {
        return out;
    }
    let by_chr = |c: i64| roster.iter().find(|w| w.chr == c);
    // An offer waiting for this student.
    if let Some(m) = book.offers.get(&me.chr).and_then(|(m, _)| by_chr(*m)) {
        let (at, _) = near(me, m);
        out.push(Suggestion { text: format!("{} offers to mentor you", m.name), why: "Type /mentor accept: study together and their house is thanked for your firsts".into(), at, quest: None });
    }
    // A mentee with their mentor online, not studying together.
    if let Some(p) = book.mentor_of(me.chr)
        && let Some(m) = by_chr(p.mentor_char)
        && !groups.same_group(me.id, m.id)
    {
        let (at, where_) = near(me, m);
        out.push(Suggestion { text: format!("Study with your mentor, {}", m.name), why: format!("{where_}: /group invite {}, then your lessons and first chests count", m.name), at, quest: None });
    }
    // A mentor with a mentee online, not studying together.
    for p in book.mentees_of(me.chr) {
        if let Some(w) = by_chr(p.mentee_char)
            && !groups.same_group(me.id, w.id)
        {
            let (at, where_) = near(me, w);
            let left = (r.week_cap - week_points).max(0);
            let why = if left > 0 { format!("{where_}: /group invite {}; their milestones earn your house up to {left} more points this week", w.name) } else { format!("{where_}: /group invite {} (this week's mentoring points are spent)", w.name) };
            out.push(Suggestion { text: format!("Study with {}, your mentee", w.name), why, at, quest: None });
        }
    }
    // A Year 5+ with room, near a Year 1-2 of another account who has no mentor and no offer.
    if out.is_empty() && me.year >= r.mentor_min_year && book.mentees_of(me.chr).len() < r.max_mentees {
        let nearest = roster
            .iter()
            .filter(|w| w.chr != 0 && w.acct != me.acct && w.year >= 1 && w.year <= r.mentee_max_year && w.world == me.world && w.feet.distance(me.feet) <= OFFER_NEAR_M)
            .filter(|w| book.mentor_of(w.chr).is_none() && !book.offers.contains_key(&w.chr))
            .min_by(|a, b| a.feet.distance_squared(me.feet).total_cmp(&b.feet.distance_squared(me.feet)));
        if let Some(w) = nearest {
            out.push(Suggestion { text: format!("Offer to mentor {}, a Year {}", w.name, w.year), why: format!("{:.0} m away: /mentor {}; their milestones in your study group earn your house points", w.feet.distance(me.feet), w.name), at: Some(w.feet), quest: None });
        }
    }
    out.truncate(MAX_HINTS);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::groups::mentor::Pact;

    fn who(id: u64, chr: i64, acct: i64, year: u8, x: f32) -> Who {
        Who { e: Entity::from_bits(1 << 32 | id), id, name: format!("p{id}"), link: Entity::PLACEHOLDER, feet: Vec3::new(x, 0.0, 0.0), world: PlayerWorld::Overland, year, house: None, acct, chr, hp: 1.0, max: 1.0, ready: true }
    }

    fn rules() -> MentorRules {
        MentorRules { mentor_min_year: 5, mentee_max_year: 2, max_mentees: 2, points: 3, week_cap: 30, title_at: 5 }
    }

    #[test]
    fn mentors_and_mentees_are_told_to_study_together() {
        let (ada, ben, cal) = (who(1, 10, 1, 6, 0.0), who(2, 20, 2, 1, 20.0), who(3, 30, 3, 2, 40.0));
        let roster = vec![ada.clone(), ben.clone(), cal.clone()];
        let mut book = MentorBook::default();
        let mut groups = Groups::default();
        // No pact: Ada (Year 6) is pointed at the nearest Year 1-2 without a mentor, Ben.
        let h = hints(&book, &groups, &rules(), &roster, &ada, 0);
        assert!(h.len() == 1 && h[0].text.contains("Offer to mentor p2, a Year 1") && h[0].at == Some(ben.feet), "{h:?}");
        assert!(hints(&book, &groups, &rules(), &roster, &ben, 0).is_empty(), "a Year 1 is never told to mentor");
        // Ada offers: Ben is told to accept; Ada's next offer hint moves on to Cal.
        book.offers.insert(20, (10, 0.0));
        let h = hints(&book, &groups, &rules(), &roster, &ben, 0);
        assert!(h[0].text.starts_with("p1 offers to mentor you"), "{h:?}");
        assert!(hints(&book, &groups, &rules(), &roster, &ada, 0)[0].text.contains("p3"));
        // A pact, not grouped: both are told to group up.
        book.offers.clear();
        book.pacts.push(Pact { mentee_char: 20, mentee_acct: 2, mentor_char: 10, mentor_acct: 1, since: 0 });
        let h = hints(&book, &groups, &rules(), &roster, &ben, 0);
        assert!(h.len() == 1 && h[0].text == "Study with your mentor, p1" && h[0].why.contains("20 m away"), "{h:?}");
        let h = hints(&book, &groups, &rules(), &roster, &ada, 27);
        assert!(h.len() == 1 && h[0].text == "Study with p2, your mentee" && h[0].why.contains("3 more points"), "{h:?}");
        // Grouped: nothing more to say (Ada still has room, but a pact needing attention comes first;
        // with it settled, the offer hint returns).
        groups.invite(1, 2, 5, 0.0).unwrap();
        groups.accept(2, 5, 0.0).unwrap();
        assert!(hints(&book, &groups, &rules(), &roster, &ben, 0).is_empty());
        let h = hints(&book, &groups, &rules(), &roster, &ada, 0);
        assert!(h.len() == 1 && h[0].text.contains("p3"), "{h:?}");
        // Same account: never an offer.
        let alt = who(4, 40, 1, 1, 5.0);
        let solo = vec![ada.clone(), alt];
        assert!(hints(&MentorBook::default(), &Groups::default(), &rules(), &solo, &ada, 0).is_empty());
    }
}
