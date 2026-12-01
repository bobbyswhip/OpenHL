//! UI clicks/hover (docs/design/sfx.md item 5): `ui_theme::HlButton` + `Changed<Interaction>` is
//! the one chokepoint every themed button already passes through for its hover/press *visuals*
//! (`ui_theme::button_visuals`) — this is the same query, firing a sound on the same edges instead
//! of (or alongside) the frame/label color change, for the launcher and HUD alike.

use bevy::prelude::*;

use super::{SfxEvent, SfxTarget};
use crate::ui_theme::HlButton;

/// Any other clickable that should sound like HL's menus (the launcher's HL menu buttons, tabs
/// and list rows).
#[derive(Component, Clone, Copy, Default)]
pub struct UiSound;

/// HL's own menu cues (`/Game/WWise/Events/UI/Menu`, bank `ui_menu_akb`): `UI_Menu_Hover` on
/// hover, `UI_Menu_Select` on press. (The first event of `ui_frontendscenes_akb` used before
/// was an ambient front-end scene sound, not a click.)
pub const MENU_BANK: &str = "ui_menu_akb";

pub fn button_sounds(buttons: Query<&Interaction, (Or<(With<HlButton>, With<UiSound>)>, Changed<Interaction>)>, mut writer: MessageWriter<SfxEvent>) {
    for i in &buttons {
        let ev = match i {
            Interaction::Hovered => SfxEvent::ui(MENU_BANK, SfxTarget::Named { keyword: "ui/menu", name: "UI_Menu_Hover" }).with_gain(-6.0),
            Interaction::Pressed => SfxEvent::ui(MENU_BANK, SfxTarget::Named { keyword: "ui/menu", name: "UI_Menu_Select" }),
            Interaction::None => continue,
        };
        writer.write(ev);
    }
}

/// `OPENHL_SFX_UI_SCREENS=0`: the HL screens open / close, page turns, item pop-ups and XP
/// meter stay silent (the pre-2026-10-15 UI sounds: hover / select only).
pub fn screen_sounds_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SFX_UI_SCREENS").is_ok_and(|v| v.trim() == "0"))
}

/// HL's own UI events (bank, event), each confirmed in the retail banks.
pub mod hl_ui {
    pub const FG_OPEN: (&str, &str) = ("ui_fieldguide_akb", "UI_FieldGuide_Book_Open");
    pub const FG_CLOSE: (&str, &str) = ("ui_fieldguide_akb", "UI_FieldGuide_Book_Close");
    pub const FG_PAGE: (&str, &str) = ("ui_fieldguide_akb", "UI_FieldGuide_Book_Page_Right");
    pub const MENU_OPEN: (&str, &str) = ("ui_menu_akb", "UI_Menu_Open");
    pub const MENU_CLOSE: (&str, &str) = ("ui_menu_akb", "UI_Menu_Close");
    pub const SPELLS_OPEN: (&str, &str) = ("ui_actionselection_akb", "UI_ActionSelection_Open");
    pub const SPELLS_CLOSE: (&str, &str) = ("ui_actionselection_akb", "UI_ActionSelection_Close");
    pub const ITEM_POPUP: (&str, &str) = ("ui_inventory_akb", "UI_Notification_Item_Popup");
    pub const XP_GAINED: (&str, &str) = ("ui_xpmeter_akb", "UI_XPMeter_XPGained");
    pub const LEVEL_UP: (&str, &str) = ("ui_xpmeter_akb", "UI_XPMeter_LevelUp");
}

fn ui_event((bank, name): (&'static str, &'static str)) -> SfxEvent {
    SfxEvent::ui(bank, SfxTarget::Id(super::rules::fnv(name)))
}

/// What the screens showed last frame.
#[derive(Default)]
pub struct ScreensSeen {
    fg: Option<(bool, crate::hlui::fieldguide::FgPage)>,
    inv: Option<bool>,
    spells: Option<bool>,
    xp: Option<(u32, u32)>,
}

/// Open / close / page-turn edges of HL's screens (field guide, gear & items, spell selection),
/// item pop-ups and the XP meter, with HL's own UI events; a Combat Level up also plays HL's
/// level-up music stinger.
pub fn screen_sounds(
    mut seen: Local<ScreensSeen>,
    fg: Option<Res<crate::hlui::fieldguide::HlFieldGuide>>,
    inv: Option<Res<crate::hlui::inventory::HlInventoryUi>>,
    spells: Option<Res<crate::hlui::spellsel::HlSpellSel>>,
    school: Option<Res<crate::school::SchoolView>>,
    notify: Option<Res<Messages<crate::hlui::notify::HlNotify>>>,
    mut cursor: Local<bevy::ecs::message::MessageCursor<crate::hlui::notify::HlNotify>>,
    mut writer: MessageWriter<SfxEvent>,
    mut stingers: MessageWriter<crate::audio::MusicStinger>,
) {
    let on = screen_sounds_enabled();
    if let Some(fg) = fg {
        let now = (fg.open, fg.page);
        if let Some((was_open, was_page)) = seen.fg.replace(now)
            && on
        {
            if now.0 != was_open {
                writer.write(ui_event(if now.0 { hl_ui::FG_OPEN } else { hl_ui::FG_CLOSE }));
            } else if now.0 && now.1 != was_page {
                writer.write(ui_event(hl_ui::FG_PAGE));
            }
        }
    }
    if let Some(inv) = inv
        && let Some(was) = seen.inv.replace(inv.open)
        && was != inv.open
        && on
    {
        writer.write(ui_event(if inv.open { hl_ui::MENU_OPEN } else { hl_ui::MENU_CLOSE }));
    }
    if let Some(sp) = spells
        && let Some(was) = seen.spells.replace(sp.open)
        && was != sp.open
        && on
    {
        writer.write(ui_event(if sp.open { hl_ui::SPELLS_OPEN } else { hl_ui::SPELLS_CLOSE }));
    }
    if let Some(n) = notify {
        let popups = cursor.read(&n).count();
        if popups > 0 && on {
            writer.write(ui_event(hl_ui::ITEM_POPUP));
        }
    }
    if let Some(sync) = school.as_ref().and_then(|s| s.sync.as_ref()) {
        let now = (u32::from(sync.combat_level), sync.combat_xp);
        if let Some(last) = seen.xp.replace(now)
            && last != now
            && on
        {
            if now.0 > last.0 {
                writer.write(ui_event(hl_ui::LEVEL_UP));
                stingers.write(crate::audio::MusicStinger("Music_Stinger_PlayerXP_LevelUp"));
            } else if now.1 > last.1 {
                writer.write(ui_event(hl_ui::XP_GAINED).with_gain(-4.0));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_sounds_initialises() {
        use bevy::ecs::system::IntoSystem;
        let mut w = World::new();
        w.init_resource::<Messages<SfxEvent>>();
        w.init_resource::<Messages<crate::audio::MusicStinger>>();
        let mut s = IntoSystem::into_system(screen_sounds);
        s.initialize(&mut w);
    }
}
