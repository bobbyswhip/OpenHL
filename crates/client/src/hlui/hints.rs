//! F07: short RP onboarding hints for a first-time player, in HL's own HUD hint
//! (`UI_BP_HUDHint`, the HUD's `HintHUD`: HL's backdrop and rich text, `Hint_Intro` /
//! `Hint_Outro`). One at a time, each shown once per character, and only while no menu holds
//! input. Triggers:
//!
//! | Hint | When |
//! |---|---|
//! | welcome, spells, classes | 3 s, 45 s and 100 s into a session ([`TIMED`]: how to move, how to cast, the timetable) |
//! | chat | online, another player first comes within 30 m (or 5 min in) |
//! | curfew | curfew starts (`CurfewStatus::curfew`) |
//! | pvp | another player comes within 30 m |
//! | knockout | your health reaches 0 (the Hospital Wing) |
//! | floo_intro | a Floo Flame within 40 m in the Overland, 2 min or more into a session (or 10 min in) |
//! | floo | you first stand at a Floo Flame (how to travel from it) |
//! | broom | outdoors on foot, 150 s or more into a session (B mounts the broom) |
//! | broom_fly | you first mount the broom (the flight keys) |
//! | dungeon | you enter a dungeon (shared, not instanced) |
//! | catchup | "Your First Lesson" is tracked with no marker (no class left today): the timetable's catch-up lesson |
//! | first_spell | a lesson result names the character's first learned spells: the key that casts it ([`first_spell_text`]) |
//!
//! `{Act}` in a hint's text is the key bound to that action now (`bindings::Act::id`), so a
//! rebound key reads correctly.
//!
//! **Traversal key prompts** (owner's playtest, 2026-10-12: "I don't know how to use my broom"):
//! besides the one-off hint text, HL's own legend bar (`UI_BP_LegendBar` + `UI_BP_LegendItem`,
//! HL's `UI_T_cbi_Keyboard_*` glyphs) sits above the HUD's bottom edge while it matters:
//! "B Mount broom" outdoors on foot until the character has flown once, and the flight keys for
//! the first seconds of the first few rides ([`prompt_set`]). B while knocked out (the one thing
//! that blocks mounting: `shared::net::block_flight`) says why in HL's error banner, and so does a
//! spell asked for before class has taught it (rc164: [`unlearned`]).
//!
//! Seen hints persist per character name in `hints.ron` in the OpenHL home (`OPENHL_HINTS_FILE`
//! overrides it). Bot clients (`--bot`) never write it. `OPENHL_HINTS=0` turns hints off, and
//! `OPENHL_HINTS=all` shows them again whatever the file says.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use bevy::prelude::*;

use super::anim::HlAnimPlayer;
use super::build::{set_shown, set_text};
use crate::camera::{InputBlocked, LocalPlayer};

/// Seconds a hint stays up (HL's hints hold for a few seconds after the intro).
const SHOW_S: f32 = 9.0;
const OUTRO_S: f32 = 0.6;
const GAP_S: f32 = 2.0;
/// The Floo intro waits this long into a session (rc160: after the welcome, casting and timetable hints; the spawn
/// courtyard has a flame in sight, so a shorter wait queued it straight behind the welcome).
const FLOO_INTRO_S: f32 = 120.0;
/// "At a Floo Flame" for the how-to hint (m from the feet; the prompt itself is
/// `floo::data::INTERACT_M`, discovery `floo.discover_m` = 6).
const FLOO_HINT_M: f32 = 8.0;
/// The broom hint waits this long into a session (rc160: after the welcome, casting and classes; the legend bar's
/// "Mount broom" shows outdoors from the start).
const BROOM_HINT_S: f32 = 150.0;

/// (id, text). One sentence where possible: what to do, which key.
pub const HINTS: [(&str, &str); 14] = [
    ("welcome", "Welcome to Hogwarts. {Forward}{Left}{Back}{Right} to move, {Sprint} to sprint: follow the gold marker."),
    ("spells", "Left-click casts Basic Cast. Classes teach new spells: set them with {SpellSelect}, cast with {Spell1}-{Spell4}."),
    ("chat", "Enter opens chat. Hold V to talk to players nearby."),
    ("classes", "Classes teach spells and run on the bell: [ opens your timetable."),
    ("curfew", "Curfew: staff catch students out of bed. Head to your common room, or sneak."),
    ("pvp", "Another witch or wizard is near. Duels can start anywhere, so keep your wand ready."),
    ("knockout", "Knocked out. You wake in the Hospital Wing, with a pass to walk home even after curfew."),
    ("floo_intro", "Fireplace icons on your minimap and map ({Map}) are Floo Flames: fast travel for a pinch of Floo Powder."),
    ("floo", "At a Floo Flame: press {Interact}, then click a flame you know twice to travel."),
    ("broom", "Press {Broom} to mount your broom, and again to land."),
    ("broom_fly", "Flying: {Jump} up, {Descend} down, {Sprint} boost, {Turbo} turbo, {Broom} to dismount. Steer with the mouse."),
    ("dungeon", "Dungeons are shared: other players, and their duels, are down here with you."),
    ("catchup", "No class left today: open the timetable ([) and press a class's number for a catch-up lesson."),
    ("first_spell", "{spell} is yours: press {slot} to cast it."),
];

/// rc162: the first-spell hint when the spell is in no slot of the active set (the player emptied it, or `--progression
/// off` filled the sets).
pub const FIRST_SPELL_MENU: &str = "{SpellSelect} opens your spells: put {spell} in a slot, cast with {Spell1}-{Spell4}.";

/// rc162: `OPENHL_FIRST_SPELL_HINT=0`: no hint after the first learned spell.
pub fn first_spell_hint() -> bool {
    shared::social::env_on("OPENHL_FIRST_SPELL_HINT")
}

/// rc162: the first-spell hint's text for `spell` (a spell key): its key when it sits in the active set (`slots`), else
/// how to slot it. `None` for a key that is not cast from the spell sets (a potion recipe).
pub fn first_spell_text(spell: &str, slots: &[Option<shared::combat::Spell>; 4], key: impl Fn(crate::bindings::Act) -> KeyCode) -> Option<String> {
    use crate::bindings::{Act, key_label};
    let label = shared::school::spell_label(spell);
    if spell == shared::school::PROTEGO {
        return Some(HINTS.iter().find(|h| h.0 == "first_spell")?.1.replace("{spell}", &label).replace("{slot}", &key_label(key(Act::Protego))));
    }
    let s = shared::combat::Spell::ALL.into_iter().find(|s| shared::school::spell_key(*s) == spell && shared::combat::slottable(*s))?;
    let acts = [Act::Spell1, Act::Spell2, Act::Spell3, Act::Spell4];
    let text = match slots.iter().position(|x| *x == Some(s)) {
        Some(i) => HINTS.iter().find(|h| h.0 == "first_spell")?.1.replace("{slot}", &key_label(key(acts[i]))),
        None => FIRST_SPELL_MENU.to_owned(),
    };
    Some(fill_keys(&text.replace("{spell}", &label), key))
}

/// rc162: is this lesson result the character's first learned spells (every castable spell they know came from it)?
/// Returns the spell to show.
pub fn first_learned<'a>(learned: &'a [String], known: &[String]) -> Option<&'a str> {
    let castable = |k: &str| k == shared::school::PROTEGO || shared::combat::Spell::ALL.into_iter().any(|s| shared::school::spell_key(s) == k && shared::combat::slottable(s));
    let first = learned.iter().find(|k| castable(k))?;
    known.iter().filter(|k| castable(k)).all(|k| learned.contains(k)).then_some(first.as_str())
}

/// rc162: the tracker's objective while "Your First Lesson" has no class left today ([`catchup_due`]): how to start a
/// catch-up lesson (a short line: the tracker wraps longer ones into its title), naming the timetable row of the first class that teaches a spell (its number starts it).
/// `OPENHL_CATCHUP_OBJECTIVE=0`: the quest's own objective stays.
pub fn catchup_objective(timetable: &[shared::school::ClassSlot]) -> Option<String> {
    if !shared::social::env_on("OPENHL_CATCHUP_OBJECTIVE") {
        return None;
    }
    let spell = |k: &String| !k.starts_with("Recipe:");
    Some(match timetable.iter().take(8).position(|c| c.teaches.iter().any(spell)) {
        Some(i) => format!("Press [ then {} for {}", i + 1, timetable[i].subject.name()),
        None => "Press [ then a class's number".to_owned(),
    })
}

/// rc161: the catch-up hint is due when the tracked step is to attend a class and it has no marker (no class left on
/// today's timetable): a catch-up lesson counts, and nothing on screen said so.
/// rc166-walk: never while a lesson is running (`in_lesson`): a class whose bell has ended still runs its own length, so
/// the tracker said "Press [ then 3 for Charms" and the hint "No class left today" during the very lesson that completes
/// the step. `OPENHL_CATCHUP_IN_LESSON=1`: as before.
pub fn catchup_due(track: Option<&shared::quests::QuestTrack>, in_lesson: bool) -> bool {
    (!in_lesson || catchup_in_lesson()) && track.is_some_and(|t| t.quest.as_deref().is_some_and(|q| q == "starter_class") && t.at.is_none())
}

/// rc166-walk: the server tracks the guide's catch-up line ("Take a Charms catch-up lesson") after a first lesson that
/// taught no spell; the tracker shows it as [`catchup_objective`]'s key line too (not the "No class left" hint).
pub fn catchup_lead(track: Option<&shared::quests::QuestTrack>) -> bool {
    track.is_some_and(|t| t.suggestion && t.quest.is_none() && t.objective.en.starts_with("Take a ") && t.objective.en.ends_with(" catch-up lesson"))
}

/// rc166-walk: `OPENHL_CATCHUP_IN_LESSON=1`: the catch-up lead shows during a lesson too (rc165).
fn catchup_in_lesson() -> bool {
    std::env::var("OPENHL_CATCHUP_IN_LESSON").is_ok_and(|v| v.trim() == "1")
}

/// rc160: the hints a session's clock alone brings (s after arriving, id): the welcome at once, then how to cast and
/// where classes are, spaced so the first objective has the screen. Everything else waits for its moment.
pub const TIMED: [(f32, &str); 3] = [(3.0, "welcome"), (45.0, "spells"), (100.0, "classes")];

/// rc160: chat is explained when another player first comes near, or by this point in a session.
const CHAT_HINT_S: f32 = 300.0;
/// rc160: Floo Flames are explained the first time one is this close (it shows on the compass), or by this point.
const FLOO_SEE_M: f32 = 40.0;
const FLOO_INTRO_LATE_S: f32 = 600.0;

/// rc160: the hints due now from the session clock and what is around the player (each still shown once).
pub fn due(t: f32, online: bool, player_near: bool, flame_m: Option<f32>, overland: bool) -> Vec<&'static str> {
    let mut v: Vec<&'static str> = TIMED.iter().filter(|(at, _)| t >= *at).map(|(_, id)| *id).collect();
    if online && (player_near || t >= CHAT_HINT_S) {
        v.push("chat");
    }
    if overland && t >= FLOO_INTRO_S && (flame_m.is_some_and(|d| d <= FLOO_SEE_M) || t >= FLOO_INTRO_LATE_S) {
        v.push("floo_intro");
    }
    v
}

#[derive(Resource, Default)]
pub struct HlHints {
    /// Character → seen hint ids.
    seen: BTreeMap<String, BTreeSet<String>>,
    loaded: bool,
    queue: Vec<&'static str>,
    /// The hint up now and the real time it started.
    showing: Option<(&'static str, f32)>,
    next_at: f32,
    /// When the local player first appeared (real seconds).
    arrived: Option<f32>,
    was_curfew: bool,
    was_overland: bool,
    holder: Option<Entity>,
    /// Server-plugin hints (`hlui::plugin`): already-composed text, shown after ours, never
    /// recorded as seen (the server decides when to send one).
    plugin: Vec<String>,
    /// rc162: the first-spell hint's text, composed when it is queued ([`first_spell_text`]).
    first_spell: Option<String>,
}

pub fn register(app: &mut App) {
    app.init_resource::<HlHints>()
        .init_resource::<TravelPrompts>()
        .init_resource::<UnlearnedBanner>()
        .add_systems(Update, (triggers, show, travel_prompts, broom_blocked, unlearned_blocked).chain().in_set(crate::net::NetSet));
}

fn mode() -> String {
    std::env::var("OPENHL_HINTS").unwrap_or_default()
}

fn file() -> Option<PathBuf> {
    std::env::var_os("OPENHL_HINTS_FILE").map(PathBuf::from).or_else(|| shared::paths::openhl_path("hints.ron"))
}

impl HlHints {
    fn load(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        if mode() == "all" {
            return;
        }
        if let Some(t) = file().and_then(|p| std::fs::read_to_string(p).ok()) {
            self.seen = ron::from_str(&t).unwrap_or_default();
        }
    }

    fn save(&self) {
        let Some(p) = file() else { return };
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(t) = ron::ser::to_string_pretty(&self.seen, ron::ser::PrettyConfig::default()) {
            let _ = std::fs::write(p, t);
        }
    }

    /// Queues a server plugin's hint (text already marked as server content).
    pub fn plugin_hint(&mut self, text: String) {
        if self.plugin.len() < 4 && !self.plugin.contains(&text) {
            self.plugin.push(text);
        }
    }

    /// Whether this character has been shown `id` (or has it queued / up now).
    pub fn seen(&self, who: &str, id: &str) -> bool {
        self.seen.get(who).is_some_and(|s| s.contains(id)) || self.queue.contains(&id) || self.showing.is_some_and(|s| s.0 == id)
    }

    /// Queues `id` unless this character has seen it (or it's queued / up already).
    pub fn want(&mut self, who: &str, id: &'static str) {
        let seen = self.seen.get(who).is_some_and(|s| s.contains(id));
        if !seen && !self.queue.contains(&id) && self.showing.map(|s| s.0) != Some(id) {
            self.queue.push(id);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn triggers(
    mut h: ResMut<HlHints>,
    time: Res<Time<Real>>,
    net: Option<Res<crate::net::NetSettings>>,
    me: Query<(&GlobalTransform, Option<&shared::combat::Vitals>), With<LocalPlayer>>,
    others: Query<(&GlobalTransform, &crate::net::avatar::RemoteAvatar)>,
    // rc160: a player is a replicated body that is neither an NPC nor a creature (an avatar whose body just despawned,
    // an NPC streaming out, read as "another witch or wizard" with no player online).
    players: Query<(), (With<crate::net::RemoteView>, Without<shared::net::Npc>, Without<shared::enemy::Creature>)>,
    (school, journal, loadout): (Option<Res<crate::school::SchoolView>>, Option<Res<crate::quests::QuestJournal>>, Option<Res<crate::net::combat::ClientLoadout>>),
    points: Option<Res<crate::floo::FlooPoints>>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    (flight, cam, ws, shelter): (
        Query<&shared::flight::Flight, With<LocalPlayer>>,
        Query<&GlobalTransform, With<crate::camera::OrbitCam>>,
        Option<Res<crate::world::stream::WorldStream>>,
        Option<Res<crate::render::rainocc::CameraShelter>>,
    ),
) {
    if mode() == "0" {
        return;
    }
    let Ok((gt, vitals)) = me.single() else { return };
    h.load();
    let who = net.as_ref().map(|n| n.args.name.clone()).unwrap_or_default();
    let now = time.elapsed_secs();
    let arrived = *h.arrived.get_or_insert(now);
    let t = now - arrived;
    let p = gt.translation();
    let player_near = others.iter().any(|(o, a)| players.contains(a.data) && o.translation().distance_squared(p) < 30.0 * 30.0);
    // rc166-walk: a player standing at the spawn (on a live realm everyone arrives in the same courtyard) brought the duel
    // warning and chat before the welcome: they wait for it, and chat comes before the duel warning.
    let welcome_shown = h.seen.get(&who).is_some_and(|s| s.contains("welcome"));
    let player_near = player_hint_now(player_near, welcome_shown);
    let overland = world.as_deref().is_none_or(|w| *w == crate::dungeons::travel::CurrentWorld::Overland);
    let feet = p - Vec3::Y * shared::movement::FLOAT_HEIGHT;
    let flame_m = points.as_deref().and_then(|ps| ps.0.iter().map(|f| f.pos.distance(feet)).min_by(f32::total_cmp));
    // rc160: the clock brings the welcome, casting and classes; chat and the Floo wait for their moment (chat and voice
    // exist only with a server). The Floo: where flames are when one is in sight, then how to use one the first time you
    // stand at one (the server's own discovery count was a poor trigger, as a new character's three starting flames
    // arrive at join and fired "found" with no flame in sight).
    for id in due(t, net.is_some(), player_near, flame_m, overland) {
        h.want(&who, id);
    }
    if player_near {
        h.want(&who, "pvp");
    }
    let curfew = school.as_ref().is_some_and(|s| s.curfew.curfew);
    if curfew && !h.was_curfew {
        h.want(&who, "curfew");
    }
    h.was_curfew = curfew;
    if vitals.is_some_and(|v| v.hp <= 0.0) {
        h.want(&who, "knockout");
    }
    if overland && flame_m.is_some_and(|d| d <= FLOO_HINT_M) {
        h.want(&who, "floo");
    }
    // Broom: how to mount (outdoors on foot, until the character has flown once), then the
    // flight keys on the first ride.
    let on_broom = flight.single().is_ok_and(|f| f.mode == shared::flight::MoveMode::Broom);
    if on_broom {
        h.want(&who, "broom_fly");
    } else if overland && t >= BROOM_HINT_S && !h.seen(&who, "broom_fly") && !crate::render::rainocc::camera_indoors(ws.as_deref(), cam.single().ok().map(|c| c.translation()), shelter.as_deref()) {
        h.want(&who, "broom");
    }
    if !overland && h.was_overland {
        h.want(&who, "dungeon");
    }
    if journal.as_deref().is_some_and(|j| j.synced && catchup_due(j.track.as_ref(), school.as_ref().is_some_and(|s| s.lesson.is_some()))) {
        h.want(&who, "catchup");
    }
    // rc162: a lesson just taught the character's first spell: the key that casts it.
    if first_spell_hint()
        && !h.seen(&who, "first_spell")
        && let Some(v) = school.as_deref()
        && let (Some((l, at)), Some(sync)) = (v.result.as_ref(), v.sync.as_ref())
        // rc164-first: with spells ungated (`--progression off`) the lesson taught nothing new to cast.
        && (sync.gated || !crate::school::ui::ungated_text())
        && now - at < 30.0
        && let Some(r) = l.result.as_ref()
        && let Some(spell) = first_learned(&r.learned, &sync.spells)
        && let Some(t) = first_spell_text(spell, &loadout.as_deref().map_or([None; 4], |lo| lo.active_set()), crate::bindings::key)
    {
        h.first_spell = Some(t);
        h.want(&who, "first_spell");
    }
    h.was_overland = overland;
}

/// `UI_BP_HUDHint`'s backdrop (`BG`: HL's drop shadow, black at 55 %). Its image never drew in
/// ui-16 / ui-17 although present in the tree, so it is a flat fill
/// ([`super::build::ensure_backdrop`]).
fn hint_backdrop(commands: &mut Commands, inst: &super::build::HlInstance) {
    if let Some(e) = inst.get("HintHUD/BG") {
        super::build::ensure_backdrop(commands, e, Color::srgba(0.0, 0.0, 0.0, 0.55), None);
    }
}

/// `showing`'s id while a plugin hint is up.
const PLUGIN_ID: &str = "plugin";

fn text(id: &str) -> String {
    fill_keys(HINTS.iter().find(|h| h.0 == id).map_or("", |h| h.1), crate::bindings::key)
}

/// `{Act}` (an action's saved id, `bindings::Act::id`) → that action's key label now.
/// Unknown names stay as written.
pub fn fill_keys(s: &str, key: impl Fn(crate::bindings::Act) -> KeyCode) -> String {
    let mut out = s.to_owned();
    for a in crate::bindings::Act::ALL {
        let tag = format!("{{{}}}", a.id());
        if out.contains(&tag) {
            out = out.replace(&tag, &crate::bindings::key_label(key(a)));
        }
    }
    out
}

/// rc166-walk: a hint waits while a travel curtain is up (`curtain`): the knock-out hint was shown under the Hospital
/// Wing's wake-up screen and gone when it lifted. `OPENHL_NOTICE_HOLD=0` (also the quest banners'): as before.
pub fn hold_for_curtain(curtain: bool) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    curtain && *ON.get_or_init(|| shared::social::env_on("OPENHL_NOTICE_HOLD"))
}

/// rc166-walk: a showing hint's start moved on by a frame's `dt` (its age stands still while a curtain is up).
pub fn paused_start(at: f32, dt: f32) -> f32 {
    at + dt
}

/// rc166-walk: may a nearby player's hints (chat, duels) be queued now? Only once the welcome has shown.
/// `OPENHL_WELCOME_FIRST=0`: at once, as before.
pub fn player_hint_now(player_near: bool, welcome_shown: bool) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    player_near && (welcome_shown || !*ON.get_or_init(|| shared::social::env_on("OPENHL_WELCOME_FIRST")))
}

/// Hints about the Overland only (Floo flames, mounting a broom outdoors): never shown in a dungeon.
pub const OVERLAND_ONLY: [&str; 3] = ["floo_intro", "floo", "broom"];

#[allow(clippy::too_many_arguments)]
fn show(
    mut commands: Commands,
    mut h: ResMut<HlHints>,
    hud: Res<super::hud::HlHud>,
    time: Res<Time<Real>>,
    blocked: Option<Res<InputBlocked>>,
    playable: Option<Res<crate::camera::Playable>>,
    net: Option<Res<crate::net::NetSettings>>,
    mut players: Query<&mut HlAnimPlayer>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    school: Option<Res<crate::school::SchoolView>>,
    transit: Option<Res<crate::transit::TransitView>>,
) {
    let Some((holder, inst, _)) = hud.instance() else { return };
    let (Some(panel), Some(label)) = (inst.get("HintHUD"), inst.get("HintHUD/HintText")) else { return };
    let now = time.elapsed_secs();
    // In a dungeon, the Overland's hints (Floo, "you're outdoors: mount your broom") don't apply: one
    // queued outside (shown only once the dungeon's curtain lifted, RC39) or still up is dropped.
    let overland = world.as_deref().is_none_or(|w| *w == crate::dungeons::travel::CurrentWorld::Overland);
    if !overland {
        h.queue.retain(|id| !OVERLAND_ONLY.contains(id));
        if h.showing.is_some_and(|s| OVERLAND_ONLY.contains(&s.0)) {
            set_shown(&mut commands, panel, false);
            h.showing = None;
            h.next_at = now + GAP_S;
        }
    }
    if h.holder != Some(holder) {
        // A (re)built HUD starts with the hint hidden.
        h.holder = Some(holder);
        if let Some((id, _)) = h.showing.take()
            && id != PLUGIN_ID
        {
            h.queue.insert(0, id);
        }
    }
    // rc166-walk: a hint already up when a travel curtain comes (the knock-out hint, then "Waking up in the Hospital
    // Wing") keeps its remaining time for after the curtain: its clock stands still while the curtain is up.
    if let Some((id, at)) = h.showing
        && hold_for_curtain(transit.as_ref().is_some_and(|t| t.owns_screen()))
    {
        h.showing = Some((id, paused_start(at, time.delta_secs())));
    }
    if let Some((_, at)) = h.showing {
        let age = now - at;
        if age >= SHOW_S + OUTRO_S {
            set_shown(&mut commands, panel, false);
            h.showing = None;
            h.next_at = now + GAP_S;
        } else if age >= SHOW_S
            && age - time.delta_secs() < SHOW_S
            && let Ok(mut p) = players.get_mut(holder)
        {
            p.play(inst, "HintHUD/Hint_Outro", false);
        }
        return;
    }
    // rc162: nor under the fade of a curfew catch (the first-spell hint showed under it and was gone after).
    let caught = school.as_deref().and_then(|v| v.caught_at).is_some_and(|at| now - at < 3.5);
    // rc166-walk: nor under a travel curtain (the knock-out hint played under "Waking up in the Hospital Wing").
    let curtain = hold_for_curtain(transit.as_ref().is_some_and(|t| t.owns_screen()));
    let busy = blocked.is_some_and(|b| b.0) || playable.is_some_and(|p| !p.0) || caught || curtain;
    if busy || now < h.next_at || (h.queue.is_empty() && h.plugin.is_empty()) {
        return;
    }
    if h.queue.is_empty() {
        let t = h.plugin.remove(0);
        info!("hints: plugin");
        set_text(&mut commands, label, t);
        hint_backdrop(&mut commands, inst);
        set_shown(&mut commands, panel, true);
        if let Ok(mut p) = players.get_mut(holder) {
            p.play(inst, "HintHUD/Hint_Intro", false);
        }
        h.showing = Some((PLUGIN_ID, now));
        return;
    }
    let id = h.queue.remove(0);
    let who = net.as_ref().map(|n| n.args.name.clone()).unwrap_or_default();
    let bot = net.as_ref().is_some_and(|n| n.args.bot.is_some());
    h.seen.entry(who).or_default().insert(id.to_owned());
    if !bot && mode() != "all" {
        h.save();
    }
    info!("hints: {id}");
    let t = if id == "first_spell" { h.first_spell.clone().unwrap_or_else(|| text(id)) } else { text(id) };
    set_text(&mut commands, label, t);
    hint_backdrop(&mut commands, inst);
    set_shown(&mut commands, panel, true);
    if let Ok(mut p) = players.get_mut(holder) {
        p.play(inst, "HintHUD/Hint_Intro", false);
    }
    h.showing = Some((id, now));
}

/// Which traversal key prompt HL's legend bar shows now ([`prompt_set`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptSet {
    /// On foot outdoors: the broom key.
    Mount,
    /// Just mounted: the flight keys.
    Flying,
    /// Flying Keys (`crate::flykeys`): this player's key is at its cabinet, slap it in.
    Slap,
    /// Flying Keys: at this player's own house chest with House Tokens, deposit them.
    Deposit,
    /// Guidance pass: at this player's own house chest with nothing to deposit: the house project.
    Project,
}

/// The flight keys stay up this long after each mount...
const FLY_PROMPT_S: f32 = 20.0;
/// ...for this many rides a session.
const FLY_PROMPT_RIDES: u32 = 3;

/// What the traversal legend shows: the flight keys for [`FLY_PROMPT_S`] after each of the first
/// [`FLY_PROMPT_RIDES`] mounts; the broom key outdoors on foot until the character has flown once
/// (`flown`: its `broom_fly` hint was shown); else nothing.
pub fn prompt_set(on_broom: bool, outdoors: bool, mounted_for: f32, rides: u32, flown: bool) -> Option<PromptSet> {
    if on_broom {
        (rides <= FLY_PROMPT_RIDES && mounted_for < FLY_PROMPT_S).then_some(PromptSet::Flying)
    } else {
        (outdoors && !flown).then_some(PromptSet::Mount)
    }
}

impl PromptSet {
    /// (action, label) per legend item.
    fn items(self) -> &'static [(crate::bindings::Act, &'static str)] {
        use crate::bindings::Act;
        match self {
            PromptSet::Mount => &[(Act::Broom, "Mount broom")],
            PromptSet::Flying => &[(Act::Jump, "Fly up"), (Act::Descend, "Fly down"), (Act::Sprint, "Boost"), (Act::Turbo, "Turbo"), (Act::Broom, "Dismount")],
            PromptSet::Slap => &[(Act::Interact, "Slap the key")],
            PromptSet::Deposit => &[(Act::Interact, "Deposit House Tokens")],
            PromptSet::Project => &[(Act::Interact, "House Project")],
        }
    }
}

/// HL's key glyph names to try for a key (`UI_T_cbi_Keyboard_<name>`), best first. Letters and
/// digits are their own glyph; HL's names for the wide keys aren't in any table we read, so the
/// likely spellings are all requested and the first that exists wins
/// ([`super::build::bind_legend`] falls back to the key's label as text when none does).
pub fn glyph_candidates(k: KeyCode) -> Vec<String> {
    let alts: &[&str] = match k {
        KeyCode::Space => &["SpaceBar", "Space", "Spacebar"],
        KeyCode::ShiftLeft | KeyCode::ShiftRight => &["Shift", "LeftShift", "Shift_L"],
        KeyCode::ControlLeft | KeyCode::ControlRight => &["Control", "Ctrl", "LeftControl"],
        KeyCode::AltLeft | KeyCode::AltRight => &["Alt", "LeftAlt"],
        KeyCode::Enter => &["Enter", "Return"],
        _ => &[],
    };
    if alts.is_empty() { vec![crate::bindings::key_label(k)] } else { alts.iter().map(|s| (*s).to_owned()).collect() }
}

/// The glyph name to bind for a key: the first candidate HL has an icon for, else the key's
/// plain label (so [`super::build::bind_legend`] shows readable text, not a guessed glyph name
/// like "SpaceBar" or an empty string).
fn pick_glyph(cands: &[String], label: &str, has_icon: impl Fn(&str) -> bool) -> String {
    cands.iter().find(|c| has_icon(c)).cloned().unwrap_or_else(|| label.to_owned())
}

#[derive(Resource, Default)]
struct TravelPrompts {
    /// Our holder node and what it shows.
    root: Option<Entity>,
    shown: Option<PromptSet>,
    /// Mounts this session, and when the current ride began (real s).
    rides: u32,
    mounted_at: Option<f32>,
}

/// HL's legend bar with the traversal keys ([`prompt_set`]), above the HUD's bottom edge.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn travel_prompts(
    mut commands: Commands,
    mut st: ResMut<TravelPrompts>,
    mut ui: ResMut<super::HlUi>,
    theme: Res<crate::ui_theme::UiTheme>,
    h: Res<HlHints>,
    time: Res<Time<Real>>,
    net: Option<Res<crate::net::NetSettings>>,
    (blocked, playable, world, school): (Option<Res<InputBlocked>>, Option<Res<crate::camera::Playable>>, Option<Res<crate::dungeons::travel::CurrentWorld>>, Option<Res<crate::school::ui::SchoolUi>>),
    flight: Query<&shared::flight::Flight, With<LocalPlayer>>,
    (cam, ws, shelter): (Query<&GlobalTransform, With<crate::camera::OrbitCam>>, Option<Res<crate::world::stream::WorldStream>>, Option<Res<crate::render::rainocc::CameraShelter>>),
    win: Query<&Window, With<bevy::window::PrimaryWindow>>,
    slap: Option<Res<crate::flykeys::SlapPrompt>>,
    deposit: Option<Res<crate::flykeys::DepositPrompt>>,
    project: Option<Res<crate::flykeys::NearHouseChest>>,
) {
    let now = time.elapsed_secs();
    let on_broom = flight.single().is_ok_and(|f| f.mode == shared::flight::MoveMode::Broom);
    match (on_broom, st.mounted_at) {
        (true, None) => {
            st.rides += 1;
            st.mounted_at = Some(now);
        }
        (false, Some(_)) => st.mounted_at = None,
        _ => {}
    }
    let who = net.as_ref().map(|n| n.args.name.clone()).unwrap_or_default();
    // Hidden under a menu, and under the school's `[` / `]` field-guide page (which leaves input free).
    let busy = blocked.is_some_and(|b| b.0) || playable.is_some_and(|p| !p.0) || mode() == "0" || school.is_some_and(|s| s.page_open());
    let overland = world.as_deref().is_none_or(|w| *w == crate::dungeons::travel::CurrentWorld::Overland);
    let outdoors = overland && !flight.is_empty() && !crate::render::rainocc::camera_indoors(ws.as_deref(), cam.single().ok().map(|c| c.translation()), shelter.as_deref());
    let want = if busy {
        None
    } else if slap.is_some_and(|s| s.0) {
        Some(PromptSet::Slap)
    } else if deposit.is_some_and(|d| d.0) {
        Some(PromptSet::Deposit)
    } else if project.is_some_and(|p| p.0) {
        Some(PromptSet::Project)
    } else {
        prompt_set(on_broom, outdoors, st.mounted_at.map_or(0.0, |t| now - t), st.rides, h.seen(&who, "broom_fly"))
    };
    if want == st.shown && (want.is_none() || st.root.is_some()) {
        return;
    }
    if let Some(r) = st.root.take() {
        if let Ok(mut e) = commands.get_entity(r) {
            e.despawn();
        }
        st.shown = None;
    }
    let Some(set) = want else { return };
    ui.request(super::map::LEGEND_BAR);
    ui.request(super::map::LEGEND_ITEM);
    let keys: Vec<(Vec<String>, KeyCode, &str)> = set.items().iter().map(|(a, label)| (glyph_candidates(crate::bindings::key(*a)), crate::bindings::key(*a), *label)).collect();
    let all: Vec<&str> = keys.iter().flat_map(|(c, _, _)| c.iter().map(String::as_str)).collect();
    if !theme.settled() || ui.ready(super::map::LEGEND_BAR).is_none() || ui.ready(super::map::LEGEND_ITEM).is_none() || !super::build::keys_ready(&mut ui, &all) {
        return;
    }
    let (wsize, sf) = win.single().map(|w| (crate::shot::view_size(w), w.scale_factor())).unwrap_or((Vec2::new(1920.0, 1080.0), 1.0));
    let scale = ui.dpi_scale(wsize, sf);
    let bar_size = super::build::desired_size(&ui, super::map::LEGEND_BAR);
    // Above the spell ring / minimap row, centred (where HL's tutorial prompts sit).
    let root = commands
        .spawn((
            Node { position_type: PositionType::Absolute, left: px(0), right: px(0), bottom: percent(17.0), height: px(bar_size.y.max(60.0) * scale), justify_content: JustifyContent::Center, ..default() },
            GlobalZIndex(6),
            Name::new("HL traversal prompts"),
        ))
        .id();
    if let Some((_, bar)) = super::build::spawn_widget(&mut commands, &ui, &theme, super::map::LEGEND_BAR, Some(root), None, scale, sf)
        && let Some(panel) = bar.get("LegendBox/NewLegendContainer").or_else(|| bar.get("NewLegendContainer")).or_else(|| bar.get("ParentLegendPanel"))
    {
        for (cands, key, label) in &keys {
            // The first glyph HL has, else the key's label (shown as text).
            let k = pick_glyph(cands, &crate::bindings::key_label(*key), |c| ui.icon(&super::build::key_icon_id(c)).is_some());
            if let Some((_, l)) = super::build::spawn_widget(&mut commands, &ui, &theme, super::map::LEGEND_ITEM, Some(panel), Some(Node { margin: UiRect::horizontal(px(12.0 * scale)), ..default() }), scale, sf) {
                super::build::bind_legend(&mut commands, &ui, &l, &[k.as_str()], label, scale);
            }
        }
    }
    info!("hints: traversal prompt {set:?}");
    st.root = Some(root);
    st.shown = Some(set);
}

/// B while knocked out (`shared::net::block_flight`, the only rule that refuses a mount) says
/// why in HL's error banner (`UI_BP_ErrorMessage`), instead of silently doing nothing.
fn broom_blocked(
    mut commands: Commands,
    keys: Res<ButtonInput<KeyCode>>,
    hud: Res<super::hud::HlHud>,
    blocked: Option<Res<InputBlocked>>,
    timeline: Option<Res<lightyear::prelude::LocalTimeline>>,
    me: Query<&shared::combat::CombatState, With<LocalPlayer>>,
    mut players: Query<&mut HlAnimPlayer>,
) {
    if blocked.is_some_and(|b| b.0) || !keys.just_pressed(crate::bindings::key(crate::bindings::Act::Broom)) {
        return;
    }
    let tick = timeline.map_or(0, |t| t.tick().0);
    if !me.single().is_ok_and(|st| st.knocked_out(tick)) {
        return;
    }
    let Some((holder, inst, _)) = hud.instance() else { return };
    if let Some(b) = inst.get("UI_BP_ErrorMessage") {
        set_shown(&mut commands, b, true);
    }
    if let Some(t) = inst.get("UI_BP_ErrorMessage/errorMessage") {
        set_text(&mut commands, t, "You can't fly while knocked out");
    }
    if let Some(i) = inst.get("UI_BP_ErrorMessage/ErrorImage") {
        set_shown(&mut commands, i, false);
    }
    super::hud::error_backdrop(&mut commands, inst);
    if let Ok(mut p) = players.get_mut(holder) {
        p.play(inst, "UI_BP_ErrorMessage/ShowErrorMessage", false);
    }
}

/// rc164: the error banner's line for a spell key the character hasn't learned.
pub fn unlearned_text(key: &str) -> String {
    format!("You haven't learned {} yet: classes teach spells.", shared::school::spell_label(key))
}

/// rc164: `OPENHL_UNLEARNED_HINT=0`: a spell key pressed before the spell is learned does nothing on screen (the server
/// refuses the cast silently), as before.
pub fn unlearned_hint() -> bool {
    shared::social::env_on("OPENHL_UNLEARNED_HINT")
}

/// rc164: the banner shows at most this many times a session, this many seconds apart.
pub const UNLEARNED_MAX: u32 = 3;
pub const UNLEARNED_GAP_S: f32 = 12.0;

/// rc164: the spell key a press asked for that the server will refuse as not learned: a gated character, not in a
/// lesson (a running lesson lets its students practise its spells), the key not among the learned spells. `None` with
/// no school record yet, or with progression off (every spell ungated).
pub fn unlearned<'a>(asked: Option<&'a str>, sync: Option<&shared::school::SchoolSync>, in_lesson: bool) -> Option<&'a str> {
    let (key, sync) = (asked?, sync?);
    (sync.gated && !in_lesson && !sync.spells.iter().any(|k| k == key)).then_some(key)
}

/// rc164: may the banner show now (`shown` times so far this session, the last at `last`)?
pub fn unlearned_due(shown: u32, last: Option<f32>, now: f32) -> bool {
    shown < UNLEARNED_MAX && last.is_none_or(|t| now - t >= UNLEARNED_GAP_S)
}

#[derive(Resource, Default)]
struct UnlearnedBanner {
    shown: u32,
    last: Option<f32>,
}

/// rc164: a spell asked for before class has taught it (Lumos, Revelio, Reparo through `utility`'s casts, a key or a
/// bot step alike; Protego's key) says why nothing happened, in HL's error banner (as B does while knocked out). Decided
/// from the school record the client already has (`SchoolSync::spells`, `gated`): no message from the server.
#[allow(clippy::too_many_arguments)]
fn unlearned_blocked(
    mut commands: Commands,
    keys: Res<ButtonInput<KeyCode>>,
    time: Res<Time<Real>>,
    hud: Res<super::hud::HlHud>,
    blocked: Option<Res<InputBlocked>>,
    school: Option<Res<crate::school::SchoolView>>,
    mut state: ResMut<UnlearnedBanner>,
    mut players: Query<&mut HlAnimPlayer>,
) {
    let asked_utility = crate::utility::ASKED.lock().map(|mut a| std::mem::take(&mut *a)).unwrap_or_default();
    if !unlearned_hint() {
        return;
    }
    let now = time.elapsed_secs();
    let protego = !blocked.is_some_and(|b| b.0) && keys.just_pressed(crate::bindings::key(crate::bindings::Act::Protego));
    let asked = asked_utility.first().map(|u| u.key()).or(protego.then_some(shared::school::PROTEGO));
    let view = school.as_deref();
    let Some(spell) = unlearned(asked, view.and_then(|v| v.sync.as_ref()), view.is_some_and(|v| v.lesson.is_some())) else { return };
    if !unlearned_due(state.shown, state.last, now) {
        return;
    }
    let Some((holder, inst, _)) = hud.instance() else { return };
    state.shown += 1;
    state.last = Some(now);
    info!("hints: unlearned {spell}");
    if let Some(b) = inst.get("UI_BP_ErrorMessage") {
        set_shown(&mut commands, b, true);
    }
    if let Some(t) = inst.get("UI_BP_ErrorMessage/errorMessage") {
        set_text(&mut commands, t, &unlearned_text(spell));
    }
    if let Some(i) = inst.get("UI_BP_ErrorMessage/ErrorImage") {
        set_shown(&mut commands, i, false);
    }
    super::hud::error_backdrop(&mut commands, inst);
    if let Ok(mut p) = players.get_mut(holder) {
        p.play(inst, "UI_BP_ErrorMessage/ShowErrorMessage", false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((triggers, show, travel_prompts, broom_blocked, unlearned_blocked).chain());
        s.initialize(&mut world).unwrap();
    }

    /// rc107: the key legend (here "Slap the key") goes under the school's `[` / `]` page, as under a menu, and the
    /// one up stays while no page is open.
    #[test]
    fn prompts_hide_under_the_school_pages() {
        let mut world = World::new();
        let root = world.spawn_empty().id();
        world.insert_resource(TravelPrompts { root: Some(root), shown: Some(PromptSet::Slap), ..default() });
        world.insert_resource(crate::flykeys::SlapPrompt(true));
        world.init_resource::<super::super::HlUi>();
        world.init_resource::<crate::ui_theme::UiTheme>();
        world.init_resource::<HlHints>();
        world.init_resource::<Time<Real>>();
        world.init_resource::<crate::school::ui::SchoolUi>();
        let mut s = Schedule::default();
        s.add_systems(travel_prompts);
        s.run(&mut world);
        assert_eq!(world.resource::<TravelPrompts>().root, Some(root), "no page: the legend stays");
        let mut ui = world.resource_mut::<crate::school::ui::SchoolUi>();
        ui.show_timetable = true;
        ui.panel = vec!["Year 7 timetable".into()];
        s.run(&mut world);
        let st = world.resource::<TravelPrompts>();
        assert!(st.root.is_none() && st.shown.is_none(), "record page: hidden");
        assert!(world.get_entity(root).is_err());
    }

    /// rc164: a spell key pressed before class taught the spell says so, a few times a session at most; never with
    /// progression off, in a lesson (its spells are practised there), or for a learned spell.
    #[test]
    fn an_unlearned_spell_says_why() {
        use shared::school::{LUMOS, PROTEGO, SchoolSync};
        assert_eq!(unlearned_text(LUMOS), "You haven't learned Lumos yet: classes teach spells.");
        assert_eq!(unlearned_text(PROTEGO), "You haven't learned Protego yet: classes teach spells.");
        let new = SchoolSync { gated: true, spells: vec!["BasicCast".into()], ..Default::default() };
        assert_eq!(unlearned(Some(LUMOS), Some(&new), false), Some(LUMOS));
        assert_eq!(unlearned(Some(LUMOS), Some(&new), true), None, "practised in a lesson");
        assert_eq!(unlearned(None, Some(&new), false), None);
        assert_eq!(unlearned(Some(LUMOS), None, false), None, "no record yet");
        let taught = SchoolSync { spells: vec![LUMOS.into()], ..new.clone() };
        assert_eq!(unlearned(Some(LUMOS), Some(&taught), false), None);
        let off = SchoolSync { gated: false, ..new };
        assert_eq!(unlearned(Some(LUMOS), Some(&off), false), None, "--progression off: every spell is castable");
        assert!(unlearned_due(0, None, 5.0));
        assert!(!unlearned_due(1, Some(5.0), 5.0 + UNLEARNED_GAP_S - 0.1), "never twice in a row");
        assert!(unlearned_due(1, Some(5.0), 5.0 + UNLEARNED_GAP_S));
        assert!(!unlearned_due(UNLEARNED_MAX, Some(0.0), 1000.0), "a few times a session at most");
    }

    /// Owner's playtest (2026-10-12): the broom and Floo were undiscoverable.
    #[test]
    fn traversal_hints_exist_and_name_the_bound_keys() {
        use crate::bindings::Act;
        for id in ["floo_intro", "floo", "broom", "broom_fly"] {
            assert!(HINTS.iter().any(|h| h.0 == id), "missing hint {id}");
        }
        let default = |a: Act| a.default_key();
        let fly = fill_keys(HINTS.iter().find(|h| h.0 == "broom_fly").unwrap().1, default);
        assert_eq!(fly, "Flying: Space up, C down, L Shift boost, R turbo, B to dismount. Steer with the mouse.");
        assert!(fill_keys(HINTS.iter().find(|h| h.0 == "broom").unwrap().1, default).starts_with("Press B "));
        // A rebound key reads as bound.
        let rebound = |a: Act| if a == Act::Broom { KeyCode::KeyX } else { a.default_key() };
        assert!(fill_keys("{Broom} mounts", rebound).starts_with("X mounts"));
        // Every placeholder in every hint resolves (rc162: `{spell}` / `{slot}` are the first-spell hint's, filled when it
        // is queued by `first_spell_text`).
        for (id, t) in HINTS {
            assert!(!fill_keys(t, default).replace("{spell}", "").replace("{slot}", "").contains('{'), "unresolved key in hint {id}");
        }
    }

    #[test]
    fn traversal_prompt_rules() {
        // Outdoors on foot, never flown: the broom key.
        assert_eq!(prompt_set(false, true, 0.0, 0, false), Some(PromptSet::Mount));
        // Indoors, or once flown: nothing.
        assert_eq!(prompt_set(false, false, 0.0, 0, false), None);
        assert_eq!(prompt_set(false, true, 0.0, 1, true), None);
        // Riding: the flight keys for the first seconds of the first rides only.
        assert_eq!(prompt_set(true, true, 1.0, 1, true), Some(PromptSet::Flying));
        assert_eq!(prompt_set(true, false, 1.0, 1, true), Some(PromptSet::Flying), "indoor flight still shows the keys");
        assert_eq!(prompt_set(true, true, FLY_PROMPT_S + 1.0, 1, true), None);
        assert_eq!(prompt_set(true, true, 1.0, FLY_PROMPT_RIDES + 1, true), None);
        // The flight legend names up / down / boost / turbo / dismount.
        assert_eq!(PromptSet::Flying.items().len(), 5);
    }

    #[test]
    fn glyph_names_cover_the_traversal_keys() {
        assert_eq!(glyph_candidates(KeyCode::KeyB), vec!["B"]);
        assert_eq!(glyph_candidates(KeyCode::KeyC), vec!["C"]);
        assert!(glyph_candidates(KeyCode::Space).contains(&"Space".to_owned()));
        assert!(glyph_candidates(KeyCode::ShiftLeft).contains(&"Shift".to_owned()));
    }

    #[test]
    fn missing_glyph_falls_back_to_label() {
        let c = glyph_candidates(KeyCode::Space);
        assert_eq!(pick_glyph(&c, "Space", |g| g == "Space"), "Space");
        assert_eq!(pick_glyph(&c, "Space", |_| false), "Space");
        let c = glyph_candidates(KeyCode::ShiftLeft);
        assert_eq!(pick_glyph(&c, "L Shift", |_| false), "L Shift");
        assert_eq!(pick_glyph(&c, "L Shift", |g| g == "LeftShift"), "LeftShift");
    }

    #[test]
    fn seen_counts_queued_and_shown() {
        let mut h = HlHints::default();
        assert!(!h.seen("a", "broom_fly"));
        h.want("a", "broom_fly");
        assert!(h.seen("a", "broom_fly"));
        assert!(!h.seen("a", "broom"));
    }

    #[test]
    fn queue_once_per_character() {
        let mut h = HlHints::default();
        h.want("a", "welcome");
        h.want("a", "welcome");
        assert_eq!(h.queue, vec!["welcome"]);
        h.seen.entry("a".into()).or_default().insert("floo".into());
        h.want("a", "floo");
        h.want("b", "floo");
        assert_eq!(h.queue, vec!["welcome", "floo"]);
        assert!(HINTS.iter().all(|(_, t)| !t.is_empty() && t.len() < 160));
    }

    /// rc160 (first-play audit): the first minutes bring three hints, spaced, welcome first; chat and the Floo wait for
    /// their moment instead of queueing into a wall of popups.
    #[test]
    fn first_minutes_are_three_spaced_hints() {
        assert!(due(2.0, true, false, None, true).is_empty());
        assert_eq!(due(3.0, true, false, None, true), vec!["welcome"]);
        assert_eq!(due(90.0, true, false, Some(200.0), true), vec!["welcome", "spells"]);
        assert_eq!(due(120.0, true, false, Some(200.0), true), vec!["welcome", "spells", "classes"]);
        // Each timed hint gets the screen to itself (shown + outro + gap) before the next is due.
        for w in TIMED.windows(2) {
            assert!(w[1].0 - w[0].0 > SHOW_S + OUTRO_S + GAP_S, "{:?}", w);
        }
        assert_eq!(TIMED[0].1, "welcome");
        // Chat: online only, when a player comes near or late in the session.
        assert!(due(60.0, true, true, None, true).contains(&"chat"));
        assert!(!due(60.0, false, true, None, true).contains(&"chat"));
        assert!(!due(200.0, true, false, None, true).contains(&"chat"));
        assert!(due(CHAT_HINT_S, true, false, None, true).contains(&"chat"));
        // Floo Flames: when one is in sight on the Overland (not in the first seconds), else late.
        assert!(!due(FLOO_INTRO_S - 1.0, true, false, Some(5.0), true).contains(&"floo_intro"));
        assert!(due(FLOO_INTRO_S, true, false, Some(30.0), true).contains(&"floo_intro"));
        assert!(!due(300.0, true, false, Some(100.0), true).contains(&"floo_intro"));
        assert!(!due(300.0, true, false, Some(5.0), false).contains(&"floo_intro"), "never in a dungeon");
        assert!(due(FLOO_INTRO_LATE_S, true, false, None, true).contains(&"floo_intro"));
        // A flame in sight at spawn waits for the timed hints to have the screen first.
        assert!(!due(TIMED[2].0 + SHOW_S, true, false, Some(5.0), true).contains(&"floo_intro"));
        assert!(FLOO_INTRO_S > TIMED[2].0 + SHOW_S + OUTRO_S + GAP_S && FLOO_INTRO_S < BROOM_HINT_S);
    }

    /// rc161: the catch-up hint comes when "Your First Lesson" has no marker (no class left today), not while it has one.
    #[test]
    fn catchup_hint_when_the_first_lesson_has_no_class_left() {
        use shared::quests::{QuestTrack, Txt};
        let t = |quest: &str, at: Option<Vec3>| QuestTrack { quest: Some(quest.into()), title: Txt::en("Your First Lesson"), objective: Txt::en("Attend a class"), have: 0, need: 1, at, suggestion: false };
        assert!(catchup_due(Some(&t("starter_class", None)), false));
        assert!(!catchup_due(Some(&t("starter_class", Some(Vec3::ONE))), false), "a class to walk to: the marker leads");
        assert!(!catchup_due(Some(&t("daily_harvest", None)), false));
        assert!(!catchup_due(None, false));
        assert!(hold_for_curtain(true) && !hold_for_curtain(false), "a hint waits for the curtain to lift");
        assert_eq!(paused_start(10.0, 0.5) - 10.0, 0.5, "a showing hint's age stands still under a curtain");
        assert!(!player_hint_now(true, false), "a player at the spawn waits for the welcome");
        let lead = QuestTrack { quest: None, title: Txt::en("What next?"), objective: Txt::en("Take a Charms catch-up lesson"), have: 0, need: 0, at: None, suggestion: true };
        assert!(catchup_lead(Some(&lead)) && !catchup_due(Some(&lead), false), "the tracker line, not the no-class hint");
        assert!(player_hint_now(true, true) && !player_hint_now(false, true));
        // rc166-walk: the class's bell ended but its lesson runs on: no catch-up lead during it.
        assert!(!catchup_due(Some(&t("starter_class", None)), true));
    }

    /// rc162: a lesson that teaches a character's first spell brings one hint with the key that casts it (the slot it was
    /// put in, Protego's key) or, with it in no active slot, how to slot it; a later spell brings none. The catch-up
    /// objective names the timetable row of the first class that teaches a spell.
    #[test]
    fn the_first_spell_hint_names_its_key() {
        use crate::bindings::Act;
        use shared::combat::Spell;
        let def = |a: Act| a.default_key();
        let slots = [Some(Spell::Lumos), None, None, None];
        assert_eq!(first_spell_text("Lumos", &slots, def).as_deref(), Some("Lumos is yours: press 1 to cast it."));
        assert_eq!(first_spell_text("Lumos", &[None; 4], def).as_deref(), Some("K opens your spells: put Lumos in a slot, cast with 1-4."));
        assert_eq!(first_spell_text("Protego", &[None; 4], def).as_deref(), Some("Protego is yours: press Q to cast it."));
        assert_eq!(first_spell_text("Recipe:Wiggenweld", &slots, def), None);
        let v = |ks: &[&str]| ks.iter().map(|k| k.to_string()).collect::<Vec<_>>();
        assert_eq!(first_learned(&v(&["Lumos"]), &v(&["BasicCast", "Lumos"])), Some("Lumos"));
        assert_eq!(first_learned(&v(&["Lumos"]), &v(&["BasicCast", "Protego", "Lumos"])), None, "not the first");
        assert_eq!(first_learned(&v(&["Recipe:Wiggenweld"]), &v(&["BasicCast", "Recipe:Wiggenweld"])), None);
        assert_eq!(first_learned(&[], &v(&["BasicCast"])), None);
        assert!(first_spell_hint());
        use shared::school::{ClassSlot, Subject};
        let row = |subject, teaches: &[&str]| ClassSlot { subject, teaches: v(teaches), ..Default::default() };
        let tt = [row(Subject::Herbology, &[]), row(Subject::Potions, &["Recipe:Wiggenweld"]), row(Subject::Charms, &["Lumos", "Reparo"])];
        assert_eq!(catchup_objective(&tt).as_deref(), Some("Press [ then 3 for Charms"));
        assert_eq!(catchup_objective(&tt[..2]).as_deref(), Some("Press [ then a class's number"));
    }

    /// rc160: hints name keys through bindings (rebinding reads true), and the welcome and casting hints say how to move
    /// and how to cast with no spell learned (a new character's 1-4 are empty).
    #[test]
    fn first_hints_say_how_to_move_and_cast() {
        use crate::bindings::Act;
        let default = |a: Act| a.default_key();
        let hint = |id: &str| fill_keys(HINTS.iter().find(|h| h.0 == id).unwrap().1, default);
        assert!(hint("welcome").contains("WASD to move"), "{}", hint("welcome"));
        // rc161: HL has no compass bar; the tracked objective is the one gold marker (`questhud::tracked_tint`).
        assert!(hint("welcome").ends_with("follow the gold marker."), "{}", hint("welcome"));
        assert!(HINTS.iter().all(|(_, t)| !t.contains("compass")), "no hint names a compass the screen does not have");
        assert!(hint("spells").starts_with("Left-click casts Basic Cast"), "{}", hint("spells"));
        assert!(hint("spells").contains("K") && hint("spells").contains("1-4"));
        for (id, t) in HINTS {
            assert!(t.split(". ").count() <= 2, "{id}: at most two short sentences");
        }
    }
}
