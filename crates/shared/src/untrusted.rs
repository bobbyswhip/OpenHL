//! Helpers for data that crosses a trust boundary (docs/design/security.md): text a server, the
//! directory or another player wrote, and floats decoded from the network. Every such value goes
//! through one of these when it ARRIVES, so nothing downstream (UI, logs, physics) ever sees raw
//! input.

/// Characters dropped from displayed text: controls, bidi overrides / isolates / marks,
/// zero-width and other invisible format characters, interlinear annotations.
pub fn is_hidden_char(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{00ad}' | '\u{034f}' | '\u{061c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}')
}

/// One line of display text: hidden characters (see [`is_hidden_char`]) dropped, every run of
/// whitespace collapsed to one space, trimmed, at most `max_chars` characters.
pub fn display_text(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut n = 0;
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = n > 0;
            continue;
        }
        if is_hidden_char(c) {
            continue;
        }
        if space {
            if n + 1 >= max_chars {
                break;
            }
            out.push(' ');
            n += 1;
            space = false;
        }
        if n >= max_chars {
            break;
        }
        out.push(c);
        n += 1;
    }
    out
}

/// Display text that may keep line breaks (a description): each line cleaned like
/// [`display_text`], blank runs collapsed to one empty line, at most `max_lines` lines and
/// `max_chars` characters in total.
pub fn display_block(s: &str, max_chars: usize, max_lines: usize) -> String {
    let mut out: Vec<String> = vec![];
    let mut left = max_chars;
    for line in s.split(['\n', '\u{2028}', '\u{2029}']) {
        if out.len() >= max_lines || left == 0 {
            break;
        }
        let l = display_text(line, left);
        if l.is_empty() && out.last().is_none_or(|p: &String| p.is_empty()) {
            continue;
        }
        left = left.saturating_sub(l.chars().count() + 1);
        out.push(l);
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

/// A list of display strings: each cleaned like [`display_text`], empty ones dropped, at most
/// `max_items` kept.
pub fn display_list(v: &[String], max_items: usize, max_chars: usize) -> Vec<String> {
    v.iter().map(|s| display_text(s, max_chars)).filter(|s| !s.is_empty()).take(max_items).collect()
}

/// Text from the network for a log line: escaped (`\n`, `\u{1b}`... never raw), at most 200
/// characters. Use it (or `{:?}`) for every network string that reaches a log.
pub fn log_text(s: &str) -> String {
    let mut out: String = s.chars().take(200).flat_map(char::escape_debug).collect();
    if s.chars().nth(200).is_some() {
        out.push('…');
    }
    out
}

/// `v` if it is finite and within `lo..=hi`.
pub fn finite_in(v: f32, lo: f32, hi: f32) -> Option<f32> {
    (v.is_finite() && v >= lo && v <= hi).then_some(v)
}

/// `v` clamped into `lo..=hi`; a NaN or infinity becomes `fallback`.
pub fn clamp_finite(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if v.is_finite() { v.clamp(lo, hi) } else { fallback }
}

/// Every value finite and within `-limit..=limit` (positions, velocities, rotations' components).
pub fn all_finite(v: &[f32], limit: f32) -> bool {
    v.iter().all(|x| x.is_finite() && x.abs() <= limit)
}

/// Largest coordinate a position from the network may have (m). The HL map is about 9 km across,
/// so 1e6 keeps every real place and refuses values that break physics.
pub const MAX_COORD: f32 = 1.0e6;
/// Largest speed (m/s, linear) or spin (rad/s) taken from the network.
pub const MAX_SPEED: f32 = 1.0e4;

/// A value decoded from the network, made safe on arrival: every float finite and in range (a
/// NaN passes every `<`/`>` check and panics in physics sorts). Returns true if anything had to
/// change (the caller logs it once).
pub trait Sanitize {
    fn sanitize(&mut self) -> bool;
}

/// `*v` clamped into `lo..=hi`, a non-finite value replaced by `fallback`. True if changed.
pub fn fix_f32(v: &mut f32, lo: f32, hi: f32, fallback: f32) -> bool {
    let c = clamp_finite(*v, lo, hi, fallback);
    let changed = c.to_bits() != v.to_bits();
    *v = c;
    changed
}

/// Every component finite and within `-limit..=limit`, else `fallback`. True if changed.
pub fn fix_vec3(v: &mut bevy::math::Vec3, limit: f32, fallback: bevy::math::Vec3) -> bool {
    if all_finite(&v.to_array(), limit) {
        return false;
    }
    *v = fallback;
    true
}

/// A rotation: finite and close to unit length (re-normalised), else identity. True if changed.
pub fn fix_quat(q: &mut bevy::math::Quat) -> bool {
    let len = q.length();
    if all_finite(&q.to_array(), 2.0) && (0.5..=1.5).contains(&len) {
        if (len - 1.0).abs() > 1e-3 {
            *q = q.normalize();
            return true;
        }
        return false;
    }
    *q = bevy::math::Quat::IDENTITY;
    true
}

impl Sanitize for avian3d::prelude::Position {
    fn sanitize(&mut self) -> bool {
        fix_vec3(&mut self.0, MAX_COORD, bevy::math::Vec3::ZERO)
    }
}

impl Sanitize for avian3d::prelude::Rotation {
    fn sanitize(&mut self) -> bool {
        fix_quat(&mut self.0)
    }
}

impl Sanitize for avian3d::prelude::LinearVelocity {
    fn sanitize(&mut self) -> bool {
        fix_vec3(&mut self.0, MAX_SPEED, bevy::math::Vec3::ZERO)
    }
}

impl Sanitize for avian3d::prelude::AngularVelocity {
    fn sanitize(&mut self) -> bool {
        fix_vec3(&mut self.0, MAX_SPEED, bevy::math::Vec3::ZERO)
    }
}

impl Sanitize for crate::flight::Flight {
    fn sanitize(&mut self) -> bool {
        use std::f32::consts::PI;
        let mut c = false;
        for v in [&mut self.forward, &mut self.vertical, &mut self.lateral] {
            c |= fix_f32(v, -MAX_SPEED, MAX_SPEED, 0.0);
        }
        c |= fix_f32(&mut self.yaw, -64.0 * PI, 64.0 * PI, 0.0);
        c |= fix_f32(&mut self.yaw_rate, -MAX_SPEED, MAX_SPEED, 0.0);
        c |= fix_f32(&mut self.bank, -PI, PI, 0.0);
        c |= fix_f32(&mut self.pitch, -PI, PI, 0.0);
        c
    }
}

impl Sanitize for crate::combat::Vitals {
    fn sanitize(&mut self) -> bool {
        fix_f32(&mut self.hp, 0.0, 1.0e6, 0.0) | fix_f32(&mut self.mana, 0.0, 1.0e6, 0.0) | fix_f32(&mut self.ancient, 0.0, 1.0e6, 0.0)
    }
}

impl Sanitize for crate::combat::Projectile {
    fn sanitize(&mut self) -> bool {
        let mut c = fix_vec3(&mut self.origin, MAX_COORD, bevy::math::Vec3::ZERO);
        // A direction: finite and not zero (normalised by its users).
        if !all_finite(&self.dir.to_array(), MAX_COORD) || self.dir.length_squared() < 1e-12 {
            self.dir = bevy::math::Vec3::X;
            c = true;
        }
        c
    }
}

#[cfg(feature = "net")]
impl Sanitize for crate::net::Transit {
    fn sanitize(&mut self) -> bool {
        fix_vec3(&mut self.pin, MAX_COORD, bevy::math::Vec3::ZERO) | fix_vec3(&mut self.dest, MAX_COORD, bevy::math::Vec3::ZERO)
    }
}

/// A player's name as shown over heads, in chat, friends and logs.
pub const PLAYER_NAME_CHARS: usize = 32;

#[cfg(feature = "net")]
impl Sanitize for crate::net::PlayerName {
    fn sanitize(&mut self) -> bool {
        let mut c = display_text(&self.0, PLAYER_NAME_CHARS);
        if c.is_empty() {
            c = "?".into();
        }
        let changed = c != self.0;
        self.0 = c;
        changed
    }
}

#[cfg(feature = "net")]
impl Sanitize for crate::net::NpcSpeech {
    fn sanitize(&mut self) -> bool {
        let line = display_text(&self.line, 300);
        let changed = line != self.line;
        self.line = line;
        changed | fix_f32(&mut self.duration, 0.0, 600.0, 0.0)
    }
}

#[cfg(feature = "net")]
impl Sanitize for crate::net::Npc {
    fn sanitize(&mut self) -> bool {
        // Ids looked up in our own tables (never paths): capped, and logged escaped.
        let cap = |s: &mut String| {
            let changed = s.chars().count() > 128 || s.chars().any(is_hidden_char);
            if changed {
                *s = s.chars().filter(|c| !is_hidden_char(*c)).take(128).collect();
            }
            changed
        };
        let mut c = cap(&mut self.character) | cap(&mut self.activity);
        if let Some(l) = self.look.as_mut() {
            c |= cap_look(l);
        }
        c
    }
}

/// Longest `Npc::look` kept (chars). A look is a `cc` wire string (`cc;def=<package>;<mesh>;<mesh>...`)
/// naming every HL piece; a named student's runs 150-250 chars. The old 128-char id cap cut it mid-name,
/// so the outfit piece was lost and only the head and hands were drawn (owner report 1.0.5, Clock Tower:
/// "a floating student head", Lucan Brattleby).
pub const LOOK_MAX_CHARS: usize = 1024;

/// [`LOOK_MAX_CHARS`], hidden characters out; an over-long look loses whole trailing pieces (cut at a
/// `;`), never part of a mesh name. True if it changed.
fn cap_look(s: &mut String) -> bool {
    let changed = s.chars().count() > LOOK_MAX_CHARS || s.chars().any(is_hidden_char);
    if changed {
        let mut t: String = s.chars().filter(|c| !is_hidden_char(*c)).collect();
        if t.chars().count() > LOOK_MAX_CHARS {
            t = t.chars().take(LOOK_MAX_CHARS + 1).collect();
            t.truncate(t.rfind(';').unwrap_or(0));
        }
        *s = t;
    }
    changed
}

#[cfg(feature = "net")]
impl Sanitize for crate::net::TimeSync {
    fn sanitize(&mut self) -> bool {
        fix_f32(&mut self.minutes, 0.0, 1440.0, 720.0) | fix_f32(&mut self.scale, 0.0, 1.0e4, 0.5)
    }
}

#[cfg(feature = "net")]
impl Sanitize for crate::weather::WeatherState {
    fn sanitize(&mut self) -> bool {
        let mut c = false;
        for v in [&mut self.overcast, &mut self.rain, &mut self.snow, &mut self.fog, &mut self.storm] {
            c |= fix_f32(v, 0.0, 1.0, 0.0);
        }
        c |= fix_f32(&mut self.wind, 0.0, 100.0, 1.0);
        c |= fix_f32(&mut self.transition_secs, 0.0, 86_400.0, 0.0);
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_text_cleans() {
        assert_eq!(display_text("  Hog\twarts \n Club ", 64), "Hog warts Club");
        assert_eq!(display_text("evil\u{202e}gnp.exe", 64), "evilgnp.exe");
        assert_eq!(display_text("a\u{0}b\u{7}c\u{1b}[31m", 64), "abc[31m");
        assert_eq!(display_text("zero\u{200b}width\u{feff}\u{2066}x\u{2069}", 64), "zerowidthx");
        assert_eq!(display_text("tag\u{e0041}s", 64), "tags");
        assert_eq!(display_text(&"W".repeat(500), 32).chars().count(), 32);
        assert_eq!(display_text("ab cd", 3), "ab", "no trailing space at the cap");
        assert_eq!(display_text("Château", 64), "Château");
        assert_eq!(display_text("\u{200b}\n\t ", 64), "");
    }

    /// Owner report (1.0.5): Lucan Brattleby drew as a head and hands. His look reached the client cut at
    /// 128 chars ("...;SK_"), the outfit gone. A named student's whole look now arrives intact.
    #[cfg(feature = "net")]
    #[test]
    fn npc_look_is_not_cut() {
        let look = "cc;def=/Game/Data/CC/Student/DA_LucanBrattleby;SK_HUM_M_Hair_STUHair30_MopTop_Master;SK_NPC_YM_Student_LucanBrattleby_Master;SK_HUM_M_CMBH_StuUni01_Robed_Master_ClothJoint";
        assert!(look.len() > 128);
        let npc = |look: &str| crate::net::Npc { character: "LucanBrattleby".into(), activity: "HOG_ClockTowerLucanMain".into(), kind: crate::ambient::NpcKind::Student, task: crate::ambient::NpcTask::Talk, look: Some(look.into()) };
        let mut n = npc(look);
        assert!(!n.sanitize());
        assert_eq!(n.look.as_deref(), Some(look));
        // Over the cap: whole pieces dropped from the end, never half a mesh name.
        let long = format!("cc;{}", (0..200).map(|i| format!("SK_Piece_{i:03}_Master")).collect::<Vec<_>>().join(";"));
        let mut n = npc(&long);
        assert!(n.sanitize());
        let got = n.look.unwrap();
        assert!(got.chars().count() <= LOOK_MAX_CHARS && long.starts_with(&got) && long[got.len()..].starts_with(';'), "{got}");
        // Hidden characters still go.
        let mut n = npc("cc;SK_A\u{202e}_Master");
        assert!(n.sanitize());
        assert_eq!(n.look.as_deref(), Some("cc;SK_A_Master"));
    }

    #[test]
    fn display_block_keeps_paragraphs() {
        assert_eq!(display_block("one\n\n\n\ntwo \u{202e}\nthree", 100, 10), "one\n\ntwo\nthree");
        assert_eq!(display_block("a\nb\nc\nd", 100, 2), "a\nb");
        assert!(display_block(&"x\n".repeat(10_000), 50, 1000).chars().count() <= 50);
    }

    #[test]
    fn lists_are_capped() {
        let v: Vec<String> = (0..10_000).map(|i| format!(" t{i}\u{202e} ")).collect();
        let l = display_list(&v, 16, 4);
        assert_eq!(l.len(), 16);
        assert_eq!(l[0], "t0");
        assert!(l.iter().all(|s| s.chars().count() <= 4));
    }

    #[test]
    fn log_text_escapes() {
        assert_eq!(log_text("a\nb\r\u{1b}[2J"), "a\\nb\\r\\u{1b}[2J");
        assert!(log_text(&"x".repeat(1000)).chars().count() <= 201);
    }

    #[test]
    fn floats() {
        assert_eq!(finite_in(1.0, 0.0, 2.0), Some(1.0));
        assert_eq!(finite_in(f32::NAN, 0.0, 2.0), None);
        assert_eq!(finite_in(f32::INFINITY, 0.0, f32::MAX), None);
        assert_eq!(finite_in(3.0, 0.0, 2.0), None);
        assert_eq!(clamp_finite(f32::NAN, 0.0, 1.0, 0.5), 0.5);
        assert_eq!(clamp_finite(9.0, 0.0, 1.0, 0.5), 1.0);
        assert!(all_finite(&[1.0, -2.0], MAX_COORD));
        assert!(!all_finite(&[1.0, f32::NEG_INFINITY], MAX_COORD));
        assert!(!all_finite(&[2.0e6], MAX_COORD));
    }

    #[test]
    fn physics_values_are_fixed() {
        use avian3d::prelude::{LinearVelocity, Position, Rotation};
        use bevy::math::{Quat, Vec3};
        let mut p = Position(Vec3::new(f32::NAN, 1.0, 2.0));
        assert!(p.sanitize() && p.0 == Vec3::ZERO);
        let mut p = Position(Vec3::new(10.0, 1.0, 2.0));
        assert!(!p.sanitize() && p.0 == Vec3::new(10.0, 1.0, 2.0));
        let mut r = Rotation(Quat::from_xyzw(f32::INFINITY, 0.0, 0.0, 1.0));
        assert!(r.sanitize() && r.0 == Quat::IDENTITY);
        let mut r = Rotation(Quat::from_xyzw(0.0, 0.0, 0.0, 0.0));
        assert!(r.sanitize() && r.0 == Quat::IDENTITY, "zero quaternion");
        let mut r = Rotation(Quat::from_xyzw(0.0, 0.0, 0.0, 1.1));
        assert!(r.sanitize() && (r.0.length() - 1.0).abs() < 1e-5);
        let mut v = LinearVelocity(Vec3::splat(f32::NEG_INFINITY));
        assert!(v.sanitize() && v.0 == Vec3::ZERO);
        let mut f = 3.0;
        assert!(!fix_f32(&mut f, 0.0, 5.0, 1.0));
        let mut f = f32::NAN;
        assert!(fix_f32(&mut f, 0.0, 5.0, 1.0) && f == 1.0);
    }
}
