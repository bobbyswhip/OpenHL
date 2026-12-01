# Character customization, voices/dialogue, and seasons

Research-only, 2026-09-29. Read live from the retail paks (Steam build `20773316`) with `hlconv
list`/`props`, from the Creator Kit's uncooked `AvatarPresets`/`GearAppearances` content, from
`PhoenixGameData.sqlite`, and from the old repo's `gear_ids.lua`/`avatar_presets.lua` catalogs
(themselves generated from this same DB/kit, per `ARCHITECTURE.md`'s "old repo is reference
material"). No game files were copied into this repo or committed anywhere; every path/number below
is reproducible with the commands in each section. Builds on `docs/catalog/player-assets.md`
(skeleton/body/robe/locomotion) and `docs/ARCHITECTURE.md` §5a (the customization requirement).

---

# Part A — Character customization

**One-paragraph answer.** The character creator (`UI_BP_AvatarCreator`) has six visual tabs — Body,
Complexion, Eyebrows, Face, Hair, and (separately-hooked) Voice — plus a Finalize page and non-visual
fields (name, pronoun, voice gender, heritage, difficulty) that live directly on the creator widget,
not in a visual tab. **Body/Head/Hair/Skin/Eyes/Eyebrows/FaceMarkings** are all "pick one of N
`DataAsset`s" categories under `/Game/Data/AvatarPresets/<Category>/DA_<Category><Gender><NNN>`,
each holding texture/material-parameter overrides — **not morph targets**. **Complexion overlays**
(acne, redness, under-eye, moles, freckles, scars) are a *different* mechanism: raw texture masks
under `Heads/Textures/` blended by the head material directly, with no `DataAsset` indirection.
**Makeup** (blush/eyeliner/eyeshadow/lip) is a third, parallel preset category. **Gear** (Outfit,
Head, Face, Neck, Back, Hand) is the DB `GearItems`/`GearAppearanceItems` system already scoped in
`ARCHITECTURE.md` §5a, with a per-item, per-body-region cloth-swatch/dye system on top. Voice is a
gender + integer pitch (`GenderVoice`, `CurrentVoicePitch`), decoupled from body gender
(`EGenderEnum`) and pronoun (`GenderPronoun`), plus a from-DB named-voice roster (`CharacterVoices`,
48 rows) used by NPCs/companions, not directly browsable by the player.

## A.1 The creator's tab/field structure (confirmed from `UI_BP_AvatarCreator_C`)

`hlconv props "/Game/UI/Menus/CharacterCreator/UI_BP_AvatarCreator"` (343 exports) shows the widget's
child sub-widgets and its own fields directly:

- **Visual tabs**, each an `AsyncWidgetSwitcher`-loaded page (`UI_BP_AsyncLoadWrapper_C` instances
  named `AsyncBody`, `AsyncComplexion`, `AsyncEyebrows`, `AsyncFace`, `AsyncHair`, plus a bound
  delegate `AsyncVoice` that fires the same `AsyncWrapperClassLoadEvent`, and `AsyncFinalize`/
  `FinalizePage` → `UI_BP_CharCreator_Finalize_C`). Matches the standalone widget BPs under
  `/Game/UI/Menus/CharacterCreator/`: `UI_BP_CharCreator_Body`, `_Complexion`, `_Eyebrows`, `_Face`,
  `_Hair`, `_Finalize`, plus `UI_BP_Salon` (the post-game barber/tailor shop reusing the same pages)
  and `UI_BP_ColorEntry` (a shared colour-picker sub-widget).
- **Non-visual fields on the creator itself** (properties, not tabs): `FirstName`/`LastName`
  (`StrProperty`, validated via `ValidatePlayerName`/`ContainsBannedWord`), `GenderPronoun`
  (`EnumProperty` → `EGenderPronoun`, `/Script/Phoenix`), `GenderVoice` (`EnumProperty` →
  `EGenderVoice`, `/Script/Phoenix`, set via `SetPlayerGenderVoice`), `CurrentVoicePitch`
  (`IntProperty`, changed via the bound event `VoicePitchChanged`), `CurrentHeritage`
  (`ByteProperty` → `SocialHeritageStatusIDs`, set via `SetPlayerSocialHeritage`), `CurrentGlasses`
  (`StrProperty` — a `Face`-slot gear row id, see A.5), `CurrentDifficulty` (`EnumProperty` →
  `EDifficulty`, picked in the same flow via `DifficultyButtonClicked`). Functions confirm the split:
  `SetPlayerGenderPronoun`, `SetPlayerGenderVoice`, `SaveCurrentVoicePitch`, `SetPlayerSocialHeritage`,
  `SetEquippedGearItemID`, `UpdatePreviewActorGender`, `UpdatePreviewActorFullBody`,
  `UpdatePreviewActorGear`, `SelectDefaultUniform`, `AvatarPresetDefinitionsMapToStringMaps`.
  `EGenderPronoun`/`EGenderVoice`/`SocialHeritageStatusIDs`/`EDifficulty` are native C++ enums with no
  serialized value list reachable from asset data (would need DLL string mining, not done here);
  `SocialHeritageStatuses` (DB table, 4 rows) gives the heritage set directly: `Halfblood`,
  `Muggleborn`, `Pureblood`, `Squib` — flavour/dialogue-branch data, not a rendering input.
- Body gender itself is `EGenderEnum::GENDER_MALE/GENDER_FEMALE` (`/Script/CustomizableCharacter`),
  independent of both `GenderPronoun` and `GenderVoice` — i.e. HL lets pronoun, voice-gender and body
  gender be set independently, confirmed structurally (three separate enum fields), not just inferred
  from UI copy.

Reproduce: `dotnet hlconv.dll --paks ... --oodle ... props "/Game/UI/Menus/CharacterCreator/UI_BP_AvatarCreator"`.

## A.2 The preset-DataAsset categories (the browsable option lists)

Every one of these lives under `/Game/Data/AvatarPresets/<CATEGORY>/DA_<Category><Gender><NNN>` as a
`DataAsset`, and the **full palette is larger than the "fullbody preset" quick-select list** the old
repo's `avatar_presets.lua` catalogued (that file only lists the subset referenced by
`DT_AvatarFullbodyPresets`' 30 curated presets, §A.3). A live folder scan, deduplicated by filename
(the pak has case-duplicated directory names for several categories, e.g. both `EyebrowShape/` and
`EYEBROWSHAPE/` — same assets, do not double-count), gives the **true manual-slider option counts**:

| Category | Male options | Female options | Notes |
|---|---:|---:|---|
| `HEADSTYLE` (head shape) | 15 | 15 | Matches the fullbody-preset set exactly — heads are **not** independently browsable beyond these 15+15; picking a head is bundled into "face shape" only via these DAs. |
| `HAIRSTYLE` | 52 | 52 | Far larger than the 15+15 the fullbody presets sample. |
| `HAIRCOLOR` | 32 | 32 | |
| `EYECOLOR` | 25 | 25 | |
| `EYEBROWSHAPE` | 20 | 20 | |
| `EYEBROWCOLOR` | 32 | 32 | |
| `SKINCOLOR` | 24 | 24 | (+1 file with no gender token in its name) |
| `FACEMARKING0` | 13 | 13 | Layer 0 of face markings (see A.4). |
| `FACEMARKING1` | 16 | 16 | Layer 1. |
| `FACEMARKING2` | 13 | 14 | Layer 2. |
| `FACEMARKING3` | 5 | 5 | Layer 3 — smallest set, least visible layer. |
| `MAKEUP_BLUSH` | 10 | 10 | |
| `MAKEUP_EYELINER` | 10 | 10 | |
| `MAKEUP_EYESHADOW` | 10 | 10 | |
| `MAKEUP_LIP` | 10 | 10 | |

Each `DA_<Category><Gender><NNN>` is a small `DataAsset` (not inspected field-by-field for every
category here, but confirmed by `player-assets.md` for `HEADSTYLE`/`HAIRSTYLE`/`SKINCOLOR`) that
points to either a mesh swap (head/hair) or a set of texture/material-parameter overrides applied to
the shared head/body material (colour categories, markings, makeup). **No morph targets are used
anywhere in this system** — face "shape" variety comes entirely from swapping the head `SkeletalMesh`
among the 15 `AVA_*` heads (`player-assets.md` §3), not from sculpting a shared head mesh. This is a
firm, structural finding (the DA chain is mesh-reference-based, not `MorphTarget`-weight-based),
consistent with `player-assets.md`'s `Biped_PhysicsAsset`/mesh-chain notes.

Reproduce: `dotnet hlconv.dll ... list "AvatarPresets/" --limit 5000`, then group by
`AvatarPresets/([^/]+)/` case-insensitively and dedupe by lowercased filename.

## A.3 Fullbody quick-presets — `DT_AvatarFullbodyPresets` is not actually opaque

`player-assets.md`'s open question ("DT_AvatarFullbodyPresets is cooked binary... row → DA mapping
needs a real DataTable parse") is **resolved**: `hlconv props` reads it cleanly — it is a normal
`DataTable` (`RowStruct` = `Class'AvatarFullbodyPreset'`), and every row prints its full mapping. Row
shape (e.g. `BodyFemale001`):
```json
{"Gender":"EGenderEnum::GENDER_FEMALE",
 "AvatarPresetDefinitions":[
   {"Key":"EAvatarPresetType::EYEBROWCOLOR","Value":{"AssetPathName":".../DA_EyebrowColorFemale016...."}},
   {"Key":"EAvatarPresetType::EYEBROWSHAPE","Value":{"AssetPathName":".../DA_EyebrowFemale001...."}},
   {"Key":"EAvatarPresetType::EYECOLOR","Value":{"AssetPathName":".../DA_EyeColorFemale010...."}},
   {"Key":"EAvatarPresetType::FACEMARKING0","Value":{"AssetPathName":".../DA_MarkingFemale000f...."}},
   {"Key":"EAvatarPresetType::FACEMARKING1","Value":{"AssetPathName":".../DA_MarkingFemale001c...."}},
   {"Key":"EAvatarPresetType::FACEMARKING2","Value":{"AssetPathName":".../DA_MarkingFemale002a...."}},
   {"Key":"EAvatarPresetType::HAIRCOLOR","Value":{"AssetPathName":".../DA_HairColorFemale015...."}},
   {"Key":"EAvatarPresetType::HAIRSTYLE","Value":{"AssetPathName":".../DA_HairFemale014...."}},
   {"Key":"EAvatarPresetType::HEADSTYLE","Value":{"AssetPathName":".../DA_FaceFemale001...."}},
   {"Key":"EAvatarPresetType::SKINCOLOR","Value":{"AssetPathName":".../DA_SkinColorFemale003...."}}],
 "DisplayInEditor":true,"SortOrder":0.0}
```
30 rows total (`BodyMale001..015`, `BodyFemale001..015`). **Each row sets exactly 10 categories**
(`EYEBROWCOLOR/SHAPE`, `EYECOLOR`, `FACEMARKING0/1/2` — **not** `FACEMARKING3`, `HAIRCOLOR/STYLE`,
`HEADSTYLE`, `SKINCOLOR`) — `FACEMARKING3` and all four `MAKEUP_*` categories are left at their
defaults by the quick presets and only reachable by manually opening those tabs. `AvatarFullBodyPresetsDynamic`
(DB, 11 rows) is the *save-state* mirror of this for `Player0`'s currently-active preset (one row per
category actually set on the save), not new content.

Reproduce: `dotnet hlconv.dll ... props "/Game/Data/DT_AvatarFullbodyPresets"`.

## A.4 Complexion, scars, freckles, moles — texture overlays, not presets

`UI_BP_CharCreator_Complexion` is its own tab, but **there is no `DA_Complexion*`/`DA_Scar*`/
`DA_Freckle*`/`DA_Mole*` preset-DataAsset category** anywhere in `/Game/Data/AvatarPresets/`. Instead
the raw material is a flat set of head textures under
`/Game/RiggedObjects/Characters/Human/Heads/Textures/`:
- **Complexion base looks**: `T_HUM_Head_Complexion01/02/03_D`, `..._ComplexionAuction_D`,
  `..._ComplexionOld_D` (5 base skin-detail diffuse variants, on top of the `SKINCOLOR` tone).
- **Redness/blush zones**: `..._Complexion_Red_CheekNose_D`, `_Cheek_D`, `_Full_D`, `_Nose_D`.
- **Under-eye**: `..._Complexion_UnderEyes_D`, `..._UnderEyes_Blue_D`.
- **Acne**: `..._Complexion_Acne01_MSK` (mask) + `_AcneScars_D/_CheekChin_D/_CheekForehead_D/_Cheek_D/_Chin_D/_Forehead_D` (6 placement variants).
- **Powder finish**: `..._Complexion_Powdered_MSK`.
- **Moles**: `_Complexion_MoleA/B/C/D_D` (blended, subtle) plus standalone `_Mole01_D`/`_Mole02_D`
  (bolder, separate from the "Complexion" bucket).
- **Freckles**: `T_HUM_Head_Freckles01_D`/`_Freckles02_D` (+ a female-specific mask `T_HUM_F_Head_Freckles01_MSK`).
- **Scars**: `T_HUM_Head_Scar01..03_D/_N/_MSK/_SRXO` (3 scars with full diffuse/normal/mask/spec-rough
  maps) plus `Scar04..12_MSK` (9 more, mask-only — cheaper decal-style scars layered as an opacity
  mask over the base skin rather than a full material swap).

**Mechanism, inferred from the asset shape (not traced in engine code)**: the Complexion tab drives a
handful of **opacity/intensity sliders and toggle layers** blended directly into the head material's
shader (stacked masks: base complexion → redness → acne → mole/freckle/scar decals → powder), the way
a real face-paint layering system works, rather than "pick 1 of N" like the preset categories in A.2.
This is a materially different UI/data shape from A.2 and should be modelled separately in our
catalog (a small ordered list of {mask texture, tint, opacity} layers) rather than forced into the
same "pick one `DataAsset`" pattern.

Reproduce: `dotnet hlconv.dll ... list "Complexion"` / `"Head_Scar"` / `"Freckle"` / `"Mole"` and
`props "/Game/UI/Menus/CharacterCreator/UI_BP_CharCreator_Complexion"`.

## A.5 Gear, dyes and "traits"

`ARCHITECTURE.md` §5a already scopes gear as `GearItems`/avatar-preset-seeded and "ours to add to,
restrict, or rebalance". Confirmed schema (DB):

| Table | Rows | Columns | Role |
|---|---:|---|---|
| `GearSlotTypes` | 6 | `SlotID` (`Back,Face,Hand,Head,Neck,Outfit`), `DefaultGearID` | The 6 slots. Only `Outfit` has a hard default (`Outfit_001_Basic`). |
| `GearSlotTypeMapping` | 21 | `OutfitItemType → SlotID` | Sub-item types per slot, e.g. `Glasses/FakeMoustache/Mask → Face`; `Hat/Hood → Head`; `Scarf → Neck`; `Gloves/Ring → Hand`; `Robe(+4 spine-prop variants) → Back`; `Upper/Lower/Shoes/Socks(+4 spine-prop variants) → Outfit`. |
| `GearItems` | 1,124 | `GearID, SlotID, GearAppearanceID, NumGeneralAbilities` | The catalog (`gear_ids.lua` mirrors this: 271 Outfit / 170 Head / 111 Face / 147 Neck / 323 Back / 102 Hand rows, by rarity tier `Basic/Common/Rare/Epic/Legendary`). |
| `GearAppearanceItems` | 465 | `GearAppearanceID` | One appearance can be shared by several `GearItem` rarity variants (e.g. `Back_001_Basic/Common/Rare` all → `GA_Back_001`). |
| `CharacterItemTypes` | 9 | `CharacterItemTypeID, OrderID, CanBeEmpty, SocketName` | Layer/draw order for body-part types (`Head, Arms, HairMane, Hair, Beard, Brows, Body, Ears, Legs`); `Hair`/`Ears` attach at `HeadSocket`. |
| `CharacterOutfitTypes` | 8 | `OutfitTypeID, SubtypeID` | Context outfits (`Flight/Formal/Quidditch/Sleepware × Prefect` seen) — separate from the manually-equipped gear above; not explored further here. |
| `GearTraitRecipeDefinition` | 75 | `GearAbility, LockID, Component1..6+Quantity, RecipeItem` | **Gameplay "traits"** (craftable stat perks unlocked with plant/creature byproducts, e.g. `Gear_Armor_DarkWizard_1` costs 1× `Puffskein_Byproduct`) — a stats/crafting system, **not** a cosmetic dye. |

**The actual per-item dye/pattern system** lives in the `GearAppearanceItemDefinition` `DataAsset`
chain already found by `player-assets.md` (`DA_GA_<Slot>_<NNN>_{M,F}`), confirmed here field-by-field
(`props` on `DA_GA_Outfit_003_M`, `GearAppearanceItemDefinition` class): each `OutfitItems` entry
(`Upper`, `Lower`, …) carries `CharacterPiece` (the piece DA to mesh) plus a `MaterialParams` block
with:
- `TextureOverrides`: `Swatch_Diffuse[N]` / `Swatch_MRAB[N]` / `Swatch_Normal[N]` for **up to 12
  numbered regions** (`[1]..[12]`), each pointing at a small tileable-swatch texture set (e.g.
  `T_B_Cotton_Plaid_00_*`, `T_M_Aluminum_Anodized_00_*`) from
  `/Game/RiggedObjects/Characters/TileableTextures/` — this is the region→pattern "dye" system
  (matches `player-assets.md`'s `MM_ClothSwatch` master material).
  Recolouring/re-patterning a garment = swapping which numbered swatch set fills each region.
- `ScalarOverrides`: `Fuzz[N]`, `Normal_Intensity[N]`, `Overlay_Opacity[N]` per region — per-region
  material tuning (how strongly the swatch reads), not player-facing "traits".
- `VectorOverrides`: present in the struct (null in this sample) — presumably solid-colour tints per
  region on garments that use flat colour instead of a swatch texture (house colours most likely land
  here; not directly confirmed with a coloured sample in this pass).

**Glasses** turned out to be a convenience picker inside the Finalize/creator flow, not a 7th slot:
`DT_AvatarCreatorGlassesTable` (`STR_AvatarCreatorGlassesItem` rows) just maps `Unequip` and three
named rows (`Face_004/006/008_Common`) to `GA_Face_004/006/008` — i.e. "Glasses" in the creator is a
shortcut into the ordinary `Face` gear slot for the subset of `Face` items that are glasses, exposed
by `CurrentGlasses`/`GlassesButtonClicked` on the creator widget (A.1).

Reproduce: `dotnet hlconv.dll ... props "/Game/Data/GearAppearances/Outfit/DA_GA_Outfit_003_M"` and
`props "/Game/Data/GearAppearances/DT_AvatarCreatorGlassesTable"`.

## A.6 Voices (character-creator side; see Part B for the VO/dialogue system)

- `CurrentVoicePitch` (int) + `GenderVoice` (`EGenderVoice`, independent of body gender) are the only
  two fields the creator itself exposes — confirmed on `UI_BP_AvatarCreator_C` (A.1). No separate
  "voice tone" preset table was found (`VoiceToneSelected` exists as a bound-event function name but
  no backing `VoiceTone*` DataTable/DataAsset turned up in a live scan); treat it as a thin wrapper
  around gender+pitch until proven otherwise.
- `CharacterVoices` (DB, 48 rows) is the **named voice roster for actors** (`AdultFemaleA..D`,
  `AdultMaleA..D`, `MidResFemaleA..E`, `MidResMaleA..E`, `DarkWizardFemaleA/B`, `DarkWizardMaleA..D`,
  `GhostFemaleA..C`, `GhostMaleA..C`, `GoblinGenericA..C`, `HouseElfFemale/Male`, `Centaur1/2`,
  `TrollGenericA`, `InferiusGenericA`, `FGMKitchenF/M`, plus ~10 named principal characters e.g.
  `CassandraMason`, `HectorWeasley`, `PoppySweeting`, `SolomonSallow`, `TheophilusHarlow`,
  `VictorRookwood`). `CharacterEmoteVoices` (2 rows: `EmoteAdultFemaleA`, `EmoteAdultMaleA`) is a
  separate, smaller table for non-dialogue vocal emotes (grunts/effort sounds). `ActorDefinition` (DB,
  734 rows: `RegistryID, GenderID, AdditionalVoiceID, EmoteVoiceID, SkeletonTypeID`) is what assigns a
  `CharacterVoices` row to a specific named character (most rows leave `AdditionalVoiceID` null and
  fall back to a generic voice by `GenderID`+`SkeletonTypeID`).
- **Player VO specifically** uses two of these generic buckets end-to-end: the lip-sync anim folders
  (Part B.4) are literally named `playermale`/`playerfemale` (4,712 and 4,710 lines respectively) —
  the player's own dialogue is fully voiced both ways and picked by `GenderVoice`, not by pitch alone;
  `CurrentVoicePitch` most likely retimes/repitches the chosen `playermale`/`playerfemale` VO bank at
  runtime rather than selecting among discrete voice actors.

## A.7 Recommendation: the option catalog and the `Appearance` struct

**Catalog shape** (mirrors `ARCHITECTURE.md` §5a — "the catalog is our data", ids are ours to assign,
not HL's cooked binary ids):
```
CustomizationCatalog {
  body: [BodyPreset { gender, head_da, hair_style_da, hair_color_da, skin_color_da,
                       eyebrow_shape_da, eyebrow_color_da, eye_color_da,
                       face_marking: [Option<da>; 4] }]      // 30 curated "quick" presets (A.3)
  heads: [head_da; 15 per gender]                            // A.2 — also selectable individually
  hair_styles: [da; 52 per gender], hair_colors: [da; 32 per gender]
  eye_colors: [da; 25 per gender]
  eyebrow_shapes: [da; 20 per gender], eyebrow_colors: [da; 32 per gender]
  skin_colors: [da; 24 per gender]
  face_markings: [ [da; 13|16|13-14|5 per gender] ; 4 layers ]   // A.2, independently pickable
  makeup: { blush, eyeliner, eyeshadow, lip: [da; 10 per gender] }
  complexion_layers: [ { mask_tex, default_tint, opacity_range } ]  // A.4 — sliders, not enum picks
  gear_catalog: { by_slot: [GearAppearanceID] }                 // A.5, from GearItems/GearAppearanceItems
  glasses_shortcut: [GearAppearanceID]                          // A.5, DT_AvatarCreatorGlassesTable subset
}
```
Render each option through the existing modular pipeline (`player-assets.md` §3): head/hair-style
options swap a `SkeletalMesh` piece; colour/markings/makeup options set material texture/scalar
parameters on the shared head or body material (no morph targets needed anywhere, A.2); complexion
layers stack as ordered opacity-blended mask textures on the head material (A.4); gear options swap a
piece mesh plus up to 12 numbered swatch regions per `GearAppearanceItemDefinition` (A.5).

**`Appearance` replication struct** (compact ids, replicated once per `ARCHITECTURE.md` §5a, not
per-tick):
```rust
struct Appearance {
    gender: Gender,                 // body mesh set (1 bit)
    pronoun: Pronoun,                // flavour only, no render effect
    voice_gender: VoiceGender,       // playermale/playerfemale VO bank pick
    voice_pitch: i8,                 // small signed offset, not a full voice-actor id
    head: u8, hair_style: u8, hair_color: u8, skin_color: u8,
    eyebrow_shape: u8, eyebrow_color: u8, eye_color: u8,
    face_marking: [u8; 4],           // 0 = none, else index into that layer's per-gender list
    makeup: [u8; 4],                 // blush/eyeliner/eyeshadow/lip, 0 = none
    complexion: [(u8, u8); K],       // (layer_id, opacity) small K, sparse — most players use few
    gear: [GearAppearanceId; 6],     // one per slot (Head/Face/Neck/Back/Hand/Outfit), u16 each
    gear_swatches: [[u8; 12]; 6],    // per-slot, per-region swatch id — 0 = item default, only send diffs
}
```
All per-category indices are **ours**, assigned when we build the catalog from the DA lists in A.2 —
not the game's internal `AssetPathName`s. `gear_swatches` is the only field likely to want
delta-encoding (most players never touch dye, so replicate "default" as an implicit all-zero and only
send a diff list when it's non-default).

---

# Part B — Voices and dialogue

**One-paragraph answer.** VO lives in Wwise (`audio-music.md` already nailed the container format:
53,644 `.wem` + 1,244 `.bnk`, loose files in `pakchunk0/1/11`, Wwise-Vorbis, no separate work needed
to decode it — reuse that pipeline). The **line-level organization is not in the Wwise banks at
all** — it is in `PhoenixGameData.sqlite`'s `DEV_SGX_Line_Overrides` table (4,371 rows) plus a
matching tree of **baked lip-sync `AnimSequence`s** at `/Game/Animation/LipSync/<locale>/<speaker>/
anim_<speaker>_<numericid>` (32,396 assets, 31,669 of them under `en-us`). `LineID` (e.g.
`abrahamronen_10648`) is the join key between the DB row (script text with inline emotion/viseme
tags), the lip-sync anim asset name, and — by strong naming convention, not independently confirmed —
the corresponding `.wem`/Wwise event. **Ambient barks** are a separate, much smaller, data-driven
system (`AcknowledgementRules`, `EavesdropConversations`) using archetype speakers, not named actors.
Subtitles were not independently found as a queryable table — `TextKey` columns throughout the DB
(`MissionSteps.StepJournalTextKey`, etc.) point at a standard UE `.locres`/`StringTable` localization
layer that stores the actual text, consistent with (but not verified against) the loose-UFS pattern
`area-streaming.md` §0.3 already found for `WorldComposition` data.

## B.1 Speaker/voice registry (recap, ties into A.6)

`CharacterVoices` (48 named voice buckets) × `ActorDefinition` (734 named characters, `GenderID`,
`AdditionalVoiceID`, `EmoteVoiceID`, `SkeletonTypeID`) is the full speaker roster. Two special
buckets, `playermale`/`playerfemale`, carry the **player's own** lines (confirmed by lip-sync folder
names, B.4) — the player is voiced both ways in full, gender-selected at creation (A.6), not left
silent/text-only.

## B.2 Where the actual line data lives — `DEV_SGX_Line_Overrides`

This table (4,371 rows) is the single most important find for VO/dialogue. Schema: `LineID, Language,
Emotion, Magnitude, SpeechMagnitude, Speed, Hyperarticulation, JawMax, ManualTranscript,
OriginalTranscript, PreRollMs, NeutralStart, NeutralFinish, PostRollMs`. A real row:
```
LineID: "abrahamronen_10668"
Language: "en-US"
ManualTranscript: "(mood=Pacify,magnitude=1.1,speech_magnitude=1,speed=1,hyp=0.03,jawmax=0.5) Miss Onai
  (mood=Valor,magnitude=1.1,speech_magnitude=1,speed=1,hyp=0.03,jawmax=0.5) would you care to give our
  (mood=Trust,magnitude=1.1,speech_magnitude=1,speed=1,hyp=0.03,jawmax=0.5) new student a bit of a
  (mood=Surprise,magnitude=1.1,speech_magnitude=1,speed=1,hyp=0.03,jawmax=0.5) challenge"
OriginalTranscript: "Miss Onai would you care to give our new student a bit of a challenge"
```
- `LineID` = `<speaker_lowercase>_<5-digit-ish id>` — this is **exactly** the naming scheme of the
  lip-sync `AnimSequence`s (B.4: `anim_abrahamronen_10668` under folder `abrahamronen`) and almost
  certainly the Wwise event/media short-name for that line too (not independently confirmed against a
  `.bnk`'s `STID`/event names in this pass — `audio-music.md` §1 already established the retail banks
  have no `STID` name table, so this can't be checked from the bank side; it can be checked from the
  `/Game/WWise/Events/**` `.uasset` tree, which *does* keep named paths, as a follow-up).
  `DEV_SGX_Line_Overrides` rows: 4,371 is far smaller than 32,396 lip-sync anims or 32,041 VO `.wem`s
  in `pakchunk11` — this table is an **override/tuning table** (per-line emotion-curve corrections
  the animators typed in), not the master line list; most lines use default emotion curves and never
  needed an override row.
- The `(mood=X,magnitude=Y,speech_magnitude=Z,speed=W,hyp=A,jawmax=B)` inline markup is a **facial
  performance annotation format** — "SGX" is SpeechGraphics' product line (an industry-standard
  automated lip-sync/facial-animation middleware for AAA games); `DEV_SGX_Characters` (4 rows:
  `Character=All`, per-`Emotion` defaults for `Magnitude/SpeechMagnitude/Speed/Hyperarticulation/
  JawMax/PreRollMs/NeutralStart/NeutralFinish/PostRollMs`) is the per-character/per-emotion default
  table these per-line overrides deviate from. This strongly implies HL's facial performance pipeline
  is: recorded VO → transcript tagged with mood/magnitude per phrase → SpeechGraphics (or an in-house
  equivalent) generates a facial `AnimSequence` automatically from audio + tags — not hand-keyed, and
  not a runtime FaceFX plugin call (there is a baked asset per line, B.4).
- `SocialInteractionData` (5 rows: `CharacterType, CharacterID, InteractionLineID, InteractionType,
  DisplayOrder, IsCompanion, <relationship-tier columns>, RequiredMission, RequiredLock`) gates which
  social-menu interaction lines are available by relationship tier (`Stranger.. Companion`) and
  mission/lock state — a small, separate condition table from the ambient/story VO below.

## B.3 Ambient barks vs. story dialogue — two separate systems

- **Ambient barks**: `AcknowledgementRules` (DB, 219 rows: `VOEventID, TemporaryEventID, RuleType,
  Score, NPCType, TogglingSystem, MaxCount, Cooldown, PlayInExclusiveMission`). Sample:
  `("DAS_COM_36_01_TownChatterFemale", "6Va", "Ambient", 3, "Any", null, 0, 120, 0)` — `VOEventID`
  names look like Wwise event names directly (`DAS_...` prefix), `RuleType="Ambient"`, `Cooldown=120`
  (seconds), `NPCType="Any"` (not gated to a named speaker). This is a scored acknowledgement-bark
  system (react to nearby player action/state with a cooldown), separate from scripted dialogue.
- **Eavesdrop conversations**: `EavesdropConversations` (215 rows: `ConversationID, Participant1..4,
  Location`) + `EavesdropCharacters` (archetype registry: `RegistryID, NumParticipants,
  Abbreviation`, e.g. `T3DarkWizardMale1 → "DkWizM1"`). Sample:
  `("Albie1", "StGrfM1", "StRavF2", "StSlyF2", null, "ATH")` — two-to-four **generic archetype**
  speakers (student-house/dark-wizard/etc. abbreviations, not named characters) having a canned
  background conversation at a location code, for the player to overhear while walking past. This is
  the "ambient population chatter" layer, keyed by location, not mission state.
- **Vendor conversations**: `VendorConversationsDynamic` exists (empty — save-state only) confirming
  vendors have their own idle-chatter hook, structurally separate again.
- **Story/mission dialogue**: no `Dialogue*`/`Bark*` DataTable exists (confirmed by a full table-name
  scan of all 633 tables); `ConversationDynamic`/`ConversationExclusiveDynamic`/
  `ConversationThreadDynamic` are all **empty, save-state-only** tables (`CharacterID,
  ConversationName, TimesPlayed` / `EventNamePattern, RegisteredByMission` / generic property bag) —
  they record which conversations a save has already triggered, they do not define content. Mission
  cutscene/dialogue content is therefore driven by **Sequencer/cinematic assets and native mission
  logic** referencing `LineID`s directly (consistent with `audio-music.md`'s finding that
  region/mission-scoped audio glue is compiled C++, invisible to a DB/asset scan) — not further
  traced in this pass; a follow-up would read a mission's Level Sequence asset for its dialogue track
  event names.

## B.4 Lip-sync — confirmed format and organization

`hlconv list "Animation/LipSync"` returns **32,396** `.uasset` matches, every one an `AnimSequence`
(not a curve-only asset, not a runtime FaceFX plugin resource). Folder structure:
```
/Game/Animation/LipSync/
├── en-us/                          31,669 assets — the localized-per-line performance data
│   ├── playermale/                 4,712   — player character, male voice
│   ├── playerfemale/               4,710   — player character, female voice
│   ├── sebastiansallow/            1,077
│   ├── darkwizardmaled/              651
│   ├── natsaionai/                   632
│   ├── ... (288 unique speaker folders total, one per named character or generic voice bucket)
│   └── <speaker>/anim_<speaker>_<numericid>     — e.g. anim_abrahamronen_10668
├── Common/                            710   — shared/reusable facial anims not tied to one line
└── (14 top-level utility anims: anim_facefx_refpose, anim_facefx_talking, anim_blink_rom,
     anim_Mood_ROM_01, anim_dialogue_{F01,M02,M03,M04_*}, dt_Editor_{Centaur,Human}_Facial_Anims, ...)
```
The `anim_<speaker>_<numericid>` naming is **exactly** the `DEV_SGX_Line_Overrides.LineID` format
(`abrahamronen_10668`) — this is the confirmed join: one `DEV_SGX_Line_Overrides` row (or its
unlisted default-curve equivalent, since only 4,371 of 31,669 en-us lines have an override row) →
one `.wem` (by strong naming convention, not directly cross-checked) → one baked `AnimSequence` under
`en-us/<speaker>/`. The **288 speaker folders under `en-us`** are the practical "how many distinct
voices got individual dialogue" answer, larger than the 48-row `CharacterVoices` table because many
principal named characters (`sebastiansallow`, `natsaionai`, `poppysweeting`, `matildaweasley`,
`amitkakkar`, `imeldareyes`, …) get their own folder even though they share an underlying
`CharacterVoices` bucket per `ActorDefinition`.

`anim_facefx_refpose`/`anim_facefx_talking` naming (plus the `dt_Editor_*_Facial_Anims` DataTables,
not deep-inspected here) confirms the facial rig is **FaceFX-authored** even if the per-line
generation used SpeechGraphics-style tagging — i.e. these `AnimSequence`s drive facial bones/curves
compatible with a FaceFX-exported control rig on the head skeleton, applied the same way as any other
`AnimSequence` (per `player-assets.md`'s note that the player anim BP imports `ABP_CC_Facial`, a
separate facial AnimBP layered on top of body locomotion). **No morph-target-only facial system was
found** — the head meshes are the same `SK_Young_{M,F}_Head_Master`-family skeletal meshes already
catalogued, animated by bone/curve `AnimSequence`s like `anim_abrahamronen_10668`, layered via
`ABP_CC_Facial` on top of the body's locomotion ABP.

Per-language: only `en-us` was scanned in depth (this repo's language). The same
`Animation/LipSync/<locale>/` structure is expected to repeat per shipped language (matching the
per-language VO `.wem` folders `audio-music.md` and the task brief both note under `pakchunk11`), each
locale needing its own baked lip-sync set because phoneme timing differs per language — not verified
against a second locale in this pass.

Reproduce: `dotnet hlconv.dll ... list "Animation/LipSync" --limit 99999` (32,396 lines; group by the
first two path segments after `LipSync/` to get the locale/speaker breakdown above).

## B.5 Subtitles / localization

No `Subtitle*`/`Locali*`/`StringTable`-named table or `.uasset` was found by a direct name search.
What *is* confirmed, widely, is the **`TextKey` convention**: dozens of columns across `Mission*`
tables (`MissionDefinition.MissionTitleTextKey/MissionSummaryTextKey/MissionAvailableTextKey/
MissionActiveTextKey`, `MissionSteps.StepJournalTextKey/StepObjectiveTextKey/StepFailTextKey`,
`MailDynamic.MailTextKey`, …) store a **key string**, not the literal text — the literal text sits
in a matching `DEV_Proposed*TextString` column for many of these (design-time placeholder English,
e.g. `MissionDefinition.DEV_ProposedMissionTitleTextString`) but the shipped, localized text is
resolved at runtime through UE's standard `.locres`/`FText`/`StringTable` localization system, which
is loose UFS data outside `hlconv`'s `.uasset`/`.umap` scan (same category of gap `area-streaming.md`
§0.3 already flagged for `Data/WorldComposition`). **Not independently verified this pass**: whether
VO lines' spoken subtitle text is this same `TextKey` system or comes straight from
`DEV_SGX_Line_Overrides.OriginalTranscript`/`ManualTranscript` (the latter is plausible and would be
simpler — the transcript is already sitting right next to the line id that also names the lip-sync
anim — but no direct link from a `LineID` to a subtitle `TextKey` was found in this pass).

## B.6 Recommended pipeline for OpenHL-rs

Extends `audio-music.md` §4's music pipeline (same `.bnk`/`.wem` extraction, same `ww2ogg`+`lewton`
decode path — no new licensing/legal surface, same read-the-player's-own-install posture) to VO:

1. **Converter (`hlconv`)**: add a `export-vo` path parallel to `export-music`. For each of the
   non-music Wwise domains (`audio-music.md` §1 already names them: `Ambience*, Cutscenes, Stations,
   UI, …` — add a `VO`/language-specific domain once confirmed against the `.bnk` list), extract
   `.wem` → `ww2ogg` → `.ogg`, keyed by the Wwise media short id. **Line indexing**: read
   `DEV_SGX_Line_Overrides` (DB) for every `LineID` that has one; for the remainder, enumerate line
   ids directly from the `Animation/LipSync/<locale>/<speaker>/anim_<speaker>_<id>` asset tree (B.4)
   since that's a superset and needs no DB row to exist. Emit a `vo_index.json`: `{ line_id, speaker,
   locale, wem_id (best-effort, by naming match), transcript (Original/Manual where present),
   lipsync_anim_path }`.
2. **Lip-sync export**: `AnimSequence` export already exists (`ARCHITECTURE.md` §3/`hlconv export`);
   point it at every `Animation/LipSync/<locale>/**` asset the same way locomotion anims are
   exported, tagged by `speaker`/`line_id` in the sidecar instead of by gait name.
3. **Subtitles**: until the `.locres` question (B.5) is resolved, use
   `DEV_SGX_Line_Overrides.OriginalTranscript` (stripped of the `(mood=...)` tags) as the subtitle
   text for lines that have an override row; fall back to no subtitle (or a placeholder) for the
   ~28,000 lines without one, and flag this as a follow-up (either find the real `TextKey` link or
   accept transcript-derived subtitles as good enough — they read as the actual line either way).
4. **Client playback**: a `VoiceLine { speaker: SpeakerId, ogg: Handle, lipsync_anim: Handle,
   subtitle: Option<String> }`. Play the `.ogg` (reusing the music pipeline's `bevy_kira_audio`/
   `lewton` stack) and the lip-sync `AnimSequence` on the speaking character's head, layered the same
   way `ABP_CC_Facial` layers over body locomotion (a masked upper-face/jaw animation graph layer,
   analogous to the already-planned casting upper-body layer in `ARCHITECTURE.md` §5).
5. **Server-authoritative trigger model** (per the task brief and this project's netcode posture,
   `ARCHITECTURE.md` §4): the server decides *which* `LineID` plays for *which* speaker at *which*
   time (mission logic, ambient-bark cooldown/score rules mirroring `AcknowledgementRules`,
   eavesdrop-conversation placement mirroring `EavesdropConversations`), and replicates a small event
   (`PlayVoiceLine { speaker_entity, line_id }`) to nearby clients (interest-managed the same way as
   other gameplay events per `ARCHITECTURE.md` §4). Each client resolves `line_id` to its own cached
   `.ogg`+lip-sync asset and plays it locally — no audio data crosses the network, only the trigger,
   exactly like the existing movement/combat event model.
6. **Curation cost, stated plainly** (mirrors `audio-music.md`'s honesty about music curation): unlike
   music, VO does **not** need a manual listen-and-tag pass — `LineID`s are already fully named and
   attributable to a speaker, and the `Original/ManualTranscript` gives free subtitle text for a large
   subset. The real remaining cost is the ambient-bark/eavesdrop **trigger logic** (when to fire which
   line), not asset curation.

---

# Part C — Seasons

**One-paragraph answer.** HL has a real 4-season system (`Seasons` DB table: `Spring, Summer, Fall,
Winter`, plus sentinels `AllSeasons`/`None`) driven **globally** through one asset:
`MP_EnvironmentalGlobals`, a `MaterialParameterCollection` (100 scalar + 32 vector parameters) that
every seasonal material (landscape, foliage, some meshes) reads from. It carries a continuous
`Season` float plus **boolean-as-float flags** (`SeasonIsSpring/Summer/Fall/Winter`) and **separate
smooth-blend factors** (`SeasonSmooth`, `SeasonFallSmooth`, `SeasonWinterSmooth`,
`SeasonSpringSmooth`, `SeasonSummerSmooth`, `InTransition`) for cross-fading between seasons rather
than a hard cut, alongside weather (`Snowing/SnowCoverage/SnowIntensity`, `Raining/RainCoverage/
RainIntensity`, `StormType/Intensity/Coverage`, `Precipitation`) and day/night (`DayNight`,
`DayNightLerp`, `NormalizedTOD`) parameters in the same collection. A second, native-only asset,
`D_EnvironmentalGlobals_SeasonPhases` (class `EnvironmentalGlobalsSeasonPhases`, from a third-party
marketplace plugin, `/Phoenix/Plugins/EnvironmentalGlobals/`), is almost certainly what actually
*decides* the current season/phase (its fields are compiled C++, not readable from asset data in this
pass). Content-side, seasons show up as (1) **per-tile landscape material instances**
(`MI_COAST_Seasons_<Season>_Inst`, one master material per biome × season), (2) **per-species foliage
tint curves** sampled from a shared curve atlas, (3) **per-mesh seasonal variant swaps** via a
`STR_SeasonSelectorData` struct (season → mesh, season → material array), and (4) **per-tile LOD-proxy
material variants** (`CO_AA_LOD1_Fall/_Summer/_Winter`). **Holiday decorations** (`_Christmas`,
`_Halloween`) are a visibly separate, smaller system: named dependent sublevels at specific castle
courtyards/Hogsmeade districts, unrelated to the 4-season weather cycle.

## C.1 The season data model

`Seasons` (DB, 6 rows): `AllSeasons, Fall, None, Spring, Summer, Winter`. Season shows up as a foreign
key on real gameplay content, not just flavour:

| Table | Column | What it gates |
|---|---|---|
| `ActivityDefinition` | `SeasonID` | 1,320 NPC schedule activities — most are `null`/no seasonal gate seen in the sample rows read, but the column exists and is populated for some (not fully surveyed). |
| `PlantDefinition` | `SeasonID` | Herbology plants — all 8 rows sampled are `AllSeasons` (no plant in this table is season-locked in the base game, despite the column existing — a hook for possible DLC/mod content). |
| `CurriculumDynamic` / `CurriculumRewards` | `Year, Season` | Empty tables (save-state / unused-in-base-game) — structurally present for a school-year × season curriculum system that doesn't appear to be populated in retail. |
| `CharacterDefinition` | `BirthdaySeason` | Per-character birthday, flavour only. |
| `ActivityRecurrenceTypeID` (on `ActivityDefinition`) | e.g. `"Daily"` | Independent of season — day-of-week recurrence, not season. |

**Takeaway**: the DB confirms season as a first-class dimension with hooks into schedules/plants, but
in the shipped base game the *visual* season system (landscape/foliage/weather, below) is doing far
more work than the *gameplay-gating* use of `SeasonID`, which is thin.

## C.2 The global driver — `MP_EnvironmentalGlobals`

`/Phoenix/Plugins/EnvironmentalGlobals/Content/MP_EnvironmentalGlobals` (package alias
`/EnvironmentalGlobals/MP_EnvironmentalGlobals`), a `MaterialParameterCollection`. Every material
that needs to react to season/weather/time-of-day reads from this single MPC instance (standard UE
pattern — one global MPC, sampled via `MF_...` material functions in individual materials rather than
each material owning its own copy). Confirmed parameters (full read via `hlconv props`):

**Season** (scalars): `Season` (default `3.0` — a continuous index, not confirmed which integer maps
to which season name), `SeasonIsFall/Winter/Spring/Summer` (0/1 flags, exactly one is 1 outside a
transition), `SeasonSmooth`, `SeasonFallSmooth`, `SeasonWinterSmooth`, `SeasonSpringSmooth`,
`SeasonSummerSmooth` (per-season 0–1 blend weight — this is how a material cross-fades landscape/
foliage colour across a season transition instead of popping), `InTransition` (0/1).

**Weather** (scalars): `Overcast`, `Precipitation`, `Raining`/`RainCoverage`/`RainIntensity`,
`Snowing`/`SnowCoverage`/`SnowIntensity`, `StormType`/`StormIntensity`/`StormCoverage`,
`LightningFrequency`, plus a large "Weather Animation/Coverage/Edge/Surface" scalar group (tiling,
magnitude, edge strength/minimum, roughness, fade start/end 45000–50000cm) driving a **decal-style
weather-surface effect** (wet/snowy surface overlay, not per-object).

**Day/night & sun/moon**: `DayNight`, `DayNightLerp`, `NormalizedTOD`, `SunUnitIntensity`,
`SunIntensity` (3.14 default), `MoonUnitIntensity`, `MoonIntensity`, `SunAltitude(Degrees)`,
`MoonAltitude(Degrees)`, `SunAzimuth(Degrees)`, `MoonAzimuth(Degrees)`, plus matching vector
parameters `SunDirection`, `MoonDirection`, `LightDirection`, `SunColor`, `MoonColor`, `LightColor`
(and Atmospheric-tinted variants of each) — this is the same sun/moon system `world-rendering.md` §6.1
found on the `Overland_Global_Sky` level's `EphemerisSubroutine*` components, exposed to materials
through this MPC rather than each material querying the light actors directly.

**No explicit "snow accumulation amount on this specific surface" parameter** was found beyond the
global `SnowCoverage`/`SnowIntensity` pair — accumulation is a *global* weather amount, not a
per-material/per-surface state; per-surface "is this a snow-catching top face" comes from the
landscape's own weightmap layers and the mesh's separate baked seasonal variant (C.3), not from a
runtime accumulation simulation.

**No plugin-internal calendar data was recoverable**: `D_EnvironmentalGlobals_SeasonPhases`
(`/Phoenix/Plugins/EnvironmentalGlobals/Content/D_EnvironmentalGlobals_SeasonPhases`, class
`EnvironmentalGlobalsSeasonPhases`) is the obvious candidate for "how many real-world/in-game days per
season, in what order" — `hlconv props` on it returns **no `Properties` block at all** (a native
class whose fields aren't `UPROPERTY`-reflected in a way CUE4Parse's generic reader can see, typical
for a compiled marketplace-plugin asset type). The plugin is confirmed to exist as a real third-party
UE marketplace asset ("Environmental Globals") via its sibling assets in the same folder:
`D_EnvironmentalGlobals_Vars` (`EnvironmentalGlobalsVars`), `NPC_EnvironmentalGlobals`
(`NiagaraParameterCollection`), `MF_EnvironmentalGlobals_{Sun,Moon}DirectionIntensity`
(`MaterialFunction`), `C_WindowsSunMaxIntensity_EV100` (`CurveFloat`) — i.e. HL's day/night/season
system is **built on top of a purchased plugin**, not fully bespoke as `world-rendering.md` §6
phrased it ("a custom Phoenix framework") — refine that framing: custom Phoenix code (`DayNightMaster
Component`, `WeatherMasterComponent`, the `Ephemeris*` components) sits on top of this plugin's global
parameter plumbing (`MP_EnvironmentalGlobals`) and its own `/Phoenix/Plugins/DayNight/Content/` assets
(confirmed present: `C_UberExposure_CompensationCurve_DayNight_Season_winter`, matching
`world-rendering.md`'s `C_UberExposure_CompensationCurve_DayNight_Overland` curve family, now shown to
have per-season variants too).

Reproduce: `dotnet hlconv.dll ... props "/Phoenix/Plugins/EnvironmentalGlobals/Content/MP_EnvironmentalGlobals"`;
`list "EnvironmentalGlobals"` for the plugin's other assets.

## C.3 Per-mesh/per-tile seasonal content mechanisms

1. **Landscape materials** (recap + extension of `world-rendering.md` §4): one **master material per
   biome per season**, e.g. `M_COAST_Seasons_Spring_Master` (+`_Hole` variant for caves/holes),
   `M_Seasons_Spring_Master`, `M_Seasons_Summer_Master` (generic/non-coastal biome), each instanced as
   `MI_COAST_Seasons_Spring_Inst` (+ `_Hole_Inst`, `_NO_VT` no-runtime-virtual-texture variants,
   `_Optimized` variants). A dedicated landscape layer `ML_Season_LayerInfo`/`ML_OL_Season_LayerInfo`
   and material function `MF_SeasonTint_Cheap` exist — i.e. **the landscape shader itself blends
   season look**, it is not simply "swap which MI is assigned" (though the proxy-LOD tier *is*
   swapped per season, next point) — the live-detail landscape material reads `Season`/`SeasonIsX`/
   `SeasonXSmooth` from the MPC (C.2) to blend between season-specific texture sets in one shader.
2. **Per-tile LOD-proxy seasonal variants** (recap of `world-rendering.md` §2.2, now tied to the MPC
   model): `CO_AALOD/CO_AA_LOD1_Fall/_Summer/_Winter` (and per-tile `M_LandscapeStreamingProxy_0_LOD1_
   Fall/_Summer/_Winter`) are **fully separate baked meshes+materials per season** — unlike the live
   landscape shader (point 1), the cheaper merged-proxy tier can't afford a runtime blend, so it ships
   one static bake per season and the streaming system (already documented in `area-streaming.md`)
   swaps which one is loaded. Scale: ~3,000–4,900 total assets match `_Winter`/`_Fall`/`_Summer`
   substrings game-wide (most of this is the LOD-proxy tree — every Overland tile × 2 LOD levels ×
   3-4 seasonal variants), vs. only ~130–140 for `_Spring` (spring appears to be the "default" season
   baked into the un-suffixed assets in several places, e.g. the base `CO_AA_LOD1` with no season
   suffix, rather than getting its own explicit `_Spring` proxy everywhere).
3. **Foliage seasonal tint**: `MF_Folaige_Season_Swatches` (material function) samples a shared
   **curve atlas** `T_CA_Seasons_Swatch_01_D` (a `CurveLinearColorAtlas`) using **per-species gradient
   curves** — dozens of `T_Seasons_Curve_<Species>_01_D` `CurveLinearColor` assets (Oak, Birch, Ash,
   ScotsPine, Spruce, Heather, Grass variants, Ferns, Moss, Thistle, Nettles, nearly 40 species
   sampled). This is a **cheap tint-only** seasonal system (recolour the same foliage mesh via a
   gradient LUT keyed by the `Season`/`SeasonXSmooth` MPC params) — separate from and cheaper than
   swapping the mesh itself.
4. **Per-instance mesh+material seasonal swap**: `/Game/Levels/ProxyLODHarvest/STR_SeasonSelectorData`
   (a `UserDefinedStruct`, keyed by the engine's own `ESeasonEnum`) holds `SeasonMeshes` (a
   `Map<Season, StaticMesh>`) plus `SpringMaterials[]`/`SummerMaterials[]`/`FallMaterials[]`/
   `WinterMaterials[]` (arrays of `MaterialInterface`) — i.e. a **per-placed-instance** component data
   shape for "this specific tree/rock/prop swaps to a wholly different mesh and/or material set by
   season" (distinct from the tint-only foliage system above; used for things that actually change
   shape, e.g. bare winter trees vs. leafy summer trees, not just recoloured). Confirmed by class
   name/fields only — not traced to which placed actors actually use it in this pass.
5. **Direct seasonal mesh variants** (no swap system, just separately-authored, separately-placed
   meshes): many meshes simply exist in `_Spring/_Summer/_Fall/_Winter` name variants directly (e.g.
   `SM_HW_EH_INT_WindowSet_A_Fall/_Summer/_Spring`, `SM_OakTree_A_Spring`, `SM_HM_LightPost_Wreath_
   Fall/_Winter`, roof-snow variants `SM_HM_BLDG_*_Roof_Snow_Winter`) — the level/placement data
   presumably picks which variant to place via the same seasonal-dependent-sublevel mechanism
   `area-streaming.md`'s `AAvaLevelStreamingVolumeSet.Dependent{Spring,Fall,Winter}LevelsToStream`
   property already documented (a set can stream a different dependent sublevel per season).
6. **VFX**: `E_Niagara_ColorInitializationSeasons` (enum) + `VFX_NMS_Initialize_Season_Colours`
   (Niagara module script) — particle systems (leaf/snow/petal ambient particles, most likely) recolor
   by season through the same kind of enum-keyed lookup.
7. **Music**: `EVZ_01_M03_SeasonChange_WinterToSpring` (a named Wwise event under
   `/Game/WWise/Events/Music/EVZ/`) — confirms `audio-music.md`'s "mission-scoped stinger" naming
   convention (`<MissionCode>_M<NN>_<Label>`) extends to at least one explicit season-transition
   stinger; likely more exist under other mission codes, not enumerated here.
8. **Sanctuary (Room of Requirement) seasonal decorations**: a *different*, player-controlled concept
   — Transfiguration objects (`TransfigObs_ChristmasTree_Conjure_Play`, `TransfigObs_WoodenMaiden_
   Conjure_Play` Wwise events; `SancStudy_SeasonalDecorations_AKB` bank) let the player *decorate*
   their personal room with holiday items on demand — unrelated to the world's actual season state.

## C.4 Holiday decorations (`_Christmas`/`_Halloween`) — a separate, smaller system

Counted directly (deduplicated, sublevels only — i.e. paths ending exactly in the suffix, excluding
loose meshes/materials/textures that merely have a seasonal-decor variant):

| Holiday | Dependent sublevels | Locations |
|---|---:|---|
| Christmas | 27 | Hogsmeade districts (`SUB_HM_EastMain/Graveyard/MainStreet/Plaza/RiversEdge/WestMain_Christmas`, under a dedicated `SUB_Holidays/` folder) + castle courtyards/halls (`SUB_BellTowers_EXT/INT`, `SUB_CentralHall_Int`, `SUB_ClockTowerCourtyard`, `SUB_DADA_INT`, `SUB_EntranceHall_EXT`/`Sub_EntranceHall_INT`, `SUB_ReceptionHall_INT`, `SUB_GrandStaircase`, + more not all enumerated here — 27 total). |
| Halloween | 15 | Same shape, smaller set: 5 Hogsmeade districts + castle (`SUB_BellTowers_EXT`, `SUB_CentralHall_Int`, `SUB_ClockTowerCourtyard`, `SUB_GreatHall_Int`, `SUB_Greenhouses_INT`, `SUB_QuadCourtyard`, `SUB_TransfigurationCourtyard`, `SUB_ViaductBridge/Courtyard/Entrance_EXT`). |

Content per decoration sublevel (from the asset names found, not from opening a sublevel's own
`props` in this pass): pumpkins (14+ carved variants `SM_HM_Pumpkin_Carved_A..O`, glowing variants
`M_HM_Pumpkin_Glow_{Green,Orange,Warts}`, stacks/clusters/post variants), scarecrows, beast skulls,
Christmas wreaths/garlands (straight, vertical, neck-garland variants), spring decor (flower garlands,
bells, streamers — `SUB_HM_Season_Spring`/`_Fall`/`_Winter` are a **third, distinct** set of
Hogsmeade-wide seasonal-decor sublevels alongside the two named-holiday ones, matching the 4-season
system's own decor pass rather than a calendar holiday). These are **dependent levels streamed
alongside the base courtyard/district**, per the `AAvaLevelStreamingVolumeSet` mechanism
`area-streaming.md` already documents (`Dependent{Spring,Fall,Winter}LevelsToStream` — the holiday
ones almost certainly use the same property family or a sibling `DependentHalloween/
DependentChristmasLevelsToStream`, not independently confirmed by property name in this pass, only by
the existence of the dependent sublevels themselves).

Reproduce: `dotnet hlconv.dll ... list "_Christmas" --limit 500` / `list "_Halloween" --limit 500`,
filter to paths ending exactly in the suffix for the sublevel list; drop `--limit` cap and filter by
`/Materials//Textures/` substrings to separate decor-asset counts from sublevel counts.

## C.5 Recommendation: server calendar → client seasons

1. **Server owns a calendar clock** (an extension of the "server-synced clock" already assumed for the
   school-timetable system, `openhl-school-system` in the old repo, and consistent with
   `ARCHITECTURE.md` §4's server-authoritative posture): a simple `(day, season, season_progress_0_1)`
   tuple, ticking forward at a configured in-game-days-per-real-day rate, replicated to all clients as
   a tiny, infrequent event (not per-tick) — mirrors `MP_EnvironmentalGlobals`'s own shape
  (`Season` index + per-season smooth weight + `InTransition` flag), so the client-side consumption
  code is a near-1:1 port of what the retail materials already expect.
2. **World index/asset core must expose, per region**: (a) which seasonal **landscape material
   variant** a tile uses (one shader, season-blended live, per C.3.1 — cheapest, do this first); (b)
   which **LOD-proxy seasonal bake** to load at distance (C.3.2 — reuse the existing region/LOD
   streaming system in `area-streaming.md` §4, just add a `season` axis to the region key the same way
   it already has a `detail`/`proxy` tier axis); (c) a **foliage tint LUT id** per species (C.3.3 — one
   small texture atlas + per-instance species id, sampled with the server's season float, no new
   per-tile data); (d) an optional **per-instance seasonal mesh/material override list** (C.3.4/5 —
   only for the subset of placed props that actually change shape, not blanket-applied).
3. **Global season parameters** (client-side "MPC equivalent"): expose the same parameter set as
   `MP_EnvironmentalGlobals`'s season block (`season_index`, four `season_is_x` flags, four
   `season_x_smooth` weights, `in_transition`) as a small global resource/uniform buffer every
   seasonal material reads, computed once per server tick from the calendar clock — this is a direct,
   low-risk port of a proven design (HL already validated this exact shape at scale) rather than a
   from-scratch design.
4. **Priority order** (visual impact vs. effort, mirroring `world-rendering.md`'s own prioritization
   style): (1) landscape season material blend — biggest visual read, one shader parameter set; (2)
   foliage tint LUTs — cheap, high coverage; (3) LOD-proxy seasonal bakes — only matters once
   mid/long-range streaming exists (`area-streaming.md` priority 3+); (4) per-instance mesh swaps and
   holiday decorations — polish, do last, and treat holidays (C.4) as a genuinely separate
   calendar-date system layered on top (a real-world or in-fiction date range → load these dependent
   sublevels), not part of the 4-season cycle.
5. **What NOT to attempt**: replicating `EnvironmentalGlobalsSeasonPhases`'s exact internal
   phase-length/transition-curve logic bit-for-bit — its fields aren't recoverable from asset data
   (C.2), and the *output* (a smoothly-blended season float + transition flag) is fully specifiable by
   us; treat the retail system as proof of a good target shape, not a black box to reverse-engineer
   further.

---

## Reproducing this research

Environment (same as `audio-music.md` §5 / `area-streaming.md`): `hlconv` built at
`tools/hlconv/bin/Release/net10.0/hlconv.dll`, run via
`dotnet.exe hlconv.dll --paks "<Steam>/Hogwarts Legacy/Phoenix/Content/Paks" --oodle
"%LOCALAPPDATA%\OpenHL\oodle\oo2core_9_win64.dll" <list|props> ...`. All `list`/`props` calls used in
this session are quoted inline above with their exact search strings; every `.jsonl`/`.json` output
was written to a scratch directory outside this repo and discarded, never copied into the repo. DB
queries used Python's stdlib `sqlite3` in read-only fashion against
`%LOCALAPPDATA%\OpenHL\cache\20773316\PhoenixGameData.sqlite`.

Two notes for whoever continues this:
- **hlconv path quoting on Windows/git-bash**: a leading `/Game/...` package path gets mangled by
  git-bash's automatic POSIX-path conversion (rewritten to `C:/Program Files/Git/Game/...`) unless
  `MSYS_NO_PATHCONV=1` is set for the command, or the path is doubled (`//Game/...`). This tripped up
  several `props` calls in this session before being caught (visible as a `FileNotFoundException` on
  a mangled path in stderr) — worth a one-line note in `tools/hlconv/README.md` for the next session.
- `list`'s substring match is unanchored and case-insensitive over the full path, so broad terms
  (`"Season"`, `"_Winter"`) return thousands of incidental hits (every seasonal texture/material
  variant of every asset in the game); always classify/dedupe results by regex before drawing
  conclusions from a raw count, as this document's tables do throughout.

All `dotnet`/`python` processes used for this research were run synchronously and exited before each
next step; `dotnet build-server shutdown` was run at the end of the session.
