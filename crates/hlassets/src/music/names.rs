//! Wwise short-id -> name recovery for the music graph: port of `tools/hlconv/src/MusicNames.cs`.
//! A Wwise id is the 32-bit FNV-1 hash of the lower-cased name, so hashing candidate strings and
//! keeping exact matches labels events, state groups/values, triggers and RTPCs. Candidates:
//! every path component of every file in the containers, identifier-like runs of the game
//! database file, a generic music vocabulary, then learned prefix/suffix/number combinations of
//! the first-pass hits. Names are hints (a 32-bit hash can collide), never ground truth.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Mutex;

use rayon::prelude::*;

/// FNV-1 continuing from `h` over `s`, ASCII letters lower-cased, other non-ASCII chars as UTF-8
/// (`MusicNames.Fnv`).
pub fn fnv_from(s: &str, mut h: u32) -> u32 {
    let mut buf = [0u8; 4];
    for ch in s.chars() {
        let c = ch.to_ascii_lowercase();
        if (c as u32) < 0x80 {
            h = h.wrapping_mul(16777619) ^ c as u32;
        } else {
            for &b in c.encode_utf8(&mut buf).as_bytes() {
                h = h.wrapping_mul(16777619) ^ u32::from(b);
            }
        }
    }
    h
}

pub fn fnv(s: &str) -> u32 {
    fnv_from(s, 2166136261)
}

/// Music vocabulary (Wwise/HL conventions) seeded alongside the game's own strings.
pub const GENERIC: &str = "Explore Exploration Combat Stealth Flying Flight Broom Mount Mounted Hippogriff Graphorn Highwing Onyx Menu Day Night \
DAY NIGHT Interior Exterior Intensity Low Med Medium High Castle Hogwarts Hogsmeade Forest Village Dungeon Ambient \
Tension Victory Boss Silence None Music State Region Area Zone Mission Quest Main Global Default Off On Stop Play Start \
End Intro Outro Loop Stinger Stingers Threat Danger Alert Suspicious Search Calm Idle Cinematic Cutscene Pause Paused \
Resume Duel Battle Fight Enemy Enemies Encounter Arena Puzzle Chest Vivarium Sanctuary Overland Grounds Lake Coast \
Mountain Highlands Valley Grassland Swamp Cave Ruins Camp Bandit Poacher Goblin Troll Dragon Spider Inferi Dark Action \
Travel Swim Swimming Water Weather Rain Storm Snow TimeOfDay Time Mood Layer Stem Theme Title Credits FrontEnd MainMenu \
Loading Map Inventory Class Lesson GreatHall CommonRoom Gryffindor Slytherin Ravenclaw Hufflepuff Tower Courtyard Bridge \
Hall Wing Owlery Greenhouse Quidditch Kitchen Transition Fade Mute Diegetic Proximity Close Near Far MAX MIN Valid \
Invalid Gameplay MusicState Music_State GameState Game_State PlayerState Player_State Avatar AvatarMount AvatarState \
Location Level Level_Cinematic Mission_Music CombatIntensity Combat_Intensity CombatState Combat_State ThreatLevel \
Threat_Level EnemyProximity EnemyType Enemy_Type BossPhase Boss_Phase Phase Stage SuppressStinger ForceCombatThreat \
Game Player Season Sub SubLocation Sub_Location Biome Conversation Credits Death Dead Victory Win Lose Success Fail \
Failure Complete Completed Reveal Discovery Discover Chase Escape Sneak Hidden Detected Disillusioned Disillusionment";

const SEED_PREFIXES: &[&str] = &[
    "Music_", "MX_", "Mus_", "State_", "Location_", "Loc_", "Biome_", "Hogwarts_", "HOG_", "HW_", "Hogsmeade_", "Overland_", "OL_", "SUB_", "M_", "Level_",
    "Mission_", "Combat_", "Explore_", "Stealth_", "Broom_", "Mount_", "Avatar", "Player_", "Music", "Loc1_", "Loc2_", "Loc3_", "Play_", "Stop_", "Set_",
];

const SEED_SUFFIXES: &[&str] = &[
    "_State", "_Music", "_Explore", "_Combat", "_Stealth", "_Dungeon", "_Day", "_Night", "_Flight", "_Flying", "_Mission", "_Location", "_Region", "_Area",
    "_Interior", "_Exterior", "_Play", "_Stop", "_Start", "_End", "_Loop", "_Stinger",
];

/// .NET `char.IsWhiteSpace` for the chars that can occur here.
fn is_ws(c: char) -> bool {
    c.is_whitespace() || c == '\u{85}' || c == '\u{a0}'
}

fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// The candidate dictionary (`MusicNames.Dictionary`): an insertion-ordered set of strings, plus
/// how many each source contributed.
#[derive(Default)]
pub struct Dictionary {
    pub words: Vec<String>,
    seen: HashSet<String>,
    /// (source, new words), in first-use order.
    pub source_counts: Vec<(String, usize)>,
}

impl Dictionary {
    fn push(&mut self, w: &str, source: &str) {
        if self.seen.contains(w) {
            return;
        }
        self.seen.insert(w.to_owned());
        self.words.push(w.to_owned());
        match self.source_counts.iter_mut().find(|s| s.0 == source) {
            Some(s) => s.1 += 1,
            None => self.source_counts.push((source.to_owned(), 1)),
        }
    }

    pub fn add(&mut self, s: &str, source: &str) {
        if s.chars().all(is_ws) || utf16_len(s) > 96 {
            return;
        }
        self.push(s, source);
        // Regex.Split(s, "[_\s\-\.]+"), empty pieces dropped.
        for t in s.split(|c: char| c == '_' || c == '-' || c == '.' || is_ws(c)) {
            if !t.is_empty() {
                self.push(t, source);
            }
        }
    }

    /// Every path component (up to its first dot) of every file path.
    pub fn add_paths<'a>(&mut self, paths: impl IntoIterator<Item = &'a str>) {
        for p in paths {
            for comp in p.split('/') {
                let c = match comp.find('.') {
                    Some(d) if d > 0 => &comp[..d],
                    _ => comp,
                };
                self.add(c, "pak paths");
            }
        }
    }

    /// Identifier-like runs (`[A-Za-z][A-Za-z0-9_ ]{2,63}`) of the raw database file, read as
    /// Latin-1 (every text cell, no SQLite reader needed).
    pub fn add_database(&mut self, bytes: &[u8]) {
        let class = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b' ';
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i].is_ascii_alphabetic() {
                let mut j = 0;
                while j < 63 && i + 1 + j < bytes.len() && class(bytes[i + 1 + j]) {
                    j += 1;
                }
                if j >= 2 {
                    // ASCII only, so this is valid UTF-8.
                    let m = std::str::from_utf8(&bytes[i..i + 1 + j]).unwrap();
                    self.add(m.trim_matches(is_ws), "game db");
                    i += 1 + j;
                    continue;
                }
            }
            i += 1;
        }
    }
}

#[derive(Default)]
pub struct Recovered {
    /// id -> name, in discovery order.
    pub names: HashMap<u32, String>,
    /// id -> "exact" (a whole dictionary string) or "combo" (affix/number combination).
    pub how: HashMap<u32, &'static str>,
    /// Other strings hashing to the same id (the chosen one is in `names`).
    pub alternates: HashMap<u32, Vec<String>>,
    pub candidates: i64,
    /// Random 32-bit collisions expected among the matches: candidates x targets / 2^32.
    pub expected_false: f64,
}

fn is_token(w: &str) -> bool {
    (2..=24).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// `\d+$` removed.
fn strip_trailing_digits(w: &str) -> &str {
    w.trim_end_matches(|c: char| c.is_ascii_digit())
}

fn title_score(s: &str) -> usize {
    let b = s.as_bytes();
    (0..b.len()).filter(|&i| b[i].is_ascii_uppercase() && (i == 0 || b[i - 1] == b'_')).count()
}

/// `MusicNames.Recover`: hash the dictionary against `targets`.
pub fn recover(dict: &Dictionary, targets: &HashSet<u32>, log: &mut dyn FnMut(String)) -> Recovered {
    let mut res = Recovered::default();
    // Insertion order of `found` matters for the number pass below (exact ones in discovery order).
    let mut order: Vec<u32> = vec![];
    let mut hashed: i64 = 0;
    let try_one = |res: &mut Recovered, order: &mut Vec<u32>, hashed: &mut i64, w: String, how: &'static str| -> usize {
        *hashed += 1;
        let h = fnv(&w);
        if !targets.contains(&h) || res.names.contains_key(&h) {
            return 0;
        }
        res.names.insert(h, w);
        res.how.insert(h, how);
        order.push(h);
        1
    };
    let mut n = 0;
    for w in &dict.words {
        let h = fnv(w);
        // Case variants of one name hash alike. hlconv kept whichever its (hash-ordered,
        // run-to-run unstable) file enumeration met first; here the pick is deterministic:
        // the Title_Case-most, then least-capitalised spelling ("Hogwarts" over "hogwarts"/"HOGWARTS").
        if let Some(cur) = res.names.get_mut(&h)
            && res.how[&h] == "exact"
            && cur.eq_ignore_ascii_case(w)
        {
            hashed += 1;
            let upper = |s: &str| s.bytes().filter(u8::is_ascii_uppercase).count();
            if (title_score(w), std::cmp::Reverse(upper(w))) > (title_score(cur), std::cmp::Reverse(upper(cur))) {
                *cur = w.clone();
            }
            continue;
        }
        n += try_one(&mut res, &mut order, &mut hashed, w.clone(), "exact");
    }
    log(format!("exact strings: {n} of {}", dict.words.len()));
    let words: Vec<&str> = dict.words.iter().map(String::as_str).filter(|w| is_token(w)).collect();
    for round in 0..2 {
        // Affixes are learned from exact hits only (a chance hit must not seed more guesses).
        let mut pre: HashMap<String, i64> = HashMap::new();
        let mut suf: HashMap<String, i64> = HashMap::new();
        for (h, w) in &res.names {
            if res.how[h] != "exact" {
                continue;
            }
            let parts: Vec<&str> = w.split('_').collect();
            for i in 1..parts.len() {
                let p = parts[..i].join("_") + "_";
                let s = "_".to_owned() + &parts[i..].join("_");
                if utf16_len(&p) <= 24 {
                    *pre.entry(p).or_insert(0) += 1;
                }
                if utf16_len(&s) <= 24 {
                    *suf.entry(s).or_insert(0) += 1;
                }
            }
        }
        for p in SEED_PREFIXES {
            *pre.entry((*p).to_owned()).or_insert(0) += 1000;
        }
        for s in SEED_SUFFIXES {
            *suf.entry((*s).to_owned()).or_insert(0) += 1000;
        }
        let top = |m: HashMap<String, i64>, k: usize| -> Vec<String> {
            let mut v: Vec<(String, i64)> = m.into_iter().filter(|kv| kv.1 >= 2).collect();
            v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            v.into_iter().take(k).map(|kv| kv.0).collect()
        };
        let prefixes = top(pre, 60);
        let suffixes = top(suf, 40);
        let cands: Mutex<HashMap<u32, BTreeSet<String>>> = Mutex::new(HashMap::new());
        let cand = |h: u32, s: String| {
            if res.names.contains_key(&h) {
                return;
            }
            cands.lock().unwrap().entry(h).or_default().insert(s);
        };
        prefixes.par_iter().for_each(|p| {
            let hp = fnv(p);
            for w in &words {
                let h = fnv_from(w, hp);
                if targets.contains(&h) {
                    cand(h, format!("{p}{w}"));
                }
            }
        });
        words.par_iter().for_each(|w| {
            let hw = fnv(w);
            for s in &suffixes {
                let h = fnv_from(s, hw);
                if targets.contains(&h) {
                    cand(h, format!("{w}{s}"));
                }
            }
        });
        let mut added = 0;
        let mut cands: Vec<(u32, BTreeSet<String>)> = cands.into_inner().unwrap().into_iter().collect();
        cands.sort_by_key(|c| c.0);
        for (h, set) in cands {
            // Prefer word-like strings: fewest digits, shortest, most Title_Case words, fewest
            // capitals, then ordinal.
            let best = set
                .iter()
                .min_by(|a, b| {
                    let digits = |s: &str| s.chars().filter(char::is_ascii_digit).count();
                    let upper = |s: &str| s.chars().filter(char::is_ascii_uppercase).count();
                    digits(a)
                        .cmp(&digits(b))
                        .then(utf16_len(a).cmp(&utf16_len(b)))
                        .then(title_score(b).cmp(&title_score(a)))
                        .then(upper(a).cmp(&upper(b)))
                        .then(a.cmp(b))
                })
                .unwrap()
                .clone();
            let mut alt: Vec<String> = vec![];
            for s in &set {
                if !s.eq_ignore_ascii_case(&best) && !alt.iter().any(|a| a.eq_ignore_ascii_case(s)) {
                    alt.push(s.clone());
                }
            }
            if !alt.is_empty() {
                res.alternates.insert(h, alt);
            }
            res.names.insert(h, best);
            res.how.insert(h, "combo");
            order.push(h);
            added += 1;
        }
        hashed += (prefixes.len() + suffixes.len()) as i64 * words.len() as i64;
        let exact: Vec<String> = order.iter().filter(|h| res.how[h] == "exact").map(|h| res.names[h].clone()).collect();
        for w in exact {
            let stem = strip_trailing_digits(&w).to_owned();
            let trimmed = stem.trim_end_matches('_').to_owned();
            for i in 0..=40 {
                added += try_one(&mut res, &mut order, &mut hashed, format!("{stem}{i}"), "combo");
                added += try_one(&mut res, &mut order, &mut hashed, format!("{stem}{i:02}"), "combo");
                added += try_one(&mut res, &mut order, &mut hashed, format!("{trimmed}_{i}"), "combo");
                added += try_one(&mut res, &mut order, &mut hashed, format!("{trimmed}_{i:02}"), "combo");
            }
        }
        log(format!("round {round}: +{added} ({} prefixes, {} suffixes x {} tokens)", prefixes.len(), suffixes.len(), words.len()));
    }
    res.candidates = hashed;
    res.expected_false = hashed as f64 * targets.len() as f64 / 4294967296.0;
    log(format!("{} named; {hashed} candidates hashed => ~{:.1} chance collisions expected", res.names.len(), res.expected_false));
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv_matches_wwise_ids() {
        // Ids from HL's music bank (music_names.json / music_graph.json).
        assert_eq!(fnv("Location"), 1176052424);
        assert_eq!(fnv("none"), 748895195);
        assert_eq!(fnv("NONE"), 748895195);
    }

    #[test]
    fn database_runs() {
        let mut d = Dictionary::default();
        d.add_database(b"\x00ab\x01Hello_World 1x\xffZZ9\x00q");
        assert_eq!(d.words, ["Hello_World 1x", "Hello", "World", "1x", "ZZ9"]);
    }
}
