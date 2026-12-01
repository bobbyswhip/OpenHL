//! Lesson practicals done at a real station (docs/design/progression.md §2.2 "Lesson activities").
//!
//! A practical rides on [`super::ActivityView::Stub`]: the server puts one of the practical's step
//! lines in `name`, so the wire (protocol 003b) is unchanged. A client that knows the practical
//! ([`Practical::parse`]) draws it as live work; an older one shows the line as a stub. A server
//! with the practical switched off sends the old stub text, which parses as nothing.
//!
//! Built: Herbology (the class seed at a Greenhouse potting table: pot, grow, harvest) and Potions
//! (rc101: the class potion at a potion station: brew, bottle). The other subjects' stubs add a
//! variant here, their lines and their station.

use super::Subject;
use crate::gathering::StationKind;

/// A practical built on real stations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Practical {
    Herbology,
    /// rc101: the Year's class potion brewed at a potion station in the Potions classroom.
    Potions,
}

/// Where a student is in a practical.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PracticalStep {
    /// Go to the station and start (Herbology: pot the class seed; Potions: brew the class potion).
    Start,
    /// Started, not ready yet (growing / brewing).
    Wait,
    /// Ready: finish it (harvest / bottle).
    Finish,
    Done,
}

impl PracticalStep {
    pub const ALL: [PracticalStep; 4] = [PracticalStep::Start, PracticalStep::Wait, PracticalStep::Finish, PracticalStep::Done];
}

impl Practical {
    pub const ALL: [Practical; 2] = [Practical::Herbology, Practical::Potions];

    /// The practical a subject's lesson runs, if built.
    pub fn of(subject: Subject) -> Option<Practical> {
        Practical::ALL.into_iter().find(|p| p.subject() == subject)
    }

    pub fn subject(self) -> Subject {
        match self {
            Practical::Herbology => Subject::Herbology,
            Practical::Potions => Subject::Potions,
        }
    }

    /// The station kind the work is done at.
    pub fn station(self) -> StationKind {
        match self {
            Practical::Herbology => StationKind::Potting,
            Practical::Potions => StationKind::Brewing,
        }
    }

    /// The line the lesson shows for `step` (the server sends it as the activity's name).
    pub fn line(self, step: PracticalStep) -> &'static str {
        match (self, step) {
            (Practical::Herbology, PracticalStep::Start) => "Pot the class seed at a potting table",
            (Practical::Herbology, PracticalStep::Wait) => "Growing",
            (Practical::Herbology, PracticalStep::Finish) => "Ready to harvest",
            (Practical::Herbology, PracticalStep::Done) => "Harvested",
            (Practical::Potions, PracticalStep::Start) => "Brew the class potion at a potion station",
            (Practical::Potions, PracticalStep::Wait) => "Brewing",
            (Practical::Potions, PracticalStep::Finish) => "Ready to bottle",
            (Practical::Potions, PracticalStep::Done) => "Bottled",
        }
    }

    /// A stub activity's name read back as a practical step (`None`: a plain stub).
    pub fn parse(subject: Subject, name: &str) -> Option<(Practical, PracticalStep)> {
        let p = Practical::of(subject)?;
        PracticalStep::ALL.into_iter().find(|s| p.line(*s) == name).map(|s| (p, s))
    }
}

/// The job slot suffix of a practical's class job: a class pot on a potting table (`pot:<table>:class`)
/// or a class brew on a potion station (`brew:<station>:class`); the client sees it as `CraftJob.slot`.
/// Never a real pot index or cauldron, so it never takes a student's own.
pub const CLASS_POT: &str = "class";

/// Herbology's class seed (HL `Recipe_Plant` item ids) for a Year's lesson: the seeds the Year
/// teaches (progression §3, "Herbology (seeds)"), the latest earlier set in a Year that teaches
/// none, HL's own first (free) seed in Year 1. `session` picks among a Year's set so lessons vary;
/// server and client compute the same seed from the replicated lesson.
pub fn class_seed(year: u8, session: u32) -> &'static str {
    const BY_YEAR: [&[&str]; 7] = [
        &["Dittany_Seed"],
        &["Dittany_Seed", "Mallowsweet_Seed", "Knotgrass_Seed"],
        &["Dittany_Seed", "Mallowsweet_Seed", "Knotgrass_Seed"],
        &["Mandrake_Seed", "Shrivelfig_Seed"],
        &["ChompingCabbage_Seed"],
        &["Fluxweed_Seed"],
        &["VenomousTentacula_Seed"],
    ];
    let set = BY_YEAR[(year.clamp(1, 7) - 1) as usize];
    set[session as usize % set.len()]
}

/// rc101: Potions' class potion (HL `PotionDefinition.PotionID`) for a Year's lesson: the recipe the
/// Year teaches (progression §3, "Potions (recipes)": Y1 Wiggenweld, Y3 Edurus / Maxima, Y4 Focus,
/// Y6 Invisibility, Y7 Thunderbrew), the latest earlier one in a Year that teaches none. `session`
/// picks among a Year's set, as [`class_seed`].
pub fn class_potion(year: u8, session: u32) -> &'static str {
    const BY_YEAR: [&[&str]; 7] = [&["WoundCleaning"], &["WoundCleaning"], &["Edurus", "Maxima"], &["AMFillPotion"], &["AMFillPotion"], &["InvisibilityPotion"], &["AutoDamagePotion"]];
    let set = BY_YEAR[(year.clamp(1, 7) - 1) as usize];
    set[session as usize % set.len()]
}

/// The class item a practical works with this lesson (Herbology's seed, Potions' potion).
pub fn class_item(p: Practical, year: u8, session: u32) -> &'static str {
    match p {
        Practical::Herbology => class_seed(year, session),
        Practical::Potions => class_potion(year, session),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_round_trip() {
        for s in PracticalStep::ALL {
            assert_eq!(Practical::parse(Subject::Herbology, Practical::Herbology.line(s)), Some((Practical::Herbology, s)));
        }
        // The old stub text and other subjects' stubs stay stubs.
        assert_eq!(Practical::parse(Subject::Herbology, "Practical: pot, water and harvest at the potting tables"), None);
        assert_eq!(Practical::parse(Subject::Beasts, Practical::Herbology.line(PracticalStep::Start)), None);
        assert_eq!(Practical::of(Subject::Herbology).map(Practical::station), Some(StationKind::Potting));
        for s in PracticalStep::ALL {
            assert_eq!(Practical::parse(Subject::Potions, Practical::Potions.line(s)), Some((Practical::Potions, s)));
        }
        assert_eq!(Practical::of(Subject::Potions).map(Practical::station), Some(StationKind::Brewing));
        assert_eq!(Practical::parse(Subject::Potions, "Practical: brew the lesson's potion at a potion station"), None, "the server's stub");
    }

    /// The class potion is the Year's taught recipe (HL ids), the latest earlier one in a Year without Potions.
    #[test]
    fn class_potions_follow_the_years() {
        assert_eq!(class_potion(1, 3), "WoundCleaning");
        assert_eq!(class_potion(2, 0), "WoundCleaning");
        assert_eq!((class_potion(3, 0), class_potion(3, 1)), ("Edurus", "Maxima"));
        assert_eq!(class_potion(5, 9), "AMFillPotion");
        assert_eq!(class_potion(9, 0), "AutoDamagePotion");
        assert_eq!(class_item(Practical::Potions, 6, 0), "InvisibilityPotion");
        assert_eq!(class_item(Practical::Herbology, 1, 0), "Dittany_Seed");
        // Every Year's potion is one the Potions curriculum teaches by then.
        for y in 1..=7u8 {
            for s in 0..2 {
                let p = class_potion(y, s);
                let key = match p { "WoundCleaning" => "Recipe:Wiggenweld", "AMFillPotion" => "Recipe:Focus", "InvisibilityPotion" => "Recipe:Invisibility", "AutoDamagePotion" => "Recipe:Thunderbrew", p => if p == "Edurus" { "Recipe:Edurus" } else { "Recipe:Maxima" } };
                assert!((1..=y).any(|yy| super::super::teaches(Subject::Potions, yy).contains(&key)), "Y{y} {p}");
            }
        }
    }

    #[test]
    fn class_seeds_follow_the_years() {
        assert_eq!(class_seed(1, 7), "Dittany_Seed");
        assert_eq!(class_seed(0, 0), "Dittany_Seed");
        assert_eq!(class_seed(2, 1), "Mallowsweet_Seed");
        assert_eq!(class_seed(4, 0), "Mandrake_Seed");
        assert_eq!(class_seed(9, 3), "VenomousTentacula_Seed");
    }
}
