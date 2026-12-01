//! Bells and announcements (docs/design/progression.md §1A.1): on the one shared game clock.
//!
//! - A **warning bell** one real minute before each class (30 game minutes at HL's 48-minute
//!   day; scaled to the server's `--clock-scale`) and a **start bell** at its HHMM, to the players
//!   of that Year: "Charms (Year 1) in 1 min — Charms Classroom".
//! - **Announcements** to everyone: breakfast and dinner in the Great Hall, clubs, lights out
//!   (22:00, again at 22:20), curfew (start and end).
//!
//! Admin clock jumps (`/time`) don't replay a day of bells: only minutes crossed by the running
//! clock (or a jump of under an hour) ring.

use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::school::*;

use super::{SchoolData, SchoolSettings, Student, event};
use crate::{ServerPlayer, clock::GameClock};

#[derive(Resource, Default)]
pub struct Bells {
    /// Last (weekday, minute-of-day) processed.
    last: Option<(u8, u32)>,
}

/// Real seconds until game minute `m` (today) from `now_min` at `scale` game minutes per s.
fn real_secs(game_min: f32, scale: f32) -> f32 {
    if scale <= 0.0 { f32::INFINITY } else { game_min / scale }
}

fn label_secs(s: f32) -> String {
    if !s.is_finite() {
        return "soon".into();
    }
    let s = s.round() as i64;
    if s >= 55 { format!("{} min", (s + 30) / 60) } else { format!("{s} s") }
}

pub fn ring(
    clock: Res<GameClock>,
    settings: Res<SchoolSettings>,
    data: Res<SchoolData>,
    mut bells: ResMut<Bells>,
    students: Query<(&ServerPlayer, &Student)>,
    mut links: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
) {
    let now = (clock.day, clock.minutes as u32);
    let Some(last) = bells.last.replace(now) else { return };
    if last == now {
        return;
    }
    // The minutes crossed since the last frame (at most an hour; bigger jumps ring nothing).
    let crossed: Vec<(u8, u32)> = {
        let (mut d, mut m) = last;
        let mut out = vec![];
        for _ in 0..60 {
            m += 1;
            if m >= 1440 {
                m = 0;
                d = (d + 1) % 7;
            }
            out.push((d, m));
            if (d, m) == now {
                break;
            }
        }
        if out.last() != Some(&now) {
            return;
        }
        out
    };
    let warn_game_min = (60.0 * clock.scale).round().max(1.0) as u32;
    for (day, minute) in crossed {
        let hhmm = (minute / 60 * 100 + minute % 60) as u16;
        let weekday = (1..=5).contains(&day);
        // Class bells, per Year.
        if weekday {
            for c in data.classes.iter().filter(|c| c.days & (1 << day) != 0) {
                let start = hhmm_min(c.start);
                let room = super::data::room_name(&data.places[c.place].id);
                let text = if start == minute {
                    Some((SchoolEventKind::Bell, format!("Bell: {} (Year {}) is starting in the {room} with {}", c.subject.name(), c.year, data.professor(c.subject))))
                } else if start >= warn_game_min && start - warn_game_min == minute {
                    Some((SchoolEventKind::Bell, format!("{} (Year {}) in {} — {room}", c.subject.name(), c.year, label_secs(real_secs(warn_game_min as f32, clock.scale)))))
                } else {
                    None
                };
                if let Some((kind, text)) = text {
                    for (sp, st) in &students {
                        if st.year == c.year {
                            event(&mut links, sp.link, kind, text.clone(), 0);
                        }
                    }
                    info!("school: bell {} ({})", text, clock.label());
                }
            }
        }
        // Everyone's announcements.
        let weekend = day == 0 || day == 6;
        // rc97: HL's clubs at HL's day, hour and place (`clubs::announcement`); the old fixed lines with
        // `OPENHL_CLUBS=0` or no club rows.
        let hl_club = (super::clubs::enabled() && !data.clubs.is_empty()).then(|| super::clubs::announcement(&data, day, hhmm)).flatten();
        let club = match (day, hhmm) {
            _ if super::clubs::enabled() && !data.clubs.is_empty() => hl_club.as_deref(),
            (1, 1900) => Some("Gobstones and the Grubs club meet in the Greenhouses"),
            (2, 1900) => Some("Duelling Club tonight at the Viaduct Courtyard"),
            (3, 1900) => Some("Music club meets after dinner"),
            (5, 1900) => Some("Art club meets after dinner"),
            _ => None,
        };
        let text = match hhmm {
            720 => Some("Breakfast is served in the Great Hall"),
            1000 if !weekend => Some("Classes begin"),
            1700 => Some("Dinner is served in the Great Hall"),
            LIGHTS_OUT => Some("Lights out: return to your common room"),
            LIGHTS_OUT_2 => Some("Lights out in ten minutes — prefects are on their way"),
            _ => club,
        };
        let text = if hhmm == settings.curfew.0 {
            Some("Curfew: the castle and grounds are out of bounds until morning")
        } else if hhmm == settings.curfew.1 {
            Some("Curfew is over: good morning")
        } else {
            text
        };
        if let Some(text) = text {
            for (sp, _) in &students {
                event(&mut links, sp.link, SchoolEventKind::Announcement, text, 0);
            }
            info!("school: announcement \"{text}\" ({})", clock.label());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warning_time() {
        // HL's 48-minute day: one real minute = 30 game minutes.
        assert_eq!(real_secs(30.0, 0.5), 60.0);
        assert_eq!(label_secs(60.0), "1 min");
        assert_eq!(label_secs(40.0), "40 s");
        assert_eq!(label_secs(120.0), "2 min");
    }
}
