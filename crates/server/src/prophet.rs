//! Lore-loop §2: **The Daily Prophet**. Each game week ([`EVERY_S`]) the server prints a short paper from
//! what really happened, and it arrives by owl as a plain letter from "The Daily Prophet".
//!
//! - **Lines** ([`compose`], at most [`MAX_LINES`]): the House Cup standings and the week's Duelling Club
//!   champion; who cleared a raid (an incursion or poacher raid that reached its goal); whose house gave
//!   most to its project since the last issue; the Exchange's biggest riser and faller against the 7-day
//!   median; the market event in force; the Ministry's interest in the Hog's Head alley (a rough band of
//!   the smuggler's heat); a prefect who lost the badge (by name, lore-loop §7); the Term's Tale's act and its
//!   Threat (one line, second after the Cup, lore-loop §8). Only public facts: never who
//!   was seized or who sold, nor why a badge was lost. Empty lines are
//!   dropped, and a week with fewer than [`MIN_LINES`] has no paper.
//! - **Delivery** (`store::trade::MailOp::Issue`): to everyone online at print, and to each player at
//!   login. A reader gets an issue once; a new issue replaces an unread one, so one waits at most.
//! - **Store**: `world_state` only: [`WS_ISSUE`] (the latest issue, its text and the projects' totals)
//!   and [`WS_NOTES`] (the week's raid clears and champion, kept across a restart).
//!
//! Escape: `OPENHL_PROPHET=0` (no paper). Properties: `prophet.*`.

#![allow(clippy::type_complexity, clippy::too_many_arguments)]

use std::{
    collections::HashSet,
    sync::{Mutex, mpsc},
};

use bevy::prelude::*;
use serde::{Deserialize, Serialize};
use shared::{appearance::House, net::PlayerName};

use crate::{
    ServerPlayer,
    persist::Persisted,
    quests::happenings::{Happenings, Kind, MarketEvents},
    store::{Store, now, trade::MailOp, trade::MailRow},
};

pub mod tuning {
    shared::tunables! {
        prefix = "prophet";
        /// Real seconds between issues; 0: one game week at `clock.scale` (5.6 h at 0.5).
        #[prop(unit = "s", min = 0.0)]
        pub static EVERY_S: u32 = 0;
        /// An issue with fewer lines than this isn't printed (a quiet week has no paper).
        #[prop(min = 1.0, max = 12.0)]
        pub static MIN_LINES: u32 = 2;
        /// The most lines an issue prints.
        #[prop(min = 1.0, max = 12.0)]
        pub static MAX_LINES: u32 = 6;
        /// An Exchange item makes the paper when its price since the last issue is this share above or
        /// below its 7-day median.
        #[prop(min = 0.0, max = 10.0)]
        pub static MOVE_FRAC: f32 = 0.15;
    }
}
pub use tuning::*;

pub const SENDER: &str = "The Daily Prophet";
/// The mail kind of an issue.
pub const KIND: &str = "prophet";
pub const WS_ISSUE: &str = "prophet:issue";
pub const WS_NOTES: &str = "prophet:notes";
/// Seconds after start before an issue prints (the Cup, projects and Exchange load first).
const SETTLE_S: f32 = 20.0;

/// `OPENHL_PROPHET=0`: no paper.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_PROPHET"))
}

/// Seconds between issues: [`EVERY_S`], or one game week at `scale` game minutes per real second.
pub fn every_s(scale: f32) -> i64 {
    match EVERY_S.get() {
        0 => (10_080.0 / if scale > 0.0 { scale } else { 0.5 }).round().max(60.0) as i64,
        s => s as i64,
    }
}

/// What the week saw that only happens once (kept across a restart in [`WS_NOTES`]).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Notes {
    /// The Duelling Club's champion and the runner-up.
    pub champion: Option<(String, Option<String>)>,
    /// Raids cleared: (title, who took part), newest last.
    pub cleared: Vec<(String, Vec<String>)>,
    /// Lore-loop §4: Relief Funds this week: (event title, givers, pot, goal, ended early).
    #[serde(default)]
    pub relief: Vec<(String, Vec<String>, u32, u32, bool)>,
    /// Lore-loop §7: prefects who lost the badge this week (marked Dark), by name only.
    #[serde(default)]
    pub stripped: Vec<String>,
    /// rc78: house-banner gifts since the last issue (`sinks`): (house index, giver, galleons), one per giver.
    #[serde(default)]
    pub banners: Vec<(u8, String, u32)>,
}

static NOTES: Mutex<(Notes, bool)> = Mutex::new((Notes { champion: None, cleared: Vec::new(), relief: Vec::new(), stripped: Vec::new(), banners: Vec::new() }, false));

fn notes() -> std::sync::MutexGuard<'static, (Notes, bool)> {
    NOTES.lock().unwrap_or_else(|e| e.into_inner())
}

/// The Duelling Club crowned a champion (`groups`).
pub fn note_champion(name: &str, runner: Option<&str>) {
    let mut n = notes();
    n.0.champion = Some((name.to_owned(), runner.map(str::to_owned)));
    n.1 = true;
}

/// Lore-loop §4: a Relief Fund gift (the fund's state after it); one entry per event, kept current.
pub fn note_relief(title: &str, givers: &[String], pot: u32, goal: u32, ended: bool) {
    let mut n = notes();
    n.0.relief.retain(|r| r.0 != title);
    n.0.relief.push((title.to_owned(), givers.to_vec(), pot, goal, ended));
    n.1 = true;
}

/// rc78: a gift to a house's common-room banner (`sinks`): the giver is named in the next issue.
pub fn note_banner(house: House, name: &str, gold: u32) {
    let mut n = notes();
    match n.0.banners.iter_mut().find(|b| b.0 == house as u8 && b.1 == name) {
        Some(b) => b.2 += gold,
        None => n.0.banners.push((house as u8, name.to_owned(), gold)),
    }
    n.1 = true;
}

/// rc78: the banner line: each house's givers and total since the last issue, the largest first.
pub fn banner_line(banners: &[(u8, String, u32)]) -> String {
    let mut by: Vec<(u8, u32, Vec<String>)> = vec![];
    for (h, who, g) in banners {
        match by.iter_mut().find(|b| b.0 == *h) {
            Some(b) => {
                b.1 += g;
                b.2.push(who.clone());
            }
            None => by.push((*h, *g, vec![who.clone()])),
        }
    }
    by.sort_by_key(|b| std::cmp::Reverse(b.1));
    let parts: Vec<String> = by
        .iter()
        .filter_map(|(h, g, who)| House::ALL.get(*h as usize).map(|house| format!("{} gave {g} g to the {} banner", names_line(who), crate::school::data::house_name(*house))))
        .collect();
    if parts.is_empty() { String::new() } else { format!("Common-room banners: {}.", parts.join("; ")) }
}

/// Lore-loop §7: a prefect marked Dark lost the badge (`school::prefects`). The name only: never why.
pub fn note_prefect_stripped(name: &str) {
    let mut n = notes();
    if !n.0.stripped.iter().any(|s| s == name) {
        n.0.stripped.push(name.to_owned());
        n.1 = true;
    }
}

pub(crate) fn note_cleared(title: String, mut names: Vec<String>) {
    names.sort();
    let mut n = notes();
    n.0.cleared.push((title, names));
    let k = n.0.cleared.len();
    if k > 4 {
        n.0.cleared.drain(..k - 4);
    }
    n.1 = true;
}

/// The latest issue (kept in [`WS_ISSUE`]).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Issue {
    /// `unix / every_s` when printed.
    pub n: i64,
    pub printed_at: i64,
    /// Empty: that week had no paper.
    pub text: String,
    /// Each house's project goods given this term, at print (by `House` index).
    pub projects: [u32; 4],
}

/// The facts an issue is written from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// Houses with points this term: (house, points a head), best first.
    pub cup: Vec<(House, f32)>,
    pub notes: Notes,
    /// The house that gave most to its project since the last issue: (house, project title, goods).
    pub project: Option<(House, String, u32)>,
    /// (item label, price since the last issue, 7-day median).
    pub riser: Option<(String, u32, u32)>,
    pub faller: Option<(String, u32, u32)>,
    /// The market event's line.
    pub event: Option<String>,
    pub heat: u32,
    pub lie_low_at: u32,
    /// Lore-loop §8: the Term's Tale's line for the act in force.
    pub tale: Option<String>,
}

fn names_line(names: &[String]) -> String {
    match names.len() {
        0 => "the school".to_owned(),
        1 => names[0].clone(),
        2..=3 => format!("{} and {}", names[..names.len() - 1].join(", "), names[names.len() - 1]),
        n => format!("{}, {} and {} others", names[0], names[1], n - 2),
    }
}

/// The issue's lines (empty ones dropped, at most `max`); `None` with fewer than `min`.
pub fn compose(f: &Facts, min: usize, max: usize) -> Option<String> {
    let house = |h: House| crate::school::data::house_name(h);
    let mut lines: Vec<String> = vec![];
    let cup = match f.cup.as_slice() {
        [] => String::new(),
        [(a, pa)] => format!("House Cup: {} lead with {pa:.0} points a head.", house(*a)),
        [(a, pa), (b, pb), ..] => format!("House Cup: {} lead with {pa:.0} points a head, {} next with {pb:.0}.", house(*a), house(*b)),
    };
    let duel = match &f.notes.champion {
        Some((c, Some(r))) => format!("{c} won the Duelling Club, beating {r} in the final."),
        Some((c, None)) => format!("{c} won the Duelling Club."),
        None => String::new(),
    };
    lines.push([cup, duel].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" "));
    lines.push(f.tale.clone().unwrap_or_default());
    lines.push(f.notes.cleared.iter().rev().take(2).map(|(t, who)| format!("{t} cleared by {}.", names_line(who))).collect::<Vec<_>>().join(" "));
    // Lore-loop §4: the Relief Fund's givers, by name (the most recent fund).
    if let Some((t, who, pot, goal, ended)) = f.notes.relief.last() {
        lines.push(if *ended {
            format!("The Relief Fund ended the {t} early, thanks to {}.", names_line(who))
        } else {
            format!("{} gave {pot} of {goal} g to the Relief Fund against the {t}.", names_line(who))
        });
    }
    // rc78: the house banners' givers, by name.
    lines.push(banner_line(&f.notes.banners));
    // Lore-loop §7: a lost badge is public, by name.
    lines.push(match f.notes.stripped.as_slice() {
        [] => String::new(),
        [one] => format!("{one} has lost the prefect's badge for the rest of the term."),
        many => format!("{} have lost the prefect's badge for the rest of the term.", names_line(many)),
    });
    if let Some((h, title, n)) = &f.project {
        lines.push(format!("{} gave most to {title} this week: {n} goods.", house(*h)));
    }
    let mv = |(i, p, m): &(String, u32, u32), dir: &str| format!("{i} {dir} {p} g (7-day median {m} g)");
    lines.push(match (&f.riser, &f.faller) {
        (Some(r), Some(l)) => format!("On the Exchange, {}; {}.", mv(r, "rose to"), mv(l, "fell to")),
        (Some(r), None) => format!("On the Exchange, {}.", mv(r, "rose to")),
        (None, Some(l)) => format!("On the Exchange, {}.", mv(l, "fell to")),
        (None, None) => String::new(),
    });
    lines.push(f.event.clone().unwrap_or_default());
    lines.push(match f.heat {
        0 => String::new(),
        h if h >= f.lie_low_at.max(1) => "The Ministry has the Hog's Head alley watched, and its night trade has gone quiet.".to_owned(),
        _ => "Aurors were seen in the Hog's Head alley.".to_owned(),
    });
    lines.retain(|l| !l.trim().is_empty());
    lines.truncate(max.max(1));
    (lines.len() >= min.max(1)).then(|| lines.join("\n"))
}

/// The biggest riser and faller of `movers` (item, recent, median) past `frac` of the median.
pub fn pick_movers(movers: &[(String, u32, u32)], frac: f32) -> (Option<(String, u32, u32)>, Option<(String, u32, u32)>) {
    let ratio = |m: &(String, u32, u32)| m.1 as f32 / m.2.max(1) as f32;
    let label = |m: &(String, u32, u32)| (crate::quests::model::item_label(&m.0), m.1, m.2);
    let up = movers.iter().filter(|m| ratio(m) >= 1.0 + frac).max_by(|a, b| ratio(a).total_cmp(&ratio(b))).map(label);
    let down = movers.iter().filter(|m| ratio(m) <= 1.0 - frac).min_by(|a, b| ratio(a).total_cmp(&ratio(b))).map(label);
    (up, down)
}

/// The house that gave most since `before` (a new term starts from zero): (house, goods).
pub fn top_giver(totals: [u32; 4], before: [u32; 4]) -> Option<(House, u32)> {
    let gave = |i: usize| if totals[i] >= before[i] { totals[i] - before[i] } else { totals[i] };
    (0..4).map(|i| (House::ALL[i], gave(i))).filter(|g| g.1 > 0).max_by_key(|g| (g.1, std::cmp::Reverse(g.0 as usize)))
}

type StateLoad = Mutex<mpsc::Receiver<anyhow::Result<Vec<(String, String)>>>>;

#[derive(Resource, Default)]
pub struct Prophet {
    pub loaded: bool,
    loading: Option<StateLoad>,
    pub issue: Option<Issue>,
    /// Players handed the current issue this session.
    delivered: HashSet<Entity>,
    /// rc161: players whose paper waits for their starter tour, and since when (real s) ([`owl_waits`]).
    held: std::collections::HashMap<Entity, f32>,
    /// The happening whose clear was noted (its end time's bits).
    noted: Option<u32>,
    /// Issues printed / skipped since start (tests, logs).
    pub printed: u32,
}

fn load(store: Option<Res<Store>>, mut pr: ResMut<Prophet>) {
    if pr.loaded {
        return;
    }
    let Some(store) = store.as_deref() else {
        pr.loaded = true;
        return;
    };
    match pr.loading.take() {
        None => pr.loading = Some(Mutex::new(store.call(|r| r.world_state()))),
        Some(rx) => {
            let got = rx.lock().map(|r| r.try_recv()).unwrap_or(Err(mpsc::TryRecvError::Disconnected));
            match got {
                Err(mpsc::TryRecvError::Empty) => pr.loading = Some(rx),
                Ok(Ok(rows)) => {
                    for (k, v) in rows {
                        if k == WS_ISSUE {
                            pr.issue = serde_json::from_str(&v).ok();
                        } else if k == WS_NOTES
                            && let Ok(n) = serde_json::from_str::<Notes>(&v)
                        {
                            let mut g = notes();
                            if g.0.champion.is_none() {
                                g.0.champion = n.champion;
                            }
                            for s in n.stripped {
                                if !g.0.stripped.contains(&s) {
                                    g.0.stripped.insert(0, s);
                                }
                            }
                            for b in n.banners {
                                match g.0.banners.iter_mut().find(|x| x.0 == b.0 && x.1 == b.1) {
                                    Some(x) => x.2 = x.2.max(b.2),
                                    None => g.0.banners.insert(0, b),
                                }
                            }
                            for r in n.relief {
                                if !g.0.relief.iter().any(|x| x.0 == r.0) {
                                    g.0.relief.insert(0, r);
                                }
                            }
                            let newer = std::mem::take(&mut g.0.cleared);
                            g.0.cleared = n.cleared.into_iter().chain(newer).collect();
                        }
                    }
                    pr.loaded = true;
                    info!("prophet: last issue {}", pr.issue.as_ref().map_or("none".to_owned(), |i| format!("#{} ({} line(s))", i.n, i.text.lines().count())));
                }
                other => error!("prophet: loading world_state failed ({:?}); the paper waits", other.err()),
            }
        }
    }
}

/// A raid that reaches its goal is news: its title and who took part.
fn watch_clears(happenings: Option<Res<Happenings>>, mut pr: ResMut<Prophet>, names: Query<&PlayerName>) {
    let Some(r) = happenings.as_deref().and_then(|h| h.current.as_ref()).filter(|r| r.paid) else { return };
    if !matches!(r.kind, Kind::Incursion { .. } | Kind::PoacherRaid) || pr.noted == Some(r.ends_at.to_bits()) {
        return;
    }
    pr.noted = Some(r.ends_at.to_bits());
    note_cleared(r.kind.title(), r.joined.iter().filter_map(|e| names.get(*e).ok()).map(|n| n.0.clone()).collect());
}

/// Prints an issue when its week comes, and saves the week's notes when they change.
fn print(
    time: Res<Time<Real>>,
    store: Option<Res<Store>>,
    mut pr: ResMut<Prophet>,
    clock: Option<Res<crate::clock::GameClock>>,
    ledger: Option<Res<crate::school::house::HouseLedger>>,
    projects: Option<Res<crate::school::house::Projects>>,
    events: Option<Res<MarketEvents>>,
    market: Option<Res<crate::economy::exchange::Market>>,
    tale: Option<Res<crate::tale::Tale>>,
    mut next: Local<f32>,
) {
    let t = time.elapsed_secs();
    if !enabled() || !pr.loaded || t < SETTLE_S.max(*next) {
        return;
    }
    *next = t + 1.0;
    let unix = now();
    if let Some(store) = store.as_deref() {
        let mut g = notes();
        if std::mem::take(&mut g.1)
            && let Ok(v) = serde_json::to_string(&g.0)
        {
            store.save("prophet notes", move |r| r.set_world_state(WS_NOTES, Some(&v), now()));
        }
    }
    let every = every_s(clock.as_deref().map_or(crate::clock::SCALE.get(), |c| c.scale));
    let n = unix.div_euclid(every);
    if pr.issue.as_ref().is_some_and(|i| i.n >= n) {
        return;
    }
    let before = pr.issue.clone().unwrap_or_default();
    let since = if before.printed_at > 0 { before.printed_at } else { unix - every };
    let mut totals = [0u32; 4];
    let mut title = String::new();
    if let Some(p) = projects.as_deref().filter(|p| p.loaded && crate::school::house::projects_enabled())
        && let Some(def) = &p.def
    {
        title = def.title.clone();
        for (i, h) in p.houses.iter().enumerate() {
            totals[i] = h.items.values().sum();
        }
    }
    let mut cup: Vec<(House, f32)> = ledger.as_deref().map(|l| l.standings.rows.iter().filter(|r| r.points > 0).map(|r| (r.house, r.per_capita)).collect()).unwrap_or_default();
    cup.sort_by(|a, b| b.1.total_cmp(&a.1));
    let movers = market.as_deref().filter(|m| m.loaded).map(|m| m.movers(since, unix, crate::economy::exchange::MEDIAN_MIN_TRADES.get() as usize)).unwrap_or_default();
    let (riser, faller) = pick_movers(&movers, MOVE_FRAC.get());
    let facts = Facts {
        cup,
        notes: std::mem::take(&mut notes().0),
        project: top_giver(totals, before.projects).filter(|_| !title.is_empty()).map(|(h, g)| (h, title.clone(), g)),
        riser,
        faller,
        event: events.as_deref().and_then(|e| e.active.iter().map(|a| a.0).find(|e| crate::worldloop::announced(*e))).map(|e| e.text().to_owned()),
        heat: crate::contraband::heat(),
        lie_low_at: crate::contraband::SMUGGLER.get().0.lie_low_at,
        tale: tale.as_deref().and_then(|t| t.prophet_line()),
    };
    let text = compose(&facts, MIN_LINES.get() as usize, MAX_LINES.get() as usize).unwrap_or_default();
    pr.printed += 1;
    if text.is_empty() {
        info!("prophet: issue #{n} skipped (a quiet week)");
    } else {
        info!("prophet: issue #{n} printed: {}", text.replace('\n', " | "));
    }
    let issue = Issue { n, printed_at: unix, text, projects: totals };
    if let Some(store) = store.as_deref()
        && let (Ok(v), Ok(nv)) = (serde_json::to_string(&issue), serde_json::to_string(&Notes::default()))
    {
        store.save("prophet issue", move |r| {
            r.set_world_state(WS_ISSUE, Some(&v), now())?;
            r.set_world_state(WS_NOTES, Some(&nv), now())
        });
    }
    notes().1 = false;
    pr.issue = Some(issue);
    pr.delivered.clear();
}

/// rc161: a new character's paper waits until their starter tour is done (and [`OWL_AFTER_TOUR_S`] more, past the
/// tour's complete banner and reward toast), so the owl toast never lands on the welcome hint at spawn. It waits at most
/// [`OWL_HOLD_MAX_S`] of a session (a tour left unfinished doesn't keep the paper away for good), and not at all for a
/// character with no tour under way. `OPENHL_OWL_AFTER_TOUR=0`: delivered at login as before.
pub fn owl_waits(book: Option<&crate::quests::model::Book>, loaded: bool, now: i64, held_s: f32) -> bool {
    if !shared::social::env_on("OPENHL_OWL_AFTER_TOUR") || held_s >= OWL_HOLD_MAX_S {
        return false;
    }
    if !loaded {
        return true;
    }
    match book.and_then(|b| b.entries.get(TOUR)) {
        Some(e) if e.state == shared::quests::QuestState::Completed => e.completed_at.is_some_and(|t| now < t + OWL_AFTER_TOUR_S),
        Some(_) => true,
        None => false,
    }
}

/// The starter tour's quest id (`quests::content`).
const TOUR: &str = "starter_tour";
/// Seconds after the tour completes before the held paper goes out.
pub const OWL_AFTER_TOUR_S: i64 = 30;
/// The longest a session holds the paper for the tour (s).
pub const OWL_HOLD_MAX_S: f32 = 1200.0;

/// The current issue to everyone online who hasn't had it this session (at print and at login).
fn deliver(
    store: Option<Res<Store>>,
    mut pr: ResMut<Prophet>,
    ids: Option<ResMut<crate::owlpost::MailIds>>,
    players: Query<(Entity, &Persisted, Option<&crate::quests::Quester>), With<ServerPlayer>>,
    time: Option<Res<Time<Real>>>,
) {
    let (Some(store), Some(mut ids)) = (store.as_deref(), ids) else { return };
    if !enabled() || !crate::owlpost::enabled() {
        return;
    }
    let Some(issue) = pr.issue.clone().filter(|i| !i.text.is_empty()) else { return };
    let mut seen = HashSet::new();
    let t = time.as_deref().map_or(0.0, |t| t.elapsed_secs());
    for (e, p, quester) in &players {
        seen.insert(e);
        if p.frozen || p.character_id <= 0 || pr.delivered.contains(&e) {
            continue;
        }
        let since = *pr.held.entry(e).or_insert(t);
        if owl_waits(quester.map(|q| &q.book), quester.is_none_or(|q| q.loaded), now(), t - since) {
            continue;
        }
        pr.held.remove(&e);
        pr.delivered.insert(e);
        let character = p.character_id;
        let row = MailRow { id: ids.mint(), sender_id: None, sender_name: SENDER.to_owned(), recipient_id: character, kind: KIND.to_owned(), text: issue.text.clone(), sent_at: issue.printed_at, deliver_at: now(), ..Default::default() };
        let n = issue.n;
        store.exec(move |r| match r.commit_mail(0, character, None, &MailOp::Issue(row.clone()), now()) {
            Ok(true) => info!("prophet: issue #{n} to character {character}"),
            Ok(false) => {}
            Err(e) => error!("prophet: issue #{n} to character {character} not stored: {e:#}"),
        });
    }
    pr.delivered.retain(|e| seen.contains(e));
    pr.held.retain(|e, _| seen.contains(e));
}

pub struct ProphetPlugin;

impl Plugin for ProphetPlugin {
    fn build(&self, app: &mut App) {
        info!("prophet: {}", if enabled() { format!("on (every {} s)", every_s(crate::clock::SCALE.get())) } else { "off (OPENHL_PROPHET=0)".to_owned() });
        app.init_resource::<Prophet>().add_systems(Update, (load, watch_clears, print, deliver).chain());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quiet() -> Facts {
        Facts { lie_low_at: 4, ..Default::default() }
    }

    #[test]
    fn a_quiet_week_has_no_paper() {
        assert_eq!(compose(&quiet(), 2, 6), None);
        let one = Facts { heat: 1, ..quiet() };
        assert_eq!(compose(&one, 2, 6), None, "one line is not an issue");
        assert_eq!(compose(&one, 1, 6).as_deref(), Some("Aurors were seen in the Hog's Head alley."));
    }

    #[test]
    fn an_issue_reads_the_week() {
        let f = Facts {
            cup: vec![(House::Hufflepuff, 412.4), (House::Gryffindor, 380.0)],
            notes: Notes { champion: Some(("Ada".into(), Some("Bea".into()))), cleared: vec![("Goblin Raid".into(), vec!["Cy".into(), "Di".into(), "Ed".into(), "Fi".into()])], relief: vec![], stripped: vec![], banners: vec![] },
            project: Some((House::Ravenclaw, "Stock the Hospital Wing".into(), 37)),
            riser: Some(("Moonstone".into(), 7, 4)),
            faller: None,
            event: Some("Ranrok's loyalists are stirring.".into()),
            heat: 5,
            lie_low_at: 4,
            tale: None,
        };
        let text = compose(&f, 2, 6).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 6);
        assert_eq!(lines[0], "House Cup: Hufflepuff lead with 412 points a head, Gryffindor next with 380. Ada won the Duelling Club, beating Bea in the final.");
        assert_eq!(lines[1], "Goblin Raid cleared by Cy, Di and 2 others.");
        assert_eq!(lines[2], "Ravenclaw gave most to Stock the Hospital Wing this week: 37 goods.");
        assert_eq!(lines[3], "On the Exchange, Moonstone rose to 7 g (7-day median 4 g).");
        assert!(lines[5].contains("gone quiet"), "heat at the smuggler's lie-low mark");
        assert!(text.chars().count() <= shared::trade::MAIL_MAX_TEXT, "fits a letter: {}", text.chars().count());
        assert_eq!(compose(&f, 2, 3).unwrap().lines().count(), 3, "at most max lines");
    }

    #[test]
    fn the_relief_funds_givers_are_named() {
        let mut f = quiet();
        f.notes.relief = vec![("Dragon Pox Scare".into(), vec!["Ada".into(), "Bea".into()], 200, 200, true)];
        f.heat = 1;
        let text = compose(&f, 2, 6).unwrap();
        assert!(text.contains("The Relief Fund ended the Dragon Pox Scare early, thanks to Ada and Bea."), "{text}");
        f.notes.relief[0].4 = false;
        f.notes.relief[0].2 = 80;
        assert!(compose(&f, 2, 6).unwrap().contains("Ada and Bea gave 80 of 200 g to the Relief Fund against the Dragon Pox Scare."));
        let old = r#"{"champion":null,"cleared":[]}"#;
        assert!(serde_json::from_str::<Notes>(old).unwrap().relief.is_empty(), "RC64's stored notes still load");
    }

    /// Lore-loop §7: a prefect who lost the badge is printed by name, nothing more.
    #[test]
    fn a_lost_badge_is_printed() {
        let mut f = quiet();
        f.heat = 1;
        f.notes.stripped = vec!["Ada".into()];
        let text = compose(&f, 2, 6).unwrap();
        assert!(text.contains("Ada has lost the prefect's badge for the rest of the term."), "{text}");
        assert!(!text.contains("Dark"), "the name only: {text}");
        f.notes.stripped.push("Bea".into());
        assert!(compose(&f, 2, 6).unwrap().contains("Ada and Bea have lost the prefect's badge"));
        assert!(serde_json::from_str::<Notes>(r#"{"champion":null,"cleared":[],"relief":[]}"#).unwrap().stripped.is_empty(), "rc73's stored notes still load");
    }

    /// Lore-loop §8: the tale's act is one line, second after the Cup (kept when the issue is full).
    #[test]
    fn the_tale_is_printed() {
        let mut f = quiet();
        f.tale = Some(crate::tale::line(crate::tale::TaleId::Ranrok, 2, 41.0, true));
        f.cup = vec![(House::Hufflepuff, 10.0)];
        f.notes.cleared = vec![("Goblin Raid".into(), vec!["Ada".into()])];
        f.riser = Some(("Moonstone".into(), 7, 4));
        f.event = Some("Ranrok's loyalists are stirring.".into());
        f.heat = 1;
        f.project = Some((House::Ravenclaw, "Rethread the Enchanted Loom".into(), 9));
        let text = compose(&f, 2, 6).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[1], "Goblin raiders struck on the roads this week. Threat 41.");
        assert_eq!(lines.iter().filter(|l| l.contains("Threat")).count(), 1, "one line an issue");
        assert_eq!(compose(&Facts { tale: f.tale.clone(), ..quiet() }, 2, 6), None, "the tale alone is not an issue");
    }

    #[test]
    fn movers_givers_and_the_week() {
        let m = vec![("Moonstone".to_owned(), 7, 4), ("Spider_Fang".to_owned(), 3, 5), ("Wiggenweld".to_owned(), 10, 10)];
        let (up, down) = pick_movers(&m, 0.15);
        assert_eq!(up.map(|u| (u.1, u.2)), Some((7, 4)));
        assert_eq!(down.map(|d| (d.1, d.2)), Some((3, 5)));
        assert_eq!(pick_movers(&m[2..], 0.15), (None, None), "a steady price is no news");
        assert_eq!(top_giver([10, 50, 5, 0], [10, 20, 0, 0]), Some((House::ALL[1], 30)));
        assert_eq!(top_giver([3, 0, 0, 0], [40, 0, 0, 0]), Some((House::ALL[0], 3)), "a new term starts from zero");
        assert_eq!(top_giver([1, 2, 3, 4], [1, 2, 3, 4]), None);
        assert_eq!(every_s(0.5), 20_160, "a game week at clock.scale 0.5: 5.6 h");
        assert_eq!(every_s(0.0), 20_160, "a paused clock still prints");
    }

    #[test]
    fn notes_survive_as_json() {
        let n = Notes { champion: Some(("Ada".into(), None)), cleared: vec![("Poacher Raid".into(), vec!["Bea".into()])], relief: vec![], stripped: vec!["Cy".into()], banners: vec![] };
        let v = serde_json::to_string(&n).unwrap();
        assert_eq!(serde_json::from_str::<Notes>(&v).unwrap(), n);
        let i = Issue { n: 3, printed_at: 9, text: "a\nb".into(), projects: [1, 2, 3, 4] };
        assert_eq!(serde_json::from_str::<Issue>(&serde_json::to_string(&i).unwrap()).unwrap(), i);
    }

    /// rc161: a new character's paper waits for the starter tour, then 30 s; never longer than the session cap, and
    /// not at all with no tour under way.
    #[test]
    fn a_new_characters_paper_waits_for_the_tour() {
        use crate::quests::model::{Book, Entry};
        use shared::quests::QuestState;
        let tour = |state, completed_at| {
            let mut b = Book::default();
            b.entries.insert(TOUR.into(), Entry { def: TOUR.into(), period: String::new(), state, counts: vec![0; 3], completed_at });
            b
        };
        let active = tour(QuestState::Active, None);
        assert!(owl_waits(Some(&active), true, 1_000, 0.0), "tour under way: wait");
        assert!(!owl_waits(Some(&active), true, 1_000, OWL_HOLD_MAX_S), "capped");
        assert!(owl_waits(None, false, 1_000, 0.0), "book still loading: wait");
        let done = tour(QuestState::Completed, Some(1_000));
        assert!(owl_waits(Some(&done), true, 1_000 + OWL_AFTER_TOUR_S - 1, 0.0), "just completed: let the banner play");
        assert!(!owl_waits(Some(&done), true, 1_000 + OWL_AFTER_TOUR_S, 0.0));
        assert!(!owl_waits(Some(&Book::default()), true, 1_000, 0.0), "no tour (an older character): at login");
        assert!(!owl_waits(None, true, 1_000, 0.0), "no quest book: at login");
    }

    /// The paper's systems initialise and run in a World with a real store: an issue prints after the
    /// settle time and reaches an online player's inbox once.
    #[test]
    fn prophet_systems_initialise_and_deliver() {
        let (store, _thread) = Store::spawn(Box::new(crate::store::sqlite::SqliteRepo::memory().unwrap()));
        let chr = store
            .call_blocking(|r| {
                let a = r.create_account("prophet_acct", "h", 1).unwrap().unwrap();
                r.save_character(a.id, "Ada", &shared::appearance::Appearance::default(), 1).unwrap().unwrap()
            })
            .unwrap();
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(store.clone()).init_resource::<crate::owlpost::MailIds>().init_resource::<MarketEvents>().add_plugins(ProphetPlugin);
        let link = app.world_mut().spawn_empty().id();
        app.world_mut().spawn((ServerPlayer { link, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None }, Persisted::new(1, chr, 0.0, None, 60.0)));
        // The world_state load is answered by the store thread: wait for it (a few frames on SQLite,
        // a few milliseconds on Postgres), at most 5 s.
        let t0 = std::time::Instant::now();
        while !app.world().resource::<Prophet>().loaded && t0.elapsed() < std::time::Duration::from_secs(5) {
            app.update();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(app.world().resource::<Prophet>().loaded);
        // Two lines' worth of news, then the settle time passes.
        app.world_mut().resource_mut::<MarketEvents>().active.push((crate::quests::happenings::MarketEvent::DragonPox, i64::MAX));
        note_champion("Ada", None);
        app.world_mut().resource_mut::<Time<Real>>().advance_by(std::time::Duration::from_secs_f32(SETTLE_S + 1.0));
        for _ in 0..3 {
            app.update();
        }
        let pr = app.world().resource::<Prophet>();
        assert_eq!(pr.printed, 1);
        assert!(pr.issue.as_ref().is_some_and(|i| i.text.contains("Duelling Club")), "{:?}", pr.issue);
        let inbox = store.call_blocking(move |r| r.load_inbox(chr, now() + 5).unwrap()).unwrap();
        assert_eq!(inbox.iter().filter(|m| m.kind == KIND && m.sender_name == SENDER).count(), 1, "{inbox:?}");
        let ws = store.call_blocking(|r| r.world_state().unwrap()).unwrap();
        assert!(ws.iter().any(|(k, _)| k == WS_ISSUE));
    }
}
