//! Server plugins → clients (docs/design/plugins.md §13, §14, §9.3): the wire types of
//! server-driven UI, text chat and the replicated property table.
//!
//! Plugins declare UI as **data**; the client renders it with HL's own widgets (`client::hlui`),
//! never running plugin code. v1 is limited to the HL widgets `hlui` already binds: toast, item
//! notification, hint plate, zone banner, beacons, a confirm dialog and an item-grid window with
//! at most one text input. Every plugin-originated message names its `plugin`, so the client can
//! mark it as server content (never styled as system UI).
//!
//! Limits are enforced on both sides: the server's UI router before sending (`plugin-host`), the
//! client's renderer on receipt (the [`limits`] below are the shared numbers).
//!
//! Channels: everything here rides `net::ReliableChannel` (ordered, reliable). `UiEvent` /
//! `ChatSend` / `ChatComplete` are rate-limited on the server.

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

use crate::inventory::Rarity;

/// Client-side caps (UI agent v2) — the server's router clamps to the same numbers.
pub mod limits {
    pub const CONFIRM_BUTTONS: usize = 3;
    pub const WINDOW_CELLS: usize = 60;
    pub const OPEN_WINDOWS: usize = 2;
    pub const BEACONS_PER_PLUGIN: usize = 16;
    pub const TITLE_CHARS: usize = 64;
    pub const BODY_CHARS: usize = 600;
    pub const LABEL_CHARS: usize = 32;
    pub const TOAST_CHARS: usize = 160;
    pub const INPUT_MAX_CHARS: u16 = 256;
    pub const CHAT_CHARS: usize = 256;
}

/// Display text: a literal, or an HL localisation key the client resolves in the player's
/// language from its own install (e.g. `Category_Potions`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum Text {
    Lit(String),
    Loc(String),
}

impl Text {
    pub fn lit(s: impl Into<String>) -> Self {
        Text::Lit(s.into())
    }
    /// Cleaned and capped to `max` characters (docs/design/security.md "Server text"): control,
    /// bidi and invisible characters dropped; a short text is one line, a long one (a body) keeps
    /// its line breaks. A key is cleaned and capped at 128 (it shows as itself when unknown).
    pub fn clamped(self, max: usize) -> Self {
        match self {
            Text::Lit(s) if max <= limits::TITLE_CHARS => Text::Lit(crate::untrusted::display_text(&s, max)),
            Text::Lit(s) => Text::Lit(crate::untrusted::display_block(&s, max, 24)),
            Text::Loc(k) => Text::Loc(crate::untrusted::display_text(&k, 128)),
        }
    }
}

impl Default for Text {
    fn default() -> Self {
        Text::Lit(String::new())
    }
}

/// One cell of an item grid (`UI_BP_InventoryIconButton`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ItemCell {
    /// Unique within the window; what a click / select reports.
    pub id: String,
    /// An item id the client knows (HL icon + display name are looked up).
    pub item: String,
    pub count: u32,
    /// Shown as a price when set (vendor grids).
    pub price: Option<u32>,
    /// HL rarity frame; `None` = take it from the item.
    pub rarity: Option<Rarity>,
    pub enabled: bool,
}

/// HL `UI_BP_CompassIcon` art for a beacon.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BeaconIcon {
    Quest,
    Objective,
    Player,
    Danger,
    #[default]
    Generic,
}

/// HL frame a window renders in.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Frame {
    #[default]
    Vendor,
    Popup,
}

/// Incremental window updates (closed set). The client ignores an op whose target is gone.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum PatchOp {
    SetTitle(Text),
    /// `widget`: `"body"` or a cell id.
    SetText { widget: String, text: Text },
    /// Insert or replace (by `id`).
    SetCell(ItemCell),
    RemoveCell(String),
    SetEnabled { widget: String, enabled: bool },
    SetInput(Text),
    /// A content-pack image (pack index) as the icon of cell `cell` (docs/design/content-packs.md
    /// §5.2). Without that image the cell keeps its item's HL icon.
    SetIcon { cell: String, image: u16 },
}

/// Server → client: plugin UI.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum PluginUi {
    Toast { text: Text, plugin: String },
    Notify { header: Text, item: Option<String>, count: u32, plugin: String },
    Hint { id: String, title: Text, body: Text, plugin: String },
    ZoneBanner { title: Text, subtitle: Text, plugin: String },
    BeaconSet { id: String, pos: Vec3, follow: Option<u64>, label: Text, icon: BeaconIcon, max_distance: Option<f32>, ttl_secs: Option<f32>, plugin: String },
    BeaconClear { id: String, plugin: String },
    Confirm { window: String, title: Text, body: Text, buttons: Vec<(String, Text)>, plugin: String },
    Open { window: String, title: Text, frame: Frame, body: Option<Text>, cells: Vec<ItemCell>, columns: u8, text_input: Option<(String, Text, u16)>, plugin: String },
    Patch { window: String, ops: Vec<PatchOp> },
    Close { window: String },
}

/// What the player did in a plugin window.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum UiAction {
    Click,
    Submit(String),
    /// The selected cell's id (not an index: patches may reorder cells).
    Select(String),
    Close,
}

/// Client → server: an interaction with a plugin window (validated by the server).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct UiEvent {
    pub window: String,
    pub widget: String,
    pub action: UiAction,
}

/// Text chat channels (§9.3).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum ChatChannel {
    /// Proximity (`chat.say_radius_m`).
    #[default]
    Say,
    House,
    Whisper,
    Global,
    System,
    /// Social pass (protocol 0037): the sender's study group (`/p`).
    Group,
}

/// Client → server: a chat line, or a command when it starts with `/`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ChatSend {
    pub channel: ChatChannel,
    /// Whisper target (character name) when `channel == Whisper`.
    pub to: Option<String>,
    pub text: String,
}

/// Server → client: a chat line. `system` is set only by the core server, never by a plugin.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ChatLine {
    pub channel: ChatChannel,
    pub from: Option<String>,
    pub text: String,
    pub system: bool,
}

/// Client → server: tab completion for a partly typed command line.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ChatComplete(pub String);

/// Server → client: completions for the last [`ChatComplete`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ChatCompletions {
    pub line: String,
    pub options: Vec<String>,
}

pub use crate::props::PropValue;

/// Server → client: the `replicated` / `predicted` properties (§14). `full` replaces the client's
/// table (join); otherwise `entries` are changes since `rev - 1`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PropertySync {
    pub rev: u32,
    pub full: bool,
    pub entries: Vec<(String, PropValue)>,
}

/// The replicated `chat.*` properties (the rest of `chat.*` is server-only, in
/// `server::plugins::tuning::chat`).
pub mod chat_tuning {
    crate::tunables! {
        prefix = "chat";
        /// The global channel is open to everyone (false: only holders of `openhl.chat.global`).
        #[prop(scope = Replicated)]
        pub static GLOBAL: bool = true;
    }
}

/// Every property group of `shared` (the client registers these so it can apply the server's
/// `PropertySync`; the server registers them with its own in `props_cfg::register_all`).
pub fn register_shared_properties() {
    chat_tuning::register();
    crate::combat::tuning::register();
    crate::spell_props::register();
    crate::school::tuning::register();
    crate::enemy::tuning::register();
    crate::net::dungeon_tuning::register();
    crate::ror::tuning::register();
    crate::ambient::life_tuning::register();
    crate::movement::tuning::register();
    crate::flight::tuning::register();
    crate::traversal::tuning::register();
}

/// Client system: applies the server's `replicated` / `predicted` property values.
pub fn receive_property_sync(mut links: Query<&mut lightyear::prelude::MessageReceiver<PropertySync>>) {
    for mut rx in &mut links {
        for sync in rx.receive() {
            for e in crate::props::apply_remote(&sync.entries, sync.full).iter().take(8) {
                warn!("properties from the server: {}", crate::untrusted::log_text(e));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_counts_chars_not_bytes() {
        let t = Text::lit("ééééé").clamped(3);
        assert_eq!(t, Text::lit("ééé"));
        assert_eq!(Text::Loc("Category_Potions".into()).clamped(3), Text::Loc("Category_Potions".into()));
    }
}
