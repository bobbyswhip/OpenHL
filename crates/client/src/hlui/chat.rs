//! Text chat (docs/design/plugins.md §9.3, wire types `shared::plugin_ui::{ChatSend, ChatLine,
//! ChatComplete, ChatCompletions}`). HL has no chat widget, so this is HL's own pieces: the
//! input line is `UI_BP_InputButton`, the lines are HL's body font with HL's text shadow over the
//! world, above the minimap (bottom left).
//!
//! - `Enter` opens the input (or `/` with the slash typed); `Enter` sends, `Esc` cancels (consumed
//!   before the Field Guide sees it), `Tab` asks the server to complete a `/command`.
//! - A line starting with `/` is a command (the server routes it: `/w name`, `/h`, `/g`, plugin
//!   commands). Anything else is said nearby ([`ChatChannel::Say`]).
//! - Lines fade after [`SHOW_S`] unless the input is open. Plugin / player lines are plain;
//!   `system` lines (only the core server sets that flag) are gold.
//! - Not while a menu holds input, nor while a plugin window is up.

use bevy::input::keyboard::{Key, KeyboardInput};
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use lightyear::prelude::*;
use shared::net::ReliableChannel;
use shared::plugin_ui::{ChatChannel, ChatComplete, ChatCompletions, ChatLine, ChatSend, limits};

use super::HlUi;
use super::build::{desired_size, set_text, set_tint, spawn_widget};
use crate::camera::InputBlocked;
use crate::net::NetClient;
use crate::ui_theme::{FontRole, UiTheme};

const INPUT: &str = "UI_BP_InputButton";
/// Lines kept / shown.
const KEEP: usize = 50;
const SHOWN: usize = 8;
/// Seconds a line stays up while the input is closed.
const SHOW_S: f32 = 12.0;
/// The chat column's bottom (HL design px above the screen's bottom edge): clear of the minimap and the quest
/// tracker standing on it.
const CHAT_BOTTOM: f32 = 420.0;

#[derive(Resource, Default)]
pub struct HlChat {
    /// (channel, from, text, system, arrived at real seconds)
    lines: Vec<(ChatChannel, Option<String>, String, bool, f32)>,
    pub typing: bool,
    draft: String,
    /// The last completion options (shown under the input).
    options: Vec<String>,
    root: Option<Entity>,
    dirty: bool,
    /// We set `InputBlocked` while typing.
    blocking: bool,
    /// Real seconds of the newest line shown (to rebuild when one fades).
    shown_until: f32,
    /// Bot steps (`chatopen` / `chatsend` / `chattab` / `say`): the same messages typing sends,
    /// no OS input (the tester can't type).
    pub bot: Vec<BotChat>,
}

impl HlChat {
    /// A System line from the client itself (the answer to a command it handled, `local_command`).
    pub fn system_line(&mut self, text: String, now: f32) {
        self.lines.push((ChatChannel::System, None, text, true, now));
        self.dirty = true;
    }

    #[cfg(test)]
    pub fn last_text(&self) -> Option<&str> {
        self.lines.last().map(|l| l.2.as_str())
    }
}

/// A bot's chat action (`net::bot`).
#[derive(Clone, Debug)]
pub enum BotChat {
    /// Open the input with this draft (shown as typed).
    Open(String),
    /// Enter: send the draft and close.
    Send,
    /// Tab: ask the server to complete the draft.
    Tab,
    /// Send a line without opening the input.
    Say(String),
}

/// A line the client takes itself (`true`) instead of sending it as chat: `/room` / `/decor`
/// (`crate::ror`), `/trade` / `/owl` (Stage D), `/room` / `/fence` (Stage C), `/ex` / `/deliver`
/// (Stage E), `/loom` / `/craft` / `/project` (Stage F), `/stall visit` (Stage G), `/group` /
/// `/mentor` / `/duel` (social pass). Typing and bot lines (windowed and headless) both route here.
pub fn local_command(text: &str) -> bool {
    crate::ror::command(text) || super::trade::command(text) || crate::gathering::vivarium_screen::command(text) || super::exchange::command(text) || super::loom::command(text) || super::stall::command(text) || super::groups::command(text)
}

pub fn register(app: &mut App) {
    app.init_resource::<HlChat>()
        .add_systems(PreUpdate, keys.after(bevy::input::InputSystems))
        .add_systems(Update, (receive, typing, render).chain().in_set(crate::net::NetSet));
}

/// Enter / `/` opens, Esc cancels (consumed so it doesn't open the Field Guide).
fn keys(mut keys: ResMut<ButtonInput<KeyCode>>, mut chat: ResMut<HlChat>, blocked: Res<InputBlocked>, plugin: Option<Res<super::plugin::PluginUiState>>) {
    if chat.typing {
        if keys.just_pressed(KeyCode::Escape) {
            keys.clear_just_pressed(KeyCode::Escape);
            chat.typing = false;
            chat.draft.clear();
            chat.options.clear();
            chat.dirty = true;
        }
        return;
    }
    // Menus hold input (InputBlocked), and plugin windows own the keyboard.
    if blocked.0 || plugin.is_some_and(|p| p.open()) {
        return;
    }
    let slash = keys.just_pressed(KeyCode::Slash);
    if keys.just_pressed(KeyCode::Enter) || keys.just_pressed(KeyCode::NumpadEnter) || slash {
        keys.clear_just_pressed(KeyCode::Enter);
        keys.clear_just_pressed(KeyCode::NumpadEnter);
        chat.typing = true;
        // The slash's own character arrives as a KeyboardInput too; `typing` skips the opener.
        chat.draft.clear();
        chat.dirty = true;
    }
}

fn receive(mut rx: Query<&mut MessageReceiver<ChatLine>, With<NetClient>>, mut comp: Query<&mut MessageReceiver<ChatCompletions>, With<NetClient>>, mut chat: ResMut<HlChat>, time: Res<Time<Real>>) {
    let now = time.elapsed_secs();
    for mut r in rx.iter_mut() {
        for l in r.receive() {
            // Server / player text: cleaned on arrival (controls, bidi, invisible characters).
            let text = shared::untrusted::display_text(&l.text, limits::CHAT_CHARS);
            let from = l.from.map(|f| shared::untrusted::display_text(&f, limits::LABEL_CHARS));
            chat.lines.push((l.channel, from, text, l.system, now));
            chat.dirty = true;
        }
    }
    let n = chat.lines.len();
    if n > KEEP {
        chat.lines.drain(..n - KEEP);
    }
    for mut r in comp.iter_mut() {
        for c in r.receive() {
            if chat.typing && c.line == chat.draft {
                // One option: complete it; several: list them.
                let options = shared::untrusted::display_list(&c.options, 8, limits::CHAT_CHARS);
                if options.len() == 1 {
                    chat.draft = options[0].clone();
                    chat.options.clear();
                } else {
                    chat.options = options;
                }
                chat.dirty = true;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn typing(
    mut input: MessageReader<KeyboardInput>,
    mut chat: ResMut<HlChat>,
    mut blocked: ResMut<InputBlocked>,
    mut opened_this_frame: Local<bool>,
    mut send: Query<&mut MessageSender<ChatSend>, With<NetClient>>,
    mut complete: Query<&mut MessageSender<ChatComplete>, With<NetClient>>,
    mut social: Option<ResMut<crate::social::PendingSocial>>,
) {
    // Hold game input while typing; release once when done.
    if chat.typing && !chat.blocking {
        chat.blocking = true;
        blocked.0 = true;
        *opened_this_frame = true;
    } else if !chat.typing && chat.blocking {
        chat.blocking = false;
        blocked.0 = false;
    }
    for b in std::mem::take(&mut chat.bot) {
        let line = match b {
            BotChat::Open(t) => {
                chat.typing = true;
                chat.draft = t.chars().take(limits::CHAT_CHARS).collect();
                chat.options.clear();
                chat.dirty = true;
                None
            }
            BotChat::Tab => {
                for mut s in complete.iter_mut() {
                    s.send::<ReliableChannel>(ChatComplete(chat.draft.clone()));
                }
                None
            }
            BotChat::Send => {
                chat.typing = false;
                chat.options.clear();
                chat.dirty = true;
                Some(std::mem::take(&mut chat.draft))
            }
            BotChat::Say(t) => Some(t),
        };
        if let Some(text) = line.map(|t| t.trim().chars().take(limits::CHAT_CHARS).collect::<String>()).filter(|t| !t.is_empty()) {
            info!("hlui: chat (bot) sends {text:?}");
            // Economy Stage D: `/trade ...`, `/owl ...` (`super::trade::command`); Stage C: `/room ...`, `/fence ...`.
            // Economy Stage E: `/ex ...`, `/deliver ...` (`super::exchange::command`).
            // Economy Stage G: `/stall visit <name>` (`super::stall::command`).
            if local_command(&text) {
                continue;
            }
            // `/wave`, `/sit`...: a social action, not a chat line (`crate::social`).
            if let (Some(req), Some(p)) = (crate::social::intercept(&text), social.as_mut()) {
                p.0.push(req);
                continue;
            }
            for mut s in send.iter_mut() {
                s.send::<ReliableChannel>(ChatSend { channel: ChatChannel::Say, to: None, text: text.clone() });
            }
        }
    }
    if !chat.typing {
        input.clear();
        return;
    }
    let skip_opener = std::mem::take(&mut *opened_this_frame);
    let mut changed = false;
    for k in input.read() {
        if !k.state.is_pressed() {
            continue;
        }
        match &k.logical_key {
            // The key that opened the input: Enter is not text; `/` is, and stays.
            Key::Enter if skip_opener => {}
            Key::Enter => {
                let text = chat.draft.trim().to_owned();
                let social_req = crate::social::intercept(&text).filter(|_| social.is_some());
                if local_command(&text) {
                    // ror-decor pass: `/decor ...`, `/room visit|invite|...` (`crate::ror::command`).
                    // Economy Stage D: a trade / Owl Post command (Stage C: `/room`, `/fence`), not a chat line.
                    // Social pass: `/group`, `/mentor`, `/duel` (`/p` is a chat line the server routes).
                } else if let (Some(req), Some(p)) = (social_req, social.as_mut()) {
                    p.0.push(req);
                } else if !text.is_empty() {
                    for mut s in send.iter_mut() {
                        s.send::<ReliableChannel>(ChatSend { channel: ChatChannel::Say, to: None, text: text.clone() });
                    }
                }
                chat.typing = false;
                chat.draft.clear();
                chat.options.clear();
                changed = true;
                break;
            }
            Key::Tab if chat.draft.starts_with('/') => {
                for mut s in complete.iter_mut() {
                    s.send::<ReliableChannel>(ChatComplete(chat.draft.clone()));
                }
            }
            Key::Backspace => {
                chat.draft.pop();
                changed = true;
            }
            Key::Space if chat.draft.chars().count() < limits::CHAT_CHARS => {
                chat.draft.push(' ');
                changed = true;
            }
            Key::Character(c) => {
                for ch in c.chars().filter(|c| !c.is_control()) {
                    if chat.draft.chars().count() < limits::CHAT_CHARS {
                        chat.draft.push(ch);
                        changed = true;
                    }
                }
            }
            _ => {}
        }
    }
    if changed {
        chat.options.clear();
        chat.dirty = true;
    }
}

/// One chat line (the theme's text already carries HL's shadow: a second `TextShadow` in the
/// bundle panicked at the first line, ui-19).
fn line_bundle(theme: &UiTheme, ch: ChatChannel, from: &Option<String>, text: &str, system: bool, dpi: f32) -> impl Bundle {
    let color = if system { theme.gold } else { theme.text };
    theme.text(line_text(ch, from, text), 15.0 * dpi, color, FontRole::Body)
}

fn line_text(ch: ChatChannel, from: &Option<String>, text: &str) -> String {
    let tag = match ch {
        ChatChannel::Say => "",
        ChatChannel::House => "[House] ",
        ChatChannel::Whisper => "[Whisper] ",
        ChatChannel::Global => "[Global] ",
        ChatChannel::Group => "[Group] ",
        ChatChannel::System => "",
    };
    match from {
        Some(f) => format!("{tag}{f}: {text}"),
        None => format!("{tag}{text}"),
    }
}

/// Rebuilds the chat column when it changed (or a line faded).
fn render(mut commands: Commands, mut chat: ResMut<HlChat>, mut ui: ResMut<HlUi>, theme: Res<UiTheme>, time: Res<Time<Real>>, win: Query<&Window, With<PrimaryWindow>>, hud: Res<super::hud::HlHud>) {
    let now = time.elapsed_secs();
    // Preloaded: requested only on open, the input line appeared ~1 s after Enter (ui-18).
    ui.request(INPUT);
    // A shown line fading out is a change too.
    let newest_visible = chat.lines.iter().rev().take(SHOWN).filter(|l| now - l.4 < SHOW_S).map(|l| l.4).fold(f32::MIN, f32::max);
    if newest_visible != chat.shown_until {
        chat.shown_until = newest_visible;
        chat.dirty = true;
    }
    if !chat.dirty || !theme.settled() || (chat.typing && ui.ready(INPUT).is_none()) {
        return;
    }
    chat.dirty = false;
    if let Some(r) = chat.root.take() {
        commands.entity(r).try_despawn();
    }
    let typing = chat.typing;
    let visible: Vec<(ChatChannel, Option<String>, String, bool, f32)> = {
        let v: Vec<_> = chat.lines.iter().rev().take(SHOWN).filter(|l| typing || now - l.4 < SHOW_S).cloned().collect();
        v.into_iter().rev().collect()
    };
    if visible.is_empty() && !chat.typing {
        return;
    }
    let Some((dpi, sf)) = win.single().ok().map(|w| (ui.dpi_scale(crate::shot::view_size(w), w.scale_factor()), w.scale_factor())) else { return };
    // Above HL's minimap and the quest tracker over it (its title and up to three objective lines; at 340 the
    // newest line sat on the tracker's title).
    let root = commands
        .spawn((
            Node { position_type: PositionType::Absolute, left: px(24.0 * dpi), bottom: px(CHAT_BOTTOM * dpi), width: px(560.0 * dpi), flex_direction: FlexDirection::Column, row_gap: px(2.0 * dpi), ..default() },
            GlobalZIndex(8),
            Name::new("HL chat"),
        ))
        .id();
    // Hidden with the HUD (menus) unless typing.
    if hud.instance().is_none() && !chat.typing {
        commands.entity(root).insert(Visibility::Hidden);
    }
    chat.root = Some(root);
    for (ch, from, text, system, _) in &visible {
        commands.spawn((line_bundle(&theme, *ch, from, text, *system, dpi), ChildOf(root)));
    }
    if chat.typing {
        let fs = desired_size(&ui, INPUT);
        let fh = fs.y.max(60.0);
        let holder = Node { width: px(560.0 * dpi), height: px(fh * dpi * 0.8), flex_shrink: 0.0, margin: UiRect::top(px(4.0 * dpi)), ..default() };
        if let Some((_, ib)) = spawn_widget(&mut commands, &ui, &theme, INPUT, Some(root), Some(holder), dpi * 0.8, sf)
            && let Some(e) = ib.get("inputText")
        {
            let empty = chat.draft.is_empty();
            set_text(&mut commands, e, if empty { "Say something, or /command  (Enter to send, Esc to cancel)".to_owned() } else { format!("{}_", chat.draft) });
            if empty {
                set_tint(&mut commands, e, theme.dim);
            }
            let (top, inset) = (((fh - 38.4) * 0.5).max(0.0) * dpi * 0.8, 14.0 * dpi);
            commands.entity(e).queue(move |mut ew: EntityWorldMut| {
                if let Some(mut n) = ew.get_mut::<Node>() {
                    n.top = px(top);
                    n.bottom = Val::Auto;
                    n.height = Val::Auto;
                    n.left = px(inset);
                    n.right = px(inset);
                }
            });
        }
        if !chat.options.is_empty() {
            commands.spawn((theme.text(chat.options.join("   "), 13.0 * dpi, theme.dim, FontRole::BodyItalic), ChildOf(root)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((keys, receive, typing, render));
        s.initialize(&mut world).unwrap();
    }

    #[test]
    fn line_bundle_spawns() {
        // Duplicate components in a bundle panic at spawn (ui-19's crash on the first line).
        let mut world = World::new();
        let root = world.spawn_empty().id();
        world.spawn((line_bundle(&UiTheme::default(), ChatChannel::Say, &Some("Ada".into()), "hi", false, 1.0), ChildOf(root)));
    }

    #[test]
    fn lines_tag_their_channel() {
        assert_eq!(line_text(ChatChannel::Say, &Some("Ada".into()), "hi"), "Ada: hi");
        assert_eq!(line_text(ChatChannel::Whisper, &Some("Ben".into()), "psst"), "[Whisper] Ben: psst");
        assert_eq!(line_text(ChatChannel::System, &None, "Server restarts in 5 min"), "Server restarts in 5 min");
    }
}
