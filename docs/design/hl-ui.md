# HL's real UI: UMG layouts from the install, rebuilt in bevy_ui

Owner's ask (2026-10-02): stop hand-building shops/inventory/HUD look-alikes. Read HL's own
widget layouts from the player's install, keep a readable "fork" of each as a local reference,
and render the real layouts at runtime, bound to our own data and logic.

Same legal posture as every other asset (docs/ARCHITECTURE.md §1): nothing from HL is committed
or shipped. Widgets, textures, fonts and strings are read from the player's install at runtime;
the reference dumps go to `<OpenHL home>/scratch/ui/` on the player's PC and nowhere else.

Code: `crates/hlassets/src/decode/umg.rs` (decoder), `decode/loc.rs` (HL's strings),
`crates/client/src/hlui/` (runtime + screens + CLI).

## Phase 1: the decoder

### What a cooked widget blueprint holds (UE 4.27, tagged properties)

- `<Name>_C` (`WidgetBlueprintGeneratedClass`): `WidgetTree` (→ `RootWidget`), `Animations`
  (`WidgetAnimation` exports), super class (a native class, or another widget blueprint whose
  tree is used when the class has none: `tree_from` in the dump).
- Every panel / content widget lists its children as `Slots`; a slot export carries `Content`,
  `Parent` and the layout (`LayoutData` for canvas slots: offsets, anchors, alignment;
  `Padding`, `Size` (Auto/Fill + weight), `HorizontalAlignment`/`VerticalAlignment` for the
  others). Cooked properties are deltas against the class defaults, so the decoder applies UMG's
  constructor defaults per slot class (Overlay/UniformGrid slots: Left/Top; ScaleBox/Button
  slots: Center; box slots: `Automatic` size; Button slot padding 4/2; Border padding 4/2).
- A user-widget instance (an export whose class is another blueprint's `_C`) holds only its
  overrides; its children are that class's own tree. `NamedSlotBindings` put content from the
  outer blueprint into the inner one's `NamedSlot`s.
- Brushes (`FSlateBrush`): resource (texture or UI material instance), `ImageSize`, `Margin`
  (9-slice fractions), `DrawAs` (Image/Box/Border/NoDrawType), tiling, tint.
- Text (`PhoenixTextBlock`, HL's `UTextBlock`): the cooked `Text` is **whatever culture the
  install was cooked/patched with** (this install: Russian, German, Chinese placeholders) — HL
  itself shows `LocalizationKey`, looked up in its own string dictionaries (below).
- Fonts: `FSlateFontInfo` → `UFont` composite → `UFontFace` → the `.ufont` TTF/OTF beside it in
  the legacy paks (`decode::font`). Size is in points at 96 DPI (px = pt x 4/3).
- Animations: `WidgetAnimation` → `MovieScene` (object bindings by widget name) → tracks
  (`PropertyBinding.PropertyPath`) → sections → channels. `FMovieSceneFloatChannel` is native
  (`props.rs`: extrapolation bytes, bulk times/values with interp modes, default, tick
  resolution); byte channels (visibility) are tagged. Times are 24000 ticks/s.

### HL's strings: `AVAFDICT 2.0`

`Phoenix/Content/Localization/WIN64/main-<lang>.bin` (UI, items, quests, names) and
`sub-<lang>.bin` (subtitles) — not `.locres`. Format (reverse-engineered, `decode/loc.rs`):
UTF-16 magic, `u64` count, table offset, blob offset/size, then `2N` records `{u64 offset,
u32 len}` (key, value, key, value...) into a UTF-8 blob. en-US: **53,844 strings**. Item ids are
keys (`Back_001_Common` → "Traditional School Robe", `<id>_desc` → description), vendors have
`VendorShopName_<VendorID>`, categories `VendorCategory_*`, menu labels `Menu_*`. This closes
gear-inventory.md's "no display names" gap. `OPENHL_LANG` (`enus`, `dede`, `frfr`, ... 14
languages) picks the language; default English.

### Coverage

`openhl assets ui census`: **521 widget blueprints decoded, 0 failures**; 9,629 widgets, 895
animations, 8,031 animated channels, 0.6 s. Kinds: 2,850 Image, 1,158 user-widget instances,
1,110 Canvas, 911 Text, 771 ScaleBox, 594 HBox, 446 VBox, 444 Overlay, 352 Border, 283
RichText, 248 Spacer, 133 Button, 131 SizeBox, 74 pass-through (Retainer/Invalidation/SafeZone),
34 Switcher, 27 ProgressBar, 18 UniformGrid, ... Unknown: 8 (`ExpandableArea` x4,
`ComboBoxString`, `AssetWidget`, `GridBackground`, `SinglePropertyView` — editor/dev widgets).

### The "fork": `openhl assets ui ...`

- `ui list [filter]` — widget blueprint packages.
- `ui dump <UI_BP_Name|/Game/path> [--props] [--deep] [--out dir]` — the decoded tree as JSON
  (nested widgets with slot layout, brushes + resource class, text + **HL's localized label**,
  user-widget classes, animations with their keyframes; `--props` adds every raw property with
  references resolved; `--deep` also dumps every nested user widget). Default output:
  `%LOCALAPPDATA%\OpenHL\scratch\ui\<Name>.json` — a dev reference generated from the user's
  own install, never committed.
- `ui census [filter]` — decode everything, count kinds, list failures.
- `ui loc <key|text>` — look up HL's strings.

## HL's widgets for our screens

| Our screen | HL widget blueprint(s) (`/Game/UI/...`) |
|---|---|
| Vendor / shop | `Vendor/UI_BP_Vendor` (screen), `Vendor/UI_BP_Vendor_ItemGroup` (category + `ItemGrid`), `Menus/FieldGuide/Inventory/UI_BP_InventoryIconButton` (item tile), `Vendor/UI_BP_FG_VendorDetails` + `UI_BP_FG_VDP_ItemValue` (details/price), `HUD/Economy/UI_BP_MoneyBar`, `Common/NavigationBars/UI_BP_FG_CategoryNavBarHorizontal` + `Common/Buttons/UI_BP_NavBarButton` (Buy/Sell tabs), `Common/Legend/UI_BP_Legend_Horizontal_Screen` + `UI_BP_LegendItem` (key hints), `Common/UI_BP_BackgroundSmoke` |
| Inventory | `Menus/FieldGuide/Inventory/UI_BP_FG_InventoryScreen`, `UI_BP_FG_InventoryDetails`, `UI_BP_FG_IDP_ItemHeader`/`GearHeader`, `UI_BP_HowMany`, `Common/UI_BP_ItemScrollBox` |
| Gear | `Menus/FieldGuide/Gear/UI_BP_FG_GearScreen` (slots: `gear_Headwear`, `gear_Face`, `gear_Neckwear`, `gear_Robes`, `gear_Gloves`, `gear_Outfit`, `gear_WandStyle`, `BroomSlot`, `MountSlot`), `Common/Buttons/UI_BP_GearButton`, `UI_BP_FG_GearInvTooltip`, `UI_BP_GearStat`, `UI_BP_PlayerStats`, `UI_BP_TraitNote` |
| Map + Floo | `Menus/FieldGuide/Map/UI_BP_FG_Map`, `Map/UI_BP_OverlandMapScreen` / `UI_BP_HogwartsMapScreen` / `UI_BP_HogsmeadeMapScreen`, `Map/UI_BP_FastTravelButton`, `UI_BP_FastTravelList`, `UI_BP_RegionInfo`, `Menus/FieldGuide/Map/UI_BP_MapIconWidget` / `UI_BP_MapToolTip` / `UI_BP_MapFilterItem`, `FlooSelect/UI_BP_FlooSelect` |
| HUD root | `HUD/UI_BP_PhoenixHUDWidget` — the real placement of every HUD element (bottom-right `MeterSettingsElements` / `SpellSettingsElements`, bottom-left `MiniMap`, top-right `TextNotificationPanel` + `AsyncNotificationPanel`, ...) |
| Health | `HUD/QuickAction/UI_BP_QuickHealthActions` (+ `UI_BP_QuickItemHUD` for the potion quick slot) |
| Spell sets / slots | `HUD/ActionHUD/UI_BP_ActionHUD_PC` (+ `_MiniHUD`), `HUD/ActionBar/UI_BP_ActionSelection_PC`, `UI_BP_ActionRingItem`, `UI_BP_EssentialSpellItem`, `ActionBar/SpellSelection/UI_BP_SpellSelectionDiamond`, `UI_BP_SelectionRingItem` |
| Ancient Magic | `HUD/FinisherMeter/UI_BP_FinisherMeter` + `UI_BP_FinisherMeterSection` (the bar), `HUD/AncientMagic/UI_BP_AncientMagicMeter` / `UI_BP_AncientMagicCollectionHUD` |
| Compass / minimap | `HUD/MiniMap/UI_BP_MiniMap` (+ per-area `UI_BP_Minimap*`), `HUD/HUDCompass/UI_BP_CompassIcon` |
| Interaction prompts | `Interact/UI_BP_InteractButton`, `UI_BP_OptionPanel`, `UI_BP_LookAtWidget`, `Actor/UI_BP_InteractBlip`, `HUD/Hint/UI_BP_HUDHint` |
| Quests / notifications | `HUD/Mission/UI_BP_MissionBanner_New`, `UI_BP_MissionCompleteBanner`, `HUD/UI_BP_MissionTitle`, `HUD/Notifications/UI_BP_TextNotificationPanel` + `UI_BP_TextNotificationItem`, `UI_BP_ErrorMessage`, `HUD/SpecialNotification/*` |
| Loot pickup toasts | `HUD/Notifications/UI_BP_NotificationPanel` + `UI_BP_NotificationItem`, `UI_BP_MoneyNotification`, `UI_BP_CollectionNotification` |
| Enemy / NPC health | `HUD/NPCHealthMeter/UI_BP_NPCHealthMeter`, `HUD/BossMeter/UI_BP_HUD_BossMeter`, `Actor/NewEnemyHealthBar/UI_BP_FancyEnemyHealthBar` |
| Pause / main menu | `Menus/UI_BP_FrontEnd_Menu`, `UI_BP_StartPage`, `UI_BP_SystemMenu`, `UI_BP_MenuTextButton`, field guide index `Menus/FieldGuide/Index/UI_BP_FG_Index` |
| Settings | `Menus/FieldGuide/Settings/UI_BP_FG_SettingsScreen`, `Menus/Settings/UI_BP_Settings_{Audio,Display,Graphics,Gameplay,UI,Accessibility,...}`, `Menus/UI_BP_SettingsSliderButton` / `CheckboxButton` / `DropDownButton`, `OptionsMenu/UI_BP_KeyMapping` |
| Loading screen | `LoadingScreen/UI_BP_NewLoadingScreen`, `HUD/Autosave/UI_BP_LoadingIcon`, `Menus/FrontendFlow/UI_BP_PSO_FS` (already the source of `ui_theme`) |
| Character creator | `Menus/CharacterCreator/UI_BP_AvatarCreator`, `UI_BP_CharCreator_{Body,Face,Hair,Complexion,Eyebrows,Finalize}`, `UI_BP_ColorEntry`, `Common/Buttons/UI_BP_CharCreatorButton`, `UI_BP_ColorSwatchButton`, `Common/UI_BP_ColorSwatchGrid` |
| Dialogue / subtitles | `HUD/Subtitles/UI_BP_Subtitle` + `UI_BP_Subtitle_Element`, `HUD/Subtitle_HUD/UI_BP_Subtitle_HUD`, conversation options `Interact/UI_BP_OptionPanel` |
| Field guide / collections | `Menus/FieldGuide/UI_BP_FieldGuide`, `Collections/UI_BP_FG_Collections` + `UI_BP_COLButton` / `UI_BP_CollectionItemButton` / `UI_BP_FG_CollectionsDetails`, `Quests/UI_BP_FG_QuestsScreen`, `Talents/UI_BP_FG_TalentsScreen`, `OwlMail/UI_BP_FG_OwlMailScreen` |

## Phase 2: the runtime (`crates/client/src/hlui/`)

### Loading (`mod.rs`, `HlUi` resource)
A background thread (shared provider) decodes a requested blueprint and every user widget it
nests, every brush resource (textures through `ui_theme::load_tex`, BCn passthrough; UI
materials as a still "look", below) and every font face, plus HL's strings and HL's
`UIScaleCurve` from `Phoenix/Config/DefaultEngine.ini`. Textures are handed to the renderer
at most 2 MiB per frame (the world's `RenderAssetBytesPerFrame` budget is shared — see Known
issues). Item icons resolve by HL's naming: `UI_T_<ItemID>`, gear `UI_T_GA_<Slot>_<NNN>[_F|_M][_House]`.

### Layout mapping (`build.rs`)
| UMG | bevy_ui |
|---|---|
| CanvasPanel child | absolute "slot" node per axis: point anchor = `left: anchor%` + px margin (alignment folded in, or a `-alignment%` translate when auto-sized); stretched = `left/right: anchor%` + margins; `ZOrder` → `ZIndex`. Children docked to a canvas corner (anchor 0 + alignment 0, or anchor 1 + alignment 1) are laid out **in flow** in the canvas's single grid cell instead, so the canvas measures them — UMG's canvas desired size — and grows with dynamic content; the others set a minimum size by `SConstraintCanvas::ComputeDesiredSize` (every visible child's size, plus |offset| when docked at 0 or 1) |
| Overlay and single-content widgets (Border, Button, ScaleBox, SizeBox, user widget, named slot, Retainer/Invalidation boxes, switcher) | one-cell grid: `1fr` tracks when the box has a definite size, `auto` when it sizes to content; H/V alignment → `justify_self`/`align_self`; non-fill children capped at the cell (Slate's min(desired, allotted)) |
| Horizontal / Vertical box | flex row/column; Fill slots grow by weight with `flex-basis: 0` in a definite box, and behave as Auto in a content-sized one (Slate: no free space to share) |
| ScaleBox `UserSpecified` | the subtree is built at that scale |
| Render transform | `UiTransform` (translation x scale, scale, angle; pivot = centre) |
| Brush Image / Box / tiling | `ImageNode` stretch / 9-slice (corner = margin x ImageSize, like Slate) / tiled |
| Text | HL's font face, pt x 4/3 px, HL's localized label, justification, wrap, shadow/outline colour |
| Grid / UniformGrid | CSS grid at the slots' rows/columns (`SlotPadding` → gaps) |
| Visibility / RenderOpacity | `Display::None` / `Visibility::Hidden`; opacity multiplied down the tree onto image/text colours |

"Definite" is propagated down the tree (`pdef`): a stretched widget whose parent sizes to its
content still reports its desired size (as a minimum), as UMG's desired-size pass does.
Resolution independence: every length is design units (HL's 1080p) x HL's own DPI curve
(shortest side), recomputed on resize (screens rebuild).

### Behaviour (`anim.rs`) and binding
- Widget animations play from HL's own keys: `RenderOpacity`, `RenderTransform`
  (translation/scale/rotation), `ColorAndOpacity`, `Visibility`. Not played: slot/material
  parameter tracks (`LayoutData.Offsets`, `Padding`, `MatRef_*`) and events.
- Buttons swap HL's Normal/Hovered/Pressed brushes; scroll boxes scroll with the wheel.
- Blueprint graphs never run. Screens bind our data by widget name
  (`HlInstance::get("MoneyBar/GalleonsText")`, nested user widgets as `<Instance>/<Widget>`):
  `set_text`, `set_shown`, `set_image`, `set_tint`, `anim::set_switcher`, and spawn list entries
  (`spawn_widget(.., holder: Some(node))`) into HL's containers.
- UI materials (`MI_UI_*`) are drawn as a still look: their first UI texture, its alpha (or
  brightness for opaque masks), tinted by the material's base colour parameter (`Smoke Bright
  Color`, `Tint`, `Color`; accents like aurora/glow/glitter skipped). Additive or animated
  effect materials (sparkles, glows, ripples, flares, dissolves) are left out — a still frame
  of them is a blob.

### Screens
| Screen | Status |
|---|---|
| Vendor (`J`; `Tab` Buy/Sell, `PgUp`/`PgDn` vendor, click = select, click again / `F` = buy or sell one) | **HL's `UI_BP_Vendor`**: smoke column, shop sign + `UI_T_VendorShopIcon_<id>` + HL shop name, Buy/Sell nav tabs with HL's brackets, money bar, items grouped by HL's vendor categories in HL's item tiles (icon, rarity frame, count, selection border + `ShowSelected`/hover animations), HL's details panel (name, rarity, description, price), HL's error banner + `TriggerErrorMessage` for refused trades, legend bar. Same `BuyItem`/`SellItem`/`VendorOpen` requests as before; the server decides. |
| Gear / inventory (`I`; `Tab` Gear/Items, `Esc` back) | **HL's `UI_BP_FG_GearScreen`**: the six HL gear slot buttons (`UI_BP_GearButton`) with the equipped piece's HL icon and rarity frame, HL's slot titles, player name + galleons; a slot opens HL's `InventoryBox` grid of that slot's carried gear (HL tiles), HL's `UI_BP_FG_GearInvTooltip` with name, rarity ("Well-Appointed" etc., HL's own words), description and "Equipped Item"; click again equips / unequips; Items mode lists consumables, click again uses. Wand/broom/mount slots hidden. |
| HUD | **HL's `UI_BP_PhoenixHUDWidget`** placement: `QuickHealthActions` (health meter = our HP, potion count = Wiggenweld carried), `FinisherMeter` (five sections = our Ancient Magic), and our 15 spells in HL's `UI_BP_ActionRingItem` slots with HL's spell icons (cooldown shade, red when not castable). Everything else HL places is hidden; the HUD hides under the shop/gear screens. The hand-built mana bar and numbers stay (HL has no mana). |
| Map + Floo (`M`) | **HL's `UI_BP_OverlandMapScreen`** over **HL's painted overland map** (`UI_T_MiniMap_Overland_2048_D`, the minimap art; drag pans, wheel zooms): HL's fireplace icons (`UI_T_Fireplaces` / `_Undiscovered`) and player blip placed by the calibration below, HL's Floo list (`UI_BP_FastTravelList` of `UI_BP_FastTravelButton`s, discovered first) with HL's place names (`FT_*` string keys), HL's Hogwarts / Hogsmeade map buttons (zoom to the castle / village and list their points), HL's map tooltip (name, HL description, travel hint). Click selects, click again travels (same `FlooTravelRequest`). |
| Settings (`Esc` with no other screen open) | **HL's `UI_BP_SystemMenu`**: HL's category bar (`UI_BP_FG_CategoryBarButton`, HL's category icons), the async pages Display / Graphics / Audio with HL's own controls bound to ours: Window Mode + Resolution (`UI_BP_SettingsDropDownButton`), Global Quality Preset, Music Volume (`UI_BP_SettingsSliderButton`, left / right half steps). Saved to `settings.ron` and applied live (through the launcher when it runs, `launcher::InGameSettings`). Rows with nothing of ours behind them are hidden. |
| Loading screens (standalone `play` and the launcher's) | **HL's `UI_BP_NewLoadingScreen`**: the 16:9 loading art fitted to the window, HL's hint panel with HL's own `LoadingScreen_*` tips (rotating with HL's `NextTip` animation); our readiness stage line, progress bar and the crest spinner stay on top. Fades with the screen. |
| Subtitles | **HL's `UI_BP_Subtitle_HUD` / `UI_BP_Subtitle_Element`**, text = HL's own subtitle string for the line id (HL's dictionaries cover every voiced line: 142 of 142 in the cached VO set vs 3 from the VO override table), prefixed with the speaker's HL name. |
| Loot / item notifications | **HL's `UI_BP_NotificationPanel` + `UI_BP_NotificationItem`** top-right: HL's icon, name and count, `NotificationIN` / `OUT`. Posted automatically for every item / galleon gain in the inventory sync (the first sync after joining only replaces the client's empty default, so its galleons aren't a gain; the server sends no join sync), and by anyone via `hlui::notify::HlNotify`. |
| Collections (`L`) | **HL's `UI_BP_FG_Collections`**: HL's category cards (`UI_BP_COLButton`) with counts and HL's category title / description (`Category_*`). Exploration (our collectibles, with the per-kind breakdown), Gear, Potions filled here; other categories appear when a feature fills `hlui::collections::CollectionCounts`. |
| Character creator (`openhl create`, launcher, F12) | **HL's `UI_BP_AvatarCreator` frame**: section header, HL nav bar of our tabs (`UI_BP_NavBarButton`), actions as HL `UI_BP_MenuTextButton`s, HL's legend bar. Each page mixes, in HL's own per-page order (`openhl assets ui dump UI_BP_CharCreator_*`, 2026-10-02): HL icon grids (`crate::hlui::creator_grid`: `UI_BP_ItemScrollBox` of `UI_BP_CharCreatorButton` tiles) for body preset, face/eyebrow shape, hairstyle, scars & moles, glasses and gear — real `UI_T_GA_*` icons where HL has them (glasses/gear), a hue-stepped placeholder swatch where it doesn't (the five shape/style categories: HL has no icon art for those either, confirmed via `DT_AvatarPresets`); plain `UI_BP_SettingsDropDownButton` rows (left / right half steps) for everything else, with a real colour-swatch chip on the four colour-preset categories and dyes (`swatch_color`/`dye_color`, the catalog's own material tints). The house step (a dedicated "House" tab) is HL's own `UI_BP_HouseSelection` + `UI_BP_HouseSelectButton` with HL's real crest art (`crate::hlui::house`). The creator's own actions drive it (same `UiAction`s, now including `Pick` for a grid/crest click and `Reset`). |
| Input-key glyphs, rarity tints (all screens) | HL's key art (`UI_T_cbi_Keyboard_<Key>`, `UI_T_cbi_Mouse_*`) on every legend bar (`build::bind_legend`, `keys_ready`); rarity colours from HL's `UI_DT_ColorTable` rows `UI.Rarity.<Tier>.<Outline\|Back\|Text\|Glow>` (`vendor::rarity_color`) on tiles, tooltips and the vendor details header. |
| Combat (enemy callout, boss meter, damage numbers, reticles, name plates, telegraphs) | **HL's `UI_BP_EnemyCallout` / `UI_BP_HUD_BossMeter` / `UI_BP_DamageIndicator` / `UI_BP_Reticule` / `UI_BP_AimLock_Reticule` / `UI_BP_CreatureCallout`**, the enemy bar's real animated material as a `UiMaterial` (`hlui::uimat`), see docs/design/authenticity-audit.md. |
| Field guide shell, quests, talents, owl mail | not yet (`UI_BP_FieldGuide`'s nav bar and async pages decode; `ui dump --deep UI_BP_FieldGuide`). |

### Map art calibration
HL keeps the minimap's world extent in native code. Fitted once against the 50 overland /
Hogsmeade Floo points (grid search for scale + offset maximising points on painted land: 46 of
50; the castle and Hogsmeade points sit on their drawings): on the 2048 px texture
`px = (UE_x + 10000) / 398`, `py = (UE_y + 815500) / 398` (`hlui::map::CAL`).

### Async pages
HL streams most menu pages through `UI_BP_AsyncLoadWrapper` (`ChildWidgetClassRef`, a soft
class). The decoder records it as `Widget::async_child`, the loader decodes that class with the
rest, and the builder draws it in the wrapper's place, so `UI_BP_SystemMenu`,
`UI_BP_FieldGuide`, `UI_BP_AvatarCreator` etc. come complete.

## Hooks for other features (potions / gathering / beasts, living castle, ...)
- `HlUi::request(name)` / `ready(name)`; `build::spawn_widget(commands, ui, theme, name, parent,
  holder, scale, phys)` → `HlInstance`; `inst.get("Nested/Widget")`; `set_text`, `set_image`,
  `set_shown`, `set_tint`, `set_opacity`, `anim::set_switcher`, `HlAnimPlayer::play`.
- `HlUi::item_name(id)`, `loc(key)` (case-insensitive), `request_icons(ids)` / `icon(id)` (HL's
  item icons by HL's naming), `dpi_scale(window)`.
- `vendor::bind_icon(...)`: fills one HL item tile (`UI_BP_InventoryIconButton`).
- `notify::HlNotify { item, header, count }`: HL's loot toast.
- `collections::CollectionCounts`: a card on HL's collections page.
- `world::HlWorldWidget::new("UI_BP_InteractButton", offset).text("DisplayText", ..)` on any
  entity: an HL widget projected over it each frame (NPC names, interaction prompts, blips);
  removing the component removes it.
- `build::bind_legend(commands, ui, legend_item, &["F"], "Brew", scale)`: HL's key glyphs.
- `vendor::rarity_color(theme, rarity, "Outline")`: HL's rarity colours.
- Widgets for those features (all decode; `assets ui dump --deep`): potion station
  `Nurturing/Brewing/UI_BP_BrewingMenu` (+ `UI_BP_BrewingRecipeButton`, `_RecipeIngredients`,
  `_TimeAndYield`, `_BrewingInProgress`, `_BrewingComplete`, `UI_BP_PotionDetails`,
  `UI_BP_BrewingSite_HUD`); herbology `Nurturing/Herbology/UI_BP_HerbologyMenu` (+
  `_SeedSelection`, `_SeedTooltip`, `UI_BP_PottingDetails`, `UI_BP_HerbPlot_HUD`); beasts
  `Nurturing/Creatures/UI_BP_CreatureManagementScreen` (+ `UI_BP_CreatureButton`,
  `UI_BP_CapturingWidget`, `UI_BP_CreatureStatusWidget`); ingredient inventory
  `Menus/FieldGuide/Inventory/UI_BP_FG_InventoryScreen` (`UI_BP_ItemScrollBox` grids of
  `UI_BP_InventoryIconButton`); interaction prompts / NPC names `Interact/UI_BP_InteractButton`,
  `UI_BP_OptionPanel`, `UI_BP_LookAtWidget`, `Actor/UI_BP_InteractBlip`, `Actor/UI_BP_TargetBlip`.

`OPENHL_HLUI=0` keeps the hand-built screens only (A/B); the old `I` screen stays available
either way until the HL inventory screen replaces it.

### Verification
- `openhl uipreview <vendor|inventory|hud|map|settings|collections|notify|UI_BP_Name> [--size WxH] [--screenshot png] [--tree txt]`:
  one screen in its own window over HL's loading art with sample data (no server, no world),
  screenshotted through its states (vendor: buy, item selected, sell), with `--tree` writing
  every node's resolved rectangle/style — the fast loop for matching HL's look.
- In game: bot steps `vendorui <vendor id> [sell]`, `vendorsel <item id>`, `invui`, `closeui`
  (no OS input), plus the existing `buy`/`sell` steps; screenshots via `shot`.

## Known issues / gaps
- **Bevy atmosphere probe panic under a starved upload budget**: `bevy_pbr`
  `atmosphere::environment::prepare_probe_textures` unwraps its environment-map `GpuImage`;
  when many textures are added the frame that map is created, `RenderAssetBytesPerFrame`
  defers it and the render thread panics. Found when the vendor art was requested at startup;
  avoided here by loading screens on first open and capping UI uploads at 2 MiB/frame. The
  `unwrap` itself is stock Bevy in `vendor/bevy_pbr` (render-perf's area) — reported, not
  patched.
- Animated UI materials (HL's shimmer / glitter / panning masks: additive blends over panning
  textures in UI material graphs) are not drawn: bevy_ui would need a custom `UiMaterial`
  shader per material family. Their widgets are hidden or drawn with the static base texture.
- RetainerBox effect materials (HL post-processes some subtrees, e.g. the shop smoke) are
  not applied; the subtree is drawn plainly.
- Text desired sizes are estimated where UMG needs them before layout (canvas extents); bevy
  measures the rest.
- Rich text decorators (`{UMGUINavigateLeft}` input glyphs, `<img>`) are stripped to plain text.
- Gear icons: HL keeps per-gender/house variants; we show the first (female/Gryffindor first).
  `icon_path` resolves both inventory ids (`<Slot>_<NNN>_<Rarity>`) and the creator catalog's own
  `GearAppearanceID`s (`GA_<Slot>_<NNN>`, `GA_` stripped before the same digit-prefix match) to the
  same `UI_T_GA_*` art, so the creator's Gear/Glasses icon grids (docs/design/M4-customization.md)
  reuse this one resolver rather than a second lookup.
- Creator icon grids for body preset, face shape, eyebrow shape, hairstyle and scars & moles show a
  generated placeholder swatch, not a rendered thumbnail: `DT_AvatarPresets` has no icon/thumbnail
  reference for these (HL's own per-tile icon comes from a Blueprint construction script, which we
  don't execute), so there is no static art to resolve. A live mesh-to-texture thumbnail renderer is
  the real fix and is unbuilt (docs/design/M4-customization.md "known gaps").
- **taffy 0.10 negative-margin bug** (reproduced standalone): an auto-sized flex container whose
  item has a negative main-axis margin collapses to zero height when its size comes from a
  content-sized ancestor. HL uses negative slot padding everywhere (overlapping decorations), so
  `build.rs` never emits negative main-axis margins: box children shift by relative offsets,
  fill children overhanging a cell become absolute insets, in-flow canvas offsets use relative
  shifts.
- Values the blueprints set at runtime are ours to set: e.g. the gear grid's scroll box size,
  rarity header tints, the item tiles' contents.
- `OPENHL_HLUI_DEBUG=NOMAX,NOXFORM,NOWEAK,NOFLOW,NOSCROLL` switches individual layout rules off
  (layout experiments with `uipreview --tree`).
