//! Bots (M3 "testing without a second person"): scripted `PlayerInput` for a
//! networked player, windowed or headless.
//!
//! `openhl play --world --connect 127.0.0.1:5000 --name Bot1 --bot random-walk --headless`
//! runs with no window and no GPU (MinimalPlugins + physics + movement + the
//! lightyear client + headless world collision around the bot, `shared::worldcol`),
//! so one PC can host the server, one windowed client and several bots. Headless
//! bots never take the gpu.lock (main.rs).
//!
//! Scripts (positions relative to where the server placed the bot):
//! - `random-walk`: jog/walk/sprint to random points within 8 m that are reachable in a
//!   straight line (sphere cast at hip height), pause, jump now and then;
//! - `square`: a 6 m square, one lap each at walk, jog, sprint, jumping at the corners;
//! - a file, one step per line: `goto <x> <z> [walk|jog|sprint]`, `run <gait> <yaw_deg> <secs>`,
//!   `idle <secs>`, `look <yaw_deg> <secs>` (camera, standing), `shot <name>` (windowed with
//!   `--screenshot`: `<stem>_<name>.png`), `jump`, `loop` (`#` comments); `openmap` / `floo
//!   <point name>` (docs/design/floo-map.md: no UI to click, so these drive the map screen /
//!   send the travel request directly; headless, `floo` sends the map screen's request through
//!   `bot_headless`, as do the shop, `use` and `say` steps); `tail <file>` runs the steps appended
//!   to a control file as they arrive.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{f32::consts::PI, time::Duration};

use anyhow::{Context, bail};
use avian3d::prelude::*;
use bevy::{
    app::{ScheduleRunnerPlugin, TerminalCtrlCHandlerPlugin},
    diagnostic::DiagnosticsPlugin,
    ecs::system::SystemParam,
    log::LogPlugin,
    prelude::*,
    state::app::StatesPlugin,
};
use shared::{
    Character, MovementPlugin, PlayerInput,
    combat::{CombatState, Delivery, PlayerId, Projectile, Spell},
    flight::{MountKind, MoveMode},
    net::NetLoco,
    worldcol::{CollisionSettings, CollisionStreamPlugin, WorldCollision, WorldIndex},
};

use super::{NetClientPlugin, NetStatus, RemoteView, RenderTick, combat::CastIntent};
use crate::camera::LocalPlayer;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Gait {
    Walk,
    Jog,
    Sprint,
}

impl Gait {
    fn parse(s: &str) -> Option<Gait> {
        match s {
            "walk" => Some(Gait::Walk),
            "jog" => Some(Gait::Jog),
            "sprint" => Some(Gait::Sprint),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
enum Step {
    /// `quality <tier>` (rc84 render): change the graphics tier mid-play, as the settings screen does.
    Quality(crate::render::Quality),
    /// `slot <spell>` (spell gameplay pass 2): put the spell in the active set's last slot (a test
    /// needs a spell the default loadout leaves out, e.g. an unlocked Unforgivable).
    Slot { spell: Spell },
    Goto { x: f32, z: f32, gait: Gait },
    /// `gotow <x> <z> [gait]`: walk to an absolute world point (Lumos: leading followers).
    GotoWorld { x: f32, z: f32, gait: Gait },
    Run { gait: Gait, yaw_deg: f32, secs: f32 },
    /// `runat <gait> <secs>`: run straight at the nearest remote body (player or creature),
    /// re-aimed every frame, into it if it doesn't move (gameplay v9: walking into an enemy).
    RunAt { gait: Gait, secs: f32 },
    Idle { secs: f32 },
    /// Stand still with the camera (windowed) at `yaw_deg`.
    Look { yaw_deg: f32, secs: f32 },
    /// `pan <still|walk|jog|sprint> <deg per s> <secs>` (polish camera-jitter pass): turn the camera
    /// at a constant rate (per frame, by the frame time), standing or moving forward along it
    /// (`OPENHL_CAM_FRAMELOG=1` measures how evenly the view turns).
    Pan { gait: Option<Gait>, rate_deg: f32, secs: f32 },
    /// Windowed with `--screenshot`: `<stem>_<name>.png`.
    Shot { name: String },
    Jump,
    Loop,
    /// M6: cast `spell` at the nearest other player (turning to face them first).
    Cast { spell: Spell },
    /// M6: turn to face the nearest other player for `secs`.
    Face { secs: f32 },
    /// M6: hold Protego for `secs` (non-blocking).
    Protego { secs: f32 },
    /// `duel on|off` (PvP consent, protocol 0032): open or close duelling.
    Duel(bool),
    /// M6: one dodge.
    Dodge,
    /// M3b: press the broom button (mount / dismount).
    Broom,
    /// M3b: press the mount button (summon + mount / dismount) for the given kind.
    Mount(MountKind),
    /// M3b: fly forward at `gait` along `yaw_deg`, nose `pitch_deg` up, for `secs`.
    Fly { gait: Gait, yaw_deg: f32, pitch_deg: f32, secs: f32, turbo: bool },
    /// M3b: hold up (jump) / down (descend) for `secs`.
    Up { secs: f32 },
    /// Camera yaw offset around the player (degrees; windowed).
    Orbit { deg: f32 },
    /// Screenshot framing: camera arm length (m) and pitch (deg) (`camarm 7 -15`).
    CamArm { dist: f32, pitch: f32 },
    /// Screenshot framing on a target (`crate::camframe`): `frame npc|enemy|obj <text> | at x y z | me`,
    /// then `[dist] [yaw°] [pitch°] [lift m]`; `frame off`. Windowed, camera only.
    Frame(Option<crate::camframe::ScriptFrame>),
    /// Plugin chat (`crate::hlui::chat`), windowed: `chatopen <text>` opens the input with that
    /// draft, `chatsend` sends it (Enter), `chattab` asks for completions (Tab), `say <text>`
    /// sends a line directly (a `/command` too). Same messages as typing; no OS input.
    Chat(crate::hlui::chat::BotChat),
    /// `uipress <button id>` / `uipress cell:<id>`: a click on the top plugin window
    /// (`crate::hlui::plugin`), windowed.
    UiPress(String),
    /// rc168-gather: `owlpost open|x|s`: the Owl Post page as its Field Guide button opens it, then what its X (the
    /// Exchange) and S (sell by owl) keys do (`crate::hlui::owlpost`), windowed. No OS input.
    OwlPost(String),
    /// RC50 gate (stream G): `bank open|dep <item> <qty>|wd <item> <qty>|depgold <n>|wdgold <n>` sends that
    /// `BankRequest` (what the vault screen's clicks / `G` / `H` send); `setlook wand <tip> <handle> <wood> <core>
    /// <length> <flex>` / `setlook hair <style>` edits the local look as the creator does (`send_appearance`
    /// sends it; the server's venue / ownership rules decide). Windowed and headless; no OS input.
    Wardrobe(Vec<String>),
    Down { secs: f32 },
    /// M4b: fight the nearest enemy (the `hunt` brain) for `secs`, screenshots in between.
    Hunt { secs: f32 },
    /// rc109 (test tooling, fight-rate measurement): `huntclear <max s>`: the hunt brain until no standing
    /// hostile has been within 45 m for [`HUNT_CLEAR_QUIET_S`] (or `max` s), then logs how it ended.
    HuntClear { max: f32 },
    /// rc109: `mark <text>`: logs `bot: mark <text>` (a driver script waits for it to sequence steps).
    Mark(String),
    /// rc110 (test tooling): `acoustics <r>`: logs the room acoustics around the bot's head
    /// (`sfx::acoustics::probe`: its HL room, points in view within `r` m the rooms silence, its
    /// room's portals and how open each is).
    Acoustics { r: f32 },
    /// M4b: wait (up to 90 s) until the player stands within `r` m of world (x, z): a
    /// server-side teleport has landed, so the steps after it run in step with the console.
    WaitNear { x: f32, z: f32, r: f32 },
    /// Waits for the next curtain lift (a transit reveal after this step began), then `secs` more,
    /// so no shot is taken through the loading curtain (at most 120 s).
    WaitReveal { secs: f32 },
    /// Floo fast travel verification (docs/design/floo-map.md): bots have no UI to click, so
    /// these push straight to `floo::PendingBotUi` (no OS input injection, same posture as
    /// `shot` -> `PendingShots`). `openmap` opens the map screen; `floo <name>` sends the
    /// request directly (`FastTravelLocations.Name`, e.g. `FT_HW_ClockTowerCourtyard`).
    /// `closemap` closes the map screen (as `M` / Esc would).
    /// `quit` ends the app the way closing the window does (test harnesses: the renderer shuts
    /// down in order instead of the process being killed mid-frame).
    Quit,
    OpenMap,
    CloseMap,
    Floo(String),
    /// Dungeon round-trip verification (docs/design/dungeons.md, backlog item 4): no UI to click
    /// either, and no intermediate map screen to go through (an entrance door's own `E` prompt
    /// *is* the whole interaction) — these push a [`crate::dungeons::markers::DungeonEnterInput`]
    /// directly, same posture as `floo`/`use`. `dungeon <name>` is a real
    /// `DungeonEntrances.DungeonName` (e.g. `Cav_Dungeon_03`); `dungeonexit` is the sentinel that
    /// means "take me out of wherever I currently am" (`shared`'s own `EXIT_TOKEN`, not a name).
    Dungeon(String),
    DungeonExit,
    /// World interactivity verification (docs/design/collectibles.md): E on the nearest
    /// interactable in reach (collectibles, chests, Merlin Trial pieces) — pushes to
    /// `collect::PendingUse`, the same no-OS-input posture as `floo::PendingBotUi`.
    Use,
    /// rc125: `talk`: E at the shop prompt (`hlui::vendor::PendingTalk`): opens the shop of the shopkeeper whose
    /// "Talk to ..." shows, or logs that none is in reach.
    Talk,
    /// `useid <object id>`: an `ObjectUseRequest` for that object (open-world dungeon chests).
    UseId(String),
    /// Utility spells (`crate::utility`): `lumos on|off`, `revelio`, `reparo <x> <y> <z>`.
    Utility { spell: shared::utility::UtilitySpell, on: bool, at: Vec3 },
    /// Cast `spell` at a fixed world point (relative to the bot's start, like `goto`) instead of
    /// the nearest player — for hitting a static world object (a brazier) rather than a duel
    /// opponent (`cast`, which needs one).
    CastAt { spell: Spell, x: f32, y: f32, z: f32 },
    /// UI-fix pass (RC59 gate: `castat` with world coordinates never hit a standing player, 0/28,
    /// because its point is relative to the bot's start): `castat <spell> player` casts free-aimed
    /// (no lock-on target) at the nearest player's chest, led by the wind-up and flight as the duel
    /// brain leads, so a gate can prove the crosshair lands on a body.
    CastAtPlayer { spell: Spell },
    /// `strafe <left|right> <secs> [gait]`: side-step while facing the nearest player (re-aimed every
    /// frame), the strafe-while-facing-target move a crosshair fix is checked with.
    Strafe { right: bool, secs: f32, gait: Gait },
    /// `castw <spell> <x> <y> <z>`: like `castat` but at an absolute world point (spell ↔ world
    /// interactions, docs/design/spell-world-interactions.md: barrels / webs by their exported
    /// position, wherever the bot started).
    CastWorld { spell: Spell, at: Vec3 },
    /// `castenemy <spell>`: cast at the nearest standing hostile creature's chest
    /// (`shared::enemy::aim_height`, the hunt brain's aim, no lead): close-up checks of a spell on
    /// one target (rc37fix: Levioso float / Accio pull; `castw` at fixed points missed the grunt).
    CastEnemy { spell: Spell },
    /// Gear/inventory/vendor verification (docs/design/gear-inventory.md, backlog item 8): the
    /// `I` screen is mouse-driven, so these push straight to `inventory::PendingInvBot` — the
    /// same network messages a real click sends, no OS input injection (`floo::PendingBotUi`'s
    /// posture). Vendor/item ids are real `VendorStocks.VendorID` / `GearID`/`ItemDefinition.Id`
    /// strings (e.g. `vendorlist`, `vendoropen AgnesCoffey`, `buy AgnesCoffey Back_002_Rare`).
    OpenInv,
    VendorList,
    VendorOpen(String),
    Buy { vendor: String, item: String },
    Sell(String),
    Equip(String),
    UnequipSlot(u8),
    UseItem(String),
    /// HL's real screens (`crate::hlui`, docs/design/hl-ui.md), same no-OS-input posture.
    HlUi(crate::inventory::InvBotCmd),
    /// Potions, gathering & beasts (docs/design/potions-gathering.md): `craft <verb> [args]`
    /// pushes to `gathering::PendingCraftBot` — the same requests `E` / the panel send
    /// (`harvest [item]`, `brew <potion>`, `collect`, `plant <seed>`, `harvestplant`,
    /// `capture [species]`, `byproducts`, `buy <vendor> <item>`, `drink <item>`, `status`).
    Craft(Vec<String>),
    /// School life (docs/design/progression.md §1A): `school <verb> [args]` pushes to
    /// `school::PendingSchoolBot` (`sync`, `auto on|off`, `sneak on|off`, `catchup <subject>`,
    /// `leave`, `answer <n>`, `brew <n>`, `detention`, `polish`, `spots`, `tome take|read`, `status`).
    School(Vec<String>),
    /// Quests (docs/design/rp-loop.md): `quest <verb> [args]` pushes to `quests::PendingQuestBot`
    /// (`status`, `journal`, `open [tab] [id]`, `close`, `track <id>`, `accept <id>`, `abandon <id>`).
    Quest(Vec<String>),
    /// `waitcurfew <stage>`: wait (up to 240 s) until the curfew status reaches `stage` (1 seen,
    /// 3 being caught) or a catch happened — screenshots of the catch land on the moment.
    WaitCurfew(u8),
    /// `waitcaught`: wait (up to 240 s) for the next catch.
    WaitCaught,
    /// `waithp <hp>`: until our health drops below `below` (or 90 s).
    WaitHp { below: f32 },
    /// `cine [file]`: start a dev cinematic camera path (`crate::cine`; windowed only), the file
    /// or `OPENHL_CINE`. Non-blocking.
    Cine(Option<String>),
    /// `waitwall <unix secs>`: wait until the wall clock reaches it (up to 10 min), so several
    /// clients on one PC start a scripted move together whichever loaded first.
    WaitWall(f64),
    /// Player social actions (`crate::social`): `emote <name>` (`wave`, `cheer`, ...), `sit`,
    /// `stand`: the same request the menu / `Z` sends (headless too).
    Social(shared::social::SocialRequest),
    /// `sit`: walk to the nearest seat place of HL's seated stations (the same `markers` the
    /// server's `stations.rs` hands out), stand still, then ask to sit; tries the next seat when the
    /// server refuses (an NPC holds it). With no seat within [`SEAT_SEARCH_M`] it just asks.
    SitSeat,
    /// rc81 `tail <file>`: run the steps appended to that file as they arrive (one bot process for a
    /// whole session, driven like the server console); waits for more at the end of the file.
    Tail(String),
    /// rc171-play `flykey [secs]`: what a player does for "Catch a Daedalian Key": run into the nearest waiting key
    /// (jumping when it hovers overhead), follow it to its cabinet (heading for the cabinet, as the tracker's marker
    /// does, when the way to the key is blocked), then slap it in on the prompt with a person's timing
    /// (`flykeys::BotHumanSlap`). Logs each stage's time; ends when caught or after `secs` (default 240).
    FlyKey { secs: f32 },
}

/// M3b `--bot flyer`: mount, climb, fly a lap through every gait, hover, land, repeat.
const FLYER: &str = "
broom
up 2.5
fly jog 0 0 4
fly jog 90 10 3
fly sprint 180 0 3
fly sprint 270 -5 2
fly turbo 0 0 2
idle 2
down 6
idle 2
jump
idle 2
loop
";

#[derive(Clone, Debug)]
enum Script {
    RandomWalk,
    Square,
    /// M6: random-walk + casting at the nearest player, Protego / dodge against incoming bolts.
    Duel,
    /// M4b: fight the nearest enemy (keeping ~12 m), casting with lead, Protego / dodge
    /// against its bolts and strikes; wander near the start while none is around.
    Hunt,
    Steps(Vec<Step>),
}

/// `cast`/`castat`'s spell token, matched against [`Spell::name`] ignoring case, spaces and
/// underscores (bot scripts are whitespace-split, so a 9-new-spells name like "Arresto Momentum"
/// or "Ancient Magic" can never be typed as one token otherwise — found live, backlog item 8:
/// every multi-word spell name was unreachable from a bot script before this). `basic` is kept
/// as an explicit alias for `Basic Cast`, as before.
fn find_spell(s: &str) -> Option<Spell> {
    let norm = |t: &str| t.chars().filter(|c| !c.is_whitespace() && *c != '_').collect::<String>().to_ascii_lowercase();
    let want = norm(s);
    Spell::ALL.into_iter().find(|sp| norm(sp.name()) == want || (s.eq_ignore_ascii_case("basic") && *sp == Spell::BasicCast))
}

/// The `frame` step's words (see [`Step::Frame`]); `None` = `frame off`.
pub(crate) fn parse_frame(w: &[&str]) -> anyhow::Result<Option<crate::camframe::ScriptFrame>> {
    use crate::camframe::{FrameTarget, ScriptFrame};
    let f = |i: usize| -> anyhow::Result<Option<f32>> { w.get(i).map(|s| s.parse::<f32>().map_err(|_| anyhow::anyhow!("not a number: {s}"))).transpose() };
    let (target, rest) = match w.get(1).copied() {
        Some("off") => return Ok(None),
        Some("npc") => (FrameTarget::Npc(w.get(2).context("frame npc: which?")?.to_string()), 3),
        // `frame enemy [text] [dist] [yaw] [pitch]`: the text may be left out (any hostile creature).
        Some("enemy") => match w.get(2) {
            Some(t) if t.parse::<f32>().is_err() => (FrameTarget::Enemy(t.to_string()), 3),
            _ => (FrameTarget::Enemy(String::new()), 2),
        },
        Some("obj") => (FrameTarget::Object(w.get(2).context("frame obj: which?")?.to_string()), 3),
        Some("at") => (FrameTarget::At(Vec3::new(f(2)?.context("x")?, f(3)?.context("y")?, f(4)?.context("z")?)), 5),
        Some("me") => (FrameTarget::Me, 2),
        Some("player") => (FrameTarget::Player(w.get(2).context("frame player: who?")?.to_string()), 3),
        _ => anyhow::bail!("frame: npc / enemy / obj / at / me / player / off"),
    };
    Ok(Some(ScriptFrame {
        target: Some(target),
        dist: f(rest)?.unwrap_or(0.0),
        yaw: f(rest + 1)?.unwrap_or(0.0).to_radians(),
        pitch: f(rest + 2)?.unwrap_or(0.0).to_radians(),
        lift: f(rest + 3)?.unwrap_or(0.0),
    }))
}

fn parse_script(arg: &str) -> anyhow::Result<Script> {
    match arg {
        "random-walk" | "random" => return Ok(Script::RandomWalk),
        "square" => return Ok(Script::Square),
        "duel" => return Ok(Script::Duel),
        "hunt" => return Ok(Script::Hunt),
        _ => {}
    }
    let text = if arg == "flyer" {
        FLYER.to_owned()
    } else {
        std::fs::read_to_string(arg).with_context(|| format!("--bot {arg}: not random-walk/square/duel/flyer and not a readable script file"))?
    };
    let steps = parse_steps(arg, &text)?;
    if steps.is_empty() {
        bail!("{arg}: empty script");
    }
    Ok(Script::Steps(steps))
}

/// One script's steps (`arg` names it in errors).
fn parse_steps(arg: &str, text: &str) -> anyhow::Result<Vec<Step>> {
    let mut steps = vec![];
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let w: Vec<&str> = line.split_whitespace().collect();
        let num = |i: usize| w.get(i).and_then(|s| s.parse::<f32>().ok()).with_context(|| format!("{arg}:{}: `{line}`", n + 1));
        let gait = |i: usize| w.get(i).map_or(Some(Gait::Jog), |s| Gait::parse(s)).with_context(|| format!("{arg}:{}: bad gait", n + 1));
        steps.push(match w[0] {
            "goto" => Step::Goto { x: num(1)?, z: num(2)?, gait: gait(3)? },
            "gotow" => Step::GotoWorld { x: num(1)?, z: num(2)?, gait: gait(3)? },
            "run" => Step::Run { gait: gait(1)?, yaw_deg: num(2)?, secs: num(3)? },
            "runat" => Step::RunAt { gait: gait(1)?, secs: num(2)? },
            "idle" => Step::Idle { secs: num(1)? },
            // A script otherwise starts over when it runs out (a duel would repeat its casts and
            // its shots would be overwritten): `end` stands still until the client exits.
            "end" => Step::Idle { secs: f32::INFINITY },
            "look" => Step::Look { yaw_deg: num(1)?, secs: num(2)? },
            "pan" => Step::Pan {
                gait: match w.get(1).copied() {
                    Some("still") => None,
                    _ => Some(gait(1)?),
                },
                rate_deg: num(2)?,
                secs: num(3)?,
            },
            "shot" => Step::Shot { name: w.get(1).unwrap_or(&"shot").to_string() },
            "jump" => Step::Jump,
            "loop" => Step::Loop,
            "cast" => {
                let s = w.get(1).copied().unwrap_or("basic");
                let spell = find_spell(s).with_context(|| format!("{arg}:{}: unknown spell `{s}`", n + 1))?;
                Step::Cast { spell }
            }
            "face" => Step::Face { secs: num(1)? },
            "protego" => Step::Protego { secs: num(1)? },
            // `duel` / `duel on|off`: PvP consent. RC60: any other `duel ...` (`duel <name> 3 20g`, `duel accept`,
            // `duel club`) is the social pass's formal-duel command below (this arm used to swallow them all).
            "duel" if matches!(w.get(1).copied(), None | Some("on" | "off")) => Step::Duel(!matches!(w.get(1).copied(), Some("off"))),
            "dodge" => Step::Dodge,
            "broom" => Step::Broom,
            "mount" => Step::Mount(match w.get(1).copied() {
                None | Some("hippogriff") => MountKind::Hippogriff,
                Some("graphorn") => MountKind::Graphorn,
                Some("thestral") => MountKind::Thestral,
                Some(k) => bail!("{arg}:{}: unknown mount kind `{k}` (hippogriff/graphorn/thestral)", n + 1),
            }),
            // fly <walk|jog|sprint|turbo> <yaw_deg> <pitch_deg> <secs>: jog = passive, sprint = boost.
            "fly" => {
                let turbo = w.get(1) == Some(&"turbo");
                let g = if turbo { Gait::Sprint } else { gait(1)? };
                Step::Fly { gait: g, yaw_deg: num(2)?, pitch_deg: num(3)?, secs: num(4)?, turbo }
            }
            "up" => Step::Up { secs: num(1)? },
            "orbit" => Step::Orbit { deg: num(1)? },
            "camarm" => Step::CamArm { dist: num(1)?, pitch: num(2)? },
            "frame" => Step::Frame(parse_frame(&w).with_context(|| format!("{arg}:{}: `{line}` (frame npc|enemy|obj|player <text> / at x y z / me, then [dist] [yaw] [pitch] [lift]; frame off)", n + 1))?),
            "chatopen" => Step::Chat(crate::hlui::chat::BotChat::Open(w[1..].join(" "))),
            "chatsend" => Step::Chat(crate::hlui::chat::BotChat::Send),
            "chattab" => Step::Chat(crate::hlui::chat::BotChat::Tab),
            "say" => Step::Chat(crate::hlui::chat::BotChat::Say(w[1..].join(" "))),
            "bank" | "setlook" | "trade" | "owl" | "ex" | "deliver" | "loom" | "mastery" | "project" | "group" | "mentor" | "duel" | "decor" | "roomvisit" => Step::Wardrobe(w.iter().map(|s| s.to_string()).collect()),
            "owlpost" => Step::OwlPost(w.get(1).copied().filter(|k| matches!(*k, "open" | "x" | "s")).with_context(|| format!("{arg}:{}: `owlpost open|x|s`", n + 1))?.to_string()),
            "uipress" => Step::UiPress(w.get(1).with_context(|| format!("{arg}:{}: `uipress <button id> | cell:<id>`", n + 1))?.to_string()),
            "down" => Step::Down { secs: num(1)? },
            "hunt" => Step::Hunt { secs: num(1)? },
            "huntclear" => Step::HuntClear { max: num(1)? },
            "mark" => Step::Mark(w[1..].join(" ")),
            "acoustics" => Step::Acoustics { r: w.get(1).and_then(|s| s.parse().ok()).unwrap_or(12.0) },
            "waitnear" => Step::WaitNear { x: num(1)?, z: num(2)?, r: num(3)? },
            "waitreveal" => Step::WaitReveal { secs: w.get(1).and_then(|s| s.parse().ok()).unwrap_or(3.0) },
            "openmap" => Step::OpenMap,
            "closemap" => Step::CloseMap,
            "floo" => Step::Floo(w.get(1).with_context(|| format!("{arg}:{}: `floo <point name>`", n + 1))?.to_string()),
            "dungeon" => Step::Dungeon(w.get(1).with_context(|| format!("{arg}:{}: `dungeon <DungeonEntrances name>`", n + 1))?.to_string()),
            "dungeonexit" => Step::DungeonExit,
            "quality" => {
                let q = w.get(1).copied().unwrap_or("");
                Step::Quality(crate::render::Quality::parse(q).with_context(|| format!("{arg}:{}: `quality <verylow|low|medium|high|ultra>`", n + 1))?)
            }
            "use" => Step::Use,
            "talk" => Step::Talk,
            "emote" => {
                let name = w.get(1).with_context(|| format!("{arg}:{}: `emote <name>`", n + 1))?;
                Step::Social(shared::social::SocialRequest::Emote(shared::social::emote_id(name).with_context(|| format!("{arg}:{}: unknown emote `{name}`", n + 1))?))
            }
            "sit" => Step::SitSeat,
            "stand" => Step::Social(shared::social::SocialRequest::Stand),
            "useid" => Step::UseId(w.get(1).with_context(|| format!("{arg}:{}: `useid <object id>`", n + 1))?.to_string()),
            "lumos" => Step::Utility { spell: shared::utility::UtilitySpell::Lumos, on: w.get(1).is_none_or(|s| *s != "off"), at: Vec3::ZERO },
            "revelio" => Step::Utility { spell: shared::utility::UtilitySpell::Revelio, on: true, at: Vec3::ZERO },
            "reparo" => Step::Utility { spell: shared::utility::UtilitySpell::Reparo, on: true, at: Vec3::new(num(1)?, num(2)?, num(3)?) },
            "castat" => {
                let s = w.get(1).copied().unwrap_or("basic");
                let spell = find_spell(s).with_context(|| format!("{arg}:{}: unknown spell `{s}`", n + 1))?;
                if w.get(2).is_some_and(|t| t.eq_ignore_ascii_case("player")) {
                    Step::CastAtPlayer { spell }
                } else {
                    Step::CastAt { spell, x: num(2)?, y: num(3)?, z: num(4)? }
                }
            }
            "strafe" => Step::Strafe {
                right: match w.get(1).copied() {
                    Some("right" | "r") => true,
                    Some("left" | "l") => false,
                    _ => bail!("{arg}:{}: `strafe <left|right> <secs> [gait]`", n + 1),
                },
                secs: num(2)?,
                gait: gait(3)?,
            },
            "castw" => {
                let s = w.get(1).copied().unwrap_or("basic");
                let spell = find_spell(s).with_context(|| format!("{arg}:{}: unknown spell `{s}`", n + 1))?;
                Step::CastWorld { spell, at: Vec3::new(num(2)?, num(3)?, num(4)?) }
            }
            "slot" => {
                let s = w.get(1).copied().unwrap_or("basic");
                let spell = find_spell(s).with_context(|| format!("{arg}:{}: unknown spell `{s}`", n + 1))?;
                Step::Slot { spell }
            }
            "castenemy" => {
                let s = w.get(1).copied().unwrap_or("basic");
                let spell = find_spell(s).with_context(|| format!("{arg}:{}: unknown spell `{s}`", n + 1))?;
                Step::CastEnemy { spell }
            }
            "openinv" => Step::OpenInv,
            "vendorlist" => Step::VendorList,
            "vendoropen" => Step::VendorOpen(w.get(1).with_context(|| format!("{arg}:{}: `vendoropen <vendor id>`", n + 1))?.to_string()),
            "buy" => Step::Buy {
                vendor: w.get(1).with_context(|| format!("{arg}:{}: `buy <vendor id> <item id>`", n + 1))?.to_string(),
                item: w.get(2).with_context(|| format!("{arg}:{}: `buy <vendor id> <item id>`", n + 1))?.to_string(),
            },
            "sell" => Step::Sell(w.get(1).with_context(|| format!("{arg}:{}: `sell <item id>`", n + 1))?.to_string()),
            "equip" => Step::Equip(w.get(1).with_context(|| format!("{arg}:{}: `equip <item id>`", n + 1))?.to_string()),
            "unequip" => Step::UnequipSlot(w.get(1).and_then(|s| s.parse().ok()).with_context(|| format!("{arg}:{}: `unequip <slot 0-5>`", n + 1))?),
            "useitem" => Step::UseItem(w.get(1).with_context(|| format!("{arg}:{}: `useitem <item id>`", n + 1))?.to_string()),
            // HL's real screens (docs/design/hl-ui.md): `vendorui <vendor id> [sell]`, `vendorsel <item id>`, `invui`, `closeui`.
            "vendorui" => Step::HlUi(crate::inventory::InvBotCmd::HlVendor(
                w.get(1).with_context(|| format!("{arg}:{}: `vendorui <vendor id> [sell]`", n + 1))?.to_string(),
                w.get(2) == Some(&"sell"),
            )),
            "vendorsel" => Step::HlUi(crate::inventory::InvBotCmd::HlSelect(w.get(1).with_context(|| format!("{arg}:{}: `vendorsel <item id>`", n + 1))?.to_string())),
            // rc167: `invui gear <slot 0-5> [item id]`: the gear screen on one slot, that piece's tooltip.
            "invui" => Step::HlUi(match w.get(1) {
                Some(&"items") => crate::inventory::InvBotCmd::HlItems(w.get(2).map(|s| s.to_string())),
                Some(&"gear") => crate::inventory::InvBotCmd::HlGear(w.get(2).and_then(|s| s.parse().ok()).unwrap_or(0), w.get(3).map(|s| s.to_string())),
                _ => crate::inventory::InvBotCmd::HlInventory,
            }),
            "closeui" => Step::HlUi(crate::inventory::InvBotCmd::HlClose),
            "craft" => Step::Craft(w[1..].iter().map(|s| s.to_string()).collect()),
            "school" => Step::School(w[1..].iter().map(|s| s.to_string()).collect()),
            "quest" => Step::Quest(w[1..].iter().map(|s| s.to_string()).collect()),
            "waitcurfew" => Step::WaitCurfew(w.get(1).and_then(|s| s.parse().ok()).unwrap_or(1)),
            "waitcaught" => Step::WaitCaught,
            // waithp <hp>: wait (up to 90 s) until our health is below <hp>: a duel script times
            // itself from the other player's first hit instead of its own teleport (whose reveal
            // lands seconds later on a windowed client than on a headless one).
            "waithp" => Step::WaitHp { below: num(1)? },
            "cine" => Step::Cine(w.get(1).map(|s| s.to_string())),
            "waitwall" => Step::WaitWall(w.get(1).and_then(|s| s.parse::<f64>().ok()).with_context(|| format!("{arg}:{}: `waitwall <unix seconds>`", n + 1))?),
            "quit" => Step::Quit,
            "tail" => Step::Tail(w.get(1).with_context(|| format!("{arg}:{}: `tail <control file>`", n + 1))?.to_string()),
            "flykey" => Step::FlyKey { secs: w.get(1).and_then(|s| s.parse().ok()).unwrap_or(240.0) },
            other => bail!("{arg}:{}: unknown step `{other}`", n + 1),
        });
    }
    Ok(steps)
}

/// Scripted input for the local player.
#[derive(Resource)]
pub struct Bot {
    script: Script,
    rng: u64,
    anchor: Option<Vec3>,
    yaw: f32,
    step: usize,
    step_start: f32,
    /// Current movement target (world xz) and gait.
    target: Option<(Vec2, Gait)>,
    target_since: f32,
    idle_until: f32,
    jump_until: f32,
    lap: u32,
    /// Duel: next cast time, Protego / dodge hold ends, bolts already reacted to.
    next_cast: f32,
    protego_until: f32,
    /// `waitreveal`: the reveal count when the step began, and when the next reveal was seen.
    reveal_mark: Option<(u32, Option<f32>)>,
    dodge_until: f32,
    seen_bolts: std::collections::HashSet<(u64, u32)>,
    /// M3b: broom / mount presses so far (`PlayerInput::broom_presses`), and the server-confirmed
    /// mode a `broom` / `mount` step started from (the step waits for it to change).
    broom_presses: u8,
    mount_presses: u8,
    press_from: Option<MoveMode>,
    /// M3b: which mount the current/last `mount` press asked for.
    mount_kind: MountKind,
    /// M3b: descend held until.
    descend_until: f32,
    /// M6 duel: face this yaw (a target / an incoming bolt) until `aim_until`.
    aim_yaw: f32,
    aim_until: f32,
    /// Combat feel (duel): queued follow-ups (time, spell, at the current target): Basic Cast
    /// chains to the finisher, a Control spell's combo follow-up, the Protego counter.
    followups: Vec<(f32, Spell)>,
    duel_target: Option<u64>,
    next_set_switch: f32,
    /// The running `sit` step.
    seat: Option<SeatPlan>,
    /// PvP consent: when the duel bot last asked to open duelling.
    duel_asked: f32,
    /// Where the body was last frame (a jump of more than [`REANCHOR_JUMP_M`] is a teleport).
    last_pos: Option<Vec3>,
    /// The running `shot` step has queued its name.
    shot_sent: bool,
    /// `tail`: bytes of the control file already read.
    tail_read: u64,
    /// rc82 hunt brain (`OPENHL_BOT_HUNT_PLAYER`): Basic Casts in the current chain, when Levioso /
    /// Stupefy are ready again, and when the next Wiggenweld may be drunk.
    chain: u8,
    levioso_ready: f32,
    stupefy_ready: f32,
    potion_ready: f32,
    /// rc109 (test tooling): `OPENHL_BOT_HUNT_SPELLS` (comma list, priority order): spells the player-paced
    /// hunt brain opens a chain with when ready (after Levioso / Stupefy), and when each is ready again.
    hunt_extra: Vec<(Spell, f32)>,
    /// rc109: `OPENHL_BOT_HUNT_BUFFS` (comma list of item ids, e.g. `Maxima,Edurus,AMFillPotion`): potions the
    /// hunt brain drinks on their cooldown while a hostile is within 45 m: (item, cooldown, next ready).
    hunt_buffs: Vec<(String, f32, f32)>,
    /// rc109 `huntclear`: since when no standing hostile has been within 45 m.
    clear_since: Option<f32>,
    /// rc109 (`OPENHL_BOT_HUNT_TELEGRAPH`): wind-ups already seen (creature id, action seq) and the
    /// reactions due: (when, dodge (red) or Protego, where the attacker stood).
    seen_windups: std::collections::HashSet<(u64, u8)>,
    reactions: Vec<(f32, bool, Vec3)>,
    /// rc171-play: the running `flykey` step.
    fk: Option<FkRun>,
}

/// rc171-play: one `flykey` step's progress (for its log lines).
#[derive(Clone, Debug, Default)]
struct FkRun {
    since: f32,
    /// The key last seen claimed by us, and its phase.
    cabinet: String,
    phase: Option<shared::flykeys::KeyPhase>,
    claimed_at: f32,
    cabinet_at: f32,
    /// The idle key we head for (logged once per key).
    heading: String,
    /// Following: the closest we got to the key, when, and until when we head for the cabinet instead.
    best: f32,
    best_at: f32,
    detour_until: f32,
    escapes: u32,
    /// Where the key flew since the claim (a player follows its flight, stairs and turns included), oldest first,
    /// and since when the bot has been making for the first.
    trail: Vec<Vec3>,
    crumb_since: f32,
    /// At the cabinet: the nearest we got to the keyhole, when, and whether we said we cannot reach it.
    reach_best: f32,
    reach_at: f32,
    stuck_said: bool,
    /// Screenshots due (time, name): a moment after the claim, the slap prompt and the catch.
    shots: Vec<(f32, String)>,
    shot_n: u32,
}

/// rc171-play: the `flykey` step for one frame: (done, where to run, jump).
fn fly_key<'a>(b: &mut Bot, now: f32, el: f32, secs: f32, body: Vec3, mine: Option<u64>, keys: impl Iterator<Item = &'a shared::flykeys::FlyingKey>, shots: &mut Vec<String>) -> (bool, Option<(Vec2, Gait)>, bool) {
    use shared::flykeys::{self as fk, KeyPhase};
    let keys: Vec<&shared::flykeys::FlyingKey> = keys.collect();
    let run = b.fk.get_or_insert_with(|| FkRun { since: now, ..default() });
    run.shots.retain(|(at, name)| {
        if now >= *at {
            shots.push(name.clone());
        }
        now < *at
    });
    let flat = |p: Vec3| Vec2::new(p.x, p.z);
    let here = flat(body);
    // An open cabinet counts only for the key this step was chasing (a cabinet caught earlier stays open a minute).
    let chasing = |k: &&&shared::flykeys::FlyingKey| k.cabinet == run.cabinet && matches!(run.phase, Some(KeyPhase::Fleeing | KeyPhase::Slap));
    let ours = mine.and_then(|m| keys.iter().find(|k| k.claimer == m && (matches!(k.phase, KeyPhase::Fleeing | KeyPhase::Slap) || k.phase == KeyPhase::Open && chasing(k))));
    let t = now - run.since;
    match ours {
        Some(k) if k.phase == KeyPhase::Open => {
            info!(
                "bot: flykey: CAUGHT {} after {t:.1} s (claimed at {:.1} s, at the cabinet at {:.1} s, slapping {:.1} s, {} got away)",
                k.cabinet,
                run.claimed_at,
                run.cabinet_at,
                t - run.cabinet_at,
                run.escapes
            );
            shots.push(format!("fk{}_caught", run.shot_n));
            b.fk = None;
            (true, None, false)
        }
        Some(k) => {
            if run.cabinet != k.cabinet || run.phase.is_none_or(|p| !matches!(p, KeyPhase::Fleeing | KeyPhase::Slap)) {
                run.cabinet = k.cabinet.clone();
                run.claimed_at = t;
                run.best = f32::INFINITY;
                run.best_at = now;
                run.trail.clear();
                run.crumb_since = now;
                run.shot_n += 1;
                run.shots.push((now + 1.0, format!("fk{}_claim", run.shot_n)));
                info!("bot: flykey: claimed {} at {t:.1} s; following it to its cabinet at ({:.1}, {:.1}, {:.1})", k.cabinet, k.anchor.x, k.anchor.y, k.anchor.z);
            }
            if k.phase == KeyPhase::Slap && run.phase != Some(KeyPhase::Slap) {
                run.cabinet_at = t;
                info!("bot: flykey: at the cabinet at {t:.1} s ({:.1} m from the keyhole); slapping on the prompt", body.distance(k.anchor));
                run.reach_best = f32::INFINITY;
                run.reach_at = now;
                run.stuck_said = false;
                run.shots.push((now + 2.5, format!("fk{}_slap", run.shot_n)));
            }
            if k.phase == KeyPhase::Fleeing && run.trail.last().is_none_or(|p| p.distance(k.pos) > 1.5) {
                run.trail.push(k.pos);
            }
            // The key's flight, crumb by crumb (reached within 1.5 m across; one we can't reach in 4 s is skipped).
            while let Some(c) = run.trail.first().copied() {
                if flat(c).distance(here) < 1.5 || now - run.crumb_since > 4.0 {
                    run.trail.remove(0);
                    run.crumb_since = now;
                } else {
                    break;
                }
            }
            if k.phase == KeyPhase::Slap {
                let d = body.distance(k.anchor);
                if d < run.reach_best - 0.3 {
                    run.reach_best = d;
                    run.reach_at = now;
                }
                if d > 3.5 && now - run.reach_at > 5.0 && run.trail.is_empty() && !run.stuck_said {
                    run.stuck_said = true;
                    info!("bot: flykey: cannot reach the keyhole at ({:.1}, {:.1}, {:.1}) ({d:.1} m away)", k.anchor.x, k.anchor.y, k.anchor.z);
                }
            }
            run.phase = Some(k.phase);
            let to = if let Some(c) = run.trail.first() {
                Some(flat(*c))
            } else if k.phase == KeyPhase::Slap {
                (flat(k.anchor).distance(here) > 1.5).then(|| flat(k.anchor))
            } else {
                // Follow the key; when it stops getting nearer (a wall, a railing, a floor between), make for the cabinet a while.
                let d = flat(k.pos).distance(here);
                if d < run.best - 0.5 {
                    run.best = d;
                    run.best_at = now;
                }
                if now - run.best_at > 4.0 && d > 6.0 && now >= run.detour_until {
                    run.detour_until = now + 5.0;
                    run.best = f32::INFINITY;
                    run.best_at = now + 5.0;
                    info!("bot: flykey: no nearer the key ({d:.1} m) for 4 s: heading for the cabinet");
                }
                Some(if now < run.detour_until { flat(k.anchor) } else { flat(k.pos) })
            };
            if el > secs {
                info!("bot: flykey: gave up after {t:.1} s while {:?} ({} got away)", k.phase, run.escapes);
                b.fk = None;
                return (true, None, false);
            }
            (false, to.map(|p| (p, Gait::Sprint)), false)
        }
        None => {
            if matches!(run.phase, Some(KeyPhase::Fleeing | KeyPhase::Slap)) {
                run.escapes += 1;
                info!("bot: flykey: {} got away at {t:.1} s (was {:?})", run.cabinet, run.phase);
            }
            run.phase = None;
            let idle = keys.iter().filter(|k| k.phase == KeyPhase::Idle).min_by(|a, b| a.pos.distance(body).total_cmp(&b.pos.distance(body)));
            if el > secs {
                info!("bot: flykey: gave up after {t:.1} s ({} got away)", run.escapes);
                b.fk = None;
                return (true, None, false);
            }
            let Some(k) = idle else { return (false, None, false) };
            if run.heading != k.cabinet {
                run.heading = k.cabinet.clone();
                info!("bot: flykey: heading for the key of {} at ({:.1}, {:.1}, {:.1}), {:.1} m (body y {:.1})", k.cabinet, k.pos.x, k.pos.y, k.pos.z, k.pos.distance(body), body.y);
            }
            let close = flat(k.pos).distance(here) < fk::CLAIM_RADIUS_M;
            // A player jumps for a key hovering overhead.
            let jump = close && k.pos.y - body.y > fk::CLAIM_HALF_HEIGHT_M * 0.5;
            (false, (!close || flat(k.pos).distance(here) > 0.4).then(|| (flat(k.pos), Gait::Sprint)), jump)
        }
    }
}

/// rc109 (test tooling, fight-rate measurement): `OPENHL_BOT_HUNT_TELEGRAPH=<0..1>`: the hunt brain reads HL's
/// attack telegraph (`CreatureState::windup_cs` / `CS_UNBLOCKABLE`) of a creature within 7 m and, with this
/// chance per wind-up, dodges a red attack or raises Protego against a blockable one at its hit time, as a
/// player watching the indicator would. Unset: no reaction (the brain as before).
fn hunt_telegraph() -> Option<f32> {
    static V: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_BOT_HUNT_TELEGRAPH").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| *v > 0.0).map(|v| v.min(1.0)))
}

/// rc109 (test tooling, fight-rate measurement): `OPENHL_BOT_HUNT_LOS=1`: the hunt brain picks only creatures
/// in line of sight (a ray against the world colliders), as a player does; unset: the nearest, walls or not.
fn hunt_los() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_BOT_HUNT_LOS").is_ok_and(|v| v.trim() == "1"))
}

/// rc109 `huntclear`: the quiet (no standing hostile within 45 m) that ends the step.
const HUNT_CLEAR_QUIET_S: f32 = 4.0;

/// rc109 (test tooling): `OPENHL_BOT_HUNT_SPELLS`, parsed (unknown names are skipped with a warning).
fn hunt_extra_spells() -> Vec<(Spell, f32)> {
    let Ok(v) = std::env::var("OPENHL_BOT_HUNT_SPELLS") else { return vec![] };
    v.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| {
            let sp = find_spell(s);
            if sp.is_none() {
                warn!("bot: OPENHL_BOT_HUNT_SPELLS: unknown spell {s}");
            }
            sp.map(|sp| (sp, 0.0))
        })
        .collect()
}

/// rc109 (test tooling): `OPENHL_BOT_HUNT_BUFFS`, parsed with each potion's own cooldown.
fn hunt_buff_items() -> Vec<(String, f32, f32)> {
    let Ok(v) = std::env::var("OPENHL_BOT_HUNT_BUFFS") else { return vec![] };
    v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(|s| (s.to_owned(), shared::inventory::consumable(s).map_or(30.0, |c| c.cooldown), 0.0)).collect()
}

/// A frame-to-frame move this long is a teleport (`/tp`, a dungeon send, a respawn): the wander
/// scripts (`random`, `duel`, `hunt`) take the new spot as their anchor (`OPENHL_BOT_PVP_BRAIN`).
/// The RC57 duel bots kept the clock-tower spawn as their anchor after `/tp` and `/dungeon send`,
/// so in Castle_Dungeon_1 they walked into walls toward a point 90 m away and duelled round
/// corners (818 casts, 1 hit).
const REANCHOR_JUMP_M: f32 = 10.0;

/// How far (horizontal m) the `sit` step looks for a seat.
const SEAT_SEARCH_M: f32 = 30.0;
/// Seats the `sit` step tries before giving up.
const SEAT_TRIES: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq)]
enum SeatPhase {
    Walk,
    Settle,
    Wait,
}

#[derive(Clone, Debug)]
struct SeatPlan {
    /// Points to stand on in front of each candidate seat, nearest first.
    stands: Vec<Vec2>,
    idx: usize,
    phase: SeatPhase,
    since: f32,
}

/// Stand points in front of the seated-task station places near `feet` (nearest first, one per
/// station), from the loaded tiers' `markers` (`crate::objects`). Mirrors the server's
/// `stations::read_markers` + `slot_pose`.
fn seat_stands<'a>(markers: impl Iterator<Item = &'a serde_json::Value>, feet: Vec3) -> Vec<(f32, Vec2)> {
    use serde_json::Value;
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<(f32, Vec2)> = vec![];
    {
        for m in markers {
            if m.get("kind").and_then(Value::as_str).unwrap_or("station") != "station" {
                continue;
            }
            let Some(class) = m.get("class").and_then(Value::as_str) else { continue };
            if !shared::ambient::NpcTask::from_station_class(class).seated() {
                continue;
            }
            let Some(t) = m.get("t").and_then(Value::as_array) else { continue };
            let f = |i: usize| t.get(i).and_then(Value::as_f64).map(|x| x as f32);
            let (Some(x), Some(y), Some(z), Some(qx), Some(qy), Some(qz), Some(qw)) = (f(0), f(1), f(2), f(3), f(4), f(5), f(6)) else { continue };
            let pos = Vec3::new(x, y, z);
            if (pos.y - feet.y).abs() > shared::social::SIT_REACH_DY || pos.with_y(0.0).distance(feet.with_y(0.0)) > SEAT_SEARCH_M {
                continue;
            }
            if !seen.insert(m.get("id").and_then(Value::as_str).unwrap_or_default().to_owned()) {
                continue;
            }
            let q = Quat::from_xyzw(qx, qy, qz, qw).normalize();
            let fwd = (q * Vec3::X).with_y(0.0).normalize_or(Vec3::NEG_Z);
            let right = Vec3::Y.cross(fwd).normalize_or(Vec3::X);
            let slots = m.get("slots").and_then(Value::as_u64).unwrap_or(1).clamp(1, 8) as u32;
            let best = (0..slots)
                .map(|s| {
                    let place = pos + right * ((s as f32 - (slots as f32 - 1.0) * 0.5) * 0.6) + fwd * 0.55;
                    (place.with_y(0.0).distance(feet.with_y(0.0)), Vec2::new(place.x, place.z))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0));
            out.extend(best);
        }
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

impl Bot {
    fn rand(&mut self) -> f32 {
        // xorshift64*
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        (self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1u64 << 24) as f32
    }
}

pub struct BotPlugin {
    script: Script,
    seed: u64,
}

impl BotPlugin {
    pub fn new(script: &str, name: &str) -> anyhow::Result<Self> {
        let seed = name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3)) | 1;
        Ok(Self { script: parse_script(script)?, seed })
    }
}

impl Plugin for BotPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(Bot {
            script: self.script.clone(),
            rng: self.seed,
            anchor: None,
            yaw: 0.0,
            step: 0,
            step_start: 0.0,
            target: None,
            target_since: 0.0,
            idle_until: 0.0,
            jump_until: 0.0,
            lap: 0,
            next_cast: 0.0,
            protego_until: 0.0,
            reveal_mark: None,
            dodge_until: 0.0,
            seen_bolts: Default::default(),
            broom_presses: 0,
            mount_presses: 0,
            press_from: None,
            mount_kind: MountKind::default(),
            descend_until: 0.0,
            aim_yaw: 0.0,
            aim_until: 0.0,
            followups: vec![],
            duel_target: None,
            next_set_switch: 20.0,
            seat: None,
            duel_asked: f32::NEG_INFINITY,
            last_pos: None,
            shot_sent: false,
            tail_read: 0,
            chain: 0,
            levioso_ready: 0.0,
            stupefy_ready: 0.0,
            potion_ready: 0.0,
            hunt_extra: hunt_extra_spells(),
            hunt_buffs: hunt_buff_items(),
            clear_since: None,
            seen_windups: Default::default(),
            reactions: vec![],
            fk: None,
        })
        .init_resource::<PendingShots>()
        .init_resource::<PendingBotWardrobe>()
        .add_systems(Update, bot_wardrobe)
        .init_resource::<crate::camera::ScriptCamOffset>()
        .init_resource::<crate::camera::ScriptCamArm>()
        // A windowed bot starts its script when the loading screen lifts, as a player would.
        .add_systems(PreUpdate, drive_bot.run_if(crate::camera::Playable::now))
        .add_systems(Update, trace_body.run_if(|| bot_trace_s() > 0.0));
    }
}

/// `OPENHL_BOT_TRACE_S=<s>` (rc92 stairs, test only): every that many seconds the bot logs its
/// predicted feet, vertical speed and grounding next to the server's grounding for the same
/// body (`NetLoco`) and the flying-stair proxies live in its prediction.
fn bot_trace_s() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_BOT_TRACE_S").ok().and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite() && *v > 0.0).unwrap_or(0.0))
}

fn trace_body(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    me: Query<(&Position, &shared::Locomotion, Option<&NetLoco>), (With<LocalPlayer>, With<Character>)>,
    stairs: Option<Res<shared::stairs::StairColliders>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + bot_trace_s();
    let Ok((p, l, n)) = me.single() else { return };
    let feet = p.0 - Vec3::Y * shared::movement::FLOAT_HEIGHT;
    info!(
        "bot trace: t={now:.2} feet=({:.2}, {:.2}, {:.2}) vy={:+.2} grounded={} server_grounded={} stairs_live={}",
        feet.x,
        feet.y,
        feet.z,
        l.vertical_speed,
        l.grounded as u8,
        n.map_or(-1, |n| n.grounded as i8),
        stairs.map_or(0, |s| s.live_count())
    );
}

/// Screenshot names requested by `shot` steps (play.rs takes them when windowed).
#[derive(Resource, Default)]
pub struct PendingShots {
    pub names: Vec<String>,
    /// RC61 follow-ups: shots taken by play.rs and not yet saved. A `shot` step holds the script
    /// until they are, so the next step (a UI command, a move) can't land in the captured frame
    /// (RC61's "Smuggler buy grid" shot showed the Sell tab the next step opened).
    pub in_flight: usize,
    /// Something takes the shots (play.rs, windowed); without it a `shot` step never waits.
    pub taken: bool,
}

/// `OPENHL_BOT_SHOT_WAIT=0`: a `shot` step moves on at once (RC61).
fn shot_wait() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_BOT_SHOT_WAIT").is_ok_and(|v| v.trim() == "0"))
}

#[cfg(test)]
mod shot_wait_tests {
    use super::*;

    /// RC61 follow-ups: a `shot` step holds the script until its capture is saved (or 5 s), so the
    /// next step can't land in the captured frame; nothing to wait for headless or with the escape.
    #[test]
    fn shot_step_waits_for_its_capture() {
        let mut s = PendingShots { names: vec!["vendor_screen".into()], in_flight: 0, taken: true };
        assert!(!shot_done(&s, 0.0, true), "queued, not taken yet");
        s.names.clear();
        s.in_flight = 1;
        assert!(!shot_done(&s, 0.1, true), "taken, not saved yet");
        assert!(shot_done(&s, SHOT_WAIT_MAX_S, true), "gives up at the cap");
        s.in_flight = 0;
        assert!(shot_done(&s, 0.2, true), "saved");
        let headless = PendingShots { names: vec!["x".into()], in_flight: 0, taken: false };
        assert!(shot_done(&headless, 0.0, true), "nobody takes shots: no wait");
        assert!(shot_done(&PendingShots { names: vec!["x".into()], in_flight: 1, taken: true }, 0.0, false), "OPENHL_BOT_SHOT_WAIT=0");
    }
}

/// A `shot` step waits at most this long for its capture.
const SHOT_WAIT_MAX_S: f32 = 5.0;

/// Is a `shot` step (its name already queued) done? `el` = seconds since the step began.
fn shot_done(shots: &PendingShots, el: f32, wait: bool) -> bool {
    !wait || !shots.taken || (shots.names.is_empty() && shots.in_flight == 0) || el >= SHOT_WAIT_MAX_S
}

/// RC50 gate: queued `bank` / `setlook` steps.
#[derive(Resource, Default)]
pub struct PendingBotWardrobe(pub Vec<Vec<String>>);

/// Sends the queued `bank` requests and applies `setlook` edits to the local look.
fn bot_wardrobe(
    mut commands: Commands,
    mut q: ResMut<PendingBotWardrobe>,
    look: Option<ResMut<crate::appearance::LocalAppearance>>,
    me: Query<&shared::appearance::Appearance, With<LocalPlayer>>,
    mut bank: Query<&mut lightyear::prelude::MessageSender<shared::bank::BankRequest>, With<super::NetClient>>,
) {
    if q.0.is_empty() {
        return;
    }
    let mut look = look;
    // A bot joined by `--name` without a saved character has no local look yet: start from the
    // server's (as the creator does from the character it opens), so `send_appearance` sends the edit.
    let mut adopted = None;
    if look.is_none() && q.0.iter().any(|w| w[0] == "setlook") {
        adopted = me.iter().next().cloned();
    }
    for w in std::mem::take(&mut q.0) {
        let n = |i: usize| w.get(i).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        let s = |i: usize| w.get(i).cloned().unwrap_or_default();
        use shared::bank::BankRequest as B;
        let req = match (w[0].as_str(), w.get(1).map(String::as_str)) {
            ("bank", Some("open")) => Some(B::Open),
            ("bank", Some("dep")) => Some(B::Deposit { item: s(2), qty: n(3).max(1) }),
            ("bank", Some("wd")) => Some(B::Withdraw { item: s(2), qty: n(3).max(1) }),
            ("bank", Some("depgold")) => Some(B::DepositGold(n(2))),
            ("bank", Some("wdgold")) => Some(B::WithdrawGold(n(2))),
            ("setlook", Some(field)) => {
                match look.as_deref_mut().map(|l| &mut l.0).or(adopted.as_mut()) {
                    Some(l) => {
                        let b = |i: usize| n(i).min(255) as u8;
                        match field {
                            "wand" => {
                                let wl = &mut l.wand;
                                (wl.tip, wl.handle, wl.wood, wl.core, wl.length, wl.flex) = (b(2), b(3), b(4), b(5), b(6), b(7));
                            }
                            "hair" => l.hair_style = b(2),
                            _ => warn!("bot: setlook {field}: unknown field"),
                        }
                        info!("bot: setlook {:?} -> wand {:?} hair {}", &w[1..], l.wand, l.hair_style);
                    }
                    None => warn!("bot: setlook: no local look"),
                }
                None
            }
            // Economy Stage D: `trade ...` / `owl ...` are the chat commands (`shared::trade::parse_command`).
            ("trade" | "owl", _) => {
                if !crate::hlui::trade::command(&format!("/{}", w.join(" "))) {
                    warn!("bot: {w:?}: not a trade / owl command");
                }
                None
            }
            // Economy Stage E: `ex ...` / `deliver ...` are the chat commands (`shared::exchange::parse_command`).
            ("ex" | "deliver", _) => {
                if !crate::hlui::exchange::command(&format!("/{}", w.join(" "))) {
                    warn!("bot: {w:?}: not an Exchange / delivery command");
                }
                None
            }
            // Economy Stage F: `loom ...` / `mastery ...` (`/craft ...`; the `craft` step is gathering's) / `project ...`
            // are the chat commands (`shared::crafts::parse_command`).
            ("loom" | "mastery" | "project", _) => {
                let line = if w[0] == "mastery" { format!("/craft {}", w[1..].join(" ")) } else { format!("/{}", w.join(" ")) };
                if !crate::hlui::loom::command(&line) {
                    warn!("bot: {w:?}: not a Loom / craft / project command");
                }
                None
            }
            // Social pass: `group ...`, `mentor ...`, `duel ...` are the chat commands (`shared::groups::parse_command`).
            ("group" | "mentor" | "duel", _) => {
                if !crate::hlui::groups::command(&format!("/{}", w.join(" "))) {
                    warn!("bot: {w:?}: not a group / mentor / duel command");
                }
                None
            }
            // ror-decor pass: `decor ...` is `/decor ...`; `roomvisit <visit|home|invite|uninvite|guests> ...` is
            // `/room ...` (the `room` step is the plot's / Vivarium's).
            ("decor" | "roomvisit", _) => {
                let line = if w[0] == "roomvisit" { format!("/room {}", w[1..].join(" ")) } else { format!("/{}", w.join(" ")) };
                if !crate::ror::command(&line) {
                    warn!("bot: {w:?}: not a decor / Room visit command");
                }
                None
            }
            _ => {
                warn!("bot: {w:?}: unknown wardrobe step");
                None
            }
        };
        if let Some(r) = req {
            match bank.single_mut() {
                Ok(mut tx) => {
                    info!("bot: bank request {r:?}");
                    tx.send::<shared::net::ReliableChannel>(r);
                }
                Err(_) => warn!("bot: bank request {r:?}: not connected"),
            }
        }
    }
    if let Some(a) = adopted {
        commands.insert_resource(crate::appearance::LocalAppearance(a));
    }
}

/// Bundles the two no-OS-input UI bridges (`None` for headless bots, no window/UI plugins) into
/// one system param — `drive_bot` is already at bevy's per-system param limit.
#[derive(SystemParam)]
struct BotUiBridge<'w, 's> {
    floo: Option<ResMut<'w, crate::floo::PendingBotUi>>,
    collect: Option<ResMut<'w, crate::collect::PendingUse>>,
    talk: Option<ResMut<'w, crate::hlui::vendor::PendingTalk>>,
    inv: Option<ResMut<'w, crate::inventory::PendingInvBot>>,
    /// Dungeon round-trip verification (`Step::Dungeon`/`Step::DungeonExit`): unlike
    /// `floo`/`collect`/`inv`, there is no separate "pending" queue resource to push to — a
    /// dungeon entrance's own `E` prompt writes this message directly
    /// (`markers::send_enter_input`), so the bot does the same.
    dungeon: Option<MessageWriter<'w, crate::dungeons::markers::DungeonEnterInput>>,
    /// `quit`.
    exit: Option<MessageWriter<'w, AppExit>>,
    /// Combat feel: the duel bot's spell sets and set switches.
    loadout: Option<Res<'w, super::combat::ClientLoadout>>,
    loadout_out: Option<MessageWriter<'w, super::combat::LoadoutIntent>>,
    /// Screenshot framing (`camarm`).
    cam_arm: Option<ResMut<'w, crate::camera::ScriptCamArm>>,
    /// Screenshot framing on a target (`frame`; windowed only, `crate::camframe`).
    frame: Option<ResMut<'w, crate::camframe::ScriptFrame>>,
    /// Open-world dungeons: `useid <object id>` (a dungeon chest, without objects to press E on).
    use_id: Option<ResMut<'w, crate::dungeons::net::PendingUseId>>,
    /// Potions, gathering & beasts (windowed and headless: `gathering::GatheringNetPlugin`).
    craft: Option<ResMut<'w, crate::gathering::PendingCraftBot>>,
    /// Utility spells (Lumos, Revelio, Reparo).
    utility: Option<ResMut<'w, crate::utility::PendingUtilityBot>>,
    /// School life: `school ...` steps, and the auto student's Protego / sneaking holds.
    school: Option<ResMut<'w, crate::school::PendingSchoolBot>>,
    school_hold: Option<Res<'w, crate::school::SchoolBotHold>>,
    school_view: Option<Res<'w, crate::school::SchoolView>>,
    /// Quests: `quest ...` steps (docs/design/rp-loop.md).
    quest: Option<ResMut<'w, crate::quests::PendingQuestBot>>,
    /// Plugin chat and windows (`chatopen` / `say` / `uipress`; windowed only).
    plugin_ui: BotPluginUi<'w>,
    /// Player social actions (`emote` / `sit` / `stand`; windowed and headless).
    social: Option<ResMut<'w, crate::social::PendingSocial>>,
    /// The `sit` step: the loaded tiers' station markers (windowed) and our replicated `Social`.
    seat: BotSeat<'w, 's>,
    /// RC50 gate: `bank` / `setlook` steps (`bot_wardrobe`).
    wardrobe: Option<ResMut<'w, PendingBotWardrobe>>,
    /// PvP consent: the duel bot opens duelling; the `duel on|off` step.
    duel_out: Option<MessageWriter<'w, super::combat::DuelIntent>>,
    /// rc84 render: `quality <tier>` (a mid-play tier change, as Settings > Graphics makes it).
    render: Option<ResMut<'w, crate::render::RenderSettings>>,
    /// rc171-play `flykey`: the server's keys in reach, and the person-timed slap switch (windowed only).
    flykeys: Query<'w, 's, &'static shared::flykeys::FlyingKey, With<lightyear::prelude::client::Remote>>,
    human_slap: Option<ResMut<'w, crate::flykeys::BotHumanSlap>>,
}

#[derive(SystemParam)]
struct BotSeat<'w, 's> {
    layers: Option<Res<'w, crate::objects::ObjectLayers>>,
    me: Query<'w, 's, &'static shared::social::Social, With<LocalPlayer>>,
}

#[derive(SystemParam)]
struct BotPluginUi<'w> {
    chat: Option<ResMut<'w, crate::hlui::chat::HlChat>>,
    windows: Option<ResMut<'w, crate::hlui::plugin::PluginUiState>>,
    /// Dev cinematic paths (`cine`; windowed only).
    cine: Option<ResMut<'w, crate::cine::CineRequest>>,
    /// rc168-gather: the Owl Post page and the shop screen's queue (`owlpost ...`; windowed only).
    mail: Option<ResMut<'w, crate::hlui::owlpost::MailView>>,
    shop: Option<ResMut<'w, crate::hlui::vendor::HlUiBot>>,
}

/// Duel brain: cast at the nearest standing player every 1.2–3 s (leading their motion) and
/// meet each incoming bolt with Protego (40 %) or a dodge (25 %). Combat feel
/// (docs/design/combat-feel.md): spells come from the active spell set (switched now and
/// then; returns the new set), Basic Casts come in chains of four (the 4th is the finisher),
/// a Control spell is followed up by a Force / Damage spell for the combo, Protego is raised
/// just before the bolt lands (perfect-block attempts) and a block is answered with the
/// Stupefy counter.
#[allow(clippy::too_many_arguments)]
fn duel(
    b: &mut Bot,
    now: f32,
    me: Vec3,
    my_id: Option<u64>,
    my_state: Option<CombatState>,
    contested: bool,
    loadout: &super::combat::ClientLoadout,
    remotes: &Query<(&RemoteView, &PlayerId, &CombatState)>,
    bolts: &Query<&Projectile>,
    rt: f32,
    casts: &mut MessageWriter<CastIntent>,
) -> Option<u8> {
    let rt_tick = rt.max(0.0) as u32;
    let v2 = bot_pvp_brain();
    let target = remotes
        .iter()
        .filter(|(_, _, st)| !st.knocked_out(rt_tick))
        // PvP consent: only someone our spells can hurt (both open, or a Contested dungeon);
        // the RC57 consent gate's duellists spent casts on a passer-by they could not touch.
        .filter(|(_, _, st)| !v2 || my_state.is_none_or(|m| shared::combat::pvp_allowed(&m, st, contested)))
        .min_by(|a, c| a.0.pos.distance(me).total_cmp(&c.0.pos.distance(me)))
        .filter(|(v, ..)| v.pos.distance(me) < 25.0)
        .map(|(v, id, _)| (v.pos, v.vel, id.0));
    b.duel_target = target.map(|t| t.2);
    let mut cast_at = |b: &mut Bot, spell: Spell| {
        let Some((pos, vel, id)) = target else { return };
        let at = lead_point(spell, me, pos + Vec3::Y * 0.35, vel);
        // Spell feel G7: the duel target is the bolt's homing target (HL's auto-target).
        casts.write(CastIntent { spell, aim: Some(at), target: Some(id) });
        b.aim_yaw = yaw_to(me, at);
        b.aim_until = now + 0.6;
    };
    // The Protego counter: a block (or a perfect one) opened it while we're shielding.
    if my_state.is_some_and(|st| st.counter_until > rt_tick || (st.protego && st.counter_until > 0)) && !b.followups.iter().any(|f| f.1 == Spell::Stupefy) && b.protego_until > now {
        b.followups.push((now + 0.1, Spell::Stupefy));
    }
    if let Some(i) = b.followups.iter().position(|f| f.0 <= now) {
        let (_, spell) = b.followups.remove(i);
        cast_at(b, spell);
        if spell == Spell::Stupefy {
            b.protego_until = b.protego_until.min(now + 0.05);
        }
    } else if now >= b.next_cast {
        if target.is_some() {
            let set: Vec<Spell> = loadout.active_set().into_iter().flatten().collect();
            let pool: &[Spell] = if set.is_empty() { &Spell::DUEL_POOL } else { &set };
            let r = b.rand();
            if r < 0.4 {
                // A Basic Cast chain to the finisher (HL's ~0.4 s cadence).
                cast_at(b, Spell::BasicCast);
                for k in 1..4 {
                    b.followups.push((now + 0.45 * k as f32, Spell::BasicCast));
                }
                b.next_cast = now + 2.2 + 1.2 * b.rand();
            } else {
                let spell = pool[(b.rand() * pool.len() as f32) as usize % pool.len()];
                cast_at(b, spell);
                // A Control spell sets up a combo.
                if shared::combat::category(spell) == shared::combat::SpellCategory::Control {
                    let follow = [Spell::Accio, Spell::Depulso, Spell::Descendo, Spell::Flipendo, Spell::Confringo, Spell::Diffindo];
                    let f = follow[(b.rand() * follow.len() as f32) as usize % follow.len()];
                    b.followups.push((now + 0.7, f));
                }
                b.next_cast = now + 1.2 + 1.8 * b.rand();
            }
        } else {
            b.next_cast = now + 0.5;
        }
    }
    for p in bolts.iter().filter(|p| Some(p.caster) != my_id) {
        let key = (p.caster, p.cast_id);
        let at = p.pos_at(rt);
        let to_me = me - at;
        // Spell feel G1: at HL's 80-120 m/s, 12 m is 0.1 s: react ~0.2 s out; a bolt homing on us
        // comes whatever its launch line.
        let homing = Some(p.target) == my_id && shared::combat::homing_accel(p.spell).is_some();
        if b.seen_bolts.contains(&key) || to_me.length() > (p.speed() * 0.2).max(12.0) || (!homing && to_me.normalize_or_zero().dot(p.dir) < 0.9) {
            continue;
        }
        let eta = to_me.length() / p.speed().max(1.0);
        let r = b.rand();
        // Perfect-block attempts wait for the bolt to be about to land.
        if r < 0.45 && eta > 0.12 {
            continue;
        }
        b.seen_bolts.insert(key);
        if r < 0.7 {
            b.protego_until = now + 0.8;
            // Shield towards where it comes from.
            b.aim_yaw = yaw_to(me, at);
            b.aim_until = b.aim_until.max(now + 0.8);
        } else if r < 0.9 {
            b.dodge_until = now + 0.15;
        }
    }
    if b.seen_bolts.len() > 256 {
        b.seen_bolts.clear();
    }
    if b.followups.len() > 8 {
        b.followups.clear();
    }
    // Now and then, another spell set (HL's d-pad swap).
    if loadout.synced && now >= b.next_set_switch {
        b.next_set_switch = now + 15.0 + 15.0 * b.rand();
        let filled: Vec<u8> = (0..shared::combat::LOADOUT_SETS as u8).filter(|s| loadout.sets[*s as usize].iter().any(|v| *v != 0)).collect();
        if filled.len() > 1 {
            let next = filled[(filled.iter().position(|s| *s == loadout.active).unwrap_or(0) + 1) % filled.len()];
            info!("bot: switching to spell set {}", next + 1);
            return Some(next);
        }
    }
    None
}

/// M4b hunt brain: cast at the nearest standing enemy every 0.9–2 s (leading it), keep
/// about 12 m away (backing off from melee), Protego / dodge against incoming bolts and
/// enemies winding up close by. Returns where to stand (None = no enemy around).
fn hunt(
    b: &mut Bot,
    now: f32,
    me: Vec3,
    my_id: Option<u64>,
    enemies: &Query<(&RemoteView, &CombatState, &shared::enemy::Creature, &shared::enemy::CreatureState, Option<&PlayerId>)>,
    bolts: &Query<&Projectile>,
    rt: f32,
    casts: &mut MessageWriter<CastIntent>,
    allowed: &dyn Fn(Spell) -> bool,
    sees: &dyn Fn(Vec3, Vec3) -> bool,
) -> Option<Vec2> {
    let rt_tick = rt.max(0.0) as u32;
    let los = hunt_los();
    let found = enemies
        .iter()
        .filter(|(_, st, c, cs, _)| c.hostile && !st.knocked_out(rt_tick) && cs.phase != shared::enemy::Phase::Defeated)
        // rc109 (`OPENHL_BOT_HUNT_LOS`): only what we can see (no fights through a wall).
        .filter(|(v, _, c, _, _)| !los || v.pos.distance(me) >= 45.0 || sees(me + Vec3::Y * 0.6, v.pos + Vec3::Y * shared::enemy::aim_height(&c.kind)))
        .map(|(v, _, c, cs, id)| (v, c, cs, id.map(|i| i.0)))
        .min_by(|a, c| a.0.pos.distance(me).total_cmp(&c.0.pos.distance(me)))
        .filter(|(v, ..)| v.pos.distance(me) < 45.0);
    // rc109 (`OPENHL_BOT_HUNT_LOS`): nothing in sight, but a hostile within 20 m on about our level (behind a rock,
    // in a den): walk to it, as a player would.
    let Some((v, c, cs, id)) = found else {
        let hidden = los.then(|| {
            enemies
                .iter()
                .filter(|(v, st, c, cs, _)| c.hostile && !st.knocked_out(rt_tick) && cs.phase != shared::enemy::Phase::Defeated && v.pos.distance(me) < 20.0 && (v.pos.y - me.y).abs() < 4.0)
                .map(|(v, ..)| v.pos)
                .min_by(|a, b| a.distance(me).total_cmp(&b.distance(me)))
        });
        return hidden.flatten().map(|p| Vec2::new(p.x, p.z));
    };
    let dist = v.pos.distance(me);
    if hunt_player() && now >= b.next_cast && dist < 35.0 {
        let spell = player_pick(b, now, allowed);
        let at = lead_point(spell, me, v.pos + Vec3::Y * shared::enemy::aim_height(&c.kind), v.vel);
        casts.write(CastIntent { spell, aim: Some(at), target: id.filter(|_| hunt_targets()) });
        b.aim_yaw = yaw_to(me, at);
        b.aim_until = now + 0.6;
    } else if !hunt_player() && now >= b.next_cast && dist < 35.0 {
        let r = b.rand();
        let spell = if r < 0.55 { Spell::BasicCast } else { [Spell::Stupefy, Spell::Confringo, Spell::Depulso, Spell::Levioso, Spell::Expelliarmus][(b.rand() * 5.0) as usize % 5] };
        // rc81: only what our spell sets hold (a Year 1 has Basic Cast and what lessons taught; the
        // client refuses the rest as "not in your spell sets", so most of the old picks never left).
        let spell = if allowed(spell) { spell } else { Spell::BasicCast };
        let at = lead_point(spell, me, v.pos + Vec3::Y * shared::enemy::aim_height(&c.kind), v.vel);
        // rc81: the enemy is the bolt's target, as a player's auto-target / lock makes it
        // (`combat::cast_input`); without one nothing homed and the rc80 goblin casts all missed.
        // `OPENHL_BOT_HUNT_TARGET=0`: the old untargeted casts.
        casts.write(CastIntent { spell, aim: Some(at), target: id.filter(|_| hunt_targets()) });
        b.aim_yaw = yaw_to(me, at);
        b.aim_until = now + 0.6;
        b.next_cast = now + 0.9 + 1.1 * b.rand();
    }
    // rc109 (`OPENHL_BOT_HUNT_TELEGRAPH`): react to the telegraphs of creatures close by.
    if let Some(skill) = hunt_telegraph() {
        let mut fresh = vec![];
        for (cv, _, cc, ccs, cid) in enemies.iter() {
            if !cc.hostile || ccs.windup_cs == 0 || ccs.flags & shared::enemy::CS_CAST != 0 || cv.pos.distance(me) > 7.0 {
                continue;
            }
            let key = (cid.map_or(0, |i| i.0), ccs.action_seq);
            if b.seen_windups.insert(key) {
                fresh.push((ccs.windup_cs as f32 / 100.0, ccs.flags & shared::enemy::CS_UNBLOCKABLE != 0, cv.pos));
            }
        }
        for (secs, red, at) in fresh {
            if b.rand() < skill {
                b.reactions.push((now + (secs - 0.1).max(0.0), red, at));
            }
        }
        if b.seen_windups.len() > 512 {
            b.seen_windups.clear();
        }
        let due: Vec<(f32, bool, Vec3)> = b.reactions.iter().copied().filter(|r| now >= r.0).collect();
        b.reactions.retain(|r| now < r.0);
        for (_, red, at) in due {
            if red {
                b.dodge_until = now + 0.15;
            } else {
                b.protego_until = now + 0.6;
                b.aim_yaw = yaw_to(me, at);
                b.aim_until = b.aim_until.max(now + 0.6);
            }
        }
    }
    // A melee enemy close and in the fight: dodge or shield now and then.
    if dist < 4.5 && cs.phase == shared::enemy::Phase::Engage && now > b.protego_until + 1.0 && now > b.dodge_until + 1.0 {
        let r = b.rand();
        if r < 0.03 {
            b.dodge_until = now + 0.15;
        } else if r < 0.05 {
            b.protego_until = now + 0.7;
            b.aim_yaw = yaw_to(me, v.pos);
            b.aim_until = b.aim_until.max(now + 0.7);
        }
    }
    for p in bolts.iter().filter(|p| Some(p.caster) != my_id) {
        let key = (p.caster, p.cast_id);
        let at = p.pos_at(rt);
        let to_me = me - at;
        // Spell feel G1: at HL's 80-120 m/s, 12 m is 0.1 s: react ~0.2 s out; a bolt homing on us
        // comes whatever its launch line.
        let homing = Some(p.target) == my_id && shared::combat::homing_accel(p.spell).is_some();
        if b.seen_bolts.contains(&key) || to_me.length() > (p.speed() * 0.2).max(12.0) || (!homing && to_me.normalize_or_zero().dot(p.dir) < 0.9) {
            continue;
        }
        b.seen_bolts.insert(key);
        let r = b.rand();
        // rc82: a player blocks most bolts they see coming (Protego is a Year 1 spell).
        let (block, dodge) = if hunt_player() { (0.6, 0.8) } else { (0.35, 0.55) };
        if r < block {
            b.protego_until = now + 0.8;
            b.aim_yaw = yaw_to(me, at);
            b.aim_until = b.aim_until.max(now + 0.8);
        } else if r < dodge {
            b.dodge_until = now + 0.15;
        }
    }
    if b.seen_bolts.len() > 256 {
        b.seen_bolts.clear();
    }
    // Keep ~12 m: back off from a close enemy, close in on a far one.
    let flat = Vec2::new(me.x - v.pos.x, me.z - v.pos.z).normalize_or(Vec2::X);
    let want = Vec2::new(v.pos.x, v.pos.z) + flat * 12.0;
    Some(want)
}

/// The duel / hunt brains' aim fixes (pvpbots pass, `scratch\notes\pvpbots-protocol.md`):
/// lead by the wind-up as well as the flight, (duel) target only players the PvP rules let us
/// hurt, and wander from where a teleport put us ([`REANCHOR_JUMP_M`]). `OPENHL_BOT_PVP_BRAIN=0`:
/// the RC57 brains (flight-time lead, nearest player, the first spawn as the anchor).
fn bot_pvp_brain() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_BOT_PVP_BRAIN"))
}

/// `tail`: the whole lines of `path` after byte `from`, and the new read position (a partial last
/// line waits for its newline).
fn tail_lines(path: &str, from: u64) -> (Vec<String>, u64) {
    let Ok(bytes) = std::fs::read(path) else { return (vec![], from) };
    let start = (from as usize).min(bytes.len());
    let Some(end) = bytes[start..].iter().rposition(|b| *b == b'\n').map(|i| start + i + 1) else { return (vec![], from) };
    let text = String::from_utf8_lossy(&bytes[start..end]);
    (text.lines().map(|l| l.trim_start_matches('\u{feff}').to_owned()).filter(|l| !l.trim().is_empty()).collect(), end as u64)
}

/// rc82: the hunt brain fights at a player's pace (`OPENHL_BOT_HUNT_PLAYER=0`: one cast every 0.9-2 s,
/// rc81): Basic Casts chained at HL's light-combo cadence to the finisher (4th), a short pause, and at a
/// chain's start Levioso (its combo raises the casts that follow) or Stupefy when ready.
fn hunt_player() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_BOT_HUNT_PLAYER"))
}

/// The player-paced hunt brain drinks a Wiggenweld (the Year 1 potion) below 40 % health, at most every 8 s
/// (the server refuses one not carried).
fn hunt_potion(b: &mut Bot, now: f32, hp: Option<f32>, inv: Option<&mut crate::inventory::PendingInvBot>, fighting: bool) {
    let (Some(hp), Some(inv)) = (hp, inv) else { return };
    // rc109 (test tooling): `OPENHL_BOT_HUNT_BUFFS` on their cooldowns while a fight is on.
    if hunt_player() && fighting && hp > 0.0 {
        for (item, cd, ready) in b.hunt_buffs.iter_mut().filter(|x| now >= x.2) {
            *ready = now + *cd + 0.5;
            info!("bot: drinking a {item} (fight buff)");
            inv.0.push(crate::inventory::InvBotCmd::UseItem(item.clone()));
        }
    }
    if !hunt_player() || hp <= 0.0 || hp >= 0.4 * shared::combat::MAX_HEALTH.get() || now < b.potion_ready {
        return;
    }
    b.potion_ready = now + 8.0;
    info!("bot: drinking a Wiggenweld at hp {hp:.0}");
    inv.0.push(crate::inventory::InvBotCmd::UseItem("WoundCleaning".into()));
}

/// The player-paced hunt brain's next spell; sets [`Bot::next_cast`].
fn player_pick(b: &mut Bot, now: f32, allowed: &dyn Fn(Spell) -> bool) -> Spell {
    let ready = |s: Spell, at: f32| b.chain == 0 && now >= at && allowed(s);
    let spell = if ready(Spell::Levioso, b.levioso_ready) {
        b.levioso_ready = now + Spell::Levioso.def().cooldown + 0.2;
        Spell::Levioso
    } else if ready(Spell::Stupefy, b.stupefy_ready) {
        b.stupefy_ready = now + Spell::Stupefy.def().cooldown + 0.2;
        Spell::Stupefy
    } else if let Some(i) = (b.chain == 0).then(|| b.hunt_extra.iter().position(|(s, at)| now >= *at && allowed(*s))).flatten() {
        // rc109 (test tooling): `OPENHL_BOT_HUNT_SPELLS`, each on its own cooldown.
        let s = b.hunt_extra[i].0;
        b.hunt_extra[i].1 = now + s.def().cooldown + 0.2;
        s
    } else {
        Spell::BasicCast
    };
    if spell == Spell::BasicCast {
        b.chain = (b.chain + 1) % (shared::combat::COMBO_FINISHER_STEP + 1);
    }
    // Inside the chain's 1 s reset window; after the finisher a breath.
    b.next_cast = now + if spell == Spell::BasicCast && b.chain == 0 { 0.8 } else { 0.45 };
    spell
}

/// `OPENHL_BOT_HUNT_TARGET=0`: the hunt brain's casts carry no target (before rc81).
fn hunt_targets() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_BOT_HUNT_TARGET").is_ok_and(|v| v.trim() == "0"))
}

/// Where to aim `spell` at a body whose aim point is `chest`, seen moving at `vel`. The server
/// fires a player's spell HL's `FireWand` delay after the press (0.2-0.4 s) and sweeps it against
/// bodies where we saw them (lag compensation), so a moving target is met `fire_delay + flight`
/// later. The RC57 brains led by the flight alone (~0.1 s at 80-120 m/s): a jogging duellist was
/// 1-1.5 m off the bolt by the time it left the wand, and ~65 % of casts missed.
fn lead_point(spell: Spell, me: Vec3, chest: Vec3, vel: Vec3) -> Vec3 {
    let speed = match spell.def().delivery {
        Delivery::Projectile { speed, .. } => speed,
        Delivery::Cone { .. } | Delivery::SelfBuff => f32::INFINITY,
    };
    let flight = chest.distance(me) / speed;
    if !bot_pvp_brain() {
        return chest + vel.with_y(0.0) * flight.min(0.6);
    }
    // (A Basic Cast chain's steps fire 0.2-0.27 s in: the middle steps' 0.2.)
    let windup = shared::combat::fire_delay(spell, 1);
    chest + vel.with_y(0.0) * (windup + flight).min(0.9)
}

/// One counted press of the broom / mount button (`Step::Broom` / `Step::Mount`).
fn press(b: &mut Bot, step: &Step) {
    match step {
        Step::Broom => b.broom_presses = b.broom_presses.wrapping_add(1),
        Step::Mount(kind) => {
            b.mount_presses = b.mount_presses.wrapping_add(1);
            b.mount_kind = *kind;
        }
        _ => {}
    }
}

/// The nearest standing hostile creature's chest (within 45 m): `castenemy`'s aim point.
/// The nearest standing hostile's aim point and id (the target a real cast's lock / auto-target
/// would send).
fn nearest_enemy_aim(me: Vec3, enemies: &Query<(&RemoteView, &CombatState, &shared::enemy::Creature, &shared::enemy::CreatureState, Option<&PlayerId>)>, rt: f32) -> Option<(Vec3, Option<u64>)> {
    let rt_tick = rt.max(0.0) as u32;
    enemies
        .iter()
        .filter(|(_, st, c, cs, _)| c.hostile && !st.knocked_out(rt_tick) && cs.phase != shared::enemy::Phase::Defeated)
        .map(|(v, _, c, _, id)| (v.pos + Vec3::Y * shared::enemy::aim_height(&c.kind), v.pos.distance(me), id.map(|i| i.0)))
        .filter(|(_, d, _)| *d < 45.0)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(p, _, id)| (p, id))
}

fn nearest_remote<'a>(me: Vec3, remotes: &'a Query<(&RemoteView, &PlayerId, &CombatState)>) -> Option<&'a RemoteView> {
    remotes.iter().map(|(v, ..)| v).min_by(|a, c| a.pos.distance(me).total_cmp(&c.pos.distance(me)))
}

/// Yaw (camera convention: forward = -Z) from `from` towards `to`.
fn yaw_to(from: Vec3, to: Vec3) -> f32 {
    let d = to - from;
    f32::atan2(-d.x, -d.z)
}

/// A straight-line path at hip height from `from` to `to` (world xz) is free of walls, ivy, props.
/// rc120: overlap at the start is ignored. The probe (0.4 m) is wider than the body (0.35 m), so a
/// bot that stopped against a wall started every cast inside it, found no clear point at all and
/// stood still for the rest of the run (rc119 smoke: 70 s at (-1.2, 0.8, 7.5)). Casts into the
/// wall still hit; casts away from it are clear.
fn path_clear(spatial: &SpatialQuery, me: Entity, from: Vec3, to: Vec2) -> bool {
    let d = Vec3::new(to.x - from.x, 0.0, to.y - from.z);
    let Ok(dir) = Dir3::new(d) else { return true };
    spatial
        .cast_shape(
            &Collider::sphere(0.4),
            from,
            Quat::IDENTITY,
            dir,
            &ShapeCastConfig { ignore_origin_penetration: true, ..ShapeCastConfig::from_max_distance(d.length() + 0.5) },
            &SpatialQueryFilter::from_excluded_entities([me]),
        )
        .is_none()
}

fn drive_bot(
    time: Res<Time>,
    mut bot: ResMut<Bot>,
    mut shots: ResMut<PendingShots>,
    status: Res<NetStatus>,
    spatial: SpatialQuery,
    mut player: Query<(Entity, &mut PlayerInput, &Position, Option<&NetLoco>), (With<LocalPlayer>, With<Character>)>,
    me_id: Query<(&PlayerId, &CombatState, Option<&shared::combat::Vitals>, Option<&shared::net::PlayerWorld>), With<LocalPlayer>>,
    remotes: Query<(&RemoteView, &PlayerId, &CombatState)>,
    enemies: Query<(&RemoteView, &CombatState, &shared::enemy::Creature, &shared::enemy::CreatureState, Option<&PlayerId>)>,
    bolts: Query<&Projectile>,
    render_tick: Res<RenderTick>,
    mut casts: MessageWriter<CastIntent>,
    aim_hold: Res<crate::camera::AimHold>,
    mut orbit: ResMut<crate::camera::ScriptCamOffset>,
    real: Res<Time<Real>>,
    mut bot_ui: BotUiBridge,
) {
    let Ok((me, mut input, pos, net)) = player.single_mut() else { return };
    // The server's own word on our movement mode (offline: none).
    let server_mode = net.map(|n| n.mode);
    let clear = |to: Vec2| path_clear(&spatial, me, pos.0, to);
    // rc109: a ray from `from` to `to` meets no world collider (`OPENHL_BOT_HUNT_LOS`).
    let sees = |from: Vec3, to: Vec3| {
        let d = to - from;
        let Ok(dir) = Dir3::new(d) else { return true };
        spatial.cast_ray(from, dir, d.length(), true, &SpatialQueryFilter::from_excluded_entities([me])).is_none()
    };
    let now = time.elapsed_secs();
    let dt = time.delta_secs();
    if status.placed_at.is_none() {
        return;
    }
    let b = &mut *bot;
    let jumped = b.last_pos.replace(pos.0).is_some_and(|p| p.distance(pos.0) > REANCHOR_JUMP_M);
    if jumped && bot_pvp_brain() && matches!(b.script, Script::RandomWalk | Script::Duel | Script::Hunt) {
        info!("bot: teleported; wandering from ({:.1}, {:.1}, {:.1}) now", pos.x, pos.y, pos.z);
        b.anchor = Some(pos.0);
        b.target = None;
    }
    let anchor = *b.anchor.get_or_insert_with(|| {
        info!("bot: starting at ({:.1}, {:.1}, {:.1})", pos.x, pos.y, pos.z);
        pos.0
    });
    let here = Vec2::new(pos.x, pos.z);
    let mut next = PlayerInput { yaw: b.yaw, seq: input.seq, ..default() };

    if matches!(b.script, Script::Duel) {
        // PvP consent: a duel bot is open to duels (asks again every 2 s until the server agrees).
        if shared::combat::PVP_CONSENT.get()
            && me_id.single().is_ok_and(|m| !m.1.duel)
            && now >= b.duel_asked + 2.0
            && let Some(out) = bot_ui.duel_out.as_mut()
        {
            b.duel_asked = now;
            out.write(super::combat::DuelIntent(true));
        }
        let mine = me_id.single().ok();
        let loadout = bot_ui.loadout.as_deref().cloned().unwrap_or_default();
        let contested = mine.and_then(|p| p.3).is_some_and(|w| matches!(w, shared::net::PlayerWorld::Dungeon(_)));
        if let Some(set) = duel(b, now, pos.0, mine.map(|p| p.0.0), mine.map(|p| *p.1), contested, &loadout, &remotes, &bolts, render_tick.0, &mut casts)
            && let Some(out) = bot_ui.loadout_out.as_mut()
        {
            out.write(super::combat::LoadoutIntent(shared::combat::SetLoadout { sets: loadout.sets, active: set }));
        }
    }
    // The hunt brain casts only what our spell sets allow (an unsynced loadout: anything).
    let hunt_loadout = bot_ui.loadout.as_deref().cloned();
    let hunt_allowed = move |sp: Spell| hunt_loadout.as_ref().is_none_or(|l| l.allows(sp));
    let mut hunt_spot = None;
    // A player drinks when low whatever they are doing (walking a dungeon route between fights too).
    let my_hp = me_id.single().ok().and_then(|m| m.2).map(|v| v.hp);
    let fighting = !b.hunt_buffs.is_empty() && nearest_enemy_aim(pos.0, &enemies, render_tick.0).is_some();
    hunt_potion(b, now, my_hp, bot_ui.inv.as_deref_mut(), fighting);
    if matches!(b.script, Script::Hunt) {
        hunt_spot = hunt(b, now, pos.0, me_id.single().ok().map(|p| p.0.0), &enemies, &bolts, render_tick.0, &mut casts, &hunt_allowed, &sees);
        if hunt_spot.is_some() {
            // Fighting: the wander target is stale once the fight ends.
            b.target = None;
        }
    }

    // Pick what to do.
    let mut steer: Option<(Vec2, Gait)> = None;
    match b.script.clone() {
        Script::Hunt if hunt_spot.is_some() => {
            let t = hunt_spot.unwrap_or(here);
            if t.distance(here) > 1.5 && clear(t) {
                steer = Some((t, Gait::Jog));
            }
        }
        Script::RandomWalk | Script::Duel | Script::Hunt => {
            if now >= b.idle_until {
                let arrived = b.target.is_some_and(|(t, _)| t.distance(here) < 0.6);
                if b.target.is_none() || arrived || now - b.target_since > 10.0 {
                    if arrived {
                        b.idle_until = now + 0.3 + 1.2 * b.rand();
                        b.target = None;
                    } else {
                        // A reachable random point within 8 m of the start (a few tries per frame).
                        for _ in 0..8 {
                            let (a, r) = (b.rand() * 2.0 * PI, 1.5 + 6.5 * b.rand().sqrt());
                            let t = Vec2::new(anchor.x, anchor.z) + Vec2::new(a.cos(), a.sin()) * r;
                            if clear(t) {
                                let g = b.rand();
                                let gait = if g < 0.25 { Gait::Walk } else if g < 0.7 { Gait::Jog } else { Gait::Sprint };
                                b.target = Some((t, gait));
                                b.target_since = now;
                                break;
                            }
                        }
                    }
                }
                steer = b.target;
                if steer.is_some() && b.rand() < 0.3 * dt && now > b.jump_until + 1.0 {
                    b.jump_until = now + 0.3;
                }
            }
        }
        Script::Square => {
            const H: f32 = 3.0;
            let corners = [Vec2::new(-H, -H), Vec2::new(H, -H), Vec2::new(H, H), Vec2::new(-H, H)];
            let gait = [Gait::Walk, Gait::Jog, Gait::Sprint][(b.lap % 3) as usize];
            let c = Vec2::new(anchor.x, anchor.z) + corners[b.step % 4];
            if c.distance(here) < 0.6 || now - b.step_start > 12.0 {
                b.step += 1;
                b.step_start = now;
                b.jump_until = now + 0.3;
                if b.step.is_multiple_of(4) {
                    b.lap += 1;
                }
            }
            steer = Some((c, gait));
        }
        Script::Steps(steps) => {
            if b.step >= steps.len() {
                b.step = 0;
            }
            let el = now - b.step_start;
            let done = match steps[b.step] {
                Step::GotoWorld { x, z, gait } => {
                    let t = Vec2::new(x, z);
                    steer = Some((t, gait));
                    if el > 30.0 {
                        // rc109: a walk the terrain blocked, for the driver's log.
                        info!("bot: gotow ({x:.1}, {z:.1}) timed out at ({:.1}, {:.1}, {:.1})", pos.x, pos.y, pos.z);
                    }
                    t.distance(here) < 0.6 || el > 30.0
                }
                Step::Goto { x, z, gait } => {
                    let t = Vec2::new(anchor.x + x, anchor.z + z);
                    steer = Some((t, gait));
                    t.distance(here) < 0.6 || el > 12.0
                }
                Step::Run { gait, yaw_deg, secs } => {
                    b.yaw = yaw_deg.to_radians();
                    next.yaw = b.yaw;
                    next.move_dir = Vec2::Y;
                    next.walk = gait == Gait::Walk;
                    next.sprint = gait == Gait::Sprint;
                    el >= secs
                }
                Step::RunAt { gait, secs } => {
                    if let Some(v) = nearest_remote(pos.0, &remotes) {
                        b.yaw = yaw_to(pos.0, v.pos);
                    }
                    next.yaw = b.yaw;
                    next.move_dir = Vec2::Y;
                    next.walk = gait == Gait::Walk;
                    next.sprint = gait == Gait::Sprint;
                    el >= secs
                }
                Step::Idle { secs } => el >= secs,
                Step::Look { yaw_deg, secs } => {
                    b.yaw = yaw_deg.to_radians();
                    next.yaw = b.yaw;
                    el >= secs
                }
                Step::Pan { gait, rate_deg, secs } => {
                    b.yaw = (b.yaw + rate_deg.to_radians() * dt).rem_euclid(std::f32::consts::TAU);
                    next.yaw = b.yaw;
                    if let Some(gait) = gait {
                        next.move_dir = Vec2::Y;
                        next.walk = gait == Gait::Walk;
                        next.sprint = gait == Gait::Sprint;
                    }
                    el >= secs
                }
                Step::Shot { ref name } => {
                    if !b.shot_sent {
                        shots.names.push(name.clone());
                        b.shot_sent = true;
                    }
                    let done = shot_done(&shots, el, shot_wait());
                    if done {
                        b.shot_sent = false;
                    }
                    done
                }
                Step::Jump => {
                    b.jump_until = now + 0.3;
                    true
                }
                Step::Loop => {
                    b.step = usize::MAX;
                    true
                }
                Step::Cast { spell } => {
                    if let Some(v) = nearest_remote(pos.0, &remotes) {
                        b.yaw = yaw_to(pos.0, v.pos);
                        next.yaw = b.yaw;
                        // Spell feel G7: homes on the player it was cast at.
                        let id = remotes.iter().find(|r| std::ptr::eq(r.0, v)).map(|r| r.1.0);
                        casts.write(CastIntent { spell, aim: Some(v.pos + Vec3::Y * 0.35), target: id });
                    }
                    true
                }
                Step::CastAt { spell, x, y, z } => {
                    if Vec3::new(x, y, z).length() > 150.0 {
                        warn!("bot: castat ({x:.1}, {y:.1}, {z:.1}) is relative to where the bot started; `castw` takes a world point, `castat <spell> player` aims at a player");
                    }
                    let v = anchor + Vec3::new(x, y, z);
                    b.yaw = yaw_to(pos.0, v);
                    next.yaw = b.yaw;
                    casts.write(CastIntent { spell, aim: Some(v), target: None });
                    true
                }
                Step::CastAtPlayer { spell } => {
                    match nearest_remote(pos.0, &remotes) {
                        Some(v) => {
                            let at = lead_point(spell, pos.0, v.pos + Vec3::Y * 0.35, v.vel);
                            b.yaw = yaw_to(pos.0, at);
                            next.yaw = b.yaw;
                            info!("bot: castat {} player at ({:.1}, {:.1}, {:.1}), {:.1} m, target moving {:.1} m/s", spell.name(), at.x, at.y, at.z, at.distance(pos.0), v.vel.with_y(0.0).length());
                            casts.write(CastIntent { spell, aim: Some(at), target: None });
                        }
                        None => warn!("bot: castat {} player: no player in view", spell.name()),
                    }
                    true
                }
                Step::Strafe { right, secs, gait } => {
                    if let Some(v) = nearest_remote(pos.0, &remotes) {
                        b.yaw = yaw_to(pos.0, v.pos);
                    }
                    next.yaw = b.yaw;
                    next.move_dir = if right { Vec2::X } else { -Vec2::X };
                    next.walk = gait == Gait::Walk;
                    next.sprint = gait == Gait::Sprint;
                    el >= secs
                }
                Step::CastWorld { spell, at } => {
                    b.yaw = yaw_to(pos.0, at);
                    next.yaw = b.yaw;
                    casts.write(CastIntent { spell, aim: Some(at), target: None });
                    true
                }
                Step::CastEnemy { spell } => {
                    match nearest_enemy_aim(pos.0, &enemies, render_tick.0) {
                        Some((at, target)) => {
                            b.yaw = yaw_to(pos.0, at);
                            next.yaw = b.yaw;
                            info!("bot: castenemy {} at ({:.1}, {:.1}, {:.1}) target {:?}", spell.name(), at.x, at.y, at.z, target);
                            // As a lock-on cast: aimed at the target, with it as the bolt's target.
                            casts.write(CastIntent { spell, aim: Some(at), target });
                        }
                        None => warn!("bot: castenemy {}: no standing enemy within 45 m", spell.name()),
                    }
                    true
                }
                Step::Use => {
                    if let Some(p) = &mut bot_ui.collect {
                        p.0 += 1;
                    }
                    true
                }
                Step::Talk => {
                    match &mut bot_ui.talk {
                        Some(p) => p.0 += 1,
                        None => warn!("bot: talk: no shop prompt in this client (HL screens off)"),
                    }
                    true
                }
                Step::Social(req) => {
                    if let Some(p) = &mut bot_ui.social {
                        p.0.push(req);
                    }
                    true
                }
                Step::SitSeat => {
                    if b.seat.is_none() {
                        let feet = pos.0 - Vec3::Y * shared::movement::FLOAT_HEIGHT;
                        let found = bot_ui
                            .seat
                            .layers
                            .as_deref()
                            .map(|l| seat_stands(l.items.iter().filter_map(|l| l.data.as_ref()).flat_map(|d| d.json.markers.iter()), feet))
                            .unwrap_or_default();
                        match found.first() {
                            Some((d, p)) => info!("bot: sit: {} seat(s) within {SEAT_SEARCH_M} m, nearest {d:.1} m at ({:.1}, {:.1})", found.len(), p.x, p.y),
                            None => info!("bot: sit: no seat within {SEAT_SEARCH_M} m; asking where we stand"),
                        }
                        // Seats with a straight, clear walk first (sitdis run: the two nearest were behind walls).
                        let (open, walled): (Vec<_>, Vec<_>) = found.into_iter().map(|f| f.1).partition(|t| {
                            // Probe to 1 m short of the stand point: the cast's sphere and overshoot would hit the seat itself.
                            let d = t.distance(here);
                            d <= 1.0 || clear(here + (*t - here) * ((d - 1.0) / d))
                        });
                        b.seat = Some(SeatPlan { stands: open.into_iter().chain(walled).take(SEAT_TRIES).collect(), idx: 0, phase: SeatPhase::Walk, since: now });
                    }
                    let seated_now = bot_ui.seat.me.single().is_ok_and(|s| s.seated);
                    let done = match b.seat.as_mut() {
                        None => true,
                        Some(plan) if seated_now => {
                            info!("bot: sit: seated (seat {})", plan.idx + 1);
                            true
                        }
                        Some(plan) if plan.stands.is_empty() => {
                            if let Some(p) = &mut bot_ui.social {
                                p.0.push(shared::social::SocialRequest::Sit);
                            }
                            true
                        }
                        Some(plan) if plan.idx >= plan.stands.len() => {
                            warn!("bot: sit: refused at {} seat(s)", plan.stands.len());
                            true
                        }
                        Some(plan) => {
                            let t = plan.stands[plan.idx];
                            let el = now - plan.since;
                            match plan.phase {
                                SeatPhase::Walk => {
                                    let d = t.distance(here);
                                    if el > 15.0 && d > shared::social::SIT_REACH_M - 0.3 {
                                        // Never got there: the next seat.
                                        plan.idx += 1;
                                        plan.since = now;
                                    } else if d < 0.5 || (d < 1.6 && el > 5.0) || el > 15.0 {
                                        plan.phase = SeatPhase::Settle;
                                        plan.since = now;
                                    } else {
                                        steer = Some((t, Gait::Walk));
                                    }
                                }
                                // Stand still first: the server refuses a sit while our input still moves.
                                SeatPhase::Settle if el >= 0.6 => {
                                    if let Some(p) = &mut bot_ui.social {
                                        p.0.push(shared::social::SocialRequest::Sit);
                                    }
                                    plan.phase = SeatPhase::Wait;
                                    plan.since = now;
                                }
                                SeatPhase::Settle => {}
                                SeatPhase::Wait if el > 2.0 => {
                                    plan.idx += 1;
                                    plan.phase = SeatPhase::Walk;
                                    plan.since = now;
                                }
                                SeatPhase::Wait => {}
                            }
                            false
                        }
                    };
                    if done {
                        b.seat = None;
                    }
                    done
                }
                Step::Tail(ref path) => {
                    // Whole lines appended since the last read become the next steps (before this one).
                    let (lines, read) = tail_lines(path, b.tail_read);
                    b.tail_read = read;
                    let mut new = vec![];
                    for l in lines {
                        match parse_steps(path, &l) {
                            Ok(v) => new.extend(v),
                            Err(e) => warn!("bot: tail: {e:#}"),
                        }
                    }
                    if !new.is_empty() {
                        info!("bot: tail: {} new step(s)", new.len());
                        if let Script::Steps(v) = &mut b.script {
                            let at = b.step.min(v.len());
                            v.splice(at..at, new);
                        }
                        b.step_start = now;
                    }
                    false
                }
                Step::UseId(ref id) => {
                    if let Some(p) = &mut bot_ui.use_id {
                        p.0.push(id.clone());
                    }
                    true
                }
                Step::Utility { spell, on, at } => {
                    if let Some(p) = &mut bot_ui.utility {
                        p.0.push((spell, on, at));
                    }
                    true
                }
                Step::Face { secs } => {
                    if let Some(v) = nearest_remote(pos.0, &remotes) {
                        b.yaw = yaw_to(pos.0, v.pos);
                        next.yaw = b.yaw;
                        // The standing body turns too (as a player's does to cast), not only the
                        // camera: a body left facing away read as an owl-turned head (trailer2).
                        b.aim_yaw = b.yaw;
                        b.aim_until = b.aim_until.max(now + 0.3);
                    }
                    el >= secs
                }
                // Non-blocking: the following steps run while it is held.
                Step::Protego { secs } => {
                    b.protego_until = now + secs;
                    true
                }
                Step::Dodge => {
                    b.dodge_until = now + 0.15;
                    true
                }
                Step::Duel(open) => {
                    if let Some(out) = bot_ui.duel_out.as_mut() {
                        out.write(super::combat::DuelIntent(open));
                    }
                    true
                }
                // One counted press (survives late / lost input ticks), then wait (up to 6 s) for
                // the server to confirm the mode changed, so the next steps fly / ride for real.
                Step::Broom | Step::Mount(_) => {
                    let step = steps[b.step].clone();
                    match server_mode {
                        // Offline: press and go.
                        None => {
                            press(b, &step);
                            true
                        }
                        Some(from) => {
                            let started = match b.press_from {
                                Some(m) => m,
                                None => {
                                    press(b, &step);
                                    b.press_from = Some(from);
                                    from
                                }
                            };
                            let changed = from != started;
                            if changed {
                                info!("bot: {step:?} confirmed by the server after {el:.2} s: {started:?} -> {from:?}");
                            } else if el > 6.0 {
                                warn!("bot: {step:?} not confirmed by the server within 6 s (still {from:?})");
                            }
                            if changed || el > 6.0 {
                                b.press_from = None;
                            }
                            changed || el > 6.0
                        }
                    }
                }
                Step::Fly { gait, yaw_deg, pitch_deg, secs, turbo } => {
                    b.yaw = yaw_deg.to_radians();
                    next.yaw = b.yaw;
                    next.pitch = pitch_deg.to_radians();
                    next.move_dir = Vec2::Y;
                    next.sprint = gait == Gait::Sprint;
                    next.turbo = turbo;
                    el >= secs
                }
                Step::Orbit { deg } => {
                    orbit.0 = deg.to_radians();
                    true
                }
                Step::CamArm { dist, pitch } => {
                    if let Some(a) = bot_ui.cam_arm.as_mut() {
                        a.dist = Some(dist);
                        a.pitch = Some(pitch.to_radians());
                    }
                    true
                }
                Step::Chat(ref c) => {
                    if let Some(chat) = bot_ui.plugin_ui.chat.as_mut() {
                        chat.bot.push(c.clone());
                    }
                    true
                }
                Step::Wardrobe(ref words) => {
                    if let Some(q) = &mut bot_ui.wardrobe {
                        q.0.push(words.clone());
                    }
                    true
                }
                Step::UiPress(ref what) => {
                    if let Some(w) = bot_ui.plugin_ui.windows.as_mut() {
                        w.bot_press(what);
                    }
                    true
                }
                Step::OwlPost(ref what) => {
                    let ui = &mut bot_ui.plugin_ui;
                    match (what.as_str(), ui.mail.as_deref_mut()) {
                        ("open", Some(m)) => crate::hlui::owlpost::open(m),
                        ("x", Some(m)) => crate::hlui::owlpost::open_exchange(m),
                        ("s", Some(m)) => match ui.shop.as_deref_mut() {
                            Some(s) => crate::hlui::owlpost::sell_by_owl(m, s),
                            None => warn!("bot: owlpost s: no shop screen"),
                        },
                        _ => warn!("bot: owlpost {what}: no Owl Post page (windowed only)"),
                    }
                    info!("bot: owlpost {what}");
                    true
                }
                Step::Frame(ref f) => {
                    if let Some(r) = bot_ui.frame.as_mut() {
                        **r = f.clone().unwrap_or_default();
                    }
                    true
                }
                Step::Up { secs } => {
                    b.jump_until = b.step_start + secs;
                    el >= secs
                }
                Step::Down { secs } => {
                    b.descend_until = b.step_start + secs;
                    el >= secs
                }
                Step::WaitNear { x, z, r } => here.distance(Vec2::new(x, z)) < r || el > 90.0,
                Step::WaitReveal { secs } => {
                    let n = crate::transit::REVEALS.load(std::sync::atomic::Ordering::Relaxed);
                    let mark = b.reveal_mark.get_or_insert((n, None));
                    if n > mark.0 && mark.1.is_none() {
                        mark.1 = Some(el);
                    }
                    let done = mark.1.is_some_and(|t| el - t >= secs) || el > 120.0;
                    if done {
                        b.reveal_mark = None;
                    }
                    done
                }
                Step::Cine(ref file) => {
                    if let Some(c) = bot_ui.plugin_ui.cine.as_mut() {
                        c.0.push(file.clone());
                    }
                    true
                }
                Step::WaitWall(at) => {
                    let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
                    wall >= at || el > 600.0
                }
                Step::OpenMap => {
                    if let Some(ui) = &mut bot_ui.floo {
                        ui.0.push(crate::floo::BotUiCmd::OpenMap);
                    }
                    true
                }
                Step::Quit => {
                    if let Some(exit) = &mut bot_ui.exit {
                        exit.write(AppExit::Success);
                    }
                    true
                }
                Step::CloseMap => {
                    if let Some(ui) = &mut bot_ui.floo {
                        ui.0.push(crate::floo::BotUiCmd::CloseMap);
                    }
                    true
                }
                Step::Floo(ref name) => {
                    if let Some(ui) = &mut bot_ui.floo {
                        ui.0.push(crate::floo::BotUiCmd::Floo(name.clone()));
                    }
                    true
                }
                Step::Dungeon(ref name) => {
                    if let Some(tx) = &mut bot_ui.dungeon {
                        tx.write(crate::dungeons::markers::DungeonEnterInput(name.clone()));
                    }
                    true
                }
                Step::Quality(q) => {
                    if let Some(r) = bot_ui.render.as_mut()
                        && r.quality != q
                    {
                        r.quality = q;
                        info!("bot: quality {q:?}");
                    }
                    true
                }
                Step::DungeonExit => {
                    if let Some(tx) = &mut bot_ui.dungeon {
                        tx.write(crate::dungeons::markers::DungeonEnterInput(crate::dungeons::data::EXIT_TOKEN.into()));
                    }
                    true
                }
                Step::Hunt { secs } => {
                    if let Some(t) = hunt(b, now, pos.0, me_id.single().ok().map(|p| p.0.0), &enemies, &bolts, render_tick.0, &mut casts, &hunt_allowed, &sees)
                        && t.distance(here) > 1.5
                        && clear(t)
                    {
                        steer = Some((t, Gait::Jog));
                    }
                    el >= secs
                }
                Step::HuntClear { max } => {
                    let found = hunt(b, now, pos.0, me_id.single().ok().map(|p| p.0.0), &enemies, &bolts, render_tick.0, &mut casts, &hunt_allowed, &sees);
                    if let Some(t) = found
                        && t.distance(here) > 1.5
                        && clear(t)
                    {
                        steer = Some((t, Gait::Jog));
                    }
                    let quiet = if found.is_some() {
                        b.clear_since = None;
                        0.0
                    } else {
                        now - *b.clear_since.get_or_insert(now)
                    };
                    let done = quiet >= HUNT_CLEAR_QUIET_S || el >= max;
                    if done {
                        info!("bot: huntclear done after {el:.1} s ({})", if quiet >= HUNT_CLEAR_QUIET_S { "clear" } else { "timeout" });
                        b.clear_since = None;
                    }
                    done
                }
                Step::Mark(ref text) => {
                    info!("bot: mark {text} at ({:.1}, {:.1}, {:.1})", pos.x, pos.y, pos.z);
                    true
                }
                Step::Acoustics { r } => {
                    let ear = pos.0 + Vec3::Y * 0.6;
                    match crate::sfx::acoustics::probe(ear, r, sees) {
                        Some(lines) => {
                            info!("bot: acoustics at ({:.1}, {:.1}, {:.1}):", pos.x, pos.y, pos.z);
                            for l in lines {
                                info!("bot: acoustics {l}");
                            }
                        }
                        None => info!("bot: acoustics off / rooms not loaded / not in the Overland"),
                    }
                    true
                }
                Step::Slot { spell } => {
                    if let (Some(l), Some(out)) = (bot_ui.loadout.as_deref(), bot_ui.loadout_out.as_mut()) {
                        let mut sets = l.sets;
                        let set = (l.active as usize).min(sets.len() - 1);
                        if let Some(last) = sets[set].last_mut() {
                            *last = spell as u8;
                        }
                        info!("bot: slot {} into set {set}", spell.name());
                        out.write(super::combat::LoadoutIntent(shared::combat::SetLoadout { sets, active: l.active }));
                    }
                    true
                }
                Step::OpenInv => {
                    if let Some(inv) = &mut bot_ui.inv {
                        inv.0.push(crate::inventory::InvBotCmd::Open);
                    }
                    true
                }
                Step::VendorList => {
                    if let Some(inv) = &mut bot_ui.inv {
                        inv.0.push(crate::inventory::InvBotCmd::VendorList);
                    }
                    true
                }
                Step::VendorOpen(ref id) => {
                    if let Some(inv) = &mut bot_ui.inv {
                        inv.0.push(crate::inventory::InvBotCmd::VendorOpen(id.clone()));
                    }
                    true
                }
                Step::Buy { ref vendor, ref item } => {
                    if let Some(inv) = &mut bot_ui.inv {
                        inv.0.push(crate::inventory::InvBotCmd::Buy(vendor.clone(), item.clone()));
                    }
                    true
                }
                Step::Sell(ref item) => {
                    if let Some(inv) = &mut bot_ui.inv {
                        inv.0.push(crate::inventory::InvBotCmd::Sell(item.clone()));
                    }
                    true
                }
                Step::Equip(ref item) => {
                    if let Some(inv) = &mut bot_ui.inv {
                        inv.0.push(crate::inventory::InvBotCmd::Equip(item.clone()));
                    }
                    true
                }
                Step::UnequipSlot(slot) => {
                    if let Some(inv) = &mut bot_ui.inv {
                        inv.0.push(crate::inventory::InvBotCmd::Unequip(slot));
                    }
                    true
                }
                Step::UseItem(ref item) => {
                    if let Some(inv) = &mut bot_ui.inv {
                        inv.0.push(crate::inventory::InvBotCmd::UseItem(item.clone()));
                    }
                    true
                }
                Step::HlUi(ref cmd) => {
                    if let Some(inv) = &mut bot_ui.inv {
                        inv.0.push(cmd.clone());
                    }
                    true
                }
                Step::Craft(ref words) => {
                    if let Some(c) = &mut bot_ui.craft {
                        c.0.push(words.clone());
                    }
                    true
                }
                Step::School(ref words) => {
                    if let Some(c) = &mut bot_ui.school {
                        c.0.push(words.clone());
                    }
                    true
                }
                Step::Quest(ref words) => {
                    if let Some(c) = &mut bot_ui.quest {
                        c.0.push(words.clone());
                    }
                    true
                }
                Step::WaitCurfew(stage) => bot_ui.school_view.as_deref().is_none_or(|v| v.curfew.stage >= stage || v.caught_at.is_some_and(|t| t >= real.elapsed_secs() - el)) || el > 240.0,
                Step::WaitHp { below } => me_id.single().ok().and_then(|m| m.2).is_some_and(|v| v.hp < below) || el > 90.0,
                Step::WaitCaught => bot_ui.school_view.as_deref().is_none_or(|v| v.caught_at.is_some_and(|t| t >= real.elapsed_secs() - el)) || el > 240.0,
                Step::FlyKey { secs } => {
                    if let Some(h) = bot_ui.human_slap.as_mut()
                        && !h.0
                    {
                        h.0 = true;
                    }
                    let mine = me_id.single().ok().map(|m| m.0.0);
                    let (done, to, jump) = fly_key(b, now, el, secs, pos.0, mine, bot_ui.flykeys.iter(), &mut shots.names);
                    if let Some(t) = to {
                        steer = Some(t);
                    }
                    if jump && now > b.jump_until + 0.6 {
                        b.jump_until = now + 0.3;
                    }
                    done
                }
            };
            if done {
                b.step = b.step.wrapping_add(1);
                b.step_start = now;
            }
        }
    }
    // School life: the auto student walking to a detention trophy (`school autopolish on`).
    if steer.is_none()
        && let Some(g) = bot_ui.school_hold.as_deref().and_then(|h| h.goto)
    {
        steer = Some((g, Gait::Walk));
    }
    if let Some((t, gait)) = steer {
        let d = t - here;
        if d.length() > 0.3 {
            // Turn toward the target at <= 5 rad/s, run forward.
            let want = f32::atan2(-d.x, -d.y);
            let diff = (want - b.yaw + PI).rem_euclid(2.0 * PI) - PI;
            b.yaw += diff.clamp(-5.0 * dt, 5.0 * dt);
            next.yaw = b.yaw;
            next.move_dir = Vec2::Y;
            next.walk = gait == Gait::Walk;
            next.sprint = gait == Gait::Sprint;
        }
    }
    next.jump = now < b.jump_until;
    // School life: the auto student's Protego drill, and sneaking (walk) after curfew.
    let hold = bot_ui.school_hold.as_deref();
    next.protego = now < b.protego_until || hold.is_some_and(|h| real.elapsed_secs() < h.protego_until);
    if hold.is_some_and(|h| h.sneak) && next.move_dir != Vec2::ZERO {
        next.walk = true;
        next.sprint = false;
    }
    next.dodge = now < b.dodge_until;
    next.broom_presses = b.broom_presses;
    next.mount_presses = b.mount_presses;
    next.mount_kind = b.mount_kind;
    next.descend = now < b.descend_until;
    // Aiming (duel): face the target, keep moving the same way in the world.
    if now < b.aim_until {
        let world = Quat::from_rotation_y(next.yaw) * Vec3::new(next.move_dir.x, 0.0, -next.move_dir.y);
        let local = Quat::from_rotation_y(-b.aim_yaw) * world;
        next.yaw = b.aim_yaw;
        next.move_dir = Vec2::new(local.x, -local.z);
        next.aim = true;
    }
    // Scripted casts (`cast` steps) turn the body like a player's would.
    if real.elapsed_secs() < aim_hold.0 {
        next.aim = true;
    }
    if *input != next {
        next.seq = input.seq.wrapping_add(1);
        *input = next;
    }
}

// ---------------------------------------------------------------------------
// Headless runner
// ---------------------------------------------------------------------------

#[derive(Resource)]
struct HeadlessExit {
    after: Option<f32>,
}

/// `openhl play --connect ... --bot ... --headless`: no window, no GPU, no gpu.lock.
pub fn run_headless(args: crate::play::PlayArgs) -> anyhow::Result<()> {
    let net = args.net.clone().context("--headless needs --connect")?;
    let script = net.bot.clone().context("--headless needs --bot")?;
    let mut app = App::new();
    app.add_plugins((
        // Paced like a 60 fps client.
        MinimalPlugins.set(ScheduleRunnerPlugin::run_loop(Duration::from_secs_f64(1.0 / 60.0))),
        LogPlugin::default(),
        TerminalCtrlCHandlerPlugin,
        TransformPlugin,
        AssetPlugin::default(),
        DiagnosticsPlugin,
        StatesPlugin,
    ));
    // avian's collider cache listens for mesh asset events.
    app.init_asset::<Mesh>();
    app.add_plugins((PhysicsPlugins::default(), MovementPlugin))
        .add_plugins(NetClientPlugin { args: net.clone(), headless: true })
        .add_plugins(BotPlugin::new(&script, &net.name)?)
        // Spell ↔ world interactions: log the replicated object states / ground marks received.
        .add_plugins(crate::worldfx::WorldFxNetLogPlugin)
        // Utility spells: the `lumos` / `revelio` steps and the logged followers / pulses.
        .add_plugins(crate::utility::UtilityNetPlugin)
        // Open-world dungeons: the `dungeon` / `dungeonexit` / `useid` steps and the state logs.
        .add_plugins(crate::dungeons::net::DungeonNetPlugin)
        // NPC schedules & ambient life: log the replicated NPC / staircase state digests.
        .add_plugins(super::npcs::NpcNetLogPlugin)
        // Potions, gathering & beasts: the `craft ...` steps and the logged replies.
        .add_plugins(crate::gathering::GatheringNetPlugin)
        // School life: the `school ...` steps, the auto student and the logged school messages.
        .add_plugins(crate::school::SchoolNetPlugin)
        // Quests: the `quest ...` steps and the logged journal / tracker / notices.
        .add_plugins(crate::quests::QuestNetPlugin)
        .add_plugins(crate::social::SocialNetPlugin)
        // rc81: the shop, Floo, E-use and chat steps a player's screens send (`bot_headless`).
        .add_plugins(super::bot_headless::HeadlessBridgePlugin)
        // M9: bots talk through a virtual mic (`--mic wav:/tone:`) and "hear" through a null sink.
        .add_plugins(crate::voicechat::VoiceChatPlugin { args: args.voice.clone(), headless: true })
        // rc110: HL's rooms and portals as a windowed client hears them (the voice log lines, the
        // `acoustics` step), its doors from the server's.
        .add_systems(Update, (crate::sfx::reverb::drive, headless_acoustics, crate::sfx::acoustics::drive, crate::sfx::acoustics::check_doorways).chain());
    match &args.world {
        Some(w) => {
            let dir = crate::world::stream::resolve_world(w.as_deref())?.context("--world: no world.json found")?;
            let index = WorldIndex::load(&dir).map_err(anyhow::Error::msg)?;
            info!("bot: world collision from {} ({} regions)", dir.display(), index.regions.len());
            // Direct runtime world: tiers / meshes materialised on demand (like the server).
            let src: Option<std::sync::Arc<dyn shared::worldcol::TierSource>> =
                crate::world::direct::world_dir().map(|_| std::sync::Arc::new(DirectTiers) as std::sync::Arc<dyn shared::worldcol::TierSource>);
            app.insert_resource(WorldCollision::with_source(index, CollisionSettings::default(), src))
                .add_plugins(CollisionStreamPlugin)
                // rc92: the Grand Staircase's flying-stair proxies, the server's code and rule, so the
                // bot's prediction stands on the same flights the server does.
                .add_plugins(shared::stairs::StairLoaderPlugin)
                .insert_resource(HeadlessWorld { overland: dir, current: None, task: None })
                .add_systems(Update, headless_world_swap);
            // Wall-contact prediction pass: collide with the server's season (its `SeasonSync`),
            // as a windowed client does. A bot used to keep the default look while the server
            // collided with e.g. the Halloween courtyard: ~30 rollbacks/s against every decoration.
            if headless_season_on() {
                app.add_message::<crate::world::seasons::SetSeason>().add_systems(Update, headless_season.after(headless_world_swap));
            }
            // The server's locked-door blockers: a windowed client mirrors them with its objects
            // module's leaf colliders (`net::doors::locked_door_layers`); a bot has no objects module.
            if headless_doors_on() {
                app.init_resource::<BotDoors>().add_systems(Update, headless_doors);
            }
        }
        None => {
            app.world_mut().spawn((Name::new("Floor"), RigidBody::Static, Collider::half_space(Vec3::Y)));
        }
    }
    // `--character`: a headless bot wears its saved look like a windowed client does (it used to
    // ignore the flag, so every bot was the server's default student; trailer f10 / d5).
    if let Some(name) = args.character.as_deref() {
        let look = crate::appearance::load_character_arg(name)?;
        app.insert_resource(crate::appearance::LocalAppearance(look)).add_systems(Update, crate::appearance::send_appearance);
    }
    app.insert_resource(HeadlessExit { after: args.exit_after }).add_systems(Update, headless_exit);
    match app.run() {
        AppExit::Success => Ok(()),
        AppExit::Error(code) => bail!("headless bot exited with error code {code}"),
    }
}

/// `OPENHL_BOT_SEASON=0`: A/B only, the old headless bot that ignored the server's season and
/// collided with the default look (wall-contact prediction pass).
fn headless_season_on() -> bool {
    !std::env::var("OPENHL_BOT_SEASON").is_ok_and(|v| v == "0")
}

/// The server's season (`SeasonSync` -> `SetSeason`, `net::receive_season`) becomes the bot's
/// collision season (`shared::worldcol::set_active_season`, the windowed client's
/// `world::seasons` rule). On a change the Overland collision is rebuilt, so season-selector parts
/// and `@<season|holiday>` variant regions match what the server simulates.
fn headless_season(
    mut msgs: MessageReader<crate::world::seasons::SetSeason>,
    mut commands: Commands,
    hw: Option<Res<HeadlessWorld>>,
    colliders: Query<Entity, With<shared::worldcol::WorldCollider>>,
    mut applied: Local<Option<(u8, u8)>>,
) {
    let Some(m) = msgs.read().last() else { return };
    let want = (m.season.hl_index() as u8, m.holiday.map_or(0, |h| match h {
        crate::world::seasons::Holiday::Halloween => 1,
        crate::world::seasons::Holiday::Christmas => 2,
    }));
    if *applied == Some(want) {
        return;
    }
    *applied = Some(want);
    shared::worldcol::set_active_season(want.0, want.1);
    let Some(hw) = hw else { return };
    if hw.current.is_some() || hw.task.is_some() {
        // In (or entering) a dungeon: the season applies when the Overland is loaded again.
        info!("bot: collision season now {} (holiday {})", shared::worldcol::season_name(want.0), want.1);
        return;
    }
    match WorldIndex::load(&hw.overland) {
        Ok(index) => {
            let n = colliders.iter().count();
            for e in &colliders {
                commands.entity(e).despawn();
            }
            info!("bot: collision season now {} (holiday {}): Overland collision rebuilt ({n} old colliders dropped)", shared::worldcol::season_name(want.0), want.1);
            let src: Option<std::sync::Arc<dyn shared::worldcol::TierSource>> =
                crate::world::direct::world_dir().map(|_| std::sync::Arc::new(DirectTiers) as std::sync::Arc<dyn shared::worldcol::TierSource>);
            commands.insert_resource(WorldCollision::with_source(index, CollisionSettings::default(), src));
        }
        Err(e) => warn!("bot: collision season now {} (holiday {}), but no collision index in {}: {e}", shared::worldcol::season_name(want.0), want.1, hw.overland.display()),
    }
}

/// `OPENHL_BOT_DOORS=0`: A/B only, the old headless bot without locked-door blockers (it predicted
/// walking through a padlocked door the server held it at: ~25 rollbacks/s while pushing it).
/// Off as well with `OPENHL_DOOR_BLOCKERS=0` (the server then has none either).
fn headless_doors_on() -> bool {
    !std::env::var("OPENHL_BOT_DOORS").is_ok_and(|v| v == "0") && !std::env::var("OPENHL_DOOR_BLOCKERS").is_ok_and(|v| v == "0")
}

/// The server's door rule for loading a region's doors (`server::doors::LOAD_RADIUS`).
const BOT_DOOR_LOAD_RADIUS: f32 = 40.0;

#[derive(Resource, Default)]
struct BotDoors {
    /// Region detail dirs whose doors are read.
    read: std::collections::HashSet<std::path::PathBuf>,
    doors: std::collections::HashMap<String, BotDoor>,
    /// rc110: every door read (id -> position), for the room acoustics.
    all: std::collections::HashMap<String, Vec3>,
}

struct BotDoor {
    leaf: Option<(std::path::PathBuf, Transform)>,
    locked: bool,
    blocker: Option<Entity>,
    /// The leaf has no collision shapes: nothing blocks on the server either.
    shapeless: bool,
}

/// A locked door's leaf collider on a headless bot (the server's `Door blocker`).
#[derive(Component)]
struct BotDoorBlocker;

/// Mirrors `server::doors` for a headless bot: the doors of Overland regions within
/// [`BOT_DOOR_LOAD_RADIUS`] (`shared::worldcol::door_defs`, the server's own parse); a padlocked one
/// blocks with its closed leaf's collider while it is locked (its data, then the replicated
/// `NetLocked`).
fn headless_doors(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut st: ResMut<BotDoors>,
    wc: Option<Res<WorldCollision>>,
    hw: Option<Res<HeadlessWorld>>,
    me: Query<&Position, With<LocalPlayer>>,
    net: Query<(&shared::net::WorldObjectId, &shared::net::NetLocked)>,
) {
    let st = &mut *st;
    for (id, l) in &net {
        if let Some(d) = st.doors.get_mut(&id.0) {
            d.locked = l.0;
        }
    }
    let now = time.elapsed_secs();
    if now >= *next
        && let (Some(wc), Some(hw), Ok(p)) = (wc, hw, me.single())
        && hw.current.is_none()
    {
        *next = now + 1.0;
        for r in &wc.index.regions {
            let (Some(b), Some(dir)) = (r.bounds, &r.detail) else { continue };
            if st.read.contains(dir) || shared::worldcol::aabb_dist(p.0, b) >= BOT_DOOR_LOAD_RADIUS || !dir.join("level.json").is_file() {
                continue;
            }
            st.read.insert(dir.clone());
            let Some(v) = std::fs::read(dir.join("objects.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else { continue };
            for d in shared::worldcol::door_defs(dir, &v) {
                st.all.insert(d.id.clone(), d.pos);
                if d.lock.is_some() {
                    st.doors.entry(d.id).or_insert(BotDoor { leaf: d.leaf, locked: true, blocker: None, shapeless: false });
                }
            }
        }
    }
    for (id, d) in st.doors.iter_mut() {
        match (d.locked && !d.shapeless, d.blocker) {
            (true, None) => {
                let src = DirectTiers;
                if let Some((side, tf)) = &d.leaf
                    && let Some((col, ctf)) = shared::worldcol::mesh_shape_collider(side, *tf, Some(&src))
                {
                    d.blocker = Some(commands.spawn((Name::new(format!("Door blocker {id}")), BotDoorBlocker, RigidBody::Static, col, ctf)).id());
                    info!("bot: door {id} blocks (locked) at ({:.1}, {:.1}, {:.1})", ctf.translation.x, ctf.translation.y, ctf.translation.z);
                } else {
                    d.shapeless = true;
                }
            }
            (false, Some(e)) => {
                commands.entity(e).try_despawn();
                d.blocker = None;
                info!("bot: door {id} unlocked");
            }
            _ => {}
        }
    }
}

/// rc110: a headless bot's room acoustics follow its world and the server's doors: each door read
/// near the bot is as open as the server says (shut until the server has opened it once).
fn headless_acoustics(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    doors: Option<Res<BotDoors>>,
    hw: Option<Res<HeadlessWorld>>,
    net: Query<(&shared::net::WorldObjectId, &shared::net::InteractState)>,
    me: Query<&Position, With<LocalPlayer>>,
    mut room: Local<Option<Option<u32>>>,
) {
    // OPENHL_SFX_LOG: each change of the HL room around the bot's head (a boundary that flickers
    // shows as several changes in a row). rc114: checked every frame, not at the 4 Hz below.
    if crate::sfx::acoustics::log_enabled()
        && let Ok(p) = me.single()
        && let Some(h) = crate::sfx::acoustics::hear(p.0 + Vec3::Y * 0.6, p.0 + Vec3::Y * 0.6)
        && *room != Some(h.listener_room)
    {
        *room = Some(h.listener_room);
        let name = crate::sfx::acoustics::graph().map_or_else(String::new, |g| g.room_name(h.listener_room));
        info!("bot: room -> {name} at ({:.2}, {:.2}, {:.2})", p.0.x, p.0.y, p.0.z);
    }
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.25;
    // rc111: a dungeon uses HL's rooms of its own maps (where it has them).
    crate::sfx::acoustics::set_world(hw.as_ref().and_then(|h| h.current.as_deref()));
    let Some(doors) = doors else { return };
    let open: std::collections::HashMap<&str, bool> = net.iter().map(|(id, s)| (id.0.as_str(), s.open)).collect();
    let key = |id: &str| id.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    crate::sfx::acoustics::set_net_doors(doors.all.iter().map(|(id, p)| (key(id), *p, if open.get(id.as_str()).copied().unwrap_or(false) { 1.0 } else { 0.0 })).collect());
}

/// `--exit-after <s>`: seconds after the bot was placed (gives up 90 s later if it never is).
fn headless_exit(time: Res<Time<Real>>, cfg: Res<HeadlessExit>, status: Res<NetStatus>, mut exit: MessageWriter<AppExit>, mut done: Local<bool>) {
    let Some(after) = cfg.after else { return };
    if *done {
        return;
    }
    let now = time.elapsed_secs();
    match status.placed_at {
        Some(t) if now - t >= after => {
            info!("bot: --exit-after {after} s reached; exiting");
            exit.write(AppExit::Success);
            *done = true;
        }
        None if now > after + 90.0 => {
            error!("bot: never got placed; exiting");
            exit.write(AppExit::error());
            *done = true;
        }
        _ => {}
    }
}

/// Headless bots' collision loader on the direct runtime world.
struct DirectTiers;

/// Gameplay v8: a headless `--world` bot's collision follows its player's world (`PlayerWorld`),
/// as the windowed client's streamer does (`crate::dungeons::travel`). Before, a bot sent into a
/// dungeon kept predicting on the Overland's colliders at the same coordinates (the castle around
/// the origin) while the server stood it on the dungeon's floor: a rollback nearly every tick
/// (gameplay v7's m08 "creatures pressing" ~150 per 5 s, which also showed before any creature
/// was in view).
#[derive(Resource)]
struct HeadlessWorld {
    overland: std::path::PathBuf,
    /// The dungeon key whose collision is loaded (None: the Overland's).
    current: Option<String>,
    task: Option<(Option<String>, bevy::tasks::Task<anyhow::Result<(std::path::PathBuf, Vec<(Collider, Transform)>)>>)>,
}

/// A dungeon's static colliders on a headless bot (the server's own `dungeon/detail` tier build,
/// `server::dungeons::start_build`: a separate world's one region has no streaming bounds, so
/// `WorldCollision` never loads it). Tagged `WorldCollider` so the next swap drops them.
const DUNGEON_COLLIDER: usize = usize::MAX;

fn headless_world_swap(
    mut commands: Commands,
    mut hw: ResMut<HeadlessWorld>,
    me: Query<&shared::net::PlayerWorld, With<LocalPlayer>>,
    colliders: Query<Entity, With<shared::worldcol::WorldCollider>>,
) {
    let want = match me.single() {
        Ok(shared::net::PlayerWorld::Dungeon(k)) => Some(k.clone()),
        Ok(shared::net::PlayerWorld::Overland) => None,
        Err(_) => return,
    };
    if let Some((target, task)) = hw.task.as_mut() {
        let Some(r) = bevy::tasks::block_on(bevy::tasks::futures_lite::future::poll_once(task)) else { return };
        let target = target.clone();
        hw.task = None;
        let (dir, dungeon_cols) = match r {
            Ok(d) => d,
            Err(e) => {
                warn!("bot: can't open {target:?}'s world for collision: {e:#}");
                hw.current = target;
                return;
            }
        };
        match WorldIndex::load(&dir) {
            Ok(index) => {
                let n = colliders.iter().count();
                for e in &colliders {
                    commands.entity(e).despawn();
                }
                info!("bot: world collision now {} ({} regions, {} dungeon colliders; {n} old colliders dropped)", dir.display(), index.regions.len(), dungeon_cols.len());
                for (c, tf) in dungeon_cols {
                    commands.spawn((shared::worldcol::WorldCollider(DUNGEON_COLLIDER), RigidBody::Static, c, Position(tf.translation), Rotation(tf.rotation), tf));
                }
                let src: Option<std::sync::Arc<dyn shared::worldcol::TierSource>> = Some(std::sync::Arc::new(DirectTiers));
                commands.insert_resource(WorldCollision::with_source(index, CollisionSettings::default(), src));
            }
            Err(e) => warn!("bot: no collision index in {}: {e}", dir.display()),
        }
        hw.current = target;
        return;
    }
    if want == hw.current {
        return;
    }
    let overland = hw.overland.clone();
    let task = bevy::tasks::AsyncComputeTaskPool::get().spawn({
        let want = want.clone();
        async move {
            match want {
                Some(k) => {
                    let dir = crate::world::direct::enter_dungeon(&k)?;
                    let tier = dir.join("regions").join("dungeon").join("detail");
                    crate::world::direct::ensure(&tier)?;
                    let (cols, _) = shared::worldcol::build_tier_colliders_from(&tier, &mut shared::worldcol::MeshCache::default(), Some(&DirectTiers)).map_err(anyhow::Error::msg)?;
                    Ok((dir, cols))
                }
                None => {
                    crate::world::direct::leave_dungeon();
                    Ok((overland, vec![]))
                }
            }
        }
    });
    hw.task = Some((want, task));
}

#[cfg(test)]
mod headless_world_tests {
    use super::*;

    /// `headless_season` initialises in a World and applies a `SetSeason` (no world loaded: the
    /// collision season only; restored after, it is process-wide).
    #[test]
    fn headless_season_initialises() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_message::<crate::world::seasons::SetSeason>().add_systems(Update, headless_season);
        app.update();
        app.world_mut().write_message(crate::world::seasons::SetSeason::from_sync(shared::net::SeasonSync { season: 1, holiday: 1 }));
        app.update();
        assert_eq!(shared::worldcol::collision_season(), "fall");
        shared::worldcol::set_active_season(0, 0);
    }

    /// `headless_doors` initialises in a World (no world, no player: nothing to do).
    #[test]
    fn headless_doors_initialises() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<BotDoors>().add_systems(Update, headless_doors);
        app.update();
        app.update();
        assert!(app.world().resource::<BotDoors>().doors.is_empty());
    }

    /// `headless_world_swap` initialises and runs (no player yet: nothing to do) in a World.
    #[test]
    fn headless_world_swap_initialises() {
        let mut w = World::new();
        w.insert_resource(HeadlessWorld { overland: std::path::PathBuf::new(), current: None, task: None });
        let mut sched = Schedule::default();
        sched.add_systems(headless_world_swap);
        sched.run(&mut w);
        assert!(w.resource::<HeadlessWorld>().task.is_none());
    }
}

impl shared::worldcol::TierSource for DirectTiers {
    fn ensure_tier(&self, dir: &std::path::Path) -> Result<(), String> {
        crate::world::direct::ensure(dir).map_err(|e| format!("{e:#}"))
    }
    fn ensure_mesh(&self, path: &std::path::Path) -> Result<(), String> {
        crate::world::direct::ensure_mesh_file(path).map_err(|e| format!("{e:#}"))
    }
}
#[cfg(test)]
mod strafe_tests {
    use super::*;

    #[test]
    fn duel_consent_and_formal_duel_steps_parse() {
        // RC60: `duel <name> ...` / `duel accept` / `duel club` reach the formal-duel command, not PvP consent.
        let path = std::env::temp_dir().join(format!("openhl_duelsteps_{}.txt", std::process::id()));
        std::fs::write(&path, "duel
duel off
duel Bob 3 20g
duel accept
duel club
").unwrap();
        let s = parse_script(path.to_str().unwrap());
        let _ = std::fs::remove_file(&path);
        match s.unwrap() {
            Script::Steps(v) => {
                assert!(matches!(v[0], Step::Duel(true)));
                assert!(matches!(v[1], Step::Duel(false)));
                for st in &v[2..5] {
                    assert!(matches!(st, Step::Wardrobe(w) if w[0] == "duel"));
                }
            }
            _ => panic!("steps"),
        }
    }

    /// UI-fix pass: `castat <spell> player` and `strafe <left|right> <secs> [gait]` parse; `castat`
    /// with a point still means the point.
    #[test]
    fn strafe_and_castat_player_parse() {
        let path = std::env::temp_dir().join(format!("openhl_strafe_{}.txt", std::process::id()));
        std::fs::write(&path, "strafe right 0.5
strafe left 0.4 walk
castat basic player
castat basic 0 1 -8
").unwrap();
        let s = parse_script(path.to_str().unwrap());
        let _ = std::fs::remove_file(&path);
        match s.unwrap() {
            Script::Steps(v) => {
                assert!(matches!(v[0], Step::Strafe { right: true, gait: Gait::Jog, .. }));
                assert!(matches!(v[1], Step::Strafe { right: false, gait: Gait::Walk, .. }));
                assert!(matches!(v[2], Step::CastAtPlayer { spell: Spell::BasicCast }));
                assert!(matches!(v[3], Step::CastAt { spell: Spell::BasicCast, z, .. } if z == -8.0));
            }
            other => panic!("{other:?}"),
        }
        let path = std::env::temp_dir().join(format!("openhl_strafe_bad_{}.txt", std::process::id()));
        std::fs::write(&path, "strafe up 1
").unwrap();
        assert!(parse_script(path.to_str().unwrap()).is_err());
        let _ = std::fs::remove_file(&path);
    }

    /// A standing player 8 m off: the aim point is their chest (no lead), which a bolt fired from
    /// the bot's chest towards it meets (the RC59 `castat` world point was ~740 m off).
    #[test]
    fn castat_player_aims_at_a_standing_chest() {
        let me = Vec3::new(0.0, 1.0, 8.0);
        let chest = Vec3::new(0.0, 1.35, 0.0);
        assert!(lead_point(Spell::BasicCast, me, chest, Vec3::ZERO).distance(chest) < 1e-4);
    }
}

#[cfg(test)]
mod tail_tests {
    use super::*;

    /// rc82: the player-paced hunt brain opens with Levioso and Stupefy, then chains four Basic Casts inside
    /// HL's 1 s combo window (the 4th is the finisher) and pauses; a Year without Levioso casts Basic Casts.
    #[test]
    fn player_hunt_chains_to_the_finisher() {
        let mut app = bevy::prelude::App::new();
        bevy::prelude::Plugin::build(&BotPlugin::new("hunt", "t").unwrap(), &mut app);
        let mut b = app.world_mut().remove_resource::<Bot>().unwrap();
        let year1 = |s: Spell| matches!(s, Spell::BasicCast | Spell::Levioso | Spell::Stupefy);
        let (mut t, mut seq, mut gaps) = (0.0, vec![], vec![]);
        for _ in 0..7 {
            seq.push(player_pick(&mut b, t, &year1));
            gaps.push(b.next_cast - t);
            t = b.next_cast;
        }
        use Spell::{BasicCast as B, Levioso as L, Stupefy as S};
        assert_eq!(seq, vec![L, S, B, B, B, B, B]);
        assert!(gaps[..5].iter().all(|g| *g < shared::combat::COMBO_RESET_SECS[0]) && gaps[5] > gaps[4], "{gaps:?}");
        b.chain = 0;
        assert_eq!(player_pick(&mut b, 100.0, &|s| s == Spell::BasicCast), B);
    }

    /// rc109 (test tooling): `huntclear` / `mark` parse, and `OPENHL_BOT_HUNT_SPELLS`' spells open a chain on
    /// their own cooldowns after Levioso / Stupefy (a spell outside the sets is never picked).
    #[test]
    fn hunt_extra_spells_open_chains() {
        let path = std::env::temp_dir().join(format!("openhl_huntclear_{}.txt", std::process::id()));
        std::fs::write(&path, "huntclear 240\nmark camp 1 done\n").unwrap();
        match parse_script(path.to_str().unwrap()) {
            Ok(Script::Steps(v)) => {
                assert!(matches!(v[0], Step::HuntClear { max } if max == 240.0));
                assert!(matches!(&v[1], Step::Mark(t) if t == "camp 1 done"));
            }
            _ => panic!("huntclear / mark parse"),
        }
        let _ = std::fs::remove_file(&path);
        let mut app = bevy::prelude::App::new();
        bevy::prelude::Plugin::build(&BotPlugin::new("hunt", "t").unwrap(), &mut app);
        let mut b = app.world_mut().remove_resource::<Bot>().unwrap();
        b.hunt_extra = vec![(Spell::Confringo, 0.0), (Spell::Diffindo, 0.0)];
        let sets = |s: Spell| matches!(s, Spell::BasicCast | Spell::Levioso | Spell::Stupefy | Spell::Confringo);
        let mut t = 0.0;
        let mut seq = vec![];
        for _ in 0..12 {
            seq.push(player_pick(&mut b, t, &sets));
            t = b.next_cast;
        }
        use Spell::{BasicCast as B, Confringo as C, Levioso as L, Stupefy as S};
        assert_eq!(&seq[..3], &[L, S, C]);
        assert!(!seq.contains(&Spell::Diffindo), "not in the sets: {seq:?}");
        assert_eq!(seq[3], B, "{seq:?}");
        assert!(b.hunt_extra[0].1 >= Spell::Confringo.def().cooldown, "Confringo waits for its cooldown");
    }

    /// rc81 `tail <file>`: parses, and reads only whole lines appended since the last read.
    #[test]
    fn tail_reads_whole_new_lines() {
        let dir = std::env::temp_dir().join(format!("openhl_tail_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ctl = dir.join("ctl.txt");
        std::fs::write(&ctl, "idle 1\nbuy AlbieWeekes ITEM_BroomWindWisp\nsell Spi").unwrap();
        let path = ctl.to_str().unwrap();
        let (lines, at) = tail_lines(path, 0);
        assert_eq!(lines, vec!["idle 1".to_owned(), "buy AlbieWeekes ITEM_BroomWindWisp".to_owned()]);
        assert!(parse_steps(path, &lines.join("\n")).is_ok_and(|v| v.len() == 2));
        assert_eq!(tail_lines(path, at).0, Vec::<String>::new(), "the partial line waits");
        std::fs::write(&ctl, "idle 1\nbuy AlbieWeekes ITEM_BroomWindWisp\nsell Spider_Fang\n").unwrap();
        assert_eq!(tail_lines(path, at).0, vec!["sell Spider_Fang".to_owned()]);
        let script = dir.join("s.txt");
        std::fs::write(&script, format!("tail {path}\n")).unwrap();
        assert!(matches!(parse_script(script.to_str().unwrap()), Ok(Script::Steps(v)) if matches!(&v[0], Step::Tail(p) if p == path)));
        let _ = std::fs::remove_file(&ctl);
        let _ = std::fs::remove_file(&script);
        let _ = std::fs::remove_dir(&dir);
    }
}

#[cfg(test)]
mod castenemy_tests {
    use super::*;

    /// `castenemy <spell>` parses (rc37fix close-up Levioso / Accio checks) and the
    /// enemy-aim system initialises in a World.
    #[test]
    fn castenemy_parses_and_aim_initialises() {
        let path = std::env::temp_dir().join(format!("openhl_castenemy_{}.txt", std::process::id()));
        std::fs::write(&path, "castenemy levioso\ncastenemy accio\nslot imperio\n").unwrap();
        let s = parse_script(path.to_str().unwrap());
        let _ = std::fs::remove_file(&path);
        match s.unwrap() {
            Script::Steps(v) => {
                assert!(matches!(v[0], Step::CastEnemy { spell: Spell::Levioso }));
                assert!(matches!(v[1], Step::CastEnemy { spell: Spell::Accio }));
                assert!(matches!(v[2], Step::Slot { spell: Spell::Imperio }));
            }
            other => panic!("{other:?}"),
        }
        fn probe(enemies: Query<(&RemoteView, &CombatState, &shared::enemy::Creature, &shared::enemy::CreatureState, Option<&PlayerId>)>) {
            assert!(nearest_enemy_aim(Vec3::ZERO, &enemies, 0.0).is_none());
        }
        let mut w = World::new();
        let mut sched = Schedule::default();
        sched.add_systems(probe);
        sched.run(&mut w);
    }
}

#[cfg(test)]
mod sit_tests {
    use super::*;

    /// `sit` parses to the seat-seeking step; seats are picked from seated-task station markers
    /// only, nearest first, one stand point per station in front of its nearest place; the bot
    /// system initialises (B0001) with the new seat parameters.
    #[test]
    fn sit_step_picks_seats_and_initialises() {
        let path = std::env::temp_dir().join(format!("openhl_sit_{}.txt", std::process::id()));
        std::fs::write(&path, "sit
stand
").unwrap();
        let s = parse_script(path.to_str().unwrap());
        let _ = std::fs::remove_file(&path);
        match s.unwrap() {
            Script::Steps(v) => {
                assert!(matches!(v[0], Step::SitSeat));
                assert!(matches!(v[1], Step::Social(shared::social::SocialRequest::Stand)));
            }
            other => panic!("{other:?}"),
        }
        let id = [0.0, 0.0, 0.0, 1.0];
        let m = |id_: &str, class: &str, x: f32, z: f32, y: f32| serde_json::json!({"id": id_, "class": class, "kind": "station", "slots": 2, "t": [x, y, z, id[0], id[1], id[2], id[3]]});
        let markers = vec![
            m("far", "BP_Station_Bench_2p_C", 20.0, 0.0, 0.0),
            m("talk", "BP_Station_Convo_2p_C", 1.0, 0.0, 0.0),
            m("near", "BP_Station_Bench_2p_C", 4.0, 0.0, 0.0),
            m("near", "BP_Station_Bench_2p_C", 4.0, 0.0, 0.0),
            m("upstairs", "BP_Station_Bench_2p_C", 2.0, 0.0, 5.0),
            m("out", "BP_Station_Bench_2p_C", 45.0, 0.0, 0.0),
        ];
        let got = seat_stands(markers.iter(), Vec3::ZERO);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].0 < got[1].0);
        // In front of the bench (its forward is +X here), 0.55 m out.
        assert!((got[0].1.x - 4.55).abs() < 1e-3, "{got:?}");
        assert!((got[1].1.x - 20.55).abs() < 1e-3, "{got:?}");
        let mut w = World::new();
        let mut sched = Schedule::default();
        sched.add_systems(drive_bot);
        sched.initialize(&mut w).expect("drive_bot initialises");
        let mut sched = Schedule::default();
        sched.add_systems(bot_wardrobe);
        sched.initialize(&mut w).expect("bot_wardrobe initialises");
    }
}

#[cfg(test)]
mod pvp_aim_tests {
    use super::*;

    /// Where the server's sweep meets a body that kept moving at `vel` for the wind-up plus the
    /// flight of a bolt aimed at `at` from `me`: the miss distance (m) at that moment.
    fn miss(spell: Spell, me: Vec3, chest: Vec3, vel: Vec3, at: Vec3) -> f32 {
        let Delivery::Projectile { speed, .. } = spell.def().delivery else { unreachable!() };
        let dir = (at - me).normalize();
        let t = shared::combat::fire_delay(spell, 1) + chest.distance(me) / speed;
        let body = chest + vel * t;
        let along = (body - me).dot(dir);
        (body - (me + dir * along)).length()
    }

    /// A duellist jogging sideways at 4.5 m/s, 10 m away: the flight-only lead (RC57) leaves the
    /// bolt more than a body's width off; the wind-up lead meets it (within a few cm).
    #[test]
    fn lead_covers_the_windup() {
        let (me, chest, vel) = (Vec3::ZERO, Vec3::new(0.0, 0.35, -10.0), Vec3::new(4.5, 0.0, 0.0));
        for spell in [Spell::BasicCast, Spell::Stupefy, Spell::Diffindo, Spell::Confringo] {
            let Delivery::Projectile { speed, .. } = spell.def().delivery else { unreachable!() };
            let old = chest + vel * (chest.distance(me) / speed).min(0.6);
            let new = lead_point(spell, me, chest, vel);
            let (m_old, m_new) = (miss(spell, me, chest, vel, old), miss(spell, me, chest, vel, new));
            assert!(m_old > 0.7, "{spell:?}: the flight-only lead misses ({m_old:.2} m)");
            assert!(m_new < 0.15, "{spell:?}: the wind-up lead hits ({m_new:.2} m)");
        }
    }
}

#[cfg(test)]
mod wander_tests {
    use bevy::{asset::AssetPlugin, ecs::system::SystemState, transform::TransformPlugin};

    use super::*;

    /// rc120: a bot standing with a wall 0.37 m from its centre (inside the 0.4 m probe, outside
    /// the 0.35 m body) can still wander away from the wall; walking into it stays blocked. Before,
    /// every cast started inside the wall and hit, so random-walk found no point and stood still.
    #[test]
    fn wander_probe_leaves_a_wall_it_touches() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, TransformPlugin, AssetPlugin::default(), PhysicsPlugins::default())).init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        // Wall face at x = 0.37.
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(1.0, 4.0, 10.0), Transform::from_xyz(0.87, 1.0, 0.0)));
        let me = app.world_mut().spawn_empty().id();
        for _ in 0..3 {
            app.update();
        }
        let from = Vec3::new(0.0, 1.0, 0.0);
        let mut state = SystemState::<SpatialQuery>::new(app.world_mut());
        let spatial = state.get(app.world()).unwrap();
        // The old probe: inside the wall at the origin, so even the way out was "blocked".
        let away = Dir3::NEG_X;
        let old = spatial.cast_shape(&Collider::sphere(0.4), from, Quat::IDENTITY, away, &ShapeCastConfig::from_max_distance(5.5), &SpatialQueryFilter::from_excluded_entities([me]));
        assert!(old.is_some(), "the scene reproduces the stall (the start overlaps the wall)");
        assert!(path_clear(&spatial, me, from, Vec2::new(-5.0, 0.0)), "away from the wall is clear");
        assert!(path_clear(&spatial, me, from, Vec2::new(0.0, 5.0).normalize() * 5.0 + Vec2::new(-0.5, 0.0)), "along and off the wall is clear");
        assert!(!path_clear(&spatial, me, from, Vec2::new(5.0, 0.0)), "into the wall is blocked");
    }

    /// rc171-play: `flykey` parses; it runs into a waiting key (jumping when it hovers overhead), follows its own
    /// claimed key, makes for the keyhole at the cabinet, and ends on the catch.
    #[test]
    fn flykey_step_chases_follows_and_ends_on_the_catch() {
        use shared::flykeys::{Difficulty, FlyingKey, KeyPhase, Opened};
        assert!(matches!(parse_steps("t", "flykey 90").unwrap()[0], Step::FlyKey { secs } if secs == 90.0));
        assert!(matches!(parse_steps("t", "flykey").unwrap()[0], Step::FlyKey { secs } if secs == 240.0));
        let mut app = bevy::prelude::App::new();
        bevy::prelude::Plugin::build(&BotPlugin::new("hunt", "t").unwrap(), &mut app);
        let mut b = app.world_mut().remove_resource::<Bot>().unwrap();
        let key = |phase, claimer, pos| FlyingKey {
            cabinet: "c".into(),
            key: "k".into(),
            phase,
            pos,
            claimer,
            t: 0.0,
            splats: 0,
            opened: Opened::No,
            difficulty: Difficulty::Medium,
            anchor: Vec3::new(30.0, 1.0, 0.0),
            axis: Vec3::Z,
        };
        fn fly_key_t<'a>(b: &mut Bot, now: f32, el: f32, secs: f32, body: Vec3, mine: Option<u64>, keys: impl Iterator<Item = &'a FlyingKey>) -> (bool, Option<(Vec2, Gait)>, bool) {
            fly_key(b, now, el, secs, body, mine, keys, &mut vec![])
        }
        let body = Vec3::new(0.0, 1.0, 0.0);
        let idle = key(KeyPhase::Idle, 0, Vec3::new(10.0, 2.0, 0.0));
        let (done, to, jump) = fly_key_t(&mut b, 0.0, 0.0, 240.0, body, Some(7), [&idle].into_iter());
        assert!(!done && !jump && to.is_some_and(|t| t.0 == Vec2::new(10.0, 0.0)), "runs at the waiting key");
        let over = key(KeyPhase::Idle, 0, Vec3::new(0.5, 3.5, 0.0));
        assert!(fly_key_t(&mut b, 1.0, 1.0, 240.0, body, Some(7), [&over].into_iter()).2, "jumps for a key overhead");
        let fleeing = key(KeyPhase::Fleeing, 7, Vec3::new(12.0, 3.0, 4.0));
        let (_, to, _) = fly_key_t(&mut b, 2.0, 2.0, 240.0, body, Some(7), [&fleeing].into_iter());
        assert_eq!(to.map(|t| t.0), Some(Vec2::new(12.0, 4.0)), "follows its key");
        let slap = key(KeyPhase::Slap, 7, Vec3::new(30.0, 1.0, 0.0));
        let (_, to, _) = fly_key_t(&mut b, 9.0, 9.0, 240.0, body, Some(7), [&slap].into_iter());
        assert_eq!(to.map(|t| t.0), Some(Vec2::new(30.0, 0.0)), "to the keyhole");
        let open = key(KeyPhase::Open, 7, Vec3::new(30.0, 1.0, 0.0));
        assert!(fly_key_t(&mut b, 12.0, 12.0, 240.0, body, Some(7), [&open].into_iter()).0, "caught");
        assert!(b.fk.is_none());
        assert!(!fly_key_t(&mut b, 13.0, 0.0, 240.0, body, Some(7), [&open].into_iter()).0, "a cabinet caught before this step is not a catch");
        let other = key(KeyPhase::Fleeing, 8, Vec3::new(5.0, 1.0, 0.0));
        assert!(fly_key_t(&mut b, 20.0, 241.0, 240.0, body, Some(7), [&other].into_iter()).0, "gives up after its time");
    }
}
