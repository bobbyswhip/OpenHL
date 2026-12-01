# Authenticity audit: our look-alikes vs HL's real assets

Owner's ask (2026-10-03): "I see you made your own healthbars overhead. I would like to use real
in-game UIs in our game because they look really nice. You also did similar with Protego and it's
not using its shader. Please fix, and scan for things we didn't implement/built our own versions
of, and let's get the real thing."

Same posture as every other asset (docs/ARCHITECTURE.md §1): nothing of HL's is committed or
shipped. Widgets, materials, textures and Niagara systems are read from the player's install at
runtime. Material graphs were read from the Creator Kit (uncooked) only to understand them
(`niagara_probe kitmat <uasset>`, `KITMAT_ALL=1` for files whose class table misresolves); the
runtime reads the retail instances' parameters and textures. Where a retail instance doesn't
override a parameter, the master's default value (a number) is the fallback.

`OPENHL_HLUI=0` keeps every hand-built version (A/B), as before.

## Combat UI contract (combat-feel agent ↔ authenticity)

`net::lockon` (combat feel) owns the **data and behaviour**: who is targeted (`LockOn`), the
incoming bolts (`Threats`), the camera pull, Tab cycling, spell-set/loadout behaviour.
`hlui::combat` (authenticity) owns the **visuals** and only reads those resources; it never
decides targeting. If `LockOn` / `Threats` change shape, `hlui::combat::{lock_reticle, telegraphs}`
are the only readers.

## What was replaced (this pass)

| Ours (before) | HL's real asset now used | Code |
|---|---|---|
| Overhead enemy bar: flat red `bevy_ui` bar + square level badge, blue while Protego | `/Game/UI/Actor/UI_BP_EnemyCallout` (level triangle `UI_T_HUD_EnemyLevel_BG/_SD`, HL name from `EnemyID` via HL's string table, frame `UI_T_white_outline`) with `UI_BP_FancyEnemyHealthBar`'s `TheBar` drawn by its real material `UI_MI_HealthBar_A` → `UI_M_HealthBar_Material_A` (panned noise A/B warped by two panned normal maps, through the `UI_CA_EnemyHealthBar` curve atlas; Progress / GhostProgress / Depleting), HL's `Intro` / `Outro_Erode` animations | `hlui/combat.rs`, `hlui/uimat.rs` + `healthbar.wgsl` |
| Bosses: same small bar | `/Game/UI/HUD/BossMeter/UI_BP_HUD_BossMeter` (top centre, `ShowBossHealthMeter`) for the nearest engaged named boss; no overhead callout | `hlui/combat.rs` |
| (none) damage numbers | `/Game/UI/Actor/UI_BP_DamageIndicator` + its `Damage` animation over enemies that lose health | `hlui/combat.rs` |
| Crosshair: 4 px white square | `/Game/UI/HUD/Reticles/UI_BP_Reticule` → `Primary` (`UI_T_Aim`) | `hlui/combat.rs`; `net/hud.rs` hides the square |
| (none) lock-on marker | `/Game/UI/HUD/Reticles/UI_BP_AimLock_Reticule` (lock rings `MI_UI_LockOnReticle`, red dot on a hard lock) at `LockOn::point` | `hlui/combat.rs` |
| (none) attack telegraph | HL's attack indicators `/Game/VFX/Niagara/MechanicsFX/AttackIndicatorFX/VFX_NS_AttackInd_Enemy` / `_Enemy_Unblock` (`User.EstimatedTime`, `User.PerfectTiming` = HL's Protego `PerfectTime` 0.1 s) over an enemy starting an attack and over each `Threats` caster | `hlui/combat.rs`, registered in `worldfx` |
| Player name tags: plain white text | `/Game/UI/Actor/UI_BP_CreatureCallout`'s name border (`UI_T_CalloutName_BG` + `TargetName_Label`), creature status / health / level collapsed. HL has no player plate (single-player); this is HL's own callout plate | `hlui/combat.rs`; `net/avatar.rs` skips the text tag |
| Protego shell drawn by the generic "fresnel shell" family | Dedicated families from the masters' graphs: `VFX_MM_Bubble` (`VFX_MI_Protego_ColoredBubble_Avatar`: two iridescence gradients by camera vector + panned iridescence normal, lerp fresnel, colour fresnel, mask fresnel, diffuse gradient), `VFX_M_ProtegoShield_WaveLines` (ring texture panned up the sphere, warped by two panned noise lookups, rim fresnel, 200 cm depth fade), `VFX_MM_AOE_Blast_01` (`VFX_MI_ProtegoIntersection_V2` / `VFX_MI_ProtegoOn`: rim cheap-contrast `MF_Fresnel_TwoSided` with wisps, intersection depth fade, inverted-fresnel term, noise erosion). The activate / block (`Impact_V3`) / break (`Fail_V3`) systems all use these, so hit reactions and the break pick them up | `spellvfx/render.rs` (families 9–11, 4 texture slots), `spellvfx/spellvfx.wgsl` |
| Refused-cast / Stunned / Disarmed banner text | HL's centre error banner `/Game/UI/HUD/Notifications/UI_BP_ErrorMessage` (`ShowErrorMessage`) inside HL's HUD | `hlui/hud.rs`; `net/hud.rs` keeps only the KO countdown |
| Curfew suspicion meter: gold-bordered bar + name text | `/Game/UI/Actor/UI_BP_TargetBlip` → `NPC_AlertMeterGroup` (frame `UI_T_HUD_NPC_WhiteFrameBlip`, HL's ring fill material `UI_M_HUD_Ring_Alert_Fill_Mat` over `UI_T_HUD_Ring_Alert_Fill`, `UI_T_HUD_NPC_Alert` icon red when spotted), `ShowAlertMeter` | `school/ui.rs` (`hl_alert`), `hlui/uimat.rs` + `fill.wgsl` |
| Gathering prompt: bottom-centre text line | `/Game/UI/Interact/UI_BP_InteractButton` over the node / station / beast | `gathering/ui.rs` (`hl_prompt`) |
| Dungeon entrance: no visible prompt | `UI_BP_InteractButton` over the marker in reach (HL place name where the string table has it) | `dungeons/markers.rs` (`hl_prompt`) |
| Collectible "Found:" toast: black box | HL's notification strip (`UI_BP_NotificationPanel` / `UI_BP_NotificationItem`, `hlui::notify`) | `collect/log_ui.rs` |
| Swim / wade ripples: fading white quads | `/Game/VFX/Mechanics/Swimming/Splashes/VFX_NS_Swimming_Splash_Small` (droplets, ripple ring, bubbles) | `water/mod.rs` (quad only until the library loads) |
| Rain / snow: grey cuboid streaks / white quads | `/Weather/Rain/VFX_NS_Rain_AttachToCamera` (raindrops + rain sheets, `User.Outdoors`), `/Weather/Snow/VFX_NS_Snow_WeatherCoverage`, following the camera | `weather.rs` (`hl_weather_fx`; drop pool only until the library loads) |

Also: `hlui::world::HlWorldWidget` gained `hidden` and `pivot`, and `Anchored` is public (bind more
than texts: `inst.get(..)`, the holder's `HlAnimPlayer`).

## Full audit

Status: **done** (HL's asset in use), **partial**, **todo** (HL asset found, not wired yet),
**none** (HL has no equivalent; ours stays), **ok** (engine/dev geometry, not art).

| # | Item (ours) | Where | HL equivalent | Status |
|---|---|---|---|---|
| 1 | Overhead enemy bar | `net/hud.rs` | `UI_BP_EnemyCallout` + `UI_BP_FancyEnemyHealthBar` + `UI_MI_HealthBar_A` | done |
| 2 | Boss bar | `net/hud.rs` | `UI_BP_HUD_BossMeter` | done (threshold dividers `HealthThresholds` left collapsed) |
| 3 | Locked-target meter | — | `HUD/NPCHealthMeter/UI_BP_NPCHealthMeter` (top centre: name, level box, meter + `DamageBar` ghost, `FadeIn`) | done (pass 2): shown for an enemy `LockOn` holds (never a player, never with the boss meter up); `hlui::combat::top_meters` |
| 4 | Damage numbers | — | `UI_BP_DamageIndicator` | done |
| 5 | Crosshair | `net/hud.rs` | `UI_BP_Reticule` (`Primary`) | done (soft auto-target ring `TargetRingCanvas` todo) |
| 6 | Lock-on marker | — | `UI_BP_AimLock_Reticule`; off-screen `UI_BP_AimLock_Reticule_OffScreen` | done / off-screen todo |
| 7 | Attack telegraph | — | `VFX_NS_AttackInd_Enemy(_Unblock)` | code-done 2026-10-05: on by default (`OPENHL_ATTACK_IND=0` hides). The enemies-7 yellow columns were the texture-less `VFX_PM_Ray_2Sided` master falling to a flat quad; spellvfx now draws its `VFX_MF_RayMaskForQuad` glint (`flag::RAY`). Verified in a duel (polish-24, p24): a soft gold vertical streak ~1.5-2 m over the caster's head, not a rectangle; faint by day |
| 8 | Protego shell, waves, intersection | `spellvfx` | `VFX_MM_Bubble`, `VFX_M_ProtegoShield_WaveLines`, `VFX_MM_AOE_Blast_01` | done |
| 9 | Protego glow sphere (`FresnelSphereBlue`) | `spellvfx` | `VFX_MM_Radial_Blur_Refract_Glow` (`KITMAT_ALL=1` reads it): family `RGLOW` (12), view-angle falloff peaking at *Emissive Falloff Bias* × HL's fake-3D noise × particle colour × dynamic *Emissive* | done (pass 2; its refraction isn't drawn, the falloff function's internals are inferred from its inputs) |
| 10 | Protego placeholder bubble before the spell library loads | `net/spellfx.rs::spawn_bubble` (StandardMaterial sphere) | none needed: HL's systems once loaded | done (combat feel, 2026-10-03): `body_state` always spawns the invisible marker; the held branch starts HL's shield once the library is ready; `spawn_bubble` removed |
| 11 | Enemy shield colours | enemies agent: HL's `VFX_NS_DW_Protego_FullShield_<Colour>_Loop_V3` per `CombatState::shield` (`net::combat::SHIELD_FX`) | HL's enemy bar recolours through its curve atlas `UI_CA_EnemyHealthBar` (`LUT Selector` rows: 0 red, 1 orange-yellow, 2 green, 3 cyan, 4 purple, 5 white) | done (pass 2): type A → row 1, B → 4, boss → 5, C/D/none → red (`hlui::combat::shield_lut_row`); the 3D shields are the enemies agent's |
| 12 | Player name tags | `net/avatar.rs` | `UI_BP_CreatureCallout` name border | done (closest HL art) |
| 13 | Error / stun / disarm text | `net/hud.rs` | `UI_BP_ErrorMessage` | done |
| 14 | Knocked-out banner + countdown | `net/hud.rs` | `Death/UI_BP_GameOverScreen`, `UI_BP_WispyFade` (game over, not a KO) | partial: ours stays (HL has no timed KO) |
| 15 | Mana bar + numbers line | `net/hud.rs` | none (HL has no mana); `QuickHealthActions` meter art (`UI_T_HealthMeter_*`, `UI_T_MeterTileableFill`) could skin it | partial |
| 16 | Spell slot key labels | `hlui/hud.rs` | `UI_T_cbi_Keyboard_1..4` glyphs | done (pass 2; the "Set N" label is still text, combat feel's `DA_SwapLoadout` note) |
| 17 | Cooldown shade | `hlui/hud.rs` | `UI_BP_ActionRingItem`'s `itemIcon` = `MI_UI_ActionItemIcon` (`MM_UI_ProgressMeter`): HL's per-spell `UI_T_spellmeter_<Spell>_Overlay` lit past the spell-path gradient (`T_BasicGradient_A`), dark `UnFillColor` below, ripple line `T_CollectionsMeterLine_A` on the edge | done (pass 2; `hlui/uimat.rs` `HlMeterMaterial`, `meter.wgsl`; spells without HL meter art use their icon) |
| 18 | Interaction prompts (gathering, dungeons) | `gathering/ui.rs`, `dungeons/markers.rs` | `UI_BP_InteractButton` (+ `UI_BP_LookAtWidget` key glyph) | done (key shown as "[E]" text, glyph todo) |
| 19 | Floo prompt, school prompts | `floo/prompt.rs`, `school/ui.rs` | `UI_BP_InteractButton` | done (earlier) |
| 20 | Curfew suspicion meter | `school/ui.rs` | `UI_BP_TargetBlip` `NPC_AlertMeterGroup` | done |
| 21 | Curfew catch bar ("break line of sight") | `school/ui.rs` | none (HL has no catch channel) | none |
| 22 | Caught fade | `school/ui.rs` | `Death/UI_BP_WispyFade` | todo |
| 23 | Timetable / House Cup panels | `school/ui.rs` | HL's mission-log page `Quests/UI_BP_FG_QuestsScreen` + `UI_BP_FG_QuestButton` rows + `UI_BP_FG_QuestsDetails` card (HL has no timetable) | done (pass 2; `hlui/school_panels.rs`); the always-on school HUD panel (top left) is still `ui_theme` (partial) |
| 24 | Lesson marker spheres | `school/ui.rs` | HL's interact blip `Actor/UI_BP_InteractBlip` | todo |
| 25 | Alohomora dial (2D) | `alohomora.rs` | `BP_AlohomoraLock`'s `SK_AlohomoraLock` (+ `MI_AlohomoraLock_01/02`) | done (pass 2): the real lock in front of the camera at HL's ~53 cm framing; the dial drives `outerWheel`, solved tumblers turn `innerWheel`, `lock_01` lifts on success. Our one-dial rules stay (HL's two-stick wheels / FX sockets / anims `AlohomoraLock_*_anm` not used); orientation needs authentic-2's eyes |
| 26 | Voice settings screen (F1) | `voicechat/ui.rs` | HL's settings (`UI_BP_SystemMenu`) with a "Voice Chat" tab on HL's audio page: HL's `UI_BP_SettingsDropDownButton` (mode, PTT key, microphone), `UI_BP_SettingsSliderButton` (volume, gain, threshold), `UI_BP_SettingsCheckboxButton` (noise suppression, test mic) | done (pass 2; `hlui/settings.rs`, F1 opens it); per-player mute + live mic meter stay on the old screen (Shift+F1): partial |
| 27 | Speaking indicator bars | `voicechat/ui.rs` | none (HL has no voice chat) | none |
| 28 | Compass / minimap | — | `HUD/MiniMap/UI_BP_MiniMap` (round window, trim border, player blip) over HL's overland map art; compass icons `HUD/HUDCompass/UI_BP_CompassIcon` | done (pass 2) for the overland minimap (`hlui/hud.rs::minimap`, `minimap.wgsl`; HL's minimap material is native, so the art is drawn camera-up in HL's window); Hogwarts floors / dungeon minimaps and map icons on it todo |
| 29 | Loading cover | `loadscreen.rs`, `transit.rs` | `UI_BP_NewLoadingScreen` | done (earlier) |
| 30 | Floo travel overlay | `floo/travel.rs` | HL loading art + `transit` curtain (`UI_BP_NewLoadingScreen`) | done (earlier; overlay only shows without the curtain) |
| 31 | Rain / snow particles | `weather.rs` | `VFX_NS_Rain_AttachToCamera`, `VFX_NS_Snow_WeatherCoverage` | done (heavy rain `VFX_NS_Rain_Heavy_Master` for storms todo) |
| 32 | Wet-ground disc | `weather.rs` | HL's global weather coverage parameters (no asset) | none |
| 33 | Swim ripples | `water/mod.rs` | `VFX_NS_Swimming_Splash_Small` (also `_Head_Slow/_Fast`, `SwimmingFeet_*`, `SwimExit_Splash`, `Dive_Splash_Enter`) | done (small splash; per-limb splashes todo, traversal) |
| 34 | Capsule shadow blob | `render/capsule.rs` | engine capsule shadows (`r.CapsuleShadows`), no asset | none (render lead) |
| 35 | Ghost material | `net/ghost.wgsl` | HL's `Ghostify` permutation instances `/Game/PermutedMaterials/HandCrafted/MI_*_Ghosted` | partial (living castle: ours reproduces Ghostify with HL's per-character params) |
| 36 | Dungeon beacons (glowing cylinders) | `dungeons/markers.rs` | HL's world beacon `VFX_NS_World_Beacon_YellowLoop` (entrances) and mission beacon `VFX_NS_Mission_Beacon_WhiteLoop` (exit) | done (pass 2; `markers::hl_beacons`, cylinder only until the library loads) |
| 37 | Placeholder spell visuals before the library loads | `net/spellfx.rs` | HL's spell systems once loaded | partial (warned in the log, as designed) |
| 38 | Collectible toast | `collect/log_ui.rs` | `UI_BP_NotificationPanel` / `UI_BP_CollectionNotification` | done (generic notification item; collection-specific item todo) |
| 39 | Old `L` / `I` / map / gathering panels | `collect/log_ui.rs`, `inventory/ui.rs`, `floo/map_ui.rs`, `gathering/ui.rs` | HL screens (`hlui::*`) | done (earlier; hand-built only with `OPENHL_HLUI=0`) |
| 40 | Creator thumbnails for shape presets | `hlui/creator_grid.rs` | none (`DT_AvatarPresets` has no icons) | none |
| 41 | Launcher frontend | `launcher/frontend.rs` | `UI_BP_FrontEnd_Menu`, `UI_BP_StartPage` | partial (HL theme art; not HL's layout) |
| 42 | Streaming debug overlay, adapter error panel | `world/stream.rs`, `render/adapter.rs` | dev UI | ok |
| 43 | Offline capsule / ground plane, decal cube, water quads, reflection probe spheres | `play.rs`, `decals.rs`, `water`, `render/reflections.rs` | engine / dev geometry | ok |
| 44 | Placeholder sounds | `sfx` | HL Wwise banks already used for spells, Protego, weather; no placeholder tones found by grep | ok |

**Counts (after pass 2 + integration fixes):** 44 items — done 27 (pass 1: 1, 2, 4–6, 8, 12, 13,
18–20, 29–31, 33, 38, 39; pass 2: 3, 9, 11, 16, 17, 23, 25, 26, 28, 36), partial 7 (incl. 7, now off
by default), todo 2 (10, 22), none 5, ok 3.

## Edits in other owners' files (minimal, noted)

- `net/hud.rs` (combat): overhead bars skipped, crosshair hidden, stun/disarm/denied text skipped
  when `hlui::enabled()`.
- `net/avatar.rs`: player text tag skipped when `hlui::enabled()`.
- `worldfx/mod.rs`: `EXTRA_SYSTEMS` also loads `hlui::combat::FX_SYSTEMS`, `water::SWIM_SPLASH`,
  `weather::HL_RAIN/HL_SNOW`.
- `water/mod.rs` (traversal): HL splash instead of the ripple quad once loaded.
- `weather.rs`: HL rain/snow effect; drop pool hidden while it plays.
- `dungeons/markers.rs`, `dungeons/mod.rs`: `hl_prompt`.
- `gathering/ui.rs`: `hl_prompt` + target position.
- `collect/log_ui.rs`: finds → `HlNotify`.
- `school/ui.rs` (school agent idle): `hl_alert`; pass 2: `SchoolUi::panel` rows for HL's page.
- Pass 2: `dungeons/markers.rs` `hl_beacons`; `alohomora.rs` `lock3d` (+ dial hidden once the lock
  is up); `voicechat/ui.rs` F1 → HL settings voice tab; `hlui/map.rs` `origin` made `pub(super)`;
  `hlassets::decode::bcn` decodes `PF_FloatRGBA` (curve atlases) for the CLI / loaders.

## Remaining gaps / next

- Verification: tester request `authentic-1` (before/after screenshots of the enemy roster,
  Protego, rain). Headless: `cargo check --workspace`, clippy, unit tests in `hlui::combat` /
  `hlui::uimat`.
- WGSL is validated only when the pipeline compiles in a windowed run (authentic-1 item 6).
- Pass 2: the lock reticle's sparkles are HL's `MM_UI_GlitterRise` live (`HlGlitterMaterial`,
  additive). Still not drawn: `UI_BP_EnemyCallout`'s `EmbersCard` (`UI_M_SparkBillow_A`, a
  flipbook driven by a `Time` parameter only HL's widget animation sets, played on defeat) and the
  callout's erosion retainer material.
- Tester requests: `authentic-1` (pass 1), `authentic-2` (pass 2).
- Integration fixes (enemies-7): attack indicator off by default (row 7); the minimap view is our own
  node in HL's `mapHolder` (HL's `MinimapBackground` has no size of its own) with `defaultMapImage` hidden.
- Left: 10 (combat feel's one-liner), 22 (caught fade → `UI_BP_WispyFade`), embers/erosion,
  minimap icons and interior minimaps, per-player mute in HL style.

### Combat feel hand-off (combat-feel agent, 2026-10-03)
Data for the widgets, all documented in docs/design/combat-feel.md:
- `net::lockon::{LockOn, Threats}` (unchanged shape).
- `net::combat::ClientLoadout` (`active_set()`, `active`) drives the four `PCActionRing` slots
  in `hlui/hud.rs`. The "Set N" text there is a plain placeholder: replace it with HL's
  set-swap art (`DA_SwapLoadout` / `UI_ActionSelection_Swap_Loadout`) when you get to row 16.
- `net::combat::CombatFeelEvent` (perfect block, combo + bonus, perfect dodge, takedown, our
  counter Stupefy and finisher) is for feedback widgets and sounds.
- `CombatState::{counter_until, combo_step, control_until/control_spell}` are replicated, e.g.
  for a "counter ready" glow or Levioso's float pose.
