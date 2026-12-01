//! F02: remappable keyboard controls. One table of gameplay actions → keys ([`Bindings`]),
//! saved in `settings.ron` (`Settings::bindings`, action name → key name; missing = default)
//! and edited on HL's Keyboard Controls page (`hlui::settings`, `UI_BP_KeyMapping` rows).
//! Input handlers ask [`Bindings::key`] (or [`key`] where they have no resource access) instead of
//! naming a `KeyCode`. Movement (`camera::on_foot_controls`) is re-bound live when this changes.

use std::collections::BTreeMap;
use std::sync::RwLock;

use bevy::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Act {
    Forward,
    Back,
    Left,
    Right,
    Jump,
    Sprint,
    Walk,
    Protego,
    Dodge,
    Interact,
    Spell1,
    Spell2,
    Spell3,
    Spell4,
    LockOn,
    Broom,
    Descend,
    Turbo,
    MountHippogriff,
    MountGraphorn,
    MountThestral,
    Map,
    Gear,
    SpellSelect,
    Collections,
    /// Spell gameplay: HL's Revelio key (R on foot; R is the broom's Turbo only while flying).
    Revelio,
    /// Player social actions (`crate::social`): the emote menu, and sit down / stand up.
    Emote,
    Sit,
    /// PvP consent (protocol 0032): open / close duelling (`net::combat::DuelIntent`).
    Duel,
}

impl Act {
    pub const ALL: [Act; 29] = [
        Act::Forward,
        Act::Back,
        Act::Left,
        Act::Right,
        Act::Jump,
        Act::Sprint,
        Act::Walk,
        Act::Protego,
        Act::Dodge,
        Act::Interact,
        Act::Spell1,
        Act::Spell2,
        Act::Spell3,
        Act::Spell4,
        Act::LockOn,
        Act::Broom,
        Act::Descend,
        Act::Turbo,
        Act::MountHippogriff,
        Act::MountGraphorn,
        Act::MountThestral,
        Act::Map,
        Act::Gear,
        Act::SpellSelect,
        Act::Collections,
        Act::Revelio,
        Act::Emote,
        Act::Sit,
        Act::Duel,
    ];

    pub fn default_key(self) -> KeyCode {
        use KeyCode::*;
        match self {
            Act::Forward => KeyW,
            Act::Back => KeyS,
            Act::Left => KeyA,
            Act::Right => KeyD,
            Act::Jump => Space,
            Act::Sprint => ShiftLeft,
            Act::Walk => ControlLeft,
            Act::Protego => KeyQ,
            Act::Dodge => AltLeft,
            Act::Interact => KeyE,
            Act::Spell1 => Digit1,
            Act::Spell2 => Digit2,
            Act::Spell3 => Digit3,
            Act::Spell4 => Digit4,
            Act::LockOn => Tab,
            Act::Broom => KeyB,
            Act::Descend => KeyC,
            Act::Turbo => KeyR,
            Act::MountHippogriff => KeyG,
            Act::MountGraphorn => KeyN,
            Act::MountThestral => KeyY,
            Act::Map => KeyM,
            Act::Gear => KeyI,
            Act::SpellSelect => KeyK,
            Act::Collections => KeyL,
            // HL PC default; shared with the broom's Turbo, which only reads it while flying.
            Act::Revelio => KeyR,
            Act::Emote => KeyT,
            Act::Sit => KeyZ,
            Act::Duel => KeyP,
        }
    }

    /// The saved name (stable).
    pub fn id(self) -> &'static str {
        match self {
            Act::Forward => "Forward",
            Act::Back => "Back",
            Act::Left => "Left",
            Act::Right => "Right",
            Act::Jump => "Jump",
            Act::Sprint => "Sprint",
            Act::Walk => "Walk",
            Act::Protego => "Protego",
            Act::Dodge => "Dodge",
            Act::Interact => "Interact",
            Act::Spell1 => "Spell1",
            Act::Spell2 => "Spell2",
            Act::Spell3 => "Spell3",
            Act::Spell4 => "Spell4",
            Act::LockOn => "LockOn",
            Act::Broom => "Broom",
            Act::Descend => "Descend",
            Act::Turbo => "Turbo",
            Act::MountHippogriff => "MountHippogriff",
            Act::MountGraphorn => "MountGraphorn",
            Act::MountThestral => "MountThestral",
            Act::Map => "Map",
            Act::Gear => "Gear",
            Act::SpellSelect => "SpellSelect",
            Act::Collections => "Collections",
            Act::Revelio => "Revelio",
            Act::Emote => "Emote",
            Act::Sit => "Sit",
            Act::Duel => "Duel",
        }
    }

    /// The row label (HL's string key where HL has the action, else ours).
    pub fn label(self) -> (&'static str, &'static str) {
        match self {
            Act::Forward => ("SettingsControl_Move_Y_Positive", "Move Forward"),
            Act::Back => ("SettingsControl_Move_Y_Negative", "Move Back"),
            Act::Left => ("SettingsControl_Move_X_Negative", "Move Left"),
            Act::Right => ("SettingsControl_Move_X_Positive", "Move Right"),
            Act::Jump => ("SettingsControl_AM_Jump", "Jump"),
            Act::Sprint => ("SettingsControl_AM_Sprint", "Sprint"),
            Act::Walk => ("SettingsControl_MKB_ToggleWalkJog", "Walk"),
            Act::Protego => ("SettingsControl_AM_Protego", "Protego"),
            Act::Dodge => ("SettingsControl_AM_Dodge", "Dodge"),
            Act::Interact => ("SettingsControl_AM_Interact", "Interact"),
            Act::Spell1 => ("SettingsControl_AM_SpellButton1", "Cast spell 1"),
            Act::Spell2 => ("SettingsControl_AM_SpellButton2", "Cast spell 2"),
            Act::Spell3 => ("SettingsControl_AM_SpellButton3", "Cast spell 3"),
            Act::Spell4 => ("SettingsControl_AM_SpellButton4", "Cast spell 4"),
            Act::LockOn => ("SettingsControl_LockOn", "Lock on"),
            Act::Broom => ("", "Broom: mount / dismount"),
            Act::Descend => ("SettingsControl_MountVertical_Negative", "Fly down"),
            Act::Turbo => ("SettingsControl_BroomBoost", "Boost"),
            Act::MountHippogriff => ("", "Summon Hippogriff"),
            Act::MountGraphorn => ("", "Summon Graphorn"),
            Act::MountThestral => ("", "Summon Thestral"),
            Act::Map => ("Menu_Map", "Map"),
            Act::Gear => ("Menu_Gear", "Gear"),
            Act::SpellSelect => ("Menu_ActionSelection", "Spell Selection"),
            Act::Collections => ("Menu_Collections", "Collections"),
            Act::Revelio => ("SettingsControl_AM_Revelio", "Revelio"),
            Act::Emote => ("", "Emote menu"),
            Act::Sit => ("", "Sit down / stand up"),
            Act::Duel => ("", "Duelling"),
        }
    }
}

/// The keys in force.
#[derive(Resource, Clone, Debug, PartialEq, Eq)]
pub struct Bindings {
    keys: BTreeMap<Act, KeyCode>,
}

impl Default for Bindings {
    fn default() -> Self {
        Self { keys: Act::ALL.iter().map(|a| (*a, a.default_key())).collect() }
    }
}

impl Bindings {
    pub fn key(&self, a: Act) -> KeyCode {
        self.keys.get(&a).copied().unwrap_or(a.default_key())
    }

    /// From the saved map (unknown actions / keys ignored).
    pub fn from_saved(saved: &BTreeMap<String, String>) -> Self {
        let mut b = Self::default();
        for a in Act::ALL {
            if let Some(k) = saved.get(a.id()).and_then(|n| key_from_name(n)) {
                b.keys.insert(a, k);
            }
        }
        b
    }

    /// The map to save (only the changed ones).
    pub fn to_saved(&self) -> BTreeMap<String, String> {
        Act::ALL.iter().filter(|a| self.key(**a) != a.default_key()).map(|a| (a.id().to_owned(), key_name(self.key(*a)))).collect()
    }

    /// Binds `a` to `k`; an action already on `k` takes `a`'s old key (a swap, never two actions
    /// on one key).
    pub fn set(&mut self, a: Act, k: KeyCode) {
        let old = self.key(a);
        if let Some(other) = Act::ALL.into_iter().find(|o| *o != a && self.key(*o) == k) {
            self.keys.insert(other, old);
        }
        self.keys.insert(a, k);
    }
}

static CURRENT: RwLock<Option<Bindings>> = RwLock::new(None);

/// The bindings in force, for code without resource access (`camera::on_foot_controls`).
pub fn current() -> Bindings {
    if let Some(b) = CURRENT.read().ok().and_then(|g| g.clone()) {
        return b;
    }
    let b = Bindings::from_saved(&crate::launcher::Settings::load().bindings);
    if let Ok(mut g) = CURRENT.write() {
        *g = Some(b.clone());
    }
    b
}

/// The key for `a` (see [`current`]).
pub fn key(a: Act) -> KeyCode {
    if let Some(k) = CURRENT.read().ok().and_then(|g| g.as_ref().map(|b| b.key(a))) {
        return k;
    }
    current().key(a)
}

pub struct BindingsPlugin;

impl Plugin for BindingsPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(current()).add_systems(PreUpdate, publish);
    }
}

/// Mirrors the resource into [`current`] when it changes.
fn publish(b: Res<Bindings>) {
    if b.is_changed()
        && let Ok(mut g) = CURRENT.write()
    {
        *g = Some(b.clone());
    }
}

/// Keys a binding may use: name ↔ code.
const KEYS: &[(&str, KeyCode)] = {
    use KeyCode::*;
    &[
        ("KeyA", KeyA), ("KeyB", KeyB), ("KeyC", KeyC), ("KeyD", KeyD), ("KeyE", KeyE), ("KeyF", KeyF), ("KeyG", KeyG), ("KeyH", KeyH),
        ("KeyI", KeyI), ("KeyJ", KeyJ), ("KeyK", KeyK), ("KeyL", KeyL), ("KeyM", KeyM), ("KeyN", KeyN), ("KeyO", KeyO), ("KeyP", KeyP),
        ("KeyQ", KeyQ), ("KeyR", KeyR), ("KeyS", KeyS), ("KeyT", KeyT), ("KeyU", KeyU), ("KeyV", KeyV), ("KeyW", KeyW), ("KeyX", KeyX),
        ("KeyY", KeyY), ("KeyZ", KeyZ),
        ("Digit0", Digit0), ("Digit1", Digit1), ("Digit2", Digit2), ("Digit3", Digit3), ("Digit4", Digit4), ("Digit5", Digit5),
        ("Digit6", Digit6), ("Digit7", Digit7), ("Digit8", Digit8), ("Digit9", Digit9),
        ("F5", F5), ("F6", F6), ("F7", F7), ("F8", F8), ("F9", F9), ("F10", F10),
        ("Space", Space), ("Tab", Tab), ("CapsLock", CapsLock), ("Backquote", Backquote), ("Minus", Minus), ("Equal", Equal),
        ("BracketLeft", BracketLeft), ("BracketRight", BracketRight), ("Semicolon", Semicolon), ("Quote", Quote), ("Comma", Comma),
        ("Period", Period), ("Slash", Slash), ("Backslash", Backslash),
        ("ShiftLeft", ShiftLeft), ("ShiftRight", ShiftRight), ("ControlLeft", ControlLeft), ("ControlRight", ControlRight),
        ("AltLeft", AltLeft), ("AltRight", AltRight),
        ("ArrowUp", ArrowUp), ("ArrowDown", ArrowDown), ("ArrowLeft", ArrowLeft), ("ArrowRight", ArrowRight),
        ("Insert", Insert), ("Delete", Delete), ("Home", Home), ("End", End), ("PageUp", PageUp), ("PageDown", PageDown),
        ("Numpad0", Numpad0), ("Numpad1", Numpad1), ("Numpad2", Numpad2), ("Numpad3", Numpad3), ("Numpad4", Numpad4),
        ("Numpad5", Numpad5), ("Numpad6", Numpad6), ("Numpad7", Numpad7), ("Numpad8", Numpad8), ("Numpad9", Numpad9),
        ("Enter", Enter),
    ]
};

pub fn key_from_name(n: &str) -> Option<KeyCode> {
    KEYS.iter().find(|(k, _)| *k == n).map(|(_, c)| *c)
}

pub fn key_name(k: KeyCode) -> String {
    KEYS.iter().find(|(_, c)| *c == k).map_or_else(|| format!("{k:?}"), |(n, _)| (*n).to_owned())
}

/// May `k` be bound (Esc, F1-F4 and the like stay reserved)?
pub fn bindable(k: KeyCode) -> bool {
    KEYS.iter().any(|(_, c)| *c == k)
}

/// A short label for a key ("W", "1", "Space", "L Shift").
pub fn key_label(k: KeyCode) -> String {
    let n = key_name(k);
    if let Some(r) = n.strip_prefix("Key").or_else(|| n.strip_prefix("Digit")) {
        return r.to_owned();
    }
    match n.as_str() {
        "ShiftLeft" => "L Shift".into(),
        "ShiftRight" => "R Shift".into(),
        "ControlLeft" => "L Ctrl".into(),
        "ControlRight" => "R Ctrl".into(),
        "AltLeft" => "L Alt".into(),
        "AltRight" => "R Alt".into(),
        _ => n,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swap_and_save() {
        let mut b = Bindings::default();
        assert_eq!(b.key(Act::Jump), KeyCode::Space);
        b.set(Act::Jump, KeyCode::KeyQ);
        assert_eq!(b.key(Act::Jump), KeyCode::KeyQ);
        // Protego was on Q: it takes Jump's old key.
        assert_eq!(b.key(Act::Protego), KeyCode::Space);
        let saved = b.to_saved();
        assert_eq!(saved.len(), 2);
        assert_eq!(Bindings::from_saved(&saved), b);
        assert!(Act::ALL.iter().all(|a| bindable(a.default_key())));
        let mut ids: Vec<&str> = Act::ALL.iter().map(|a| a.id()).collect();
        ids.dedup();
        assert_eq!(ids.len(), Act::ALL.len());
    }
}
