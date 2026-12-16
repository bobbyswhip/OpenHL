//! Families and attributes (docs/design/bloodlines.md).
//!
//! A character is "<first name> <family>". The family is one of [`FAMILIES`]; it gives the surname and
//! [`FAMILY_POINTS`] attribute points, spread differently per family and the same total for all. A character
//! earns more points by levelling ([`earned`]) and spends them where they like. Every point is worth the same
//! [`PCT_PER_POINT`] in its field, and an attribute stops at [`ATTR_CAP`] points, so the best build is about
//! 10 % ahead in two fields and no family is ahead overall.
//!
//! A family's id is its place in [`FAMILIES`] plus one and is stored with characters: add families at the
//! end, never reorder or remove.

use serde::{Deserialize, Serialize};

/// The fields a point can go into. The order is stored (`[u8; ATTRS]`): add at the end only.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Attr {
    /// Damage of damage spells and curses.
    DarkArts,
    /// Less damage taken from spells and blows.
    Defence,
    /// Damage of every other spell but control spells (basic casts, force, utility, ancient magic).
    Charms,
    /// Control spells (Levioso, Glacius, Arresto Momentum, the Transformation) are ready again sooner.
    Transfiguration,
    /// A chance of one bottle more from a brew.
    Potions,
    /// A chance of one more from a plant's harvest.
    Herbology,
    /// A chance of one by-product more from a beast.
    Creatures,
    /// Broom speed.
    Flying,
    /// Knowledge from lessons and combat experience.
    Scholarship,
}

pub const ATTRS: usize = 9;

impl Attr {
    pub const ALL: [Attr; ATTRS] = [Attr::DarkArts, Attr::Defence, Attr::Charms, Attr::Transfiguration, Attr::Potions, Attr::Herbology, Attr::Creatures, Attr::Flying, Attr::Scholarship];

    pub fn name(self) -> &'static str {
        match self {
            Attr::DarkArts => "Dark Arts",
            Attr::Defence => "Defence",
            Attr::Charms => "Charms",
            Attr::Transfiguration => "Transfiguration",
            Attr::Potions => "Potions",
            Attr::Herbology => "Herbology",
            Attr::Creatures => "Magical Creatures",
            Attr::Flying => "Flying",
            Attr::Scholarship => "Scholarship",
        }
    }

    /// What the attribute's percentage is of ("4 % <this>").
    pub fn effect(self) -> &'static str {
        match self {
            Attr::DarkArts => "damage with curses and damage spells",
            Attr::Defence => "less damage taken",
            Attr::Charms => "damage with basic casts and force spells",
            Attr::Transfiguration => "shorter cooldown on control spells",
            Attr::Potions => "chance of an extra bottle from a brew",
            Attr::Herbology => "chance of an extra harvest from a plant",
            Attr::Creatures => "chance of an extra by-product from a beast",
            Attr::Flying => "broom speed",
            Attr::Scholarship => "Knowledge and experience gained",
        }
    }

    /// The two-letter code used in [`FAMILIES`].
    fn code(self) -> &'static str {
        ["da", "de", "ch", "tr", "po", "he", "cr", "fl", "sc"][self as usize]
    }
}

/// The attribute that raises `spell`'s damage (`None`: control spells, whose attribute shortens their cooldown).
pub fn damage_attr(spell: crate::combat::Spell) -> Option<Attr> {
    use crate::combat::SpellCategory::*;
    match crate::combat::category(spell) {
        Damage | Unforgivable => Some(Attr::DarkArts),
        Control => None,
        Essential | Force | Ancient | Utility => Some(Attr::Charms),
    }
}

/// Points a family gives.
pub const FAMILY_POINTS: u8 = 10;
/// Most points one attribute can hold (family and spent together).
pub const ATTR_CAP: u8 = 20;
/// What one point is worth, in percent.
pub const PCT_PER_POINT: f32 = 0.5;

/// Points earned by levelling: one every second Combat Level and one for each school Year finished.
pub fn earned(combat_level: u8, year: u8) -> u8 {
    combat_level.saturating_sub(1) / 2 + year.saturating_sub(1).min(7)
}

/// A character's points: the family's and the ones they spent.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Sheet {
    pub family: u8,
    pub spent: [u8; ATTRS],
}

impl Sheet {
    pub fn points(&self, a: Attr) -> u8 {
        let base = family(self.family).map_or(0, |f| f.spread[a as usize]);
        (base + self.spent[a as usize]).min(ATTR_CAP)
    }

    /// The bonus in `a`, in percent.
    pub fn pct(&self, a: Attr) -> f32 {
        self.points(a) as f32 * PCT_PER_POINT
    }

    /// `1 + bonus`: what a gain or a hit in `a` is multiplied by.
    pub fn mul(&self, a: Attr) -> f32 {
        1.0 + self.pct(a) / 100.0
    }

    pub fn spent_total(&self) -> u16 {
        self.spent.iter().map(|&p| p as u16).sum()
    }

    /// Points still to spend at this level and Year.
    pub fn free(&self, combat_level: u8, year: u8) -> u8 {
        (earned(combat_level, year) as u16).saturating_sub(self.spent_total()) as u8
    }

    /// Spends one point in `a`.
    pub fn spend(&mut self, a: Attr, combat_level: u8, year: u8) -> Result<(), &'static str> {
        if self.free(combat_level, year) == 0 {
            return Err("No points to spend.");
        }
        if self.points(a) >= ATTR_CAP {
            return Err("That attribute is full.");
        }
        self.spent[a as usize] += 1;
        Ok(())
    }

    /// Stored points made legal again (a hand-edited save, a changed table): nothing over the cap or the earned total.
    pub fn clamped(mut self, combat_level: u8, year: u8) -> Self {
        let mut left = earned(combat_level, year) as u16;
        for a in Attr::ALL {
            let i = a as usize;
            let base = family(self.family).map_or(0, |f| f.spread[i]);
            let p = (self.spent[i] as u16).min(ATTR_CAP.saturating_sub(base) as u16).min(left);
            self.spent[i] = p as u8;
            left -= p;
        }
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Family {
    /// 1-based, stored.
    pub id: u8,
    pub name: &'static str,
    pub spread: [u8; ATTRS],
}

impl Family {
    /// "Dark Arts 6, Defence 2, Scholarship 2", strongest first.
    pub fn summary(&self) -> String {
        let mut v: Vec<(Attr, u8)> = Attr::ALL.into_iter().map(|a| (a, self.spread[a as usize])).filter(|&(_, p)| p > 0).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        v.iter().map(|(a, p)| format!("{} {p}", a.name())).collect::<Vec<_>>().join(", ")
    }
}

/// Every family: its surname and where its ten points go (`da` Dark Arts, `de` Defence, `ch` Charms,
/// `tr` Transfiguration, `po` Potions, `he` Herbology, `cr` Magical Creatures, `fl` Flying, `sc` Scholarship).
/// Add at the end only.
const TABLE: &[(&str, &str)] = &[
    ("Abbott", "he5 ch3 de2"),
    ("Avery", "da6 de2 sc2"),
    ("Black", "da5 tr3 sc2"),
    ("Bulstrode", "cr5 de3 da2"),
    ("Burke", "da4 tr4 sc2"),
    ("Carrow", "da7 de3"),
    ("Crouch", "de5 sc3 ch2"),
    ("Fawley", "ch5 sc3 he2"),
    ("Flint", "fl6 de2 da2"),
    ("Gaunt", "da6 cr4"),
    ("Greengrass", "ch4 po3 he3"),
    ("Lestrange", "da7 ch3"),
    ("Longbottom", "he6 de4"),
    ("Macmillan", "sc5 de3 ch2"),
    ("Malfoy", "da5 po3 sc2"),
    ("Nott", "da4 sc4 tr2"),
    ("Ollivander", "ch5 tr3 sc2"),
    ("Parkinson", "ch5 da3 po2"),
    ("Prewett", "de5 ch5"),
    ("Rosier", "da6 tr2 po2"),
    ("Rowle", "da6 de4"),
    ("Selwyn", "ch4 tr4 da2"),
    ("Shacklebolt", "de7 ch3"),
    ("Shafiq", "ch4 sc4 tr2"),
    ("Slughorn", "po7 sc3"),
    ("Travers", "da6 fl2 de2"),
    ("Weasley", "ch4 fl3 tr3"),
    ("Yaxley", "da5 sc3 de2"),
    ("Potter", "de4 fl4 po2"),
    ("Dumbledore", "tr5 ch3 sc2"),
    ("Peverell", "tr4 da3 de3"),
    ("Lovegood", "cr5 sc3 ch2"),
    ("Diggory", "de4 cr3 fl3"),
    ("Bones", "de6 sc4"),
    ("Scamander", "cr7 he3"),
    ("Lupin", "de6 cr2 sc2"),
    ("Tonks", "tr5 de3 ch2"),
    ("McGonagall", "tr7 de3"),
    ("Prince", "po6 da4"),
    ("Moody", "de7 da3"),
    ("Scrimgeour", "de5 ch3 sc2"),
    ("Fudge", "sc5 ch5"),
    ("Umbridge", "da3 ch4 sc3"),
    ("Bagshot", "sc8 ch2"),
    ("Bagman", "fl6 ch2 de2"),
    ("Belby", "po6 cr2 sc2"),
    ("Boot", "sc4 ch4 de2"),
    ("Brown", "ch4 cr3 sc3"),
    ("Chang", "fl5 ch3 sc2"),
    ("Clearwater", "sc5 ch3 de2"),
    ("Corner", "sc4 ch3 po3"),
    ("Davies", "fl5 sc3 ch2"),
    ("Diggle", "ch6 tr2 de2"),
    ("Doge", "sc6 de2 ch2"),
    ("Edgecombe", "sc4 tr3 ch3"),
    ("Finnigan", "ch4 da3 de3"),
    ("Fletcher", "tr4 po3 ch3"),
    ("Fortescue", "sc5 po3 ch2"),
    ("Goldstein", "sc4 de4 ch2"),
    ("Goyle", "da5 de5"),
    ("Crabbe", "da6 de2 cr2"),
    ("Higgs", "fl6 da2 sc2"),
    ("Hooch", "fl8 de2"),
    ("Jordan", "ch4 cr3 fl3"),
    ("Jorkins", "sc5 tr3 he2"),
    ("Kettleburn", "cr8 de2"),
    ("Macnair", "da4 cr4 de2"),
    ("Marchbanks", "sc6 ch2 tr2"),
    ("McKinnon", "de5 ch3 fl2"),
    ("McLaggen", "fl4 de4 cr2"),
    ("Meadowes", "de5 ch3 he2"),
    ("Montague", "fl5 da3 de2"),
    ("Mulciber", "da6 ch4"),
    ("Patil", "ch4 sc3 tr3"),
    ("Podmore", "de5 tr3 he2"),
    ("Pomfrey", "po5 he3 de2"),
    ("Pucey", "fl5 ch3 da2"),
    ("Quirrell", "sc4 da3 cr3"),
    ("Robins", "fl5 he3 ch2"),
    ("Rookwood", "da4 sc4 de2"),
    ("Runcorn", "da3 de4 sc3"),
    ("Sinistra", "sc7 tr3"),
    ("Smith", "ch3 de3 he2 sc2"),
    ("Spinnet", "fl6 ch4"),
    ("Sprout", "he8 cr2"),
    ("Thicknesse", "sc4 da3 ch3"),
    ("Trelawney", "sc6 po2 tr2"),
    ("Vance", "de5 ch5"),
    ("Vane", "po5 ch3 fl2"),
    ("Warrington", "fl4 da3 de3"),
    ("Wood", "fl7 de3"),
    ("Zabini", "po4 ch3 da3"),
    ("Dolohov", "da7 de3"),
    ("Karkaroff", "da5 sc3 tr2"),
    ("Krum", "fl6 da2 de2"),
    ("Delacour", "ch6 cr2 fl2"),
    ("Flamel", "po5 tr5"),
    ("Gamp", "tr6 sc4"),
    ("Sayre", "ch4 he3 cr3"),
    ("Urquart", "fl4 da3 tr3"),
    ("Kama", "de4 da3 sc3"),
    ("Tugwood", "po5 ch5"),
    ("Flitwick", "ch8 de2"),
    ("Grubbly-Plank", "cr6 he4"),
    ("Lockhart", "ch5 sc3 fl2"),
    ("Pettigrew", "tr5 cr3 da2"),
    ("Vector", "sc8 tr2"),
    ("Burbage", "sc5 he3 ch2"),
    ("Binns", "sc8 de2"),
    ("Babbling", "sc6 tr4"),
    ("Bletchley", "fl4 de4 da2"),
    ("Derrick", "fl4 da4 de2"),
    ("Bole", "fl4 da3 cr3"),
    ("Cadwallader", "fl5 he3 de2"),
    ("Capper", "ch4 he4 fl2"),
    ("Carmichael", "sc5 po3 fl2"),
    ("Coote", "fl5 de3 cr2"),
    ("Peakes", "fl5 de3 ch2"),
    ("Harper", "fl5 da3 sc2"),
    ("Vaisey", "fl5 po3 da2"),
    ("Stebbins", "he4 ch3 fl3"),
    ("Summerby", "fl4 he4 ch2"),
    ("Fenwick", "de5 po3 sc2"),
    ("Dearborn", "de5 tr3 cr2"),
    ("Bobbin", "po7 he3"),
    ("Borgin", "da4 tr3 po3"),
    ("Twycross", "tr6 sc2 fl2"),
    ("Ogden", "sc4 de3 po3"),
    ("Proudfoot", "de6 fl2 ch2"),
    ("Savage", "de6 da2 cr2"),
    ("Dawlish", "de5 sc3 da2"),
    ("Robards", "de6 sc2 tr2"),
    ("Williamson", "de5 ch3 po2"),
    ("Gibbon", "da5 fl3 cr2"),
    ("Jugson", "da5 tr3 de2"),
    ("Wilkes", "da5 po3 fl2"),
    ("Greyback", "cr5 da5"),
    ("Fawcett", "ch4 he3 sc3"),
    ("Stimpson", "sc4 po4 ch2"),
    ("Towler", "ch4 po3 de3"),
    ("Midgen", "po4 he4 ch2"),
    ("Entwhistle", "sc4 he3 cr3"),
    ("Turpin", "sc4 tr4 ch2"),
    ("Macdonald", "de4 he3 ch3"),
    ("Branstone", "he5 po3 de2"),
    ("Cauldwell", "po5 he5"),
    ("Whitby", "he4 cr4 ch2"),
    ("Zeller", "he4 sc4 po2"),
    ("Madley", "he5 ch3 cr2"),
    ("Quirke", "sc5 tr3 po2"),
    ("Pritchard", "da3 po4 tr3"),
    ("Baddock", "da4 fl3 po3"),
    ("Ackerley", "sc5 cr3 fl2"),
    ("Dobbs", "ch3 cr4 he3"),
    ("Frobisher", "ch5 fl3 de2"),
    ("Abercrombie", "de4 ch4 he2"),
    ("Hopkirk", "sc5 ch3 tr2"),
    ("Cattermole", "tr4 he3 sc3"),
    ("Cresswell", "sc4 cr4 ch2"),
    ("Mockridge", "cr4 sc4 de2"),
    ("Perkins", "tr4 sc4 he2"),
    ("Peasegood", "ch5 tr3 de2"),
    ("Wimple", "tr5 ch3 po2"),
    ("Croaker", "sc5 tr3 da2"),
    ("Bode", "sc5 de3 da2"),
    ("Smethwyck", "po5 de3 cr2"),
    ("Pye", "po4 he4 sc2"),
    ("Strout", "po5 he3 ch2"),
    ("Derwent", "po4 de4 sc2"),
    ("Dippet", "sc5 tr3 de2"),
    ("Trimble", "de4 sc4 da2"),
    ("Zonko", "ch5 po3 tr2"),
    ("Gregorovitch", "tr5 ch3 da2"),
    ("Poliakoff", "da4 fl3 he3"),
    ("Bell", "fl5 ch3 de2"),
    ("Johnson", "fl5 de3 tr2"),
    ("Oakby", "tr4 he4 cr2"),
    ("Jigger", "po6 da2 sc2"),
    ("Spore", "he7 po3"),
    ("Switch", "tr7 ch3"),
    ("Goshawk", "ch7 sc3"),
    ("Waffling", "sc6 ch4"),
    ("Trimble-Hart", "de4 cr3 fl3"),
    ("Wenlock", "sc7 po3"),
    ("Wildsmith", "fl4 tr4 po2"),
    ("Wagtail", "cr5 fl3 he2"),
    ("Whisp", "fl6 sc4"),
    ("Viridian", "da4 sc4 ch2"),
    ("Tuft", "sc4 ch4 de2"),
    ("Stump", "cr5 sc3 de2"),
    ("Spavin", "po4 sc4 de2"),
    ("Rackharrow", "po4 da4 de2"),
    ("Pilliwickle", "de5 sc5"),
    ("Oldridge", "po6 he4"),
    ("Mopsus", "sc6 cr2 he2"),
    ("Max", "cr4 fl4 de2"),
    ("Lufkin", "sc5 de5"),
    ("Leach", "sc4 de3 he3"),
    ("Jenkins", "de4 sc4 ch2"),
    ("Hipworth", "po7 de3"),
    ("Hengist", "tr4 de4 ch2"),
    ("Gudgeon", "fl5 cr3 he2"),
    ("Flume", "po5 ch3 he2"),
    ("Dagworth", "po8 sc2"),
    ("Clagg", "cr5 de3 tr2"),
    ("Chittock", "fl5 ch3 sc2"),
    ("Brand", "fl5 de3 tr2"),
    ("Beery", "he6 ch2 sc2"),
    ("Bagnold", "sc5 de3 tr2"),
    ("Aubrey", "ch4 tr3 fl3"),
];

fn parse(spec: &str) -> [u8; ATTRS] {
    let mut out = [0; ATTRS];
    for part in spec.split_whitespace() {
        let (code, n) = part.split_at(2);
        if let Some(a) = Attr::ALL.into_iter().find(|a| a.code() == code) {
            out[a as usize] = n.parse().unwrap_or(0);
        }
    }
    out
}

/// Every family, in id order.
pub static FAMILIES: std::sync::LazyLock<Vec<Family>> =
    std::sync::LazyLock::new(|| TABLE.iter().enumerate().map(|(i, (name, spec))| Family { id: i as u8 + 1, name, spread: parse(spec) }).collect());

pub fn family(id: u8) -> Option<&'static Family> {
    FAMILIES.get((id as usize).checked_sub(1)?)
}

pub fn family_named(name: &str) -> Option<&'static Family> {
    FAMILIES.iter().find(|f| f.name.eq_ignore_ascii_case(name))
}

/// The families in the order a player picks from: by name.
pub fn by_name() -> Vec<&'static Family> {
    let mut v: Vec<_> = FAMILIES.iter().collect();
    v.sort_by_key(|f| f.name);
    v
}

/// A first name as it is kept: 2 to 12 letters (also `'` and `-` inside), the first one a capital.
pub fn first_name(typed: &str) -> Result<String, String> {
    let t = typed.trim();
    let len = t.chars().count();
    if !(2..=12).contains(&len) {
        return Err("First names are 2 to 12 letters.".into());
    }
    let inner_ok = t.chars().all(|c| c.is_alphabetic() || matches!(c, '\'' | '-'));
    let ends_ok = t.chars().next().is_some_and(char::is_alphabetic) && t.chars().last().is_some_and(char::is_alphabetic);
    if !inner_ok || !ends_ok {
        return Err("First names use letters only.".into());
    }
    let mut c = t.chars();
    let head: String = c.next().into_iter().flat_map(char::to_uppercase).collect();
    Ok(head + c.as_str())
}

/// "<first> <family>", checked: the name a character of that family carries.
pub fn full_name(first: &str, family_id: u8) -> Result<String, String> {
    let f = family(family_id).ok_or("Choose a family.")?;
    let first = first_name(first)?;
    if canon(&first, f) {
        return Err(format!("{first} {} is already someone's story. Choose another first name.", f.name));
    }
    crate::account::valid_character_name(&format!("{first} {}", f.name))
}

/// The first name and family of a character name, when it is one [`full_name`] makes.
pub fn split(name: &str) -> Option<(&str, &'static Family)> {
    let (first, last) = name.trim().rsplit_once(' ')?;
    let f = family_named(last)?;
    (first_name(first).as_deref() == Ok(first)).then_some((first, f))
}

/// The family id a character name carries (0: none).
pub fn family_of(name: &str) -> u8 {
    split(name).map_or(0, |(_, f)| f.id)
}

/// Lowercase ASCII letters of a first name (accents kept as they are).
fn fold(first: &str) -> String {
    first.chars().filter(|c| c.is_alphabetic()).flat_map(char::to_lowercase).collect()
}

/// The first names of the stories' own characters, per family: nobody plays them.
const CANON: &[(&str, &str)] = &[
    ("Abbott", "hannah"),
    ("Babbling", "bathsheda"),
    ("Bagman", "ludo ludovic otto"),
    ("Bagnold", "millicent"),
    ("Bagshot", "bathilda"),
    ("Belby", "marcus damocles flavius"),
    ("Bell", "katie"),
    ("Binns", "cuthbert"),
    ("Black", "sirius regulus bellatrix narcissa andromeda orion walburga phineas cygnus arcturus alphard druella pollux cassiopeia dorea cedrella callidora charis lucretia elladora isla lycoris marius belvina"),
    ("Bletchley", "miles kevin"),
    ("Bode", "broderick"),
    ("Bones", "susan amelia edgar"),
    ("Boot", "terry"),
    ("Brown", "lavender"),
    ("Bulstrode", "millicent violetta"),
    ("Burbage", "charity"),
    ("Burke", "caractacus herbert belvina"),
    ("Carrow", "alecto amycus flora hestia"),
    ("Cattermole", "reginald reg mary"),
    ("Chang", "cho"),
    ("Clearwater", "penelope"),
    ("Coote", "ritchie"),
    ("Corner", "michael"),
    ("Crabbe", "vincent irma"),
    ("Cresswell", "dirk"),
    ("Croaker", "saul"),
    ("Crouch", "barty bartemius bartholomew caspar charis"),
    ("Davies", "roger"),
    ("Dawlish", "john"),
    ("Delacour", "fleur gabrielle apolline"),
    ("Derwent", "dilys"),
    ("Diggle", "dedalus"),
    ("Diggory", "cedric amos eldritch"),
    ("Dippet", "armando"),
    ("Doge", "elphias"),
    ("Dolohov", "antonin"),
    ("Dumbledore", "albus aberforth ariana percival kendra aurelius honoria"),
    ("Edgecombe", "marietta"),
    ("Fawley", "hector"),
    ("Finnigan", "seamus"),
    ("Flamel", "nicolas nicholas perenelle"),
    ("Fletcher", "mundungus"),
    ("Flint", "marcus ursula josephina"),
    ("Flitwick", "filius"),
    ("Fortescue", "florean dexter"),
    ("Fudge", "cornelius rufus"),
    ("Gamp", "ulick hesper"),
    ("Gaunt", "marvolo morfin merope corvinus ominis gormlaith rionach"),
    ("Goldstein", "anthony tina porpentina queenie"),
    ("Goyle", "gregory"),
    ("Greengrass", "daphne astoria"),
    ("Gregorovitch", "mykew"),
    ("Greyback", "fenrir"),
    ("Grubbly-Plank", "wilhelmina"),
    ("Higgs", "terence"),
    ("Hooch", "rolanda"),
    ("Hopkirk", "mafalda"),
    ("Johnson", "angelina"),
    ("Jordan", "lee"),
    ("Jorkins", "bertha"),
    ("Kama", "yusuf"),
    ("Karkaroff", "igor"),
    ("Kettleburn", "silvanus"),
    ("Krum", "viktor victor"),
    ("Lestrange", "bellatrix rodolphus rabastan leta corvus"),
    ("Lockhart", "gilderoy"),
    ("Longbottom", "neville frank alice augusta algie enid harfang callidora"),
    ("Lovegood", "luna xenophilius pandora"),
    ("Lupin", "remus teddy edward ted lyall hope nymphadora"),
    ("Macmillan", "ernie ernest melania"),
    ("Macnair", "walden"),
    ("Malfoy", "draco lucius narcissa scorpius abraxas astoria armand brutus nicholas septimus"),
    ("Marchbanks", "griselda"),
    ("McGonagall", "minerva robert malcolm isobel"),
    ("McKinnon", "marlene"),
    ("McLaggen", "cormac tiberius"),
    ("Meadowes", "dorcas"),
    ("Montague", "graham"),
    ("Moody", "alastor"),
    ("Nott", "theodore cantankerus"),
    ("Ogden", "bob tiberius"),
    ("Ollivander", "garrick gervaise geraint gerbold"),
    ("Parkinson", "pansy perseus"),
    ("Patil", "parvati padma"),
    ("Peakes", "jimmy"),
    ("Pettigrew", "peter"),
    ("Peverell", "antioch cadmus ignotus iolanthe"),
    ("Podmore", "sturgis"),
    ("Pomfrey", "poppy"),
    ("Potter", "harry james lily albus ginny ginevra fleamont euphemia charlus henry hardwin linfred ralston"),
    ("Prewett", "molly gideon fabian ignatius lucretia muriel"),
    ("Prince", "eileen severus"),
    ("Pucey", "adrian"),
    ("Pye", "augustus"),
    ("Quirrell", "quirinus"),
    ("Robards", "gawain"),
    ("Robins", "demelza"),
    ("Rookwood", "augustus victor"),
    ("Rosier", "evan druella vinda felix"),
    ("Rowle", "thorfinn damocles"),
    ("Runcorn", "albert"),
    ("Sayre", "isolt"),
    ("Scamander", "newt newton theseus rolf lorcan lysander porpentina luna"),
    ("Scrimgeour", "rufus brutus"),
    ("Shacklebolt", "kingsley"),
    ("Sinistra", "aurora"),
    ("Slughorn", "horace"),
    ("Smethwyck", "hippocrates"),
    ("Smith", "zacharias hepzibah"),
    ("Spinnet", "alicia"),
    ("Sprout", "pomona"),
    ("Strout", "miriam"),
    ("Thicknesse", "pius"),
    ("Tonks", "nymphadora ted edward andromeda"),
    ("Travers", "torquil"),
    ("Trelawney", "sybill sybil cassandra"),
    ("Tugwood", "sacharissa"),
    ("Twycross", "wilkie"),
    ("Umbridge", "dolores orford"),
    ("Vance", "emmeline"),
    ("Vane", "romilda"),
    ("Vector", "septima"),
    ("Warrington", "cassius"),
    ("Weasley", "ron ronald fred frederick george ginny ginevra percy bill william charlie charles arthur molly hugo rose victoire dominique louis lucy roxanne septimus bilius cedrella fleur audrey angelina hermione"),
    ("Wood", "oliver"),
    ("Yaxley", "corban lysandra"),
    ("Zabini", "blaise"),
];

/// `first` in `family` is one of the stories' own characters.
pub fn canon(first: &str, family: &Family) -> bool {
    canon_folded(&fold(first), family)
}

/// As [`canon`], for a first name already reduced to lowercase letters (the server reads look-alike
/// letters and digits as the letters they stand for first).
pub fn canon_folded(first: &str, family: &Family) -> bool {
    CANON.iter().any(|(f, names)| *f == family.name && names.split(' ').any(|n| n == first))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_family_gets_the_same_points() {
        let mut seen = std::collections::HashSet::new();
        assert!(FAMILIES.len() >= 150 && FAMILIES.len() < 256);
        for f in FAMILIES.iter() {
            assert_eq!(f.spread.iter().sum::<u8>(), FAMILY_POINTS, "{}", f.name);
            assert!(seen.insert(f.name.to_lowercase()), "{} twice", f.name);
            assert_eq!(first_name("Ab").map(|a| crate::account::valid_character_name(&format!("{a}{} {}", "c".repeat(8), f.name)).is_ok()), Ok(true), "{}: a 10-letter first name fits", f.name);
            assert_eq!(family(f.id), Some(f));
        }
        for (name, _) in CANON {
            assert!(family_named(name).is_some(), "{name} is not a family");
        }
        // Ids are stored: the first and a later one stay where they are.
        assert_eq!((family(1).unwrap().name, family(27).unwrap().name, family(29).unwrap().name), ("Abbott", "Weasley", "Potter"));
    }

    #[test]
    fn names() {
        let potter = family_named("potter").unwrap().id;
        assert_eq!(full_name(" mira ", potter).as_deref(), Ok("Mira Potter"));
        assert_eq!(full_name("Anne-Marie", potter).as_deref(), Ok("Anne-Marie Potter"));
        assert!(full_name("Harry", potter).is_err(), "a story's character");
        assert!(full_name("HARRY", potter).is_err());
        assert!(full_name("Harry", family_named("Wood").unwrap().id).is_ok(), "only with their own family");
        for bad in ["A", "Thirteenchars", "Two Words", "Ada9", "_Ada", "-Ada", "Ada-", ""] {
            assert!(full_name(bad, potter).is_err(), "{bad:?}");
        }
        assert!(full_name("Mira", 0).is_err() && full_name("Mira", 255).is_err());
        assert_eq!(split("Mira Potter").map(|(f, fam)| (f, fam.name)), Some(("Mira", "Potter")));
        assert_eq!(split("Mira Grubbly-Plank").map(|(_, fam)| fam.name), Some("Grubbly-Plank"));
        assert_eq!((family_of("Mira Potter"), family_of("Player"), family_of("mira Potter"), family_of("Mira  Potter"), family_of("Mira Nobody")), (potter, 0, 0, 0, 0));
    }

    #[test]
    fn points() {
        let mut s = Sheet { family: family_named("Carrow").unwrap().id, spent: [0; ATTRS] };
        assert_eq!((s.points(Attr::DarkArts), s.pct(Attr::DarkArts), s.mul(Attr::Flying)), (7, 3.5, 1.0));
        assert_eq!((earned(1, 1), earned(2, 1), earned(3, 1), earned(50, 8)), (0, 0, 1, 31));
        assert!(s.spend(Attr::Flying, 1, 1).is_err(), "nothing earned yet");
        for _ in 0..13 {
            s.spend(Attr::DarkArts, 50, 8).unwrap();
        }
        assert_eq!(s.points(Attr::DarkArts), ATTR_CAP);
        assert!(s.spend(Attr::DarkArts, 50, 8).is_err(), "full");
        assert_eq!(s.free(50, 8), 18);
        // The most any build has in one field: 10 %.
        assert!((s.mul(Attr::DarkArts) - 1.1).abs() < 1e-6);
        let wild = Sheet { family: s.family, spent: [200; ATTRS] }.clamped(50, 8);
        assert_eq!((wild.spent_total(), wild.points(Attr::DarkArts)), (31, ATTR_CAP));
        assert_eq!(Sheet { family: 0, spent: [3; ATTRS] }.clamped(1, 1).spent_total(), 0);
    }
}
