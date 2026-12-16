//! The launcher's screens (folder -> login -> character -> play/settings), drawn with HL's
//! own UI (`crate::ui_theme`) once it has loaded. One `redraw` system rebuilds the panel's
//! content when [`LauncherState::dirty`] is set (the same dirty-flag pattern as the
//! character creator's panel); the backdrop, logo and progress bar around it are built once
//! by `frontend` so their animations run continuously.
//!
//! Actions that leave the launcher (open the creator, start playing) are left in
//! [`LauncherState::request`] for `frontend` to carry out.

// Bevy systems / UI builders take many parameters.
#![allow(clippy::too_many_arguments)]

use std::path::PathBuf;

use bevy::{
    asset::AssetMetaCheck,
    input::keyboard::{Key, KeyboardInput},
    prelude::*,
};

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, mpsc},
};

use shared::{
    account::{CharacterEntry, CharacterList, ImportResult},
    appearance::Appearance,
};

use super::{
    Screen, TestMode,
    flow::{Do, Goal, Phase},
};
use crate::{
    net::account::AccountSession,
    ui_theme::{self, FontRole, UiTheme},
};

/// Most characters taken from a server's list (accounts have at most 5 slots).
const MAX_LISTED_CHARACTERS: usize = 16;

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum Focus {
    #[default]
    None,
    FolderPath,
    Login,
    Server,
    /// Character select's Rename popup: the new name.
    Rename,
    /// The server browser's search and Direct connect fields; Friends' Add field.
    Search,
    Direct,
    AddFriend,
    /// The Report dialog's details.
    ReportDetails,
}

/// M8: the logged-in account and its server-side characters (the launcher's character list
/// while logged in; local `characters/*.ron` are only the import source / creator cache).
pub(super) struct AccountState {
    pub session: Arc<AccountSession>,
    pub looks: HashMap<String, Appearance>,
    /// Local characters offered for the one-time import (empty = no offer).
    pub import_offer: Vec<String>,
    /// Character slots in total (2 free + membership) and how many of those a membership unlocked.
    pub slots: u8,
    pub membership: u8,
}

/// A server-list action waiting for the player's confirmation (HL's generic popup).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ServerConfirm {
    pub kind: ServerConfirmKind,
    /// The server (`host:port`) and its shown name.
    pub addr: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ServerConfirmKind {
    /// Forget the pinned certificate and trust the one the server presents now (its fingerprint).
    Forget { got: Option<String> },
    /// Take the server off the list.
    Remove,
}

impl ServerConfirm {
    /// The popup's title and body.
    pub fn text(&self) -> (&'static str, String) {
        match &self.kind {
            ServerConfirmKind::Forget { got } => (
                "TRUST THE NEW CERTIFICATE?",
                format!(
                    "{} ({}) now presents a different certificate than the one you trusted before. Hosts change it when they reset or move their server; it can also mean someone is intercepting the connection.{}\n\nOnly continue if you trust the host.",
                    self.name,
                    self.addr,
                    got.as_ref().map_or(String::new(), |g| format!("\n\nNew certificate: {g}\nAsk the host whether their server printed this at start-up."))
                ),
            ),
            ServerConfirmKind::Remove => ("REMOVE SERVER?", format!("Take {} ({}) off your server list? Add its address again to bring it back.", self.name, self.addr)),
        }
    }

    pub fn confirm_label(&self) -> &'static str {
        match self.kind {
            ServerConfirmKind::Forget { .. } => "Forget and re-trust",
            ServerConfirmKind::Remove => "Remove",
        }
    }
}

/// What a background account call finished with.
pub(super) enum JobDone {
    LoggedIn(Arc<AccountSession>, CharacterList),
    /// The sign-in was refused before anything was sent: the server's certificate is not the
    /// pinned one. (server, new fingerprint, the sentence to show)
    CertChanged(String, String, String),
    Characters(CharacterList),
    /// Character select's Rename succeeded: (old name, new name, the account's list).
    Renamed(String, String, CharacterList),
    Imported(ImportResult, CharacterList),
    Failed(String),
    /// v3: the server takes OpenHL sign-in and no OpenHL account is signed in here.
    NeedSignIn,
    /// v3: the server doesn't take OpenHL sign-in (`net::account::SignIn::NotOpenHl`).
    NotOpenHl,
    /// The OpenHL account is signed in (`net::openhl::current`).
    OpenHlReady,
    /// A browser sign-in was started (`net::openhl::begin`): the page to open.
    BrowserOpened(String),
    /// The release's setup was downloaded and checked: run it (`launcher::update`).
    SetupReady(std::path::PathBuf),
    /// It could not be downloaded or checked: the release page instead.
    SetupFailed(String, String),
}

impl JobDone {
    /// A failed account call: its sentence on screen; offered as an error report when it is our bug
    /// (`release::autoreport::account_failed`: not a refused sign-in, no network or a full server).
    fn account(e: shared::account::AccountError) -> JobDone {
        crate::release::autoreport::account_failed("account", &e);
        JobDone::Failed(e.to_string())
    }

    /// A failed OpenHL-service call (a server error is reported; the rest is the player's situation).
    fn service(e: crate::net::openhl::ServiceError) -> JobDone {
        crate::release::autoreport::account_failed("OpenHL service", &e.clone().into_account());
        JobDone::Failed(e.sentence())
    }
}

/// What a server without OpenHL sign-in says when joined (not this PC's own).
pub(super) const NOT_OPENHL: &str = "this server doesn't take OpenHL sign-in";

/// What continues once the OpenHL account is signed in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Resume {
    /// PLAY's flow (that realm only, if any).
    Flow { goal: Goal, only: Option<String> },
    /// A server's Join.
    Join(String),
}

/// v3: the server the account screen signs in for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AccountTarget {
    pub addr: String,
    pub name: String,
    /// A realm: signing in goes through PLAY's flow (it may need waking first).
    pub realm: bool,
}

/// Something only `frontend` can do (it owns the game side of the app).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Request {
    /// Open the character creator (`load` = edit that saved character).
    Creator { name: Option<String>, load: Option<String> },
    Play,
    Quit,
}

#[derive(Resource)]
pub(super) struct LauncherState {
    pub screen: Screen,
    pub dirty: bool,
    pub settings: super::Settings,
    pub login_name: String,
    pub folder_typed: String,
    pub focus: Focus,
    pub characters: Vec<String>,
    pub char_sel: usize,
    /// The selection changed: `frontend` loads it as the local look (builds in the background).
    pub look_dirty: bool,
    pub online: bool,
    pub status: String,
    pub request: Option<Request>,
    /// Folder app only: a folder was validated and saved — relaunch into the real launcher.
    pub relaunch: bool,
    /// Background prep failed (shown on every screen; Retry restarts it).
    pub prep_error: Option<String>,
    pub retry_prep: bool,
    /// Settings changed that the running game applies live (`frontend::apply_settings`).
    pub settings_dirty: bool,
    /// Settings > Error reports (`<home>/error-reports.json`, shared with the installer).
    pub error_reports: bugreport::Consent,
    /// The main menu's "Update available" (`launcher::update`), and this launch's background check.
    pub update: super::update::Notice,
    pub update_check: Option<Arc<Mutex<Option<super::update::Release>>>>,
    /// Server content packs: the step between Play and the loading screen, and its prompt.
    pub pack_gate: crate::packs::Gate,
    pub pack_prompt: Option<crate::packs::Prompt>,
    pub test: Option<TestMode>,
    pub account: Option<AccountState>,
    /// A running account call (login, character list, import, upload).
    pub job: Option<Mutex<mpsc::Receiver<JobDone>>>,
    /// Character to select once the account list next arrives (the one the creator just saved).
    pub pending_select: Option<String>,
    /// Delete was pressed once: the next press confirms.
    pub confirm_delete: bool,
    /// Character select's Rename popup is open (with the name being typed); a failed rename
    /// keeps it open with the server's reason.
    pub renaming: bool,
    pub rename_typed: String,
    pub servers: super::servers::ServersState,
    /// A server-list action (Forget certificate / Remove server) waiting for confirmation.
    pub server_confirm: Option<ServerConfirm>,
    /// The shell (docs/design/launcher.md "Launcher shell"): Friends, the Settings page, a key
    /// capture, voice / key changes for `shell::tick`, and snapshots of those resources to draw.
    pub friends: super::friends::FriendsState,
    pub settings_tab: super::shell::SettingsTab,
    pub capture: Option<super::shell::Capture>,
    pub ops: Vec<super::shell::ShellOp>,
    pub voice_view: Option<crate::voicechat::VoicePrefs>,
    pub binds_view: crate::bindings::Bindings,
    pub hw_view: Option<super::shell::HwView>,
    /// HL screens (`(screen, confirm)`) whose widgets have been ready for at least a frame: the
    /// fonts HL's widgets bring arrive with them, and bevy_text only registers a new font asset
    /// in `PostUpdate` (unordered against UI text measure), so text spawned in the frame its font
    /// arrives can lay out empty (testqueue frontend-1: blank slot names / button labels).
    pub hl_settled: Vec<(Screen, bool, u8)>,
    /// The current screen is drawn themed while HL's widgets for it load; [`hl_watch`] redraws
    /// it once they're in (never a rebuild per frame meanwhile).
    pub hl_waiting: bool,
    /// Panel rebuilds so far (a check that the menus aren't rebuilt per frame).
    pub redraws: u32,
    /// Frames since the panel was last rebuilt (the `--launcher-test` shots wait on it).
    pub frames_since_redraw: u32,
    /// RC66: the v3 launcher (main menu, one-press PLAY; `OPENHL_LAUNCHER_V2=1`: false).
    pub v3: bool,
    /// RC66: the one-press PLAY ([`super::flow`]) and its clock.
    pub flow: super::flow::Flow,
    pub clock: std::time::Instant,
    /// v3: what the account screen signs in for (`None`: the first realm with room).
    pub account_target: Option<AccountTarget>,
    /// v3: the quick default look for an account without characters (the catalog's preset, set by `frontend`).
    pub default_look: Option<Appearance>,
    /// v3: a server's Join waiting on its sign-in.
    pub join_after: Option<String>,
    /// v3: the PLAY phase last drawn (a change redraws; the countdown updates in place).
    pub drawn_phase: String,
    /// v3: where a sign-in-only flow lands when it is done (Character: the account's characters).
    pub after_ready: Option<Screen>,
    /// RC83: the Hogwarts Legacy folder in use (Settings' Game folder), and a new one waiting for a restart.
    pub game_root: Option<PathBuf>,
    pub restart_needed: bool,
    /// What continues after the OpenHL sign-in.
    pub resume: Option<Resume>,
}

impl LauncherState {
    pub fn new(screen: Screen, settings: super::Settings, test: Option<TestMode>) -> Self {
        let mut st = Self::build(screen, settings, test);
        st.servers.this_pc_last = st.v3;
        st
    }

    fn build(screen: Screen, settings: super::Settings, test: Option<TestMode>) -> Self {
        let characters = crate::appearance::list_characters();
        let want = std::env::var(super::SELECT_CHAR_ENV).ok().or_else(|| settings.last_character.clone()).and_then(|n| crate::appearance::checked_name(&n, "launcher: the remembered character"));
        let char_sel = want.and_then(|n| characters.iter().position(|c| *c == n)).unwrap_or(0);
        let v3 = super::v3();
        // The OpenHL account remembered on this PC (no network here; renewed in the background).
        if test.is_none()
            && !cfg!(test)
            && crate::net::openhl::current().is_none()
            && let Some(base) = super::realms::url(settings.realms_url.as_deref())
            && let Some(a) = crate::net::openhl::CentralAccount::load(&base)
        {
            bevy::log::info!("launcher: signed in to OpenHL as \"{}\"", a.username());
            crate::net::openhl::set_current(Some(a.clone()));
            std::thread::spawn(move || {
                if let Err(e) = a.refresh() {
                    bevy::log::warn!("launcher: renewing the OpenHL sign-in: {}", e.code);
                }
            });
        }
        LauncherState {
            screen,
            dirty: true,
            account: None,
            job: None,
            pending_select: None,
            confirm_delete: false,
            renaming: false,
            rename_typed: String::new(),
            servers: Default::default(),
            server_confirm: None,
            friends: Default::default(),
            settings_tab: Default::default(),
            capture: None,
            ops: vec![],
            voice_view: None,
            binds_view: crate::bindings::current(),
            hw_view: None,
            hl_settled: Vec::new(),
            hl_waiting: false,
            redraws: 0,
            frames_since_redraw: 0,
            v3,
            flow: super::flow::Flow::new(super::realms::url(settings.realms_url.as_deref())),
            clock: std::time::Instant::now(),
            account_target: None,
            default_look: None,
            join_after: None,
            drawn_phase: String::new(),
            after_ready: None,
            game_root: if screen == Screen::Folder { None } else { hlassets::locate::find_install().ok().map(|i| i.root) },
            restart_needed: false,
            resume: None,
            login_name: if v3 { settings.account_user.clone() } else { settings.player_name.clone() }.unwrap_or_default(),
            online: settings.online,
            settings,
            folder_typed: String::new(),
            focus: Focus::None,
            look_dirty: !characters.is_empty(),
            characters,
            char_sel,
            status: String::new(),
            request: None,
            relaunch: false,
            prep_error: None,
            retry_prep: false,
            settings_dirty: false,
            error_reports: shared::paths::openhl_home().map(|h| bugreport::consent(&h)).unwrap_or_default(),
            update: super::update::Notice { after_crash: crate::release::session::verdict().bad > 0, ..Default::default() },
            update_check: super::update::start(),
            pack_gate: Default::default(),
            pack_prompt: None,
            test,
        }
    }

    pub fn selected_character(&self) -> Option<String> {
        self.characters.get(self.char_sel).cloned()
    }

    /// The selected character is from before families (docs/design/bloodlines.md) and this is an OpenHL
    /// account, whose servers ask for one: it chooses a family before it plays.
    pub fn needs_family(&self) -> bool {
        self.selected_character().is_some_and(|n| self.lacks_family(&n))
    }

    pub fn lacks_family(&self, name: &str) -> bool {
        self.account.as_ref().is_some_and(|a| a.session.openhl()) && shared::bloodline::family_of(name) == 0
    }

    /// M8: the selected character's look — the account's copy while logged in, else the local file.
    pub fn selected_look(&self) -> anyhow::Result<Appearance> {
        let name = self.selected_character().ok_or_else(|| anyhow::anyhow!("no character selected"))?;
        match &self.account {
            Some(a) => a.looks.get(&name).cloned().ok_or_else(|| anyhow::anyhow!("\"{name}\" isn't on this account")),
            None => crate::appearance::load_character(&name),
        }
    }

    /// Runs `f` (a blocking account call) on a worker thread; [`poll_jobs`] picks the result up.
    fn start_job(&mut self, status: &str, f: impl FnOnce() -> JobDone + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        self.job = Some(Mutex::new(rx));
        self.status = status.to_owned();
        self.dirty = true;
    }

    /// Adopts the account's character list (keeping the selection by name).
    /// Every name is checked on arrival ([`crate::appearance::checked_name`]): one the name rule
    /// would not have produced is hidden with a log line, never repaired (a name is also a file
    /// name: docs/design/security.md).
    fn set_account_characters(&mut self, list: CharacterList) {
        let keep = self.pending_select.take().or_else(|| self.selected_character()).or_else(|| self.settings.last_character.clone());
        let Some(acct) = self.account.as_mut() else { return };
        acct.slots = list.slots.max(shared::account::FREE_CHARACTER_SLOTS);
        acct.membership = list.membership_slots;
        acct.looks = list
            .characters
            .into_iter()
            .take(MAX_LISTED_CHARACTERS)
            .filter_map(|c| Some((crate::appearance::checked_name(&c.name, "launcher: the server's character list")?, c.appearance)))
            .collect();
        let mut names: Vec<String> = acct.looks.keys().cloned().collect();
        names.sort();
        self.char_sel = keep.and_then(|k| names.iter().position(|n| *n == k)).unwrap_or(0);
        self.characters = names;
        self.look_dirty = !self.characters.is_empty();
        self.dirty = true;
    }

    /// Opens the account screen (the OpenHL account's browser sign-in) for `t`; `resume` continues after it.
    fn open_sign_in(&mut self, mut t: AccountTarget, resume: Resume) {
        t.name = shared::untrusted::display_text(&t.name, super::directory::NAME_MAX);
        self.account_target = Some(t);
        self.resume = Some(resume);
        self.focus = Focus::None;
        self.screen = Screen::Login;
        self.dirty = true;
    }

    /// M8: the creator saved `name` locally; upload it to the account (create or re-dress). `was`: the name the
    /// character had until now (it chose a family, or a new first name): renamed first.
    pub fn upload_character(&mut self, name: &str, was: Option<&str>) {
        let Some(session) = self.account.as_ref().map(|a| a.session.clone()) else { return };
        let look = match crate::appearance::load_character(name) {
            Ok(l) => l,
            Err(e) => {
                self.status = format!("{e:#}");
                return;
            }
        };
        self.pending_select = Some(name.to_owned());
        let entry = CharacterEntry { name: name.to_owned(), appearance: look };
        let was = was.filter(|w| self.characters.iter().any(|c| c.as_str() == *w)).map(str::to_owned);
        self.start_job("Saving your character to the server...", move || {
            let renamed = match &was {
                Some(old) => session.rename_character(old, &entry.name),
                None => Ok(()),
            };
            match renamed.and_then(|_| session.save_character(&entry)).and_then(|_| session.characters()) {
                Ok(list) => {
                    // The copy under the old name (the creator's cache) is no longer anyone's.
                    if let Some(path) = was.as_deref().and_then(|w| crate::appearance::CharName::parse(w).ok()).map(|v| crate::appearance::character_path(&v)) {
                        let _ = std::fs::remove_file(path);
                    }
                    JobDone::Characters(list)
                }
                Err(e) => JobDone::account(e),
            }
        });
    }
}

/// Applies a finished account call.
pub(super) fn poll_jobs(mut state: ResMut<LauncherState>, mut last_eta: Local<Option<u32>>) {
    // The menus are up (`release::session`: a crash from here on did not stop the launcher starting).
    crate::release::session::reached(crate::release::session::Stage::Menu);
    if state.v3 {
        flow_tick(&mut state);
    }
    if state.servers.poll() {
        state.dirty = true;
    }
    if state.screen == Screen::Servers {
        state.servers.recheck_if_due();
        if state.servers.page.is_some() {
            let current = state.account.as_ref().map(|a| a.session.clone());
            state.servers.want_summary(current);
        }
    }
    // RC63: a realm waking for a join (`launcher::realms`): the countdown, then the join or the give-up.
    let eta = state.servers.waking.as_ref().map(|w| w.addr.clone()).and_then(|a| state.servers.wake_eta(&a));
    if eta != *last_eta {
        *last_eta = eta;
        state.dirty = true;
    }
    match state.servers.tick_wake() {
        Some(super::servers::WakeOutcome::Join(i)) => {
            state.dirty = true;
            join_server(&mut state, i);
        }
        Some(super::servers::WakeOutcome::Failed(why)) => {
            state.dirty = true;
            state.status = why;
            state.servers.refresh();
        }
        None => {}
    }
    let Some(done) = state.job.as_ref().and_then(|j| j.lock().ok().and_then(|r| r.try_recv().ok())) else { return };
    state.job = None;
    state.dirty = true;
    state.status.clear();
    match done {
        JobDone::LoggedIn(session, list) => {
            info!("launcher: signed in as \"{}\" on {} ({} character(s))", session.account(), session.server, list.characters.len());
            // Shared store phase 4: a realm's sign-in serves every realm of its directory.
            session.set_directory(state.directory_of(&session.server).as_deref());
            session.remember();
            state.login_name = session.account();
            // The remembered username pre-fills realm sign-ins only: a community server's
            // username is never offered on another server's form (F4).
            if state.directory_of(&session.server).is_some() {
                state.settings.account_user = Some(session.account());
            }
            let _ = state.settings.save();
            state.account = Some(AccountState { session, looks: HashMap::new(), import_offer: vec![], slots: shared::account::FREE_CHARACTER_SLOTS, membership: 0 });
            state.set_account_characters(list);
            state.focus = Focus::None;
            if let Some(addr) = state.join_after.take() {
                // A server's Join (Servers): its characters, then in.
                state.account_target = None;
                state.resume = None;
                if state.characters.is_empty() {
                    state.screen = Screen::Character;
                } else {
                    flow_join(&mut state, &addr);
                }
            } else if !matches!(state.flow.machine.phase, Phase::SigningIn { .. }) {
                state.screen = Screen::Main;
            }
        }
        JobDone::NeedSignIn => {
            state.account = None;
            if let Some(why) = crate::net::openhl::signed_out() {
                state.status = why;
            }
            if matches!(state.flow.machine.phase, Phase::SigningIn { .. }) {
                // PLAY: its account step opens the sign-in (`flow_tick`).
                let now = state.now();
                let todo = state.flow.account_done(now, Err(None));
                run_flow(&mut state, todo);
            } else if let Some(addr) = state.join_after.take() {
                let name = state.servers.entries.iter().find(|e| super::servers::key(&e.addr) == super::servers::key(&addr)).map_or(addr.clone(), |e| e.name.clone());
                state.open_sign_in(AccountTarget { addr: addr.clone(), name, realm: false }, Resume::Join(addr));
            }
        }
        JobDone::NotOpenHl => {
            state.account = None;
            if matches!(state.flow.machine.phase, Phase::SigningIn { .. }) {
                let now = state.now();
                let todo = state.flow.account_done(now, Err(Some(NOT_OPENHL.into())));
                run_flow(&mut state, todo);
            } else if let Some(addr) = state.join_after.take() {
                if super::servers::is_loopback(&addr) {
                    // A server on this PC (`openhl-server` on 127.0.0.1 is `--auth dev`): in under the character's name.
                    join_without_account(&mut state, &addr);
                } else {
                    state.status = super::flow::sentence(NOT_OPENHL);
                }
            }
        }
        JobDone::OpenHlReady => {
            let name = crate::net::openhl::current().map(|a| a.username()).unwrap_or_default();
            info!("launcher: signed in to OpenHL as \"{name}\"");
            state.settings.account_user = Some(name.clone());
            let _ = state.settings.save();
            state.login_name = name;
            state.focus = Focus::None;
            run_resume(&mut state);
        }
        JobDone::BrowserOpened(page) => {
            open_url(&page);
            state.status = "Finish signing in in your browser.".into();
        }
        JobDone::Failed(e) if state.v3 && matches!(state.flow.machine.phase, Phase::SigningIn { .. }) => {
            state.pending_select = None;
            let now = state.now();
            let todo = state.flow.account_done(now, Err(Some(e)));
            run_flow(&mut state, todo);
        }
        JobDone::Failed(e) if state.v3 && state.join_after.is_some() => {
            state.join_after = None;
            state.status = super::flow::sentence(&e);
        }
        JobDone::Characters(list) => state.set_account_characters(list),
        JobDone::Renamed(old, new, list) => {
            renamed_locally(&mut state, &old, &new);
            state.pending_select = Some(new.clone());
            state.set_account_characters(list);
            state.status = format!("Renamed \"{old}\" to \"{new}\".");
        }
        JobDone::Imported(r, list) => {
            if let Some(a) = state.account.as_mut() {
                a.import_offer.clear();
            }
            state.set_account_characters(list);
            state.status = match (r.imported.len(), r.skipped.len()) {
                (0, 0) => String::new(),
                (n, 0) => format!("Imported {n} character(s)."),
                (n, s) => format!(
                    "Imported {n}; skipped {s}: {}",
                    r.skipped.iter().take(8).map(|(n, why)| format!("{} ({})", shared::untrusted::display_text(n, 24), shared::untrusted::display_text(why, 80))).collect::<Vec<_>>().join(", ")
                ),
            };
        }
        JobDone::CertChanged(server, got, msg) => {
            warn!("launcher: {server}'s certificate changed (now {got}); offering to re-trust it");
            state.pending_select = None;
            if state.v3 && matches!(state.flow.machine.phase, Phase::SigningIn { .. }) {
                let name = state.flow.machine.target().map_or(server.clone(), |r| r.name.clone());
                state.flow.machine.phase = Phase::Failed(super::flow::Fail::CertChanged(name, server.clone(), got.clone()));
            }
            state.join_after = None;
            state.status = if state.v3 { String::new() } else { msg };
        }
        JobDone::Failed(e) => {
            state.pending_select = None;
            state.status = e;
        }
        JobDone::SetupReady(exe) => {
            let dir = std::env::current_exe().ok().and_then(|e| e.parent().map(std::path::Path::to_path_buf));
            match super::update::run_setup(&exe, dir.as_deref()) {
                Ok(()) => state.request = Some(Request::Quit),
                Err(e) => {
                    warn!("launcher: couldn't start {}: {e}", exe.display());
                    state.update.updating = false;
                }
            }
        }
        JobDone::SetupFailed(why, page) => {
            warn!("launcher: update: {why}; opening the release page");
            state.update.updating = false;
            state.status.clear();
            open_url(&page);
        }
    }
}

impl LauncherState {
    /// The flow's clock (s).
    pub fn now(&self) -> f32 {
        self.clock.elapsed().as_secs_f32()
    }

    /// Shared store phase 4: the realms directory `addr` is a realm of (the flow's realm or one the server
    /// list shows), whose realms share accounts; `None` for any other server.
    pub fn directory_of(&self, addr: &str) -> Option<String> {
        let k = super::servers::key(addr);
        let listed = self.servers.realm(addr).is_some() || self.flow.machine.target().is_some_and(|r| super::servers::key(&r.addr) == k);
        listed.then(|| super::realms::url(self.settings.realms_url.as_deref())).flatten()
    }

    /// v3: PLAY (`only`: one realm, from the server list). The account screen's submit reuses the
    /// sign-in goal.
    pub fn start_flow(&mut self, goal: Goal, only: Option<String>) {
        if self.flow.machine.phase.busy() || self.job.is_some() {
            return;
        }
        if !self.flow.enabled() {
            // No realms service: the server list is the way in.
            self.screen = Screen::Servers;
            self.servers.refresh();
            return;
        }
        self.status.clear();
        let now = self.now();
        let todo = self.flow.start(now, goal, only);
        info!("launcher: PLAY ({goal:?})");
        run_flow(self, todo);
        self.dirty = true;
    }
}

impl LauncherState {
    /// An `openhl://` link (`super::link`): a server link opens that server's page (checked like
    /// any other; nothing more until the player presses Play), a character link its confirmation
    /// (nothing sent before Send). An invalid link: the launcher as usual, with one line.
    pub fn open_link(&mut self, start: super::link::Start) {
        match start {
            super::link::Start::Join(ref addr) | super::link::Start::Server(ref addr) => {
                let play = matches!(start, super::link::Start::Join(_));
                info!("launcher: a link opened {addr}'s page");
                clear_transient(self);
                self.screen = Screen::Servers;
                self.servers.refresh();
                let i = self.servers.link_entry(addr);
                self.servers.open_page(i, play);
            }
            super::link::Start::Link(code) => {
                info!("launcher: a character link asks to be confirmed");
                let current = self.account.as_ref().map(|a| a.session.server.clone());
                self.servers.open_link_form(code, current.as_deref());
            }
            super::link::Start::Auth(code) => {
                // Only a sign-in this launcher started takes a code; any other link of this kind is dropped.
                if !crate::net::openhl::waiting() {
                    warn!("launcher: dropped a sign-in link nobody here asked for");
                    self.status = "Start the sign-in from OpenHL.".into();
                } else {
                    self.start_job("Signing in…", move || match crate::net::openhl::finish(&code) {
                        Some(Ok(a)) => {
                            crate::net::openhl::set_current(Some(a));
                            JobDone::OpenHlReady
                        }
                        Some(Err(e)) => JobDone::service(e),
                        None => JobDone::Failed("Start the sign-in from OpenHL.".into()),
                    });
                }
            }
            // The outcome of an approval comes from the service; the link only brings OpenHL forward.
            super::link::Start::Done(_) => info!("launcher: the browser answered an approval"),
            super::link::Start::Invalid => {
                warn!("launcher: ignored an invalid join link");
                self.status = super::link::INVALID.into();
            }
        }
        self.dirty = true;
    }
}

/// A join link a second `openhl.exe` handed over (`super::link::take_handoff`), looked for once a
/// second: opened as if this launcher had been started with it, and the window brought forward.
pub(super) fn link_handoff(mut state: ResMut<LauncherState>, mut windows: Query<&mut Window>, time: Res<Time<Real>>, mut next: Local<f32>) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    if state.test.is_some() || state.job.is_some() || state.flow.machine.phase.busy() {
        return;
    }
    let Some(start) = super::link::take_handoff() else { return };
    state.open_link(start);
    for mut w in &mut windows {
        w.set_minimized(false);
        w.focused = true;
    }
}

/// PLAY's "Trust it" pins the realm's new certificate in one click (`OPENHL_TRUST_CONFIRM=1`: ask
/// again in a confirmation first, as RC66 did).
fn trust_in_one_step() -> bool {
    !std::env::var("OPENHL_TRUST_CONFIRM").is_ok_and(|v| v.trim() == "1")
}

/// v3, once a frame: PLAY's flow (worker answers and timers), its sign-in step, and a redraw when
/// its phase changes.
fn flow_tick(state: &mut LauncherState) {
    // (The check stays held: it asks again every few hours while OpenHL is open.)
    if let Some(found) = state.update_check.as_ref().and_then(|c| c.lock().ok().and_then(|mut g| g.take())) {
        state.update.release = Some(found);
        state.dirty = true;
    }
    let now = state.now();
    let todo = state.flow.pump(now);
    run_flow(state, todo);
    if matches!(state.flow.machine.phase, Phase::SigningIn { .. }) && state.job.is_none() {
        advance_account(state);
    }
    let key = format!("{:?}", state.flow.machine.phase);
    if key != state.drawn_phase {
        state.drawn_phase = key;
        state.dirty = true;
        match state.flow.machine.phase.clone() {
            Phase::NeedAccount { addr, name } => {
                info!("launcher: {name} needs a sign-in");
                let resume = Resume::Flow { goal: state.flow.machine.goal, only: state.flow.machine.target().map(|r| r.id.clone()) };
                state.open_sign_in(AccountTarget { addr, name, realm: true }, resume);
            }
            Phase::Ready { .. } => {
                state.account_target = None;
                if let Some(to) = state.after_ready.take() {
                    state.screen = to;
                } else if state.screen == Screen::Login {
                    state.screen = Screen::Main;
                }
            }
            Phase::Failed(f) => warn!("launcher: PLAY stopped: {}", f.line()),
            _ => {}
        }
    }
}

/// The steps only the launcher does: [`Do::Join`] (the account step runs from [`flow_tick`]).
fn run_flow(state: &mut LauncherState, todo: Vec<Do>) {
    for d in todo {
        if let Do::Join(addr) = d {
            flow_join(state, &addr);
        }
    }
}

/// Play on `addr` with the signed-in account and the selected character.
fn flow_join(state: &mut LauncherState, addr: &str) {
    info!("launcher: joining {addr} as {:?}", state.selected_character());
    state.online = true;
    state.settings.online = true;
    state.settings.last_character = state.selected_character();
    let _ = state.settings.save();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    state.servers.meta.played(addr, now);
    state.servers.meta.save();
    state.status.clear();
    state.request = Some(Request::Play);
}

/// v3, PLAY's sign-in step on the flow's realm: the account in memory, a remembered session, or a join
/// ticket; then a character (the last played; this PC's are offered once; else the quick default).
fn advance_account(state: &mut LauncherState) {
    let Some(addr) = state.flow.machine.target().map(|r| crate::net::account::normalize_server(&r.addr)) else { return };
    let same = state.account.as_ref().is_some_and(|a| super::servers::key(&a.session.server) == super::servers::key(&addr));
    if same {
        if !state.characters.is_empty() {
            let want = state.pending_select.take().or_else(|| state.settings.last_character.clone());
            if let Some(i) = want.and_then(|n| state.characters.iter().position(|c| *c == n))
                && i != state.char_sel
            {
                state.char_sel = i;
                state.look_dirty = true;
            }
            if state.needs_family() {
                // A character from before families: it chooses one before it plays.
                state.flow.cancel();
                state.screen = Screen::Character;
                edit_selected(state);
                return;
            }
            let now = state.now();
            let todo = state.flow.account_done(now, Ok(()));
            run_flow(state, todo);
        } else if state.account.as_ref().is_some_and(|a| !a.import_offer.is_empty()) {
            // Pick an existing one: this PC's characters, offered once.
            state.flow.cancel();
            state.screen = Screen::Character;
            state.dirty = true;
        } else {
            // No character yet: make one (its first name and family are the player's to choose).
            state.flow.cancel();
            state.screen = Screen::Character;
            run(&Act::NewCharacter, state);
        }
        return;
    }
    if state.account.is_some() {
        // Signed in elsewhere (a server from the list): kept on this PC, not signed out.
        state.account = None;
        state.characters.clear();
    }
    start_sign_in(state, &addr);
}

/// Signs in at `addr` on a worker thread (`net::account::sign_in`): a remembered session (shared store phase
/// 4: possibly another realm's of the same directory), else a join ticket from the OpenHL account; never a
/// password. A server that doesn't take OpenHL sign-in answers [`JobDone::NotOpenHl`].
fn start_sign_in(state: &mut LauncherState, addr: &str) {
    use crate::net::account::SignIn;
    let addr = addr.to_owned();
    let saved = crate::net::account::Sessions::load().get_in(&addr, state.directory_of(&addr).as_deref()).cloned();
    state.start_job("", move || match crate::net::account::sign_in(&addr, saved.as_ref()) {
        SignIn::Session(acct) => match acct.characters() {
            Ok(list) => JobDone::LoggedIn(acct, list),
            Err(e) => account_failed(&addr, e),
        },
        SignIn::NeedOpenHl => JobDone::NeedSignIn,
        SignIn::NotOpenHl => JobDone::NotOpenHl,
        SignIn::Failed(e) => account_failed(&addr, e),
    });
}

/// A failed sign-in: a changed certificate keeps its fingerprint (the re-trust offer, and no ticket went
/// out); an OpenHL sign-in the service ended asks for it again.
fn account_failed(server: &str, e: shared::account::AccountError) -> JobDone {
    if e.code() == crate::net::openhl::SIGNED_OUT || e.code() == crate::net::openhl::NEED_SIGN_IN {
        return JobDone::NeedSignIn;
    }
    job_failed(server, &anyhow::Error::from(e))
}

/// After the OpenHL sign-in: back to what asked for it.
fn run_resume(state: &mut LauncherState) {
    state.account_target = None;
    match state.resume.take() {
        Some(Resume::Flow { goal, only }) => {
            state.flow.cancel();
            state.start_flow(goal, only);
        }
        Some(Resume::Join(addr)) => {
            state.screen = Screen::Servers;
            if let Ok(i) = state.servers.direct_entry(&addr) {
                join_server_v3(state, i);
            }
        }
        None => state.screen = Screen::Main,
    }
}

/// The OpenHL service (the realms one); `None`: OpenHL accounts are off with it.
fn openhl_base(state: &LauncherState) -> Option<String> {
    super::realms::url(state.settings.realms_url.as_deref())
}

/// A server on this PC that takes no account (`--auth dev`): joins under the selected character's name.
fn join_without_account(state: &mut LauncherState, addr: &str) {
    state.account = None;
    state.settings.server_addr = addr.to_owned();
    state.login_name = state.selected_character().or_else(|| state.settings.account_user.clone()).unwrap_or_else(|| "Wizard".into());
    state.screen = Screen::Servers;
    flow_join(state, addr);
}

/// Opens the creator on the selected character.
fn edit_selected(state: &mut LauncherState) {
    if let Some((name, valid)) = state.selected_character().and_then(|n| crate::appearance::CharName::parse(&n).ok().map(|v| (n, v))) {
        // M8: the creator edits a local file; an account character without one gets
        // its server copy written there first (the local folder is the creator's cache).
        if state.account.is_some()
            && !crate::appearance::character_path(&valid).is_file()
            && let Ok(look) = state.selected_look()
        {
            let _ = crate::appearance::save_character(&name, &look);
        }
        state.request = Some(Request::Creator { name: Some(name.clone()), load: Some(name) });
    }
}

/// "Update OpenHL" / the main menu's "Update" (`launcher::update::route`): the installer beside
/// the game (it waits for this exe to close, updates, starts the game again); else the release's
/// setup, downloaded and checked; else the release page (or `OPENHL_UPDATE_URL`).
fn start_update(state: &mut LauncherState) {
    use super::update::{Route, route, run_setup};
    let beside = super::flow::setup_exe();
    let r = match (state.update.release.clone(), super::update::source()) {
        (Some(rel), Some(src)) => route(beside, &rel, &src),
        _ => match beside {
            Some(p) => Route::Run(p),
            None => match super::flow::update_url() {
                Some(u) => Route::Page(u),
                None => return,
            },
        },
    };
    match r {
        Route::Run(p) => match run_setup(&p, None) {
            Ok(()) => {
                state.update.updating = true;
                state.request = Some(Request::Quit);
            }
            Err(e) => warn!("launcher: couldn't start the installer: {e}"),
        },
        Route::Download { url, size, sha256 } => {
            if state.job.is_some() {
                return;
            }
            let page = state.update.release.as_ref().zip(super::update::source()).map(|(rel, src)| format!("{src}/tag/{}", rel.tag)).unwrap_or_default();
            let dir = std::env::current_exe().ok().and_then(|e| e.parent().map(std::path::Path::to_path_buf));
            state.update.updating = true;
            state.start_job("", move || match dir.ok_or_else(|| "no install folder".to_owned()).and_then(|d| super::update::download_setup(&url, size, &sha256, &d)) {
                Ok(exe) => JobDone::SetupReady(exe),
                Err(why) => JobDone::SetupFailed(why, page),
            });
        }
        Route::Page(u) => open_url(&u),
    }
    state.dirty = true;
}

/// A failed account call: a changed certificate keeps its fingerprint (the re-trust offer).
fn job_failed(server: &str, e: &anyhow::Error) -> JobDone {
    match e.downcast_ref::<shared::account::AccountError>() {
        Some(shared::account::AccountError::PinMismatch { got, .. }) => JobDone::CertChanged(crate::net::account::normalize_server(server), got.clone(), format!("{e:#}.")),
        _ => {
            crate::release::autoreport::job_failed("account", e);
            JobDone::Failed(format!("{e:#}"))
        }
    }
}

// ---------------------------------------------------------------------------
// Keyboard (the one focused text field, if any)
// ---------------------------------------------------------------------------

pub(super) fn keyboard(mut chars: MessageReader<KeyboardInput>, keys: Res<ButtonInput<KeyCode>>, mut state: ResMut<LauncherState>) {
    let typed: Vec<Key> = chars.read().filter(|k| k.state.is_pressed()).map(|k| k.logical_key.clone()).collect();
    let focus = state.focus;
    if focus == Focus::None {
        return;
    }
    if keys.just_pressed(KeyCode::Escape) {
        state.focus = Focus::None;
        state.dirty = true;
        return;
    }
    let max_len = if focus == Focus::ReportDetails { super::directory::DETAILS_MAX } else { 260 };
    let mut changed = false;
    let mut submit = false;
    {
        let target: &mut String = match focus {
            Focus::ReportDetails => match state.servers.report.as_mut() {
                Some(r) => &mut r.details,
                None => return,
            },
            Focus::FolderPath => &mut state.folder_typed,
            Focus::Login => &mut state.login_name,
            Focus::Server => &mut state.settings.server_addr,
            Focus::Rename => &mut state.rename_typed,
            Focus::Search => &mut state.servers.browse.search,
            Focus::Direct => &mut state.servers.direct,
            Focus::AddFriend => &mut state.friends.typed,
            Focus::None => return,
        };
        for k in &typed {
            match k {
                Key::Character(s) => {
                    for ch in s.chars().filter(|c| !c.is_control()) {
                        if target.chars().count() < max_len {
                            target.push(ch);
                            changed = true;
                        }
                    }
                }
                Key::Space => {
                    if target.chars().count() < max_len {
                        target.push(' ');
                        changed = true;
                    }
                }
                Key::Backspace => changed |= target.pop().is_some(),
                Key::Enter => submit = true,
                _ => {}
            }
        }
    }
    if submit {
        match focus {
            Focus::FolderPath => {
                let dir = state.folder_typed.trim().to_owned();
                if !dir.is_empty() {
                    try_folder(&mut state, PathBuf::from(dir));
                }
            }
            Focus::Login => do_login(&mut state),
            Focus::Rename => do_rename(&mut state),
            Focus::Search => state.focus = Focus::None,
            Focus::Direct => run(&Act::DirectConnect, &mut state),
            Focus::AddFriend => run(&Act::AddFriend, &mut state),
            Focus::ReportDetails => run(&Act::SendReport, &mut state),
            Focus::Server | Focus::None => {
                state.focus = Focus::None;
                let _ = state.settings.save();
            }
        }
        changed = true;
    }
    if changed {
        state.dirty = true;
    }
}

// ---------------------------------------------------------------------------
// Buttons
// ---------------------------------------------------------------------------

#[derive(Component, Clone, Debug)]
pub(super) enum Act {
    FocusFolder,
    BrowseFolder,
    UseTypedFolder,
    RetryPrep,
    FocusLogin,
    LoginContinue,
    SelectCharacter(usize),
    NewCharacter,
    EditCharacter,
    ToLogin,
    ToCharacter,
    ToPlayMenu,
    ToggleOnline,
    FocusServer,
    QualityCycle,
    /// Settings: Custom content Ask -> Always -> Never; and "Clear downloaded content".
    CustomContentCycle,
    ClearCustomContent,
    /// The custom-content prompt's two buttons.
    PackDownload,
    PackDecline,
    WindowModeCycle,
    ResolutionCycle,
    TexturePoolStep(f32),
    MusicVolumeStep(f32),
    StartPlay,
    Quit,
    // M8 accounts.
    ImportLocal,
    SkipImport,
    Logout,
    // Character select.
    DeleteCharacter,
    CancelDelete,
    /// Rename: opens the popup; then its field, confirm and cancel.
    RenameCharacter,
    FocusRename,
    RenameConfirm,
    RenameCancel,
    // Server list.
    SelectServer(usize),
    JoinServer(usize),
    PlayOffline,
    RefreshServers,
    /// Server list: Remove the selected server / Forget its certificate (both confirmed first).
    RemoveServer,
    ForgetCert,
    ConfirmServerAction,
    CancelServerAction,
    BackToCharacter,
    BackToServers,
    ToSettings,
    // The shell.
    Tab(Screen),
    ContinueLast,
    SignInAccount,
    ServerView(super::servers::View),
    SortBy(super::servers::SortCol),
    ToggleFilter(super::servers::Filter),
    FocusSearch,
    FocusDirect,
    DirectConnect,
    AddDirect,
    /// "List publicly" next to the address field.
    TogglePublic,
    /// The selected server's Report dialog: open, a reason, the details field, Send, close.
    Report,
    ReportReason(super::directory::Reason),
    FocusReportDetails,
    SendReport,
    CloseReport,
    /// A server list row: that server's page; its Back.
    OpenServer(usize),
    ClosePage,
    /// The character link confirmation's Send and Cancel / Done.
    SendLink,
    CloseLink,
    ToggleFavourite,
    SelectFriend(usize),
    FocusAddFriend,
    AddFriend,
    RemoveFriend,
    JoinFriend,
    RefreshFriends,
    SettingsTab(super::shell::SettingsTab),
    SfxStep(f32),
    DialogueStep(f32),
    ToggleMute,
    ToggleSubtitles,
    ErrorReportsCycle,
    /// The main menu's "Update to X": opens its popup (the release notes).
    UpdateOpen,
    /// The popup's "Update" (the approval).
    UpdateNow,
    /// The popup's "Later": the notice is hidden for this session.
    UpdateLater,
    ToggleVsync,
    FpsCycle,
    CaptureBind(crate::bindings::Act),
    CapturePtt,
    Shell(super::shell::ShellOp),
    // v3 (RC66).
    /// The main menu's PLAY.
    Play,
    /// Stop PLAY (the realm keeps waking server-side; harmless).
    CancelPlay,
    /// A failure's one button ([`super::flow::FailAction`]).
    FailAction,
    /// The OpenHL account screen's Sign in: opens openhl.app in the browser (docs/design/login.md).
    BrowserSignIn,
    /// Back to the main menu.
    Back,
    // RC83: hosting on this PC (`super::host`).
    HostServer,
    StopHost,
    CopyHostAddr,
    /// RC83: Settings' Game folder (the folder dialog; saved for the next start) and its Restart.
    BrowseGameFolder,
    Relaunch,
    // The OpenHL account (`net::openhl`): Settings' Sign out and the account's page.
    OpenHlSignOut,
    /// The account's page on openhl.app (its wallets live there).
    OpenHlPage,
}

pub(super) fn clicks(buttons: Query<(&Interaction, &Act), Changed<Interaction>>, mut state: ResMut<LauncherState>) {
    for (interaction, act) in &buttons {
        if *interaction == Interaction::Pressed {
            run(act, &mut state);
        }
    }
}

pub(super) fn run(act: &Act, state: &mut LauncherState) {
    state.dirty = true;
    match act {
        Act::FocusFolder => state.focus = Focus::FolderPath,
        Act::BrowseFolder => {
            if let Some(dir) = rfd::FileDialog::new().set_title("Choose your Hogwarts Legacy folder").pick_folder() {
                state.folder_typed = dir.display().to_string();
                try_folder(state, dir);
            }
        }
        Act::UseTypedFolder => {
            if !state.folder_typed.trim().is_empty() {
                let dir = PathBuf::from(state.folder_typed.trim());
                try_folder(state, dir);
            }
        }
        Act::RetryPrep => {
            state.prep_error = None;
            state.retry_prep = true;
        }
        Act::FocusLogin => state.focus = Focus::Login,
        // v3: the account screen's one button (and the live test's press).
        Act::LoginContinue if state.v3 => {
            if state.job.is_none() && !state.flow.machine.phase.busy() {
                run(&Act::BrowserSignIn, state);
            }
        }
        Act::LoginContinue => do_login(state),
        Act::OpenHlSignOut => {
            if let Some(c) = crate::net::openhl::current() {
                info!("launcher: signed out of OpenHL");
                crate::net::openhl::forget();
                std::thread::spawn(move || c.logout());
            }
            if state.account.as_ref().is_some_and(|a| a.session.openhl()) {
                state.account = None;
                state.characters.clear();
            }
        }
        Act::OpenHlPage => open_url(&format!("{}/account/", crate::net::openhl::site_url())),
        Act::ImportLocal | Act::SkipImport => {
            if state.job.is_none()
                && let Some(acct) = &state.account
            {
                let names = if matches!(act, Act::ImportLocal) { acct.import_offer.clone() } else { vec![] };
                let entries: Vec<CharacterEntry> = names.iter().filter_map(|n| crate::appearance::load_character(n).ok().map(|a| CharacterEntry { name: n.clone(), appearance: a })).collect();
                let session = acct.session.clone();
                let what = if entries.is_empty() { "Skipping the import..." } else { "Importing your local characters..." };
                state.start_job(what, move || match session.import(entries).and_then(|r| session.characters().map(|l| (r, l))) {
                    Ok((r, l)) => JobDone::Imported(r, l),
                    Err(e) => JobDone::account(e),
                });
            }
        }
        Act::Logout => {
            if let Some(a) = state.account.take() {
                let s = a.session.clone();
                std::thread::spawn(move || s.logout());
            }
            state.characters = crate::appearance::list_characters();
            state.char_sel = 0;
            state.look_dirty = !state.characters.is_empty();
            state.screen = Screen::Login;
            if state.v3 {
                state.flow.cancel();
                state.account_target = None;
                state.characters.clear();
            }
        }
        Act::SelectCharacter(i) => {
            state.confirm_delete = false;
            if state.char_sel != *i {
                state.char_sel = *i;
                state.look_dirty = true;
            }
            if state.v3 {
                state.settings.last_character = state.selected_character();
                let _ = state.settings.save();
            }
        }
        Act::NewCharacter => {
            state.confirm_delete = false;
            let (total, _) = state.slot_counts();
            if state.characters.len() >= total as usize {
                state.status = "All character slots are in use. Delete a character first.".into();
            } else {
                // A first character starts from the look made on this PC, if there is one.
                let load = if state.account.is_some() && state.characters.is_empty() { crate::appearance::list_characters().into_iter().next() } else { None };
                state.request = Some(Request::Creator { name: None, load });
            }
        }
        Act::CancelDelete => {
            state.confirm_delete = false;
            state.status.clear();
        }
        Act::RenameCharacter => {
            state.confirm_delete = false;
            if let Some(name) = state.selected_character() {
                state.renaming = true;
                state.rename_typed = name;
                state.focus = Focus::Rename;
                state.status.clear();
            }
        }
        Act::FocusRename => state.focus = Focus::Rename,
        Act::RenameConfirm => do_rename(state),
        Act::RenameCancel => {
            if state.job.is_none() {
                state.renaming = false;
                state.focus = Focus::None;
                state.status.clear();
            }
        }
        Act::DeleteCharacter => {
            let Some(name) = state.selected_character() else { return };
            if !state.confirm_delete {
                // First press arms it; the button turns into "Really delete <name>?".
                state.confirm_delete = true;
                state.status = format!("Press Delete again to permanently delete \"{name}\" (Esc cancels).");
            } else {
                state.confirm_delete = false;
                state.status.clear();
                delete_character(state, &name);
            }
        }
        Act::EditCharacter => {
            state.confirm_delete = false;
            edit_selected(state);
        }
        Act::ToLogin => state.screen = Screen::Login,
        Act::ToCharacter => state.screen = Screen::Character,
        Act::ToPlayMenu => {
            state.confirm_delete = false;
            if state.needs_family() {
                edit_selected(state);
            } else if state.selected_character().is_some() {
                state.settings.last_character = state.selected_character();
                let _ = state.settings.save();
                state.status.clear();
                state.screen = Screen::Servers;
                state.servers.refresh();
            }
        }
        Act::BackToCharacter => {
            state.status.clear();
            state.focus = Focus::None;
            state.screen = Screen::Character;
        }
        Act::BackToServers => {
            state.status.clear();
            state.screen = Screen::Servers;
            state.servers.refresh();
        }
        Act::SelectServer(i) => {
            state.servers.selected = *i;
            state.servers.picked = true;
        }
        Act::RefreshServers => state.servers.refresh(),
        Act::RemoveServer | Act::ForgetCert => {
            if let Some(e) = state.servers.entries.get(state.servers.selected).cloned() {
                let kind = if matches!(act, Act::RemoveServer) {
                    ServerConfirmKind::Remove
                } else {
                    let got = match state.servers.status.get(&super::servers::key(&e.addr)) {
                        Some(super::servers::Status::CertChanged { got }) => Some(got.clone()),
                        _ => None,
                    };
                    ServerConfirmKind::Forget { got }
                };
                state.status.clear();
                state.focus = Focus::None;
                state.server_confirm = Some(ServerConfirm { kind, addr: e.addr, name: e.name });
            }
        }
        Act::CancelServerAction => state.server_confirm = None,
        Act::ConfirmServerAction => {
            if let Some(c) = state.server_confirm.take() {
                match c.kind {
                    ServerConfirmKind::Forget { .. } if state.v3 && matches!(state.flow.machine.phase, Phase::Failed(super::flow::Fail::CertChanged(..))) => {
                        // PLAY's "Trust it": forget the old pin and press PLAY again.
                        crate::net::account::forget(&c.addr);
                        let goal = state.flow.machine.goal;
                        state.flow.cancel();
                        state.start_flow(goal, None);
                    }
                    ServerConfirmKind::Forget { .. } => {
                        crate::net::account::forget(&c.addr);
                        state.status = format!("Forgot {}'s old certificate. Join to trust the new one.", c.name);
                    }
                    ServerConfirmKind::Remove => match super::servers::remove(&c.addr) {
                        Ok(()) => state.status.clear(),
                        Err(e) => state.status = format!("Couldn't remove the server: {e}"),
                    },
                }
                if state.screen == Screen::Servers {
                    state.servers.refresh();
                }
            }
        }
        Act::JoinServer(i) => join_server(state, *i),
        Act::PlayOffline => {
            state.online = false;
            state.settings.online = false;
            let _ = state.settings.save();
            state.request = Some(Request::Play);
        }
        Act::ToSettings => state.screen = Screen::Settings,
        Act::ToggleOnline => {
            state.online = !state.online;
            state.settings.online = state.online;
            let _ = state.settings.save();
        }
        Act::FocusServer => state.focus = Focus::Server,
        Act::QualityCycle if state.v3 => {
            // Auto (the detector's recommendation) -> Very Low .. Ultra -> Auto; the texture budget
            // follows the quality (no separate control unless OPENHL_SETTINGS_ADVANCED=1).
            if state.settings.cycle_quality() {
                state.ops.push(super::shell::ShellOp::UseRecommended);
            } else {
                state.settings.texture_pool_mib = crate::hw::TierKnobs::for_quality(render_quality(state.settings.quality)).texture_pool_mib;
            }
            state.settings_dirty = true;
        }
        Act::QualityCycle => {
            state.settings.quality = state.settings.quality.next();
            (state.settings.quality_picked, state.settings.quality_auto) = (true, false);
            state.settings_dirty = true;
        }
        Act::WindowModeCycle => {
            state.settings.window_mode = state.settings.window_mode.next();
            state.settings_dirty = true;
        }
        Act::CustomContentCycle => {
            state.settings.custom_content = state.settings.custom_content.next();
            let _ = state.settings.save();
        }
        Act::ClearCustomContent => {
            state.status = match crate::packs::clear_cache() {
                Ok(()) => "Downloaded content cleared.".into(),
                Err(e) => format!("Couldn't clear downloaded content: {e}"),
            };
        }
        Act::PackDownload | Act::PackDecline => {
            let download = matches!(act, Act::PackDownload);
            state.pack_prompt = None;
            if state.pack_gate.answer(download) {
                state.request = Some(Request::Play);
            }
        }
        Act::ResolutionCycle => {
            let cur = (state.settings.window_w, state.settings.window_h);
            let i = super::settings::RESOLUTIONS.iter().position(|r| *r == cur).unwrap_or(0);
            let (w, h) = super::settings::RESOLUTIONS[(i + 1) % super::settings::RESOLUTIONS.len()];
            state.settings.window_w = w;
            state.settings.window_h = h;
            state.settings_dirty = true;
        }
        Act::TexturePoolStep(d) => {
            state.settings.texture_pool_mib = (state.settings.texture_pool_mib + d).clamp(500.0, 8000.0);
            state.settings_dirty = true;
        }
        Act::MusicVolumeStep(d) => {
            state.settings.music_volume_db = (state.settings.music_volume_db + d).clamp(-40.0, 6.0);
            state.settings_dirty = true;
        }
        Act::StartPlay => {
            let _ = state.settings.save();
            state.request = Some(Request::Play);
        }
        Act::Quit => state.request = Some(Request::Quit),
        Act::UpdateOpen => state.update.popup = true,
        Act::UpdateNow => {
            state.update.popup = false;
            start_update(state);
        }
        Act::UpdateLater => {
            state.update.dismiss();
            state.dirty = true;
        }
        // RC83: the top bar's mark and Play tab: the main menu from anywhere.
        Act::Tab(Screen::Main) if state.v3 => to_main(state),
        // v3: the characters live on the realm: sign in first (waking it if it must), then open.
        Act::Tab(Screen::Character) if state.v3 && state.account.is_none() && state.flow.enabled() => {
            state.after_ready = Some(Screen::Character);
            state.start_flow(Goal::SignIn, None);
        }
        Act::Tab(screen) => {
            state.server_confirm = None;
            state.servers.report = None;
            state.focus = Focus::None;
            state.capture = None;
            state.confirm_delete = false;
            state.status.clear();
            if *screen == Screen::Servers && state.screen != Screen::Servers {
                state.servers.refresh();
            }
            if *screen == Screen::Friends {
                let list = state.friends.store.list();
                state.friends.presence.refresh(&list, true);
                if state.servers.entries.is_empty() {
                    state.servers.refresh();
                }
            }
            state.screen = *screen;
        }
        Act::ContinueLast => {
            if let Some(addr) = state.servers.meta.recent.first().map(|r| r.addr.clone()) {
                if state.servers.entries.is_empty() {
                    state.servers.entries = super::servers::load_all();
                }
                if let Ok(i) = state.servers.direct_entry(&addr) {
                    join_server(state, i);
                }
            }
        }
        // v3 Settings: the OpenHL account's sign-in.
        Act::SignInAccount => {
            run(&Act::Logout, state);
            state.screen = Screen::Login;
        }
        Act::ServerView(v) => state.servers.browse.view = *v,
        Act::SortBy(c) => state.servers.browse.sort_by(*c),
        Act::ToggleFilter(f) => state.servers.browse.toggle(*f),
        Act::FocusSearch => state.focus = Focus::Search,
        Act::FocusDirect => state.focus = Focus::Direct,
        Act::FocusAddFriend => state.focus = Focus::AddFriend,
        Act::DirectConnect | Act::AddDirect => {
            let typed = state.servers.direct.clone();
            if matches!(act, Act::AddDirect) {
                match super::servers::add(&typed) {
                    Ok(()) => {
                        state.servers.direct.clear();
                        state.focus = Focus::None;
                        state.status.clear();
                        state.servers.refresh();
                        if let Ok(i) = state.servers.direct_entry(&typed) {
                            state.servers.selected = i;
                        }
                        if state.servers.list_publicly {
                            state.servers.request_listing(&typed);
                        }
                    }
                    Err(e) => state.status = e,
                }
            } else if state.v3 && state.servers.list_publicly && state.servers.directory_on() {
                // v3: with "List publicly" on, the address button lists the server (selected, not joined).
                match state.servers.direct_entry(&typed) {
                    Ok(_) => {
                        state.servers.picked = true;
                        state.servers.direct.clear();
                        state.focus = Focus::None;
                        state.status.clear();
                        state.servers.request_listing(&typed);
                    }
                    Err(e) => state.status = e,
                }
            } else {
                match state.servers.direct_entry(&typed) {
                    Ok(i) => {
                        state.focus = Focus::None;
                        join_server(state, i);
                    }
                    Err(e) => state.status = e,
                }
            }
        }
        Act::TogglePublic => {
            state.servers.list_publicly = !state.servers.list_publicly;
            state.servers.listing_line = None;
        }
        Act::Report => {
            let i = state.servers.selected;
            state.focus = Focus::None;
            state.status.clear();
            state.servers.open_report(i);
        }
        Act::ReportReason(r) => {
            if let Some(f) = state.servers.report.as_mut().filter(|f| f.stage != super::directory::ReportStage::Sending) {
                f.reason = Some(*r);
                if matches!(f.stage, super::directory::ReportStage::Failed(_)) {
                    f.stage = super::directory::ReportStage::Editing;
                }
            }
        }
        Act::FocusReportDetails => state.focus = Focus::ReportDetails,
        Act::SendReport => {
            state.focus = Focus::None;
            let current = state.account.as_ref().map(|a| a.session.clone());
            state.servers.send_report(current);
        }
        Act::OpenServer(i) => {
            state.status.clear();
            state.servers.open_page(*i, false);
        }
        Act::ClosePage => {
            state.status.clear();
            state.servers.close_page();
        }
        Act::SendLink => {
            let current = state.account.as_ref().map(|a| a.session.clone());
            state.servers.send_link(current);
        }
        Act::CloseLink => {
            if !state.servers.link_form.as_ref().is_some_and(|f| f.stage == super::directory::ReportStage::Sending) {
                state.servers.link_form = None;
            }
        }
        Act::CloseReport => {
            state.focus = Focus::None;
            state.servers.report = None;
        }
        Act::ToggleFavourite => {
            if let Some(e) = state.servers.entries.get(state.servers.selected) {
                let addr = e.addr.clone();
                state.servers.meta.toggle_favourite(&addr);
                state.servers.meta.save();
            }
        }
        Act::SelectFriend(i) => state.friends.selected = *i,
        Act::AddFriend => {
            let default = state.account.as_ref().map(|a| a.session.server.clone()).unwrap_or_else(|| state.settings.server_addr.clone());
            match super::friends::parse(&state.friends.typed, &default).and_then(|f| state.friends.store.add(f)) {
                Ok(()) => {
                    state.friends.typed.clear();
                    state.focus = Focus::None;
                    state.status.clear();
                    let list = state.friends.store.list();
                    state.friends.presence.refresh(&list, true);
                }
                Err(e) => state.status = e,
            }
        }
        Act::RemoveFriend => {
            if let Some(f) = state.friends.store.list().get(state.friends.selected).cloned() {
                if let Err(e) = state.friends.store.remove(&f) {
                    state.status = e;
                }
                state.friends.selected = state.friends.selected.saturating_sub(1);
            }
        }
        Act::RefreshFriends => {
            let list = state.friends.store.list();
            state.friends.presence.refresh(&list, true);
        }
        Act::JoinFriend => {
            if let Some(f) = state.friends.store.list().get(state.friends.selected).cloned() {
                if state.servers.entries.is_empty() {
                    state.servers.entries = super::servers::load_all();
                }
                match state.servers.direct_entry(&f.server) {
                    Ok(i) => join_server(state, i),
                    Err(e) => state.status = e,
                }
            }
        }
        Act::SettingsTab(t) => {
            state.settings_tab = *t;
            state.capture = None;
            state.screen = Screen::Settings;
            state.status.clear();
        }
        Act::SfxStep(d) => {
            state.settings.sfx_volume_db = (state.settings.sfx_volume_db + d).clamp(-40.0, 6.0);
            state.settings_dirty = true;
        }
        Act::DialogueStep(d) => {
            state.settings.dialogue_volume_db = (state.settings.dialogue_volume_db + d).clamp(-40.0, 6.0);
            state.settings_dirty = true;
        }
        Act::ToggleMute => {
            state.settings.mute_all = !state.settings.mute_all;
            state.settings_dirty = true;
        }
        Act::ToggleSubtitles => {
            state.settings.subtitles = !state.settings.subtitles;
            state.settings_dirty = true;
        }
        Act::ErrorReportsCycle => {
            state.error_reports = state.error_reports.next();
            if let Some(home) = shared::paths::openhl_home()
                && let Err(e) = bugreport::set_consent(&home, state.error_reports)
            {
                warn!("launcher: couldn't save the error-report choice: {e}");
            }
            state.dirty = true;
        }
        Act::ToggleVsync => {
            state.settings.vsync = !state.settings.vsync;
            state.settings_dirty = true;
        }
        Act::FpsCycle => {
            let caps = crate::hlui::settings::FPS_CAPS;
            let i = caps.iter().position(|c| *c == state.settings.fps_cap).unwrap_or(0);
            state.settings.fps_cap = caps[(i + 1) % caps.len()];
            state.settings_dirty = true;
        }
        Act::CaptureBind(a) => state.capture = Some(super::shell::Capture::Bind(*a)),
        Act::CapturePtt => state.capture = Some(super::shell::Capture::Ptt),
        Act::Shell(op) => state.ops.push(op.clone()),
        Act::Play => {
            crate::release::session::reached(crate::release::session::Stage::Play);
            state.start_flow(Goal::Play, None);
        }

        Act::CancelPlay => {
            state.flow.cancel();
            state.after_ready = None;
            state.status.clear();
        }
        Act::FailAction => {
            let Phase::Failed(f) = state.flow.machine.phase.clone() else { return };
            match f.action() {
                super::flow::FailAction::Update if super::flow::can_update() || state.update.release.is_some() => start_update(state),
                super::flow::FailAction::TrustCertificate => {
                    if let super::flow::Fail::CertChanged(name, addr, got) = f {
                        if trust_in_one_step() {
                            // "Trust it" is the decision: pin exactly the certificate the realm showed, press PLAY again.
                            crate::net::account::trust(&addr, &got);
                            let goal = state.flow.machine.goal;
                            state.flow.cancel();
                            state.start_flow(goal, None);
                        } else {
                            state.server_confirm = Some(ServerConfirm { kind: ServerConfirmKind::Forget { got: Some(got) }, addr, name });
                        }
                    }
                }
                _ => {
                    let goal = state.flow.machine.goal;
                    state.flow.cancel();
                    state.start_flow(goal, None);
                }
            }
        }
        Act::BrowserSignIn => {
            let Some(base) = openhl_base(state) else {
                state.status = "OpenHL accounts aren't available.".into();
                return;
            };
            state.focus = Focus::None;
            state.start_job("Opening your browser…", move || match crate::net::openhl::begin(&base, &crate::net::openhl::pc_name()) {
                Ok(page) => JobDone::BrowserOpened(page),
                Err(e) => JobDone::service(e),
            });
        }
        Act::Back if state.screen == Screen::Servers && state.servers.page.is_some() => {
            state.status.clear();
            state.servers.close_page();
        }
        Act::Back => {
            if state.screen == Screen::Login && state.account_target.as_ref().is_some_and(|t| !t.realm) {
                clear_transient(state);
                state.account_target = None;
                state.resume = None;
                state.screen = Screen::Servers;
            } else {
                to_main(state);
            }
        }
        Act::HostServer => {
            state.status.clear();
            state.servers.host_error = None;
            if state.servers.host.is_none() && !state.servers.this_pc_shown() {
                match super::host::Hosted::start(super::host::PORT) {
                    Ok(h) => state.servers.host = Some(h),
                    Err(e) => {
                        warn!("host: {e}");
                        state.servers.host_error = Some("Couldn't start the server.".into());
                    }
                }
            }
            state.servers.refresh();
        }
        Act::StopHost => {
            if let Some(mut h) = state.servers.host.take() {
                h.stop();
            }
            state.servers.refresh();
        }
        Act::BrowseGameFolder => {
            if let Some(dir) = rfd::FileDialog::new().set_title("Find Hogwarts Legacy").pick_folder() {
                set_game_folder(state, &dir);
            }
        }
        Act::Relaunch => {
            if super::spawn_self(Vec::new(), &[]).is_ok() {
                state.request = Some(Request::Quit);
            }
        }
        Act::CopyHostAddr => {
            let addr = super::host::share_addr(super::host::PORT);
            if super::host::copy(&addr) {
                info!("host: copied {addr}");
            }
        }
    }
    if state.settings_dirty {
        let _ = state.settings.save();
    }
}

/// What any screen change drops: a confirmation, a focused field, a key capture, the status line.
fn clear_transient(state: &mut LauncherState) {
    state.server_confirm = None;
    state.servers.report = None;
    state.focus = Focus::None;
    state.capture = None;
    state.confirm_delete = false;
    state.renaming = false;
    state.status.clear();
}

/// v3: the main menu (Back, Esc, the top bar's mark and Play tab). An account question or a
/// failure PLAY left open is closed on the way.
fn to_main(state: &mut LauncherState) {
    clear_transient(state);
    if matches!(state.flow.machine.phase, Phase::NeedAccount { .. } | Phase::Failed(_)) {
        state.flow.cancel();
    }
    state.account_target = None;
    state.after_ready = None;
    state.resume = None;
    state.screen = Screen::Main;
}

/// (total character slots, how many of those a membership unlocked). Dev / offline play keeps
/// local files under the old test cap of 8; an account's numbers come from the server.
impl LauncherState {
    pub fn slot_counts(&self) -> (u8, u8) {
        match &self.account {
            Some(a) => (a.slots, a.membership),
            None => (8, 0),
        }
    }

    /// Rows character select lists: the characters, then the empty slots they may still create
    /// (offline: one "create" row). Locked membership slots show only where the server reports
    /// membership slots (`CharacterList::membership_slots` > 0); no server sells one today, so a
    /// player is never shown a paid upsell (release audit H1).
    pub fn shown_slots(&self) -> usize {
        let used = self.characters.len();
        match &self.account {
            Some(a) if a.membership > 0 => ((shared::account::FREE_CHARACTER_SLOTS + shared::account::MAX_MEMBERSHIP_SLOTS) as usize).max(a.slots as usize).max(used),
            Some(a) => (a.slots as usize).max(used),
            None => (used + 1).min(self.slot_counts().0 as usize).max(used),
        }
    }
}

/// Deletes the selected character (the Delete button's second press). Account: on the server,
/// then the local creator-cache copy; dev/offline: the local file only.
fn delete_character(state: &mut LauncherState, name: &str) {
    state.pending_select = None;
    let Ok(valid) = crate::appearance::CharName::parse(name) else { return };
    let Some(session) = state.account.as_ref().map(|a| a.session.clone()) else {
        let _ = std::fs::remove_file(crate::appearance::character_path(&valid));
        state.characters = crate::appearance::list_characters();
        state.char_sel = state.char_sel.min(state.characters.len().saturating_sub(1));
        state.look_dirty = !state.characters.is_empty();
        if state.settings.last_character.as_deref() == Some(name) {
            state.settings.last_character = None;
            let _ = state.settings.save();
        }
        return;
    };
    if state.job.is_some() {
        return;
    }
    let n = name.to_owned();
    state.start_job("Deleting the character...", move || match session.delete_character(&n).and_then(|_| session.characters()) {
        Ok(list) => {
            let _ = std::fs::remove_file(crate::appearance::character_path(&valid));
            JobDone::Characters(list)
        }
        Err(e) => JobDone::account(e),
    });
}

/// The Rename popup's submit: the account server renames it (the popup stays open with the
/// reason on failure); without an account, the local character file is renamed.
fn do_rename(state: &mut LauncherState) {
    let Some(old) = state.selected_character() else { return };
    if state.job.is_some() {
        return;
    }
    let new = match shared::account::valid_character_name(&state.rename_typed) {
        Ok(n) => n,
        Err(e) => {
            state.status = format!("Can't use that name: {e}.");
            return;
        }
    };
    if new == old {
        state.renaming = false;
        state.focus = Focus::None;
        state.status.clear();
        return;
    }
    state.focus = Focus::None;
    let (Ok(old_name), Ok(new_name)) = (crate::appearance::CharName::parse(&old), crate::appearance::CharName::parse(&new)) else { return };
    let Some(session) = state.account.as_ref().map(|a| a.session.clone()) else {
        let (from, to) = (crate::appearance::character_path(&old_name), crate::appearance::character_path(&new_name));
        if to.exists() && !new.eq_ignore_ascii_case(&old) {
            state.status = format!("A character named \"{new}\" already exists.");
            return;
        }
        match std::fs::rename(&from, &to) {
            Ok(()) => {
                state.characters = crate::appearance::list_characters();
                state.char_sel = state.characters.iter().position(|c| *c == new).unwrap_or(0);
                if state.settings.last_character.as_deref() == Some(old.as_str()) {
                    state.settings.last_character = Some(new.clone());
                    let _ = state.settings.save();
                }
                state.look_dirty = true;
                state.renaming = false;
                state.status = format!("Renamed \"{old}\" to \"{new}\".");
            }
            Err(e) => state.status = format!("Couldn't rename the character file: {e}."),
        }
        return;
    };
    state.start_job("Renaming the character...", move || match session.rename_character(&old, &new).and_then(|_| session.characters()) {
        Ok(list) => JobDone::Renamed(old, new, list),
        Err(e) => JobDone::account(e),
    });
}

/// After a server rename: the popup closes, the creator's local copy and the remembered last
/// character follow the new name.
fn renamed_locally(state: &mut LauncherState, old: &str, new: &str) {
    state.renaming = false;
    state.focus = Focus::None;
    if let (Ok(o), Ok(n)) = (crate::appearance::CharName::parse(old), crate::appearance::CharName::parse(new)) {
        let (from, to) = (crate::appearance::character_path(&o), crate::appearance::character_path(&n));
        if from.is_file() && !to.exists() {
            let _ = std::fs::rename(from, to);
        }
    }
    if state.settings.last_character.as_deref() == Some(old) {
        state.settings.last_character = Some(new.to_owned());
        let _ = state.settings.save();
    }
}


/// Join. v2 (`OPENHL_LAUNCHER_V2=1`) has no sign-in: it joins under the display name (a server on this PC
/// or one with `--auth dev`).
fn join_server(state: &mut LauncherState, i: usize) {
    if state.v3 {
        join_server_v3(state, i);
        return;
    }
    let Some(entry) = state.servers.entries.get(i).cloned() else { return };
    // RC63: a sleeping realm wakes first; `poll_jobs` joins once it answers.
    if state.servers.start_wake(i) {
        state.servers.selected = i;
        state.status.clear();
        return;
    }
    if let Some(super::servers::Status::Offline(why)) = state.servers.status.get(&super::servers::key(&entry.addr)) {
        state.status = format!("{} can't be reached right now ({why}). Refresh to try again.", entry.name);
        return;
    }
    if let Some(super::servers::Status::Incompatible(why)) = state.servers.status.get(&super::servers::key(&entry.addr)) {
        state.status = why.clone();
        return;
    }
    if let Some(super::servers::Status::CertChanged { .. }) = state.servers.status.get(&super::servers::key(&entry.addr)) {
        state.status = format!("{}'s certificate has changed since you last played there, so OpenHL won't sign in. If you trust the host, use Forget certificate.", entry.name);
        return;
    }
    state.settings.server_addr = entry.addr.clone();
    state.online = true;
    state.settings.online = true;
    let _ = state.settings.save();
    state.status.clear();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    state.servers.meta.played(&entry.addr, now);
    state.servers.meta.save();
    state.request = Some(Request::Play);
}

/// v3 Join on the server list: a realm goes through PLAY's flow (that realm only); another server is
/// signed in to with the OpenHL account (in memory, remembered, else a join ticket) and never signs the
/// realm out.
fn join_server_v3(state: &mut LauncherState, i: usize) {
    let Some(entry) = state.servers.entries.get(i).cloned() else { return };
    if let Some(realm) = state.servers.realm(&entry.addr).cloned() {
        state.screen = Screen::Main;
        state.start_flow(Goal::Play, Some(realm.id));
        return;
    }
    let k = super::servers::key(&entry.addr);
    match state.servers.status.get(&k) {
        Some(super::servers::Status::Offline(_)) => {
            state.status = format!("{} isn't answering.", entry.name);
            return;
        }
        Some(super::servers::Status::Incompatible(_)) => {
            state.status = format!("{} runs another version of OpenHL.", entry.name);
            return;
        }
        Some(super::servers::Status::CertChanged { .. }) => {
            state.status = format!("{}'s certificate changed.", entry.name);
            return;
        }
        _ => {}
    }
    let addr = crate::net::account::normalize_server(&entry.addr);
    // RC83: a joined server stays in Recent (loopback ones never: This PC lists itself).
    if !super::servers::is_loopback(&addr) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        state.servers.meta.played(&addr, now);
        state.servers.meta.save();
    }
    if state.account.as_ref().is_some_and(|a| super::servers::key(&a.session.server) == k) {
        if state.characters.is_empty() {
            state.screen = Screen::Character;
        } else {
            flow_join(state, &addr);
        }
        return;
    }
    if state.job.is_some() || state.servers.session_busy() {
        // (A page summary may be restoring this server's remembered sign-in right now: never two at once.)
        return;
    }
    state.account = None;
    state.status.clear();
    // A remembered session or an OpenHL ticket (`poll_jobs` opens the sign-in if it needs one).
    state.join_after = Some(addr.clone());
    start_sign_in(state, &addr);
}

/// The render preset of a quality choice (the hardware tiers' budgets are keyed by it).
pub(super) fn render_quality(q: super::QualityChoice) -> crate::render::Quality {
    use super::QualityChoice as C;
    use crate::render::Quality as Q;
    match q {
        C::VeryLow => Q::VeryLow,
        C::Low => Q::Low,
        C::Medium => Q::Medium,
        C::High => Q::High,
        C::Ultra => Q::Ultra,
    }
}

/// Opens `url` in the player's browser.
pub(super) fn open_url(url: &str) {
    #[cfg(windows)]
    let r = std::process::Command::new("explorer").arg(url).spawn();
    #[cfg(not(windows))]
    let r = std::process::Command::new("xdg-open").arg(url).spawn();
    if let Err(e) = r {
        warn!("launcher: couldn't open {url}: {e}");
    }
}

/// Esc steps back one screen everywhere (a focused text field takes the first Esc).
pub(super) fn escape_back(keys: Res<ButtonInput<KeyCode>>, mut state: ResMut<LauncherState>) {
    if !keys.just_pressed(KeyCode::Escape) || state.focus != Focus::None || state.job.is_some() || state.capture.is_some() {
        return;
    }
    if state.servers.link_form.is_some() && !state.servers.link_form.as_ref().is_some_and(|f| f.stage == super::directory::ReportStage::Sending) {
        state.servers.link_form = None;
        state.dirty = true;
        return;
    }
    if state.confirm_delete || state.renaming || state.server_confirm.is_some() || state.servers.report.is_some() {
        state.confirm_delete = false;
        state.renaming = false;
        state.server_confirm = None;
        state.servers.report = None;
        state.status.clear();
        state.dirty = true;
        return;
    }
    // The update's popup closes; the update stays offered.
    if state.update.popup {
        state.update.popup = false;
        state.dirty = true;
        return;
    }
    if state.v3 {
        // RC83: Esc is Back on every sub-screen (the account screen too); on the main menu it
        // closes a failure PLAY left up.
        let back = match state.screen {
            Screen::Servers | Screen::Character | Screen::Settings | Screen::PlayMenu | Screen::Login => true,
            Screen::Main => matches!(state.flow.machine.phase, Phase::Failed(_)),
            _ => false,
        };
        if back {
            run(&Act::Back, &mut state);
        }
        return;
    }
    let to = match state.screen {
        // The shell's tabs: Esc goes Home.
        Screen::Servers if state.servers.page.is_some() => Some(Act::ClosePage),
        Screen::Servers | Screen::Friends | Screen::Profile | Screen::Settings => Some(Act::Tab(Screen::Home)),
        Screen::PlayMenu => Some(Act::BackToServers),
        Screen::Character => Some(Act::Tab(Screen::Home)),
        _ => None,
    };
    if let Some(act) = to {
        run(&act, &mut state);
    }
}
/// v2's name screen: any non-empty display name (local development, offline play and `--auth dev`
/// servers); saved, then Home.
fn do_login(state: &mut LauncherState) {
    let name = state.login_name.trim().to_owned();
    if name.is_empty() {
        state.status = "Enter a display name.".into();
        return;
    }
    state.login_name = name.clone();
    state.settings.player_name = Some(name);
    let _ = state.settings.save();
    state.focus = Focus::None;
    state.screen = Screen::Home;
    state.status.clear();
}

/// RC83: Settings' Game folder: the same check as the folder screen (any folder inside or above the
/// install), without touching the running game's environment; saved for the next start.
fn set_game_folder(state: &mut LauncherState, dir: &std::path::Path) {
    match hlassets::locate::resolve_root(dir) {
        Some(root) => {
            info!("launcher: game folder set to {} (applies on restart)", root.display());
            state.restart_needed = state.game_root.as_ref() != Some(&root);
            state.settings.game_dir = Some(root.clone());
            state.game_root = Some(root);
            let _ = state.settings.save();
            state.status.clear();
        }
        None => {
            warn!("launcher: {} refused: {}", dir.display(), hlassets::locate::explain_bad_dir(dir));
            state.status = hlassets::locate::short_bad_dir(dir).into();
        }
    }
}

/// Validates a candidate game folder and, on success, saves it (the folder app then relaunches).
fn try_folder(state: &mut LauncherState, dir: PathBuf) {
    match super::validate_dir(&dir) {
        Ok(install) => {
            // The install root, even if a folder inside or above it was picked.
            state.settings.game_dir = Some(install.root.clone());
            let _ = state.settings.save();
            info!("launcher: game folder set: {} build {} at {}", install.store, install.build_id, install.root.display());
            state.status = if state.v3 && folder_v3() { "Found Hogwarts Legacy.".into() } else { format!("found {} build {} at {}", install.store, install.build_id, install.root.display()) };
            state.relaunch = true;
        }
        Err(e) if state.v3 && folder_v3() => {
            // RC83: one short line on screen, the detail in the log.
            warn!("launcher: {} refused: {e:#}", dir.display());
            state.status = hlassets::locate::short_bad_dir(&dir).into();
        }
        Err(e) => state.status = format!("{e:#}"),
    }
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

/// Plain fallback colours (only used when HL's UI can't be read — the folder screen on a
/// machine without a detected install).
struct Palette {
    text: Color,
    dim: Color,
    gold: Color,
    error: Color,
}

fn palette(theme: &UiTheme) -> Palette {
    Palette { text: theme.text, dim: theme.dim, gold: theme.gold, error: theme.error }
}

/// The panel's content node (rebuilt by [`redraw`]).
#[derive(Component)]
pub(super) struct PanelSlot;

/// The delete-confirmation popup (HL's generic popup; a window-level modal, not a panel child).
#[derive(Component)]
pub(super) struct ConfirmRoot;

/// The character screen's scrollable list (see `scroll_list`).
#[derive(Component)]
pub(super) struct CharList;

/// Mouse-wheel scroll for the character list (the saved-character count is unbounded).
pub(super) fn scroll_list(scroll: Res<bevy::input::mouse::AccumulatedMouseScroll>, mut list: Query<(&mut ScrollPosition, &Interaction), Or<(With<CharList>, With<super::shell::ScrollList>)>>, mut plain: Query<&mut ScrollPosition, (With<CharList>, Without<Interaction>)>) {
    if scroll.delta.y == 0.0 {
        return;
    }
    // The list under the cursor (lists carry `Interaction` for hover); a lone character list
    // without it scrolls as before.
    let n = list.iter().count();
    for (mut pos, i) in &mut list {
        if n == 1 || *i != Interaction::None {
            pos.y = (pos.y - scroll.delta.y * 24.0).max(0.0);
        }
    }
    for mut pos in &mut plain {
        pos.y = (pos.y - scroll.delta.y * 24.0).max(0.0);
    }
}

/// A click-to-focus text field (HL's input-button back) showing `value` or `placeholder`.
fn field(commands: &mut Commands, parent: Entity, theme: &UiTheme, value: &str, placeholder: &str, act: Act, focused: bool, s: f32) {
    let p = palette(theme);
    let shown = if value.is_empty() && !focused { placeholder.to_owned() } else { format!("{value}{}", if focused { "_" } else { "" }) };
    let color = if value.is_empty() && !focused { p.dim } else { p.text };
    let mut e = commands.spawn((
        Button,
        act,
        Node { width: px(520.0 * s), padding: UiRect::axes(px(14.0 * s), px(9.0 * s)), margin: UiRect::all(px(4.0 * s)), ..default() },
        ChildOf(parent),
    ));
    let img = match focused {
        true => theme.sliced("button_border", Vec4::new(0.2, 0.3, 0.2, 0.3), p.gold),
        false => theme.image("field_back").map(|i| ImageNode { image_mode: NodeImageMode::Stretch, ..ImageNode::new(i) }),
    };
    match img {
        Some(img) => {
            e.insert(img);
        }
        None => {
            e.insert((BackgroundColor(Color::srgb(0.1, 0.1, 0.13)), BorderColor::all(if focused { p.gold } else { p.dim })));
        }
    }
    let id = e.id();
    commands.spawn((theme.text(shown, 16.0 * s, color, FontRole::Body), ChildOf(id)));
}

fn row(commands: &mut Commands, parent: Entity, s: f32) -> Entity {
    commands
        .spawn((Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(8.0 * s), flex_wrap: FlexWrap::Wrap, ..default() }, ChildOf(parent)))
        .id()
}

fn title(commands: &mut Commands, parent: Entity, theme: &UiTheme, s: impl Into<String>, scale: f32) {
    commands.spawn((theme.text(s, 24.0 * scale, theme.gold, FontRole::Header), ChildOf(parent)));
    ui_theme::spawn_divider(commands, parent, theme, "divider", 240.0 * scale);
}

/// A line of body text; hints (dim) in HL's body italic.
fn line(commands: &mut Commands, parent: Entity, theme: &UiTheme, s: impl Into<String>, size: f32, color: Color) {
    let role = if color == theme.dim { FontRole::BodyItalic } else { FontRole::Body };
    commands.spawn((theme.text(s, size, color, role), ChildOf(parent)));
}

fn button(commands: &mut Commands, parent: Entity, theme: &UiTheme, label: &str, act: Act, selected: bool, s: f32) {
    ui_theme::spawn_button(commands, parent, theme, label, act, selected, theme.params.button_font * s);
}

/// RC83: v3's top bar (the mark + Play / Servers / Character / Settings). `OPENHL_NAV_HEADER=0`: none (RC69).
pub(super) fn nav_header() -> bool {
    shared::social::env_on("OPENHL_NAV_HEADER")
}

/// UI scale: HL's widgets are laid out for 1080p; the launcher's for a 720p window.
pub(super) fn ui_scale(window: Option<&Window>) -> f32 {
    window.map_or(1.0, |w| (crate::shot::view_size(w).y / 720.0).clamp(0.75, 2.5))
}

/// Rebuilds the panel content when something it shows changed.
pub(super) fn redraw(
    mut commands: Commands,
    mut state: ResMut<LauncherState>,
    theme: Res<UiTheme>,
    slot: Query<(Entity, Option<&Children>), With<PanelSlot>>,
    windows: Query<&Window>,
    mut hlui: Option<ResMut<crate::hlui::HlUi>>,
    confirm: Query<Entity, With<ConfirmRoot>>,
    nav: Query<(Entity, Option<&Children>), With<super::shell::NavSlot>>,
    mut sized: Query<(&mut Node, Has<PanelSlot>), Or<(With<PanelSlot>, With<super::shell::BigHeader>)>>,
    mut last_screen: Local<Option<Screen>>,
    mut panel_art: Query<(Option<&mut ImageNode>, Option<&mut BackgroundColor>, Option<&mut BorderColor>), With<PanelSlot>>,
) {
    if !state.dirty || !theme.settled() {
        state.frames_since_redraw = state.frames_since_redraw.saturating_add(1);
        return;
    }
    state.frames_since_redraw = 0;
    for e in &confirm {
        commands.entity(e).despawn();
    }
    let Ok((panel, children)) = slot.single() else { return };
    state.dirty = false;
    state.redraws = state.redraws.saturating_add(1);
    for c in children.into_iter().flatten() {
        commands.entity(*c).despawn();
    }
    let s = ui_scale(windows.iter().next());
    let p = palette(&theme);
    // The shell: the top bar on its tabs, the big lockup on sign-in; the panel as wide as the
    // screen wants (docs/design/launcher.md "Launcher shell").
    let win = windows.iter().next().map_or(Vec2::new(1280.0, 720.0), |w| crate::shot::view_size(w));
    let shell = super::shell::in_shell(state.screen, state.v3);
    let pw = super::shell::panel_width(state.screen, state.v3, win, s);
    let big = super::shell::big_header(state.screen, state.v3);
    // v3: the account screen's few pieces sit centred in a narrow card.
    let centred = if state.v3 && matches!(state.screen, Screen::Login | Screen::Main) { AlignItems::Center } else { AlignItems::Stretch };
    for (mut n, is_panel) in &mut sized {
        if is_panel {
            if n.width != px(pw) {
                n.width = px(pw);
            }
            if state.v3 && n.align_items != centred {
                n.align_items = centred;
            }
        } else {
            let d = if big { Display::Flex } else { Display::None };
            if n.display != d {
                n.display = d;
            }
        }
    }
    // v3's main menu floats on the backdrop (HL's buttons carry their own plates); every other
    // screen sits on HL's panel.
    let shown = !(state.v3 && state.screen == Screen::Main);
    for (img, bg, border) in &mut panel_art {
        if let Some(mut img) = img {
            let a = if shown { theme.panel_a.alpha() } else { 0.0 };
            if (img.color.alpha() - a).abs() > 1e-3 {
                img.color = img.color.with_alpha(a);
            }
        }
        if let Some(mut bg) = bg {
            let want = if shown { super::menu::PANEL_BG } else { Color::NONE };
            if bg.0 != want {
                bg.0 = want;
            }
        }
        if let Some(mut b) = border {
            let want = BorderColor::all(if shown { theme.gold.with_alpha(0.32) } else { Color::NONE });
            if *b != want {
                *b = want;
            }
        }
    }
    let inner = pw - 68.0 * s;
    if let Ok((bar, kids)) = nav.single() {
        for c in kids.into_iter().flatten() {
            commands.entity(*c).despawn();
        }
        if shell {
            super::shell::nav(&mut commands, bar, &state, &theme, hlui.as_deref(), s);
        } else if state.v3 && state.screen != Screen::Folder && nav_header() {
            super::menu::nav_bar(&mut commands, bar, &state, &theme, s);
        }
    }
    if let Some(err) = &state.prep_error {
        line(&mut commands, panel, &theme, format!("Preparing the game files failed: {err}"), 14.0 * s, p.error);
        let r = row(&mut commands, panel, s);
        button(&mut commands, r, &theme, "Retry", Act::RetryPrep, false, s);
    }
    let screen = state.screen;
    // A new screen reveals itself (HL-style: the panel's content fades up from the panel and
    // settles from a short slide; `shell::reveal`).
    if *last_screen != Some(screen) {
        *last_screen = Some(screen);
        if !(state.v3 && screen == Screen::Main) {
            super::shell::spawn_reveal(&mut commands, panel, &theme);
        }
    }
    state.hl_waiting = false;
    // Modals sit under v3's lockup when it is on screen (never over the wordmark).
    let top = super::menu::modal_top(big && state.v3, state.screen != Screen::Folder && nav_header(), s);
    // Server content: one line, one choice (docs/design/content-packs.md §4.3).
    if let Some(p) = &state.pack_prompt {
        // Named as the list names the server, resolved now: PLAY's realm (its own directory answer: the
        // server list may not have fetched the realms yet), else the list's name, else the address.
        let title = match &state.pack_gate {
            crate::packs::Gate::Prompting { server, .. } => pack_title(&state, server),
            _ => p.title.clone(),
        };
        super::menu::modal(&mut commands, &theme, &title, None, &p.body, &[("Download", Act::PackDownload, true), (p.decline_label(), Act::PackDecline, false)], top, s);
    }
    match screen {
        Screen::Folder => folder_screen(&mut commands, panel, &state, &theme, s),
        Screen::Main => {
            super::menu::main_menu(&mut commands, panel, &state, &theme, s);
            account_modals(&mut commands, &state, &theme, top, s);
            if let Some(r) = state.update.release.as_ref().filter(|_| state.update.asking() && state.server_confirm.is_none()) {
                super::menu::update_modal(&mut commands, &theme, r, top, s);
            }
        }
        Screen::Login if state.v3 => {
            super::menu::account(&mut commands, panel, &state, &theme, s);
            account_modals(&mut commands, &state, &theme, top, s);
        }
        Screen::Login => login_screen(&mut commands, panel, &state, &theme, s),
        Screen::Servers => {
            super::shell::play(&mut commands, panel, &state, &theme, inner, s);
            // Forget certificate / Remove server: HL's popup once its widgets are in.
            if state.server_confirm.is_some() {
                if hl_ready(hlui.as_deref_mut(), &mut state) {
                    let ui = hlui.as_deref().expect("hl_ready checked");
                    let (wsz, sf) = windows.iter().next().map_or((Vec2::new(1280.0, 720.0), 1.0), |w| (crate::shot::view_size(w), w.scale_factor()));
                    if let Some(c) = &state.server_confirm {
                        super::hl_screens::server_confirm(&mut commands, ui, &theme, c, ui.dpi_scale(wsz, sf), sf);
                    }
                } else {
                    state.hl_waiting = true;
                    server_confirm_themed(&mut commands, panel, &state, &theme, s);
                }
            }
            if let Some(f) = &state.servers.report {
                super::menu::report_modal(&mut commands, &theme, f, state.focus == Focus::ReportDetails, s);
            }
        }
        Screen::Home => super::shell::home(&mut commands, panel, &state, &theme, inner, s),
        Screen::Friends => super::shell::friends(&mut commands, panel, &state, &theme, inner, s),
        Screen::Profile => super::shell::profile(&mut commands, panel, &state, &theme, hlui.as_deref(), inner, s),
        Screen::Character if hl_ready(hlui.as_deref_mut(), &mut state) => {
            let ui = hlui.as_deref().expect("hl_ready checked");
            super::hl_screens::character(&mut commands, ui, &theme, panel, &state, &windows, s);
        }
        Screen::Character => {
            state.hl_waiting = true;
            character_screen(&mut commands, panel, &state, &theme, s)
        }
        Screen::PlayMenu => play_screen(&mut commands, panel, &state, &theme, s),
        Screen::Settings => super::shell::settings(&mut commands, panel, &state, &theme, inner, s),
    }
    if let Some(f) = &state.servers.link_form {
        super::menu::link_modal(&mut commands, &theme, f, top, s);
    }
}

/// The custom content prompt's title for `server` (a server key): PLAY's target realm's name, else the
/// server list's name for it, else its address.
pub(super) fn pack_title(state: &LauncherState, server: &str) -> String {
    let key = crate::net::account::server_key;
    state
        .flow
        .machine
        .target()
        .filter(|r| key(&r.addr) == key(server))
        .map(|r| super::directory::clean_name(&r.name, ""))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| state.servers.shown_name(server))
}

/// Over the main menu / v3 account screen: PLAY's "Trust it" (`OPENHL_TRUST_CONFIRM=1`).
fn account_modals(commands: &mut Commands, state: &LauncherState, theme: &UiTheme, top: f32, s: f32) {
    if let Some(c) = &state.server_confirm {
        let body = format!("{} has a new certificate. Trust it only if you expected the change.", c.name);
        super::menu::modal(commands, theme, "Trust the new certificate?", None, &body, &[("Trust it", Act::ConfirmServerAction, true), ("Cancel", Act::CancelServerAction, false)], top, s);
    }
}

/// The variant of `state.screen` HL's widget set depends on (a popup over it or not).
fn hl_confirm(state: &LauncherState) -> bool {
    match state.screen {
        Screen::Servers => state.server_confirm.is_some(),
        _ => state.confirm_delete || state.renaming,
    }
}

/// HL's widgets for the current screen are decoded (requests them; while they load the themed
/// screen shows and the panel keeps polling).
fn hl_ready(hlui: Option<&mut crate::hlui::HlUi>, state: &mut LauncherState) -> bool {
    let Some(ui) = hlui.filter(|_| crate::hlui::enabled()) else { return false };
    let confirm = hl_confirm(state);
    let ok = super::hl_screens::ready(ui, state.screen, confirm);
    let key = (state.screen, confirm);
    let i = match state.hl_settled.iter().position(|s| (s.0, s.1) == key) {
        Some(i) => i,
        None => {
            state.hl_settled.push((key.0, key.1, 0));
            state.hl_settled.len() - 1
        }
    };
    // Ready for one whole frame first (its fonts registered), once per screen; afterwards a
    // rebuild uses the HL screen at once (no themed flash).
    let frames = &mut state.hl_settled[i].2;
    if ok {
        *frames = frames.saturating_add(1);
    }
    // (No redraw request here: this used to mark the panel dirty on every frame the widgets
    // weren't in, so the themed screen was despawned and rebuilt every frame while they loaded
    // — for good if they never came (owner play-test 2026-10-04: buttons that wouldn't take a
    // click, hover lost, the cursor "freezing" over a panel rebuilt under it, and the rebuild
    // cost in every menu frame). `hl_watch` polls instead and redraws once.)
    ok && *frames >= 2
}

/// While a screen is drawn themed for want of HL's widgets: polls them (cheap) and redraws
/// the panel once, when they are in. Warns once if they still aren't after a while.
pub(super) fn hl_watch(mut state: ResMut<LauncherState>, mut hlui: Option<ResMut<crate::hlui::HlUi>>, mut since: Local<Option<(Screen, std::time::Instant, bool)>>) {
    if !state.hl_waiting || state.dirty || !matches!(state.screen, Screen::Character | Screen::Servers | Screen::Settings | Screen::Main) {
        *since = None;
        return;
    }
    if hlui.is_none() || !crate::hlui::enabled() {
        return;
    }
    if hl_ready(hlui.as_deref_mut(), &mut state) {
        info!("launcher: HL's widgets for {:?} are in; redrawing with them", state.screen);
        state.hl_waiting = false;
        state.dirty = true;
        return;
    }
    let screen = state.screen;
    if since.is_none_or(|(s, _, _)| s != screen) {
        *since = Some((screen, std::time::Instant::now(), false));
    }
    let Some((_, t, warned)) = since.as_mut() else { return };
    if !*warned && t.elapsed().as_secs_f32() > 20.0 {
        *warned = true;
        let failed: Vec<String> = hlui.as_ref().map(|u| u.failed.iter().map(|(k, v)| format!("{k}: {v}")).collect()).unwrap_or_default();
        warn!("launcher: HL's widgets for {screen:?} still not loaded after 20 s; the themed screen stays (failed: {failed:?})");
    }
}

fn folder_screen(commands: &mut Commands, panel: Entity, st: &LauncherState, theme: &UiTheme, s: f32) {
    if st.v3 && folder_v3() {
        folder_screen_v3(commands, panel, st, theme, s);
        return;
    }
    let p = palette(theme);
    title(commands, panel, theme, "Choose your Hogwarts Legacy folder", s);
    line(commands, panel, theme, "Steam and Epic are checked automatically; pick the folder yourself if that didn't find it.", 14.0 * s, p.dim);
    let r = row(commands, panel, s);
    button(commands, r, theme, "Browse...", Act::BrowseFolder, false, s);
    line(commands, r, theme, "or type the path below and press Enter", 14.0 * s, p.dim);
    field(commands, panel, theme, &st.folder_typed, r"C:\Program Files (x86)\Steam\steamapps\common\Hogwarts Legacy", Act::FocusFolder, st.focus == Focus::FolderPath, s);
    button(commands, panel, theme, "Use this folder", Act::UseTypedFolder, false, s);
    if !st.status.is_empty() {
        line(commands, panel, theme, &st.status, 14.0 * s, if st.relaunch { p.gold } else { p.error });
    }
}

/// RC83: the v3 folder screen. `OPENHL_FOLDER_V3=0`: RC69's.
fn folder_v3() -> bool {
    shared::social::env_on("OPENHL_FOLDER_V3")
}

/// RC83 (owner: "how does the client find the HL install"): the OpenHL lockup, "Find Hogwarts
/// Legacy", one big Browse… (the native folder dialog; any folder inside or above the install is
/// taken), the path field with Use this folder, and one short line when a folder is refused.
fn folder_screen_v3(commands: &mut Commands, panel: Entity, st: &LauncherState, theme: &UiTheme, s: f32) {
    let col = commands.spawn((Node { flex_direction: FlexDirection::Column, align_items: AlignItems::Center, row_gap: px(14.0 * s), width: percent(100), ..default() }, ChildOf(panel))).id();
    let lock = commands.spawn((Node { flex_direction: FlexDirection::Column, align_items: AlignItems::Center, row_gap: px(6.0 * s), margin: UiRect::bottom(px(6.0 * s)), ..default() }, ChildOf(col))).id();
    for (k, h) in [("mark", 84.0 * s), ("wordmark", 40.0 * s)] {
        if let Some(img) = theme.image(k) {
            let a = theme.size(k).as_vec2();
            commands.spawn((ImageNode::new(img), Node { width: px(h * a.x / a.y.max(1.0)), height: px(h), ..default() }, ChildOf(lock)));
        }
    }
    commands.spawn((theme.text("Find Hogwarts Legacy", 28.0 * s, theme.gold, FontRole::Header), ChildOf(col)));
    let w = 440.0 * s;
    super::menu::btn(commands, col, theme, "Browse", Act::BrowseFolder, super::menu::Btn::Primary, w, 60.0 * s, s);
    super::menu::field(commands, col, theme, &st.folder_typed, r"C:\...\Hogwarts Legacy", Act::FocusFolder, st.focus == Focus::FolderPath, w, s);
    super::menu::btn(commands, col, theme, "Use this folder", Act::UseTypedFolder, super::menu::Btn::Link, 0.0, 0.0, s);
    if !st.status.is_empty() {
        commands.spawn((theme.text(st.status.clone(), 16.0 * s, if st.relaunch { theme.gold } else { theme.error }, FontRole::Body), TextLayout::justify(Justify::Center), ChildOf(col)));
    }
}

/// v2's name screen (`OPENHL_LAUNCHER_V2=1`): a display name for offline play and servers without accounts.
fn login_screen(commands: &mut Commands, panel: Entity, st: &LauncherState, theme: &UiTheme, s: f32) {
    let p = palette(theme);
    title(commands, panel, theme, "Who's playing?", s);
    field(commands, panel, theme, &st.login_name, "display name", Act::FocusLogin, st.focus == Focus::Login, s);
    let r = row(commands, panel, s);
    button(commands, r, theme, "Continue", Act::LoginContinue, true, s);
    button(commands, r, theme, "Quit", Act::Quit, false, s);
    if !st.status.is_empty() {
        line(commands, panel, theme, &st.status, 14.0 * s, p.error);
    }
}

/// Themed fallback of the Forget certificate / Remove server confirmation (HL's popup draws it
/// once its widgets are in, `hl_screens`).
fn server_confirm_themed(commands: &mut Commands, panel: Entity, st: &LauncherState, theme: &UiTheme, s: f32) {
    let p = palette(theme);
    let Some(c) = &st.server_confirm else { return };
    let (t, body) = c.text();
    line(commands, panel, theme, t, 16.0 * s, p.gold);
    line(commands, panel, theme, body, 13.0 * s, p.text);
    let r = row(commands, panel, s);
    button(commands, r, theme, c.confirm_label(), Act::ConfirmServerAction, true, s);
    button(commands, r, theme, "Cancel", Act::CancelServerAction, false, s);
}

fn character_screen(commands: &mut Commands, panel: Entity, st: &LauncherState, theme: &UiTheme, s: f32) {
    let p = palette(theme);
    if st.v3 {
        // (The themed stand-in while HL's widgets load: the same header as theirs.)
        super::menu::header(commands, panel, theme, "Character", s);
    }
    title(commands, panel, theme, if st.login_name.is_empty() { "Choose your character".to_owned() } else { format!("Welcome, {}", st.login_name) }, s);
    let (total, _) = st.slot_counts();
    let used = st.characters.len();
    line(commands, panel, theme, format!("Characters: {used} of {total} slots used. Pick one (it is dressed and animated in the background), then Continue to choose a server."), 14.0 * s, p.dim);
    // M8: the one-time offer to bring this PC's characters onto the account.
    if let Some(a) = st.account.as_ref().filter(|a| !a.import_offer.is_empty()) {
        line(
            commands,
            panel,
            theme,
            format!("Import your {} local character(s) ({}) to this account? This is offered once.", a.import_offer.len(), a.import_offer.join(", ")),
            14.0 * s,
            p.gold,
        );
        let r = row(commands, panel, s);
        button(commands, r, theme, "Import", Act::ImportLocal, true, s);
        button(commands, r, theme, "Skip (don't ask again)", Act::SkipImport, false, s);
    }
    // The slot list: characters, then empty slots (`LauncherState::shown_slots`).
    let shown = st.shown_slots();
    let list = commands
        .spawn((
            CharList,
            Node { flex_direction: FlexDirection::Column, row_gap: px(1.0 * s), margin: UiRect::vertical(px(4.0 * s)), max_height: px(230.0 * s), overflow: Overflow::scroll_y(), ..default() },
            ScrollPosition::default(),
            ChildOf(panel),
        ))
        .id();
    for i in 0..shown {
        if let Some(name) = st.characters.get(i) {
            let label = if st.lacks_family(name) { format!("{name} - Choose a family") } else { name.clone() };
            button(commands, list, theme, &label, Act::SelectCharacter(i), i == st.char_sel, s);
        } else if i < total as usize {
            button(commands, list, theme, "Empty slot - Create new character", Act::NewCharacter, false, s);
        } else {
            line(commands, list, theme, format!("Slot {} - Locked (Membership)", i + 1), 15.0 * s, p.dim);
        }
    }
    let r = row(commands, panel, s);
    if used < total as usize {
        button(commands, r, theme, "Create", Act::NewCharacter, false, s);
    }
    if used > 0 {
        button(commands, r, theme, "Edit", Act::EditCharacter, false, s);
        let del = if st.confirm_delete { "Really delete?" } else { "Delete" };
        button(commands, r, theme, del, Act::DeleteCharacter, st.confirm_delete, s);
        button(commands, r, theme, "Continue", Act::ToPlayMenu, true, s);
    }
    let r2 = row(commands, panel, s);
    button(commands, r2, theme, "Settings", Act::ToSettings, false, s);
    if st.account.is_some() {
        button(commands, r2, theme, "Log out", Act::Logout, false, s);
    } else {
        button(commands, r2, theme, "Back", Act::ToLogin, false, s);
    }
    if !st.status.is_empty() {
        line(commands, panel, theme, &st.status, 14.0 * s, if st.job.is_some() { p.dim } else { p.error });
    }
}


/// The server list's explanation under a server whose certificate changed.
pub(super) const CERT_CHANGED_HELP: &str = "This server's certificate changed since you last connected, so OpenHL won't sign in. Usually the host reset or moved the server; if you trust them, Forget certificate.";

impl LauncherState {
    /// The selected server's last check found a changed certificate.
    pub fn selected_cert_changed(&self) -> bool {
        self.servers.entries.get(self.servers.selected).is_some_and(|e| matches!(self.servers.status.get(&super::servers::key(&e.addr)), Some(super::servers::Status::CertChanged { .. })))
    }
}

fn play_screen(commands: &mut Commands, panel: Entity, st: &LauncherState, theme: &UiTheme, s: f32) {
    let p = palette(theme);
    let who = st.selected_character().unwrap_or_else(|| "(no character)".into());
    title(commands, panel, theme, format!("Ready to play as {who}"), s);
    line(
        commands,
        panel,
        theme,
        if st.online { "Online: joins the server once the world around you is ready." } else { "Offline: the castle, just you." },
        14.0 * s,
        p.dim,
    );
    let r = row(commands, panel, s);
    button(commands, r, theme, "Offline", Act::ToggleOnline, !st.online, s);
    button(commands, r, theme, "Online", Act::ToggleOnline, st.online, s);
    match (&st.account, st.online) {
        // M8: an account plays on the server it logged in to.
        (Some(a), true) => line(commands, panel, theme, format!("Server {} - account {}", a.session.server, a.session.account()), 14.0 * s, p.text),
        (None, true) => field(commands, panel, theme, &st.settings.server_addr, "127.0.0.1:5000", Act::FocusServer, st.focus == Focus::Server, s),
        _ => {}
    }
    let r2 = row(commands, panel, s);
    button(commands, r2, theme, "Play", Act::StartPlay, true, s);
    button(commands, r2, theme, "Change character", Act::ToCharacter, false, s);
    button(commands, r2, theme, "Settings", Act::ToSettings, false, s);
    button(commands, r2, theme, "Quit", Act::Quit, false, s);
    if !st.status.is_empty() {
        line(commands, panel, theme, &st.status, 14.0 * s, p.error);
    }
}


// ---------------------------------------------------------------------------
// The folder app (first run without a detected install)
// ---------------------------------------------------------------------------

#[derive(Resource, Clone)]
struct RelaunchSink(std::sync::Arc<std::sync::atomic::AtomicBool>);

/// Runs the folder screen as its own small app. Returns whether a folder was validated and
/// saved (the caller then relaunches `openhl`, which opens the real launcher).
pub(super) fn run_folder_app(settings: super::Settings, test: Option<TestMode>, reason: Option<String>) -> anyhow::Result<bool> {
    let relaunch = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut state = LauncherState::new(Screen::Folder, settings, test);
    state.status = reason.unwrap_or_default();
    let mut app = App::new();
    app.add_plugins(DefaultPlugins.set(AssetPlugin { meta_check: AssetMetaCheck::Never, ..default() }).set(crate::render::render_plugin()).set(WindowPlugin {
        // RC83: a capture run's folder window opens like every other one (unfocused, at the
        // bottom, minimised with OPENHL_CAPTURE_START_MINIMISED=1); it used to open a normal window.
        primary_window: Some(Window { title: "OpenHL".into(), resolution: (1280u32, 720u32).into(), ..crate::play::capture_window() }),
        ..default()
    }))
    .add_plugins(crate::ui_theme::UiThemePlugin)
    // Services `--launcher-test folder --screenshot` (`shoot`): without it the capture is never taken and the test never exits.
    .add_plugins((crate::shot::ShotPlugin, crate::winfocus::WinFocusPlugin, crate::monitor_guard::MonitorGuardPlugin))
    .insert_resource(ClearColor(Color::BLACK))
    .insert_resource(state)
    .insert_resource(RelaunchSink(relaunch.clone()))
    .add_systems(Startup, super::flush_early_logs)
    .add_systems(Startup, |mut commands: Commands| {
        commands.spawn(Camera2d);
    })
    // (`shell::reveal` fades the screen-change overlay `redraw` spawns: without it the folder
    // screen sat under an opaque box for good, rc69 and before.)
    .add_systems(Update, (folder_root, keyboard, clicks, redraw, super::menu::btn_visuals, super::shell::reveal, folder_exit, folder_test).chain());
    app.run();
    Ok(relaunch.load(std::sync::atomic::Ordering::SeqCst))
}

fn folder_root(mut commands: Commands, theme: Res<UiTheme>, mut done: Local<bool>, windows: Query<&Window>) {
    if *done || !theme.settled() {
        return;
    }
    *done = true;
    let s = ui_scale(windows.iter().next());
    let root = commands
        .spawn(Node { width: percent(100), height: percent(100), align_items: AlignItems::Center, justify_content: JustifyContent::Center, ..default() })
        .id();
    let panel = ui_theme::spawn_panel(
        &mut commands,
        root,
        &theme,
        Node { width: px(680.0 * s), flex_direction: FlexDirection::Column, padding: UiRect::all(px(28.0 * s)), row_gap: px(8.0 * s), ..default() },
    );
    commands.entity(panel).insert(PanelSlot);
}

fn folder_exit(state: Res<LauncherState>, sink: Res<RelaunchSink>, mut exit: MessageWriter<AppExit>) {
    if state.relaunch && state.test.is_none() {
        sink.0.store(true, std::sync::atomic::Ordering::SeqCst);
        exit.write(AppExit::Success);
    }
    if state.request == Some(Request::Quit) {
        exit.write(AppExit::Success);
    }
}

fn folder_test(mut commands: Commands, state: Res<LauncherState>, time: Res<Time<Real>>, mut exit: MessageWriter<AppExit>, mut shot: Local<bool>, captured: Local<std::sync::Arc<std::sync::atomic::AtomicBool>>) {
    let Some(test) = &state.test else { return };
    if *shot {
        if captured.load(std::sync::atomic::Ordering::SeqCst) {
            exit.write(AppExit::Success);
        }
        return;
    }
    if time.elapsed_secs() < test.exit_after {
        return;
    }
    *shot = true;
    shoot(&mut commands, test.screenshot.clone(), captured.clone());
}

/// Saves a screenshot of the window to `path`; `flag` is set once it's on disk.
pub(super) fn shoot(commands: &mut Commands, path: PathBuf, flag: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(d);
    }
    info!("launcher: screenshot -> {}", path.display());
    crate::shot::request(commands, path, move |_| flag.store(true, std::sync::atomic::Ordering::SeqCst));
}
