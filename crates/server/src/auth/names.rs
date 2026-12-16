//! rc76 (launch audit A13, owner ruling 3): reserved account and character names.
//!
//! Nobody may register an account or create / rename a character whose name, once normalised, is a
//! staff word (`admin`, `moderator`, `gm`, `server`, `staff`, `owner`, `dev`, `support`, `openhl`, ...)
//! or the name of one of the school's professors or staff (read from HL's data at startup:
//! `school::SchoolData`, never written into source). Normalising lowercases, maps look-alike digits
//! and symbols (`0`→o, `1`→i, `3`→e, `4`→a, `5`→s, `7`→t, `@`→a, `$`→s), accented letters and
//! Cyrillic / Greek look-alikes (`Аdmin` with a Cyrillic А), drops everything that isn't a letter,
//! strips leading and trailing digits and `x` padding, and folds repeated letters.
//!
//! rc77: the long staff words also may not start or end a name (`admin123`, `TheModerator`); the short
//! ones that end or start ordinary names (`staff`: Gustaf, Falstaff, Stafford; `owner`: Downer;
//! `server`: Observer; `system`) only as the whole name or one of its words (`Staff_1`, `the_owner`,
//! `ServerBot`, `Server Bot`).
//!
//! The one exception: the account named `admin` (and its characters named `admin`), which older servers
//! made from their console. Admin rights come from `server.toml [permissions] admins` (default `["admin"]`).
//! `OPENHL_RESERVED_NAMES=0`: no reserved names (rc75).

use std::collections::HashSet;
use std::sync::RwLock;

/// Exact words (after normalising).
const EXACT: [&str; 5] = ["mod", "gm", "dev", "op", "root"];
/// Words that also may not start or end a name.
const WORDS: [&str; 11] = ["admin", "administrator", "moderator", "gamemaster", "developer", "support", "openhl", "professor", "headmaster", "headmistress", "caretaker"];
/// Words reserved as the whole name or one of its words only (they start or end ordinary names).
const WHOLE: [&str; 4] = ["staff", "owner", "server", "system"];

/// The admin account's name.
pub const ADMIN: &str = "admin";

static STAFF: RwLock<Option<HashSet<String>>> = RwLock::new(None);
/// rc77: staff (first name, surname), normalised: a name that starts with one and ends with the other
/// ("Phineas Nigellus Black") is theirs too.
static STAFF_PAIRS: RwLock<Vec<(String, String)>> = RwLock::new(Vec::new());

pub fn enabled() -> bool {
    shared::social::env_on("OPENHL_RESERVED_NAMES")
}

/// The school's staff names from HL's data (`school::SchoolPlugin` at startup).
pub fn set_staff(names: impl IntoIterator<Item = String>) {
    let mut set = HashSet::new();
    let mut pairs = vec![];
    let mut shown = vec![];
    for n in names {
        shown.push(n.clone());
        // With and without a title ("Professor Matilda Weasley", "Matilda Weasley").
        let bare = ["Professor ", "Headmaster ", "Headmistress ", "Madam ", "Mr ", "Mrs ", "Miss "].iter().fold(n.trim().to_owned(), |s, t| s.strip_prefix(t).map(str::to_owned).unwrap_or(s));
        // rc77: and as students call them ("Mr Moon", "Madam Kogawa"; "Professor ..." is a staff word already).
        let surname = bare.split_whitespace().last().unwrap_or("").to_owned();
        let called = ["Mr", "Mrs", "Madam"].map(|t| normalise(&format!("{t}{surname}")));
        for x in [normalise(&n), normalise(&bare)].into_iter().chain(called) {
            if x.len() >= 4 {
                set.insert(x);
            }
        }
        let w: Vec<&str> = bare.split_whitespace().collect();
        if let (Some(first), Some(last)) = (w.first(), w.last())
            && w.len() >= 2
        {
            let (f, l) = (normalise(first), normalise(last));
            if f.len() >= 3 && l.len() >= 3 {
                pairs.push((f, l));
            }
        }
    }
    shown.sort();
    shown.dedup();
    bevy::log::info!("auth: reserved staff names ({}): {}", shown.len(), shown.join(", "));
    if let Ok(mut s) = STAFF.write() {
        *s = Some(set);
    }
    if let Ok(mut p) = STAFF_PAIRS.write() {
        *p = pairs;
    }
}

/// One character as the ASCII letter it looks like (digits, symbols, accents, Cyrillic and Greek
/// look-alikes); anything else lowercased as it is.
fn look_alike(c: char) -> char {
    // Capitals first: a Greek or Cyrillic capital looks like a Latin capital its small letter doesn't.
    match c {
        'А' | 'Α' => return 'a',
        'В' | 'Β' => return 'b',
        'Е' | 'Ε' => return 'e',
        'Ζ' => return 'z',
        'Н' | 'Η' => return 'h',
        'І' | 'Ι' | 'Ӏ' => return 'i',
        'Ј' => return 'j',
        'К' | 'Κ' => return 'k',
        'М' | 'Μ' => return 'm',
        'Ν' => return 'n',
        'О' | 'Ο' => return 'o',
        'Р' | 'Ρ' => return 'p',
        'С' => return 'c',
        'Ѕ' => return 's',
        'Т' | 'Τ' => return 't',
        'У' | 'Υ' => return 'y',
        'Х' | 'Χ' => return 'x',
        _ => {}
    }
    match c.to_lowercase().next().unwrap_or(c) {
        '0' => 'o',
        '1' | '!' | '|' => 'i',
        '3' => 'e',
        '4' | '@' => 'a',
        '5' | '$' => 's',
        '7' => 't',
        'а' | 'α' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'с' | 'ç' | 'ć' | 'č' => 'c',
        'ԁ' | 'ď' => 'd',
        'е' | 'ё' | 'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => 'e',
        'һ' => 'h',
        'і' | 'ι' | 'ì' | 'í' | 'î' | 'ï' | 'ī' | 'ı' => 'i',
        'ј' => 'j',
        'к' | 'κ' => 'k',
        'ӏ' | 'ł' => 'l',
        'м' => 'm',
        'ñ' | 'ń' | 'ň' | 'п' => 'n',
        'о' | 'ο' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => 'o',
        'р' | 'ρ' => 'p',
        'ѕ' | 'ś' | 'š' | 'ş' => 's',
        'т' | 'τ' | 'ť' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' | 'υ' => 'u',
        'ν' => 'v',
        'х' | 'χ' => 'x',
        'у' | 'ý' | 'ÿ' => 'y',
        'ž' | 'ź' | 'ż' => 'z',
        c => c,
    }
}

/// The words of a name, each normalised: split at anything that isn't a letter or digit and where a
/// capital follows a small letter (`TheOwner`), once with letters and digits apart (`Staff123`) and once
/// with digits read as letters (`the_0wner`).
fn words(s: &str) -> Vec<String> {
    let mut out = vec![];
    for split_digits in [true, false] {
        let mut cur = String::new();
        let mut prev: Option<char> = None;
        for c in s.chars() {
            let boundary = !c.is_alphanumeric() || prev.is_some_and(|p| (p.is_lowercase() && c.is_uppercase()) || (split_digits && p.is_numeric() != c.is_numeric()));
            if boundary && !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            if c.is_alphanumeric() {
                cur.push(c);
                prev = Some(c);
            } else {
                prev = None;
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
    }
    out.iter().filter(|w| !w.chars().all(char::is_numeric)).map(|w| normalise(w)).filter(|w| !w.is_empty()).collect()
}

/// See the module doc.
pub fn normalise(s: &str) -> String {
    let mapped: String = s.chars().map(look_alike).collect();
    // Trailing / leading digits that weren't look-alikes are gone with the non-letters.
    let letters: String = mapped.chars().filter(|c| c.is_ascii_alphabetic()).collect();
    let trimmed = letters.trim_matches('x');
    let mut out = String::new();
    for c in trimmed.chars() {
        if !out.ends_with(c) {
            out.push(c);
        }
    }
    out
}

/// The same fold applied to a reserved word (its doubled letters folded too).
fn fold(w: &str) -> String {
    normalise(w)
}

/// rc78 (`rp` bios): does free text claim a staff role? A word of it (normalised as names are) is a staff
/// word, or two neighbouring words make one ("game master"). Ordinary words that happen to be short staff
/// words elsewhere (`owner`, `server`, `system`, `support`) and the professors' names are allowed in a bio.
pub fn claims_staff(text: &str) -> bool {
    if !enabled() {
        return false;
    }
    let ws = words(text);
    let staff = |w: &str| ["admin", "administrator", "moderator", "gamemaster", "developer", "openhl", "staff", "mod", "gm", "dev", "op"].iter().any(|s| fold(s) == w);
    ws.iter().any(|w| staff(w)) || ws.windows(2).any(|p| staff(&normalise(&format!("{}{}", p[0], p[1]))))
}

/// Why `name` is reserved (`None`: free). `account` = the account it is for (the admin account may
/// use `admin`).
pub fn reserved(name: &str, account: Option<&str>) -> Option<&'static str> {
    if !enabled() {
        return None;
    }
    let n = normalise(name);
    let raw = name.trim().to_ascii_lowercase();
    if account.is_some_and(|a| a.eq_ignore_ascii_case(ADMIN)) && (raw == ADMIN || n == fold(ADMIN)) {
        return None;
    }
    if n.is_empty() {
        return None;
    }
    let whole = || {
        let parts = words(name);
        WHOLE.iter().map(|w| fold(w)).any(|w| n == w || parts.contains(&w))
    };
    if EXACT.iter().any(|w| n == fold(w)) || WORDS.iter().map(|w| fold(w)).any(|w| n == w || n.starts_with(&w) || n.ends_with(&w)) || whole() {
        return Some("that name is reserved for the server's staff");
    }
    let pair = || STAFF_PAIRS.read().is_ok_and(|p| p.iter().any(|(f, l)| n.len() > f.len() + l.len() && n.starts_with(f.as_str()) && n.ends_with(l.as_str())));
    if STAFF.read().ok().and_then(|s| s.as_ref().map(|s| s.contains(&n))).unwrap_or(false) || pair() {
        return Some("that name belongs to a member of the school's staff");
    }
    None
}

/// docs/design/bloodlines.md: a character is "<first name> <family>", and never one of the stories' own
/// characters. `Err`: what to tell the player.
pub fn family_name(name: &str) -> Result<&'static shared::bloodline::Family, String> {
    let Some((first, family)) = shared::bloodline::split(name) else {
        return Err("Choose a first name and a family for this character.".into());
    };
    // Look-alike letters read as the letters they stand for ("Hаrry" with a Cyrillic а).
    let plain: String = first.chars().map(look_alike).filter(|c| c.is_alphabetic()).collect();
    if shared::bloodline::canon(first, family) || shared::bloodline::canon_folded(&plain, family) {
        return Err(format!("{first} {} is already someone's story. Choose another first name.", family.name));
    }
    Ok(family)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn family_names() {
        assert_eq!(family_name("Mira Potter").map(|f| f.name), Ok("Potter"));
        assert!(family_name("Player").is_err() && family_name("Mira Nobody").is_err());
        assert!(family_name("Hаrry Potter").is_err(), "a Cyrillic look-alike");
        assert!(family_name("Harriet Potter").is_ok());
    }

    #[test]
    fn reserved_names() {
        for n in ["admin", "Admin", "ADM1N", "x_admin_x", "xxAdminxx", "admin123", "4dm1n", "a d m i n", "Moderator", "mod", "GM", "Server", "the_owner", "dev", "Developer", "OpenHL", "SYSTEM", "Support_", "Professor Fig", "Headmaster", "aaadmiin"] {
            assert!(reserved(n, None).is_some(), "{n} is reserved");
        }
        for n in ["Ada Lovelace", "Modesty", "Devon", "Gemma", "Oswin", "Kt", "Garreth"] {
            assert!(reserved(n, None).is_none(), "{n} is free");
        }
        // rc77: the short staff words count only as a word of the name; look-alike letters from other scripts.
        for n in ["Staff", "St4ff", "Staff_1", "Staff123", "Head Staff", "TheOwner", "the_0wner", "Owner", "ServerBot", "Server Bot", "system", "Аdmin", "ΑDMIN", "Ádmin", "Mоderator"] {
            assert!(reserved(n, None).is_some(), "{n} is reserved");
        }
        for n in ["Gustaf", "Falstaff", "Stafford", "Staffan", "Downer", "Towner", "Observer", "Preserver", "Ecosystem", "Madison", "Badminton", "Rodrigo", "Gemma Ward", "Zoë", "Amélie"] {
            assert!(reserved(n, None).is_none(), "{n} is free");
        }
        assert!(reserved("admin", Some("admin")).is_none(), "the admin account's own character");
        assert!(reserved("admin2", None).is_some());
        set_staff(["Professor Matilda Weasley".to_owned(), "Abraham Ronen".to_owned()]);
        assert!(reserved("Abraham Ronen", None).is_some());
        assert!(reserved("Matilda Weasley", None).is_some(), "without the title");
        assert!(reserved("Weasley", None).is_none(), "a surname alone is fine");
        assert!(reserved("abraham_r0nen", None).is_some());
        set_staff(["Gladwin Moon".to_owned(), "Madam Kogawa".to_owned()]);
        for n in ["Mr Moon", "Mr.Moon", "MrMoon", "Madam Kogawa", "Gladwin Moon"] {
            assert!(reserved(n, None).is_some(), "{n} is how students call staff");
        }
        assert!(reserved("Moon", None).is_none() && reserved("Luna Moon", None).is_none(), "the surname alone is fine");
        set_staff(["Phineas Black".to_owned()]);
        assert!(reserved("Phineas Nigellus Black", None).is_some(), "a middle name in between");
        assert!(reserved("Phineas", None).is_none() && reserved("Sirius Black", None).is_none() && reserved("Phineasblack2", None).is_some());
    }
}
