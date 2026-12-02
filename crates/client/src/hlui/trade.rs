//! Economy Stage D (docs/design/economy.md §6.1): the player-to-player **trade window** (HL has no
//! trade screen), and the net side of trade and Owl Post shared by windowed players and headless bots.
//!
//! - **Net** ([`TradeNetPlugin`], also headless): sends [`TradeRequest`] / [`MailRequest`]s queued by
//!   keys, chat lines and bot steps ([`command`]: `/trade ...`, `/owl ...`, see
//!   `shared::trade::parse_command`), keeps the server's last [`TradeSync`] ([`TradeView`]) and
//!   [`MailList`] (`super::owlpost::MailView`), and logs each change (the bot harness reads it).
//! - **Screen** (windowed): `T` invites the nearest player within `shared::trade::TRADE_RANGE_M` (or
//!   accepts an invitation). An open trade is one panel sized to its content, on HL's details-panel
//!   frame (as `ui_theme::spawn_panel`, drawn finer): your offer on the left, theirs on the right, each headed by
//!   the player's name and that side's step (*Accepted*, *Confirmed*), one row per item (HL's icon
//!   button, name, count) and the galleons. Your bag sits beside it (click an item twice to offer
//!   one, click an offered one twice to take one back; `Tab` hides it). The panel's button (or
//!   `Enter`) accepts, then confirms once the offers have stood frozen (the button counts down;
//!   frozen offers drop the bag and the editing keys). `G` / `H` add / remove [`GOLD_STEP`]
//!   galleons, `Esc` cancels. Refusals show on the panel's last line. The server decides everything.
//! - A **letter** (`/owl write`) still uses HL's shop screen (`UI_BP_Vendor`): parcel and bag tabs.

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
use super::build::{HlInstance, desired_size, set_opacity, set_shown, set_text, set_tint, spawn_widget};
use super::vendor::{CATEGORIES, ICON_BUTTON, ITEM_GROUP, LEGEND_ITEM, NAV_BUTTON, VENDOR, bind_icon, category_of};
use crate::camera::{InputBlocked, LocalPlayer};
use crate::inventory::PlayerInventory;
use crate::net::NetClient;
use crate::ui_theme::{FontRole, UiTheme};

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
    /// The bag shows (a trade: beside the offers; a letter: the bag tab, else the parcel).
    pub bag: bool,
    pub selected: Option<String>,
    /// The selected item is the bag's (else an offered one).
    selected_bag: bool,
    // A letter, on HL's shop screen.
    root: Option<Entity>,
    inst: Option<(Entity, HlInstance)>,
    key: u64,
    built_scale: f32,
    // A trade, on its own panel.
    trade_root: Option<Entity>,
    trade_key: u64,
    trade_scale: f32,
    /// The panel button's label and the notice line (updated every frame: the freeze counts down).
    action_text: Option<Entity>,
    notice_text: Option<Entity>,
    /// The bag's scroll, kept across rebuilds.
    bag_scroll: f32,
}

#[derive(Component)]
struct TradeRoot;

/// The bag's scrolling grid.
#[derive(Component)]
struct BagGrid;

/// What a click does.
#[derive(Component, Clone, Debug)]
enum TAct {
    /// An item: in the bag (`bag`) or on the table (`mine`: yours).
    Item { id: String, mine: bool, bag: bool },
    Tab(bool),
    Accept,
    Confirm,
}

/// HL's nav buttons on the bar: (tab or action, its instance).
#[derive(Component)]
struct NavEntry(TAct, HlInstance);

/// HL's text button (the trade panel's Accept / Confirm).
const MENU_BUTTON: &str = "UI_BP_MenuTextButton";
/// The HL widgets the trade panel is built from.
const TRADE_WIDGETS: [&str; 3] = [ICON_BUTTON, LEGEND_ITEM, MENU_BUTTON];
/// The galleons' icon id (HL's).
const GALLEONS: &str = "Galleons";
/// Seconds a refusal stays on the panel's last line.
const NOTICE_S: f32 = 6.0;

// The trade panel, in design units (HL's 1080p layout; scaled by `HlUi::dpi_scale`).
/// One side's column.
const COL_W: f32 = 380.0;
/// Between the columns (each side of the hairline).
const COL_GAP: f32 = 20.0;
/// Clear of the frame's corners (64 mask px at [`FRAME_K`]).
const PAD_X: f32 = 36.0;
const PAD_Y: f32 = 28.0;
/// HL's details-panel masks are 256 px with a quarter-width border: drawn at half size (at 1080p) the
/// double line stays fine instead of a wide blurred band.
const FRAME_K: f32 = 0.5;
/// One offered row (its icon is square).
const ROW_H: f32 = 56.0;
const ROW_GAP: f32 = 8.0;
/// The panel's top edge (fixed: rows grow it downward, nothing jumps).
const PANEL_TOP: f32 = 170.0;
const BAG_COLS: usize = 5;
const BAG_CELL: f32 = 72.0;
const BAG_GAP: f32 = 8.0;
const BAG_PAD: f32 = 20.0;
/// Six rows of the bag; more scroll.
const BAG_MAX_H: f32 = 6.0 * (BAG_CELL + BAG_GAP);
/// Between the bag and the offers.
const BAG_SPACE: f32 = 24.0;
/// Characters before a name is cut with "…" (a side's name, an item's).
const NAME_CHARS: usize = 18;
const ITEM_CHARS: usize = 24;

fn panel_w() -> f32 {
    2.0 * COL_W + 2.0 * COL_GAP + 1.0 + 2.0 * PAD_X
}

fn bag_w() -> f32 {
    BAG_COLS as f32 * BAG_CELL + (BAG_COLS - 1) as f32 * BAG_GAP + 2.0 * BAG_PAD
}

pub fn register(app: &mut App) {
    app.init_resource::<HlTradeUi>()
        .init_resource::<TradeView>()
        .init_resource::<LetterDraft>()
        .init_resource::<super::owlpost::MailView>()
        .add_systems(Update, (keys, build, refresh, trade_screen, clicks).chain().in_set(crate::net::NetSet));
}

/// `s` cut to `max` characters, ending in "…" when cut.
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
    t.truncate(t.trim_end().len());
    t.push('…');
    t
}

/// One line of an offer: the item (`None`: the galleons), its name and its count.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    id: Option<String>,
    name: String,
    count: String,
}

/// An offer's lines: each item (named by `name_of`, its count when more than one), then the galleons if any.
fn rows_of(o: &Offer, name_of: impl Fn(&str) -> String) -> Vec<Row> {
    let mut rows: Vec<Row> = o.items.iter().filter(|i| i.qty > 0).map(|i| Row { id: Some(i.id.clone()), name: clip(&name_of(&i.id), ITEM_CHARS), count: if i.qty > 1 { format!("×{}", i.qty) } else { String::new() } }).collect();
    if o.gold > 0 {
        rows.push(Row { id: None, name: name_of(GALLEONS), count: o.gold.to_string() });
    }
    rows
}

/// A side's step beside its name: (accepted, confirmed).
fn mark(accepted: bool, confirmed: bool) -> Option<&'static str> {
    if confirmed {
        Some("Confirmed")
    } else if accepted {
        Some("Accepted")
    } else {
        None
    }
}

/// The panel's button: its label, whether it can be pressed, and what it sends.
fn action(view: &TradeView, now: f32) -> (String, bool, TAct) {
    let s = &view.sync;
    let left = view.freeze_left(now);
    match s.phase {
        TradePhase::Locked if s.confirmed.0 => ("Confirmed".into(), false, TAct::Confirm),
        TradePhase::Locked if left > 0.0 => (format!("Confirm {:.0}", left.ceil()), false, TAct::Confirm),
        TradePhase::Locked => ("Confirm".into(), true, TAct::Confirm),
        _ if s.accepted.0 => ("Accepted".into(), false, TAct::Accept),
        // Nothing on the table yet: the server would refuse.
        _ => ("Accept".into(), !(s.mine.is_empty() && s.theirs.is_empty()), TAct::Accept),
    }
}

/// The server's last refusal, while it is fresh (first letter capitalised).
fn notice(view: &TradeView, now: f32) -> Option<String> {
    let r = view.sync.reason.trim();
    if r.is_empty() || now - view.at > NOTICE_S {
        return None;
    }
    let mut c = r.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect())
}

/// The key hints: (keys, label). Frozen offers can't change: only confirm and cancel.
fn legend(frozen: bool, cancel: &str) -> Vec<(&'static [&'static str], String)> {
    let mut v: Vec<(&'static [&'static str], String)> = vec![(&["Enter"], if frozen { "Confirm" } else { "Accept" }.to_owned())];
    if !frozen {
        v.push((&["Tab"], "Inventory".to_owned()));
        v.push((&["G", "H"], "Galleons".to_owned()));
    }
    v.push((&["Esc"], cancel.to_owned()));
    v
}

/// How far right the offers move so the bag (left of them) stays on screen (logical px).
fn bag_shift(view_w: f32, scale: f32) -> f32 {
    let free = (view_w - panel_w() * scale) / 2.0;
    let need = (bag_w() + BAG_SPACE + 16.0) * scale;
    2.0 * (need - free).max(0.0)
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
            // The bag shows from the start: offering is the first thing a trade needs.
            ui.bag = true;
            ui.selected = None;
            ui.bag_scroll = 0.0;
        }
    }
    if open {
        for n in TRADE_WIDGETS {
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
        // Frozen offers can't change (the server refuses): the keys rest with their hints.
        let frozen = view.sync.phase == TradePhase::Locked;
        let gold = if frozen {
            view.sync.mine.gold
        } else if keys.just_pressed(KeyCode::KeyG) {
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

/// A letter on HL's shop screen (a trade has its own panel: [`trade_screen`]).
fn build(mut commands: Commands, view: Res<TradeView>, draft: Res<LetterDraft>, mut state: ResMut<HlTradeUi>, mut ui: ResMut<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>) {
    let (scale, phys) = window_scale(&ui, &win);
    let open = draft.to.is_some() && !view.open();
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
        .spawn((TradeRoot, Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(500), Name::new("HL letter screen")))
        .id();
    let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, VENDOR, Some(root), None, scale, phys) else { return };
    let mut player = HlAnimPlayer::default();
    for a in ["FadeIn_Shop", "FadeIn_ShopRB", "UI_BP_BackgroundSmoke_Vendor/FadeIn_SmokeFluid_RB", "UI_BP_BackgroundSmoke_Vendor/FadeIn_SmokeFluid_Vortex"] {
        player.play(&inst, a, false);
    }
    commands.entity(holder).insert(player);
    // HL's nav bar: the two tabs, then Send.
    if let Some(list) = inst.get("NavBarHorizontal/CategoryListH") {
        let size = desired_size(&ui, NAV_BUTTON).max(Vec2::new(120.0, 50.0));
        let navs: [(TAct, &str, &str); 3] = [(TAct::Tab(false), "", "Letter"), (TAct::Tab(true), "Menu_Inventory", "Inventory"), (TAct::Accept, "", "Send")];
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
        let entries: [(&[&str], &str); 4] = [(&["Enter"], "Send"), (&["Tab"], "Letter · Inventory"), (&["G", "H"], "Galleons"), (&["Esc"], ui.loc("Menu_Cancel").unwrap_or("Cancel"))];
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

/// The letter on HL's shop screen: the parcel or the bag.
#[allow(clippy::too_many_arguments)]
fn refresh(
    mut commands: Commands,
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
    let s = TradeSync { partner: format!("Owl to {}", draft.to.clone().unwrap_or_default()), mine: draft.parcel.clone(), ..default() };
    let bag: Vec<(String, u32)> = inv.items.iter().filter(|i| i.id != shared::inventory::FLOO_POWDER_ID).map(|i| (i.id.clone(), i.qty)).collect();
    ui.request_icons(bag.iter().map(|r| r.0.as_str()));
    let icons = bag.iter().filter(|r| ui.item_icon(&r.0).is_some()).count();
    let key = hash_of((state.bag, &state.selected, &s, &bag, inv.money, icons, (scale * 100.0) as i32, &draft.text));
    if key == state.key {
        return;
    }
    state.key = key;
    if let Some(e) = inst.get("VendorShopName") {
        set_text(&mut commands, e, s.partner.clone());
    }
    if let Some(e) = inst.get("categoryText") {
        set_text(&mut commands, e, if draft.text.is_empty() { "Owl Post".to_owned() } else { draft.text.clone() });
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
    // The bag by HL's categories, or the parcel.
    let list_name = if state.bag { "PlayerVerticalBox" } else { "VendorVerticalBox" };
    let Some(list) = inst.get(list_name) else { return };
    commands.entity(list).despawn_children();
    let groups: Vec<(String, Vec<(String, u32)>)> = if state.bag {
        CATEGORIES
            .iter()
            .map(|cat| (ui.loc(cat).unwrap_or(cat).to_owned(), bag.iter().filter(|r| category_of(&r.0) == *cat).cloned().collect::<Vec<_>>()))
            .filter(|g| !g.1.is_empty())
            .collect()
    } else {
        let mut label = ui.loc("Menu_You").unwrap_or("You").to_owned();
        if s.mine.gold > 0 {
            label.push_str(&format!(" · {} g", s.mine.gold));
        }
        vec![(label, s.mine.items.iter().map(|i| (i.id.clone(), i.qty)).collect())]
    };
    let cell = desired_size(&ui, ICON_BUTTON).max(Vec2::splat(64.0));
    let gap = 8.0;
    for (label, items) in groups {
        let rows = items.len().div_ceil(STRIDE).max(1);
        let height = 40.0 + rows as f32 * (cell.y + gap) + 16.0;
        let Some((_, g)) = spawn_widget(&mut commands, &ui, &theme, ITEM_GROUP, Some(list), Some(Node { width: percent(100), height: px(height * scale), flex_shrink: 0.0, ..default() }), scale, phys) else { continue };
        if let Some(t) = g.get("ItemCategoryLabel") {
            set_text(&mut commands, t, label);
        }
        let Some(grid) = g.get("ItemGrid") else { continue };
        commands.entity(grid).entry::<Node>().and_modify(move |mut n| {
            n.display = Display::Grid;
            n.grid_template_columns = vec![RepeatedGridTrack::px(STRIDE as u16, cell.x * scale)];
            n.grid_auto_rows = vec![GridTrack::px(cell.y * scale)];
            n.grid_template_rows = vec![];
            n.column_gap = px(gap * scale);
            n.row_gap = px(gap * scale);
        });
        for (k, (id, qty)) in items.iter().enumerate() {
            let node = Node { grid_row: GridPlacement::start((k / STRIDE + 1) as i16), grid_column: GridPlacement::start((k % STRIDE + 1) as i16), width: px(cell.x * scale), height: px(cell.y * scale), ..default() };
            let Some((_, b)) = spawn_widget(&mut commands, &ui, &theme, ICON_BUTTON, Some(grid), Some(node), scale, phys) else { continue };
            bind_icon(&mut commands, &ui, &theme, &b, id, *qty, state.selected.as_deref() == Some(id.as_str()));
            // Dim what is already all in the parcel.
            if state.bag && s.mine.items.iter().any(|o| o.id == *id && o.qty >= *qty)
                && let Some(e) = b.get("TheImage")
            {
                set_tint(&mut commands, e, Color::srgba(1.0, 1.0, 1.0, 0.4));
            }
            if let Some(btn) = b.get("TheButton") {
                commands.entity(btn).insert(TAct::Item { id: id.clone(), mine: true, bag: state.bag });
            }
        }
    }
}

/// HL's icon button for `id` in a `size`-square holder under `parent` (count in its corner when `qty` > 1).
#[allow(clippy::too_many_arguments)]
fn icon(commands: &mut Commands, ui: &HlUi, theme: &UiTheme, parent: Entity, id: Option<&str>, qty: u32, selected: bool, size: f32, scale: f32, phys: f32) -> Option<(Entity, HlInstance)> {
    let cell = desired_size(ui, ICON_BUTTON).max(Vec2::splat(64.0));
    let holder = Node { width: px(size * scale), height: px(size * scale), flex_shrink: 0.0, ..default() };
    let (h, b) = spawn_widget(commands, ui, theme, ICON_BUTTON, Some(parent), Some(holder), scale * size / cell.x, phys)?;
    match id {
        Some(id) => bind_icon(commands, ui, theme, &b, id, qty, selected),
        // An empty slot: HL's bare frame, faint.
        None => {
            bind_icon(commands, ui, theme, &b, "", 1, false);
            set_opacity(commands, h, 0.35);
        }
    }
    Some((h, b))
}

/// HL's details panel (`ui_theme::spawn_panel`'s colour and double outline) with the outline's slices
/// drawn at [`FRAME_K`] × `scale` and an even fill inside it (HL's back mask is feathered unevenly,
/// which read as a gap inside the frame on one side); `frame` is the outline's opacity. Returns the
/// panel (content goes under it).
fn hl_panel(commands: &mut Commands, parent: Entity, theme: &UiTheme, node: Node, scale: f32, frame: f32) -> Entity {
    let m = Vec4::splat(theme.params.panel_margin);
    let fine = |mut img: ImageNode| {
        if let NodeImageMode::Sliced(s) = &mut img.image_mode {
            s.max_corner_scale = FRAME_K * scale;
        }
        img
    };
    let id = commands.spawn((node, ChildOf(parent))).id();
    let inset = px(6.0 * scale);
    commands.spawn((Node { position_type: PositionType::Absolute, left: inset, right: inset, top: inset, bottom: inset, ..default() }, BackgroundColor(theme.panel_a), Pickable::IGNORE, ChildOf(id)));
    if let Some(img) = theme.sliced("panel_frame", m, theme.gold.with_alpha(frame)) {
        commands.spawn((fine(img), Node { position_type: PositionType::Absolute, left: px(0), right: px(0), top: px(0), bottom: px(0), ..default() }, Pickable::IGNORE, ChildOf(id)));
    }
    id
}

/// Text on one line (cut by [`clip`] before it gets here).
fn one_line() -> TextLayout {
    TextLayout { linebreak: bevy::text::LineBreak::NoWrap, ..default() }
}

/// The trade window: one panel (yours, theirs, the button and the notice line), your bag beside it,
/// and the key hints at the bottom right as on HL's screens. Rebuilt when what it shows changes; the
/// button's countdown and the notice update every frame.
#[allow(clippy::too_many_arguments)]
fn trade_screen(
    mut commands: Commands,
    time: Res<Time<Real>>,
    view: Res<TradeView>,
    mut state: ResMut<HlTradeUi>,
    mut ui: ResMut<HlUi>,
    theme: Res<UiTheme>,
    inv: Res<PlayerInventory>,
    win: Query<&Window, With<PrimaryWindow>>,
    scrolls: Query<&bevy::ui::ScrollPosition, With<BagGrid>>,
) {
    let (scale, phys) = window_scale(&ui, &win);
    let open = view.open();
    if !open || (state.trade_root.is_some() && (scale - state.trade_scale).abs() > 0.01) {
        if let Some(r) = state.trade_root.take() {
            commands.entity(r).despawn();
        }
        (state.trade_key, state.action_text, state.notice_text) = (0, None, None);
        if !open {
            return;
        }
    }
    if let Ok(p) = scrolls.single() {
        state.bag_scroll = p.0.y;
    }
    let s = &view.sync;
    let now = time.elapsed_secs();
    let frozen = s.phase == TradePhase::Locked;
    let show_bag = state.bag && !frozen;
    let bag: Vec<(String, u32)> = inv.items.iter().filter(|i| i.id != shared::inventory::FLOO_POWDER_ID).map(|i| (i.id.clone(), i.qty)).collect();
    let ids: Vec<&str> = bag.iter().map(|r| r.0.as_str()).chain(s.mine.items.iter().chain(&s.theirs.items).map(|i| i.id.as_str())).chain([GALLEONS]).collect();
    ui.request_icons(ids.iter().copied());
    if !theme.settled() || TRADE_WIDGETS.iter().any(|n| ui.ready(n).is_none()) || !super::build::keys_ready(&mut ui, &["Enter", "Tab", "G", "H", "Esc"]) {
        return;
    }
    let (label, enabled, act) = action(&view, now);
    let icons = ids.iter().filter(|id| ui.item_icon(id).is_some()).count();
    let view_w = win.single().map(|w| crate::shot::view_size(w).x).unwrap_or(1920.0);
    let key = hash_of(((show_bag, &state.selected, state.selected_bag), (&s.partner, &s.mine, &s.theirs, s.accepted, s.confirmed, frozen, enabled), (&bag, inv.money, icons, (scale * 100.0) as i32, view_w as i32)));
    if key != state.trade_key {
        state.trade_key = key;
        state.trade_scale = scale;
        let root = match state.trade_root {
            Some(r) => {
                commands.entity(r).despawn_children();
                r
            }
            None => {
                // A light scrim: the offers read over any scene, the partner stays in view.
                let r = commands
                    .spawn((TradeRoot, Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.3)), GlobalZIndex(500), Name::new("HL trade screen")))
                    .id();
                state.trade_root = Some(r);
                r
            }
        };
        let u = |v: f32| px(v * scale);
        let shift = if show_bag { bag_shift(view_w, scale) } else { 0.0 };
        let center = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), right: px(0), top: u(PANEL_TOP), justify_content: JustifyContent::Center, ..default() }, ChildOf(root))).id();
        // Frozen: the outline turns full gold (the offers are what will change hands).
        let panel = hl_panel(&mut commands, center, &theme, Node { flex_direction: FlexDirection::Column, width: u(panel_w()), padding: UiRect::axes(u(PAD_X), u(PAD_Y)), row_gap: u(14.0), margin: UiRect::left(px(shift)), ..default() }, scale, if frozen { 1.0 } else { 0.5 });
        let hair = theme.gold.with_alpha(0.3);
        let cols = commands.spawn((Node { flex_direction: FlexDirection::Row, column_gap: u(COL_GAP), ..default() }, ChildOf(panel))).id();
        let me = ui.loc("Menu_You").unwrap_or("You").to_owned();
        let name_of = |id: &str| ui.item_name(id).map(str::to_owned).unwrap_or_else(|| crate::inventory::display_label(id));
        let sides = [(me, &s.mine, s.accepted.0, s.confirmed.0, true), (s.partner.clone(), &s.theirs, s.accepted.1, s.confirmed.1, false)];
        for (k, (name, offer, accepted, confirmed, mine)) in sides.into_iter().enumerate() {
            if k == 1 {
                commands.spawn((Node { width: px(1.0_f32.max(scale)), ..default() }, BackgroundColor(hair), ChildOf(cols)));
            }
            let col = commands.spawn((Node { flex_direction: FlexDirection::Column, width: u(COL_W), row_gap: u(ROW_GAP), ..default() }, ChildOf(cols))).id();
            let head = commands.spawn((Node { flex_direction: FlexDirection::Row, justify_content: JustifyContent::SpaceBetween, align_items: AlignItems::Center, height: u(36.0), ..default() }, ChildOf(col))).id();
            let step = mark(accepted, confirmed);
            let name_color = if step.is_some() { theme.gold } else { theme.text };
            commands.spawn((theme.text(clip(&name, NAME_CHARS).to_uppercase(), 26.0 * scale, name_color, FontRole::Header), one_line(), ChildOf(head)));
            if let Some(m) = step {
                commands.spawn((theme.text(m.to_uppercase(), 17.0 * scale, theme.gold, FontRole::Header), one_line(), ChildOf(head)));
            }
            commands.spawn((Node { height: px(1.0_f32.max(scale)), margin: UiRect::bottom(u(4.0)), ..default() }, BackgroundColor(hair), ChildOf(col)));
            let rows = rows_of(offer, &name_of);
            if rows.is_empty() {
                let row = commands.spawn((Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, height: u(ROW_H), ..default() }, ChildOf(col))).id();
                icon(&mut commands, &ui, &theme, row, None, 1, false, ROW_H, scale, phys);
            }
            for r in rows {
                let row = commands.spawn((Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: u(14.0), height: u(ROW_H), ..default() }, ChildOf(col))).id();
                let id = r.id.as_deref().unwrap_or(GALLEONS);
                let picked = mine && !state.selected_bag && r.id.is_some() && state.selected.as_deref() == Some(id);
                if let Some((_, b)) = icon(&mut commands, &ui, &theme, row, Some(id), 1, picked, ROW_H, scale, phys)
                    && mine
                    && !frozen
                    && r.id.is_some()
                    && let Some(btn) = b.get("TheButton")
                {
                    commands.entity(btn).insert(TAct::Item { id: id.to_owned(), mine: true, bag: false });
                }
                commands.spawn((theme.text(r.name, 22.0 * scale, theme.text, FontRole::Body), one_line(), Node { flex_grow: 1.0, flex_shrink: 1.0, min_width: px(0), overflow: Overflow::clip(), ..default() }, ChildOf(row)));
                let count_color = if r.id.is_none() { theme.gold } else { theme.dim };
                commands.spawn((theme.text(r.count, 22.0 * scale, count_color, FontRole::Body), one_line(), Node { flex_shrink: 0.0, ..default() }, ChildOf(row)));
            }
        }
        // The last line: a refusal on the left, the button on the right.
        commands.spawn((Node { height: px(1.0_f32.max(scale)), margin: UiRect::top(u(6.0)), ..default() }, BackgroundColor(hair), ChildOf(panel)));
        let foot = commands.spawn((Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: u(20.0), min_height: u(54.0), ..default() }, ChildOf(panel))).id();
        let note = commands.spawn((theme.text("", 18.0 * scale, theme.error, FontRole::Body), Node { flex_grow: 1.0, flex_shrink: 1.0, ..default() }, ChildOf(foot))).id();
        state.notice_text = Some(note);
        state.action_text = None;
        let holder = Node { width: u(230.0), height: u(54.0), flex_shrink: 0.0, ..default() };
        if let Some((h, b)) = spawn_widget(&mut commands, &ui, &theme, MENU_BUTTON, Some(foot), Some(holder), scale, phys) {
            if let Some(t) = b.get("TheText") {
                set_text(&mut commands, t, label.to_uppercase());
                state.action_text = Some(t);
                if enabled {
                    set_tint(&mut commands, t, theme.gold);
                }
            }
            if !enabled {
                set_opacity(&mut commands, h, 0.45);
            } else if let Some(btn) = b.get("TheButton") {
                commands.entity(btn).insert(act);
            }
        }
        // The bag, left of the offers, top-aligned with them.
        if show_bag {
            let bp = hl_panel(
                &mut commands,
                panel,
                &theme,
                Node { position_type: PositionType::Absolute, right: percent(100), top: px(0), margin: UiRect::right(u(BAG_SPACE)), width: u(bag_w()), flex_direction: FlexDirection::Column, padding: UiRect::all(u(BAG_PAD)), row_gap: u(12.0), ..default() },
                scale,
                0.5,
            );
            let head = commands.spawn((Node { flex_direction: FlexDirection::Row, justify_content: JustifyContent::SpaceBetween, align_items: AlignItems::Center, height: u(36.0), ..default() }, ChildOf(bp))).id();
            commands.spawn((theme.text(ui.loc("Menu_Inventory").unwrap_or("Inventory").to_uppercase(), 22.0 * scale, theme.text, FontRole::Header), one_line(), ChildOf(head)));
            let purse = commands.spawn((Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: u(6.0), ..default() }, ChildOf(head))).id();
            commands.spawn((theme.text(inv.money.to_string(), 22.0 * scale, theme.gold, FontRole::Body), one_line(), ChildOf(purse)));
            if let Some(img) = ui.icon(GALLEONS) {
                commands.spawn((ImageNode::new(img), Node { width: u(28.0), height: u(28.0), ..default() }, ChildOf(purse)));
            }
            commands.spawn((Node { height: px(1.0_f32.max(scale)), ..default() }, BackgroundColor(hair), ChildOf(bp)));
            let grid = commands
                .spawn((
                    Node { display: Display::Grid, grid_template_columns: vec![RepeatedGridTrack::px(BAG_COLS as u16, BAG_CELL * scale)], grid_auto_rows: vec![GridTrack::px(BAG_CELL * scale)], column_gap: u(BAG_GAP), row_gap: u(BAG_GAP), max_height: u(BAG_MAX_H), overflow: Overflow::scroll_y(), ..default() },
                    bevy::ui::ScrollPosition(Vec2::new(0.0, state.bag_scroll)),
                    bevy::ui::RelativeCursorPosition::default(),
                    super::anim::HlScroll,
                    BagGrid,
                    ChildOf(bp),
                ))
                .id();
            for (id, qty) in &bag {
                let picked = state.selected_bag && state.selected.as_deref() == Some(id.as_str());
                let Some((h, b)) = icon(&mut commands, &ui, &theme, grid, Some(id), *qty, picked, BAG_CELL, scale, phys) else { continue };
                // All of it already offered: faint, like HL's sold-out stock.
                if s.mine.items.iter().any(|o| o.id == *id && o.qty >= *qty) {
                    set_opacity(&mut commands, h, 0.4);
                }
                if let Some(btn) = b.get("TheButton") {
                    commands.entity(btn).insert(TAct::Item { id: id.clone(), mine: true, bag: true });
                }
            }
        }
        // HL's key hints, bottom right as on its own screens.
        let hints = commands.spawn((Node { position_type: PositionType::Absolute, right: u(48.0), bottom: u(24.0), flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: u(24.0), ..default() }, ChildOf(root))).id();
        for (keys, text) in legend(frozen, ui.loc("Menu_Cancel").unwrap_or("Cancel")) {
            if let Some((_, l)) = spawn_widget(&mut commands, &ui, &theme, LEGEND_ITEM, Some(hints), Some(Node::default()), scale, phys) {
                super::build::bind_legend(&mut commands, &ui, &l, keys, &text, scale);
            }
        }
    }
    // Every frame: the button's countdown and the notice line.
    if let Some(t) = state.action_text {
        set_text(&mut commands, t, label.to_uppercase());
    }
    if let Some(t) = state.notice_text {
        set_text(&mut commands, t, notice(&view, now).unwrap_or_default());
    }
}

fn clicks(q: Query<(&Interaction, &TAct), Changed<Interaction>>, mut state: ResMut<HlTradeUi>, view: Res<TradeView>, inv: Res<PlayerInventory>, mut draft: ResMut<LetterDraft>) {
    for (i, act) in &q {
        if *i != Interaction::Pressed {
            continue;
        }
        // A letter: the parcel takes the clicks, Send posts it.
        if state.inst.is_some() && !view.open() {
            match act {
                TAct::Item { id, bag, .. } if state.selected.as_deref() == Some(id.as_str()) => {
                    draft.parcel = edit_offer(&draft.parcel, &inv, id, if *bag { 1 } else { -1 });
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
            TAct::Item { id, mine, bag } => {
                if state.selected.as_deref() != Some(id.as_str()) || state.selected_bag != *bag {
                    state.selected = Some(id.clone());
                    state.selected_bag = *bag;
                } else if *mine {
                    // Bag: offer one more; your offer: take one back.
                    push(Command::Trade(TradeRequest::Offer(edit_offer(&view.sync.mine, &inv, id, if *bag { 1 } else { -1 }))));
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

    fn view(phase: TradePhase, accepted: (bool, bool), confirmed: (bool, bool), freeze_ms: u32) -> TradeView {
        TradeView { sync: TradeSync { phase, partner: "Bea".into(), accepted, confirmed, freeze_ms, ..default() }, at: 10.0, done: 0 }
    }

    /// Long names are cut with "…" (never past the budget); short ones stay whole.
    #[test]
    fn names_fit_their_column() {
        assert_eq!(clip("Moonstone", ITEM_CHARS), "Moonstone");
        let long = clip("Exceptionally Long Wiggenweld Potion of the Ages", ITEM_CHARS);
        assert_eq!(long.chars().count(), ITEM_CHARS);
        assert!(long.ends_with('…') && !long.ends_with(" …"), "{long}");
        assert_eq!(clip(&"W".repeat(32), NAME_CHARS).chars().count(), NAME_CHARS, "a 32-character player name");
        assert_eq!(clip("", 4), "");
    }

    /// One row per item (its count only when more than one), then the galleons; nothing for an empty offer.
    #[test]
    fn offers_read_as_rows() {
        let o = Offer { items: vec![ItemStack { id: "Moonstone".into(), qty: 5 }, ItemStack { id: "Maxima".into(), qty: 1 }], gold: 20 };
        let rows = rows_of(&o, |id| id.to_uppercase());
        assert_eq!(rows.iter().map(|r| (r.id.as_deref(), r.name.as_str(), r.count.as_str())).collect::<Vec<_>>(), [(Some("Moonstone"), "MOONSTONE", "×5"), (Some("Maxima"), "MAXIMA", ""), (None, "GALLEONS", "20")]);
        assert!(rows_of(&Offer::default(), str::to_owned).is_empty());
        // A full offer: every stack and the galleons, each on its own row.
        let full = Offer { items: (0..TRADE_MAX_STACKS).map(|i| ItemStack { id: format!("Item{i}"), qty: 2 }).collect(), gold: 5 };
        assert_eq!(rows_of(&full, str::to_owned).len(), TRADE_MAX_STACKS + 1);
    }

    /// Each side's step, and the one button through the trade: accept, wait out the freeze, confirm.
    #[test]
    fn the_button_follows_the_trade() {
        assert_eq!(mark(false, false), None);
        assert_eq!(mark(true, false), Some("Accepted"));
        assert_eq!(mark(true, true), Some("Confirmed"));
        let a = |v: &TradeView, now: f32| {
            let (l, on, _) = action(v, now);
            (l, on)
        };
        assert_eq!(a(&view(TradePhase::Open, (false, false), (false, false), 0), 10.0), ("Accept".into(), false), "nothing offered yet");
        let mut offered = view(TradePhase::Open, (false, true), (false, false), 0);
        offered.sync.theirs.gold = 5;
        assert_eq!(a(&offered, 10.0), ("Accept".into(), true));
        assert_eq!(a(&view(TradePhase::Open, (true, false), (false, false), 0), 10.0), ("Accepted".into(), false));
        let frozen = view(TradePhase::Locked, (true, true), (false, false), 3000);
        assert_eq!(a(&frozen, 10.2), ("Confirm 3".into(), false));
        assert_eq!(a(&frozen, 12.5), ("Confirm 1".into(), false));
        assert_eq!(a(&frozen, 13.1), ("Confirm".into(), true));
        assert!(matches!(action(&frozen, 13.1).2, TAct::Confirm));
        assert_eq!(a(&view(TradePhase::Locked, (true, true), (true, false), 0), 20.0), ("Confirmed".into(), false));
    }

    /// A refusal shows for a few seconds, capitalised; frozen offers hide the editing keys.
    #[test]
    fn notices_and_hints() {
        let mut v = view(TradePhase::Open, (false, false), (false, false), 0);
        assert_eq!(notice(&v, 11.0), None);
        v.sync.reason = "galleons can be traded after 5 hours of play (0.5 h so far); goods can be traded now".into();
        assert_eq!(notice(&v, 11.0).as_deref(), Some("Galleons can be traded after 5 hours of play (0.5 h so far); goods can be traded now"));
        assert_eq!(notice(&v, 10.0 + NOTICE_S + 0.1), None);
        let keys = |f| legend(f, "Cancel").into_iter().map(|(k, l)| format!("{}:{l}", k.join("+"))).collect::<Vec<_>>();
        assert_eq!(keys(false), ["Enter:Accept", "Tab:Inventory", "G+H:Galleons", "Esc:Cancel"]);
        assert_eq!(keys(true), ["Enter:Confirm", "Esc:Cancel"]);
    }

    /// The offers sit centred; the bag beside them pushes them right only when a narrow window needs it.
    #[test]
    fn the_bag_stays_on_screen() {
        for (w, scale) in [(1920.0, 1.0), (1280.0, 0.666)] {
            assert_eq!(bag_shift(w, scale), 0.0, "{w}");
            let left = (w - panel_w() * scale) / 2.0 - (bag_w() + BAG_SPACE) * scale;
            assert!(left >= 16.0 * scale, "{w}: bag at {left}");
        }
        let (w, scale) = (1024.0, 0.711);
        let left = (w - panel_w() * scale) / 2.0 + bag_shift(w, scale) / 2.0 - (bag_w() + BAG_SPACE) * scale;
        assert!((left - 16.0 * scale).abs() < 0.01, "a 4:3 window: {left}");
        assert!(panel_w() <= 900.0, "compact: {}", panel_w());
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((net_io, keys, build, refresh, trade_screen, clicks));
        s.initialize(&mut world).unwrap();
    }
}
