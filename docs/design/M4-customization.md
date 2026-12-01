# M4 — Full character customization (design note, for approval)

Source: docs/research/customization-voices-seasons.md Part A.

**Done when:** an in-game creator with HL's tabs (Body, Complexion, Eyebrows, Face, Hair,
Voice, Finalize) offers every HL option; your character renders exactly as built; other players
see it identically; gear with dyes/transmog works.

## Facts that shape it
- No morph targets: face variety = swapping head meshes (heads share the biped skeleton).
- Preset categories = pick-one data assets (body presets, heads, eyebrows, eyes, hairstyles
  52/gender, hair colours 32/gender, …); Complexion / scars / freckles / moles / makeup =
  texture-mask overlays blended in the head material.
- Non-visual: pronoun, voice type + pitch, heritage, glasses.
- Gear: `GearItems` + `GearAppearanceItemDefinition`, 12-region swatch/scalar dye system.

## Build
- Catalog read from the install (DT_AvatarFullbodyPresets, /Game/Data/AvatarPresets/…, gear
  tables) by the runtime asset core → our `AppearanceCatalog`.
- `Appearance` = compact ids + small parameter list (~64 bytes): gender, body preset, head,
  skin tone, eyes, eyebrows, hair style + colour, overlay layers (id + opacity), voice + pitch,
  6 gear slots + dye swatches, house. Replicated once / on change (M3 path).
- Renderer: modular meshes on the shared skeleton (multi-mesh binding already in the viewer),
  head material with overlay layers, hair material, dyeable gear materials.
- Creator UI (Bevy UI) with the live character preview; saved per account (M8 persistence;
  local file until then).

## As built (2026-09-30)
- **Data**: `hlconv avatar --out <cache>\avatar` (tools/hlconv/src/AvatarExport.cs) → `catalog.json`
  (15 preset categories × 2 genders from `DT_AvatarPresets`, 30 quick presets, piece DAs with rule
  variants, all 465 gear appearances with per-house diffs, a 255-entry hue-sorted dye palette, glasses)
  + `assets\` (LOD0 glbs, material JSON, KTX2; heads with morph targets). ~4.5 GB with the starter gear
  set; `--match *` for all gear. `VectorOverrides` maps need a `MapStructTypes` hint (else null).
- **`shared::appearance::Appearance`** (62 bytes worst case in postcard): 1-based catalog ids, 4
  face-marking layers (id + opacity: complexion, freckles, scars/moles, makeup mask), 4 makeup colours,
  pronoun / voice + pitch / heritage / house, 6 gear slots + 4 dye channels each. `shared::net`
  re-exports it; `Hello` carries it; `SetAppearance` re-dresses online (protocol id bumped).
- **Client `appearance` module**: one builder for every character — bare `Biped_Skeleton` rig (owns the
  AnimSet) + parts bound by joint name (cloth joints re-parented, the head's own face rest pose copied
  onto the rig's face joints); `AvatarMaterial` = hlmaterial's StandardMaterial + `avatar.wgsl`
  (MF_Skin layer order, hair DAO/THV colours, iris, MM_ClothSwatch regions/overlays/dyes).
- **Creator**: `openhl create` (HL's 7 tabs + Gear + House), F12 in `openhl play`; saves
  `%LOCALAPPDATA%\OpenHL\characters\<name>.ron`; `openhl play --character <name>`.
- **Cloth fix (2026-09-30)**: region-id (R8) textures must load as linear (they were widened to sRGB,
  so every region read as 0 = black); swatch diffuse + MRAB + normal are sampled per region (6 swatch
  sets per garment), MRAB roughness/metal/AO and `Normal_Intensity` applied; garments swap to their
  `Robe Type` variant under a robe.
- **Known gaps**: cloth fuzz/scatter aren't modelled; without cloth simulation some lower-body pieces
  poke through robes/coats at rest; the grow-mask input order of `MF_GrowControl` is inferred; female bodies animate on the
  generic skeleton's proportions (face joints use the head's own rest pose). (Rule-based mesh variants
  were once applied for hats and sleeves only: now every piece's `MeshOverrides` are evaluated, see
  "Clothing layering (HL's method)" below.)
- **Fixed (2026-10-02): heads/hair floating at the feet, rarely, mid-walk.** Root cause: parts bind to
  the rig by remapping each `SkinnedMesh`'s joints onto the rig's own joint entities once
  (`appearance::bind_parts`), which is correct and idempotent — but `bevy_world_serialization`'s
  `WorldAssetRoot` spawner can despawn and respawn an *already-bound, already-shown* part's instance
  later in the game, re-triggering `WorldInstanceReady` on the same part entity. This is a known
  upstream quirk (see its `world_asset_spawner.rs`: a gltf's several sub-assets — meshes, morph targets,
  materials — each fire `AssetEvent::Modified` on the parent asset as they finish loading; only a 2-frame
  debounce, keyed by *asset id*, absorbs the burst). Heads (morph targets) and hair (extra textures)
  load slower and in more pieces than the body, so they're more likely to still be arriving past the
  debounce window — and because the debounce key is shared per asset, one NPC's still-loading hairstyle
  can trigger a reload of *every other, already-walking* character wearing the same hairstyle glb. The
  respawned children start at their own glb's local origin (unbound = the character's feet) until
  re-linked. We already re-link correctly (the part's spawn observer re-adds `PendingBind` on every
  `WorldInstanceReady`, and `bind_parts` is written to be idempotent) — the bug was that the part stayed
  *visible* across the one-or-more frames between the despawn and the re-link, showing the raw pose.
  Fix: the observer also hides the part again (`Visibility::Hidden`) on every trigger, not just the
  first; `bind_parts` reveals it again immediately once rebound, *unless* a whole new look is still
  loading (`av.loading`), in which case `reveal_parts` shows it with the rest of the look as before.
  Added `appearance::warn_unlinked_on_reveal` as a standing debug check: whenever a part's `Visibility`
  flips to shown, it verifies every skin joint's `ChildOf` chain actually reaches the rig (directly, or
  via the cloth-joint re-parenting) before it reaches the part's own root, and warns (naming the part)
  if not — so a regression anywhere in this bind/hide/reveal path shows up in the log immediately instead
  of as a silent rare visual glitch. (NPC-side ghosts have a related but separate bug in
  `net::npcs::collect_look_rig`, owned by the population/ghosts work: it doesn't clear its `LookRig`
  bone map before repopulating on a re-trigger, so stale entries can survive a reload — not touched here.)
- **Fixed (2026-10-02): hats/hoods floating below the character.** Separate, static bug on the
  player's own character (reported alongside the one above): `bind_parts`'s `redirect_head` — attach
  at the rig's `HeadSocket` instead of the coincidentally-named anatomical `Head` bone — was gated to
  `PartRole::Hair` only. Hats and hoods are `PartRole::Gear`, so they never got it: every sampled hat
  (`SK_HUM_M_Hat_WizardFedora_Master`, `_Bowler01_`, `_LodgokHelmet_`, `_SplitRimFedora_`,
  `_ExplorerHat01_`, confirmed by decoding and dumping their joints) turns out to be built exactly like
  a scalp-only hairstyle — a 2-4 bone rig under `Armature > Head`, no `Hips` — so each one's lone `Head`
  joint exact-matched the rig's real anatomical `Head` bone (same name, wrong bone and orientation) and
  rendered wherever that bone points instead of at the socket. Fix: generalised the condition to any
  part that isn't the `Head` mesh itself and has no `Hips` (covers hats/hoods, and masks/some glasses if
  built the same way), not just `PartRole::Hair`. NPC schedules never equip hats
  (`server::population::appearance_for` only randomises the Outfit slot), so this only ever showed on a
  player-chosen look. Wand (rigid prop at `SKT_RightHand`, `net/wand.rs`) and broom (rigid prop measured
  from its own bones once then only hidden/shown, `net/broom.rs`) checked and unaffected: neither is
  skinned, so neither goes through `bind_parts` or can land on the wrong bone this way.
- **Icon grids + house step (2026-10-02)**, closing hl-ui.md's "HL's icon-grid pages ... not yet"
  gap. Ground truth first (`openhl assets ui dump UI_BP_CharCreator_*`, `UI_BP_HouseSelection`): HL's
  real pages mix three widget kinds (`UI_BP_ItemScrollBox` grids of `UI_BP_CharCreatorButton` hex tiles
  for shape/style/marking pickers, `UI_BP_SettingsSliderButton_Snapping` for colour pickers, plain rows
  for everything else), and group categories differently than our old tabs guessed: Face is face shape +
  skin tone + glasses, Eyebrows is eye colour + eyebrow colour + eyebrow shape, Hair is hair colour +
  hairstyle, Body is only the 30 quick presets. `fields()` now matches that grouping exactly (`is_grid_field`
  decides grid vs row per field); `crate::hlui::creator` was split into `spawn_frame` (header/nav/content
  column) + `spawn_row` + `spawn_footer` (actions/legend) so a page can interleave grids and rows in HL's
  own order (new `crate::hlui::creator_grid`, generic — it lays out tiles, the creator resolves what's in
  them via `grid_spec`). Real HL art where HL has it: Glasses and the Gear tab's Item picker resolve HL's
  actual `UI_T_GA_<Slot>_<NNN>` gear icons through `HlUi::icon` (fixed `hlui::icon_path` to also accept
  the catalog's own `GA_<Slot>_<NNN>` ids, not just inventory's `<Slot>_<NNN>_<Rarity>` ids — one shared
  icon-naming resolver now serves both); the four colour-preset categories (skin/hair/eye/eyebrow) and
  dyes get real swatch chips from the catalog's own material tints (`swatch_color`, confirmed vector keys
  per category: "Skin Base Color Tint", "Dye Color", "Iris Color A/B", "Brow Color A/B"). **Confirmed
  gap, not papered over**: `DT_AvatarPresets` carries no icon/thumbnail reference for body preset, face
  shape, eyebrow shape, hairstyle or scars & moles — HL itself has no static art for these either (its
  per-tile icon is set by a Blueprint construction script we don't execute), so those five grids show a
  deterministic per-option colour placeholder (`placeholder_color`, hue-stepped — distinguishes tiles,
  is not the option's actual look) instead of a rendered thumbnail; a live mesh-to-texture renderer is
  the real fix and is unbuilt. **House step**: a new dedicated "House" tab (index 7, before Finalize)
  renders HL's own `UI_BP_HouseSelection` + `UI_BP_HouseSelectButton` with HL's real crest art
  (`/Game/UI/Icons/Misc/UI_T_<House>_Large[_HL]`, confirmed present in the install) — `crate::hlui::house`.
  It only ever sets `Appearance::house`; M8 already derives the `characters.house` column from it on every
  save (`server::store::sqlite::house_of`), so the school-life agent's house points / common rooms need
  no changes here. **Reset** action added alongside Randomize (back to the gender's default preset).
  **Dev-only UI removed from the player flow**: Finalize's "Load saved" row (browsing and loading any
  saved character's look from inside a live edit — a tester convenience, not a real player flow) is now
  gated behind `OPENHL_DEV_UI=1`; the `--load`/`--gallery`/`--iter-hair` CLI flags are untouched.
  **Name validation** moved to `shared::account::valid_character_name` (the server's own rule —
  2..=24 chars, letters/digits/space/`'`/`-`/`_`, no double spaces — `server::store::valid_character_name`
  now just re-exports it) so the creator's Name row can validate live and Save can refuse a bad name
  before it ever reaches an M8 upload, instead of only failing server-side after the fact; typing now
  also accepts the server's fuller charset (space, `'`, any Unicode letter) instead of ASCII
  alphanumeric/`-`/`_` only.
  **Confirmed gap, checked not assumed**: `Appearance::voice_pitch` is only ever written (the
  creator's Pitch row) and read back for display — grepped the whole tree, nothing in the
  audio/VO playback path (ttslab, the client's voice code) reads it. "Voice (pitch slider, if our
  voice system supports it)" — it doesn't yet, so the row is a stored preference with no audible
  effect today; wiring it into VO/TTS pitch is the school-life/voice work's to pick up.

## Clothing layering (HL's method)

Researched 2026-10-03 from the retail data (`openhl assets props` on the `CharacterPiece` and
`GearAppearanceItemDefinition` data assets, `catalog.json`, `PhoenixGameData.sqlite`). The Creator Kit
was not needed: everything below is in the shipped data.

**HL has no mask-based layering.** Checked and absent: per-garment body/part hide masks, opacity-mask or
region-mask textures that hide covered skin (the `MM_ClothSwatch` parameter set is region swatches only:
`Overlay_Opacity`, `Normal_Intensity`, `Fuzz`, `Color_Tint_*`, `MRAB_Modifier`, `UV*`, `Scatter_Color`;
`MF_GrowControl` belongs to the skin's face-marking layers, not clothing), vertex "push"/offset of under
layers, and any layer/priority number that decides who clips whom. A `GearAppearanceItemDefinition`
holds only `OutfitItems: item name -> { CharacterPiece, MaterialParams, HouseMaterialParams }`. The DB's
`OutfitItemTypes.OrderID` (Hat 1, Lower 3, Robe 8, Gloves 13 ...) and `CharacterItemTypes.OrderID`
(Head 1, Arms 2, HairMane 3, Hair 4 ...) are processing / socket order (`SocketName`: Hat, Mask, Hair,
Ears = `HeadSocket`), not a clipping rule.

**What HL does instead: every piece swaps or hides itself by data, in `MeshOverrides`.** Each
`CharacterPiece` DA (one per garment / hair / arms / head) has `DefaultMesh` and a list
`MeshOverrides = [{ Rules: [...], Mesh: <alternate SK mesh> | none }]`. The first override whose rules
ALL hold is drawn instead of `DefaultMesh`; `Mesh = none` means the piece is not drawn at all. The
alternates are authored variant meshes: `..._A` / `_B` slimmer jacket layers for a robe cut, `_ShortSleeve` /
`_MidSleeve` / `...FingerlessGloves` arms, `_HatA` / `_HatB` flattened hair under a hat, `_LongSleeve`
gauntlets, trimmed socks and so on. So a shirt is kept from poking through a robe by being replaced by
a robe-fitted variant (or removed) by the SHIRT's own data, and the trousers and socks under a full-length
robe are simply not drawn.

A rule is `{ RuleType, Comparison (EQUAL | NOTEQUAL), <one value field> }` and reads what else is
worn, by piece kind:

| RuleType | Compares | Seen on |
|---|---|---|
| `Robe`, `Upper`, `Lower`, `Hat`, `Head`, `Scarf`, `Gloves`, `Mask` (identity) | the worn piece of that kind IS this `CharacterPiece` DA (`CharacterPiece` soft ref; none = the slot is empty, so `Scarf != none` = a scarf is worn) | Lower / Shoes / Socks / Gloves hidden under named robes (108 Lower rules); Arms hidden or re-sleeved under named robes / jackets; Hair under a named hat; Glasses per head |
| `Robe Type`, `Robe Shoulder Type` | the worn robe's `RobeType` (A/B/C) / `RobeShoulderType` | Upper -> `_A` variant or hidden (63 hides under type B); Scarf variants |
| `Sleeve Length` | the worn Upper's `SleeveLength` | Arms (the 4 sleeve variants), Gloves |
| `Hat Type` | the worn hat's `HatType` (A/B/C/D) | Hair: A/B flattened meshes, D (hood / helmet) = no hair; Masks |
| `Pant Length`, `Shoe Height`, `Glove Type` | the worn Lower's / Shoes' / Gloves' enum | Socks trimmed per shoe height and trouser length; Arms per glove type |
| `Tags` | a state tag, e.g. `CC.Rules.HoodUp` | Hat / Hair / Robe / Scarf / Mask variants for hood up vs down |
| `Character ID`, `Character Type`, `CharacterPieceTags`, `Gender` | rare (1-4 uses) | not evaluated |

The identity rules matter most: a rule's `SleeveLength` field is struct-default noise (always `LONG`)
whenever the rule type is `Robe` or `Upper`. The earlier export read it as if it were the robe's sleeve
length, which made every robe look the same: trousers that HL hides under exactly three named robes
(`ProfessorBlack`, `PortraitArmor`, `DeathlyHallows` for `ArcanePants01`) were treated as hidden under
EVERY robe, which made legs and shoes vanish under the school robe; the 2026-10-02 workaround ("a
`Robe` rule only ever swaps, never hides") then removed layering from every garment instead. The
data says the opposite of that workaround: `Robe` rules do hide, but only for the robes they name.
Also, the previous resolver processed slots in `GearSlot::ALL` order (Head, Face, Neck, Back, Hand,
Outfit) and only let a piece see a robe if the robe had been processed first, so the Outfit's
Upper / Lower / Shoes / Socks (processed last, after the robe, by luck) were handled but hats and scarves
(processed before it) never saw the robe at all.

**Implementation (as built):**
- `hlassets::export::avatar`: `Robe` and `Upper` rules now export their `CharacterPiece` DA like the
  other identity rules (only `Sleeve Length` reads `SleeveLength`); `AVATAR_FORMAT` 2 rebuilds the
  catalog on first launch.
- `appearance::catalog::Wardrobe`: built from every slot (plus the Head and Hair pieces) BEFORE any
  piece picks a variant, then `pick_variant` runs the first-match rule evaluation for gear
  pieces, hair, and the arms (`Pick::Default | Mesh | Hide`). The arms use the same data, so the old
  hand-written sleeve-suffix logic is gone (a robe with its own sleeves hides the arms; gloves select
  the glove arm variants). An enum rule against a kind that isn't worn matches neither EQUAL nor
  NOTEQUAL (nothing to compare); `CC.Rules.HoodUp` is never raised (hoods are down).
- Unit tests (`appearance::catalog::tests`) pin the three behaviours above (named-robe hide, arms by
  sleeve / gloves / sleeved robe, hair under hat types and missing kinds).

**Still not modelled (so some clipping remains at rest):** cloth simulation of robes and coats (HL runs
dynamics on the cloth joints; we hold the bind pose), hood-up states, and per-vertex fabric thickness
(HL has none either: nothing pushes an under layer in).

**Hair attachment note (2026-10-03).** Scalp-skeleton hair and hats attach at `HeadSocket`; their strand /
bun / braid joints hang below the piece's own `Head` and used to keep their authored bind pose while the
`Head` itself was re-bound at the socket, so those joints disagreed with it by a fixed offset (a bun or
braid detached from its scalp). `appearance::scalp_chain_ibm` rebases the chain with the `Head`; the
standing check `check_scalp_parts` (and `npcs::check_scalp_pieces`) warns, naming the part and its
worst joint, when a shown hair / hat's joints disagree by more than 5 cm or it sits more than 35 cm
from the `Head` bone.

**Correction (2026-10-03, living-3).** The check's 127 warnings, all ~1.48 m from the Head bone, were
real, not a measuring artefact: Bevy's joint matrix is `joint_world * inverse_bind` (vendor/bevy_pbr
`skin.rs`), the hair/hat verts are head-local, and the socket re-bind used `rest^-1`, which cancels
the socket's translation (carry = vertex position at the visual's origin = the feet). The visible
"hair" on heads in screenshots is the head material's HairCap texture. `appearance::alias_ibm` now
binds socket-attached pieces with an identity inverse bind (no rest offset); the chain rebasing follows.

## Robe cloth (HL's mechanism and what we run) — 2026-10-03

**Question:** the owner sees legs going through coats and asks whether HL's overcoats move to hide the
undercoat. Researched from the data (`openhl assets props`, glTF skins of every robe/coat mesh).

**What HL does.** Robe meshes (`SK_*_ClothJoint`) are skinned to the biped plus exactly five extra joints:
`Hips_Cloth`, `LeftUpLeg_Cloth`, `LeftLeg_Cloth`, `RightUpLeg_Cloth`, `RightLeg_Cloth` (31 meshes; the others
have only hair strands or a `bag` joint). There are NO panel / skirt bone chains, so there is nothing for a
verlet joint-chain simulation to act on. The robe skirt is a **Chaos cloth** simulation (the mesh's
`MI_ClothSim*` sections are the hidden sim proxy, see `apply_materials`) collided against the robe's
physics asset (`F_Robe_StuRobe01_PhysicsAsset`: capsules on Hips r 10.5 / len 14, Spine1-2, forearms
r 6.6 / len 23, up-legs r 12.0 / len 36, lower legs r 13.5 / len 36.5 cm). Its secondary AnimBP,
`/Game/RiggedObjects/Characters/Human/Clothing/ABP_Robe_ClothJoints_Base` (target skeleton
`Biped_ClothJoints_Skeleton`), is: `CopyPoseFromMesh` (root `Reference`) -> local-to-component -> five
**Constraint** nodes (`BoneToModify X_Cloth`, `TargetBone X`, `Offset_RefPose`, `Rotation`, all axes,
weight 1, alpha 1) -> five `LookAt` nodes on the same joints (alpha = `ClothTargetAlpha`, off unless the
variable is raised; they aim the leg joints toward the centre line to close the skirt) -> a **cloth
interactor** (`Tether Stiffness` SET (1, 1), `Bending Stiffness` SCALE 0.95, `Linear Velocity Scale`
(1, 1, 1), `Angular Velocity Scale` 1, `Fictitious Angular Scale` 1; blend 0.333 s) that parameterises the
sim. Everything else of the robe's motion is the cloth solver.

**What we had.** The `_Cloth` joints are not in the rig, so `bind_parts` re-parents them under their rig
parent (`Hips`) at their REST local pose and nothing ever animated them: the robe's leg panels stayed
rigid at the rest pose while the legs swung. That is the "legs go through the coat".

**What we run now** (`appearance::cloth`, players via `bind_parts`, NPCs/ghosts via `bind_look_pieces`):
the Constraint nodes, faithfully. Each cloth joint gets a `ClothDrive { target, offset, order }`
(`offset` = target rest rotation inverse times its own rest rotation, component space); every frame, after
animation and before transform propagation, its local rotation becomes
`parent_component^-1 * (target_component * offset)`, evaluated hips -> up-leg -> leg. A few quaternion
products per cloth joint (5 per robed character), no allocation. **LOD** (matching the NPC anim LOD of
`npc-schedules.md` §5 rather than its own rig list: it only reads the distance to the camera): full rate
within 25 m, every other frame to 70 m, frozen beyond. The `LookAt` nodes are not run (their alpha is the
sim-off blend). Unit tests cover the target/order table and the rest-rotation composition.

**Not run: the Chaos cloth solve itself** (skirt hem swing, tether/bending, capsule collision). That is a
mesh-level simulation over the cloth asset's sim vertices (not a joint chain), which the native decoder
doesn't read yet; a deterministic verlet over the robe's hem vertices with the capsule table above is the
way to add it and is future work. Collision of the legs against the robe is, in HL, done by that solver;
with the constraint above the robe's leg panels follow the legs, so a leg can no longer swing through a
static robe tube, but loose hem fabric still doesn't billow or get pushed aside.

**Robe Chaos data, read 2026-10-18** (for the future solve): `SK_hum_f_robe_sturobe01_master_clothjoint` holds three
`ClothingAssetCommon` exports, `hood` (physics asset `F_Robe_Hood_StuRobe01_PhysicsAsset`), `robe`
(`F_Robe_StuRobe01_PhysicsAsset`, 21 used bones incl. the five `_Cloth` joints, LodData ~698 KB over 3 LODs) and
`sleeves_0` (`F_Robe_StuRobe01_sleeves_PhysicsAsset`), each with `LodData` (the sim mesh: positions, indices,
weight maps, bone data) and a `ChaosClothConfig` + `ChaosClothSharedSimConfig` (`IterationCount` 1,
`MaxIterationCount` 2, `SubdivisionCount` 2). The three configs: density 0.8 / 0.6 / -, `TetherStiffness.Low` 0.7,
`BendingStiffness` - / 0.7 / 0.0, friction 0.25 / 0.1 / 0.1, damping - / 0.03 / 0.2, drag 0.03, lift 0.015 / 0.05,
`AnimDriveStiffness` 1e-4 (config 1), `FictitiousAngularScale` 0.5 / 0.25 / 0, `CollisionThickness` 2 (config 2).
Render sections map to the sim mesh through `FMeshToMeshVertData` (64 B per render vertex; the skeletal decoder
skips it today). A solve needs: decoding `LodData` + the mapping, the physics assets' capsules, an XPBD solver,
and a CPU-deformed (non-skinned) draw of the cloth sections for the nearest few characters.

**Dangle bones: `client::animdyn` (2026-10-18).** Everything that is not a robe's Chaos cloth swings in HL through
the `AnimDynamics` nodes of the piece mesh's `PostProcessAnimBlueprint` (483 nodes in 78 human AnimBPs: hair
strands, hat brims / feathers / tassels, dress panels, scarves, hoods, bags; no RigidBody nodes, 6 Trail + 6
SpringBone nodes not run). `hlassets::decode::animdyn` reads them per mesh; `client::animdyn` runs them on the
piece's own joints after transform propagation (component space, HL's joint offset / box / gravity / springs /
damping / per-axis limits; distance LOD 20 m full, 45 m half rate, frozen beyond). `OPENHL_CLOTH_SIM=0` turns it
off. The scalp-divergence checks skip the joints it moves (`animdyn::Simulated`).

**Under-layer through an open robe: variant, not simulation.** HL does not rely on the cloth sim to keep a
shirt or trousers from showing through: the under-layer piece's own `MeshOverrides` swap it to a robe-fitted
variant or hide it (see "Clothing layering (HL's method)"; e.g. the school Upper becomes `_a` under the school
robe, Lower/Shoes/Socks vanish under ProfessorBlack / PortraitArmor / DeathlyHallows). The variant layer
handles that; the cloth joints handle the leg panels.

## Handoff to WP-D (layers agent, 2026-10-03)

**Done and verified (unit tests, clippy, static data checks; visuals only via the tester queue):**
- Layering via HL's `MeshOverrides` (`catalog::Wardrobe` / `pick_variant`, exporter identity rules, `AVATAR_FORMAT` 2).
- Scalp-bound hair/hats: `alias_ibm` (identity inverse bind at `HeadSocket`) + `scalp_chain_ibm` strand rebasing,
  NPC `PieceBound` prune fix, whole-body bounds for scalp pieces, M4 rig-respawn rebuild.
- Robe cloth joints: `appearance::cloth::drive_cloth_joints` = `ABP_Robe_ClothJoints_Base` Constraint nodes
  (distance LOD 25 m / 70 m). Not done: the Chaos cloth solve (hem sim over the robe's sim vertices, capsules in
  `F_Robe_StuRobe01_PhysicsAsset`), LookAt nodes, hood-up state.

**Diagnostics I added (grep these):**
- `appearance: ... diverges from the head` + one-shot `appearance: DUMP ...` (`check_scalp_parts`), NPC twin
  `npcs: hair/hat piece ... diverges from the head` (`check_scalp_pieces`). The M4 check uses a fixed head-local
  centre (the mesh `Aabb` is a dynamic, model-space box there).
- `appearance: rig ... respawned`.
- `apply_materials`: `no material JSON in ...`, `inputs missing ... keeping the plain material`, and an INFO
  `appearance: hair material <name> ...` line (root/tip/dye/THV/alpha/two-sided/roughness) per hair material.

**Open items:**
1. Hair looks like flat tan paper strips (combat-2) and a blue crown (travel-1). Hypotheses: the avatar hair
   material isn't applied (hlmaterial's bake of the MI's own colours, or the raw DAO mask, is drawn), or the preset
   colours didn't overlay. Not yet distinguished: no run exists with the new diagnostics. No anisotropic highlight
   or dithered opacity exists yet.
2. travel-1: tan jacket / flesh-coloured "unclothed" frames during mounts look like unconverted cloth materials;
   the resolver is not hiding anything (all 7 default parts present). Needs the `inputs missing` warnings.
3. Verify `HeadSocket` orientation (identity inverse bind assumes the authored head-local frame matches the
   socket's identity rotation): `layers-2/3` visuals.

**What `layers-5` should show:** `hair material ...` INFO with root ~0.04 / dye x0.15 for the default male look
means the avatar path is applied (then the tan is shading: add the Kajiya-Kay highlight in `avatar.wgsl hair()`);
tan defaults (root ~0.10, dye tan x0.4) mean the overlay failed; no INFO line plus a WARN means the plain
hlmaterial path is drawing it and the WARN names the missing JSON/texture. Requests: `testqueue/requests/layers-1..5`.

## WP-D character shading (2026-10-03)

**Open item 1 (hair as flat tan paper strips) — root cause and fix.** Character hair textures are
ktx2 passthrough only (no PNGs, no `__hair` bakes in the avatar cache), so hlmaterial's `map_hair`
always takes its fallback: `base_color = RootColor`, **`AlphaMode::Opaque`**. The avatar material
extends that base, so its DAO cut-out never happened: every hair card drew as a solid quad, the
cut-out texels painted the flat hair colour. The tan is the MI's own Root/Tip/Dye defaults wherever
no preset or NPC override replaces them. Fix (`appearance::material::tune_base`, re-applied by
`sync_base`): hair is always `Mask`, two-sided; avatar.wgsl is also the prepass/shadow shader so
depth, shadows and colour all cut the cards from the DAO mask (dithered under TAA). The `hair
material …` INFO line prints hlmaterial's original alpha mode (`Opaque` confirms the cause). A
hair material that never becomes an avatar material (missing JSON/texture: the WARN lines) still
draws hlmaterial's opaque fallback; giving `map_hair` a masked DAO fallback is WP-A's side.

Shading added (toggles and status: render-gap-analysis.md "Implementation status: WP-D"): hair
anisotropy along THV-derived strand tangents + Kajiya-Kay secondary lobe + backlight + dithered
opacity; eye refraction + caustic; pre-integrated skin; cloth sheen (WP-A's `cloth_sheen`); 2048
head/hair/eye textures for the local player and the creator preview. Layering, `scalp_chain_ibm`,
`alias_ibm` and the robe cloth joints are unchanged.
