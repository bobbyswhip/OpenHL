//! Economy Stage D (docs/design/economy.md §6.1): the player-to-player **trade window**, on HL's
//! own shop screen (`UI_BP_Vendor`; HL has no trade screen), and the net side of trade and Owl
//! Post shared by windowed players and headless bots.
//!
//! - **Net** ([`TradeNetPlugin`], also headless): sends [`TradeRequest`] / [`MailRequest`]s queued by
//!   keys, chat lines and bot steps ([`command`]: `/trade ...`, `/owl ...`, see
//!   `shared::trade::parse_command`), keeps the server's last [`TradeSync`] ([`TradeView`]) and
//!   [`MailList`] (`super::owlpost::MailView`), and logs each change (the bot harness reads it).
//! - **Screen** (windowed): `T` invites the nearest player within `shared::trade::TRADE_RANGE_M` (or
//!   accepts an invitation). While a trade is open, HL's vendor screen shows it: the first tab
//!   lists both offers as two `UI_BP_Vendor_ItemGroup`s (theirs, yours: click twice to take one
//!   back), the second your bag (click twice to offer one); HL's nav buttons *Accept* / *Confirm*
//!   (or `Enter`), `G` / `H` add / remove [`GOLD_STEP`] galleons, `Esc` cancels. Refusals show in
//!   HL's error banner. The server decides everything.

use std::sync::Mutex;

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use lightyear::prelude::*;
use shared::{
    inventory::ItemStack,
    net::{PlayerName, ReliableChannel},
    trade::{Command, MailArrived, MailList, MailRequest, Offer, Pick, TRADE_MAX_STACKS, TRADE_RANGE_M, TradePhase, TradeRequest, TradeSync},
};

use super::HlUi;
use super::anim::HlAnimPlayer;

/// Letters taken from one inbox answer, and each letter's text (the server's own cap).
const MAX_LETTERS: usize = 200;
const LETTER_CHARS: usize = shared::trade::MAIL_MAX_TEXT;
use super::build::{HlInstance, desired_size, set_shown, set_text, set_tint, spawn_widget};
use super::vendor::{CATEGORIES, ICON_BUTTON, ITEM_GROUP, LEGEND_ITEM, NAV_BUTTON, VENDOR, bind_icon, category_of};
use crate::camera::{InputBlocked, LocalPlayer};
use crate::inventory::PlayerInventory;
use crate::net::NetClient;
use crate::ui_theme::UiTheme;

/// Galleons per `G` / `H` press.
pub const GOLD_STEP: u32 = 10;
const STRIDE: usize = 4;

/// Commands from chat lines, keys and bot steps, sent by [`net_io`].
static OUT: Mutex<Vec<Command>> = Mutex::new(Vec::new());

/// Queues a `/trade ...` or `/owl ...` line; `false` if it is neither. `/owl write [name] [text]`
/// opens a letter on this window's offer grid ([`LetterDraft`]).
pub fn command(line: &str) -> bool {
    if let Some(rest) = write_line(line) {
        let mut w = rest.splitn(2, char::is_whitespace);
        let to = w.next().filter(|n| !n.is_empty()).map(str::to_owned);
        write_letter(to, w.next().unwrap_or("").trim().to_owned());
        return true;
    }
    match shared::trade::parse_command(line) {
        // UI-fix pass (RC59 gate): `/owl list` (and the `owl list` bot step) opens the Owl Post page
        // with the inbox, as `/owl` does; it only asked for the list before.
        Some(Command::Mail(MailRequest::List)) if owl_list_opens() => {
            push(Command::OpenPost);
            true
        }
        Some(c) => {
            push(c);
            true
        }
        None => false,
    }
}

/// `OPENHL_OWL_LIST_OPENS=0`: `/owl list` only asks for the inbox (RC59).
pub fn owl_list_opens() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_OWL_LIST_OPENS"))
}

/// `OPENHL_OWL_REPLY_BLOCK=0`: `W` in the Owl Post leaves input to the page's own close (RC59).
pub fn reply_keeps_block() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_OWL_REPLY_BLOCK"))
}

pub fn push(c: Command) {
    OUT.lock().unwrap_or_else(|e| e.into_inner()).push(c);
}

/// Guidance pass (fun-review backlog 3): a letter being written on this window's offer grid (HL has no
/// letter-writing screen). The first tab is the parcel, the second the bag (click twice to add one);
/// `G` / `H` add or remove galleons; `Enter` (or *Send*) posts it as the same `MailRequest::Send` the
/// `/owl send` line makes (the server checks the post office, postage and the parcel); `Esc` drops it.
/// Opened by `/owl write [name] [text]` or `W` on a letter in the Owl Post (a reply).
#[derive(Resource, Default, Clone, Debug, PartialEq)]
pub struct LetterDraft {
    /// The recipient (`None`: no letter being written).
    pub to: Option<String>,
    pub text: String,
    pub parcel: Offer,
}

static WRITE: Mutex<Option<(Option<String>, String)>> = Mutex::new(None);

/// `/owl write ...`'s arguments, if `line` is one.
fn write_line(line: &str) -> Option<&str> {
    let l = line.trim().strip_prefix('/')?;
    let (head, rest) = l.split_once(char::is_whitespace).unwrap_or((l, ""));
    let rest = rest.trim_start();
    let (sub, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    ((head.eq_ignore_ascii_case("owl") || head.eq_ignore_ascii_case("owlpost")) && sub.eq_ignore_ascii_case("write") && super::project::interact_enabled()).then_some(args.trim())
}

/// Opens a letter to `to` (`None`: your last trading partner) with `text` on the next frame.
pub fn write_letter(to: Option<String>, text: String) {
    *WRITE.lock().unwrap_or_else(|e| e.into_inner()) = Some((to, text));
}

/// The `MailSend` a draft posts (`None`: no recipient, or nothing to send).
pub fn letter_of(d: &LetterDraft) -> Option<shared::trade::MailSend> {
    let to = d.to.clone().filter(|t| !t.trim().is_empty())?;
    let text = if d.text.trim().is_empty() && d.parcel.items.is_empty() && d.parcel.gold == 0 { return None } else { d.text.clone() };
    Some(shared::trade::MailSend { to, text, items: d.parcel.items.clone(), gold: d.parcel.gold, cod: 0 })
}

/// The trade as the server last described it.
#[derive(Resource, Default)]
pub struct TradeView {
    pub sync: TradeSync,
    /// Real seconds when `sync` arrived (the freeze counts down from it).
    pub at: f32,
    /// Committed trades this session.
    pub done: u32,
}

impl TradeView {
    pub fn open(&self) -> bool {
        matches!(self.sync.phase, TradePhase::Open | TradePhase::Locked)
    }

    pub fn freeze_left(&self, now: f32) -> f32 {
        (self.sync.freeze_ms as f32 / 1000.0 - (now - self.at)).max(0.0)
    }
}

/// Headless and windowed: the net side of trade and Owl Post.
pub struct TradeNetPlugin;

impl Plugin for TradeNetPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<TradeView>().init_resource::<super::owlpost::MailView>().add_systems(Update, net_io.in_set(crate::net::NetSet));
    }
}

/// Collect / return requests for a [`Pick`] of the inbox.
fn picked(list: Option<&MailList>, p: &Pick, ret: bool) -> Vec<i64> {
    let letters = list.map(|l| l.letters.as_slice()).unwrap_or_default();
    let eligible = letters.iter().filter(|m| !ret || (m.kind == "letter" && m.cod > 0) || matches!(p, Pick::Id(_)));
    match p {
        Pick::Id(id) => vec![*id],
        Pick::First => eligible.take(1).map(|m| m.id).collect(),
        Pick::All => eligible.map(|m| m.id).collect(),
    }
}

// RC58 econ-netfix: lightyear inserts a `MessageSender<M>` on the link as soon as it exists, but a
// `MessageReceiver<M>` only when the first `M` arrives, so senders and receivers are separate
// queries: one tuple query over both never matched before the server's first answer (which
// it only sends in reply to a request), and no request ever left.
#[allow(clippy::type_complexity)]
pub(crate) fn net_io(
    time: Res<Time<Real>>,
    mut view: ResMut<TradeView>,
    mut mail: ResMut<super::owlpost::MailView>,
    mut client: Query<(&mut MessageSender<TradeRequest>, &mut MessageSender<MailRequest>), (With<NetClient>, With<Connected>)>,
    mut trx: Query<&mut MessageReceiver<TradeSync>, With<NetClient>>,
    mut mrx: Query<&mut MessageReceiver<MailList>, With<NetClient>>,
    mut arx: Query<&mut MessageReceiver<MailArrived>, With<NetClient>>,
) {
    let now = time.elapsed_secs();
    // Server and player text: cleaned and capped on arrival (docs/design/security.md "Server text").
    use shared::untrusted::{display_block, display_text};
    for mut s in trx.iter_mut().flat_map(|mut rx| rx.receive().collect::<Vec<_>>()) {
        s.partner = display_text(&s.partner, shared::untrusted::PLAYER_NAME_CHARS);
        s.reason = display_text(&s.reason, 300);
        let prev = view.sync.phase;
        info!(
            "trade: {:?} with {:?} (mine {} g + {} stack(s), theirs {} g + {} stack(s), accepted {:?}, confirmed {:?}){}",
            s.phase,
            s.partner,
            s.mine.gold,
            s.mine.items.len(),
            s.theirs.gold,
            s.theirs.items.len(),
            s.accepted,
            s.confirmed,
            if s.reason.is_empty() { String::new() } else { format!(": {}", s.reason) }
        );
        if s.phase == TradePhase::Done && prev != TradePhase::Done {
            view.done += 1;
            info!("trade: done #{} with {}", view.done, s.partner);
        }
        // A bare refusal keeps the open trade on screen (the server re-sends it with the reason).
        view.sync = s;
        view.at = now;
    }
    for mut l in mrx.iter_mut().flat_map(|mut rx| rx.receive().collect::<Vec<_>>()) {
        l.reason = display_text(&l.reason, 300);
        l.letters.truncate(MAX_LETTERS);
        for m in &mut l.letters {
            m.from = display_text(&m.from, shared::untrusted::PLAYER_NAME_CHARS);
            m.text = display_block(&m.text, LETTER_CHARS, 40);
            m.kind = display_text(&m.kind, 32);
        }
        info!("owlpost: {} letter(s){}{}", l.letters.len(), if l.at_post { " (at the post)" } else { "" }, if l.reason.is_empty() { String::new() } else { format!(": {}", l.reason) });
        for m in &l.letters {
            info!("owlpost:   #{} {} from {}: {} g, cod {}, {} stack(s), {:?}", m.id, m.kind, m.from, m.gold, m.cod, m.items.len(), m.text.chars().take(40).collect::<String>());
        }
        mail.list = Some(l);
        mail.at = now;
    }
    let arrived: Vec<MailArrived> = arx
        .iter_mut()
        .flat_map(|mut rx| rx.receive().collect::<Vec<_>>())
        .take(16)
        .map(|a| MailArrived { from: display_text(&a.from, shared::untrusted::PLAYER_NAME_CHARS) })
        .collect();
    // Not connected yet: requests stay queued in `OUT` until the link is up.
    let Ok((mut ttx, mut mtx)) = client.single_mut() else {
        mail.arrived.extend(arrived.into_iter().map(|a| a.from));
        return;
    };
    for a in arrived {
        info!("owlpost: an owl arrived from {}", a.from);
        mail.arrived.push(a.from);
        mtx.send::<ReliableChannel>(MailRequest::List);
    }
    let cmds = std::mem::take(&mut *OUT.lock().unwrap_or_else(|e| e.into_inner()));
    for c in cmds {
        match c {
            Command::Trade(r) => {
                info!("trade: sending {r:?}");
                ttx.send::<ReliableChannel>(r);
            }
            Command::Mail(r) => {
                info!("owlpost: sending {r:?}");
                mtx.send::<ReliableChannel>(r);
            }
            Command::Collect(p) => {
                for id in picked(mail.list.as_ref(), &p, false) {
                    mtx.send::<ReliableChannel>(MailRequest::Collect(id));
                }
            }
            Command::Return(p) => {
                for id in picked(mail.list.as_ref(), &p, true) {
                    mtx.send::<ReliableChannel>(MailRequest::Return(id));
                }
            }
            Command::OpenPost => {
                mail.open = true;
                mtx.send::<ReliableChannel>(MailRequest::List);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The screen (windowed)
// ---------------------------------------------------------------------------

#[derive(Resource, Default)]
pub struct HlTradeUi {
    /// The bag tab (else the two offers).
    pub bag: bool,
    pub selected: Option<String>,
    root: Option<Entity>,
    inst: Option<(Entity, HlInstance)>,
    key: u64,
    built_scale: f32,
    error_shown_at: f32,
    /// Built for a letter ([`LetterDraft`]), not a trade.
    letter: bool,
}

#[derive(Component)]
struct TradeRoot;

/// What a click does.
#[derive(Component, Clone, Debug)]
enum TAct {
    Item { id: String, mine: bool },
    Tab(bool),
    Accept,
    Confirm,
}

/// HL's nav buttons on the bar: (tab or action, its instance).
#[derive(Component)]
struct NavEntry(TAct, HlInstance);

pub fn register(app: &mut App) {
    app.init_resource::<HlTradeUi>().init_resource::<TradeView>().init_resource::<LetterDraft>().init_resource::<super::owlpost::MailView>().add_systems(Update, (keys, build, refresh, clicks, error_banner).chain().in_set(crate::net::NetSet));
}

/// The nearest other player within range (name).
fn nearest_player(me: &Query<&GlobalTransform, With<LocalPlayer>>, others: &Query<(&GlobalTransform, &PlayerName), Without<LocalPlayer>>) -> Option<String> {
    let at = me.single().ok()?.translation();
    others.iter().map(|(g, n)| (g.translation().distance(at), n.0.clone())).filter(|(d, _)| *d <= TRADE_RANGE_M).min_by(|a, b| a.0.total_cmp(&b.0)).map(|x| x.1)
}

/// Your offer with `id` changed by `delta` (bounded by what you carry).
fn edit_offer(offer: &Offer, inv: &PlayerInventory, id: &str, delta: i64) -> Offer {
    let mut o = offer.clone();
    let carried = inv.items.iter().find(|s| s.id == id).map_or(0, |s| s.qty) as i64;
    match o.items.iter().position(|s| s.id == id) {
        Some(i) => {
            let q = (o.items[i].qty as i64 + delta).clamp(0, carried) as u32;
            if q == 0 {
                o.items.remove(i);
            } else {
                o.items[i].qty = q;
            }
        }
        None if delta > 0 && carried > 0 && o.items.len() < TRADE_MAX_STACKS => o.items.push(ItemStack { id: id.to_owned(), qty: delta.min(carried) as u32 }),
        None => {}
    }
    o
}

#[allow(clippy::too_many_arguments)]
fn keys(
    keys: Res<ButtonInput<KeyCode>>,
    view: Res<TradeView>,
    inv: Res<PlayerInventory>,
    mut ui: ResMut<HlTradeUi>,
    mut blocked: ResMut<InputBlocked>,
    mut was_open: Local<bool>,
    me: Query<&GlobalTransform, With<LocalPlayer>>,
    others: Query<(&GlobalTransform, &PlayerName), Without<LocalPlayer>>,
    mut hl: ResMut<HlUi>,
    mut draft: ResMut<LetterDraft>,
) {
    if let Some((to, text)) = WRITE.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let to = to.or_else(|| (!view.sync.partner.is_empty()).then(|| view.sync.partner.clone()));
        if to.is_some() {
            *draft = LetterDraft { to, text, parcel: Offer::default() };
        } else {
            info!("owlpost: /owl write needs a name (no recent trading partner)");
        }
    }
    let letter = draft.to.is_some() && !view.open();
    if letter {
        for n in [VENDOR, ITEM_GROUP, ICON_BUTTON, NAV_BUTTON, LEGEND_ITEM] {
            hl.request(n);
        }
        if !*was_open {
            blocked.0 = true;
            *was_open = true;
            ui.bag = true;
            ui.selected = None;
        }
        if keys.just_pressed(KeyCode::Escape) {
            *draft = LetterDraft::default();
            blocked.0 = false;
            *was_open = false;
            return;
        }
        if keys.just_pressed(KeyCode::Tab) {
            ui.bag = !ui.bag;
            ui.selected = None;
        }
        if keys.just_pressed(KeyCode::Enter)
            && let Some(m) = letter_of(&draft)
        {
            push(Command::Mail(MailRequest::Send(m)));
            *draft = LetterDraft::default();
            blocked.0 = false;
            *was_open = false;
            return;
        }
        if keys.just_pressed(KeyCode::KeyG) {
            draft.parcel.gold = draft.parcel.gold.saturating_add(GOLD_STEP).min(inv.money);
        } else if keys.just_pressed(KeyCode::KeyH) {
            draft.parcel.gold = draft.parcel.gold.saturating_sub(GOLD_STEP);
        }
        return;
    }
    let open = view.open();
    if open != *was_open {
        blocked.0 = open;
        *was_open = open;
        if open {
            ui.bag = false;
            ui.selected = None;
        }
    }
    if open {
        for n in [VENDOR, ITEM_GROUP, ICON_BUTTON, NAV_BUTTON, LEGEND_ITEM] {
            hl.request(n);
        }
        if keys.just_pressed(KeyCode::Escape) {
            push(Command::Trade(TradeRequest::Cancel));
        }
        if keys.just_pressed(KeyCode::Tab) {
            ui.bag = !ui.bag;
            ui.selected = None;
        }
        if keys.just_pressed(KeyCode::Enter) {
            push(Command::Trade(if view.sync.accepted.0 { TradeRequest::Confirm } else { TradeRequest::Accept }));
        }
        let gold = if keys.just_pressed(KeyCode::KeyG) {
            view.sync.mine.gold.saturating_add(GOLD_STEP).min(inv.money)
        } else if keys.just_pressed(KeyCode::KeyH) {
            view.sync.mine.gold.saturating_sub(GOLD_STEP)
        } else {
            view.sync.mine.gold
        };
        if gold != view.sync.mine.gold {
            push(Command::Trade(TradeRequest::Offer(Offer { gold, ..view.sync.mine.clone() })));
        }
        return;
    }
    if !keys.just_pressed(KeyCode::KeyT) || blocked.0 {
        return;
    }
    if view.sync.phase == TradePhase::Invited {
        push(Command::Trade(TradeRequest::Respond { accept: true }));
    } else if let Some(name) = nearest_player(&me, &others) {
        push(Command::Trade(TradeRequest::Invite(name)));
    }
}

fn window_scale(ui: &HlUi, win: &Query<&Window, With<PrimaryWindow>>) -> (f32, f32) {
    match win.single() {
        Ok(w) => (ui.dpi_scale(crate::shot::view_size(w), w.scale_factor()), w.scale_factor()),
        Err(_) => (1.0, 1.0),
    }
}

fn build(mut commands: Commands, view: Res<TradeView>, draft: Res<LetterDraft>, mut state: ResMut<HlTradeUi>, mut ui: ResMut<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>) {
    let (scale, phys) = window_scale(&ui, &win);
    let letter = draft.to.is_some() && !view.open();
    let open = view.open() || letter;
    // A letter and a trade build different buttons: rebuild on the switch.
    if state.inst.is_some() && state.letter != letter {
        if let Some(r) = state.root.take() {
            commands.entity(r).despawn();
        }
        state.inst = None;
    }
    state.letter = letter;
    if !open || (state.inst.is_some() && (scale - state.built_scale).abs() > 0.01) {
        if let Some(r) = state.root.take() {
            commands.entity(r).despawn();
        }
        state.inst = None;
        if !open {
            return;
        }
    }
    if state.inst.is_some() || !theme.settled() || [VENDOR, ITEM_GROUP, ICON_BUTTON, NAV_BUTTON, LEGEND_ITEM].iter().any(|n| ui.ready(n).is_none()) || !super::build::keys_ready(&mut ui, &["Enter", "Tab", "G", "H", "Esc"]) {
        return;
    }
    let root = commands
        .spawn((TradeRoot, Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(500), Name::new("HL trade screen")))
        .id();
    let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, VENDOR, Some(root), None, scale, phys) else { return };
    let mut player = HlAnimPlayer::default();
    for a in ["FadeIn_Shop", "FadeIn_ShopRB", "UI_BP_BackgroundSmoke_Vendor/FadeIn_SmokeFluid_RB", "UI_BP_BackgroundSmoke_Vendor/FadeIn_SmokeFluid_Vortex"] {
        player.play(&inst, a, false);
    }
    commands.entity(holder).insert(player);
    // HL's nav bar: the two tabs, then Accept and Confirm.
    if let Some(list) = inst.get("NavBarHorizontal/CategoryListH") {
        let size = desired_size(&ui, NAV_BUTTON).max(Vec2::new(120.0, 50.0));
        let navs: Vec<(TAct, &str, &str)> = if letter {
            vec![(TAct::Tab(false), "", "Letter"), (TAct::Tab(true), "Menu_Inventory", "Inventory"), (TAct::Accept, "", "Send")]
        } else {
            vec![(TAct::Tab(false), "", "Trade"), (TAct::Tab(true), "Menu_Inventory", "Inventory"), (TAct::Accept, "", "Accept"), (TAct::Confirm, "", "Confirm")]
        };
        for (act, key, fallback) in navs {
            let node = Node { width: px(size.x * scale), height: px(size.y * scale), margin: UiRect::horizontal(px(6.0 * scale)), ..default() };
            if let Some((_, b)) = spawn_widget(&mut commands, &ui, &theme, NAV_BUTTON, Some(list), Some(node), scale, phys) {
                if let Some(t) = b.get("TheText") {
                    let label = if key.is_empty() { fallback } else { ui.loc(key).unwrap_or(fallback) };
                    set_text(&mut commands, t, label.to_uppercase());
                }
                if let Some(btn) = b.get("TheButton") {
                    commands.entity(btn).insert(act.clone());
                }
                commands.spawn((NavEntry(act, b), Node { display: Display::None, ..default() }, ChildOf(root)));
            }
        }
    }
    if let Some(panel) = inst.get("Legend/ParentLegendPanel") {
        let entries: [(&[&str], &str); 4] = if letter {
            [(&["Enter"], "Send"), (&["Tab"], "Letter · Inventory"), (&["G", "H"], "Galleons"), (&["Esc"], ui.loc("Menu_Cancel").unwrap_or("Cancel"))]
        } else {
            [(&["Enter"], "Accept"), (&["Tab"], "Trade · Inventory"), (&["G", "H"], "Galleons"), (&["Esc"], ui.loc("Menu_Cancel").unwrap_or("Cancel"))]
        };
        for (keys, label) in entries {
            if let Some((_, l)) = spawn_widget(&mut commands, &ui, &theme, LEGEND_ITEM, Some(panel), Some(Node { margin: UiRect::horizontal(px(12.0 * scale)), ..default() }), scale, phys) {
                super::build::bind_legend(&mut commands, &ui, &l, keys, label, scale);
            }
        }
    }
    for hide in ["VendorShopIcon", "itemDetails"] {
        if let Some(e) = inst.get(hide) {
            set_shown(&mut commands, e, false);
        }
    }
    state.root = Some(root);
    state.inst = Some((holder, inst));
    state.built_scale = scale;
    state.key = 0;
}

fn hash_of(h: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut s = std::collections::hash_map::DefaultHasher::new();
    h.hash(&mut s);
    s.finish()
}

/// The status word over the lists.
fn status(view: &TradeView, now: f32) -> String {
    let s = &view.sync;
    match (s.phase, s.accepted, s.confirmed) {
        (TradePhase::Locked, _, (true, _)) => "Confirmed".into(),
        (TradePhase::Locked, ..) if view.freeze_left(now) > 0.0 => format!("Locked {:.0}", view.freeze_left(now).ceil()),
        (TradePhase::Locked, ..) => "Confirm".into(),
        (_, (true, _), _) => "Accepted".into(),
        (_, (false, true), _) => format!("{} accepted", s.partner),
        _ => "Offer".into(),
    }
}

#[allow(clippy::too_many_arguments)]
fn refresh(
    mut commands: Commands,
    time: Res<Time<Real>>,
    view: Res<TradeView>,
    mut state: ResMut<HlTradeUi>,
    mut ui: ResMut<HlUi>,
    theme: Res<UiTheme>,
    inv: Res<PlayerInventory>,
    win: Query<&Window, With<PrimaryWindow>>,
    navs: Query<&NavEntry>,
    children: Query<&Children>,
    draft: Res<LetterDraft>,
) {
    let Some((_, inst)) = state.inst.clone() else { return };
    let (scale, phys) = window_scale(&ui, &win);
    // A letter shows as a trade with nobody: the parcel is "my offer".
    let letter_sync;
    let s = if state.letter {
        letter_sync = TradeSync { partner: format!("Owl to {}", draft.to.clone().unwrap_or_default()), mine: draft.parcel.clone(), ..default() };
        &letter_sync
    } else {
        &view.sync
    };
    let bag: Vec<(String, u32)> = inv.items.iter().filter(|i| i.id != shared::inventory::FLOO_POWDER_ID).map(|i| (i.id.clone(), i.qty)).collect();
    ui.request_icons(bag.iter().map(|r| r.0.as_str()).chain(s.theirs.items.iter().map(|i| i.id.as_str())));
    let icons = bag.iter().filter(|r| ui.icon(&r.0).is_some()).count() + s.theirs.items.iter().filter(|r| ui.icon(&r.id).is_some()).count();
    let now = time.elapsed_secs();
    let key = hash_of((state.bag, &state.selected, s, &bag, inv.money, icons, status(&view, now), (scale * 100.0) as i32, &draft.text));
    if key == state.key {
        return;
    }
    state.key = key;
    if let Some(e) = inst.get("VendorShopName") {
        set_text(&mut commands, e, s.partner.clone());
    }
    if let Some(e) = inst.get("categoryText") {
        let line = if state.letter { if draft.text.is_empty() { "Owl Post".to_owned() } else { draft.text.clone() } } else { status(&view, now) };
        set_text(&mut commands, e, line);
    }
    if let Some(e) = inst.get("MoneyBar/GalleonsText") {
        set_text(&mut commands, e, inv.money.to_string());
    }
    if let Some(sw) = inst.get("ContentSwitcher") {
        super::anim::set_switcher(&mut commands, &children, sw, if state.bag { 1 } else { 0 });
    }
    for n in &navs {
        let on = match n.0 {
            TAct::Tab(b) => b == state.bag,
            TAct::Accept => s.accepted.0,
            TAct::Confirm => s.confirmed.0,
            TAct::Item { .. } => false,
        };
        for h in ["highlight", "highlightBack"] {
            if let Some(e) = n.1.get(h) {
                set_shown(&mut commands, e, on);
            }
        }
    }
    // Lists: the offers (theirs, yours) or the bag by HL's categories.
    let list_name = if state.bag { "PlayerVerticalBox" } else { "VendorVerticalBox" };
    let Some(list) = inst.get(list_name) else { return };
    commands.entity(list).despawn_children();
    let groups: Vec<(String, Vec<(String, u32)>, bool)> = if state.bag {
        let mut g: Vec<(String, Vec<(String, u32)>, bool)> = vec![];
        for cat in CATEGORIES {
            let items: Vec<(String, u32)> = bag.iter().filter(|r| category_of(&r.0) == *cat).cloned().collect();
            if !items.is_empty() {
                g.push((ui.loc(cat).unwrap_or(cat).to_owned(), items, true));
            }
        }
        g
    } else {
        let me = ui.loc("Menu_You").unwrap_or("You").to_owned();
        let accepted = ui.loc("UI_Accepted").or_else(|| ui.loc("Accepted")).unwrap_or("Accepted").to_owned();
        let sides = [(s.partner.clone(), &s.theirs, s.accepted.1, false), (me, &s.mine, s.accepted.0, true)];
        sides
            .into_iter()
            .filter(|side| !state.letter || side.3)
            .map(|(name, o, ok, mine)| {
                // Each side reads on its own: who, the gold only when some is offered, and their accept.
                let mut label = name;
                if o.gold > 0 {
                    label.push_str(&format!(" · {} g", o.gold));
                }
                if ok && !state.letter {
                    label.push_str(&format!(" · {accepted}"));
                }
                (label, o.items.iter().map(|i| (i.id.clone(), i.qty)).collect(), mine)
            })
            .collect()
    };
    // The offers (not the bag, not a letter): one row per item, its icon and then its name and count, so what is on
    // the table reads without selecting anything (HL's vendor grid shows icons only; trailer review 2026-12-02).
    let rows_view = !state.bag && !state.letter;
    let cell = desired_size(&ui, ICON_BUTTON).max(Vec2::splat(64.0));
    let gap = 8.0;
    for (label, items, mine) in groups {
        let stride = if rows_view { 1 } else { STRIDE };
        let rows = items.len().div_ceil(stride).max(1);
        let height = 40.0 + rows as f32 * (cell.y + gap) + 16.0;
        let Some((_, g)) = spawn_widget(&mut commands, &ui, &theme, ITEM_GROUP, Some(list), Some(Node { width: percent(100), height: px(height * scale), flex_shrink: 0.0, ..default() }), scale, phys) else { continue };
        if let Some(t) = g.get("ItemCategoryLabel") {
            set_text(&mut commands, t, label);
        }
        let Some(grid) = g.get("ItemGrid") else { continue };
        commands.entity(grid).entry::<Node>().and_modify(move |mut n| {
            n.display = Display::Grid;
            n.grid_template_columns = if rows_view {
                vec![RepeatedGridTrack::px(1, cell.x * scale), RepeatedGridTrack::flex(1, 1.0)]
            } else {
                vec![RepeatedGridTrack::px(STRIDE as u16, cell.x * scale)]
            };
            n.grid_auto_rows = vec![GridTrack::px(cell.y * scale)];
            n.grid_template_rows = vec![];
            n.column_gap = px(gap * scale);
            n.row_gap = px(gap * scale);
        });
        for (k, (id, qty)) in items.iter().enumerate() {
            let node = Node { grid_row: GridPlacement::start((k / stride + 1) as i16), grid_column: GridPlacement::start((k % stride + 1) as i16), width: px(cell.x * scale), height: px(cell.y * scale), ..default() };
            if rows_view {
                let name = ui.item_name(id).unwrap_or(id.as_str());
                let text = if *qty > 1 { format!("{name}  ×{qty}") } else { name.to_owned() };
                commands.spawn((
                    Text::new(text),
                    TextFont { font: bevy::text::FontSource::Handle(theme.body.clone().unwrap_or_default()), font_size: (30.0 * scale).into(), ..default() },
                    TextColor(theme.text),
                    Node { grid_row: GridPlacement::start((k + 1) as i16), grid_column: GridPlacement::start(2), align_self: AlignSelf::Center, margin: UiRect::left(px(16.0 * scale)), ..default() },
                    ChildOf(grid),
                ));
            }
            let Some((_, b)) = spawn_widget(&mut commands, &ui, &theme, ICON_BUTTON, Some(grid), Some(node), scale, phys) else { continue };
            bind_icon(&mut commands, &ui, &theme, &b, id, *qty, state.selected.as_deref() == Some(id.as_str()));
            // Offered from the bag: dim what is already all on the table.
            if state.bag && s.mine.items.iter().any(|o| o.id == *id && o.qty >= *qty)
                && let Some(e) = b.get("TheImage")
            {
                set_tint(&mut commands, e, Color::srgba(1.0, 1.0, 1.0, 0.4));
            }
            if let Some(btn) = b.get("TheButton") {
                commands.entity(btn).insert(TAct::Item { id: id.clone(), mine });
            }
        }
    }
}

fn clicks(q: Query<(&Interaction, &TAct), Changed<Interaction>>, mut state: ResMut<HlTradeUi>, view: Res<TradeView>, inv: Res<PlayerInventory>, mut draft: ResMut<LetterDraft>) {
    for (i, act) in &q {
        if *i != Interaction::Pressed {
            continue;
        }
        // A letter: the parcel takes the clicks, Send posts it.
        if state.letter {
            match act {
                TAct::Item { id, mine: true } if state.selected.as_deref() == Some(id.as_str()) => {
                    let delta = if state.bag { 1 } else { -1 };
                    draft.parcel = edit_offer(&draft.parcel, &inv, id, delta);
                    continue;
                }
                TAct::Accept => {
                    if let Some(m) = letter_of(&draft) {
                        push(Command::Mail(MailRequest::Send(m)));
                        *draft = LetterDraft::default();
                    }
                    continue;
                }
                _ => {}
            }
        }
        match act {
            TAct::Item { id, mine } => {
                if state.selected.as_deref() != Some(id.as_str()) {
                    state.selected = Some(id.clone());
                } else if *mine {
                    // Bag: offer one more; your offer: take one back. Their items only select.
                    let delta = if state.bag { 1 } else { -1 };
                    push(Command::Trade(TradeRequest::Offer(edit_offer(&view.sync.mine, &inv, id, delta))));
                }
            }
            TAct::Tab(b) => {
                state.bag = *b;
                state.selected = None;
            }
            TAct::Accept => push(Command::Trade(TradeRequest::Accept)),
            TAct::Confirm => push(Command::Trade(TradeRequest::Confirm)),
        }
    }
}

/// A refusal shows in HL's error banner (`ErrorMessageOverlay` + `TriggerErrorMessage`).
fn error_banner(mut commands: Commands, mut state: ResMut<HlTradeUi>, view: Res<TradeView>, mut players: Query<&mut HlAnimPlayer>) {
    let Some((holder, inst)) = state.inst.clone() else { return };
    if view.sync.reason.is_empty() || view.at <= state.error_shown_at {
        return;
    }
    state.error_shown_at = view.at;
    if let Some(e) = inst.get("ErrorMessageText") {
        set_text(&mut commands, e, view.sync.reason.clone());
    }
    if let Some(e) = inst.get("ErrorMessageOverlay") {
        set_shown(&mut commands, e, true);
    }
    if let Ok(mut p) = players.get_mut(holder) {
        p.play(&inst, "TriggerErrorMessage", false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_follow_the_bag() {
        let inv = PlayerInventory { money: 50, items: vec![ItemStack { id: "Wiggenweld".into(), qty: 2 }], ..default() };
        let o = edit_offer(&Offer::default(), &inv, "Wiggenweld", 1);
        assert_eq!(o.items, vec![ItemStack { id: "Wiggenweld".into(), qty: 1 }]);
        let o = edit_offer(&edit_offer(&o, &inv, "Wiggenweld", 1), &inv, "Wiggenweld", 1);
        assert_eq!(o.items[0].qty, 2, "never more than carried");
        assert!(edit_offer(&Offer { items: vec![ItemStack { id: "Wiggenweld".into(), qty: 1 }], gold: 0 }, &inv, "Wiggenweld", -1).items.is_empty());
        assert!(edit_offer(&Offer::default(), &inv, "Spider_Fang", 1).items.is_empty(), "not carried");
    }

    #[test]
    fn picks_from_the_inbox() {
        let m = |id, kind: &str, cod| shared::trade::MailEntry { id, kind: kind.into(), cod, ..default() };
        let l = MailList { letters: vec![m(1, "letter", 0), m(2, "letter", 30), m(3, "cod_payment", 0)], ..default() };
        assert_eq!(picked(Some(&l), &Pick::All, false), vec![1, 2, 3]);
        assert_eq!(picked(Some(&l), &Pick::First, true), vec![2], "return: the first COD letter");
        assert_eq!(picked(None, &Pick::First, false), Vec::<i64>::new());
    }

    /// Guidance pass: `/owl write` opens a draft; a draft posts as the `/owl send` request would.
    #[test]
    fn letters_from_the_offer_grid() {
        assert_eq!(write_line("/owl write Ada thanks for the fangs"), Some("Ada thanks for the fangs"));
        assert_eq!(write_line("/owl write"), Some(""));
        assert_eq!(write_line("/owl send Ada hi"), None);
        assert!(command("/owl write Ada thanks"));
        assert_eq!(WRITE.lock().unwrap().take(), Some((Some("Ada".to_owned()), "thanks".to_owned())));
        let inv = PlayerInventory { money: 50, items: vec![ItemStack { id: "Spider_Fang".into(), qty: 3 }], ..default() };
        let mut d = LetterDraft { to: Some("Ada".into()), ..default() };
        assert!(letter_of(&d).is_none(), "an empty letter isn't sent");
        d.parcel = edit_offer(&d.parcel, &inv, "Spider_Fang", 1);
        d.parcel.gold = 10;
        let m = letter_of(&d).unwrap();
        assert_eq!((m.to.as_str(), m.items.len(), m.gold, m.cod), ("Ada", 1, 10, 0));
        assert_eq!(shared::trade::parse_command("/owl send Ada Spider_Fang:1 g:10").map(|c| matches!(c, Command::Mail(MailRequest::Send(_)))), Some(true), "the same request as the chat line");
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((net_io, keys, build, refresh, clicks, error_banner));
        s.initialize(&mut world).unwrap();
    }
}
