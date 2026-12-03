//! Text helpers: the fingerprint normaliser, one-line summaries, trimming, log tails and the
//! home-folder shortening the client's `openhl report` also uses.

use std::path::Path;

/// The error with everything that differs between machines or runs replaced by placeholders:
/// quoted text `"<s>"`, paths `<path>`, hex and addresses `<hex>`, numbers `<n>`; whitespace
/// collapsed. Used only for fingerprints, never shown.
pub fn normalise(text: &str) -> String {
    let t = quoted(text);
    let t = paths(&t);
    let t = numbers(&t);
    let mut out = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.len() > 4000 {
        let mut end = 4000;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
    }
    out
}

/// Fingerprint input of a panic: where it happened (`file:line`, the column dropped, `/`
/// separators) and its normalised message.
pub fn panic_key(location: &str, message: &str) -> String {
    let loc = location.replace('\\', "/");
    let loc = match loc.rsplit_once(':') {
        Some((head, col)) if head.contains(':') && col.bytes().all(|b| b.is_ascii_digit()) => head.to_owned(),
        _ => loc,
    };
    format!("{loc}\n{}", normalise(message))
}

/// Fingerprint input of an error chain (outermost first).
pub fn chain_key<'a>(messages: impl IntoIterator<Item = &'a str>) -> String {
    messages.into_iter().map(normalise).collect::<Vec<_>>().join("\n")
}

/// `"..."` (on one line, up to 200 characters) → `"<s>"`.
fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('"') {
        out.push_str(&rest[..=i]);
        let tail = &rest[i + 1..];
        match tail.find(['"', '\n']) {
            Some(j) if tail.as_bytes()[j] == b'"' && j <= 200 => {
                out.push_str("<s>\"");
                rest = &tail[j + 1..];
            }
            _ => rest = tail,
        }
    }
    out.push_str(rest);
    out
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Where a path starts at byte `i`: `C:\`, `C:/`, `\\`, `~\`, `~/`, or `/x` after a space.
fn path_start(b: &[u8], i: usize) -> bool {
    let prev = if i == 0 { None } else { Some(b[i - 1]) };
    if prev.is_some_and(|p| is_word_byte(p) || p == b'/' || p == b'\\' || p == b':' || p == b'.') {
        return false;
    }
    let at = |k: usize| b.get(i + k).copied().unwrap_or(0);
    let sep = |c: u8| c == b'\\' || c == b'/';
    (at(0).is_ascii_alphabetic() && at(1) == b':' && sep(at(2)))
        || (at(0) == b'\\' && at(1) == b'\\')
        || (at(0) == b'~' && sep(at(1)))
        || (at(0) == b'/' && (at(1).is_ascii_alphabetic() || at(1) == b'.' || at(1) == b'_') && prev.is_none_or(|p| p == b' ' || p == b'(' || p == b'\'' || p == b'"' || p == b'\t' || p == b'='))
}

fn path_stop(c: u8) -> bool {
    matches!(c, b'\n' | b'\r' | b'"' | b'\'' | b'<' | b'>' | b'|' | b',' | b';' | b'\t')
}

/// Paths → `<path>`. A path runs through a space only when the next word holds a separator
/// (`Program Files (x86)\Steam`); a trailing `.`, `:` or unmatched `)` is not part of it.
fn paths(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut copied) = (0, 0);
    while i < b.len() {
        if !path_start(b, i) {
            i += 1;
            continue;
        }
        let mut j = i;
        loop {
            while j < b.len() && b[j] != b' ' && !path_stop(b[j]) {
                j += 1;
            }
            // Through spaces when one of the next three words holds a separator.
            let mut k = j;
            let mut joined = false;
            for _ in 0..3 {
                if k >= b.len() || b[k] != b' ' {
                    break;
                }
                let end = b[k + 1..].iter().position(|c| *c == b' ' || path_stop(*c)).map_or(b.len(), |p| k + 1 + p);
                if b[k + 1..end].iter().any(|c| *c == b'\\' || *c == b'/') {
                    j = end;
                    joined = true;
                    break;
                }
                k = end;
            }
            if !joined {
                break;
            }
        }
        let mut end = j;
        loop {
            match b[end - 1] {
                b'.' | b':' if end - 1 > i + 2 => end -= 1,
                b')' if text[i..end].matches('(').count() < text[i..end].matches(')').count() => end -= 1,
                _ => break,
            }
        }
        out.push_str(&text[copied..i]);
        out.push_str("<path>");
        copied = end;
        i = end;
    }
    out.push_str(&text[copied..]);
    out
}

/// `0x...` and long hex runs (hashes, ids, fingerprints with `:` or `-`) → `<hex>`; other
/// numbers (`12`, `1.5`, `10,000`, `10.20.30.40`) → `<n>`.
fn numbers(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut copied) = (0, 0);
    let bounded_before = |i: usize| i == 0 || !is_word_byte(b[i - 1]);
    while i < b.len() {
        // 0x...
        if b[i] == b'0' && b.get(i + 1).is_some_and(|c| *c == b'x' || *c == b'X') && b.get(i + 2).is_some_and(u8::is_ascii_hexdigit) && bounded_before(i) {
            let mut j = i + 2;
            while j < b.len() && b[j].is_ascii_hexdigit() {
                j += 1;
            }
            out.push_str(&text[copied..i]);
            out.push_str("<hex>");
            copied = j;
            i = j;
            continue;
        }
        // A long hex run with joiners, bounded by non-word characters.
        if b[i].is_ascii_hexdigit() && bounded_before(i) {
            let mut j = i;
            while j < b.len() && (b[j].is_ascii_hexdigit() || ((b[j] == b':' || b[j] == b'-') && b.get(j + 1).is_some_and(u8::is_ascii_hexdigit))) {
                j += 1;
            }
            let run = &b[i..j];
            let hexes = run.iter().filter(|c| c.is_ascii_hexdigit()).count();
            if hexes >= 8 && run.iter().any(u8::is_ascii_digit) && b.get(j).is_none_or(|c| !is_word_byte(*c)) {
                out.push_str(&text[copied..i]);
                out.push_str("<hex>");
                copied = j;
                i = j;
                continue;
            }
        }
        if b[i].is_ascii_digit() {
            let mut j = i;
            while j < b.len() && (b[j].is_ascii_digit() || (matches!(b[j], b'.' | b',' | b'_') && b.get(j + 1).is_some_and(u8::is_ascii_digit))) {
                j += 1;
            }
            out.push_str(&text[copied..i]);
            out.push_str("<n>");
            copied = j;
            i = j;
            continue;
        }
        i += 1;
    }
    out.push_str(&text[copied..]);
    out
}

/// The first non-empty line, control characters dropped, at most `max` characters.
pub fn one_line(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    line.chars().filter(|c| !c.is_control()).take(max).collect()
}

/// At most `max` bytes: the start (where the error is) and the end (the newest log lines) kept,
/// the middle cut with a marker.
pub fn trim_detail(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    const MARK: usize = 40;
    if max <= MARK {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        return text[..end].to_owned();
    }
    let keep = max - MARK;
    let mut head = keep * 3 / 5;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - (keep - head);
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    let cut = tail - head;
    let s = format!("{}\n[... {cut} bytes cut ...]\n{}", &text[..head], &text[tail..]);
    if s.len() <= max { s } else { trim_detail(&s, max - (s.len() - max).max(1)) }
}

/// The last `max` bytes of a text file, whole lines (`[... N earlier bytes cut ...]` first when cut).
pub fn tail(p: &Path, max: usize) -> String {
    let Ok(b) = std::fs::read(p) else { return String::from("(unreadable)\n") };
    let start = b.len().saturating_sub(max);
    let s = String::from_utf8_lossy(&b[start..]).into_owned();
    if start > 0 { format!("[... {start} earlier bytes cut ...]\n{}", s.split_once('\n').map_or(s.as_str(), |x| x.1)) } else { s }
}

/// The last `n` lines of `text`.
pub fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// The user's home folder (`USERPROFILE` / `HOME`, either slash style) shortened to `~`.
pub fn shorten_home(text: &str) -> String {
    let mut r = text.to_owned();
    for var in ["USERPROFILE", "HOME"] {
        if let Some(h) = std::env::var_os(var).map(|h| h.to_string_lossy().into_owned()).filter(|h| h.len() > 3) {
            r = r.replace(&h, "~").replace(&h.replace('\\', "/"), "~");
        }
    }
    r
}
