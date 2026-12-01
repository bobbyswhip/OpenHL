//! Icon-grid pages for the character creator: HL's real `UI_BP_CharCreatorButton` hex tiles in
//! HL's real `UI_BP_ItemScrollBox` (the same scrollable grid container the gear/inventory
//! screens use), for creator rows that pick one of several visually distinct options — body
//! preset, face shape, hairstyle, eyebrow shape, scars & markings, glasses, gear, dyes.
//! Previously every row was a `UI_BP_SettingsDropDownButton` text stepper
//! (docs/design/hl-ui.md: "HL's icon-grid pages ... need HL's per-option icons mapped to our
//! catalog: not yet").
//!
//! Ground truth (`openhl assets ui dump UI_BP_CharCreator_*`, 2026-10-02): HL's own pages mix
//! grids (shape / style / marking pickers: `UI_BP_ItemScrollBox` of tiles) with sliders (colour
//! pickers: `UI_BP_SettingsSliderButton_Snapping`) and plain rows (opacity, pronoun, voice...).
//! `appearance::creator` decides per field which this module renders; this module only knows
//! how to lay out a grid of pre-resolved tiles — it has no idea what a "hairstyle" is.
//!
//! `UI_BP_CharCreatorButton` has no inline name/number text (hex icon only: `hexBack`,
//! `TheImage`, `outline`, `selectedBox` / `SelectHighlight` / `highlight` for the selected
//! state, `fresnel` / `SelectTopGlitter` for hover — all HL's own hover/select flourishes), so
//! the caller draws the field label and the current selection's name above the grid itself.

use bevy::prelude::*;

use bevy::ui::{RelativeCursorPosition, ScrollPosition};

use super::HlUi;
use super::anim::HlScroll;
use super::build::{HlInstance, desired_size, set_image, set_opacity, set_shown, spawn_widget};
use crate::ui_theme::UiTheme;

pub const TILE: &str = "UI_BP_CharCreatorButton";
pub const SCROLL: &str = "UI_BP_ItemScrollBox";

/// Requests the grid's own widgets; true once ready (icons/images for individual tiles are
/// requested and awaited separately by the caller, same pattern as `vendor`/`inventory`).
pub fn ready(ui: &mut HlUi) -> bool {
    for n in [TILE, SCROLL] {
        ui.request(n);
    }
    [TILE, SCROLL].iter().all(|n| ui.ready(n).is_some())
}

/// One tile: `id` is the exact value a pick commits (0 = "none" for fields that allow it).
/// `image`: `None` while the real icon/swatch is still loading — the tile shows its bare hex
/// frame for that one frame or two (the caller keeps marking the panel dirty until it arrives).
pub struct GridItem {
    pub id: i32,
    pub image: Option<Handle<Image>>,
}

/// Columns for a grid of `n` options: more options get more columns before scrolling (the
/// content column is a fixed width, so cram efficiency keeps the biggest catalogs — hairstyles
/// at 52, body presets at 30 — from reading as one giant scroll with its options a mile apart).
pub fn cols_for(n: usize) -> usize {
    if n > 20 { 8 } else { 6 }
}

/// Spawns a scrollable icon grid (HL's `UI_BP_ItemScrollBox` of `UI_BP_CharCreatorButton`s) as a
/// child of `parent`, `height` design units tall (the scroll box's own width fills `parent`).
/// Returns each tile's clickable button paired with the id it picks.
#[allow(clippy::too_many_arguments)]
pub fn spawn_grid(commands: &mut Commands, ui: &HlUi, theme: &UiTheme, parent: Entity, height: f32, items: &[GridItem], selected_id: i32, cols: usize, grid_id: usize, scroll_y: f32, scale: f32, phys: f32) -> Vec<(Entity, i32)> {
    let mut clicks = vec![];
    // Our own scroll container (a fixed-height, wheel-scrolled clip box) instead of HL's
    // `UI_BP_ItemScrollBox`: creator-2 showed that widget's `IconGrid` collapsing to a single
    // ~25 px row when spawned standalone (HL sizes it from the page it normally sits in).
    let _ = SCROLL;
    let cell = desired_size(ui, TILE).max(Vec2::splat(56.0)).min(Vec2::splat(96.0));
    let side = cell.x.min(cell.y.max(56.0)).min(80.0);
    let gap = 8.0;
    let height = if super::creator::fit_on() { fit_height(items.len(), cols, side, gap, height) } else { height };
    let scroll = commands
        .spawn((
            Node { width: percent(100), height: px(height * scale), flex_shrink: 0.0, overflow: Overflow::scroll_y(), ..default() },
            ScrollPosition(Vec2::new(0.0, scroll_y)),
            GridId(grid_id),
            RelativeCursorPosition::default(),
            HlScroll,
            ChildOf(parent),
        ))
        .id();
    let grid = commands
        .spawn((
            Node {
                display: Display::Grid,
                align_content: AlignContent::Start,
                grid_template_columns: vec![RepeatedGridTrack::px(cols as u16, side * scale)],
                grid_auto_rows: vec![GridTrack::px(side * scale)],
                column_gap: px(gap * scale),
                row_gap: px(gap * scale),
                padding: UiRect::all(px(4.0 * scale)),
                ..default()
            },
            ChildOf(scroll),
        ))
        .id();
    let cell = Vec2::splat(side);
    // rc162: HL's tile art draws at its own design size whatever the cell: at 1280x720 each hex spilled into the next
    // cell (overlapping frames) and the last row was cut by the scroll box. The tile is scaled to fit its cell.
    let fit = tile_fit(desired_size(ui, TILE), side, super::creator::layout_on());
    for (k, item) in items.iter().enumerate() {
        let node = Node {
            grid_row: GridPlacement::start((k / cols + 1) as i16),
            grid_column: GridPlacement::start((k % cols + 1) as i16),
            width: px(cell.x * scale),
            height: px(cell.y * scale),
            ..default()
        };
        let Some((holder, b)) = spawn_widget(commands, ui, theme, TILE, Some(grid), Some(Node { overflow: Overflow::clip(), ..node }), scale * fit, phys) else { continue };
        bind_tile(commands, &b, item, item.id == selected_id);
        if item.id == selected_id {
            super::creator::spawn_selection_frame(commands, theme, holder, scale);
        }
        if let Some(btn) = b.get("TheButton") {
            clicks.push((btn, item.id));
        }
    }
    clicks
}

/// rc162: the scale that fits a tile of design size `desired` into a `side`-unit cell (1 when it fits already, or with
/// `OPENHL_CREATOR_LAYOUT=0`).
pub fn tile_fit(desired: Vec2, side: f32, on: bool) -> f32 {
    let big = desired.max_element();
    if on && big > side { side / big } else { 1.0 }
}

/// RC84: the grid box's height (design units) shows whole rows only: every row when they fit in
/// `cap`, else as many whole rows as fit (the rest scroll). rc83's fixed 180 cut the quick presets'
/// third row in half.
fn fit_height(n: usize, cols: usize, side: f32, gap: f32, cap: f32) -> f32 {
    let rows = n.div_ceil(cols.max(1)).max(1);
    let fit = (((cap - 8.0 + gap) / (side + gap)).floor() as usize).max(1);
    rows.min(fit) as f32 * (side + gap) - gap + 8.0
}

/// Fills one `UI_BP_CharCreatorButton`: its icon (or a bare hex frame while pending) and HL's
/// own selected-state art.
fn bind_tile(commands: &mut Commands, b: &HlInstance, item: &GridItem, selected: bool) {
    if let Some(e) = b.get("TheImage") {
        match &item.image {
            Some(img) => {
                set_image(commands, e, img.clone());
                set_shown(commands, e, true);
            }
            None => set_shown(commands, e, false),
        }
    }
    for n in ["selectedBox", "SelectHighlight", "highlight"] {
        if let Some(e) = b.get(n) {
            set_shown(commands, e, selected);
            if selected {
                set_opacity(commands, e, 1.0);
            }
        }
    }
    // Hover-only flourishes HL plays from an OnHovered animation we don't drive from a tile grid.
    for n in ["fresnel", "SelectTopGlitter"] {
        if let Some(e) = b.get(n) {
            set_shown(commands, e, false);
        }
    }
}

/// Which grid a scroll box is (the creator keeps its scroll offset across panel rebuilds, so a
/// pick or a freshly arrived thumbnail doesn't jump the grid back to the top).
#[derive(Component)]
pub struct GridId(pub usize);

#[cfg(test)]
mod tests {
    use super::*;

    /// RC84: 15 quick presets (3 rows of 6) are shown whole; 52 hairstyles show whole rows only.
    #[test]
    fn grids_show_whole_rows() {
        let h = fit_height(15, 6, 80.0, 8.0, 360.0);
        assert_eq!(h, 3.0 * 88.0 - 8.0 + 8.0, "all three preset rows");
        let h = fit_height(52, 8, 80.0, 8.0, 360.0);
        assert_eq!(h, 4.0 * 88.0, "four whole rows of seven, the rest scroll");
        assert!(h <= 360.0);
        assert_eq!(fit_height(1, 6, 80.0, 8.0, 50.0), 88.0, "never less than one row");
    }

    /// rc162: a tile bigger than its cell is scaled down to it; one that fits, or the layout escape, keeps 1.
    #[test]
    fn tiles_fit_their_cells() {
        assert_eq!(tile_fit(Vec2::new(128.0, 112.0), 80.0, true), 0.625);
        assert_eq!(tile_fit(Vec2::splat(64.0), 80.0, true), 1.0);
        assert_eq!(tile_fit(Vec2::splat(128.0), 80.0, false), 1.0);
        use super::super::creator::action_height;
        assert_eq!(action_height(70.0, true), 70.0, "the button's own height");
        assert_eq!(action_height(40.0, true), 54.0);
        assert_eq!(action_height(70.0, false), 54.0);
        assert!(super::super::creator::layout_on());
    }
}
