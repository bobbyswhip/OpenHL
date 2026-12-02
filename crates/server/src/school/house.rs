//! House points and the House Cup (docs/design/progression.md §1A.6, §4.2).
//!
//! - **One ledger** (`house_points`, every row with an idempotency key, written in the same
//!   transaction as the event that earned or lost it). Gains count toward the Cup up to
//!   [`HP_WEEK_CAP`] per player per real week (the rest still shows on the personal tally);
//!   losses always count (curfew losses have their own weekly cap, `curfew`).
//! - **The Cup is per capita**: a house's counted points this term ÷ its active members
//!   (characters of the house who logged in this term) × 100, so the biggest house doesn't win
//!   by population. Terms are 4 real weeks.
//! - **Everyone sees the same standings**: recomputed from the store after every change
//!   (debounced) and broadcast as [`HouseStandings`]; a joining player gets them at once.
//!   Unpersisted players (`--no-db`, dev bots) are tallied in memory on top.
//! - **End of term**: the winner is recorded in `world_state` (`school:cup:<term>`) and announced.

use std::sync::{Mutex, mpsc};

use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{
    appearance::House,
    crafts::ProjectPerk,
    net::ReliableChannel,
    school::*,
};

use super::{Student, commit, data::house_name};
use crate::{ServerPlayer, store::Store, store::school::SchoolOp};

#[derive(Resource, Default)]
pub struct HouseLedger {
    pub standings: HouseStandings,
    /// Something changed: recompute + broadcast (at most every 2 s).
    pub dirty: bool,
    next_refresh: f32,
    pending: Option<Mutex<mpsc::Receiver<(i64, Vec<(String, i64, i64)>, Option<String>)>>>,
    /// Unpersisted players' points this term, by house index.
    mem_points: [i64; 4],
    /// Players to send the standings to now (joined, asked).
    pub resend: Vec<Entity>,
    term: Option<i64>,
}

impl HouseLedger {
    /// A house points award (or loss) for `st`: updates the tallies and returns the ledger op to
    /// commit with the event that caused it.
    pub fn award(&mut self, st: &mut Student, delta: i32, reason: &str, reference: &str, idem: String) -> SchoolOp {
        let counted = if delta > 0 { delta.min((HP_WEEK_CAP.get() - st.hp_week).max(0)) } else { delta };
        if delta > 0 {
            st.hp_week += counted;
        }
        st.hp_term += counted;
        st.dirty = true;
        if st.ids.is_none() {
            self.mem_points[st.house as usize] += counted as i64;
        }
        self.dirty = true;
        let now = crate::store::now();
        SchoolOp::HousePoints { house: house_name(st.house).into(), term: term_of(now), week: utc_week(now), delta, counted, reason: reason.into(), reference: reference.into(), idem }
    }

    pub fn print(&self) {
        println!("House Cup, term {} (ends in {:.1} days):", self.standings.term, (self.standings.term_ends_unix - crate::store::now()) as f32 / 86_400.0);
        for r in &self.standings.rows {
            println!("  {:<11} {:>6} points, {:>3} active members, {:>8.1} per capita", house_name(r.house), r.points, r.members, r.per_capita);
        }
        if let Some(w) = self.standings.last_winner {
            println!("  last term's Cup: {}", house_name(w));
        }
    }
}

pub fn tick(
    time: Res<Time<Real>>,
    store: Option<Res<Store>>,
    mut ledger: ResMut<HouseLedger>,
    new_players: Query<Entity, Added<Student>>,
    students: Query<(&ServerPlayer, &Student)>,
    mut links: Query<&mut MessageSender<HouseStandings>, With<ClientOf>>,
    mut events: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
) {
    let now_s = time.elapsed_secs();
    let now = crate::store::now();
    let term = term_of(now);
    for e in &new_players {
        ledger.resend.push(e);
        // A login changes the active-member counts (the per-capita denominator).
        ledger.dirty = true;
    }
    // A new term: last term's winner, recorded once and announced.
    if ledger.term != Some(term) {
        let first = ledger.term.is_none();
        ledger.term = Some(term);
        ledger.dirty = true;
        if !first {
            ledger.mem_points = [0; 4];
            let winner = ledger.standings.leader;
            if let Some(w) = winner {
                for (sp, _) in &students {
                    super::event(&mut events, sp.link, SchoolEventKind::Announcement, format!("End of term: {} wins the House Cup! The Great Hall is dressed in their colours.", house_name(w)), 0);
                }
                if let Some(store) = store.as_deref() {
                    let (t, h) = (term - 1, house_name(w).to_owned());
                    store.save("house cup winner", move |r| r.set_world_state(&format!("school:cup:{t}"), Some(&h), crate::store::now()));
                }
                info!("school: term {} over — {} wins the House Cup", term - 1, house_name(w));
            }
        }
    }
    // Refresh from the store.
    if let Some(rx) = &ledger.pending {
        let got = rx.lock().unwrap_or_else(|e| e.into_inner()).try_recv();
        if let Ok((t, rows, winner)) = got {
            ledger.pending = None;
            let mem = ledger.mem_points;
            ledger.standings = standings(t, &rows, mem, &students, winner.as_deref().and_then(super::data::house_from_name));
            info!(
                "school: House Cup term {t}: {}",
                ledger.standings.rows.iter().map(|r| format!("{} {} pts / {} = {:.0}", house_name(r.house), r.points, r.members, r.per_capita)).collect::<Vec<_>>().join(", ")
            );
            for (sp, _) in &students {
                if let Ok(mut tx) = links.get_mut(sp.link) {
                    tx.send::<ReliableChannel>(ledger.standings.clone());
                }
            }
            ledger.resend.clear();
        }
    } else if ledger.dirty && now_s >= ledger.next_refresh {
        ledger.dirty = false;
        ledger.next_refresh = now_s + 2.0;
        match store.as_deref() {
            Some(store) => {
                let rx = store.call(move |r| {
                    let rows = r.house_totals(term).unwrap_or_default();
                    let winner = r.world_state().ok().and_then(|ws| ws.into_iter().find(|(k, _)| *k == format!("school:cup:{}", term - 1)).map(|(_, v)| v));
                    (term, rows, winner)
                });
                ledger.pending = Some(Mutex::new(rx));
            }
            None => {
                let mem = ledger.mem_points;
                ledger.standings = standings(term, &[], mem, &students, None);
                for (sp, _) in &students {
                    if let Ok(mut tx) = links.get_mut(sp.link) {
                        tx.send::<ReliableChannel>(ledger.standings.clone());
                    }
                }
                ledger.resend.clear();
            }
        }
    }
    // Joiners / requests between refreshes get the current standings.
    if ledger.pending.is_none() && !ledger.resend.is_empty() && ledger.standings.term != 0 {
        let s = ledger.standings.clone();
        for e in std::mem::take(&mut ledger.resend) {
            if let Ok((sp, _)) = students.get(e)
                && let Ok(mut tx) = links.get_mut(sp.link)
            {
                tx.send::<ReliableChannel>(s.clone());
            }
        }
    } else if ledger.standings.term == 0 && !ledger.dirty && ledger.pending.is_none() {
        ledger.dirty = true;
    }
}

/// Store rows (persisted) + the in-memory tallies of unpersisted players online.
fn standings(term: i64, rows: &[(String, i64, i64)], mem: [i64; 4], students: &Query<(&ServerPlayer, &Student)>, last_winner: Option<House>) -> HouseStandings {
    let mut out = vec![];
    for h in House::ALL {
        let (mut points, mut members) = rows.iter().find(|r| super::data::house_from_name(&r.0) == Some(h)).map_or((0, 0), |r| (r.1, r.2));
        points += mem[h as usize];
        members += students.iter().filter(|(_, s)| s.house == h && s.ids.is_none()).count() as i64;
        let per_capita = if members > 0 { points as f32 / members as f32 * 100.0 } else { 0.0 };
        out.push(HouseRow { house: h, points: points as i32, members: members as u32, per_capita });
    }
    out.sort_by(|a, b| b.per_capita.total_cmp(&a.per_capita).then(b.points.cmp(&a.points)));
    let leader = out.first().filter(|r| r.points > 0).map(|r| r.house);
    HouseStandings { term, term_ends_unix: term_end(term), rows: out, leader, last_winner }
}

// ---------------------------------------------------------------------------
// House projects (economy Stage F, docs/design/economy.md §8, §11.1 #7)
// ---------------------------------------------------------------------------
//
// Each term every house gets the same HL-flavoured project (the term picks it from
// [`PROJECTS`]) and fills it with **materials only**: galleons never buy house points. Each
// [`ProjectDef::per_hp`] units donated pay a house point (within [`PROJECT_HP_WEEK_CAP`] per
// character per week, and the Cup's own `school.hp_week_cap`). The donation that meets every need
// finishes the project: every contributor gets its title and the whole server hears of it, and
// until the term ends the house has the project's perk ([`Projects::perk`], `shared::crafts::ProjectPerk`):
// the Greenhouses' pots grow faster, the Potions Classroom's brews finish sooner, the Hospital Wing's
// nurse gives a hurt member a Wiggenweld a day ([`nurse_perk`]). Read from the stored finish, so it
// survives a restart; nothing it gives can be sold.
// rc121: donations are taken only at the donor's own house chest ([`chest_refusal`]).
// Escape: `OPENHL_HOUSE_PROJECTS=0` (no projects; donations refused).

pub mod project_tuning {
    shared::tunables! {
        prefix = "school";
        /// The house projects, one per term in turn: `id|Title|item:units+item:units|units per house
        /// point`, separated by `;` (HL item ids).
        /// rc76 (launch audit A10): with the Room of Requirement closed nothing regrows beast by-products, so
        /// the Loom's became wild and dungeon goods of the same shop value (10,800 g). Fertiliser stays: Florence
        /// Green and Timothy Teasdale sell it (HL's own stock).
        /// rc120: the Potions Classroom also takes the open world's surplus fight drops, Wolf hair 1000 and Dugbog
        /// pellets 100: about 40 fighter-hours each, as Stench of the Dead's 150. House points only, never gold.
        /// rc126 (no dead ends): since rc124 kept beasts regrow their by-products outside the Room, and with the
        /// Loom closed nothing else took them, so the Loom's project takes HL's Loom by-products again
        /// (`GearStatUpgrade`, `GearTraitRecipeDefinition`) with its Moonstone; its Stench of the Dead and Troll
        /// Mucus moved to the Potions Classroom (HL potion ingredients), its Knotgrass to the Greenhouses.
        /// rc127: no Timber: HL places no wood node in its levels (0 in the sweep) and no shop or loot gives it, so
        /// rc126's Timber 100 could never be filled and the Greenhouses could never finish.
        /// rc150: the Potions Classroom also takes Dittany 200 (Wiggenweld's herb), so a grower's surplus earns house
        /// points. `OPENHL_PROJECT_DITTANY=0` leaves it out of this default.
        #[prop()]
        pub static PROJECTS: String = "greenhouses|Restore the Greenhouses|Dittany_Byproduct:400+Mandrake_Byproduct:60+Fertiliser:50+Knotgrass_Byproduct:60|5;hospital|Stock the Hospital Wing|WoundCleaning:300+Edurus:100|3;potions|Restock the Potions Classroom|LeechJuice:200+Spider_Fang:150+AshwinderEggs:100+Wolf_Byproduct:1000+Dugbog_Pellet:100+StenchOfTheDead:150+TrollMucus:150+Dittany_Byproduct:200|5;loom|Rethread the Enchanted Loom|Moonstone:400+Jobberknoll_Byproduct:300+Mooncalf_Byproduct:300+Puffskein_Byproduct:150+Fwooper_Byproduct:100+Diricawl_Byproduct:100+Niffler_Byproduct:60+Kneazle_Byproduct:60+Toad_Byproduct:60+Graphorn_Byproduct:30+Hippogriff_Byproduct:30+Unicorn_Byproduct:30+Thestral_Byproduct:45+Phoenix_Byproduct:5|5".to_owned();
        /// House points one character's donations may earn in a week.
        #[prop(min = 0.0)]
        pub static PROJECT_HP_WEEK_CAP: u32 = 60;
        /// rc130: the active members a house project is sized for. Above 0, each need is multiplied by the
        /// house's active members (as the House Cup counts them, taken once when its term's project starts and
        /// stored with it) ÷ this, within 0.5×–3×, rounded up. 0: every house gets the needs as written.
        #[prop(min = 0.0)]
        pub static PROJECT_MEMBERS: u32 = 0;
        /// A finished Greenhouses project: until the term ends, its house's pots grow this share faster.
        #[prop(min = 0.0, max = 0.5)]
        pub static PERK_GROW_CUT: f32 = 0.10;
        /// A finished Potions Classroom project: until the term ends, its house's brews finish this share sooner.
        #[prop(min = 0.0, max = 0.5)]
        pub static PERK_BREW_CUT: f32 = 0.10;
        /// A finished Hospital Wing project: until the term ends, a hurt member of its house who comes to the
        /// Hospital Wing is given a Wiggenweld Potion, drunk on the spot (never carried), once per account per UTC
        /// day. false: no free potion.
        #[prop()]
        pub static PERK_NURSE: bool = true;
    }
}
pub use project_tuning::{PERK_BREW_CUT, PERK_GROW_CUT, PERK_NURSE, PROJECT_HP_WEEK_CAP, PROJECT_MEMBERS, PROJECTS};

/// `OPENHL_HOUSE_PROJECTS=0`: no house projects.
pub fn projects_enabled() -> bool {
    shared::social::env_on("OPENHL_HOUSE_PROJECTS")
}

/// One project from [`PROJECTS`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectDef {
    pub id: String,
    pub title: String,
    pub needs: Vec<(String, u32)>,
    /// Units per house point.
    pub per_hp: u32,
}

impl ProjectDef {
    /// The contributors' title.
    pub fn reward_title(&self) -> String {
        format!("Benefactor: {}", self.title)
    }

    /// rc130: the project for a house of `members` active members when projects are sized for `sized_for`
    /// ([`PROJECT_MEMBERS`]): each need × members ÷ sized_for within 0.5×–3×, rounded up, at least 1. Unchanged
    /// when `sized_for` is 0 or the house has no count.
    pub fn scaled(&self, members: Option<u32>, sized_for: u32) -> ProjectDef {
        let Some(m) = members.filter(|_| sized_for > 0) else { return self.clone() };
        // Exact integer ratio, clamped: (num, den).
        let (num, den) = if 2 * m as u64 <= sized_for as u64 {
            (1, 2)
        } else if m as u64 >= 3 * sized_for as u64 {
            (3, 1)
        } else {
            (m as u64, sized_for as u64)
        };
        let needs = self.needs.iter().map(|(i, n)| (i.clone(), ((*n as u64 * num).div_ceil(den)).clamp(1, u32::MAX as u64) as u32)).collect();
        ProjectDef { needs, ..self.clone() }
    }
}

pub fn parse_projects(s: &str) -> Vec<ProjectDef> {
    s.split(';')
        .filter_map(|p| {
            let mut f = p.trim().split('|');
            let (id, title, needs, per) = (f.next()?.trim(), f.next()?.trim(), f.next()?, f.next().and_then(|n| n.trim().parse().ok()).unwrap_or(5u32));
            let needs: Vec<(String, u32)> = needs.split('+').filter_map(|n| n.trim().split_once(':')).filter_map(|(i, q)| Some((i.trim().to_owned(), q.trim().parse().ok()?))).collect();
            (!id.is_empty() && !needs.is_empty()).then(|| ProjectDef { id: id.into(), title: title.into(), needs, per_hp: per.max(1) })
        })
        .collect()
}

/// rc150: the grown good the Potions Classroom takes in the default [`PROJECTS`].
pub const POTIONS_DITTANY: &str = "+Dittany_Byproduct:200";

/// rc150 (`OPENHL_PROJECT_DITTANY=0`): [`PROJECTS`] left at its default without [`POTIONS_DITTANY`] (rc149's);
/// projects the server sets are used as written either way.
pub fn projects_spec(spec: String, default: &str, on: bool) -> String {
    if on || spec != default { spec } else { spec.replacen(POTIONS_DITTANY, "", 1) }
}

/// The term's project (the same for every house).
pub fn project_for(term: i64) -> Option<ProjectDef> {
    let all = parse_projects(&projects_spec(PROJECTS.get(), &PROJECTS.default_value(), shared::social::env_on("OPENHL_PROJECT_DITTANY")));
    (!all.is_empty()).then(|| all[term.rem_euclid(all.len() as i64) as usize].clone())
}

/// One house's progress this term.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HouseProject {
    pub items: std::collections::HashMap<String, u32>,
    pub done: bool,
    /// character → (units this term, week id, house points from donations that week).
    pub donors: std::collections::HashMap<i64, (u32, i64, u32)>,
    /// rc130: the active members this term's project was sized for (None: its needs as written).
    pub members: Option<u32>,
}

/// What one donation does (pure: [`plan_donation`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Planned {
    /// (item, units taken).
    pub items: Vec<(String, u32)>,
    pub hp: u32,
    /// The donor's units and house points this week after it.
    pub units_after: u32,
    pub hp_week_after: u32,
    pub completes: bool,
}

/// Checks and sizes one donation: the item must be a need still open; the units are clamped to
/// what is carried and what is still needed; house points come per [`ProjectDef::per_hp`] of the
/// donor's running total, within the weekly cap.
pub fn plan_donation(def: &ProjectDef, p: &HouseProject, character: i64, carried: u32, item: &str, qty: u32, week: i64) -> Result<Planned, String> {
    if p.done {
        return Err(format!("{} is already finished: thank you!", def.title));
    }
    let Some((item, need)) = def.needs.iter().find(|n| n.0.eq_ignore_ascii_case(item)).cloned() else {
        let wanted: Vec<&str> = def.needs.iter().map(|n| n.0.as_str()).collect();
        return Err(format!("{} takes {} (never galleons)", def.title, wanted.join(", ")));
    };
    let have = p.items.get(&item).copied().unwrap_or(0);
    let open = need.saturating_sub(have);
    if open == 0 {
        return Err(format!("{item} is already covered"));
    }
    let units = qty.min(carried).min(open);
    if units == 0 {
        return Err(format!("you carry no {item}"));
    }
    let (mine, w, hp_week) = p.donors.get(&character).copied().unwrap_or((0, week, 0));
    let hp_week = if w == week { hp_week } else { 0 };
    let earned = (mine + units) / def.per_hp - mine / def.per_hp;
    let hp = earned.min(PROJECT_HP_WEEK_CAP.get().saturating_sub(hp_week));
    let completes = def.needs.iter().all(|(i, n)| p.items.get(i).copied().unwrap_or(0) + if *i == item { units } else { 0 } >= *n);
    Ok(Planned { items: vec![(item, units)], hp, units_after: mine + units, hp_week_after: hp_week + hp, completes })
}

impl HouseProject {
    /// A planned donation given: the house's tallies, the donor's row and, if it met every need, done.
    pub fn apply(&mut self, character: i64, week: i64, plan: &Planned) {
        for (i, n) in &plan.items {
            *self.items.entry(i.clone()).or_default() += n;
        }
        self.donors.insert(character, (plan.units_after, week, plan.hp_week_after));
        self.done = plan.completes;
    }
}

/// rc121: a donation is made at the donor's own house chest, where the screen opens: within the token
/// deposit's reach ([`shared::flykeys::CHEST_REACH_M`]) of a chest of their house, in the Overland. `chests`
/// is `None` when the server keeps no chest list (flying keys off): then there is nothing to check.
pub fn chest_refusal<'a>(chests: Option<impl Iterator<Item = &'a crate::flykeys::Chest>>, house: House, at: Option<Vec3>) -> Option<&'static str> {
    let mut chests = chests?;
    let near = at.is_some_and(|at| chests.any(|c| c.house == house && at.distance(c.pos) <= shared::flykeys::CHEST_REACH_M));
    (!near).then_some("Donate at your house chest in the common room.")
}

/// The projects of the current term, by house.
#[derive(Resource, Default)]
pub struct Projects {
    pub term: i64,
    pub def: Option<ProjectDef>,
    pub houses: [HouseProject; 4],
    pub loaded: bool,
    pending: Option<Mutex<mpsc::Receiver<(i64, Vec<crate::store::crafts::ProjectRow>)>>>,
}

impl Projects {
    /// rc130: the term's project as `house` must fill it (sized for its members, [`ProjectDef::scaled`]).
    pub fn def_for(&self, house: House) -> Option<ProjectDef> {
        self.def_sized(house, PROJECT_MEMBERS.get())
    }

    /// [`Self::def_for`] with projects sized for `sized_for` members.
    pub fn def_sized(&self, house: House, sized_for: u32) -> Option<ProjectDef> {
        Some(self.def.as_ref()?.scaled(self.houses[house as usize].members, sized_for))
    }

    /// The [`shared::crafts::ProjectInfo`] a student of `house` sees.
    pub fn info(&self, house: House, character: Option<i64>, now: i64) -> Option<shared::crafts::ProjectInfo> {
        self.info_sized(house, character, now, PROJECT_MEMBERS.get())
    }

    /// [`Self::info`] with projects sized for `sized_for` members.
    pub fn info_sized(&self, house: House, character: Option<i64>, now: i64, sized_for: u32) -> Option<shared::crafts::ProjectInfo> {
        let def = &self.def_sized(house, sized_for)?;
        if !projects_enabled() {
            return None;
        }
        let p = &self.houses[house as usize];
        let week = utc_week(now);
        let (mine, w, hp) = character.and_then(|c| p.donors.get(&c).copied()).unwrap_or((0, week, 0));
        Some(shared::crafts::ProjectInfo {
            term: self.term,
            house,
            id: def.id.clone(),
            title: def.title.clone(),
            needs: def.needs.iter().map(|(i, n)| (i.clone(), *n, p.items.get(i).copied().unwrap_or(0))).collect(),
            done: p.done,
            mine,
            hp_week: if w == week { hp } else { 0 },
            hp_week_cap: PROJECT_HP_WEEK_CAP.get(),
        })
    }

    /// The perk `house`'s finished project gives it now: none before it is finished, and none once the term it
    /// was finished in has ended (the next term's load starts every house afresh).
    pub fn perk(&self, house: House, now: i64) -> Option<ProjectPerk> {
        let def = self.def.as_ref()?;
        let on = projects_enabled() && self.loaded && self.term == term_of(now) && self.houses[house as usize].done;
        if on { ProjectPerk::of(&def.id) } else { None }
    }

    pub fn apply_rows(&mut self, term: i64, rows: Vec<crate::store::crafts::ProjectRow>) {
        self.term = term;
        self.def = project_for(term);
        self.houses = Default::default();
        for r in rows {
            let Some(h) = super::data::house_from_name(&r.house) else { continue };
            let p = &mut self.houses[h as usize];
            p.done = r.done_at.is_some();
            p.items = r.items.into_iter().collect();
            p.donors = r.donors.into_iter().map(|(c, u, w, hp)| (c, (u, w, hp))).collect();
            p.members = r.members;
        }
        self.loaded = true;
    }
}

/// rc130: where a term's member count starts: the House Cup's window for the term just ended (`house_totals`:
/// progress saved since that term began). The current term's count is empty when it starts, so this is the count the
/// Cup showed as the term turned, plus anyone active since.
pub fn members_since(term: i64) -> i64 {
    term_end(term - 1) - TERM_S.get()
}

/// Loads the term's projects (and again when a new term starts). rc130: with [`PROJECT_MEMBERS`] above 0 the load
/// also starts each house's project with its active members (once a term; kept in the store).
pub fn tick_projects(
    store: Option<Res<Store>>,
    mut pr: ResMut<Projects>,
    refresh: Option<Res<crate::realm_sync::Refresh>>,
    students: Query<&Student>,
    mut seen: Local<u64>,
) {
    let term = term_of(crate::store::now());
    // Shared store phase 3: another realm's donors changed the projects: reloaded like a new term.
    let changed = refresh.as_deref().map(|r| r.generation(crate::store::realm::topic::PROJECTS)).is_some_and(|g| std::mem::replace(&mut *seen, g) != g);
    if let Some(rx) = &pr.pending {
        let got = rx.lock().unwrap_or_else(|e| e.into_inner()).try_recv();
        match got {
            Ok((t, rows)) => {
                pr.pending = None;
                let first = !pr.loaded || pr.term != t;
                pr.apply_rows(t, rows);
                if let Some(d) = pr.def.as_ref().filter(|_| first) {
                    info!("school: house project for term {t}: {} ({} needs)", d.title, d.needs.len());
                }
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => pr.pending = None,
        }
        return;
    }
    if pr.loaded && pr.term == term && !changed {
        return;
    }
    // rc130: the Cup's in-memory part of the count, the unpersisted students online.
    let sized = PROJECT_MEMBERS.get() > 0;
    let online = |h: House| students.iter().filter(|s| s.house == h && s.ids.is_none()).count() as i64;
    match store.as_deref() {
        Some(s) => {
            let start = project_for(term).filter(|_| sized).map(|d| (d.id, House::ALL.map(|h| (house_name(h).to_owned(), online(h))).to_vec()));
            let rx = s.call(move |r| {
                let rows = match &start {
                    Some((id, houses)) => r.start_projects(term, id, members_since(term), houses),
                    None => r.load_projects(term),
                };
                (term, rows.unwrap_or_default())
            });
            pr.pending = Some(Mutex::new(rx));
        }
        None => {
            // Nothing persists (this runs once a term): the count is the students online as the term loads.
            pr.apply_rows(term, vec![]);
            for h in House::ALL {
                pr.houses[h as usize].members = sized.then(|| online(h) as u32);
            }
        }
    }
}

/// A donor body as a donation reads it.
type Donor<'a> = (
    Entity,
    &'a ServerPlayer,
    &'a mut crate::inventory::Inventory,
    Option<&'a mut crate::persist::Persisted>,
    Option<&'a mut Student>,
    Option<&'a mut crate::crafts::CraftsOutbox>,
    Option<&'a avian3d::prelude::Position>,
    Option<&'a shared::net::PlayerWorld>,
);

/// `/project donate <item> [qty]`: checked, taken, stored with the donor's inventory in one
/// transaction, house points through the ledger, and on completion the titles and the news.
pub fn donate_requests(
    mut commands: Commands,
    mut jobs: MessageReader<crate::crafts::CraftsJob>,
    store: Option<Res<Store>>,
    mut projects: Option<ResMut<Projects>>,
    keys: Option<Res<crate::flykeys::FlyingKeys>>,
    mut ledger: ResMut<HouseLedger>,
    mut players: Query<Donor>,
    mut events: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
    mut inv_tx: Query<&mut MessageSender<shared::inventory::InventorySync>, With<ClientOf>>,
) {
    for job in jobs.read() {
        let shared::crafts::CraftsRequest::Donate { item, qty } = &job.req else { continue };
        let now = crate::store::now();
        let res = donate_one(job, item, *qty, now, store.as_deref(), projects.as_deref_mut(), keys.as_deref(), &mut ledger, &mut players, &mut events, &mut inv_tx);
        match &res {
            Ok(t) => info!("school: {} donated: {t}", job.name),
            Err(e) => info!("school: {}'s donation of {qty} x {item} refused: {e}", job.name),
        }
        let (ok, text) = match res {
            Ok(t) => (true, t),
            Err(e) => (false, e),
        };
        match players.get_mut(job.player).ok().and_then(|p| p.5) {
            Some(mut b) => b.tell(ok, text),
            None => {
                commands.entity(job.player).try_insert(crate::crafts::CraftsOutbox { send: true, ok, text, ..default() });
            }
        }
    }
}

/// The id a donation records for a character (unpersisted players get a negative one).
fn donor_id(sp: &ServerPlayer, p: Option<&crate::persist::Persisted>) -> i64 {
    p.map_or(-(sp.link.to_bits() as i64 & i64::MAX), |p| p.character_id)
}

fn donate_one(
    job: &crate::crafts::CraftsJob,
    item: &str,
    qty: u32,
    now: i64,
    store: Option<&Store>,
    projects: Option<&mut Projects>,
    keys: Option<&crate::flykeys::FlyingKeys>,
    ledger: &mut HouseLedger,
    players: &mut Query<Donor>,
    events: &mut Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
    inv_tx: &mut Query<&mut MessageSender<shared::inventory::InventorySync>, With<ClientOf>>,
) -> Result<String, String> {
    if !projects_enabled() {
        return Err("there are no house projects on this server".into());
    }
    let pr = projects.ok_or("there are no house projects on this server")?;
    if !pr.loaded {
        return Err("the house projects are still being fetched".into());
    }
    if pr.def.is_none() {
        return Err("no house project this term".into());
    }
    let Ok((_, sp, mut inv, mut persisted, student, _, pos, world)) = players.get_mut(job.player) else { return Err("not loaded".into()) };
    let Some(mut st) = student else { return Err("only students donate to house projects".into()) };
    if persisted.as_ref().is_some_and(|p| !p.ready_for_craft()) || !st.loaded {
        return Err("your character is still loading".into());
    }
    let at = pos.filter(|_| world.is_none_or(crate::dungeons::in_overland)).map(|p| p.0);
    if let Some(why) = chest_refusal(keys.map(|k| k.house_chests()), st.house, at) {
        return Err(why.into());
    }
    let character = donor_id(sp, persisted.as_deref());
    let link = sp.link;
    let week = utc_week(now);
    let house = st.house;
    // rc130: the house's own sizing; the store checks the same needs.
    let def = pr.def_for(house).ok_or("no house project this term")?;
    let id = def.needs.iter().find(|n| n.0.eq_ignore_ascii_case(item)).map_or(item.to_owned(), |n| n.0.clone());
    let plan = plan_donation(&def, &pr.houses[house as usize], character, inv.qty(&id), &id, qty, week)?;
    for (i, n) in &plan.items {
        inv.take(i, *n);
    }
    let units: u32 = plan.items.iter().map(|x| x.1).sum();
    pr.houses[house as usize].apply(character, week, &plan);
    if let (Some(s), Some(p)) = (store, persisted.as_deref_mut())
        && let Some((snap, audit)) = crate::persist::take_inventory_change(p, &inv, "project")
    {
        let d = crate::store::crafts::Donation {
            account: p.account_id,
            character,
            term: pr.term,
            house: house_name(house).into(),
            project: def.id.clone(),
            items: plan.items.clone(),
            week,
            hp_week: plan.hp_week_after,
            inv: snap,
            audit,
            needs: def.needs.clone(),
            title: def.reward_title(),
        };
        s.exec(move |r| {
            if let Err(e) = r.donate_project(&d, crate::store::now()) {
                error!("store: house project donation not stored: {e:#}");
            }
        });
    }
    if let Ok(mut tx) = inv_tx.get_mut(link) {
        tx.send::<ReliableChannel>(inv.sync());
    }
    let mut text = format!("{units} x {id} for {}", def.title);
    if plan.hp > 0 {
        let op = ledger.award(&mut st, plan.hp as i32, "project", &def.id, format!("project:{}:{character}:{}", pr.term, plan.units_after));
        commit(store, &st, None, vec![op]);
        text.push_str(&format!(" (+{} house points)", plan.hp));
    }
    if plan.completes {
        let title = def.reward_title();
        let mut msg = format!("{} has finished {}! Every contributor is now titled \"{title}\".", house_name(house), def.title);
        if let Some(news) = ProjectPerk::of(&def.id).and_then(|k| perk_news(k, house)) {
            msg.push_str(&format!(" {news}"));
        }
        info!("school: {msg}");
        let donors: Vec<i64> = pr.houses[house as usize].donors.iter().filter(|d| d.1.0 > 0).map(|d| *d.0).collect();
        for (_, sp, _, p, st, ..) in players.iter_mut() {
            let c = donor_id(sp, p.as_deref());
            if let Some(mut st) = st
                && donors.contains(&c)
                && !st.titles.contains(&title)
            {
                st.titles.push(title.clone());
                st.dirty = true;
            }
            super::event(events, sp.link, SchoolEventKind::Announcement, msg.clone(), 0);
        }
    }
    Ok(text)
}

/// A perk's cut of a job's time: (job kind, share), for `crafts`.
pub fn perk_cut(perk: Option<ProjectPerk>) -> Option<(&'static str, f32)> {
    match perk? {
        ProjectPerk::Grow => Some(("grow", PERK_GROW_CUT.get())),
        ProjectPerk::Brew => Some(("brew", PERK_BREW_CUT.get())),
        ProjectPerk::Nurse => None,
    }
}

/// The completion news's perk sentence (`None`: the perk is set to nothing).
pub fn perk_news(perk: ProjectPerk, house: House) -> Option<String> {
    let h = house_name(house);
    let pct = |x: f32| format!("{:.0} %", x * 100.0);
    match perk {
        ProjectPerk::Grow if PERK_GROW_CUT.get() > 0.0 => Some(format!("Until the term ends, {h}'s pots grow {} faster.", pct(PERK_GROW_CUT.get()))),
        ProjectPerk::Brew if PERK_BREW_CUT.get() > 0.0 => Some(format!("Until the term ends, {h}'s brews finish {} sooner.", pct(PERK_BREW_CUT.get()))),
        ProjectPerk::Nurse if PERK_NURSE.get() => Some(format!("Until the term ends, the Hospital Wing gives every hurt {h} student a Wiggenweld Potion a day.")),
        _ => None,
    }
}

/// The account claim of the day's free Wiggenweld (once per account per UTC day; `account_claims` through the
/// chest claim path, as the store cupboards).
pub fn nurse_claim(now: i64) -> String {
    format!("{NURSE_PREFIX}{}", now.div_euclid(86_400))
}
pub const NURSE_PREFIX: &str = "nurse:";

/// Is a student given the free Wiggenweld now? Their house's perk, in the Hospital Wing, hurt and awake. The
/// once-a-day gate is the account's claims.
pub fn nurse_gives(perk: Option<ProjectPerk>, in_ward: bool, hp: f32, max_hp: f32, knocked_out: bool) -> bool {
    PERK_NURSE.get() && perk == Some(ProjectPerk::Nurse) && in_ward && !knocked_out && hp < max_hp
}

/// Every 2 s: a hurt student of a house whose Hospital Wing is finished, standing in the Hospital Wing, is given
/// a Wiggenweld Potion and drinks it there (never in the bag, so nothing to sell), once per account per day.
pub fn nurse_perk(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    timeline: Option<Res<lightyear::prelude::LocalTimeline>>,
    school: Option<Res<super::SchoolData>>,
    projects: Option<Res<Projects>>,
    mut players: Query<(
        Entity,
        &ServerPlayer,
        &Student,
        &avian3d::prelude::Position,
        Option<&shared::net::PlayerWorld>,
        &mut shared::combat::Vitals,
        &shared::combat::CombatState,
        Option<&crate::combat::MaxHealth>,
        &mut shared::gathering::PotionEffects,
        &mut crate::economy::AccountChests,
    )>,
    mut claims: MessageWriter<crate::persist::ChestClaimed>,
    mut events: Query<&mut MessageSender<SchoolEvent>, With<ClientOf>>,
) {
    let t = time.elapsed_secs();
    if t < *next {
        return;
    }
    *next = t + 2.0;
    let (Some(school), Some(projects), Some(timeline)) = (school.as_deref(), projects.as_deref(), timeline.as_deref()) else { return };
    let Some(ward) = school.hospital.and_then(|i| school.places.get(i)) else { return };
    let Some(shared::inventory::ConsumeEffect::Heal(heal)) = shared::inventory::consumable("WoundCleaning").map(|c| c.effect) else { return };
    let (now, tick) = (crate::store::now(), timeline.tick().0);
    for (e, sp, st, pos, world, mut vit, cs, max, mut fx, mut ac) in &mut players {
        if !st.loaded || !ac.loaded {
            continue;
        }
        let in_ward = crate::wardrobe::overland_feet(Some(pos), world).is_some_and(|f| ward.contains(f, 2.0));
        let max = crate::combat::max_hp(max);
        if !nurse_gives(projects.perk(st.house, now), in_ward, vit.hp, max, cs.knocked_out(tick)) {
            continue;
        }
        let claim = nurse_claim(now);
        if !ac.coin_once(&claim) {
            continue;
        }
        vit.hp = (vit.hp + heal).min(max);
        fx.use_seq = fx.use_seq.wrapping_add(1);
        fx.last_item = "WoundCleaning".into();
        claims.write(crate::persist::ChestClaimed { player: e, id: claim, items: vec![], tier: 0 });
        info!("school: the Hospital Wing gives {:?} a Wiggenweld ({} perk)", sp.link, house_name(st.house));
        super::event(&mut events, sp.link, SchoolEventKind::Info, "The nurse gives you a Wiggenweld Potion, thanks to your house's Hospital Wing.", 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn greenhouses() -> ProjectDef {
        parse_projects("greenhouses|Restore the Greenhouses|Dittany_Byproduct:400+Mandrake_Byproduct:60|5").remove(0)
    }

    /// §10's proof: donations move house points within the weekly caps; galleons never do.
    #[test]
    fn donations_pay_house_points_within_the_caps() {
        let def = greenhouses();
        let mut p = HouseProject::default();
        let week = 100;
        // 12 Dittany: 2 points (one per 5 units of the running total).
        let a = plan_donation(&def, &p, 7, 50, "dittany_byproduct", 12, week).unwrap();
        assert_eq!((a.items.clone(), a.hp, a.units_after), (vec![("Dittany_Byproduct".into(), 12)], 2, 12));
        p.items.insert("Dittany_Byproduct".into(), 12);
        p.donors.insert(7, (a.units_after, week, a.hp_week_after));
        // 3 more: the running total crosses 15, one point.
        assert_eq!(plan_donation(&def, &p, 7, 50, "Dittany_Byproduct", 3, week).unwrap().hp, 1);
        // The weekly ceiling: at the cap, donations still count but pay nothing more.
        p.donors.insert(7, (300, week, PROJECT_HP_WEEK_CAP.get()));
        assert_eq!(plan_donation(&def, &p, 7, 50, "Dittany_Byproduct", 20, week).unwrap().hp, 0);
        // A new week: the ceiling resets.
        assert_eq!(plan_donation(&def, &p, 7, 50, "Dittany_Byproduct", 20, week + 1).unwrap().hp, 4);
        // Only the project's materials: never galleons.
        assert!(plan_donation(&def, &p, 7, 999, "Galleons", 100, week).unwrap_err().contains("never galleons"));
        assert!(plan_donation(&def, &p, 7, 0, "Mandrake_Byproduct", 1, week).unwrap_err().contains("carry no"));
        // Clamped to what is still needed; the last unit completes it.
        p.items.insert("Dittany_Byproduct".into(), 400);
        p.items.insert("Mandrake_Byproduct".into(), 58);
        let last = plan_donation(&def, &p, 8, 10, "Mandrake_Byproduct", 10, week).unwrap();
        assert_eq!((last.items[0].1, last.completes), (2, true));
        assert!(plan_donation(&def, &p, 8, 10, "Dittany_Byproduct", 1, week).unwrap_err().contains("covered"));
        // House points also go through the Cup's own weekly cap.
        let mut l = HouseLedger::default();
        let mut st = Student::new(House::Hufflepuff, true, None);
        st.hp_week = HP_WEEK_CAP.get() - 1;
        match l.award(&mut st, 4, "project", "greenhouses", "k".into()) {
            SchoolOp::HousePoints { counted, .. } => assert_eq!(counted, 1),
            _ => panic!(),
        }
    }

    /// rc121: the house chest screen is the only way in, so a donation is taken only within the token
    /// deposit's reach of the donor's own house chest, in the Overland.
    #[test]
    fn donations_are_made_at_the_house_chest() {
        use crate::flykeys::Chest;
        let chests = [Chest { id: "g".into(), pos: Vec3::new(12.6, 22.0, -85.9), house: House::Gryffindor }, Chest { id: "h".into(), pos: Vec3::new(88.0, -7.0, -52.3), house: House::Hufflepuff }];
        let g = chests[0].pos;
        // Where the client opens the screen (2.8 m): taken.
        assert_eq!(chest_refusal(Some(chests.iter()), House::Gryffindor, Some(g + Vec3::X * 2.8)), None);
        // Out of reach, at another house's chest, in a dungeon (no Overland position): refused.
        assert!(chest_refusal(Some(chests.iter()), House::Gryffindor, Some(g + Vec3::X * 3.5)).is_some());
        assert!(chest_refusal(Some(chests.iter()), House::Gryffindor, Some(chests[1].pos)).is_some());
        assert!(chest_refusal(Some(chests.iter()), House::Gryffindor, None).is_some());
        // No chest of the house found yet: refused.
        assert!(chest_refusal(Some(chests[1..].iter()), House::Gryffindor, Some(g)).is_some());
        // Flying keys off: the server keeps no chest list, nothing to check.
        assert_eq!(chest_refusal(None::<std::slice::Iter<Chest>>, House::Gryffindor, None), None);
    }

    /// rc121: the default Potions Classroom filled row by row: a row stops at its quantity, the donation that
    /// meets the last need finishes it, later donations are refused, and four finished projects (every house)
    /// take the term's Threat to 0 at size 1, where it stays.
    #[test]
    fn a_project_fills_row_by_row_and_finishes() {
        let def = parse_projects(&PROJECTS.get()).into_iter().find(|p| p.id == "potions").unwrap();
        let now = 1_800_000_000;
        let week = utc_week(now);
        let mut p = HouseProject::default();
        let (rows, last) = def.needs.split_at(def.needs.len() - 1);
        for (item, need) in rows {
            let a = plan_donation(&def, &p, 1, need + 50, item, need + 50, week).unwrap();
            assert_eq!((a.items.clone(), a.completes), (vec![(item.clone(), *need)], false), "{item}: clamped to the row");
            p.apply(1, week, &a);
            assert!(plan_donation(&def, &p, 2, 10, item, 10, week).unwrap_err().contains("covered"), "{item}");
        }
        let units: u32 = rows.iter().map(|r| r.1).sum();
        assert_eq!((p.done, p.donors[&1]), (false, (units, week, PROJECT_HP_WEEK_CAP.get())), "one donor: points capped for the week");
        let (item, need) = &last[0];
        let a = plan_donation(&def, &p, 2, *need, item, *need, week).unwrap();
        assert!(a.completes);
        p.apply(2, week, &a);
        assert!(p.done);
        for (item, _) in &def.needs {
            assert!(plan_donation(&def, &p, 3, 10, item, 10, week).unwrap_err().contains("already finished"), "{item}");
        }
        assert_eq!(def.reward_title(), "Benefactor: Restock the Potions Classroom");
        let mut pr = Projects { term: 742, def: Some(def.clone()), loaded: true, ..Default::default() };
        pr.houses[House::Gryffindor as usize] = p.clone();
        if projects_enabled() {
            let i = pr.info(House::Gryffindor, Some(2), now).unwrap();
            assert!(i.done && i.needs.iter().all(|n| n.2 == n.1));
            assert_eq!((i.mine, i.hp_week), (*need, need / def.per_hp));
        }
        // The Threat: every house's finished project, counted once, floors at 0.
        let total: u32 = def.needs.iter().map(|n| n.1).sum::<u32>() * 4;
        let mut r = crate::tale::Record::new(crate::tale::tale_for(742), 0);
        let d = crate::tale::Delta { goods: Some(total as u64), scale: 1.0, ..Default::default() };
        r.apply(&d);
        assert_eq!(r.threat, 0.0);
        r.apply(&d);
        assert!(r.threat == 0.0 && r.holding());
    }

    /// rc121: the project's weekly 60 points start over on the Monday 00:00 UTC week boundary.
    #[test]
    fn the_weekly_project_cap_resets_at_the_week_boundary() {
        let def = greenhouses();
        let now = 1_800_000_000;
        let next = (utc_week(now) + 1) * 7 * 86_400 - 3 * 86_400;
        let (last_s, first_s) = (utc_week(next - 1), utc_week(next));
        assert_eq!(first_s, last_s + 1);
        let mut p = HouseProject::default();
        p.donors.insert(7, (300, last_s, PROJECT_HP_WEEK_CAP.get()));
        assert_eq!(plan_donation(&def, &p, 7, 50, "Dittany_Byproduct", 20, last_s).unwrap().hp, 0, "the last second of the week");
        let a = plan_donation(&def, &p, 7, 50, "Dittany_Byproduct", 20, first_s).unwrap();
        assert_eq!((a.hp, a.hp_week_after, a.units_after), (4, 4, 320), "the first second of the next");
        let pr = Projects { def: Some(def), houses: [p.clone(), p.clone(), p.clone(), p], loaded: true, ..Default::default() };
        if projects_enabled() {
            assert_eq!(pr.info(House::Gryffindor, Some(7), next - 1).unwrap().hp_week, PROJECT_HP_WEEK_CAP.get());
            assert_eq!(pr.info(House::Gryffindor, Some(7), next).unwrap().hp_week, 0);
        }
    }

    /// rc121: two houses fill the same term's project independently, in memory and in the store: one house
    /// finishing leaves the other open, and only its own contributors are titled.
    #[test]
    fn houses_fill_the_same_project_independently() {
        use crate::store::{Repo, crafts::Donation, sqlite::SqliteRepo};
        let def = greenhouses();
        let week = 100;
        let mut pr = Projects { def: Some(def.clone()), loaded: true, ..Default::default() };
        let (g, s) = (House::Gryffindor as usize, House::Slytherin as usize);
        for (i, n) in &def.needs {
            let a = plan_donation(&def, &pr.houses[g], 1, *n, i, *n, week).unwrap();
            pr.houses[g].apply(1, week, &a);
        }
        let a = plan_donation(&def, &pr.houses[s], 2, 30, "Dittany_Byproduct", 30, week).unwrap();
        pr.houses[s].apply(2, week, &a);
        assert!(pr.houses[g].done && !pr.houses[s].done);
        assert_eq!(pr.houses[s].items.get("Dittany_Byproduct"), Some(&30));
        assert!(pr.houses[s].items.get("Mandrake_Byproduct").is_none() && pr.houses[s].donors.get(&1).is_none());
        assert!(plan_donation(&def, &pr.houses[s], 2, 10, "Mandrake_Byproduct", 10, week).is_ok(), "Slytherin still takes it");
        assert!(plan_donation(&def, &pr.houses[g], 1, 10, "Mandrake_Byproduct", 10, week).is_err());

        let mut r = SqliteRepo::memory().unwrap();
        let mut who = |user: &str, name: &str| {
            let a = r.create_account(user, "h", 1).unwrap().unwrap();
            (a.id, r.save_character(a.id, name, &Default::default(), 1).unwrap().unwrap())
        };
        let (ga, gc) = who("gx", "Gwen");
        let (sa, sc) = who("sx", "Sly");
        let don = |(account, character): (i64, i64), house: &str, items: Vec<(String, u32)>| Donation {
            account,
            character,
            term: 742,
            house: house.into(),
            project: def.id.clone(),
            items,
            week,
            hp_week: 0,
            inv: Default::default(),
            audit: vec![],
            needs: def.needs.clone(),
            title: def.reward_title(),
        };
        assert_eq!(r.donate_project(&don((sa, sc), "Slytherin", vec![("Dittany_Byproduct".into(), 30)]), 5).unwrap(), None);
        assert_eq!(r.donate_project(&don((ga, gc), "Gryffindor", def.needs.clone()), 6).unwrap(), Some(vec![gc]), "only Gryffindor's donor");
        let rows = r.load_projects(742).unwrap();
        let row = |h: &str| rows.iter().find(|x| x.house == h).unwrap().clone();
        assert!(row("Gryffindor").done_at.is_some() && row("Slytherin").done_at.is_none());
        assert_eq!(row("Slytherin").items, vec![("Dittany_Byproduct".to_owned(), 30)]);
        assert_eq!(r.donate_project(&don((sa, sc), "Slytherin", vec![("Mandrake_Byproduct".into(), 60)]), 7).unwrap(), None, "Dittany still open");
    }

    /// rc130: `school.project_members` 10 sizes a house's project by its active members: 3 → 0.5×, 10 → 1×,
    /// 30 → 3× (and no further either way), each need rounded up in exact integers and at least 1. The screen
    /// shows the house's numbers and a donation fills exactly those.
    #[test]
    fn projects_scale_with_active_members() {
        let all = parse_projects(&PROJECTS.get());
        let potions = all.iter().find(|p| p.id == "potions").unwrap();
        let loom = all.iter().find(|p| p.id == "loom").unwrap();
        let need = |d: &ProjectDef, i: &str| d.needs.iter().find(|n| n.0 == i).unwrap().1;
        for (m, wolf, phoenix) in [(3, 500, 3), (10, 1000, 5), (30, 3000, 15), (0, 500, 3), (1, 500, 3), (100, 3000, 15)] {
            let (p, l) = (potions.scaled(Some(m), 10), loom.scaled(Some(m), 10));
            assert_eq!((need(&p, "Wolf_Byproduct"), need(&l, "Phoenix_Byproduct")), (wolf, phoenix), "{m} members");
            assert_eq!((&p.id, &p.title, p.per_hp, p.needs.len()), (&potions.id, &potions.title, potions.per_hp, potions.needs.len()), "only the units move");
        }
        let ab = parse_projects("x|X|A:100+B:1|5").remove(0);
        assert_eq!(ab.scaled(Some(7), 10).needs, vec![("A".to_owned(), 70), ("B".to_owned(), 1)], "70, not 71");
        assert_eq!(ab.scaled(Some(13), 10).needs, vec![("A".to_owned(), 130), ("B".to_owned(), 2)], "rounded up");
        assert_eq!(&potions.scaled(Some(30), 0), potions, "0: as written");
        assert_eq!(&potions.scaled(None, 10), potions, "no count: as written");

        let mut pr = Projects { term: 742, def: Some(ab.clone()), loaded: true, ..Default::default() };
        pr.houses[House::Gryffindor as usize].members = Some(3);
        pr.houses[House::Ravenclaw as usize].members = Some(10);
        pr.houses[House::Slytherin as usize].members = Some(30);
        let now = 1_800_000_000;
        if projects_enabled() {
            let shown = |h: House| pr.info_sized(h, None, now, 10).unwrap().needs;
            assert_eq!(shown(House::Gryffindor), vec![("A".to_owned(), 50, 0), ("B".to_owned(), 1, 0)]);
            assert_eq!(shown(House::Ravenclaw), vec![("A".to_owned(), 100, 0), ("B".to_owned(), 1, 0)]);
            assert_eq!(shown(House::Slytherin), vec![("A".to_owned(), 300, 0), ("B".to_owned(), 3, 0)]);
        }
        let g = pr.def_sized(House::Gryffindor, 10).unwrap();
        let p = &mut pr.houses[House::Gryffindor as usize];
        let a = plan_donation(&g, p, 1, 99, "A", 99, 1).unwrap();
        assert_eq!((a.items[0].1, a.completes), (50, false), "clamped to the house's 50");
        p.apply(1, 1, &a);
        assert!(plan_donation(&g, p, 1, 9, "B", 9, 1).unwrap().completes, "the house's last unit finishes it");
    }

    /// rc130: at the default `school.project_members` 0 nothing changes: every house gets the needs as written
    /// whatever count it holds, and a donation stores exactly today's rows (no count: NULL).
    #[test]
    fn default_project_sizes_and_rows_are_unchanged() {
        use crate::store::{Repo, crafts::{Donation, ProjectRow}, db::DbExt, sqlite::SqliteRepo};
        assert_eq!(PROJECT_MEMBERS.get(), 0, "off by default");
        let def = project_for(742).unwrap();
        let mut pr = Projects { term: 742, def: Some(def.clone()), loaded: true, ..Default::default() };
        pr.houses[House::Gryffindor as usize].members = Some(30);
        for h in House::ALL {
            assert_eq!(pr.def_for(h).as_ref(), Some(&def), "{h:?}");
            if projects_enabled() {
                assert_eq!(pr.info(h, None, 1_800_000_000).unwrap().needs, def.needs.iter().map(|(i, n)| (i.clone(), *n, 0)).collect::<Vec<_>>());
            }
        }
        let mut r = SqliteRepo::memory().unwrap();
        let a = r.create_account("dflt", "h", 1).unwrap().unwrap();
        let c = r.save_character(a.id, "Dflt", &Default::default(), 1).unwrap().unwrap();
        let item = def.needs[0].0.clone();
        let d = Donation {
            account: a.id,
            character: c,
            term: 742,
            house: "Gryffindor".into(),
            project: def.id.clone(),
            items: vec![(item.clone(), 30)],
            week: 100,
            hp_week: 6,
            inv: Default::default(),
            audit: vec![],
            needs: pr.def_for(House::Gryffindor).unwrap().needs,
            title: def.reward_title(),
        };
        assert_eq!(r.donate_project(&d, 5).unwrap(), None);
        let rows = r.load_projects(742).unwrap();
        let today = ProjectRow { term: 742, house: "Gryffindor".into(), project: def.id.clone(), done_at: None, items: vec![(item, 30)], donors: vec![(c, 30, 100, 6)], members: None };
        assert_eq!(rows, vec![today]);
        let nulls: i64 = r.db.query_row("SELECT COUNT(*) FROM house_projects WHERE members IS NULL", crate::params![], |x| x.get(0)).unwrap();
        assert_eq!(nulls, 1, "the stored row carries no count");
        pr.apply_rows(742, rows);
        assert_eq!((pr.houses[House::Gryffindor as usize].members, pr.def_for(House::Gryffindor)), (None, Some(def)));
    }

    /// rc130: a v20 store's project rows upgrade to v21 untouched (no count: their needs as written).
    #[test]
    fn a_v20_store_keeps_its_project_rows() {
        use crate::store::{Repo, sqlite::SqliteRepo};
        let dir = crate::store::tests::scratch("v20-projects");
        let path = dir.join("store.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE schema_version (version INTEGER NOT NULL); INSERT INTO schema_version (version) VALUES (0);").unwrap();
            for sql in crate::store::sqlite::migrations_upto(20) {
                conn.execute_batch(sql).unwrap();
            }
            conn.execute_batch(
                "UPDATE schema_version SET version = 20;
                 INSERT INTO house_projects (term, house, project, done_at) VALUES (742, 'Gryffindor', 'potions', NULL), (742, 'Slytherin', 'potions', 9);
                 INSERT INTO house_project_items (term, house, item_id, qty) VALUES (742, 'Gryffindor', 'Wolf_Byproduct', 40);",
            )
            .unwrap();
        }
        let mut r = SqliteRepo::open(&path).unwrap();
        assert_eq!(r.schema_version().unwrap() as usize, crate::store::sqlite::schema_target());
        let rows = r.load_projects(742).unwrap();
        assert_eq!(rows.iter().map(|x| (x.house.as_str(), x.done_at, x.items.clone(), x.members)).collect::<Vec<_>>(), vec![
            ("Gryffindor", None, vec![("Wolf_Byproduct".to_owned(), 40)], None),
            ("Slytherin", Some(9), vec![], None),
        ]);
    }

    /// rc130: each house's count is the House Cup's (characters of the house active in the window, plus unpersisted
    /// players online), taken once when its term's project starts. Later logins and the load running again keep it,
    /// so the target never moves mid-term; a house that started while sizing was off keeps its needs as written; a
    /// restart reads the same counts back. SQLite file, and Postgres with `OPENHL_TEST_PG_URL`.
    #[test]
    fn project_members_are_fixed_for_the_term_and_survive_a_restart() {
        use crate::store::sqlite::SqliteRepo;
        let path = crate::store::tests::scratch("project-members").join("store.db");
        {
            let mut r = SqliteRepo::open(&path).unwrap();
            members_fixed_for_the_term(&mut r, "sqlite");
        }
        for (be, mut r) in crate::store::tests::backends().into_iter().skip(1) {
            members_fixed_for_the_term(&mut r, be);
        }
        // A restart: the file store opened again reads the same counts and targets.
        let mut r = SqliteRepo::open(&path).unwrap();
        let rows = crate::store::Repo::load_projects(&mut r, 742).unwrap();
        assert_eq!(member_counts(&rows), STARTED);
        let pr = potions_with(rows);
        assert_eq!(House::ALL.map(|h| wolf_at_10(&pr, h)), House::ALL.map(wolf_want), "the same targets after a restart");
    }

    /// (house, stored count) after [`members_fixed_for_the_term`]: Hufflepuff started unsized.
    const STARTED: [(&str, Option<u32>); 4] = [("Gryffindor", Some(3)), ("Hufflepuff", None), ("Ravenclaw", Some(0)), ("Slytherin", Some(30))];

    fn member_counts(rows: &[crate::store::crafts::ProjectRow]) -> Vec<(&str, Option<u32>)> {
        rows.iter().map(|x| (x.house.as_str(), x.members)).collect()
    }

    fn potions_with(rows: Vec<crate::store::crafts::ProjectRow>) -> Projects {
        let mut pr = Projects::default();
        pr.apply_rows(742, rows);
        pr.def = parse_projects(&PROJECTS.get()).into_iter().find(|p| p.id == "potions");
        pr
    }

    fn wolf_at_10(pr: &Projects, h: House) -> u32 {
        pr.def_sized(h, 10).unwrap().needs.iter().find(|n| n.0 == "Wolf_Byproduct").unwrap().1
    }

    /// Wolf hair (1000 as written) each house must give at `school.project_members` 10.
    fn wolf_want(h: House) -> u32 {
        match h {
            House::Gryffindor | House::Ravenclaw => 500,
            House::Hufflepuff => 1000,
            House::Slytherin => 3000,
        }
    }

    fn members_fixed_for_the_term(r: &mut crate::store::sqlite::SqliteRepo, be: &str) {
        use crate::store::{Repo, crafts::Donation, school::SchoolOp};
        eprintln!("members_fixed_for_the_term: {be}");
        let term = 742;
        let since = members_since(term);
        assert_eq!(since, term_end(term - 1) - TERM_S.get(), "the window of the term just ended");
        let houses = |online: i64| House::ALL.map(|h| (house_name(h).to_owned(), online)).to_vec();
        let mut n = 0u32;
        let mut join = |r: &mut crate::store::sqlite::SqliteRepo, house: &str, at: i64| {
            n += 1;
            let tag = format!("{}{}", (b'a' + (n / 26) as u8) as char, (b'a' + (n % 26) as u8) as char);
            let a = r.create_account(&format!("pm{tag}"), "h", 1).unwrap().unwrap();
            let c = r.save_character(a.id, &format!("Pm{tag}"), &Default::default(), 1).unwrap().unwrap();
            r.commit_school(a.id, c, None, &[SchoolOp::Ensure { house: house.into() }], at).unwrap();
            (a.id, c)
        };
        for _ in 0..3 {
            join(r, "Gryffindor", since + 10);
        }
        for _ in 0..30 {
            join(r, "Slytherin", since + 10);
        }
        join(r, "Ravenclaw", since - 10);
        // Hufflepuff's project started (its first donation) while sizing was off.
        let (ha, hc) = join(r, "Hufflepuff", since + 10);
        let don = Donation { account: ha, character: hc, term, house: "Hufflepuff".into(), project: "potions".into(), items: vec![("Wolf_Byproduct".into(), 5)], week: 1, needs: vec![("Wolf_Byproduct".into(), 1000)], ..Default::default() };
        r.donate_project(&don, since + 20).unwrap();
        let rows = r.start_projects(term, "potions", since, &houses(0)).unwrap();
        assert_eq!(member_counts(&rows), STARTED);
        let cup = r.house_totals(term - 1).unwrap();
        for (h, m) in [("Gryffindor", 3), ("Slytherin", 30)] {
            assert_eq!(cup.iter().find(|x| x.0 == h).map(|x| x.2), Some(m), "{h}: the Cup counts the same");
        }
        // Mid-term: 27 more Gryffindors log in and the load runs again (a realm refresh): the count holds.
        let in_term = term_end(term) - TERM_S.get() + 100;
        for _ in 0..27 {
            join(r, "Gryffindor", in_term);
        }
        assert_eq!(r.house_totals(term - 1).unwrap().iter().find(|x| x.0 == "Gryffindor").map(|x| x.2), Some(30), "the Cup sees them");
        let rows = r.start_projects(term, "potions", since, &houses(5)).unwrap();
        assert_eq!(member_counts(&rows), STARTED, "the term's counts never move");
        let pr = potions_with(rows);
        assert_eq!(House::ALL.map(|h| wolf_at_10(&pr, h)), House::ALL.map(wolf_want));
        assert_eq!(pr.houses[House::Hufflepuff as usize].items.get("Wolf_Byproduct"), Some(&5), "its donation kept");
        // The next term counts afresh: the 27 active this term, plus 2 unpersisted online.
        let next = r.start_projects(term + 1, "loom", members_since(term + 1), &houses(2)).unwrap();
        assert_eq!(member_counts(&next)[0], ("Gryffindor", Some(29)));
    }

    /// rc150: the Potions Classroom takes the grower's Dittany (`OPENHL_PROJECT_DITTANY`); a term's progress
    /// saved before it loads as it was (no schema change): a house that had finished stays finished, one that
    /// had not finishes once the Dittany is in too.
    #[test]
    fn the_potions_classroom_takes_dittany() {
        use crate::store::{Repo, crafts::ProjectRow};
        let spec = PROJECTS.default_value();
        let potions = |s: &str| parse_projects(s).into_iter().find(|p| p.id == "potions").unwrap();
        let now = potions(&spec);
        assert_eq!(now.needs.last(), Some(&("Dittany_Byproduct".to_owned(), 200)));
        let old = potions(&projects_spec(spec.clone(), &spec, false));
        assert!(old.needs.iter().all(|n| n.0 != "Dittany_Byproduct") && old.needs.len() + 1 == now.needs.len(), "off: rc149's");
        assert_eq!(projects_spec(spec.clone(), &spec, true), spec);
        assert_eq!(projects_spec("x|X|A:1|5".into(), &spec, false), "x|X|A:1|5", "a server's own projects as written");
        for (a, b) in parse_projects(&spec).iter().zip(parse_projects(&projects_spec(spec.clone(), &spec, false)).iter()) {
            assert_eq!(a.needs.len() - b.needs.len(), usize::from(a.id == "potions"), "{}: only the Potions Classroom changes", a.id);
        }
        assert_eq!(project_for(742).map(|d| d.id), Some("potions".into()), "the term the loop note played");
        // 200 Dittany at 5 a point: 40 house points, within one donor's weekly cap of 60.
        assert_eq!(200 / now.per_hp, 40);
        assert!(40 <= PROJECT_HP_WEEK_CAP.get());

        // Saved under rc149's needs: Gryffindor finished, Hufflepuff every old need but no Dittany.
        let mut r = crate::store::sqlite::SqliteRepo::memory().unwrap();
        let a = r.create_account("dit", "h", 1).unwrap().unwrap();
        let c = r.save_character(a.id, "Dit", &Default::default(), 1).unwrap().unwrap();
        let week = utc_week(1_800_000_000);
        let give = |r: &mut crate::store::sqlite::SqliteRepo, house: &str, items: Vec<(String, u32)>, needs: &ProjectDef| {
            let d = crate::store::crafts::Donation { account: a.id, character: c, term: 742, house: house.into(), project: "potions".into(), items, week, hp_week: 0, inv: Default::default(), audit: vec![], needs: needs.needs.clone(), title: needs.reward_title() };
            r.donate_project(&d, 5).unwrap()
        };
        assert_eq!(give(&mut r, "Gryffindor", old.needs.clone(), &old), Some(vec![c]), "rc149: finished");
        assert_eq!(give(&mut r, "Hufflepuff", old.needs[..old.needs.len() - 1].to_vec(), &old), None);
        let rows: Vec<ProjectRow> = r.load_projects(742).unwrap();
        let mut pr = Projects::default();
        pr.apply_rows(742, rows);
        assert_eq!(pr.def.as_ref(), Some(&now));
        let (g, h) = (&pr.houses[House::Gryffindor as usize], &pr.houses[House::Hufflepuff as usize]);
        assert!(g.done, "a finished project stays finished");
        assert!(plan_donation(&now, g, c, 10, "Dittany_Byproduct", 10, week).unwrap_err().contains("already finished"));
        assert!(!h.done);
        let last = &old.needs[old.needs.len() - 1];
        assert!(!plan_donation(&now, h, c, last.1, &last.0, last.1, week).unwrap().completes, "the Dittany is still open");
        let mut h = h.clone();
        let d = plan_donation(&now, &h, c, 500, "Dittany_Byproduct", 500, week).unwrap();
        assert_eq!((d.items.clone(), d.completes), (vec![("Dittany_Byproduct".to_owned(), 200)], false), "clamped to 200");
        h.apply(c, week, &d);
        assert!(plan_donation(&now, &h, c, last.1, &last.0, last.1, week).unwrap().completes, "then the old last need finishes it");
    }

    /// A finished project gives its own house its perk (and no other house), only for the term it was finished
    /// in, and the stored finish brings it back after a restart (no schema change: `house_projects.done_at`).
    #[test]
    fn a_finished_project_gives_its_house_a_perk_for_the_term() {
        use crate::store::{Repo, crafts::Donation, sqlite::SqliteRepo};
        if !projects_enabled() {
            return;
        }
        let all = parse_projects(&PROJECTS.get());
        let term = (2_000..).find(|t| project_for(*t).is_some_and(|d| d.id == "greenhouses")).unwrap();
        let now = term_end(term) - 3_600;
        assert_eq!(term_of(now), term);
        let def = project_for(term).unwrap();
        let mut pr = Projects { term, def: Some(def.clone()), loaded: true, ..Default::default() };
        assert_eq!(pr.perk(House::Gryffindor, now), None, "not before it is finished");
        pr.houses[House::Gryffindor as usize].done = true;
        assert_eq!(pr.perk(House::Gryffindor, now), Some(ProjectPerk::Grow));
        for h in [House::Hufflepuff, House::Ravenclaw, House::Slytherin] {
            assert_eq!(pr.perk(h, now), None, "{h:?}: only the house that finished");
        }
        assert_eq!(pr.perk(House::Gryffindor, term_end(term)), None, "the term's end ends it");
        // Each default project's perk; the Loom's is none while the Loom is closed.
        let perks: Vec<_> = all.iter().map(|d| (d.id.as_str(), ProjectPerk::of(&d.id))).collect();
        assert_eq!(perks, [("greenhouses", Some(ProjectPerk::Grow)), ("hospital", Some(ProjectPerk::Nurse)), ("potions", Some(ProjectPerk::Brew)), ("loom", None)]);
        assert_eq!(perk_cut(Some(ProjectPerk::Grow)), Some(("grow", PERK_GROW_CUT.get())));
        assert_eq!(perk_cut(Some(ProjectPerk::Brew)), Some(("brew", PERK_BREW_CUT.get())));
        assert_eq!(perk_cut(Some(ProjectPerk::Nurse)), None);
        assert_eq!(perk_news(ProjectPerk::Grow, House::Gryffindor).as_deref(), Some("Until the term ends, Gryffindor's pots grow 10 % faster."));
        // A restart: the store's finish loads back as the perk.
        let mut r = SqliteRepo::memory().unwrap();
        let a = r.create_account("perk", "h", 1).unwrap().unwrap();
        let c = r.save_character(a.id, "Perk", &Default::default(), 1).unwrap().unwrap();
        let d = Donation { account: a.id, character: c, term, house: "Gryffindor".into(), project: def.id.clone(), items: def.needs.clone(), week: utc_week(now), needs: def.needs.clone(), title: def.reward_title(), ..Default::default() };
        assert_eq!(r.donate_project(&d, now).unwrap(), Some(vec![c]));
        let mut back = Projects::default();
        back.apply_rows(term, r.load_projects(term).unwrap());
        assert_eq!((back.perk(House::Gryffindor, now), back.perk(House::Slytherin, now)), (Some(ProjectPerk::Grow), None));
        // The next term starts every house afresh.
        let mut next = Projects::default();
        next.apply_rows(term + 1, r.load_projects(term + 1).unwrap());
        assert_eq!(next.perk(House::Gryffindor, term_end(term)), None);
    }

    /// The Hospital Wing's perk: a hurt, awake student of the house in the Hospital Wing is given one Wiggenweld,
    /// drunk on the spot (no item, so nothing to sell or trade), once per account per UTC day: an alt of the same
    /// account gets nothing that day; the next day it is given again.
    #[test]
    fn the_nurse_gives_one_wiggenweld_per_account_per_day() {
        let nurse = Some(ProjectPerk::Nurse);
        assert!(nurse_gives(nurse, true, 200.0, 500.0, false));
        assert!(!nurse_gives(Some(ProjectPerk::Grow), true, 200.0, 500.0, false), "another house's perk");
        assert!(!nurse_gives(None, true, 200.0, 500.0, false), "no perk");
        assert!(!nurse_gives(nurse, false, 200.0, 500.0, false), "outside the Hospital Wing");
        assert!(!nurse_gives(nurse, true, 500.0, 500.0, false), "unhurt: the day's potion is kept");
        assert!(!nurse_gives(nurse, true, 0.0, 500.0, true), "knocked out");
        let day = 1_800_000_000;
        assert_eq!(nurse_claim(day), nurse_claim(day - day.rem_euclid(86_400)), "one claim a UTC day");
        assert_ne!(nurse_claim(day), nurse_claim(day + 86_400));
        assert!(!crate::economy::ledger::is_overland_chest(&nurse_claim(day)) && crate::economy::Reason::of_claim(&nurse_claim(day)) == crate::economy::Reason::Chest);
        // The account's claims (`AccountChests`, loaded at join for every character of the account).
        let mut main = crate::economy::AccountChests::loaded(Vec::<String>::new());
        assert!(main.coin_once(&nurse_claim(day)), "the first today");
        assert!(!main.coin_once(&nurse_claim(day + 60)), "not twice a day");
        let mut alt = crate::economy::AccountChests::loaded(main.ids.iter().cloned());
        assert!(!alt.coin_once(&nurse_claim(day + 120)), "an alt of the account: nothing more today");
        assert!(alt.coin_once(&nurse_claim(day + 86_400)), "the next day");
    }

    /// Initialise-in-World: the nurse's queries don't overlap.
    #[test]
    fn nurse_perk_initialises() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_message::<crate::persist::ChestClaimed>().init_resource::<Projects>().add_systems(Update, nurse_perk);
        app.update();
    }

    #[test]
    fn projects_rotate_by_term() {
        let all = parse_projects(&PROJECTS.get());
        assert_eq!(all.len(), 4);
        assert_eq!(project_for(0).unwrap().id, all[0].id);
        assert_eq!(project_for(5).unwrap().id, all[1].id);
        assert!(all.iter().all(|p| p.needs.iter().all(|n| n.1 > 0)));
    }

    #[test]
    fn weekly_cap() {
        let mut l = HouseLedger::default();
        let mut st = Student::new(House::Ravenclaw, true, None);
        st.hp_week = HP_WEEK_CAP.get() - 4;
        match l.award(&mut st, 10, "lesson", "x", "k1".into()) {
            SchoolOp::HousePoints { delta, counted, .. } => assert_eq!((delta, counted), (10, 4)),
            _ => panic!(),
        }
        assert_eq!(st.hp_week, HP_WEEK_CAP.get());
        // Losses always count.
        match l.award(&mut st, -5, "curfew", "x", "k2".into()) {
            SchoolOp::HousePoints { counted, .. } => assert_eq!(counted, -5),
            _ => panic!(),
        }
        assert_eq!(l.mem_points[House::Ravenclaw as usize], -1);
    }
}
