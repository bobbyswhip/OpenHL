# Environment escapes (`OPENHL_*`)

Hand-written, unlike the generated namespace pages here (`props dump --check` doesn't read this file).
These are process environment switches, not server properties. Most are A/B or rollback escapes for one
change; the default is the shipped behaviour. "Both sides" means you set it on the client and the server
together, as with every collision switch.

## Bandit camps (HL's camp markers populated, 2026-10-21, no protocol change)

How HL does it (Creator Kit `Gameplay/BanditCamps`, cooked `HS_AG_Tech`, `PhoenixGameData.sqlite`): the 47
`BanditCampLocations` rows are written by `BP_BanditCamp_*_Marker` actors (a map beacon and a DB row, nothing
else). The enemies come from an `EncounterLocationCreator` per camp (`HS_AG_GC_S_1`): its `LocationData` names
a station (`BP_Station`, a `Locations` row of `WorldID` `CampLocation` whose volume is the patrol area), the
station's schedule (`Schedule_GeneratedLocations`: `BanditCampPatrol` / `Guard` / `Freetime` / `Meal` /
`Sleep` / `Work`) and its spawners: ordinary `DynamicObjectVolume`s renamed after the station
(`HS_AG_GC_S_1_LOC_Patrol_1_DOV_0`). Their `ItemsToSpawn` / `SpawnGroups` are fixed rosters (`MinActorCount`
= `MaxActorCount`, `SpawnProbability` 1, placed `SpawnLocations`), not random rolls; `bIsPersistent` (HL
saves each body); `EnemySpawnParams` level-scale them (`LevelScaleMin/MaxOverride` 15-40, region offset from
`WorldRegionAdjustments`). Most schedules run 00:10-24:00, and the day-cycle ones only change what the
bandits do, so no camp empties by time of day. The sweep missed every renamed spawner (name pre-filter);
it now admits native `DynamicObjectVolume` / `EncounterVolume` classes whatever their name. Camp volumes
spawn at HL's placed points, patrol their station's volume, and repopulate on `enemy.camp_respawn_s`
(shared world, per camp). HL's level scaling is not applied (OpenHL's group scaling stands).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_CAMP_SCOPE` | server | on | `0`: every class-found (renamed) spawner the camp sweep admits is used, as on 2026-10-21 (mission sublevels, mission-scripted groups, tent interiors and later waves included). On: those are left out (each rule is its own property: `enemy.camp_scope_missions`, `enemy.camp_scope_interiors`, `enemy.camp_scope_waves`, all on). Name-found volumes (the pre-pass set) are never touched. The server logs `enemies: camp scope: N class-found enemy volumes left out (...)`. See "Camp scope" below. | `crates/server/src/enemies.rs` `CampScope`; `crates/server/src/wildlife.rs` `load_herds` |
| `OPENHL_BANDIT_CAMPS` | server (and `openhl assets encounters`) | on | `0`: as before the pass. The sweep admits volumes by actor name only, and the server drops renamed camp spawners from a newer cache. There are no placed spawn points, station patrol areas, camp tags or `enemy.camp_respawn_s`. The sweep cache is shared, so run `openhl assets encounters --force` after flipping it. | `crates/hlassets/src/export/encounters.rs` `camp_volumes_on`; `crates/server/src/enemies.rs` `bandit_camps_on` |

### Camp scope (2026-10-21 follow-up)

The class-based sweep found every renamed `DynamicObjectVolume`, not only the camps': HL's always-loaded
`*_Tech` / `*_Feature_*` sublevels hold the camps, the five large bandit castles (`BC_LRG_Chepstow`, `_Jerpoint`,
`_S_AllSaints`, `_S_Arbroath`, `_S_Universal` are `BanditCampLocations` rows, so they stay) and the overworld
`LocationCreator` groups (trolls, poacher / goblin patrols, enemy lairs), but also spawners HL only loads or
fires for a mission. Overland enemy volumes with art, from the sweep cache (`enc_v3.json`), by category:

| Category (class-found only) | Count | Kept |
|---|---:|---|
| at a camp marker (within `enemy.camp_radius_m`) | 70 | yes |
| bandit castles (`Overland/Features/Castle_*`) | 51 | yes |
| other overworld groups (trolls, patrols, lairs, wolves, dugbogs, spiders) | 67 | yes |
| first wave of a wave chain (`DOV_Wave_1`, `Wave1`, `*_wave1`) | 5 | yes |
| mission sublevels (`HN_AK_Mission`, `HN_AO_Mission`, `HN_AP_Mission`, `HN_AS/AW_Mission_COM_09_*`, `HS_AH_Mission`) | 20 | no (`enemy.camp_scope_missions`) |
| named after a `MissionDefinition` id (`HS_AH_HER01_*`, `HS_AH_GC_COM_14_*`, `COM_30SpiderDOV`, `*_SNC_02*`) | 12 | no (`enemy.camp_scope_missions`) |
| bandit-tent interiors (`BanditCampA_TentInterior_05_Tech`, `SUB_BanditCampB_TentInterior_04_Tech02`; ~300 m under their camps) | 21 | no (`enemy.camp_scope_interiors`) |
| later waves (`DOV_Wave_2/3`, `*_Spiders_Wave2/3`, `DOV_dugs_wave2`) | 11 | no (`enemy.camp_scope_waves`) |

Enemy volumes on the Overland: 153 name-found before the pass, 410 after it (+257 class-found), 346 with the
scope (+193). Creature (wildlife) volumes: 277 name-found, +32 class-found, of which 3 are mission content
(`SNS_03_DOV_*Thestral_HN_AP` in `HN_AP_Mission`, `DOV_Puffskein_SNC_02`) and are left out: 306. Seven
name-found enemy volumes also sit in `*_Mission` sublevels; they predate the pass and are left as they were.

## Added with wands, brooms, shop stock, Gringotts and the salon (stream G, 2026-10-21, protocol change pending: see below)

Protocol-affecting (the coordinator bumps `PROTOCOL_ID` at integration): `Appearance` gained `wand`
(`shared::wands::WandLook`, 6 bytes: HL's `DT_CustomWandStyle` tip / handle, `DT_WoodType` wood, core, length,
flexibility), `broom` (`shared::brooms` id: HL's 19 `Broom` items) and `broom_tier` (HL's `Broom_Upgrade1..3`);
new messages `shared::bank::BankRequest` (client to server) and `BankSync` (server to client). Store schema v9
adds `bank_vaults` / `bank_items` (per account). Saved looks without the new fields load with the defaults
(HL's `SK_Wands_Wand01`, the flying-class broom).

Choices recorded here: the goblin banker (HL's `PrivateGoblinBanker`, look `DA_PrivateGoblinBanker`) stands at
HL's `HM_HoneydukesCounter` station (the Honeydukes interior counter, a streamed and walkable Hogsmeade room;
`bank.banker_location` picks another HL `Locations` row). HL's Gringotts exists only as its intro levels
(`Environment/Intro/Maps/Intro_Gringotts_*`), which our runtime world does not export at all, so it is not a
travel destination (exporting and fixing up a rail-ride level for walking is not cheap). Ollivanders' own stock
container is empty in HL; its shop now lists HL's wand-handle recipes (`RECIPE_WandSkin` -> `RONE_WandRecipes`,
37 `Recipe_Wand*`). Gladrags lists a stable pick of `economy.vendor_gear_pool_pick` pieces from each of HL's
`RONE_Gear_*` pools it rolls from.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_VENDOR_VIRTUAL_STOCK` | server | on | `0`: shops resolve stock as before (no `VirtualContainerContents`, no Ollivanders fallback): Tomes and Scrolls and Ollivanders have nothing, Gladrags one item. On: HL's virtual containers are read (Tomes and Scrolls 18 conjuration recipes, Ollivanders 37 handle recipes, Gladrags 37 pieces, hamlet vendors' pools). | `crates/server/src/inventory.rs` `virtual_stock_enabled`, `resolve_category` |
| `OPENHL_WARDROBE_OWNERSHIP` | server | on | `0`: any wand handle, broom or upgrade tier a client sends is kept. On: a handle needs its `Recipe_Wand*`, a broom its `Broom*` item, a tier its `Broom_Upgrade*`, carried by the character. | `crates/server/src/wardrobe.rs` |
| `OPENHL_BROOM_AUTO_EQUIP` | server | on | `0`: a broom, upgrade or handle bought only goes in the bag (use it from the bag to put it on). On: bought at Spintwitches / Ollivanders it is put on at once. | `crates/server/src/wardrobe.rs` `on_bought`; `inventory.rs` `handle_buy` |
| `OPENHL_SALON_ONLY` | both | on | `0`: F12 opens the full creator anywhere in play and the server accepts body restyles anywhere (before stream G). On: body restyles only at Madame Snelling's salon (HL `HM_SalonVendor`, `wardrobe.salon_m`), opened with E at Calliope Snelling; F12 does nothing elsewhere. Devs are exempt (owner, 2026-10-21): the client's existing `OPENHL_DEV_UI=1` lets F12 open the full creator anywhere, and the server lets a restyle or wand change through anywhere only for holders of the permission node `openhl.restyle.anywhere` (`server.toml [permissions] admins`, or a `[permissions.grants]` entry; read with plugins enabled), so a player who sets `OPENHL_DEV_UI` without the node still has the change held back. | `crates/server/src/wardrobe.rs` `gate_look`; `crates/client/src/appearance/creator.rs` `toggle`; `crates/client/src/restyle.rs` |
| `OPENHL_WAND_AT_OLLIVANDERS` | server | on | `0`: the wand (style, handle, wood, core, length, flexibility) changes through the creator anywhere. On: only within `wardrobe.ollivanders_m` of HL's `HM_Ollivanders_Vendor` (W on Ollivander's shop screen opens the Wand tab); a handle swap anywhere is using its owned recipe from the bag, like HL's gear screen. The broom and its tier are never taken from the client's look (only bought or used). | `crates/server/src/wardrobe.rs` |
| `OPENHL_BANK` | server | on | `0`: no goblin banker, every vault request refused. | `crates/server/src/bank.rs` |
| `OPENHL_PLAYER_WANDS` | client | on | `0`: every character holds `SK_Wands_Wand01` again. On: each character's own `Appearance::wand` (HL's `SK_Txxx[_Hyyy]` mesh, tip / handle textures as `MM_Wand` style materials written next to the mesh: `MI_OpenHL_WandTip_*`, `MI_OpenHL_WandHandle_*`). | `crates/client/src/net/wand.rs` |
| `OPENHL_BROOM_TIERS` | both | on | `0`: every broom flies on HL's top tier (Tier01), as before; the upgrade recipes are cosmetic again. On: `Appearance::broom_tier` picks HL's `DA_FlyingBroomStats_Tier0N` (no upgrade = Tier04: passive x0.9, boost x0.85, turbo x0.85, free boost below 7.5 m, drain 30/s above; `Broom_Upgrade1` = Tier03: x0.933 / x0.9 / x0.91, 15 m, 25/s; `Broom_Upgrade2` = Tier02: x0.966 / x0.95 / x0.95, 22.5 m, 20/s; `Broom_Upgrade3` = Tier01: x1, 30 m, 15/s). Set it on the server and every client together, or flyers mispredict (protocol `0x4f484c5f4d330030`, RC51, so older peers refuse each other). | `crates/shared/src/flight.rs` `BROOM_STATS`, `broom_stats`, `fly` |
| `OPENHL_HOUSE_BROOM` | client | on | `0`: the house broom keeps `MI_HouseBroom_Base`. On: it wears its rider's house (`MI_HouseBroom_Gryffindor` / `_HufflePuff` / `_Ravenclaw` / `_slytherin`, as HL's `BP_FlyingBroomProp_House` sets them), decoded from the install on first use. | `crates/client/src/net/broom.rs` `skin_brooms`; `crates/shared/src/brooms.rs` `house_material` |
| `OPENHL_PLAYER_BROOMS` | client | on | `0`: every rider on the flying-class broom again. On: each rider's own `Appearance::broom` mesh (all 18 HL broom meshes decode, including `SK_AeromancerBroom`, `SK_FlyingClassBroom_03`, `SK_MoonTrimmerBroom`; `BroomInfiltrator` has no HL mesh and draws the flying-class broom). | `crates/client/src/net/broom.rs` |

Broom upgrades carry numbers, but not in the DB: `BP_FlyingBroomCapsule.ApplyBroomStats` maps the unlocked
`Broom_Upgrade*` lock to one of the four `DA_FlyingBroomStats_Tier0N` assets ("ordered from highest to lowest",
"fallback to lowest tier if no stats unlocked"), now applied to flight (`OPENHL_BROOM_TIERS`). Wand wood / core /
length / flexibility stay identity only (replicated, persisted, shown): `DT_WoodType`'s row struct
(`STR_WandPresetsDefinition`: `Region0Main` / `Region1handle` / `Region2Acc1` / `Region3Acc2` names such as
`Wood_Acacia`, `Metal_Gold`) is read by nothing but `UI_BP_WandSelection`, which only takes the row names for the
wood slider; `BP_CustomizableWand` sets the mesh and the `Tip_*` / `Handle_*` textures from `DT_CustomWandStyle`
alone, and neither it nor `BP_PlayerWand_SR` scales the wand or reads length, wood, core or flexibility (Creator
Kit blueprints, 2026-10-21).

## Added with the spell stage / multiplayer parity pass (owner: "same spell effect on everyone's screen at once", 2026-10-28, protocol `0x4f484c5f4d330031`)

Every stage now starts at the same point of the shared timeline for the caster and every observer: another
player's muzzle flash and fired beam wait for its `FireWand` (as the caster sees them), a remote body's statuses
and shield follow the render timeline (protocol 0031: `CombatState.protego_tick`), the caster's own stage sounds
play with its predicted stages, and every client starts an event's systems from the same seed. Notes:
`%LOCALAPPDATA%\OpenHL\scratch\notes\spellpass-stages-protocol.md`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SPELLVFX_REMOTE_FIREWAND` | client | on | `0`: another player's `MuzzleFX2` / `ProjectileFiredFX2` play with its prep at the press, a FireWand delay (0.2-0.33 s) before its bolt leaves (before). On: at its FireWand on the render timeline; a cone spell's muzzle too. | `crates/client/src/net/combat.rs` `fire_local`, `play_fx` |
| `OPENHL_SPELL_PREDICT_SFX` | client | on | `0`: our own casts' prep / muzzle / fired sounds come from the server's echo, all at once, a round trip after the press (before). On: each plays with its predicted stage (prep at the press, muzzle and fired at our FireWand), and the echo plays nothing. | `crates/client/src/net/combat.rs` |
| `OPENHL_SPELLVFX_SHARED_SEED` | client | on | `0`: every play draws a fresh random seed (caster and observers saw different sparks, wisps, bursts). On: an event's systems are seeded from (caster, cast id, what happened, stage, system), a status's from (body, spell, start tick). | `crates/client/src/spellvfx/mod.rs` `event_seed`, `scope` |
| `OPENHL_SPELLVFX_CATCHUP` | client | on | `0`: a stage that began before this client saw it starts from its beginning. On: it fast-forwards (up to 3 s, at 4x real time) to its phase: a late joiner's view of a levitated / frozen / pulled body, a raised remote shield, an event that reached the render timeline late. | `crates/client/src/spellvfx/mod.rs` `CATCHUP_*` |
| `OPENHL_SPELLVFX_WAND_TIP` | client | on | `0`: wand stages (prep, muzzle, fired beam, Accio's hold, Disillusionment's end, Protego's wand glow, Incendio's flame) sit at the cast formula's point (`cast_origin`, a fixed body offset) in the wand's frame (before). On: on the drawn wand's tip (HL's tip socket). | `crates/client/src/spellvfx/mod.rs` `Place::WandTip` |
| `OPENHL_SPELLVFX_BODY_EXTENT` | client | on | `0`: every body gives HL's `User.TargetSizeWS` a human's extents (before). On: a creature's own hit volume (`shared::enemy::hit_body_for`). | `crates/client/src/spellvfx/mod.rs` |
| `OPENHL_NIAGARA_WORLD_COLLISION` | client | on | (the runtime agent's escape, now wired on the client) `0`: sparks and debris collide with the floor plane only. On: each colliding effect gets a snapshot of up to 48 colliders within 6 m (walls, props, bodies; no blockers or sensors) for HL's collision modules. | `crates/client/src/spellvfx/mod.rs` `ground_effects`, `ColliderScene` |
| `OPENHL_SPELLVFX_STAGE_LOG` | client | off | `1`: one `stagelog:` line per stage played and per spell event (timeline tick, wall-clock ms, seed), for caster / observer timing comparisons. | `crates/client/src/spellvfx/mod.rs`, `net/combat.rs` |
| `OPENHL_STATUS_ON_TIMELINE` | client | on | `0`: a remote body's statuses (aura, held reaction clip) and shield show the moment its state arrives, about one interpolation delay before the bolt reaches it on screen (before). On: when the render timeline reaches the tick they began (`net::status::as_of`). | `crates/client/src/net/status.rs` |
| `OPENHL_PROTEGO_TICK` | server | on | `0`: `CombatState.protego_tick` is never stamped (clients then show remote shields on arrival, as before). | `crates/server/src/combat.rs` `stamp_protego` |
| `OPENHL_WORLDFX_PROP_LATE_STATUS` | client | on | `0`: a prop already floating when this client first sees it gets no Levioso float stage (only a hit seen here starts one, as before). | `crates/client/src/worldfx/mod.rs` |
| `OPENHL_UTILITY_FX_TIMELINE` | client | on | `0`: another player's utility cast effects (Revelio, Reparo, Wingardium, Evanesco, Conjuration, Lumos sounds) play on arrival (before). On: when the render timeline reaches the cast's tick. | `crates/client/src/utility.rs` |
| `OPENHL_WORLDFX_CHUNK_CARRIERS` | client | on | `0`: a spell's `DestroyedPieceFX2` plays once, still, at a broken prop's centre (before; Stupefy's chunk sparks spawn by distance travelled and never showed). On: six invisible pieces fly out of the break on seeded arcs (the same on every client) and the stage rides each, as HL plays it per destruction piece. | `crates/client/src/worldfx/mod.rs` |
| `OPENHL_DISILLUSION_TOGGLE` | both sides | on | `0`: Disillusionment is a buff a recast restarts after its cooldown (before). On: HL's toggle: cast while it is on, it drops (free, no cooldown) and its `EndMuzzleFX2` wand trail plays. | `crates/server/src/combat.rs`, `crates/client/src/net/combat.rs`, `shared::combat::disillusion_toggle` |

## Added with the spell body / skin and impact-normal pass (stream C, owner: "spell visuals must be HL's real ones", 2026-10-19, protocol `0x4f484c5f4d33002c`)

`SpellFx` gained `normal` (3 bytes, `i8` per axis): the struck surface's normal from the server's sweep (the wall's ray-hit normal, the body capsule's outward normal at the hit, the prop's bounds-sphere normal). Clients face impacts along it (`net::combat::fx_normal`, stream B's hook). The soft-particle depth prepass (brief item 3) already exists as stream A's `OPENHL_SPELLVFX_SOFT`; nothing added for it here.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SPELL_IMPACT_NORMALS` | server | on | `0`: the server sends no surface normal (`SpellFx::NO_NORMAL` on every event), so clients face impacts back along the bolt, as before. | `crates/shared/src/combat.rs` `impact_normals_enabled`; `crates/server/src/combat.rs` (`step_projectiles`, `apply_hits`), `crates/server/src/worldfx.rs` |
| `OPENHL_SKINFX_ICE_GRAPH` | client | on | `0`: Glacius' frozen skin as transcribed before 2026-10-19. On: the kit graph `VFX_MF_SkinFX_DeepFreeze` re-read: HL's own `VFX_MF_AlphaErosion_Soft` (saturate(tex x S + 1 - (S + 1)(1 - alpha)), S = 1 + 5 x sharpen), the caustic mask on the body's ambient occlusion (the graph's attribute GUID `E8EBD0AD-...`; it was read as roughness, which kept 0.36-0.64 of the caustics over cloth and lit frozen enemies up at night), caustics x Alpha^3. | `crates/client/src/spellvfx/skinfx.rs` `ice_graph`; `appearance/avatar.wgsl` `sfx_deepfreeze` |
| `OPENHL_DISILLUSION_GRAPH` | client | on | `0`: Disillusionment refracts a fixed 85 % of the whole body through a made-up offset (before). On: the kit graph `VFX_MF_SkinFX_Disillusionment`: inside a sphere growing from the head (`FX_Radius` 230 cm x envelope over the 2 s attack) the body's opacity is saturate(Fit(N.V, 0.5, 1.2) x (noise - 0.343) x 1.81) x the head fade, so the rim and thin patches show the scene, refracted at HL's IOR 1.009 (x noise); the fresnel emissive stays inside the sphere. Since 2026-10-28 it runs over HL's own Worley + caustic noise volumes (`OPENHL_SKINFX_VOLUME_ATLAS`); with that off, `VFX_T_Noise04_D`'s stand-in. | `spellvfx/skinfx.rs` `disillusion_graph`; `appearance/avatar.wgsl` `sfx_dis_opacity`, `sfx_refract` |
| `OPENHL_WORLDFX_HL_ICE` | client | on | `0`: frozen props wear the old rime overlay (`VFX_T_IceB_D` / `_mask_D` shell). On: HL's `VFX_MF_SkinFX_DeepFreeze` (props' `VFX_MF_SkinFX_Object_Include`) as on bodies: `VFX_T_Ice_D/_R/_N` eroded in from the Glacius hit point, the rest tinted `TintMinIce` (a multiply shell under the ice shell), the panning caustics display-referred with the live adaptation; `Caustics_EmStrength` 150 as the Glacius `Frozen` bundle. | `crates/client/src/worldfx/mod.rs` `hl_ice_enabled`, `ice_params`; `worldfx/worldfx.wgsl` `hl_ice` |
| `OPENHL_REVELIO_OUTLINE` | client | on | `0`: Revelio's highlight is the glow shell (`OPENHL_REVELIO_HL_SKINFX` picks which). On: HL's stencil outline `VFX_MM_LocalStencil_Revelio_v03` with its `_Interactible` (orange 5 / 2.67 / 0.15) and `_Important` (blue 0.78 / 2.51 / 10, secrets) instances: a 3.5 px outline either side of the silhouette ((1 - d / 3.5)^3) and a 20 % fresnel fill, x `VFX_T_Noise07_D` panned in screen space, colour noise `VFX_T_Noise_Low_Packed_D` 52 %, opacity x min(distance fade 8-82 m, 0.8), display-referred. No stencil buffer: each mesh draws an inside pass and an outside pass (back faces pushed out 3.5 px); depth-tested like HL's non-`Occl` instances. | `crates/client/src/spellvfx/revelio.rs`, `revelio.wgsl`; `crates/client/src/utility.rs` `drive_revelio` |
| `OPENHL_SPELLVFX_BODY_SURFACE` | client | on | `0`: spawn-on-body emitters (HL's skeletal-mesh DI: Glacius' `OnSkeleton` ice, Incendio / Confringo / Flipendo `TargetAttached`, Levioso's `AttachToTarget`) sample a strung mesh through the skeleton's joints (inside the body). On: 384 of the body's real triangles (all its skinned meshes, shared by triangle count) are CPU-skinned each frame into the effect's space with their normals, and the DI samples those. Meshes without CPU data fall back to the joints. | `crates/client/src/spellvfx/bodysurf.rs`, `spellvfx/mod.rs` `step_effects`; `crates/hlassets/src/niagara/gpu.rs` `SkelMesh::from_surface`, `sim.rs` |

## Added with the spell stage / target pass (stream B, owner: "each spell has REAL expected interaction", 2026-10-19, no protocol change)

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SPELLVFX_AFFECT_TARGET` | client | on | `0`: no HL `AffectTargetFX2` on a hit victim (Depulso `AttachToTarget`, Flipendo `Flip_TargetAttached`, Confringo `TargetAttached`, Incendio on players, the finisher's body blast), and Confringo's burning shows Incendio's fire again. | `crates/client/src/net/status.rs`, `net/combat.rs` |
| `OPENHL_STATUS_FX_REFRESH` | client | on | `0`: a status start always plays a new copy of its stages, even over a live one of the same spell on the same body (a hit's attachment then its burning status drew twice). | `crates/client/src/spellvfx/lifetime.rs` |
| `OPENHL_SPELLVFX_CLASS_FILTERS` | client | on | `0`: HL's target filters ignore what was hit (`FXFilter_IsValidClass` always false, `IsPlayer` / `IsCharacter` / `IsValidSize` pass): every body gets the generic Glacius ice, Incendio's actor blast never plays, Flipendo's attachment would play on props. On, they read the victim's `HitClass` (goblin, dark wizard, troll, ... ice; `!IsPlayer` blast on enemies) and props fail `IsCharacter`. | `crates/client/src/spellvfx/mod.rs` |
| `OPENHL_SPELLVFX_STAGE_FIXES` | client | on | `0`: none of these stage triggers: Protego's `PerfectFX2` and the bolt's `HitDeflectedFX2` on a perfect block (back to `NormalFX2` / `HitBlockedFX2`), Accio's `ChargingMuzzleFX2` on the caster's wand while the target is reeled in, Disillusionment's `EndMuzzleFX2` when the stealth ends, Protego's wand `MuzzleFX2` (Cascade `P_Protego_MuzzleReady`) while the shield is up. | `crates/client/src/net/combat.rs` |
| `OPENHL_SPELLVFX_SOCKET_ROT` | client | on | `0`: attached effects (wand muzzles, beams, on-target attachments) follow their socket's position only and keep the aim's rotation (before). On, they keep their rotation relative to the wand / body as HL's attached components do. | `crates/client/src/spellvfx/mod.rs` |
| `OPENHL_SPELLVFX_IMPACT_NORMAL` | client | on | `0`: impacts always face back along the bolt. On, they face the hit normal `SpellFx` carries (`net::combat::fx_normal`; the server's since protocol 002c, stream C), the reverse bolt when it carries none. | `crates/client/src/net/combat.rs` |
| `OPENHL_WORLDFX_PROP_HITS` | client | on | `0`: a bolt landing on a reactive prop plays the spell's terrain impact and scorch (before). On, it plays HL's `HitActorFX2` on the prop (Accio's `AccioTarget`, Levioso's impact at the prop's bottom, Descendo's `OnActor`, Glacius' `ImpactA`), and Accio's / Levioso's beam holds on the prop. | `crates/client/src/net/combat.rs`, `worldfx/mod.rs` |
| `OPENHL_WORLDFX_PROP_STAGES` | client | on | `0`: no lasting HL stage on props and no `DestroyedPieceFX2`. On: Levioso's `LeviosoFX2` status (`LeviosoTarget` aura, `AttachToTarget` + `Poof`, ground beam, Cascade `P_Levioso_Float`) for the whole float, Accio's / Depulso's `AffectTargetFX2` while the prop flies (Flipendo's is `IsCharacter`, so nothing, as in HL), each ended with its motion; the breaking spell's `DestroyedPieceFX2` (Stupefy chunk debris, Confringo burning chunks). | `crates/client/src/worldfx/mod.rs` |
| `OPENHL_WORLDFX_HL_MOVES` | server | on | `0`: props move as before (Accio to 1.5 m at 12 m/s, Depulso's 0.8 m lob, Flipendo's 2.5 m hop). On: HL's numbers: Accio stops at `AccioEndThreshold` 2 m at `MaxVelocity` 25 m/s, Depulso launches at `LaunchAngle` 6 deg (0.16 m arc over 6 m), Flipendo flips the prop up in place (`TapMaxVelocity` 5 m/s: 1.27 m, 1.02 s, 0.26 m drift). | `crates/server/src/worldfx.rs` |
| `OPENHL_WORLDFX_HL_BOB` | both | on | `0`: a lifted prop bobs on the old 3.7 s sine with a 0.15 rad sway. On: HL's `LeviosoTargetOffsetCurve` period (one bob per 1.2 s, up from the float and back) and `LeviosoTargetRotationCurve` (+-0.02 rad over 6 s); the 6 cm height is ours (HL's curve units are unresolved). Set it on both sides (the server's hit tests use the same float). | `crates/shared/src/worldfx.rs` |
| `OPENHL_UTILITY_WAND_ANCHOR` | client | on | `0`: Lumos' light at a fixed offset from the body, and Reparo / Revelio / Wingardium wand effects and their target effects played in the world where cast (before). On: on the wand tip (`SK_Wands_Wand01` +0.294 m), moving with the hand; Reparo's burst rides the mended object; Wingardium's muzzle and `WingardiumTarget` aura stay on the wand / the carried object for the whole hold and stop on the release. | `crates/client/src/utility.rs` |
| `OPENHL_REVELIO_HL_SKINFX` | client | on | `0`: the old highlight (gold / pale blue shells on a sine, 1.35 s blend-out). On: HL's `BP_SkinFX_RevelioHidden` values: its `Glow Color`, 0.3 s attack / held / 1.0 s release, and the `VFX_C_RevelioHidden_Ping` curve as each object is reached. HL's stencil outline itself is not drawn (no custom-depth pass). | `crates/client/src/utility.rs` |

## Added with the terrain / fog pass (owner on RC45b at the forest edge, 2026-10-18, no protocol change)

Owner: "what you're missing is fog and the terrain styling (the terrain looks like bright dirt but i know this place to
be dark gray / gloomy)", at (-163.1, -25.1, -764.5) in `ol_hn_au` (landscape `MI_OL_FF` -> `M_OL_FF`), 87 m north of the
Forbidden Forest's own volumes, between the entrance arch and the forest brush. Root-caused against the Creator Kit
graphs (`M_OL_FF`, `MF_OL_Grass_Yellow_A`, `F_Landscape_DirtPath_Layer1`, `MM_OL_VirtualTexturingPaths_01`):

- **Bright beige paths.** HL's forest paths here are `MM_OL_VirtualTexturingPaths_01` ribbons (`MI_OL_VirtualTexturingPath_Wide_01`
  / `_Narrow_01`) painted into the landscape's runtime virtual texture. Their base colour is two sets: `Base_Colour`
  (`T_OL_PackedDirtLight_A_D`, mean linear 0.18 / 0.16 / 0.11) x `Path_Tint` (0.51 / 0.43 / 0.37) at the edges and x
  `Path_Tint_Middle` in the middle, height-lerped into `Base_Colour2` (`T_OL_RiverRockDry_D`, grey) x `Path_Tint2` by
  the path mask + `Blend2_Offset`. Our overlay (`terrain/paths.rs`) took `Base_Colour` alone and untinted, so every
  such path was the light packed dirt at full brightness. Now the overlay paints HL's two sets with the instance's tints.
- **Fog by day.** The RC45 night pass started the forest's own-colour fog at the froxel reach (500 m) at every hour.
  In HL the murk inside that reach is the volumetric fog lit by the sky light; our froxel box has no sky term, so by
  day nothing drew the forest's near haze (at the owner's spot the edge ramp gives the forest fog 0.65 by day). By day
  the own-colour fog now starts at the camera again, in HL's inscattering tint at the sky-lit luminance (`e_sky / pi` x
  the weather's and the area's sky-light ratios); as the sky dims below HL's constant inscattering radiance it slides
  back to the RC45 exclusion, so nights are unchanged.
- Not changed (findings): `MF_OL_Grass_Yellow_A` multiplies its `Grass_Yellow Adjustment` (MI_OL_FF 1.8 / 1.3 / 1.0) by a
  constant 2 that our shading omits (HL's yellow grass is brighter than ours, not darker); `F_Landscape_DirtPath_Layer1`
  desaturates the dirt by up to 20 % (small). The owner's session was at night (game Thu 01:43, moon only, +14 stops of
  exposure): most of "bright" there is the exposure, which another agent owns.
- Evidence (`%LOCALAPPDATA%\OpenHL\scratch\terrainfog\sheets\`): 13:00 clear, High. Deep forest (-92, -950): the
  own-colour fog logs `sky-lit ~4480 nits vs constant 0.144 -> day weight 1.00, starts at the camera`; trees fade
  into a blue-grey murk past ~50 m (render-158 RC45b had none). The after build also carries other agents'
  uncommitted work (exposure), so the brightness is not a clean A/B.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_VT_PATH_TINT` | client | on | `0`: the path overlay paints `MM_OL_VirtualTexturingPaths_01` ribbons with `Base_Colour` alone, untinted (RC31-RC45b). | `crates/client/src/terrain/paths.rs` `path_tint_enabled`, `two_set` |
| `OPENHL_OWN_FOG_DAY` | client | on | `0`: the own-colour (forest) fog keeps the RC45 exclusion at every hour (starts at the froxel reach by day too). On: by day it starts at the camera in HL's tint at the sky-lit luminance, sliding back to the exclusion over four stops of dusk. | `crates/client/src/render/ppv/heightfog.rs` `day_near_enabled`, `distance_fog_lit`, `day_weight` |
| `OPENHL_OWN_FOG_DAY_LUM` | client | 1 | `<x>`: scales the sky-lit luminance of the day near fog (UE `SkyLight.VolumetricScatteringIntensity` stand-in). | `crates/client/src/render/ppv/heightfog.rs` `day_lum_scale` |

## Added with the exposure swing pass (owner on RC45b: "camera angle makes the screen too dark", 2026-10-18, no protocol change)

Root-caused against the Creator Kit's UE 4.27 shaders (`PostProcessHistogram.usf`, `PostProcessHistogramCommon.ush`,
`PostProcessEyeAdaptation.usf`) and HL's own data (`look/ppvolumes.json`, `PhoenixGame/Config/DefaultEngine.ini`).
Evidence: `%LOCALAPPDATA%\OpenHL\scratch\exposure\sheets\run1\` (`ev_<sweep>.png` = adapted exposure and windowed meter per
AE readback, legacy vs default, in one session; `sheet_<sweep>.jpg`; `summary.txt`, `luma.txt`; raw trace `trace1.csv`).

- **The meter ran after bloom.** Stock Bevy orders `auto_exposure` and `bloom` only `before(tonemapping)`; the schedule ran
  the histogram on the bloomed scene (the RC45 night bisect showed it: bloom off moved the meter -1.3 -> -4.0). UE 4.27
  meters the half-res scene colour before bloom. Now ordered before bloom (vendored patch). Measured at the Overland
  viewer spot at 15:30 (sun 20 deg): the sky-toward-the-sun meter 15.8 -> 15.3 EV100, the away sky 14.5 -> 14.0, ground
  0.1-0.2 lower; the adapted exposure moves by the same share (bloom was 0.3-0.5 stop of the sky reading).
- **Checked and matching HL (not changed):** the method (histogram, `r.DefaultFeature.AutoExposure.Method=0`); the window
  80 / 98.3 % (UE defaults; HL's `ExposureRetargetVolume` sets HighPercent 98.3); Min/MaxBrightness and HistogramLogMin/Max
  are unset on the Overland, so UE's extended defaults apply (`ExtendDefaultLuminanceRange=True`: EV100 -10..20 both),
  which is our clamp and our histogram range; speeds 12 up / 6 down (`OverlandPostProcessVolumeWithBlendDomain`), mapped the
  same way round as UE (`ComputeEyeAdaptation`: SpeedUp when the scene gets brighter) with the same 1.5-stop
  exponential/linear transition; the bias curve `C_UberExposure_CompensationCurve_DayNight_Overland`. **No metering mask:**
  UE 4.27's histogram weights pixels only by `AutoExposureMeterMask` (white when unset); there is no built-in centre
  weighting, and no Overland volume sets a mask (the only 6 masks are `T_ExposureMetering_LowerHalf_MSK` in
  `Vault_Underwater_B`). The sky is counted at full weight in HL too; the 80 % low cut is what excludes the dark majority.
- **What the swing actually is.** With the meter fixed, the sweep's camera turn ground -> sun moves the meter 4.4-4.8 stops
  (EV100 11 -> 15.3) and the adapted exposure 1.5-1.7 stops (+1.5 -> -0.1): HL's curve rises 3 stops between EV100 13 and
  16 exactly to absorb sky-dominated views. In the Forbidden Forest (`-92.4 -46.4 -950`) the swing is 1.7 stops (meter
  7.1 -> 9.4). Night (viewer spot, 23:00) is unchanged by the patch (ground +13.9 / +14.0 stops, p50 luma 12-14). A
  backlit near object (the house against the sun at the viewer spot) still reads as a silhouette, as the curve dictates.

- **Coordinator follow-up (owner verdict outranks HL fidelity): two departures from HL, both default on.**
  (1) An outdoor metering mask: sky pixels (prepass depth at the far plane, bound into the histogram by a vendored
  pipeline variant) weigh 0.03, the upper frame ramps from 0.5 at the top row to 1 at 55 % of the height; enclosed
  rooms and dungeons keep HL's uniform meter. (2) A night floor: outdoors on the Overland, AutoExposureMinBrightness
  rises toward EV100 -1.5 with (1 - dayness), so a darker moonlit scene stays darker on screen instead of being opened
  to the curve's grey (owner's spot (-163.1, -25.1, -764.5), 01:43, +14 stops: moonlit dirt read as day dirt; HL's
  outdoor night has no PPV of its own, only the bias curve). Run 2 (`sheets\run2\`, orbit-camera sweep, 13:00 and
  01:30; variants legacy / hl / mask (default) / `mask:1:0.1` / `floor:-3`), adapted exposure ground -> sun / away holds:
  Overland viewer spot hl 0.98 -> mask 0.68 stops; Forbidden Forest deep hl 1.85 -> mask 1.23 (the away view's bright
  pixels are not far-plane sky: the mask leaves its meter at 10.9, unexplained); owner's night spot hl 2.04 -> mask 0.10,
  ground 1.0 stop darker (luma p50 26 -> 13, p90 40 -> 29); Overland night hl 2.27 -> mask 0.51. Day ground baseline
  +0.15 stop (luma p50 35 -> 38 at the viewer spot, 28 -> 29 in the forest).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_AE_PRE_BLOOM` | client | on | `0`: the auto-exposure histogram runs after bloom (RC45b and earlier: the glow of the sun and bright surfaces is metered). Vendored OpenHL patch: **needs reviewer approval**. | `vendor/bevy_post_process/src/auto_exposure/mod.rs` `openhl_meter_pre_bloom`, `openhl_set_meter_pre_bloom`, `OpenhlPreBloom` / `OpenhlPostBloom` |
| `OPENHL_EXPOSURE_TRACE` | client | off | Dev. `<file.csv>`: one row per AE readback (time, sweep variant / pose, camera heading / elevation, sun, the UE-windowed meter in EV100, the histogram mean, the top-bin share, the adapted exposure; since the night pass also the EV100 offset, the histogram's min log2 / range and the raw 64 bins). Pair with `OPENHL_EXPOSURE_READBACK_FRAMES=2`. | `crates/client/src/render/aesweep.rs` `trace`, `windowed_meter` |
| `OPENHL_EXPOSURE_SWEEP` | client | off | Dev. `1`: after every camera teleport (+ `OPENHL_EXPOSURE_SWEEP_DELAY_S`, default 20 s) the camera sweeps where the follow camera would sit (3.5 m behind the head, held above the ground): ground (-35 deg) toward the sun, horizon, the sun, the sky away from it, ground; once per variant in `OPENHL_EXPOSURE_SWEEP_VARIANTS` (default `legacy,hl,mask`: `legacy` = post-bloom uniform meter, no night floor; `hl` = HL's uniform meter; `mask` = the defaults; `mask:<strength>[:<sky weight>]`; `floor:<EV100>`), shooting each hold to `OPENHL_CAPTURE_DIR`. At night it sweeps toward the moon. | `crates/client/src/render/aesweep.rs` `sweep`, `apply_variant`, `pose_at`, `orbit_camera`, `frame_for` |
| `OPENHL_AE_METER_MASK` | client | on | `0`: HL's uniform meter everywhere. On (a departure from HL, owner playtest RC45b; at all hours, `OPENHL_AE_METER_MASK_NIGHT=0` drops it at night, see that row for the RC55 bisect numbers): outdoors on the Overland (not enclosed rooms, not dungeons) the meter de-weights the sky (prepass depth at the far plane, weight `OPENHL_AE_SKY_WEIGHT`, default 0.03) and the upper frame (screen weight 0.5 at the top row rising to 1 at 55 % of the height). | `crates/client/src/render/meter.rs` `mask_strength`, `outdoor_mask_image`, `outdoor_mask_active`, `track_indoors`; `postfx.rs` `apply_postfx`; vendored `auto_exposure.wgsl` `metering_weight` |
| `OPENHL_AE_METER_MASK_STRENGTH` | client | 1 | `0..1`: scales the mask (0 = uniform; the sky weight and the top-row weight move linearly toward 1). | `crates/client/src/render/meter.rs` `mask_strength_from`, `sky_weight`, `row_weight` |
| `OPENHL_AE_SKY_WEIGHT` | client | 0.03 | The sky pixels' metering weight at full strength (`0..1`). | `crates/client/src/render/meter.rs` `sky_weight_full` |
| `OPENHL_AE_SKY_DEPTH` | client | on | `0`: the histogram never binds the prepass depth (no per-pixel sky weight; the mask's screen weight still applies). Vendored OpenHL patch: **needs reviewer approval**. Views without a single-sample depth prepass never bind it. | `vendor/bevy_post_process/src/auto_exposure/{mod.rs,pipeline.rs,auto_exposure.wgsl}` `openhl_sky_depth_enabled`, `histogram_layout_depth`, `OPENHL_SKY_DEPTH` |
| `OPENHL_AE_NIGHT_FLOOR` | client | off | Off (HL, since the night lighting pass 2026-10-29: the owner's Mon 03:37 spot metered EV100 -4.8..-5.8 and the floor exposed it as -1.2..-0.5, ~3 stops darker than HL's curve): the eye opens until the brightest fifth sits 2-3 stops under grey whatever the moon gives. `1` (also `on`, `true`; the exposure-swing-pass default through build16, a departure from HL): outdoors on the Overland at night the AutoExposureMinBrightness clamp rises toward `OPENHL_AE_NIGHT_MIN_EV` (default EV100 -1.5) by (1 - dayness), so a night darker than that stays darker on screen. | `crates/client/src/render/meter.rs` `night_min_ev_from`, `night_min_ev`, `night_floor`; `postfx.rs` `apply_postfx` |
| `OPENHL_AE_NIGHT_MIN_EV` | client | unset | The night floor's EV100 (bias-curve / clamp axis); setting it also turns the floor on (`OPENHL_AE_NIGHT_FLOOR=0` still wins). | `crates/client/src/render/meter.rs` `night_min_ev_from` |
| `OPENHL_AE_METER_MASK_NIGHT` | client | on | On (default, coordinator decision after the RC55 gate bisect, `scratch/rc55/sheets/bisect/numbers.txt`): the outdoor metering mask at all hours, as RC45b-RC54b. HL's uniform meter at night let the sky and lit windows pull the exposure down: owner's wall 03:37 mean 23.7 -> 19.8 (-0.6 stop), dusk vista 18:30 31.6 -> 17.6 (-1 stop; retail blue hour 42). `0` (also `off`, `false`; the night lighting pass default for one build): the mask's strength scales with the rig's dayness (`C_Sun_Altitude_DayNight`, sun -12..5 deg, in tenths), so the night meters as HL's uniform meter. | `crates/client/src/render/meter.rs` `MASK_AT_NIGHT`, `mask_at_night`, `mask_day_scale`, `track_indoors` |

## Added with the RC45b fix pass (render-157 failures, 2026-10-18, no protocol change)

Root-caused against the Creator Kit graphs (`niagara_probe kitmat`; dumps in `%LOCALAPPDATA%\OpenHL\scratch\rc45b\*_kit.txt`):

- **The deep-forest "blue bars" were spider webs, not godray cards.** A diagnostic run on the RC45 exes with
  `OPENHL_GODRAY_DEBUG=1` (godray cards flat magenta) at render-157's `ffray_90` camera still showed the same blue
  vertical bars, not magenta (`scratch\rc45b\diag\out\D\g_dray_90.png`). They hang from the branches of
  `HN_AU_Feature_SpiderNest_01_Tech` / `HN_AU_Tech`: `MI_Cobweb_Thin_01_Sticky_Burn` / `_Strands_` on
  `MM_Cobweb_Additive_Shimmer` (MI blend override Additive). Their `Opacity_Multiplier` is 3; UE saturates a
  translucent material's opacity (`GetMaterialOpacity`), the layers port did not, so every strand added 3x its lit
  colour. Now saturated. [I] the strands' lighting (Bevy's sky environment above the probe volumes, bluish) is not
  HL's translucency lighting volume; not changed. render-158: the strands are dimmer but still read as blue
  bars (that lighting is the remaining cause).
- **Godray cards (`VFX_MM_Godrays`): port re-checked node for node, two fixes.** `TilingNoiseMask`
  (`VFX_T_Noise01_D`) is an sRGB texture, read raw before (mid grey 0.5 instead of 0.21: about 2x the shafts'
  opacity); and the panner's `random` is the cooked MID's own value (the construction script writes it) rather than
  a [0, 1) draw. Colour (`color` x `Brightness`, MF_BloomAdaptation), additive blend, the facing and camera-distance
  fades, the width / length stretch and the profile already matched the graph. [I] the cards' real look was not in
  view at the gate camera in render-157 or the diagnostic.
- **Lime hair still glowed (gallery_4, `HairColorFemale023`).** The player and NPCs take the same avatar shader; the
  lime simply exposed it. `MM_HairSheet`'s BaseColor is the colour (dye first, then the THV value variation
  `lerp(1, lerp(0.2, 1.8, v), Value Variation)`) x the graph's brightness curve `lerp(0.2, 2.0, cos(2.5 pi lum / 4 +
  7 pi / 8) + 1.1)` (about 0.5 for most colours), and our TRT lobe was weighted 0.35 in the raw fibre colour, about
  10x UE HairBSDF's (Fp ~0.065, Tp = BaseColor^0.8). Both now follow the graph / UE.
- **White patches under the player's eyes.** `MF_Skin` multiplies the makeup mask by each makeup colour's alpha
  (`AppendMany(Lip.a, Blush.a, Eyeshadow.a, Eyeliner.a)` x `Makeup Opacity`). HL's "no makeup" presets are white
  with alpha 0; gallery_4's face marking `MarkingFemale003c` carries a makeup mask (`T_HUM_F_Head_Makeup03_MSK`,
  opacity 1), so its blush / eyeliner channels painted white. Second half (after the RC45b cut, render-158 still
  showed the patches): gallery_4 picks no makeup (ids 0), so no makeup preset applied and the head MI's own
  defaults (`MI_Young_F_Head`: blush / eyeliner white, alpha **1**) stayed; HL's creator always applies a preset,
  "none" being `Makeup*Color001` (alpha 0). Id 0 now resolves to that preset (`Catalog::makeup_none_id`). Not in
  RC45b; unverified on screen. The reddish cast: gallery_4 also wears
  `MarkingFemale001e` (`T_HUM_Head_Complexion_Red_Nose_D` freckles, opacity 0.9) and a scar marking: HL data, not a
  shader fault [I: not A/B'd; the `OPENHL_FACE_ANIM=0` capture's framing missed the face].
- **No snow in the courtyard.** The camera stood under the clock-tower courtyard's cloister arcade: one upward ray
  hit its roof, and the courtyard lies inside an interior region's bounds, so the weather counted it indoors. HL's
  weather keeps falling around an arcade (its particles die under cover by the weather occlusion). The weather's
  shelter test now also needs the camera enclosed: of 8 directions probed 4 m out (a wall in between, or a roof above
  the probe point), fewer than 2 may be open to the sky. The PPV / exposure "indoors" is unchanged.
- **Flying keys gate script.** The feature works (run 2: claim, catch, `HouseToken`); run 3's bot was teleported 4 m
  west of the Library key, behind furniture, and its walk east stalled at x -52.1 (server positions). The new script
  (`scratch\rc45b\gate\botK.txt`) starts 6 m south on the key's own flight path, waits for the interior to stream
  and walks into the 2.5 m cylinder (a second approach from the south-west if needed); no teleport onto the key.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_COBWEB_OPACITY_SAT` | client | on | `0`: cobweb opacity x `Opacity_Multiplier` is not saturated (RC45: 3x bright additive webs). | `crates/client/src/hlmaterial/layers.rs` `cobweb` (v7.x); `layers.wgsl` `cobweb` |
| `OPENHL_GODRAY_NOISE_SRGB` | client | on | `0`: the godray `TilingNoiseMask` is read as linear data (RC45). | `crates/client/src/render/fogcards.rs` `godray_noise_srgb`, `texture_is_srgb`, `texture` |
| `OPENHL_HAIR_HL_BASECOLOR` | client | on | `0`: RC45's hair colour (no MM_HairSheet brightness curve, its own value variation) and TRT lobe (0.35 in the fibre colour). | `crates/client/src/appearance/material.rs` `FX_HAIR_RC45`, `hl_hair_brightness`; `avatar.wgsl` `hair`, `hair_brightness`, `hair_extra` |
| `OPENHL_MAKEUP_ALPHA` | client | on | `0`: the skin's makeup mask ignores the makeup colours' alpha (RC45: white "no makeup" patches). | `crates/client/src/appearance/material.rs` `FX_MAKEUP_NO_ALPHA`, `hl_makeup_coverage`; `avatar.wgsl` skin makeup |
| `OPENHL_MAKEUP_NONE_PRESET` | client | on | `0`: makeup id 0 applies no preset (the head MI's white, alpha-1 blush / eyeliner stay: white patches under a marking's makeup mask). After RC45b. | `crates/client/src/appearance/catalog.rs` `makeup_none_id`, `resolve` |
| `OPENHL_SHELTER_RING` | client | on | `0`: the weather's shelter is the single upward ray + interior region (RC45: arcades onto courtyards counted indoors). | `crates/client/src/render/rainocc.rs` `shelter_ring`, `sheltered_by`, `weather_sheltered`; `weather.rs` `camera_indoors` |

## Added with the RC45 light pass (particle lights, godray cards, 2026-10-18, no protocol change)

- **The RoR corridor's rogue light is HL's yellow world beacon, not the player.** The `spellvfx light`
  (1.78 M lm, 10 m, 1.4 m from the camera in the RC45 night run 3) is `VFX_NE_Waypoint_Beacon_Light_Off`
  in `VFX_NS_World_Beacon_YellowLoop`, which `dungeons::markers::hl_beacons` raises on the Room of
  Requirement entrance marker while the player is near it (the bot stands on that marker after the
  teleport). CPU sim of the system (`niagara_probe sim`): one light particle, colour (3.07e7, 2.32e7,
  8.3e5), no radius binding (100 x `RadiusScale` 10 = 10 m), inverse-square; `User.LightScale` only
  scales its alpha, which `bAlphaScalesBrightness` (default off) ignores. No ambient trigger volume
  covers the corridor.
- **Root cause: the particle-light units.** A UE 4.27 Niagara / Cascade light is a *simple* light: its
  colour goes straight to the deferred `LightColor` (`SetSimpleDeferredLightParameters`), without the
  point light's `ComputeLightBrightness` (candelas x 100², legacy unitless x 16), and the inverse-square
  term is `1 / (d² + 1)` with d in cm. Colour c therefore lights as **c / 10⁴ cd**. We read it as legacy
  unitless (c x 16 / 10⁴ cd), x `OPENHL_SPELLVFX_LIGHT` 10, x the emissive adaptation (`SpellAdapt`, up to
  x 8): 160 x adapt too bright, and the adaptation fed back (a brighter frame lowers the exposure, which
  raises the adaptation; the corridor read x4). The beacon is now 3070 cd (2.8 k Bevy lm, 640x less). HL
  also turns `bUseInverseSquaredFalloff` off on 148 of its 645 light renderers (census of 2590
  `/Game/VFX` systems: `DefaultExponent` 1.6-4, 28 bind `LightExponent`); those now use the placed-light
  model `B x pow(1 - d²/R², exp)` (`light_units::non_inverse_lumens`), where all were inverse-square
  before. A light carries no eye adaptation in UE (only `MF_AutoExposureAdaptation` emissives do), so the
  adaptation no longer touches lights. The pool now keeps the 6 lights brightest *at the camera*
  (lumens / distance²) instead of by raw colour.
- **Godray cards drew into the ground.** `VFX_MM_Godrays` stretches the 1 cm plane by `Length` along `B`,
  UE's tangent-space Y = +dP/dV (DirectX convention). The shader used Bevy's / glTF's bitangent
  `cross(N, T)·w`, which is −dP/dV, so every card's far edge went 37-45 m *below* its root. Every forest
  card's root is on the forest floor and its +V points up toward the sun (13 `BP_Godrays*` placements in
  `HN_AN/AR/AU_Lighting`: +V y 0.77-0.96), so all 11 deep-forest cards were buried in the terrain
  (depth-tested away, `OPENHL_GODRAY_DEBUG`'s magenta included). Culling was not the cause
  (`NoFrustumCulling`, no `VisibilityRange`, one LOD, never parked). The adopt log now prints both ends
  (`godray <name> at <root> to <far end>`).
- **Forest-edge shafts (volumetric fog): no change.** HL's sun `VolumetricScatteringIntensity` is the
  UE default 1 on the Overland (no forest volume overrides it; only the Great Hall 2, the underwater vault
  and the interior leak fix 0 do), and we apply 1. HL's forest proper has no fog shafts by design:
  `ForestClouds` sets `CloudShadowMinMax` (0, 0), so the sun's light function is 0 in its fog; the cards
  are HL's shafts there. At the edge the froxel box runs at the Overland's 0.0004 / m, as HL.
- **Verified on the GPU** (two short runs, `%LOCALAPPDATA%\OpenHL\scratch\rc45light\sheets\`, logs in
  `..\logs\client1.log`, `client2.log`). RoR corridor at 10:30, same camera as RC45 run 3: the beacon is
  2766 lm (~114 lux at the camera; RC45 1.78 M lm / ~73 000 lux), pre-clamp meter UE EV100 6.1 at
  baseline (RC45 12.0) and 4.8 with the local lights hidden; the stone reads grey, with a local
  yellow pool on the wall next to the beacon (`ror_corridor_after.jpg`). FF deep at 13:00 with
  `OPENHL_GODRAY_DEBUG=1`: the cards draw, rising from the floor (`godray_debug.jpg`; all 11 report
  visible / in view). [I] Not verified: the cards' real (non-debug) look (run 1's frames had the forest
  tiers only part-streamed), Lumos (the bot character has not learned it), and the night look of the
  spell lights (UE units are 12.8x the RC45 x 10 calibration at night, 0.78x the x 100 setting run
  `n1` judged too bright before the bloom-veil fix). Whether HL raises a world beacon on the RoR door
  at all is a `dungeons::markers` question (`beacon_mode` near), not changed here.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SPELLVFX_LIGHT_UE` | client | on | `0`: the RC45 particle-light math (colour as legacy unitless, x `OPENHL_SPELLVFX_LIGHT` default 10, x the emissive adaptation, inverse-square for every renderer). | `crates/client/src/spellvfx/render.rs` `particle_light_ue`, `particle_light_lumens`, `draw_effects` |
| `OPENHL_SPELLVFX_LIGHT` | client | 1 (10 with `OPENHL_SPELLVFX_LIGHT_UE=0`) | Scales every Niagara particle light (was default 10, the legacy calibration). | same, `draw_effects` |
| `OPENHL_SPELLVFX_LIGHT_LOG` | client | off | Dev. `1`: once a second, every pooled particle light: system / emitter, colour, falloff (inverse-square or exponent), radius, Bevy lumens, distance to the camera, adaptation. | same, `particle_light_log` |
| `OPENHL_GODRAY_DEBUG` (extended) | client | off | Dev. With `1`, every 10 s each godray card's draw state is also logged (visibility chain, view visibility, a returned `StandardMaterial`, flags, the adaptation bits, the camera's distance and cos to it). | `crates/client/src/render/fogcards.rs` `debug_godray_state` |
| `OPENHL_GODRAY_UE_BITANGENT` | client | on | `0`: godray cards stretch along Bevy's bitangent as before (below their roots, inside the terrain). | `crates/client/src/render/fogcards.rs` `FLAG_UE_BITANGENT`, `ue_bitangent`; `fogcards.wgsl` vertex |

## Added with Flying Keys (HL `COM_19` Daedalian Keys, 2026-10-18, protocol `0x4f484c5f4d33002b`)

- **`OPENHL_FLYING_KEYS=0`: no flying keys (set it on both sides).** By default the server owns one shared key
  per castle cabinet (`server::flykeys`; the 16 `BP_HW_FlyingKey_Cabinet` / `BP_FlyingKeySplineFollower` pairs of
  the castle interiors' `SUB_*_TECH` levels). The first player inside HL's overlap cylinder (2.5 m) claims the
  key, which flies HL's `FlyingKeySlaveSplineActor` spline to its cabinet (it waits while its claimer is more than
  HL's `ActivationDistance`, 10 m, behind). At the cabinet the claimer slaps it in (Interact) when the sweep lines
  up with the keyhole; the cabinet then stands open for everyone for 60 s and a new key appears 120 s after the
  catch. A player's first catch at a cabinet gives one `HouseToken` (HL's `HOGW_HouseChest` roll), recorded as the
  chest claim `flying_key:<cabinet>`, so it is once per player per cabinet. On the client, `0` leaves the placed
  keys where HL put them and sends nothing; on the server, `0` (or the property `flyingkeys.enabled = false` in
  `server.toml`) loads no keys. The other `flyingkeys.*` properties (difficulty, timeouts, reach) are in
  `flyingkeys.md`.
- **House Token deposit (2026-10-20, protocol `0x4f484c5f4d33002d`; same escape, `OPENHL_FLYING_KEYS=0`).**
  HL's COM_19 loop past the catch: the tokens go to the player's own house chest (`BP_HouseChest_C` in each common
  room; another house's chest refuses, as HL's `EvalHouseStatus` "Belongs To"). Within 3 m of it with tokens in
  the bag the legend bar shows "Deposit House Tokens"; Interact sends `flykeys::TokenDeposit` and the server
  (`server::flykeys::receive_deposits`) checks world, reach, house and bag, takes every token that fits, records
  one chest claim per token (`house_token:01..16`) and, at the 16th, pays HL's `REW_HouseChest_<house>` (a
  legendary house cape) once (`house_chest:reward`). Progress is per player; `flykeys::HouseChestSync` poses the
  chest from the viewer's own count with HL's `HouseChest_Empty / Token_01..16 / Open` clips and plays HL's
  `house_chest_token_drop` / `house_chest_open` events (everyone within 30 m hears a deposit).

## Added with the facial animation pass (2026-10-18)

- **`OPENHL_FACE_ANIM=0`: no layered faces (client only).** By default a per-head arbiter (`client::face`)
  owns every HL head's morph weights and composes, bottom to top: HL's looping `Hu_Facial_Idle_anm`; an
  expression from HL's state and emotion clips (`Hu_Facial_Pain_Low/High`, `_Exertion`, `_Cmbt`, `_Shock`,
  `_Death`, `_Flight`, `_Swim`, `_Determination`, `Facial_<Emotion>_01`), picked from the already-replicated
  `CombatState`, `Vitals`, `Social` emote and movement mode; the speaking line's lip-sync; a voice-chat
  talker's mouth (HL's `anim_facial_poses_talking_Noeyes` at the voice level); and blinks. Eye bones get HL
  idle micro-look saccades. Faces beyond 15 m hold the base pose (speech still moves mouths to 35 m).
  Lip-sync clips that carry only viseme `Pose_*` curves (tier-3 ambient voices, many adult archetype lines)
  are turned into morphs through HL's pose table (`SK_Adult_M_Head_Master_Facial_Anim_PoseAsset`).
  With `0`: none of that; `voice`, `eyes` and the voice-chat mouth write the weights themselves as before
  (and pose-only lip-sync lines leave the face still again).

## Added with the character motion pass (2026-10-27, client only, no protocol change)

Research: `scratch/notes/character-motion-protocol.md` (probes: `hlassets/examples/facial_probe.rs`
`FACIAL_BONES` / `FACIAL_POSE_DUMP` / `FACIAL_LIPSYNC_SCAN` / `FACIAL_INFLUENCES`, `aimeyes_probe.rs` `AIMEYES_DUMP`).

- **`OPENHL_FACE_BONES=0`: faces move by morphs only again.** HL's facial clips move the eyes, the upper lids
  and the jaw pair (`teeth_lwr` + `tongue_jaw`) by BONES: `Hu_Facial_Idle_anm`, every character's base face,
  turns both eyes up to 22.6 deg in held, saccade-like looks; `Hu_Facial_Pain_Low` glances 15 deg. The face
  layers read only the morph curves, so every eye stared ahead through the whole idle. Now the arbiter composes
  the clips' face-bone tracks with the morphs (idle, then the expression clip blended or added over it) and
  `face::saccade` writes them. Also: lip-sync lines that carry only viseme `Pose_*` curves (tier-3 students and
  townspeople, some player lines: 6 of a 40-line sample, all with a still jaw) and the voice-chat talking
  performance now open the jaw pair through HL's pose table (`FacePoses::jaw_deg`, the `tongue_jaw` /
  `teeth_lwr` turn of each viseme), as HL's PoseBlendNode does.
- **`OPENHL_EYE_AIM=0`: the pre-2026-10-27 eyes.** By default a remote player looking at the camera (the
  `lookat` rule: in front, fading 4-9 m) lands each eye on it on its own line (vergence: they cross at the
  viewer instead of staring parallel through them), at once, while the head eases in (eyes lead the head). An
  NPC's eyes converge on its look target (per-eye offsets handed to `npc_look_at`). Micro-looks follow
  `DA_IdleAimEyes`' glance weights (mostly down-left); without a target only the centred corrections are added
  (the idle clip glances itself). The upper lid follows the eye's added pitch at HL's 1/4 (pose table). The head
  no longer twitches up to 4 deg every 1-2 s (micro-looks are an eye behaviour in HL). Blinks are spaced by
  HL's `DA_IdleAimEyes_Conv` 2-5 s instead of our 2.5-6.5 s. With `0`: no aim / vergence / lid follow, the old
  uniform glances, the head micro-jitter and the old blink spacing.

## Added with the spell feel pass (2026-10-18, protocol `0x4f484c5f4d33002a`)

Owner decisions (2026-10-18): bolts match HL (speed and homing), and there is no mana (cooldowns only).
Gap list: `scratch/research/spell-feel.md` (G1, G2, G4-G7, G10, G14).

- **G1 / G7: HL bolt speeds and homing.** Bolt speeds are HL's `SpellDefinition.ProjectileSpeed`:
  Basic Cast and Stupefy 120 m/s, the other duel spells 80 m/s, Diffindo 40 m/s. `CastSpell` now carries
  the caster's lock / soft lock / auto-target (`target`, a `PlayerId`), and so does the bolt (`Projectile.target`).
  The server integrates a `BoltPath` per homing bolt each tick (`server::combat::steer_bolts`) at HL's
  `HomingAccelerationMagnitude` (400 m/s²; Accio 1000), within HL's 40 m homing distance. It steers toward
  the target where the caster saw it (`rewind` ticks back), which is the same frame its hits are swept
  against. Clients integrate the same path toward the target as they draw it (`net::combat::move_bolts`).
  Hits are still the per-tick capsule sweep (1.3-2 m a tick; no tunnelling). Homing ends for good once the
  bolt has passed its target, or when the target rolls (dodge i-frames), so a timed dodge still evades.
  A perfect-Protego reflection homes on its original caster. Enemy AI casts send no target, so their
  bolts fly straight.
  **Superseded 2026-10-20 (owner): no bolt homes by default**, for players, reflections and enemies alike
  ("too easy mode" for multiplayer). Bolts keep HL's speeds and fly straight down the cast line; lock-on, the
  soft lock and auto-target still aim the cast at the target's chest when it is cast (`net::combat`
  `CastIntent.aim`), so aiming is unchanged, there is just no mid-flight steering. `CastSpell.target` /
  `Projectile.target` stay on the wire (protocol stays `002d`: no wire change) for threat cues. The homing
  above is kept behind `OPENHL_SPELL_HOMING=1` (`combat.bolt_homing`), set on server and clients alike.
- **G2: no mana.** `combat.mana_costs` defaults to off: casts cost nothing, Protego needs no mana and doesn't
  drain it, a block costs nothing, and the HUD's mana bar and number are hidden. `Vitals.mana`, the per-spell
  `combat.spell.*.mana` values, mana regen and the persisted mana column are kept dormant. Cooldowns were
  already HL's `CooldownTime`.
- **G4 / G14: caster clips.** HL's caster-side impact abilities: a landed Accio plays
  `Hu_Cmbt_Atk_Cast_AccioPull`, a landed Descendo `Hu_Cmbt_Atk_Cast_Slam_Dwn`. The utility spells
  play their own HL casts: Lumos `Hu_Cmbt_Lumos_Start`, Reparo `Hu_Cmbt_Atk_AOE_Repairo_Start`,
  Evanesco `Hu_BM_Conjure_Object_Vanish`, Conjuration `Hu_BM_Conjure_Enter` and Revelio
  `Hu_BM_Spell_Revelio`.
- **G5 / G6: impact feel (client only).** These use HL's `/Game/Data/CameraShakes/` classes:
  `BP_Impact_CamShake_Light/Med/Hard/Splat`, `BP_Explosion_CamShake`, `BP_Protego(_Heavy)_CamShake`,
  `BP_CamShake_Protego_Parry` and `BP_SpellImpact_Hitch_CamShake`.
  - A hit adds a 40 ms hit-stop on both rigs, or 70 ms for a heavy hit.
  - A perfect block or perfect dodge slows our own rig to 0.3x for 120 ms.
  - The hit-stop and slow lengths are ours; HL's are native code.
- **G10: spell banks.** These now use the install's real banks:
  - Levioso: `spells_leviosa_akb` (it was Wingardium's).
  - Arresto: `spells_arresto_akb`.
  - Petrificus: `spells_petrificus_totalus_akb`.
  - The Ancient finisher: `spells_finisher_petrificus_totalus_akb`.
  - Lumos, Reparo and Wingardium: their own banks.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SPELL_SPEED_HL` | both | on | `0`: the pre-2026-10-18 ~0.5x bolt speeds (Basic Cast 60, Stupefy 45, Diffindo 22 m/s...). Set it on the server and the clients together (speed is predicted). | `crates/shared/src/combat.rs` `legacy_speed`, `spell_props.rs` |
| `OPENHL_SPELL_HOMING` | both | off | `1`: bolts home on the caster's lock / auto-target again (HL `HomingAccelerationMagnitude`, the 2026-10-18 to 10-20 default; `combat.bolt_homing`). Default (owner 2026-10-20): every bolt flies straight along its cast direction; lock-on still aims the cast at the target. Set it on the server and every client alike. | `crates/shared/src/combat.rs` `BOLT_HOMING` |
| `OPENHL_SPELL_MANA` | server | off | `1`: spells cost mana again, Protego drains it, blocks cost it and the HUD shows the bar (`combat.mana_costs` default on; replicated to clients). | `crates/shared/src/combat.rs` `MANA_COSTS`, `server/src/combat.rs`, `client/src/net/hud.rs` |
| `OPENHL_SPELL_CASTER_CLIPS` | client | on | `0`: no caster Accio pull / Descendo slam on a landed spell, and no utility-spell casts. | `crates/client/src/net/combat.rs` `caster_clips_enabled`, `utility.rs` |
| `OPENHL_SPELL_HIT_SHAKE` | client | on | `0`: no impact / block / hitch shakes for the local player (stage shakes from HL's spell bundles are `OPENHL_SPELL_CAMSHAKE`). | `crates/client/src/spellvfx/feel.rs` |
| `OPENHL_SPELL_HIT_STOP` | client | on | `0`: no hit-stop on the attacker's / victim's rigs. | `crates/client/src/spellvfx/feel.rs` |
| `OPENHL_SPELL_PERFECT_FEEL` | client | on | `0`: a perfect block / dodge plays no parry shake and doesn't slow our rig. | `crates/client/src/spellvfx/feel.rs` |
| `OPENHL_SFX_SPELL_BANK_FIX` | client | on | `0`: the old fallback bank table (Levioso on Wingardium's bank; Arresto, Petrificus and the finisher on bank names the install doesn't have). | `crates/client/src/sfx/rules.rs` |

## Added with character piece dynamics (hair / hats / dresses / scarves, 2026-10-18, no protocol change)

HL swings its character pieces' dangle bones with the `AnimDynamics` nodes of each piece mesh's post-process
AnimBP (`USkeletalMesh::PostProcessAnimBlueprint`; 483 nodes over 78 human hair / hat / clothing AnimBPs:
`l_hair_01`, `dress_03_back_right`, `scarfDyn_01_left`, `HoodDyn`, brims, tassels, bags, feathers). The client
now reads those nodes from the install (`hlassets::decode::animdyn`) and runs them per piece (`client::animdyn`):
a unit-mass box per bone swinging about HL's joint offset under gravity, the joint's and the character's
acceleration, HL's angular springs, damping and per-axis limits; full rate within 20 m of the camera, every other
frame to 45 m, frozen at the animated pose beyond or when hidden; teleports and frame hitches over 0.25 s reset
to the animated pose. Client-side only. Robes / coats (`*_ClothJoint` meshes) are Chaos cloth in HL: their five cloth
joints follow the legs (`appearance::cloth`) and their cloth sections simulate (`OPENHL_ROBE_CLOTH`).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_CLOTH_SIM` | client | on | `0`: no piece dynamics (no AnimBP reads, no systems); hair, hats and dresses are rigidly skinned as before. | `crates/client/src/animdyn/mod.rs` `enabled`, `plugin` |
| `OPENHL_ROBE_CLOTH` | client | on | `0`: robes / coats are not cloth-simulated (2026-10-20): their sections stay skinned to the five cloth joints as before. On, HL's Chaos clothing (`ClothingAssetCommon` sim mesh, weight maps, configs, the robe AnimBP's cloth interactor, the clothing's physics-asset capsules) is solved on the CPU for the 8 nearest robed characters (full rate to 20 m, every other frame to 45 m; beyond, the original skinned mesh at no cost). `OPENHL_CLOTH_SIM=0` turns this off too. | `crates/client/src/animdyn/cloth.rs` `enabled`, `clothsim.rs` |
| `OPENHL_RIDER_CLOTH` | client | on | `0`: a rider's robe ignores the creature under it and is not reset on mounting / dismounting (rc93: the skirt hung through the mount's back, so from behind the robe looked balled up at the hips with the skirt pulled up between the legs). On (rc94), HL's `SK_<Mount>_Rider_Cloth_Physics` bodies (hippogriff, graphorn, thestral) are added to the rider's robe cloth as collision, posed on the creature's joints, and the cloth snaps to the animated pose when the rider is seated or unseated. Every client does it for every rider it sees. | `crates/client/src/animdyn/cloth.rs` `rider_cloth`, `mount_colliders` |
| `OPENHL_CLOTH_WORLD_DAMP` | client | off | `1`: robe cloth damps each particle's world velocity (RC48..rc93), which acts as air drag at riding speed (at 18 m/s the skirt was held out behind and up). Off (rc94), Chaos' `FPerParticleDampVelocity`: only the deviation from the cloth's rigid motion (mean velocity plus angular velocity about its centre of mass) is damped. | `crates/client/src/animdyn/clothsim.rs` `world_damping`, `damp_rigid` |

## Added with the RC45 mood / night / snow pass (2026-10-18, no protocol change)

Four owner reports against RC44, root-caused against HL's own data:

- **No god rays at the Forbidden Forest's entrance by day.** The RC44 edge ramp (250 m) also widened
  `BlendableGlobalLightingVolume_ForestClouds` (`CloudShadowMinMax` (0, 0)) and `…_PseudoLight`, so the
  sun was dimmed from Bevy z −610 (0.49 at the owner's spot, 0.02 under the canopy) — on surfaces and in
  the volumetric fog, which is where the shafts come from. In HL those two volumes keep their 100 m / 15 m
  radii: the entrance woods have the full sun and shafts. Inside the forest proper HL's sun is off by
  design (pseudo light + `ForestClouds`); the shafts there are HL's 11 `BP_Godrays` cards (HN_AN 3, HN_AR 7,
  HN_AU 1), which `VFX_MM_Godrays` fades out within `FadeDistance` (25-50 m) of the camera, so they only
  read from further off. Castle interiors: HL's unbound `BlendableGlobalLightingVolume_InteriorFogLeakingFix`
  (Overland_Global_Sky, priority 3000, IndoorsOnly) sets `Dir.Basic.VolumetricScatteringIntensity` 0, which
  outranks the Great Hall's own 2.0 (priority 100); only the Coastal Entrance Way (priority 9999) restores
  it, and no castle level places a light-beam mesh or card. So the castle windows have no sun shafts in
  HL's data either; that is unchanged.
- **Night Overland reads as a low-contrast blue haze.** (1) RC44's whole-Overland froxel fog kept its
  daytime density after dark, while HL's rig fog curve `C_HW_ExpHeightFog_FogDensity` drops from 0.05 by
  day to 0.0025 at night (the atmosphere medium already followed it): the moon in-scattered through
  500 m of day fog, a flat veil over every distant pixel. (2) On top of HL's own exposure-driven white
  balance (`C_Whitebalance_Exposure`, 5000 K at EV100 ≤ 2, HL's night blue) we added a stylised cool
  shift (temperature −0.07, tint +0.04) and a +0.3-stop night lift; HL has no night grade (no Overland
  post-process volume has a night domain).
- **The moon had no cloud shadow.** The cloud cookie (`render::clouds`) only ever sat on the level sun.
  HL's moon (`Dir2`) has the same cloud light function (`Dir2.Advanced.CloudShadowMinMax`).
- **No snow.** (1) In winter the server sends `snow = max(rain, 0.6 × overcast)`, so the `Snow` kind
  arrives with rain = snow = 1 and the client's `snow > rain` test played HL's rain. (2) The client
  played `VFX_NS_Snow_WeatherCoverage`, but HL's snow sequences (`WEA_Snow_01_SR`, `WEA_SnowLight_01_SR`)
  play `/Game/VFX/Niagara/Weather/VFX_NS_Weather_Snow`. (3) Both systems spawn by
  `NP_Weather_Surface.StormIntensity`, which we fed from the rain's curve × rain, so snow under a winter
  overcast ran at 0 (CPU probe: 0 particles at 0, ~4.2k at 0.1, ~42k at 1.0 after 3 s). HL's snow
  sequences hold StormIntensity at 1.0 (`WEA_Snow_01_SR`) and 0.1 (`WEA_SnowLight_01_SR`, our winter
  LightRain).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_FOREST_EDGE_RAMP_SUN` | client | off | `1`: the forest edge ramp (`OPENHL_FOREST_EDGE_RAMP_M`) also widens `…_PseudoLight` and `…_ForestClouds`, dimming the sun (and its shafts) from 250 m out, as RC44. Off: they keep HL's radii; the grade, vignette, grain and teal fog still ramp. | `crates/client/src/render/ppv.rs` `forest_edge_ramp_sun`, `is_forest_sun_volume`, `apply_forest_edge_ramp_with` |
| `OPENHL_FOREST_EDGE_RAMP_NIGHT` | client | off | `1`: the edge ramp's reach beyond HL's own radii holds at night (RC44). Off: that extra reach fades with the day rig (`max(HL weight, ramp weight × dayness)`), so at night the forest's volumes weigh what HL gives them. The ramp carried the forest's teal own-colour fog (a constant radiance, `FogInscatteringColor` 0.12) and the froxel box's ambient term 250 m out; under the night exposure (+12 stops) that read as a grey-blue veil over the Overland near the forest. Capture run 2 (the fog layers and bloom off at the same spot) took the night's metered EV100 from −0.9 to −3.8 and the shadows from luma 30/255 to 1-3. | `crates/client/src/render/ppv.rs` `forest_edge_ramp_night`, `edge_ramp_weight`, `PpVolume::hl_blend_radius_cm`, `PpVolume::weight` |
| `OPENHL_VOLFOG_DAYNIGHT` | client | on | `0`: the outdoor froxel-fog box keeps its daytime density at night and in every weather (RC44). On: it follows the medium's time-of-day ratio (HL `C_HW_ExpHeightFog_FogDensity`) and the weather's fog ratio, except the share a regional volume sets itself (the forest's own density holds, as HL's `Set`). | `crates/client/src/render/volfog.rs` `daynight_fog`, `outdoor_fog_k`, `follow` |
| `OPENHL_NIGHT_LOOK` | client | HL | `rc44`: the stylised night look (temperature −0.07, tint +0.04, +0.3-stop lift) on top of HL's white balance. Default: none of it. `OPENHL_NIGHT_EXPOSURE=<stops>` still sets the lift alone. | `crates/client/src/daynight/mod.rs` `rc44_night_look`, `night_grade`, `night_exposure_stops` |
| `OPENHL_AMBIENT_SKY_CURVE` | client | on | `0`: our GI volumes' sky half is the flat moonlit-sky estimate (through build16). On (night lighting pass 2026-10-29): it also follows HL's SkyLight intensity curve `C_SunLight_Altitude_SkyLightIntensity_AtmosphereProbe2` against its day value (1 with the sun up, x1.43 at -20 deg and below), as the env-map sky light and HL's probe sky term already did. Day unchanged. | `crates/client/src/daynight/mod.rs` `ambient_sky_curve`, `write_sky_state` |
| `OPENHL_MOON_CLOUD_SHADOW` | client | on | `0`: the cloud cookie stays on the sun at night (the moon has no cloud shadow, RC31-RC44). On: while the sun is down and the moon up, the moon carries the cookie, baked along the moon, on surfaces and in the fog. | `crates/client/src/render/clouds.rs` `moon_cloud_shadow`, `cookie_on_moon`, `update_cookie`, `place_cookie` |
| `OPENHL_SNOW_FX` | client | HL | `coverage`: RC44's snow (`VFX_NS_Snow_WeatherCoverage`, snow only while `snow > rain`, the rain's StormIntensity). Default: HL's `VFX_NS_Weather_Snow`, snowing while `snow ≥ rain` (and > 0.05), StormIntensity = the sequence plateau (Snow 1.0, light snow 0.1, other kinds 0) × the eased snow. | `crates/client/src/weather.rs` `snow_system`, `is_snowing`, `snow_storm_intensity`; `worldfx/mod.rs` (both systems load with the spell library) |

`OPENHL_WEATHER=snow` (the offline preview) now also sets the winter server's snow value, so the preview
snows.

## Added with the RC45 fix pass (snow, hair, dungeon fog cards, 2026-10-18, no protocol change)

Owner / RC44-watch items, root-caused against HL's own data (evidence: `%LOCALAPPDATA%\OpenHL\scratch\rc45fix\sheets\`):

- **Snowflakes drew as square chips.** HL's snowfall (`VFX_NS_Weather_Snow`) draws with `VFX_MI_LitSnow`, an
  instance of `VFX_MM_LitRain`. The spell/world VFX renderer did not know that master: it fell through to
  `VFX_MM_Main`, and since the MI sets no texture parameter (the flake flipbook is the master's own
  `SubUVTexture` default, `VFX_T_SnowFlakeTile_D`) every particle was an untextured quad. Now ported from the
  Creator Kit graph: opacity = particle alpha × the SubUV flipbook's R × CameraDepthFade (Fade Offset 160.6 cm,
  Fade Length 72.6 cm) × max(dot(camera→pixel, light dir)^`Sunlight falloff exponent` 10, `Minimum opacity`
  0.672); BaseColor = the `BaseColor` parameter (0.85 on LitSnow), lit; translucent (the MI's blend override;
  the master is additive). The `IsSheet` rain-sheet branch is not ported (no rotation weather plays it).
- **Rain effects under snow.** The winter server sends rain = snow, so the wet-ground overlay, the rain-wetness
  coverage (`rainocc::wetness`), the `Amb_2D_Rain` loop, wet footsteps, rain-gated sound emitters and
  rain-gated level VFX all ran while HL's snow fell. HL's snow sequences carry no rain track. Those effects now
  read `weather::liquid_rain` (0 while snow ≥ rain), and the weather loop takes the `snow` rules key (none by
  default) while it snows.
- **Neon-green hair** (cloth sheets, `gallery_4`): not a texture or swizzle fault. The look uses HL's own
  `HairColorFemale023` (root 0.18/0.47/0.01, tip 0.28/0.61/0.11), and the avatar shader lit that fibre colour
  as a Lambert albedo. `MM_HairSheet` is `MSM_Hair` (Scatter 1): UE's HairShading has no Lambert base; its
  diffuse is the Kajiya-Kay scatter term `sqrt(BaseColor) × GBuffer.Metallic`, and HL's graph writes
  Metallic = Desaturation(BaseColor) × Scatter (the colour's luminance). The surface albedo is now that term
  (the lime becomes ≈ 0.26/0.39/0.17: darker and far less saturated; dark hair goes near-black under its
  specular, as HL); the fibre colour still tints the TRT / backlight lobes. Every avatar hair is affected.
- **Cairn_Dungeon_8 flat haze.** Two causes. (1) Its 16 `BP_FakeFog_A` pit fogs use `M_FakeVolumeFog`, which
  no module ported: the generic material path drew each engine-sphere as a flat, unshaded, two-sided additive
  shell (so standing inside one washed the whole view). It is now a mood-card family (`fogcards.wgsl`
  `KIND_FAKEFOG`): one-sided, PixelDepth distance fade, the `|1 − Fresnel|^SV_Gradient_Power` shell, the
  SphereGradient-3D chord when `Fade Selection` ≥ 0, `Day Density Max`, DepthFade, scene-referred emissive
  `Colour × Emissive multiplier`. [I] the cloud-noise sheets (`Switch` ≤ 0) and the DN-switch time-of-day
  density function are not traced (the Cairn MIDs use `Switch` 1). (2) `moodcards.json` only holds the
  Overland's placements, so no dungeon card could match its blueprint; a separate world's own placements are
  now extracted in the background from its `index.json` levels when it loads (Cairn_8: 25). [I] they still
  match 0 parts (the sphere / sheet component offsets from the actor root are not applied); the cooked MIDs
  already carry the per-actor values, so the cards draw with them. Note the old code comment ("HL's dungeons
  carry no ExponentialHeightFog") is wrong: `Cairn_Dungeon_8_Lights` has `HeightFogComponent0` (FogDensity
  0.018, inscattering (0.19, 0.16, 0.12), volumetric, extinction scale 0.5, emissive (0.012, 0.02, 0.02));
  not wired here.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SNOW_MATERIAL` | client | on | `0`: `VFX_MM_LitRain` sprites (the snowfall's `VFX_MI_LitSnow`) draw as before: an untextured `VFX_MM_Main` quad (square chips). | `crates/client/src/spellvfx/render.rs` `litrain_enabled`, `mat_info`, `flag::LITRAIN`; `spellvfx.wgsl` `F_LITRAIN` |
| `OPENHL_SNOW_SUPPRESS_RAIN` | client | on | `0`: the rain effects (wet overlay, rain-wetness coverage, `Amb_2D_Rain` loop, wet footsteps, rain-gated emitters / level VFX) keep running under snow, as RC45. | `crates/client/src/weather.rs` `liquid_rain`, `snow_suppressing_rain`, `update_wet`, `update_audio`; `render/rainocc/wetness.rs`; `sfx/emitters.rs`; `sfx/footsteps.rs`; `world/levelfx.rs` |
| `OPENHL_HAIR_HL_SCATTER` | client | on | `0`: hair's diffuse albedo is the fibre colour (pre-fix; saturated HL hair colours read neon). | `crates/client/src/appearance/material.rs` `FX_HAIR_LINEAR_ALBEDO`; `avatar.wgsl` (hair case, `hair_fibre`) |
| `OPENHL_FAKEFOG` | client | on | `0`: `M_FakeVolumeFog` spheres stay on the generic material path (flat two-sided additive shells). | `crates/client/src/render/fogcards.rs` `fakefog_enabled`, `KIND_FAKEFOG`; `fogcards.wgsl` |
| `OPENHL_DUNGEON_MOODCARDS` | client | on | `0`: a separate world's mood cards are not extracted; its cards use their material instance values only. | `crates/client/src/render/fogcards.rs` `dungeon_cards_enabled`, `Cards::ensure_world`, `world_levels`, `extract_levels` |

Checked on screen and **not** fixed (see the RC45 fix report): no sun shafts at the Forbidden Forest edge at
17:00 (sun 7-10°, behind the ridge from that spot; froxel box sigma 0.0006/m, sun x1.00); the deep-forest
godray cards were not in view from the chosen spot; the Overland night and Cairn_8 frames still have a lifted
black level (p10 luma ≈ 22-29 / 255; the RC45 mood run's A/B with the fog layers *and bloom* off gave 1-3);
the Room of Requirement corridor is still yellow: its floor and one wall lie just outside
`SUB_AstronomyTower_LIGHTING`'s priority-12 grid (floor at local z −1.03), so the sunlit priority-6 tower grid
lights them (metered EV100 11.5 indoors).

## Added with the RC45 night pass (night blacks, forest night, corridor, 2026-10-18, no protocol change)

Root-caused with a one-session A/B tool on the GPU (`render::bisect`, `OPENHL_OVERLAND_BISECT`), clear
weather settled for 100 s. Evidence: `%LOCALAPPDATA%\OpenHL\scratch\rc45night\sheets\run1..run3\`
(luma p1/p10/p50/p90 on every tile; `run1` = before, `run3` = after).

- **Lifted night blacks (luma p10 22-29 / 255).** Bevy's bloom floors every texel of its first
  downsample at an absolute 1e-4 (`bloom.wgsl` `downsample_first`, "to avoid black boxes"). Bevy applies
  the auto exposure *after* bloom (UE pre-exposes the scene colour), so at night (+12 stops) the whole HDR
  frame sits near 5e-6: every mip texel was lifted to ~20x the scene, and the composite (intensity x the
  mip chain x 1e-4, then x 2^12) laid a flat grey veil over every night frame, dungeons included. The meter
  read the veil (viewer spot EV100 -1.3 against -4.0 without it) and the histogram was 1.6 stops wide.
  Bisect, run 1 (AE on): bloom off took the viewer spot p1/p10/p50 from 24/28/32 to 0/3/12, the courtyard
  from 23/28/34 to 0/7/25, the forest at night from 17/21/26 to 2/7/16; the froxel fog box, the
  own-colour fog, the probes / env / ambient and the film grain each changed nothing. Checked and cleared
  offline: the tonemapper toe (HL slope 0.85 / toe 0.475 / black clip 0 maps 7 stops under grey below
  1/255, `grade.rs` test), the grain (UE's `x·Grain + 1 − ½·Intensity` is mean-preserving), the exposure
  clamps (night metered well inside -10..20). Fix (vendored, OpenHL patch): the floor is 1e-12. Run 3: the
  baseline equals bloom-off at all three spots (viewer 0/3/12, courtyard 1/8/28, forest 2/7/15; meter
  -4.04 both ways); Cairn_Dungeon_8 p10 6-23 (RC45: 22-29). HL's bloom values themselves (1.0 / 1.3,
  threshold -1) are unchanged.
- **Display-referred emissives on the Overland at night.** `OPENHL_EMISSIVE_ADAPT` defaulted to
  `dungeons`, so the Overland's window / lamp / candle emissives (`MF_AutoExposureAdaptation` masters)
  stayed at factor 1: 2^11 brighter than HL under the night eye (and, with the floor fixed, blooming at
  that energy). Default now `all`, as HL (run 2 log: 63 materials at x2^-11.45 at the viewer spot).
- **Forbidden Forest night teal wash (own-colour fog).** UE never draws the analytic exponential fog
  inside the froxel grid: `HeightFogCommon.ush` `CalculateHeightFog` passes `ExcludeDistance =
  VolumetricFogMaxDistance / cos(angle)`, and inside that range `WVolumetricLighting.usf`
  `WLightScatteringCS` draws the murk lit by the scene (past `VolumetricFogHeightFogColorationBlend`
  Start/Full, C++ defaults 90 / 180 m, Overland strength 0.3, its colour is the inscattering *tint* at
  the lit fog's luminance: dark under the moon). Our `DistanceFog` laid HL's constant inscattering
  radiance (0.12) from the camera out, under +12 stops. It now starts at `VolumetricFogDistance` (500 m)
  where the froxel box runs on the camera and HL's volumetric fog is on (a linear ramp over 2 / extinction,
  Bevy's only fog with a start). Read from the engine (kit `UE4Editor-Engine.dll`
  `UExponentialHeightFogComponent` constructor): `VolumetricInscatteringContribution` 1 (the froxel SH0
  term HL keeps), coloration 9000 / 18000 cm, `FogInscatteringColorDirLightLuminanceModulate` 0. [I] the
  froxel box's SH0 ambient is not faded over the coloration distances (a vendored shader term, not done);
  the remaining forest night murk measured flat in the bisect (fog-box step: no change).
- **Room of Requirement corridor yellow: not the probes.** The day bisect (run 2 and 3, 10:30) at the
  corridor: hiding the probes / env / ambient moved the meter 0.7 EV, the sun 0.8, the local lights
  12.0 -> 5.7 EV100 and the frame to plain grey stone. The light is a **`spellvfx light`** (a Niagara
  particle light, `spellvfx/render.rs` light pool): 1.78 M lm, range 10 m, 1.4 m from the camera
  (~73 000 lux), following the player (run 3 log). Not fixed here (spellvfx is another domain): its
  intensity is `local_lumens(colour x OPENHL_SPELLVFX_LIGHT (10) x adapt, "unitless")`; which system
  emits it is not identified. The requested probe-volume padding (influence + half a cell, sampling
  unchanged) is implemented but **opt-in**: HL clips each volume at its box
  (`GreatestAbsoluteComponent(LocalPosition) <= 1`) and the measurement points elsewhere.
- **God rays.** Forest edge at 15:30 (8-yaw sweep, run 1): sunlit with canopy shadows, no visible
  volumetric shafts (froxel box ext 0.0004 / m there, HL's Overland density). The 11 deep-forest
  `BP_Godrays` cards are adopted and matched to their placements (positions now logged), but none showed
  from 70-110 m (run 1), nor in a day bisect frame with every opaque and custom mesh hidden and
  `OPENHL_GODRAY_DEBUG=1` (flat magenta) on (run 3). [I] not resolved: either the cards are not drawn
  (pipeline / visibility) or the camera did not face them (the bot's `look` yaw vs the orbit camera is not
  verified). Next step: `OPENHL_GODRAY_DEBUG=1` with the camera framed on a card.
- **Cairn_8 height fog / `M_FakeVolumeFog` cloud noise and DN density:** not done.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_BLOOM_FLOOR` | client | 1e-12 | `stock`: Bevy's 1e-4 HDR floor in the bloom's first downsample (the night / dungeon veil). Vendored OpenHL patch: **needs reviewer approval**. | `vendor/bevy_post_process/src/bloom/bloom.wgsl` `downsample_first`; `downsampling_pipeline.rs` (`OPENHL_BLOOM_STOCK_FLOOR` def) |
| `OPENHL_EMISSIVE_ADAPT` | client | `all` (was `dungeons`) | `dungeons`: the Overland's display-referred emissives keep factor 1 (RC41-RC45); `0`: off everywhere. | `crates/client/src/render/emissive_adapt.rs` `parse_scope`, `adapt` |
| `OPENHL_OWN_FOG_EXCLUDE` | client | on | `0`: the own-colour height fog (forest teal) starts at the camera even inside the froxel box's reach (RC44/RC45). | `crates/client/src/render/ppv/heightfog.rs` `exclude_enabled`, `exclude_distance`, `excluded_falloff`, `distance_fog_from` |
| `OPENHL_HL_PROBES_PAD` | client | off | `1`: each HL probe volume's atlas gets one padding cell per side (edge light, inside-mask alpha 0) and its box grows by that cell: sampling unchanged inside, influence fades out half a cell past the box. | `crates/client/src/render/probes.rs` `probe_pad`, `padded_half`, `volume_falloff`, `build_atlas_padded` |
| `OPENHL_OVERLAND_BISECT` | client | off | Dev. `1` / `night`: after every Overland teleport at night, 6 s steps with the auto exposure on (baseline, bloom off, bloom without the low-frequency boost, fog box, own-colour fog, probes / env / ambient, grain, bloom + fogs, baseline), each logged (meter, histogram) and shot to `OPENHL_CAPTURE_DIR`. `day`: by day (sun / moon, probes, env map, local lights with names, mood cards, cards alone). `all`: both. `OPENHL_OVERLAND_BISECT_DELAY_S` (default 12), `OPENHL_OVERLAND_BISECT_LAST=<n>`. | `crates/client/src/render/bisect.rs` |
| `OPENHL_GODRAY_DEBUG` | client | off | Dev. `1`: godray cards draw as flat additive magenta over their whole stretched quad. | `crates/client/src/render/fogcards.rs` `FLAG_DEBUG`; `fogcards.wgsl` |

## Added with HL's ambient particle volumes and ground-fog dials (2026-10-16, no protocol change)

HL's `BP_VFX_Trigger_Volume_C` actors (980 placements in 112 umaps; 223 in the Forbidden Forest's `HN_A*_VFX`
tiles; 985 system entries in our exported tiers: 938 Niagara, 47 Cascade) are now exported into `vfx.json`
(layer version 3, `k: "volume"`; the bump rewrites only that file per tier on its next request, the tier is not
rebuilt) and played by `world::levelfx`. Behaviour read from the cooked graphs (`BP_VFX_Trigger_Volume`,
`BP_VFX_Container`): on begin-overlap of the player (or at BeginPlay when already inside) a container is
attached to the player; it adds one component per `Niagara System` entry (`User.SpriteSizeMultiplier`,
`User.controlByWeather` = `Use weather system`, `User.Spawnrate` when `Use Spawnrate`, `User.ParticleColor`
when `Use ParticleColor`) and per Cascade `Particle Systems` entry; every 0.3 s it moves to player location +
velocity x `Offset Amount`; on end-overlap it detaches and deactivates the systems, which finish their
particles where they are. Systems: `VFX_NS_AMB_Pollen` 162, `_Flies_Small` 108, `_Pollen_Dandelion` 92,
`_Butterflies_Mix` 83, `_Dragonflies` 76, `_Bees` 75, `_Kickup_Pollen` 68, `_Dust` 65,
`_Flies_Small_Attractors` 51, `_Butterflies_Red` 42, `_GroundSand` 42, `_Flies_Large` 29, `_Leaves` 19, and
smaller counts. The `AudioEvents` (`Amb3D_VFX_{Bees,Dragonflies,Flies}_Play`) are exported (`au`) but not
posted yet. `BP_OL_VFX_TriggerWFX_Volume_C` (7, one Herbology dungeon level) is counted, not played.

Ground fog: HL's own gate is `max(Base Fog Density, weather SurfaceFogIntensity, Surface Fog IntensityTOD)`,
and `C_SurfaceFogIntensity` (`D_EnvironmentalGlobals_Vars`, x = NormalizedTime, clamped 0..1) is 0.9 at 00:00,
1.0 from 02:00 to 07:00, 0.1 at 08:48, **0 from 10:00 to 19:00**, 0.5 at 21:00. "0 after 10:00" is HL's
behaviour, so it is unchanged; by day only boxes with a `Base Fog Density` (HN_AV `BP_GroundFog_C_0`: 0.6) or a
misty/rainy weather term draw. The new dials default to HL.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_AMB_VOLUMES` | both (export + client) | on | `0`: the exporter leaves the trigger volumes out of `vfx.json` (a layer written that way stays so until the next version bump) and the client never starts them. | `crates/hlassets/src/decode/level.rs` `vfx_volumes_enabled`, `gather_vfx_volume`; `crates/client/src/world/levelfx.rs` `drive_volumes` |
| `OPENHL_AMB_VOLUMES_MAX` | client | 4 | Volumes active at once (nearest box centre first). HL has no cap; volumes overlap by design (e.g. Pollen + Kickup_Pollen). | `crates/client/src/world/levelfx.rs` `VOLUMES_MAX` |
| `OPENHL_AMB_VOLUMES_LOG` | client | off | `1`: logs every volume entered (its systems) and left. | `crates/client/src/world/levelfx.rs` `drive_volumes` |
| `OPENHL_GROUNDFOG_GAIN` | client | 1 | Scales every drawn ground-fog box's density (a linear factor on the shader's gate). A 0 gate stays 0. | `crates/client/src/render/groundfog.rs` `gain` |
| `OPENHL_GROUNDFOG_DISTANCE_M` | client | HL's `VolumetricFogDistance` | The reach (m) a box must start within to be drawn. | `crates/client/src/render/groundfog.rs` `distance_override_m` |
| `OPENHL_GROUNDFOG_MAX` | client | 4 | Ground-fog boxes drawn at once (0..16); each is its own raymarch pass. | `crates/client/src/render/groundfog.rs` `max_visible` |

| `OPENHL_NPC_ENV_GLOBALS` | client | on | `0`: HL's `NPC_EnvironmentalGlobals` Niagara collection is not fed. On: `DayNightLerp` = `Day` = the day rig weight (1 = day), `Night`, `Season` / `SeasonSmooth` (Fall 1, Winter 2, Spring 3, Summer 4), `SeasonIs<X>`, `PlayerPosition`, `PlayerSpeed`, `CameraPosition`. The ambient systems' `VFX_NMS_Weather_Spawn` module (on when a volume sets `Use weather system` = `User.controlByWeather`) scales spawning by `clamp(DayNightLerp) x (1 - storm ramp of NP_Weather_Surface.StormIntensity)` and stops butterflies / pollen in Winter; `StormIntensity` already comes from the live weather (`weather.rs`). | `crates/client/src/world/levelfx.rs` `environment_globals`, `feed_environment_globals` |
| `OPENHL_LEVEL_VFX_AB_VOLUMES` | client (dev) | off | `1`: the `OPENHL_LEVEL_VFX_AB` phases switch only the ambient volumes (placed effects keep playing), to measure the volumes alone. | `crates/client/src/world/levelfx.rs` `ab_volumes_only` |
| `OPENHL_LEVEL_VFX_AB_PHASES` | client (dev) | unlimited | With `OPENHL_LEVEL_VFX_AB=<s>`: end the A/B after n phases with playback on, so later `level --views` shots see the effects. | `crates/client/src/world/levelfx.rs` `ab_test` |

The existing `OPENHL_LEVEL_VFX=0` also turns the volumes off, and `OPENHL_LEVEL_VFX_AB=<s>` switches them with
the rest of the layer. `OPENHL_LEVEL_SPELLVFX=1` (HL's Niagara runtime in `openhl level --world`) had rotted: it
panicked at startup on the missing avatar materials (`spellvfx::skinfx::draw` / `prewarm_refraction`, now
skipped when absent) and the unregistered `SfxStop` message (`spellvfx::lifetime::stage_runs`, now registered by
the inspector). Without it, inspector runs play no level VFX at all ("HL effect entities 0").

Two Niagara runtime fixes came with the volumes (`crates/hlassets/src/niagara`, no escape: they are HL
semantics). (1) Parameter-collection values (`set_npc`) now reach the VectorVM's and the GPU emitters' external
constants, not only the instance data set; before, a weather-controlled system read the cooked 0 and never
spawned (`VFX_NS_AMB_Butterflies_Red` 0 particles). (2) User parameter names resolve case-insensitively as UE's
`FName` does (`VFX_NS_AMB_Bees` reads `User.Spawnrate` from its `User.spawnRate`, and `BP_VFX_Container` sets
`User.Spawnrate`): Bees went from 0 to 78 particles in the CPU probe. `OPENHL_AMB_VOLUMES_LOG=1` also logs each
active volume system's live particles per emitter every 2 s.

## Added with the cold-shader loading fix (RC44, 2026-10-16, no protocol change)

RC43's first launch on the owner's PC (research/night-black.md) was not night and not a lighting change:
`irradiance_volume.wgsl` is in every PBR fragment shader, so the probe-priority repack made every
`pbr_*_mesh_pipeline` variant a driver-cache miss (~460 pipelines, 0.5-15.7 s each, ~190 s after placement).
The loading screen's pipelines gate gave up on its fixed 90 s clock and revealed the world camera's clear
colour (no PBR and no auto-exposure pipeline yet) for about a minute. Now the pipelines gate gives up only
once compiling has stalled, the stage line reads "Preparing shaders (N left)", and a new last gate, **drawn**,
keeps the screen up (past the 180 s hard timeout, which still ends gates 1-8) until an auto-exposure
readback taken after the other gates held shows a drawn world: lit, non-flat pixels, or nothing left
compiling. It covers the initial spawn on both the standalone and the launcher loading screens; the
transit's drawable gate (`OPENHL_TRANSIT_WAIT_DRAWABLE`) is the same idea for world swaps. The persistent
pipeline cache asked for as a follow-up already exists (render-139, `OPENHL_PIPELINE_CACHE`): a
`VkPipelineCache` at `%LOCALAPPDATA%\OpenHL\cache\gpu\wgpu_pipeline_cache_vulkan_<vendor>_<device>.bin`,
whose header wgpu checks (driver, adapter, wgpu version) with `fallback: true`, so a stale or corrupt file
starts empty. It cannot help a shader edit like RC43's, because new SPIR-V never hits it.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_PIPELINE_GATE_STALL` | client | on | `0`: the pipelines gate gives up at its fixed time after placement (30 s warm, `OPENHL_COLD_PIPELINE_WAIT_S` / 90 s cold), progress or not, as RC35-RC43. On: past that time it gives up only after the waiting count has not dropped and no new slow compile (`openhl_pipelines::SLOW`) has landed for the stall window. | `crates/client/src/loadscreen.rs` `pipelines_stall_s`, `track` |
| `OPENHL_PIPELINE_STALL_S` | client | 15 | The stall window, in seconds. | `crates/client/src/loadscreen.rs` `PIPELINES_STALL_S` |
| `OPENHL_LOADSCREEN_WAIT_DRAWN` | client | on | `0`: no drawn gate. The screen reveals when gates 1-8 hold or at the 180 s hard timeout, as before, even if the world camera has not drawn yet. | `crates/client/src/loadscreen.rs` `drawn_cap_s`, `drawn_readbacks` |
| `OPENHL_LOADSCREEN_DRAWN_CAP_S` | client | 90 | How long, in seconds, the drawn gate waits after gates 1-8 held (or the hard timeout passed) before it reveals anyway, with a WARN. While it waits, exposure readbacks run every 3 frames. | `crates/client/src/loadscreen.rs` `DRAWN_CAP_S` |

## Added with the forest-mood atmosphere pass (2026-10-16, no protocol change)

The owner's Forbidden Forest "has no special effects whatsoever by day" (shot at Bevy (-96.78, -46.52,
-741.00), `scratch\research\forest-mood.md`). By HL's own data that spot is 113 m outside the forest
volumes' brush, past their 50 m `BlendRadius`: the 4500 K grade, blue `SceneColorTint`, vignette 0.7,
bloom 1.2, grain 0.1 and the teal own-colour fog all start at z -800 and are full at -850, and the
pseudo sun at -914; between the arch (z -557) and -800 HL itself shows the plain Overland stack. What
was missing on our side was the atmosphere layer around that: (1) UE 4.27's volumetric fog was a 60 m
box (30 m radius, uniform steps, dark beyond the sun's cascades, Bevy's bounding-radius self-shadowing),
where HL runs a 500 m froxel grid (`VolumetricFogDistance` 50 000 cm, HL's own default read from the
GlobalLightRig DLL in RC33) with UE's exponential slice distribution and "treat as unshadowed if the voxel
is outside of the shadow map" (kit `ForwardShadowingCommon.ush`); (2) `GrainIntensity` / `GrainJitter`
were parsed and blended but never rendered; (3) the research plan's forest edge ramp was never added;
(4) `BlendableGlobalLightingVolume_ForestClouds` (`CloudShadowMinMax` (0, 0), priority 99 999) was
dropped at extraction for an unknown struct default. HL values used: `Fog.Volumetric.VolumetricFogDistance`
500 m, `VolumetricFogScatteringDistribution` 0.2, `VolumetricFogAlbedo` white, `FogDensity` 0.015 /
`FogHeightFalloff` 0.01 / `FogInscatteringColor` (0.1208, 0.1495, 0.1552) for the forest,
`r.VolumetricFog.DepthDistributionScale` 32 and 128 slices (UE 4.27), the kit tonemapper's grain
(`frac(sin(uv.x + uv.y·543.31)·493013)`, `LinearColor *= Grain·Intensity + 1 − 0.5·Intensity`, half-texel
jitter), the FF PPV's grain 0.1 / jitter 1 and the spider bowl's 0.2, HL's `MaterialSetupCS` noise
(`lerp(NoiseMin, NoiseMax, smoothstep(StepMin, StepMax, GradientNoise3D((P − offset) / Tiling)·0.5 + 0.5))`,
only the rooms that set `NoiseMinFactor` and `NoiseTilingSize`: Sealed Door 0.3-0.7 / 150 cm, Potions
0 / 200 cm), `WLightScatteringCS`'s `HeightFogDirectionalInscattering × HenyeyGreenstein` (the
Potions / Sanctum colours; the Overland sets none). Outdoors the box adds in-scatter only: the atmosphere
medium (and in the forest the own-colour height fog) already carry the same fog's extinction, so nothing
is hazed twice; indoors the box owns it as before. Inferred, not read from HL [I]: `CloudShadowMinMax`'s
struct default (0, 0) (a zero-filled `FVector2D`; the only volume overriding it at the default is
`ForestClouds`), `NoiseMaxFactor` 1 and StepMin/StepMax 0..1, the noise function class (a hash-based
Perlin for UE's texture-based `GradientNoise3D_TEX`), `VolumetricInscatteringContribution.y` 1. The one
stylised number is the edge ramp's 250 m (`OPENHL_FOREST_EDGE_RAMP_M=0` = HL parity). `SkyDesaturation`
/ `SkyLuminanceFactor` stay unapplied (struct defaults unknown). Medium and lower presets keep no
volumetric fog (`OPENHL_VOLFOG_MEDIUM=1` opts Medium in at 24 steps, no jitter).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_FOREST_EDGE_RAMP_M` | client | 250 | Metres over which the three `HN_Regional_Lighting` forest volumes (`…Forbiden_Forest_DAy` PPV, `…ForbiddenForest` and `…PseudoLight` global-lighting volumes, plus `ForestClouds`) blend in outside their brush: `BlendRadius = max(HL, this)`. `0` = HL's own 50 / 15 m radii (nothing at the owner's spot). The data on disk is untouched; applied on load. Stylised. | `crates/client/src/render/ppv.rs` `forest_edge_ramp_m`, `apply_forest_edge_ramp`, `load_cached`; `ppv/areafog.rs` `load_cached` |
| `OPENHL_FILM_GRAIN` | client | 1 | `0`: no film grain. `<x>`: scales HL's `GrainIntensity` (FF 0.1, spider 0.2) by x; `GrainJitter` is on whenever the intensity is. UE's tonemapper grain in the vendored effect stack, after exposure and vignette, before the LUT. | `crates/client/src/render/postfx.rs` `apply_postfx`; `render/tonemap.rs` `Grain`; `vendor/bevy_post_process/src/effect_stack/film_grain.{rs,wgsl}` |
| `OPENHL_VOLFOG_LEGACY_BOX` | client | off | `1`: the RC32-RC43 fog box (60 × 30 × 60 m at most, uniform steps, the sun dark outside its cascades, Bevy's light self-shadowing, extinction also outdoors). | `crates/client/src/render/volfog.rs` `legacy_box`, `hl_box`, `box_half_m` |
| `OPENHL_VOLFOG_REACH_M` | client | HL's `VolumetricFogDistance` (500 m) | Caps the box's reach below HL's distance (a room's shorter value still wins). | `volfog.rs` `reach_cap_m` |
| `OPENHL_VOLFOG_DEPTH_SCALE` | client | 32 | UE's `r.VolumetricFog.DepthDistributionScale` for the march (`slice = log2(z·B + O)·S`, 128 slices spread over the step count; the first steps metres apart, the last tens of metres). `0` = uniform steps. | `volfog.rs` `depth_scale`, `ue_slice_depth`; `vendor/bevy_pbr/src/volumetric_fog/volumetric_fog.wgsl` `openhl_ue_depth`, `openhl_segment` |
| `OPENHL_VOLFOG_FLOOR_M` | client | 60 | With the UE distribution the slices are spread over each pixel's ray to the scene, floored at this many metres and capped at the hull, so a room's wall at 20 m keeps every step inside the room (run 3's Great Hall had ~8 of 32 steps inside with the 500 m spread; UE's 128 slices resolve that). `0` = each pixel's ray alone. **Not verified on the GPU** (the three runs were spent); `cargo test -p client shadercheck` covers the shader. | `volfog.rs` `march_floor_m`; shader `openhl_segment` |
| `OPENHL_VOLFOG_EXTINCTION` | client | off | `1`: outdoors the box also extinguishes the background (stock Bevy): the atmosphere medium's and the own-colour fog's extinction then apply on top of it. Default: in-scatter only outdoors, full indoors. | `volfog.rs` `outdoor_extinction`, `ue_froxel_terms`; shader `openhl_march.y` |
| `OPENHL_VOLFOG_SUN_OUTSIDE` | client | on | `0`: a march sample beyond the sun's shadow cascades (60 m on High) is dark, as stock Bevy. On: lit, as UE (the far fog reads sun-lit haze; a pseudo sun is still skipped). | `volfog.rs` `sun_outside_lit`; shader `openhl_sun_outside_lit` |
| `OPENHL_VOLFOG_SELF_SHADOW` | client | off | `1`: Bevy's `exp(−σ · bounding radius)` dimming of the light reaching a sample (stock). Off: none, as UE's froxel fog (with a 500 m box the stock term dimmed every shaft by ~35 %). | `volfog.rs` `light_self_shadow`; shader `openhl_self_shadow` |
| `OPENHL_VOLFOG_STEPS` | client | 32 High / 48 Ultra | March step count per camera. | `volfog.rs` `cameras`, `step_count` |
| `OPENHL_VOLFOG_MEDIUM` | client | off | `1`: the Medium preset (SMAA, no TAA) runs the fog box at 24 steps without jitter (banding, no temporal smoothing). Off: Medium and below have no volumetric fog, as before. | `volfog.rs` `cameras`, `medium_fog` |
| `OPENHL_OVERLAND_VOLFOG` | client | on | `0`: the outdoor box runs only where a regional volume takes the fog's colour off the sky (the forest), as RC32-RC43. On: the whole Overland gets HL's froxel fog (sun shafts and depth haze with the Overland's own `FogDensity`; in-scatter only, see `OPENHL_VOLFOG_EXTINCTION`). | `volfog.rs` `overland_fog`, `follow` |
| `OPENHL_AREA_CLOUD_SHADOW` | client | on | `0`: the volumes' `Dir.Advanced.CloudShadowMinMax` is read but not applied. On: the sun's cloud light function follows the blend; inside `ForestClouds` (0, 0) the sun falls to 0.02 of the weather's lit value on surfaces and in the fog (HL's volume; the forest's sun is pseudo anyway). | `ppv/areafog.rs` `area_cloud_shadow`, `cloud_sun_ratio`, `update_area_lighting` |

The global-lighting extraction is v5 (`globallighting.json` re-extracts on the next launch, or
`openhl assets ppvolumes` now). What re-extracting showed: the ForestClouds volume was not dropped for a
missing struct default but because `CloudShadowMinMax` is an `FVector2D` the converter did not read
(`ppv.rs` `val`); it serializes **(0, 0) for the sun and the moon** (so does the viaduct entrance; HN_AM
sets (1, 1), the overcast blendable (0.05, 0.7)), and its box runs from Bevy z −860 south through the
forest (UE centre (360803, −565104, −87984), half (31410, 35877, 5146)) with HL's 100 m blend: in HL the
forest proper has no direct sun or moon on surfaces even before the pseudo-sun box at −914, and the sun's
light function is 0 in its volumetric fog. The edge ramp widens this volume too, so with the 250 m default
the direct sun fades from z −610 (0.49 of the weather's at the owner's spot) instead of from −760. The
struct defaults added for `CloudShadowMinMax` (0, 0) and `NoiseMaxFactor` 1 are fallbacks no volume of
build 20773316 relies on. Keys moved from pending to applied: `DirectionalInscatteringColor` / `Intensity`,
`VolumetricNoise.NoiseMinFactor` / `NoiseMaxFactor` / `NoiseTilingSize` / `AddWindVelocity`,
`Dir.Advanced.CloudShadowMinMax`, `Dir2.Advanced.CloudShadowMinMax` (the moon; `OPENHL_AREA_CLOUD_SHADOW=0`
covers both).

## Added with the RC42 dungeon-dark and castle-cast fixes (2026-10-16, no protocol change)

Two render-154 leftovers, both found by analysis against HL's own data and chain (research/dungeons.md
Round 7). **Dungeons (Cairn_8 black, Azkaban near-black, every cave ~2 stops under HL):** a separate
world's exposure ran on the Overland look's bias curve (`C_UberExposure_CompensationCurve_DayNight_Overland`,
the `HlLook` fallback in `apply_postfx`) whenever the dungeon's own volumes named none, which is every
dungeon but Cav_03. At the caves' metered EV100 -0.5..-2 that curve's night end is -2.0..-2.2 stops, on
top of the dungeon volume's own `AutoExposureBias` (-2 / -2.2), so the brightest fifth of a cave frame
displayed at 0.18 x 2^-4.3 (~25/255) and the median at 1-3/255. HL applies no curve in those worlds: the
Overland's unbounded exposure-retarget volume lives in the Overland level, a dungeon is its own world, and
a blend that sets no curve leaves UE's `ExposureCompensationCurve` at 1 (kit
`PostProcessEyeAdaptation.usf:247`). The fallback in a separate world's look is now a flat curve; the
Min/MaxBrightness clamp fold and the volume's bias are unchanged, and a dungeon volume that names a curve
(Cav_03: `C_DungeonExposure_Curve`) keeps it. What remains dark is HL's design: at Cairn_8's start HL's own
probe grid holds L0 0.01 (walls at EV100 ~ -8) and the nearest lit torch is 2.4 cd at 6 m; the 8 cd
`BP_Torch_Cairn` fixtures around the spot are the unlit variants (intensity 0 in the level).
**Castle corridor yellow after a Room of Requirement exit:** the return restores the Overland's GI state
0.1 s after the swap, before the castle's tiers are back (`initial set ready ... 0 tiers`), and the collider
count change made a local refresh due at once (`GI refresh ... in 0.17-0.24 s`): the corridor's voxels were
re-baked with no floor or walls, their down-facing rays took the sky model's "distant sunlit ground"
(`gi::sky_radiance`, d.y < 0: sunlit stone), and later refreshes keep voxels they find inside geometry on
that bake (`fill_invalid`). Walls, door and player lit yellow from below at ~300 nits (meter EV100 10.7).
Refreshes now wait for the transit to reveal (the drawable gate guarantees the destination's tiers and
colliders); the refresh log line carries the collider count at its start and the share of rays that hit
nothing. With that in, the post-exit frame matched the fresh `/tp` to the same spot (dcurve run 1: mean RGB
75/63/19 against 92/74/24, both yellow, both with `sun x1.00 pseudo` active, run 2 the same), so what
remained was common to both, and dcurve run 3 with `OPENHL_GI=0` gave the same frame again: not the GI.
HL's own probe data at the spot has the answer: the corridor sits in `SUB_AstronomyTower_LIGHTING`'s
priority-12 grid (L0 0.55 by day: walls EV100 -2) and inside its priority-6 grid for the open tower (L0
553-1561, sunlit) and the HN_BB tile (priority 0, L0 2234); `probes::hl_intensity` clamped priorities to 0..6
for the packed marker, so 12 tied with 6 and the corridor averaged 50/50 with a ~1000x brighter grid
(walls ~300 nits, meter EV100 10.8). HL composites by priority. Priorities now pack to 31 (see the table);
the GI additionally bakes no sun inside HL's pseudo-sun rooms (a hardening found on the way, GI cache v3).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_DUNGEON_LOOK_CURVE` | client | off | `1`: a separate world whose own post-process volumes name no `AutoExposureBiasCurve` takes the Overland look's curve, as RC40-RC42 (about -2.1 stops in the caves). Off: a flat curve there, as UE. | `crates/client/src/render/postfx.rs` `curve_keys`, `dungeon_look_curve` |
| `OPENHL_GI_REFRESH_IN_TRANSIT` | client | off | `1`: local GI refreshes may run while a transit is in progress (a teleport, Floo, or the return from a separate world), as before; the return's first refresh then bakes against the half-loaded castle. | `crates/client/src/render/gi.rs` `refresh_step`, `refresh_blocked_by_transit` |
| `OPENHL_GI_PSEUDO_SUN` | client | on | `0`: GI voxels inside HL's IndoorsOnly pseudo-sun volumes bake the sun through the openings, as before. (Hardening: dcurve run 3 with `OPENHL_GI=0` gave the same castle frame, so the GI was not the corridor's yellow.) | `crates/client/src/render/gi.rs` `PseudoSunBoxes`, `voxel` |
| `OPENHL_HL_PROBES_PRIO_MAX` | client | 31 | `6`: HL probe-volume priorities clamp to 0..6 in the packed marker, as RC22-RC42, so every priority above 6 ties with 6. The corridor's own cause: at the Room of Requirement door HL's priority-12 grid (L0 0.55, walls EV100 -2) tied with the open tower's sunlit priority-6 grid (L0 553-1561) and the corridor averaged in a ~1000x brighter grid (~10 stops; the same frame with GI off). Priorities now pack as 0..31 (dark adds 32, a mask 64) and the shader's weight exponent saturates at 12. **Not verified on the GPU** (the three runs were spent); `cargo test -p client shadercheck probes` covers the shader and the packing. | `crates/client/src/render/probes.rs` `hl_intensity`, `prio_max`; `vendor/bevy_pbr/src/light_probe/irradiance_volume.wgsl` |

## Added with the grass mesh pool (2026-10-16, no protocol change)

Landscape grass rebuilt a cell (near cells re-bake their per-instance LODs every 2.5-4.5 m of travel)
by making new `Mesh` assets and new cell entities. Running across grass or fighting in it, that was
17-48 new meshes and 3-18 MiB a frame through the render world's mesh allocator: free, allocate, and
Bevy's per-attribute strided interleave written straight into write-combined staging memory. It cost
8-13 ms of PrepareAssets ("mesh alloc+upload" under `OPENHL_PREPARE_SPLIT=1`; perf41 `spritebuf\r3on`).
Now cell meshes are sized in capacity classes (a quarter octave; unused indices are 0, so the tail is
degenerate triangles). A rebuild that fits keeps its entity and mesh: the worker interleaves the
vertices as Bevy would, and the render world copies them over the mesh's slab range in one sequential
write after PrepareAssets. A rebuild that doesn't fit takes a mesh from a free list (meshes that cells
dropped, up to 64 MiB) or makes a new one. The vertices are the old path's exactly (same placement,
density, LOD, crossfade tags, wind data, packing); only where they are stored changed. The
`grass pool:` log line (every 10 s) counts in-place rewrites, free-list reuses and new meshes, and the
render-world write time and MiB per frame. Measured with the perf41 driver plus a 58 s sprint
traversal (`scratch\grasspool\a_on` vs `b_off`, same binary): "mesh alloc+upload" fell from 4.39 to
0.58 ms in traversal and from 5.85 to 0.44 ms in combat. The in-place writes add 0.7-0.8 ms per frame
on average, with a worst 10 s window of 2.5 ms at 7.3 MiB per frame. Combat frame mean went from 35.0
to 24.3 ms.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_GRASS_POOL` | client | on | `0`: a new `Mesh` asset and entity per cell rebuild, as before. | `crates/client/src/terrain/grass.rs` `poll_cells`, `build_cell`, `write_grass_meshes` |

## Added with the dungeon probe lighting (2026-10-16, no protocol change)

Azkaban (and the other separate worlds) arrived near-black: HL's dungeons have no Lightmass bake; their
indirect light is the WB light-probe grids in each level's `_BuiltData` (Azkaban: 2 volumes,
8,000 + 69,120 probes, single key, no sky occlusion; `scratch\research\azkaban-dark.md`). We never
loaded them: the probe extraction scanned the Overland's levels only, the registry reader refused a
registry holding light-component build data (the stationary lights' shadow depth maps that precede the
probe block), and every irradiance volume was hidden in a separate world. The extraction
(`probes.json` `DATA_VERSION` 4, re-extracted once in the background) now also reads every separate
world's levels, skipping their light build data, and tags each volume with its world. A dungeon's own
volumes are used only in that dungeon (and stay shown there); the Overland's only in the Overland.
They are used as HL does: baked bounce only, with no sky term or hemisphere floor (a separate world has no
sky light; the Room of Requirement's volumes carry sky occlusion and otherwise took the Overland's day sky,
+7 stops of scene light) and no added fill. The Overland's levels are read exactly as before (same
2,244 volumes). Measured (scratch\dprobes run 2): the volumes are resident in every dungeon tested, but
HL's baked bounce there is weak (atlas mean: Azkaban ~0.007, Cav_05 ~0.004, Cairn_8 ~1e-4 scene units,
against the 0.025 ambient fill it replaces where it covers), so Azkaban's arrival frame is unchanged
(p50 0-1/255). The remaining gap is exposure/grading, not probe data.

Upgrade path (v4): the new payload has its own files (`probes_v4.bin`, `probes_v4_inside.bin`), so the
previous `probes.json` + `probes.bin` keep lighting the Overland on the first launch after an update
while the new data extracts in the background (about 15 s); it is then swapped in live, keeping every
resident volume found again (no rebuild, no dark gap). The old `probes.bin` (about 1 GB) stays in the
cache; an older build still reads it.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_DUNGEON_PROBES` | client | on | `0`: a separate world's HL probe volumes are not used (they stay in `probes.json` but are never spawned), and the irradiance-volume budget ranks volumes hidden in a separate world with the rest, as before. | `crates/client/src/render/probes.rs` `scan` / `update_probes` / `budget_irradiance_volumes`, `render/reflections.rs` `parse_registry_end_with`, `render/gi.rs` `hide_overland_volumes` |

## Added with the spell VFX sprite buffers (2026-10-16, no protocol change)

Spell VFX sprite, ribbon and CPU mesh-particle batches were rebuilt as a new `Mesh` asset every frame
(one per HL material in use). In combat that was 35-43 new meshes and 9-11.5 MiB a frame through the
render world's mesh allocator, 10-14 ms of PrepareAssets (perf41 run4/run5, `OPENHL_PREPARE_SPLIT=1`
"mesh alloc+upload"), and each swapped mesh re-specialised its draw. Each batch now draws a template mesh
that never changes (one vertex per index slot, shared by capacity) with `SpellVfxPullMaterial`, whose
storage buffer (indices + vertex attribute planes, sized by powers of two) is written in place each frame
with only the bytes used, in the render world after PrepareAssets. The vertex shader (`VFX_PULL` in
`spellvfx.wgsl`) reads the same attributes the mesh carried, so the shading is unchanged. A new or
resized buffer draws through the old per-frame mesh for its first 3 frames while its bind group is
prepared, and a batch over 64 MiB draws that way too. The `spellvfx log` line reports the render-world
write time and KiB per frame.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SPELLVFX_SPRITE_BUFFERS` | client | on | `0`: a new `Mesh` per spell VFX batch per frame, as before. | `crates/client/src/spellvfx/render.rs` `sprite_buffers`, `spellvfx.wgsl` `VFX_PULL` |

## Added with the castle indoor exposure pass (2026-10-16, no protocol change)

The castle's Room of Requirement corridor and the Great Hall rendered washed white, fresh spawn or
after a swap alike: our indoor exposure policy capped the metered average at EV100 6 in rooms metering
~10 (HL has no clamp there and runs its plain curve; `scratch\research\castle-indoor-exposure.md`), the
uniform indoor fill alone sat 0.7 stop over that cap, and after any dungeon visit the GI bake's x0.2 of
the fill was lost (the look tier re-inserts the fill raw and the bake's one-shot multiply never ran
again: +2.3 stops of ambient in every castle room). The dungeons' remaining one-frame white veils came
with display-referred materials rewritten by their owners (weight 0 = factor 1) and repaired one frame
late by the adaptation pass, which was unordered against the asset-event flush.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_INDOOR_EXPOSURE` | client | off | `1` (also `on`, `true`): the RC27-RC41 indoor exposure policy (EV100 6 cap on the metered average when enclosed, 5 stops/s, centre-weighted meter). Off: HL's own volumes only, the plain curve elsewhere. Was on by default with `0` as the off switch. | `crates/client/src/render/meter.rs` `indoor_policy_from` |
| `OPENHL_INDOOR_FILL` | client | 0.01 | Fraction of the level's uniform bounce fill kept when the camera is enclosed (was 0.25 since RC32, 1 in RC31). | `crates/client/src/render/mod.rs` `INDOOR_FILL` |
| `OPENHL_AMBIENT_KEEP_STATEFUL` | client | on | `0`: the GI bake's `OPENHL_AMBIENT_KEEP` share is a one-shot multiply of `GlobalAmbientLight` / `AmbientBase` again, lost whenever the look tier respawns (every return from a separate world). On: `gi::GiAmbientKeep` (1 until a bake or cache load completes for the level, the keep from then on) is applied by `apply_sky_state`, and a level change parks the finished level's GI state (volumes, sun, refresh) under its dir and restores it with the keep when the player comes back, since no bake or cache load runs after a return from a separate world. | `crates/client/src/render/gi.rs`, `render/mod.rs` `apply_sky_state` |
| `OPENHL_EMISSIVE_ADAPT_ORDER` | client | on | `0`: the display-referred emissive adaptation pass runs unordered against `AssetEventSystems` (a material rewritten by its owner can be drawn one frame at factor 1). On: ordered after it, and rewritten fog cards are re-adapted from their `Modified` event too. | `crates/client/src/render/emissive_adapt.rs` |

## Added with the dungeon sky pass fix (2026-10-16, no protocol change)

The flat daylight frames in the separate worlds (Cav_05, the Room of Requirement) and the client's exit
from the Room (`render_sky_bind_group` "dynamic offset 6656 would overrun ... 6656 bytes") were the
vendored atmosphere's sky passes still running on a camera that had lost its atmosphere: the world swap
despawns the Overland's sky with its tier, `extract_atmosphere` removed `ExtractedAtmosphere` and the
GPU settings, but the derived per-view components (bind groups, LUT textures, uniform offsets, pipeline
id) stayed in the retained render world, nothing rebuilt them, and `render_sky` / `atmosphere_luts` /
`atmosphere_environment` never required a live atmosphere. The sky drew every frame with the last sky
frame's bind group over settings / transform buffers that were re-staged unwritten (zero-entry
writers), hence a veil over the whole screen on some frames and the cave on others; the exit's extra
view grew the view-uniform buffer past the stale bind group's copy. Now such a camera is retired
from the passes completely, the nodes skip a view without a live atmosphere, and only a sky of the
camera's kind of world drives its atmosphere.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_ATMO_RETIRE` | client | on | `0`: before. A camera that loses its `Atmosphere` / `AtmosphereSettings` keeps the derived render-world components and the sky nodes keep running on it with last sky frame's bind group (the separate worlds' flat daylight frames, the Room of Requirement exit's validation error). On: the full set is removed in `extract_atmosphere` and `render_sky`, `atmosphere_luts` and `atmosphere_environment` skip a view without `ExtractedAtmosphere` this frame (the sky env map keeps its last good integration). | `vendor/bevy_pbr/src/atmosphere/{mod,node,environment}.rs` |
| `OPENHL_DUNGEON_SKY_ANY` | client | off | `1`: before: any `SceneSky` entity drives a camera's atmosphere whichever world it is in. Off: in a separate world only a sky its own tier spawned (`SeparateWorldSky`, which needs `OPENHL_DUNGEON_SKYLIGHT_ATMOS=1`) counts, and in the Overland only the Overland's; the Overland sky outlives a world swap by a few frames. | `crates/client/src/render/mod.rs` `apply_cameras`, `crates/client/src/world/mod.rs` `spawn_tier_lights` |

## Added with the transit's drawable gate (transit agent, 2026-10-16, no protocol change)

The white-dungeon frames were worlds that had not drawn yet: a world-swap jump's gates gave up after
10 s without progress ("tiers not in: dungeon", "459 pipeline(s) still compiling") and revealed, while
a cave's one tier arrives 10-40 s in on a cold cache and each blended layers pipeline takes 12-17 s to
compile, so every undrawn pixel showed the clear colour. Now a jump that swaps worlds (a cave, Azkaban
or Room of Requirement door, the exits back to the Overland, a server move between worlds such as
`/dungeon send` or a resumed character) keeps HL's loading curtain down until the destination is
drawable: its world streaming (swap finished, the client's world the server's), the near and view sets
in, ground under the arrival, nothing compiling (Bevy's waiting pipelines plus the warm-up's own
backlog), and then 12 frames drawn that way while the transit's exposure snaps. For a separate world
the 3D camera comes on behind the curtain as soon as that world streams, so the warm-up compiles the
destination's pipelines while its tier spawns. The only give-up for those gates is a cap since the
jump started (logged as "not drawable ... revealing anyway"); other jumps and other gates are as before.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_TRANSIT_WAIT_DRAWABLE` | client | on | `0`: world-swap jumps reveal as before (each gate gives up after 10 s without progress; the pipelines gate counts Bevy's pipelines only; the camera stays off until the near / view sets are in). | `crates/client/src/transit.rs` |
| `OPENHL_TRANSIT_DRAWABLE_CAP_S` | client | 90 | Seconds after a world-swap jump starts at which its drawable gates (near, ground, view set, pipelines) give up and the curtain lifts anyway, with a warning naming what was missing. | `crates/client/src/transit.rs` |
| `OPENHL_TRANSIT_WAIT_EXPOSURE` | client | on | `0`: the drawable gate counts drawn frames only. On: it also waits until three exposure readbacks of the drawn destination (taken every 3 frames behind the curtain, vendored `bevy_post_process` `openhl_set_readback_period`, an OpenHL patch) agree within 0.5 EV in both the applied exposure and the pre-clamp meter, and none of them is a flat frame (one lit histogram bin holding 98 % of the pixels: a full-screen veil, not the scene). | `crates/client/src/transit.rs` |

## Added with the white-dungeon root cause (dungeon-render, 2026-10-16, no protocol change)

Separate worlds (the caves, Azkaban, the Room of Requirement) rendered uniformly white or black:
not an exposure error (every stage of the photometric chain matches UE 4.27 to within a stop;
`scratch\research\dungeons.md`) but a non-finite HDR texel. The view target is Rgba16Float, so a lit
sum above 65504 is stored as +Inf; one such texel turns Bevy's TAA history NaN for good (the 3x3
variance clip returns a NaN history unchanged, `mix(NaN, ..)` never recovers) and bloom's mip chain
adds it to every pixel. UE keeps its scene colour in the half range (`ClampToHalfFloatRange`) and its
TAA tolerates NaN. The lit output of every PBR / layers material, the fog cards, the spell VFX and
bloom's first downsample are now kept finite and inside the half range, and every world change snaps
the exposure and resets TAA's history (UE drops both on a level load).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_HDR_CLAMP` | client | on | `0`: the lit sum of every PBR material is written unclamped to the HDR target again (vendored `bevy_pbr` `pbr_functions.wgsl` `openhl_finite_hdr`, `mesh.rs` def `OPENHL_HDR_UNCLAMPED`). | `vendor/bevy_pbr/src/render/mesh.rs` |
| `OPENHL_BLOOM_GUARD` | client | on | `0`: bloom's first downsample reads the raw frame taps (vendored `bevy_post_process` `bloom.wgsl` `openhl_finite_tap`). | `vendor/bevy_post_process/src/bloom/downsampling_pipeline.rs` |
| `OPENHL_WORLD_CHANGE_SNAP` | client | on | `0`: a world change outside the curtain transit (the Room of Requirement's exit, a server move) neither snaps the exposure nor resets TAA's history. | `crates/client/src/render/postfx.rs` |
| `OPENHL_DUNGEON_INDOORS` | client | on | `0`: a separate world's `dungeon` regions do not count as interiors for the cover test (the Room of Requirement metered as "outdoors (no area data)": weather, wind bed and exposure policy read the Overland's state). | `crates/client/src/render/rainocc.rs` |

## Added with the Room of Requirement pass (2026-10-16, protocol `0x4f484c5f4d330029`)

The Room of Requirement (HL's `Sanctuary` world) is a plain shared room: one instance for everyone,
like every separate world, entered at the castle's 7th-floor wall (`DungeonEntrances` row
`Sanctuary`, the prompt reads "Enter Room of Requirement") through the usual dungeon transit. The
way out is HL's own: `BP_LevelChange_Hogwarts` at the room's door (`BP_Sanc_DoorofRequirement`),
read from the install on both sides; leaving puts you back where you entered at the castle wall. It
loads the Study hub only: the four Vivarium landscapes (`Biome_Swamp/Coastal/Forest/Grassland`,
2.5–3.5 km away, reached only by HL's portals) were loaded by mistake before (the skip list named
folders that don't exist). No chests or loot, no danger-band advice and no Contested galleon drop
there; nothing is conjured or built, and its stations stay inert. The protocol bump is for the
exit: an older client would show the way out where the server refuses it.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_ROOM_OF_REQUIREMENT` | both | on | `0`: the Room of Requirement is an ordinary dungeon world again, as before: its exit is the nearest door object (none there, so the stand-in in front of the arrival), its chests open with loot, the danger-band advice and Contested drop apply, and every Vivarium is loaded with the Study hub. Set it on both sides (the world's content and its exit must match). | `crates/client/src/dungeons/data.rs`, `crates/client/src/dungeons/markers.rs`, `crates/server/src/dungeons.rs`, `crates/server/src/dungeon_world.rs`, `crates/hlassets/src/worldindex.rs` |

## Added by the world-motion pass (2026-10-16, no protocol change)

The Great Hall's 16 house banners (`BP_Banner_C`) are drawn: the Blueprint sets their mesh to the
House Cup leader's at run time, so the level held none. They show the server's `HouseStandings`
leader (else the last winner, else Gryffindor, the Blueprint's default) and sway in HL's cloth wind.
HL's trees and shrubs sway: the wind set `MM_Foliage_Master` leaves share with their bark masters
(`Object Height`, `Sway Speed`, `Sway_Exponent`, `Max Wind Speed`) gives one whole-plant bend about
the pivot, with `Flutter Max` on the leaves; weather gusts scale it like the other wind kinds. Exporter
`MAGIC_VERSION` 7 redoes the magic tiers only (the Great Hall and the Quidditch pitch among them).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_BANNERS` | export + client | on | `0`: the banners aren't exported as their own family (as before: a `vfx` object with no mesh), and the client hides any it finds. | `crates/hlassets/src/export/objects.rs`, `crates/client/src/objects/magic.rs` |
| `OPENHL_TREE_WIND` | client | on | `0`: tree and shrub materials get the objects layer's old wind kinds again (leaves a tiny flutter, bark none), and the layers twins of bark materials don't take wind. | `crates/client/src/objects/wind.rs`, `objects/wind_lib.wgsl`, `hlmaterial/layers_wind.wgsl`, `hlmaterial/layers.rs`, `hlmaterial.rs` |
| `OPENHL_DECAL_BASIC` | client | on | `0`: `MM_DecalBasic` decals (the accidental-magic blast, the world events' picnic blanket) aren't drawn, as before. | `crates/client/src/hlmaterial.rs` |
| `OPENHL_SK_LOD_TOLERANT` | export | on | `0`: a skeletal mesh whose later LOD can't be parsed fails as a whole again (HL's `SK_AeromancerBroom`, `SK_MoonTrimmerBroom` and, by their shared rig, `SK_FlyingClassBroom_03` weren't exported). | `crates/hlassets/src/decode/skeletalmesh.rs` |

Log only (no escape): the material log no longer lists HL's tree wind parameters or
`RefractionDepthBias` (every material carries it; nothing here refracts) as unmapped.

## Added with the dungeon interactions pass (2026-10-16, protocol `0x4f484c5f4d330028`)

No new wire type; the bump is because a client now relies on the server's mover states (HL's raised
floors start lowered until the server says they rise). Spells now react with a dungeon's own props
(`server::worldfx` loads each built instance's `objects.json`; every hit, ray and blast stays in its
caster's world; state replicates in the dungeon's room; a dungeon reset restores them). Solved puzzles
move things: HL's `BP_ControlledObjects` (Cairn pillars rise, false walls sink), `BP_RaiseActors`
(Sanctum / Restricted Section floors rise when their magic switch is struck) and the goblin mines'
`BP_GM_PullPlatform` (Accio a ring: the platform travels to the dock on your side). Their colliders
are kinematic on both sides, so a rider is carried (`shared::movers`; exporter `MOVER_VERSION` 1 redoes
the goblin-mine tiers only). `NeedsKey` padlocks open for a player holding the lock's HL key item
(`shared::locks::KEY_ITEMS`; admins grant one with `/give`). Merlin Trials gain HL's Stupefy-target,
Confringo-target and brazier trials (every piece struck / lit → solved, announced nearby).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_DUNGEON_WORLDFX` | server | on | `0`: dungeon props aren't loaded; spells inside a dungeon reach no barrels, crates, vessels or throwables (Reparo / Evanesco / Wingardium find nothing there), as before. Webs and vines are `dungeon_world`'s either way. | `crates/server/src/worldfx.rs`, `crates/server/src/utility.rs` |
| `OPENHL_DUNGEON_MOVERS` | both | on | `0`: nothing moves. The server builds no movers (raisers stand raised, switches gate doors by the nearest-door rule again) and the client draws the moving pieces as static level geometry. Set it on both sides. | `crates/shared/src/movers.rs`, `crates/server/src/dungeon_world.rs`, `crates/client/src/objects/data.rs`, `crates/client/src/dungeons/movers.rs` |
| `OPENHL_KEY_LOCKS` | both | on | `0`: `NeedsKey` padlocks never open (the server refuses and the client shows "needs a key", with no request). | `crates/shared/src/locks.rs`, `crates/server/src/locks.rs`, `crates/client/src/alohomora.rs`, `crates/client/src/objects/behave.rs` |
| `OPENHL_LOCK_KEYS` | server | empty | Extra key rows, `"<lock id prefix>=<HL ItemID>;..."` (e.g. `SUB_HoneyDukes_INT:=KeyOfAdmittance`): a player holding that item opens those `NeedsKey` locks. Configuration, not an escape. | `crates/server/src/locks.rs` |
| `OPENHL_MERLIN_TRIALS` | server | on | `0`: the Stupefy-target and Confringo-target trial pieces aren't loaded and the brazier trial isn't tracked (Lumos and pulley trials as before). | `crates/server/src/collectibles.rs` |

## Added with player social actions (2026-10-16, protocol `0x4f484c5f4d330027`)

New wire types `shared::social::{SocialRequest, Social}` (the protocol bump). Players emote (`T` menu, keys
`1`-`0`, or `/wave` `/cheer` `/clap` `/bow` `/laugh` `/salute` `/greet` `/celebrate` `/taunt` `/dance`, `/e <name>`),
sit on the nearest free seat place of HL's seated stations (`Z` or `/sit`, `/stand`; moving stands up), and other
players see their chest-open, pick-up, pulley / lever and door-push clips. All clips are HL's own (`biped.ron`
`emote_*`, `interact_*`, `sit_player_idle`). Bot steps: `emote <name>`, `sit`, `stand`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_EMOTES` | both | on | `0`: the server refuses emote requests; the client has no emote menu, sends `/wave` etc. to the server's chat as before, and plays no emotes. | `crates/server/src/social.rs`, `crates/client/src/social.rs` |
| `OPENHL_PLAYER_SIT` | both | on | `0`: players can't sit (the server refuses, `Z` / `/sit` do nothing, no bench idle hold). NPC seating is unchanged. | `crates/server/src/social.rs`, `crates/client/src/social.rs` |
| `OPENHL_INTERACT_CLIPS` | both | on | `0`: no chest / pick-up / lever clip on your own body, and no interaction or door-push clips relayed to or shown for other players (your own door push still plays, as before). | `crates/server/src/social.rs`, `crates/client/src/social.rs` |
| `OPENHL_EMOTE_MOVE_CUT` | client | on | `0`: emotes and interaction clips are not cut when the body moves (they slide along to their end). | `crates/client/src/anim/runtime.rs` |

## Added with the creatures and enemies gap pass (2026-10-16, protocol `0x4f484c5f4d330027`: no bump of its own)

No wire schema change: the new state rides in existing bytes (`CreatureState.flags` bit `CS_LURK` = 32,
`CreatureState.action` `ACTION_EMERGE` = 20) and existing strings (`Creature.kind` `graphorn` as an enemy,
`Creature.variant` picking a troll master). Pair server and client from the same tree all the same: an older
client draws a buried inferius standing until it rises and has no `emerge` / `hide` overlays.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_HOSTILE_BEASTS` | server | on | `0`: a wild adult Graphorn only stares players down (pre-pass); no `Graphorn` enemy type. On: after HL's warning stare (1.5 s within 9 m, or at once within 4.5 m) the den beast is replaced where it stands by an enemy body of the same kind, which fights with HL's `GRAP_CMBT_*` gores, red charge and red pounce. Hippogriffs and Thestrals stay passive (HL gives them no attack clips). | `crates/server/src/beasts.rs`, `crates/server/src/enemies.rs` |
| `OPENHL_TROLL_VARIANTS` | server | on | `0`: every troll is drawn with the Forest master (pre-pass). On: Armored / Armored_2 / Armored_3 / Death / Mountain / River use their own HL masters (`SK_Troll_*`); the Crate troll uses the Mountain master, as HL's `DA_Troll_Crate` does. | `crates/server/src/enemies.rs`, `assets/creatures.ron` |
| `OPENHL_INFERI_EMERGE` | server | on | `0`: inferi spawn standing (pre-pass). On: they lie buried (not drawn) until a player comes within 9 m, they are hurt, or their group is alerted, then rise with HL's `Inf_BM_Spawn_Ground_Stand_01` (6.0 s, its `SequenceLength`) before they fight. | `crates/server/src/enemies.rs` |
| `OPENHL_INFERI_SENSOR` | server | on | `0`: a buried inferius keeps a solid capsule players bump into. On: its capsule is an avian `Sensor` until it rises (no physics toggling: `RigidBodyDisabled` / `ColliderDisabled` on a same-tick spawn panicked the solver). | `crates/server/src/enemies.rs` |
| `OPENHL_LURK_TARGETS` | client | off | `1`: lock-on, auto-target and the crosshair's soft aim may pick a buried inferius or a hidden dugbog again; by default they skip `CS_LURK` creatures until revealed (creature collision proxies skip a buried inferius regardless). | `crates/shared/src/enemy.rs`, `crates/client/src/net/lockon.rs`, `crates/client/src/net/combat.rs` |
| `OPENHL_DUGBOG_HIDE` | server | on | `0`: dugbogs spawn awake and roll `Dugbog_Attack_Stealth` like any attack (pre-pass). On: they wait in HL's camouflage pose (`Dgbg_Cmbt_Hide`) and spring the stealth lunge (`Dgbg_Cmbt_Hide_Lunge_Start`, red) at a player within 5.5 m; the stealth lunge is then only used from hiding. | `crates/server/src/enemies.rs` |
| `OPENHL_WILDLIFE_ALERT` | server | on | `0`: deer and cats bolt without stopping (pre-pass). On: a player at 1.7x their flight distance makes them stop and play HL's alert (`DEER_BM_Alert`, `KNEA_BM_Alert`) first, at most once per 8 s. | `crates/server/src/wildlife.rs` |
| `OPENHL_LURK_VISUALS` | client | on | `0`: a lurking creature is drawn and posed as usual (a buried inferius stands visible; a hidden dugbog stands up). | `crates/client/src/net/creatures.rs` |

Red (unblockable) enemy attacks were already done by the enemy-AI pass before this one: spells carry
`Projectile::UNBLOCKABLE` (Protego ignores them, `combat::blocks`), melee `MeleeHit.unblockable`, and the client
draws HL's red `VFX_NS_AttackInd_Enemy_Unblock` instead of the orange `VFX_NS_AttackInd_Enemy`. Its escapes are the
enemy-AI ones (`OPENHL_ENEMY_AI=legacy`, `OPENHL_ATTACK_IND_LEGACY=1`, `OPENHL_ATTACK_IND=0`).

The owl, deer and cat anim sets gained HL's own alert, flinch (`*_RCT_Protective_Pose` / `FWOO_RCT_React`) and stun
(`*_RCT_Stunned_Into` -> `_Loop`) clips as `alert`, `hit` and `ko` overlays; data only, no switch.

## Added with the shared-world environment pass (protocol `0x4f484c5f4d330026`)

Seasons are server-owned and configurable as the `seasons.season` / `seasons.holiday` properties
([seasons](seasons.md)); the server's weather follows HL's season tables and starts each season on its
`DefaultWeather`; HL's winter heavy snow is its own replicated kind (`WeatherKind::Snow`, the protocol bump);
the client draws HL's horizon-to-zenith sky tint and high-altitude cloud layer.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SEASON_PROPS` | server | on | `0`: the `seasons.*` properties are ignored; the season comes from the UTC calendar or an admin pin only. | `crates/server/src/seasons.rs` |
| `OPENHL_WEATHER_SEASON_DEFAULT` | server | on | `0`: the rotation starts on a random roll (eased in from Clear) and a season change doesn't restart it, instead of HL's `<Season>DefaultWeather` (fall/spring Overcast_Heavy, winter/summer Overcast). | `crates/server/src/weather.rs` |
| `OPENHL_WEATHER_SNOW` | server | on | `0`: winter's `Winter_Snow_01` rolls as LightRain (overcast 0.7) instead of `Snow` (HL `WEA_Snow_01_SR`, overcast 0.947619). | `crates/shared/src/weather.rs` |
| `OPENHL_SKY_TINT` | client | on | `0`: no horizon-to-zenith tint (HL `T_SkyStmosphere_HorizonToZenith_HDR`, BC6H) on the sky. | `crates/client/src/render/skyart.rs` |
| `OPENHL_SKY_TINT_STRENGTH` | client | `1` | Multiplier (0..2) on the tint's weight, for A/B. | `crates/client/src/render/skyart.rs` |
| `OPENHL_CIRRUS` | client | on | `0`: no high-altitude cloud layer (HL `T_HA_Cirrocumulus_MSK`). Also off with `OPENHL_CLOUDS=0`. | `crates/client/src/render/skyart.rs` |

## Added in RC39 (0.1.0, protocol `0x4f484c5f4d330025`)

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_EDGE_FLOOR` | both | on | `0`: leave tnua's ground-sensor edge normals as reported (the pre-dungeon-1 stall in front of low box-edged steps, e.g. the Cairn vault doorway). | `crates/shared/src/movement.rs` |
| `OPENHL_FOOTING_CHECK` | server | on | `0`: record and use safe footings without checking them (any grounded spot, ledge lips included). | `crates/server/src/transit.rs` |
| `OPENHL_VAULT_SEALS` | both | on | `0`: vault hallways are open onto the void again. | `crates/client/src/world/colliders.rs` |
| `OPENHL_VAULTS` | gather | on | `0`: the instanced vault rooms (`vault_*` regions, world index v20) are left out of world.json, and the seals come back. | `crates/client/src/world/colliders.rs`, `crates/hlassets/src/export/world.rs` |
| `OPENHL_DRAW_HIDDEN_ACTORS` | gather | off | `1`: meshes of `bHidden` actors (vault helper cubes, hallway locators) are drawn again. | `crates/hlassets/src/decode/level.rs` |
| `OPENHL_EXIT_TO_ENTRY` | server | on | `0`: leaving a one-door world puts you back on its `DungeonEntrances` row, even where that spot has no floor. | `crates/server/src/dungeons.rs` |
| `OPENHL_DUNGEON_PLAYERSTART` | server | on | `0`: HL's `PlayerStart` actors are ignored as arrival spots. | `crates/server/src/dungeons.rs` |
| `OPENHL_DUNGEON_PREWARM` | client | on | `0`: no proximity pre-warm of a dungeon's cell within 25 m of the entrance. The prefetch at request time stays. | `crates/client/src/dungeons/travel.rs` |
| `OPENHL_DIVES` | server | on | `0`: no underwater vault dives through whirlpools. | `crates/server/src/vault_dive.rs` |
| `OPENHL_WAND_GLOW_PALETTE` | client | on | `0`: the RC38 wand glow (a new material copy per glowing wand mesh per cast, with its emissive rewritten every frame). | `crates/client/src/spellvfx/present.rs` |
| `OPENHL_SKINFX_POOL` | client | on | `0`: the RC38 SkinFX path (a new material copy per mesh per hit). | `crates/client/src/spellvfx/skinfx.rs` |
| `OPENHL_SKINFX_GAIN_ADAPT` | client | on | `0`: SkinFX keeps the fixed daylight display gain, so it isn't scaled with eye adaptation. | `crates/client/src/spellvfx/skinfx.rs` |
| `OPENHL_SKINFX_TEX_SRGB` | client | on | `0`: the pre-2026-10-15 sRGB name list instead of the cooked sRGB flag. | `crates/client/src/spellvfx/skinfx.rs` |
| `OPENHL_SKINFX_ICE_EMISSIVE` | client | `1` | Multiplier on Glacius' caustic emissive (`0` shows only the ice surface). | `crates/client/src/spellvfx/skinfx.rs` |
| `OPENHL_SKINFX_ICE_KEEP` | client | (new mask) | `legacy`: the pre-2026-10-15 Glacius caustic mask. | `crates/client/src/spellvfx/skinfx.rs`, `appearance/avatar.wgsl` |
| `OPENHL_SKINFX_SWAP_DELAY` | client | on | `0`: a body swaps to its SkinFX material copy on the effect's first frame and takes the layer's textures as they decode (before 2026-10-28; the body drew black for 1-2 frames inside Levioso / Accio impacts at ~0.92 s). On: the copy is built and filled unbound and bound only once its textures have been resident 3 frames and it has waited 2 frames unchanged; the layer starts a few frames later. | `crates/client/src/spellvfx/skinfx.rs` `swap_delay_enabled` |
| `OPENHL_DISILLUSION_REFRACT` | client | on | `0`: Disillusionment draws as the opaque shell only, with no refraction. | `crates/client/src/spellvfx/skinfx.rs` |
| `OPENHL_DISILLUSION_REFRACT_K` | client | `1` | Multiplier on the Disillusionment refraction offset. | `crates/client/src/spellvfx/skinfx.rs` |
| `OPENHL_DISILLUSION_STATUS_FX` | client | on | `0`: the caster's body gets no Disillusionment status SkinFX layer. | `crates/client/src/net/status.rs` |
| `OPENHL_SPELLVFX_DISTORT_TRANSMISSIVE` | client | on | `0`: distortion spell VFX stay blended in the transparent phase instead of the transmissive phase. | `crates/client/src/spellvfx/render.rs` |
| `OPENHL_STATUS_FX_HOLD` | client | on | `0`: statuses that arrive before the spell library is ready are dropped instead of held. | `crates/client/src/spellvfx/lifetime.rs` |
| `OPENHL_AUTOPATH_LINGER` | client (inspector, dev) | `4` | Seconds to hover at the end of an inspector autopath. | `crates/client/src/world/inspect.rs` |
| `OPENHL_LEVEL_SPELLVFX` | client (inspector, dev) | off | `1`: HL's Niagara runtime also runs in the world inspector, so level-placed VFX play. | `crates/client/src/world/inspect.rs` |

## Added in RC40 (0.1.0, protocol `0x4f484c5f4d330025`, unchanged)

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SKINFX_ICE_NOBOOST` | client | on | `0`: Glacius' caustics use the daytime particle display gain as is (one stop brighter than HL's DeepFreeze, which has no outdoors-daytime boost). | `crates/client/src/spellvfx/skinfx.rs` |
| `OPENHL_SKINFX_PREWARM` | client | on | `0`: no pre-warm of the Disillusionment SkinFX pipelines; they compile on the first cast and the body isn't drawn until they're ready. | `crates/client/src/spellvfx/skinfx.rs` |
| `OPENHL_TERRAIN_COMPONENT_GRID` | client | on | `0`: every terrain component must match the file's grid (the pre-RC40 rule: one smaller component rejects the whole terrain). | `crates/client/src/terrain/data.rs` |
| `OPENHL_WATER_ALL_WORLDS` | both | off | `1`: every swim volume counts in every world (the pre-RC40 leak: Overland lakes "existed" inside dungeons at the same coordinates). | `crates/shared/src/flight.rs` |
| `OPENHL_WATER_SENSORS` | client (debug) | off | `1`: the client-only avian water sensor colliders come back (swimming is decided from the shared swim volumes). | `crates/client/src/water/mod.rs` |
| `OPENHL_DUNGEON_DEFAULT_SUN` | client | off | `1`: dungeons get the Overland's default sun and sky ambient again, and the sky light isn't zeroed when the scene has no sky (pre-RC40). | `crates/client/src/world/mod.rs`, `crates/client/src/render/mod.rs` |
| `OPENHL_DUNGEON_OVERLAND_FOG` | client | off | `1`: the Overland's height fog is drawn inside dungeons again. | `crates/client/src/render/ppv/heightfog.rs` |

## Added by the audio gap pass (2026-10-15, after RC40)

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_MUSIC_ACTIVITY` | client | on | `0`: the music's activity markers are never set from gameplay (exploration music in fights, on brooms and mounts, and while disillusioned, as before). `--music-activity` and Shift+F11 still force one. | `crates/client/src/audio/activity.rs` |
| `OPENHL_MUSIC_STINGERS` | client | on | `0`: HL's music stingers (broom mount, chest, Merlin trial, Revelio, level up) never play. | `crates/client/src/audio/mod.rs` |
| `OPENHL_MUSIC_MENU_CUT` | client | on | `0`: front-end menu music and world music crossfade by HL's transition rule again, overlapping for up to 2 s. On, the old music fades out over 1 s before the new one may start. | `crates/client/src/audio/mod.rs`, `audio/engine.rs` |
| `OPENHL_SFX_OBJECT_EVENTS` | client | on | `0`: the pre-2026-10-15 object sounds: the bank's lowest-id event on any door or chest edge, no swing-end, unlock, brazier or trial sounds. | `crates/client/src/sfx/objects.rs` |
| `OPENHL_SFX_SPELL_LOOPS` | client | on | `0`: Lumos and Wingardium sounds are plain one-shots again (no levitation loop, nothing to stop). | `crates/client/src/utility.rs` |
| `OPENHL_SFX_MOUNT_FOLEY` | client | on | `0`: mounts make no steps, wing flaps, take-off or landing flaps, or calls, and a flying mount uses the broom's wind again. | `crates/client/src/sfx/foley.rs`, `sfx/mounts.rs` |
| `OPENHL_SFX_CREATURES` | client | on | `0`: beasts and enemies make no footsteps or idle calls (combat cries are unaffected). | `crates/client/src/sfx/foley.rs` |
| `OPENHL_SFX_SWIM` | client | on | `0`: no water entry or exit, swim stroke, dive, resurface or underwater sounds. | `crates/client/src/sfx/foley.rs` |
| `OPENHL_SFX_UI_SCREENS` | client | on | `0`: the field guide, gear and spell screens open and close silently, with no page turns, item pop-ups or XP meter sounds (hover and select stay). | `crates/client/src/sfx/ui.rs` |
| `OPENHL_SFX_SNOW` | client | on | `0`: no global Wwise `Season` state (the ambience banks' Season switches stay on their `Fall` default) and no winter wind (`Amb3D_Wind_Mountain_Play`) while it snows. | `crates/client/src/sfx/weatherbed.rs` |
| `OPENHL_SFX_UNDERWATER_LPF` | client | on | `0`: no low-pass on the SFX while the camera is under water (`OPENHL_SFX_SWIM=0` also turns it off). | `crates/client/src/sfx/mod.rs`, `sfx/foley.rs` |
| `OPENHL_SPELLMAT` | client | (census) | `legacy`: every spell master draws with the pre-2026-10-19 name-substring families again (no per-path mapping, no UltraFlare / Ribbon_Unlit / PanningMesh / Warp graph ports, `VFX_MM_Warp` hidden, `VFX_MM_Null` drawn, `VFX_MM_Unlit_NoFade` lit). | `crates/client/src/spellvfx/masters.rs`, `spellvfx/render.rs` `mat_info` |
| `OPENHL_SPELLMAT` (stream A2) | client | (census) | `legacy` also turns off the 2026-10-19 afternoon ports (`spellvfx/ports.rs`, `ports.wgsl`, families 18-31: LensFlare_Master / _v02 / FlashAndGlow with `MF_LensFlare(_v02)` opacity, size-by-distance and axis offset on the CPU, BasicGlow, radial_ramp, Flash_Soften with HL's real SoftenAndFade (strength + 1, core boost), GlowSharp (chroma wheel, advanced rays, exact MaxScreenSize), Specks_Cheap, Refraction and RadialBlur_Distortion (UE's (IOR - 1) x projection refraction), SplineThicken_Pan (CPU ribbon thickening + tube fresnel), both WispyVapor ribbons (+ world-noise WPO), FlameModUVBasic (+ ModUV, world offset), Shockwave (band, edge glow, refraction), Ribbon_Zap_Adv, Ice_Deep, Smoke_FakeLitBloomEA (CloudGrad curve-atlas fake shadow, lit), RadialBlurShockwave (gradient wipe, colourised glow, refraction; its motion blur not ported); MotionBlur_Velocity hidden: it only writes HL's motion-blur output) and the existing ports' gaps: ribbon TexCoord[1] (`UV1Settings`, in the `sub` plane), mesh-particle TexCoord[1], UltraFlare's camera offset, PanningMesh / Ribbon_Unlit world-position offset (vertex stage), the CPU mesh path's VertexColor (the mesh's own colour; new `ATTRIBUTE_VCOL` / pull plane), MF_Near_Camera_Fade on PixelDepth. | `crates/client/src/spellvfx/ports.rs`, `ports.wgsl`, `nodes.wgsl`, `render.rs`, `masters.rs`, `spellvfx.wgsl` |
| `OPENHL_SPELLMAT` (stream A3) | client | (census) | `legacy` also turns off the 2026-10-20 ports (families 32-36, from Creator Kit dumps with the fixed `niagara_probe kitmat`: import table by file version, full import paths, MaterialAttributes roots): `VFX_MM_lit` / `VFX_MM_ambient_lit` / `VFX_MM_lit_LowDirectionalIntensity` (one lit port: SubUV or flipbook-atlas texture, MF_Fit_Vector colour, MF_Emissive, MF_Alpha_Erosion_Adv, MF_NormalHeight normal map on the sprite frame, directional light x TranslucencyDirectionalLightingIntensity 1.1 / 0.7 / 0.45), `VFX_MM_Panning`, `VFX_MM_FireFlipbook_CIN_Dragon_` (Incendio's fire rings), `VFX_MM_RibbonBolt`, `VFX_MM_IceChunks` (its Medium-quality DefaultLit path); the real engine `VectorToRadialValue` (frac(atan2 / 2pi), not + 0.5), HL's `MF_CombineNormal` (main.z, not whiteout) in Smoke_FakeLitBloomEA, the WispyVapor ribbons' angle fade on \|N.V\| (UE's TwoSidedSign; the `front` flip zeroed Stupefy's wand-tip spiral), Ribbon_Zap_Adv's textures by full kit path. | `crates/client/src/spellvfx/ports.rs`, `ports.wgsl`, `nodes.wgsl`, `masters.rs`, `spellvfx.wgsl` `finish` |
| `OPENHL_SPELLMAT` (stream A4) | client | (census) | `legacy` also turns off the 2026-10-20 third pass (`spellvfx/ports3.rs`, `ports3.wgsl`, families 37-57): the last 25 census masters, each from its fixed Creator Kit dump on its spell instances' switch path, so no master is left on a shared approximation family (`ports3::tests::no_master_left_on_a_shared_family`): SmokeAndFire_Lit, AncMag_GooSwirl (curve-atlas profile, metallic, ParticleWorld swirl WPO from TexCoord[1] / [2]: new `ATTRIBUTE_MESH_UV2`), SnowLit_Masked (two-sided foliage), BasicMRO_Masked / _DitherDissolve / _Masked_EmisAdapt, Debris (+ its ParticleSize WPO on the CPU), VertColorOnly, Lensflare_TB_Soft (DeriveHDRfromLDR), Metaball (two of its five balls; no quad-growing WPO), Ribbon_Lit, Swipe, Ribbon_Refraction, RadialBlur3D, TangentSpaceBlur, Radial_Blur_Refract_Depth_Glow, GroundMist, VolumetricRadialGradient, SubUV_Masked_Geo, Spark_VelocityLerp (CPU ParticleSpeed), PM_Darkener_01, AncMag_ShockRingA, AshParticle; FlameModUVSprite on the FlameModUVBasic port, Patrificuse_AOE_Whispy_Ring on the Flippendo wispy port (lit, TexCoord[1]). Also off under `legacy`: the lit ports' UE GBuffer terms in `finish` (GGX specular from metallic / specular / roughness, AO, MSM_Subsurface and TwoSidedFoliage transmission), normal maps on the pixel's derivative tangent frame (IceChunks' rock normal + roughness + AO + icicle WPO; Ice_Deep's bump-offset parallax, IceShardA normal, roughness, UE's subsurface BxDF and its one-sided Fresnel_Function), VFX_MM_lit's Height Fade / ambient_lit ModUV / Use Refraction, `MF_LensFlare`'s light-source occlusion and MP_EmissiveAdaptation's outdoor daytime boost (below). | `crates/client/src/spellvfx/ports3.rs`, `ports3.wgsl`, `ports.rs`, `ports.wgsl`, `masters.rs`, `render.rs`, `spellvfx.wgsl` `finish` |
| `OPENHL_SPELLMAT_FLARE_OCCLUSION` | client | on | `0`: `VFX_MM_LensFlare_Master` flares keep our depth test instead of `MF_LensFlare`'s light-source occlusion: five taps at the source's screen UV +- Light Source Radius / distance, each saturate(SceneDepth - (source depth + Depth Bias + dyn.g)), mean ^ Occlusion Falloff Softness, the scene depth from CPU rays against the static colliders (`ports::flare_occlusion`), and the flare drawn without a depth test as HL's masters do (`flag::NO_DEPTH_TEST`, `SpellVfxKey`). | `crates/client/src/spellvfx/render.rs` `flare_occlusion_enabled`, `ports.rs` |
| `OPENHL_SPELLMAT_DAYTIME_BOOST` | client | on | `0`: no MP_EmissiveAdaptation outdoor daytime boost. On: ports whose master feeds a daytime boost into MF_EmissiveAdaptation(_DaytimeBoost)_DEPRECATED / MF_AutoExposure- / MF_BloomAdaptation (LensFlare v1 / v02 / FlashAndGlow, Flash_Soften, GlowSharp, FlameModUVBasic, AshParticle, Radial_Blur_Refract_Depth_Glow, Lensflare_TB_Soft) scale their emissive by lerp(1, 2^(DefaultOutdoorsDaytimeBoost 1 EV x OutdoorsDayTime), saturate(boost)); OutdoorsDayTime = the day rig's weight, 0 when enclosed (`render::meter::IndoorExposure`). The EV is D_EmissiveAdaptationSettings' `DefaultOutdoorsDaytimeBoost` (its Physical Defaults bloom boost expression). | `crates/client/src/spellvfx/render.rs` `outdoors_daytime_ev`, `ports3.wgsl` `daytime_boost` |
| `OPENHL_REVELIO_GAIN` | client | `1` | Gain on Revelio's stencil outline colour (x the live adaptation). The kit master's emissive is display-referred (`MF_StencilAdaptationFactor`; its debug colour is divided by EyeAdaptation), so 1 = `OutlineColor` as authored; `0.25` = before 2026-10-20 (the particle VFX gain, a quarter of HL's brightness: RC47 WATCH "no outline visible"). | `crates/client/src/spellvfx/revelio.rs` `stencil_gain`, `crates/client/src/utility.rs` `drive_revelio` |
| `OPENHL_SPELLMAT_REFRACT_K` | client | `1` | Multiplier on the refraction ports' screen offset (UE 4.27 DistortAccumulate: view normal xy x (IOR - 1) x ViewToClip x 0.5; the pre-port distortion family was ~100x weaker). A/B only. | `crates/client/src/spellvfx/ports.rs` `refract_k`, `ports.wgsl` `refract_scene` |
| `OPENHL_SPELLMAT_DYN` | client | on | `0`: no reads of Niagara `DynamicMaterialParameter1..3`; the second dynamic vector the graph ports read (UltraFlare wipe / erosion, Ribbon_Unlit speed scales and second-texture strength) stays 1. | `crates/client/src/spellvfx/render.rs` `dyn_b_enabled`, `DynB` |
| `OPENHL_SPELLMAT_DYN_DEFAULTS` | client | on | `0`: a DynamicMaterialParameter slot the emitter doesn't write reads 1 (before 2026-10-28). On: the master's `DynamicParameter` expression DefaultValue per slot (kit graphs; UE `GetDynamicParameter` / `DynamicParameterValidMask`), e.g. Shockwave WipePosition 0.5, IceChunks IcicleScale 0, PanningMesh / Warp / Refraction OffsetUV 0, LensFlare_Master DepthBias 0; 211 of 1240 spell renderers. Takes effect once render.rs reads `masters::dyn_defaults` / `pick_or` (spellpass materials hand-off H1). | `crates/client/src/spellvfx/masters.rs` `dyn_defaults`, `pick_or` |
| `OPENHL_SPELLMAT_PAN_GRADIENT` | client | (graph) | `unclamped`: `VFX_MM_Panning`'s default mask squares `VFX_MF_RadialGradient`'s Unclamped Gradient (0 at the centre: an inverted mask, before 2026-10-28). Default: the graph's output 2, Cheap Gradient (1 at the centre), squared x MaskStrength (Expelliarmus' arm / forearm debris orbit). | `crates/client/src/spellvfx/ports.rs` `pan_gradient_unclamped`, `ports.wgsl` `panning_port` |
| `OPENHL_SKINFX_VOLUME_ATLAS` | client | on | `0`: a VolumeTexture decoded through `hlassets::export::texture::decode_rgba` is its first slice only (before 2026-10-28), so Disillusionment falls back to its 2D noise path. On: a padded slice atlas (8 x 8 cells of 64 + 2 wrap texels, 528 x 528), and `VFX_MF_SkinFX_Disillusionment` runs node for node over HL's own `VFX_T_WorleyNoiseVolume01_VT` (3 samples) and `VFX_T_CausticNoiseVolume01_VT` (1) via a trilinear atlas sampler. | `crates/hlassets/src/export/texture.rs` `volume_atlas`; `appearance/avatar.wgsl` `sfx_vol`, `sfx_dis_noise`; `spellvfx/skinfx.rs` `textures` |
| `OPENHL_SPELLVFX_SOFT` | client | off (soft particles already on at Medium / High / Ultra) | `1`: also force a depth prepass onto 3D cameras that have none (Low / VeryLow, and the map / minimap image cameras), so HL's `DepthFade` soft particles run there too. **RC49b decision (2026-10-20):** the Medium / High / Ultra presets already carry a depth (+ normal) prepass because SSAO (and TAA on High / Ultra) `#[require]`s one, and the spell shader's `ue_depth_fade` reads it whenever the view has it (`DEPTH_PREPASS` in the mesh view key), so DepthFade has run by default on every preset but Low / VeryLow all along and `=1` adds nothing on the main camera there: cost on = cost off = 0 ms. That existing prepass is the cheapest depth source available (no copy pass or vendored render-graph patch needed). What forcing one onto Low / VeryLow would cost, measured as that prepass in RC49's medium gate (render-163 S, `OPENHL_PERF_GPU=1`): 5-enemy fight 1.16 / 1.09 ms GPU + 0.28 / 0.35 ms CPU encode (early / late fight), castle library 0.87 / 0.64 ms GPU + 0.31 / 0.35 ms CPU. Above the 0.5 ms bar, so Low / VeryLow stay without it (they are the cheap presets). rc49b gate (render-164): Glacius at medium without the variable. | `crates/client/src/spellvfx/render.rs` `soft_particles` |

## Added by the world-light pass (2026-10-20, after RC47)

Night ground, paths, Forbidden Forest by day (scratch `world-light\`):
- **Night lawns went black over lit ground.** HL's `MF_Grass_Upward_Normals` blends the grass normal toward up with
  distance and multiplies the target by `TwoSidedSign`, so UE's own two-sided flip leaves it pointing up on back faces.
  We blended in the vertex stage and Bevy flipped the result, so every back-facing blade pointed down (no moon, the
  probes' black lower hemisphere). Lit by the sky alone, grass read 30x darker than the terrain under it.
- **Paths read bright tan.** The kit dirt functions grade the shared `T_OL_Dirt_D` (an orange brown) on High / Epic:
  `MF_OL_DirtRed_A1` desaturates by 0.5 and multiplies by (0.60, 0.53, 0.48); `F_Landscape_DirtPath_Layer1` desaturates
  by 0.2. Moss texels are kept by `MF_Dirt_Foliage_Mask`. We used the texture as is.
- **The Forbidden Forest's day fog was a bright blue veil.** HL lights its fog through the probes, sky x sky occlusion
  (`WVolumetricLighting.usf`). Our day near fog took the open sky's luminance under the canopy; it now takes the
  probes' sky visibility at the camera.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_GRASS_BACKFACE_UP` | client | on | `0`: the RC47 grass normals (upward blend in the vertex stage, flipped downward on back faces) and Bevy's standard fragment. | `crates/client/src/terrain/grass.rs`, `grass.wgsl`, `grass_frag.wgsl` |
| `OPENHL_TERRAIN_DIRT_GRADE` | client | on | `0`: the dirt layer functions (`MF_OL_DirtRed_A1`, `F_Landscape_DirtPath_Layer1`) draw `T_OL_Dirt_D` ungraded, as RC47. | `crates/client/src/terrain/data.rs` `dirt_adjust`, `terrain.wgsl` |
| `OPENHL_OWN_FOG_SKY_OCCLUSION` | client | on | `0`: the own-colour day fog (Forbidden Forest) keeps the open sky's luminance under the canopy, as RC47. On: it is scaled by the HL probes' sky visibility at the camera (`CameraSkyVisibility`). | `crates/client/src/render/probes.rs`, `render/ppv/heightfog.rs` |

### RC48 RAM (2026-10-20, render-161 NO-GO: client working set 9-15 GB)

Measured on one scripted route (FE login, spell dummy, 5 enemies, hunt, castle library + Gryffindor common room, FE
again), RC47 (build16) and RC48 behave the same: ~10.5 GB working set / ~17 GB private once the world is in, 12-13 GB
in the castle; Rust heap ~7.8 GB live. The RAM problem predates RC48. Holders found with the two dev tools below:
level collider trimeshes (~1.0-1.1 GB of unique scaled copies from `world::tier::bake_scale`, over half of it for
instances 150-600 m away), main-world mesh copies (0.65-0.9 GB), main-world texture copies (0.4-0.8 GB, mostly
`ui_theme::TexData::into_image`: map, spell VFX and UI art), avatar morph targets (~0.3 GB), Bevy's asset-info tables
(~0.27 GB); ~9 GB of private memory is outside the Rust heap (driver / allocator).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_COLLIDER_REACH_M` | client | 120 | Trimesh level colliders are built only for instances within this distance of the camera, the local player or a transition's arrival point (less the camera-speed unpark lead); farther instances of a colliding tier wait and are built (base trimesh / scale bake on tasks, spawn within the tier budget) once one comes near, checked every 15 frames. One-way: built ones stay until the tier's collision switches off or it unloads. Simple-shape colliders and blockers are unaffected. Nothing client-side queries the world that far (combat rays 60 m, foot IK 14 m, GI ~40 m); the server keeps every collider. `0`: every instance of a colliding tier, as RC48. Measured (fix2 vs cur1, same route): unique collider trimeshes 1.1 GB -> 0.24-0.34 GB, Rust heap 7.84 -> 5.99 GB at the FE spot. | `crates/client/src/world/tier.rs` `collider_reach_m`, `deferred_step`; `world/lodpark.rs` `ParkFocus::near_dist` |
| `OPENHL_KEEP_CPU_TEXTURES` | client | off | `1`: textures built by `TexData::into_image` (UI theme, HL UI, 3D map, spell VFX library, scorch / worldfx / Alohomora / Floo map art) keep their pixels in main memory after the upload, as RC48 and earlier. Off: render-world only (nothing reads them back on the CPU once added). | `crates/client/src/ui_theme.rs` `texdata_usage` |
| `OPENHL_RAM_CENSUS` | client | off | Dev. `1` (or `OPENHL_FRAME_PHASES=1`): every 15 s `ram census:` lines: working set / commit, Rust heap, CPU bytes held by `Assets<Mesh>` / `Assets<Image>` by asset path, and the level colliders' unique trimesh bytes by the distance of their nearest instance. | `crates/client/src/render/ramcensus.rs` |
| `OPENHL_HEAP_TRACE` | client | off | Dev. `<KiB>`: allocations of at least that size are recorded exactly, smaller ones sampled (`OPENHL_HEAP_TRACE_SAMPLE_KIB`, default 256), with their call stacks; every `OPENHL_HEAP_TRACE_EVERY_S` (default 60) `heap trace:` lines name the top live holders (dbghelp symbols: ship `openhl.pdb` beside the exe). Costs a stack capture per recorded allocation and a table probe per free. | `crates/client/src/heaptrace.rs`, `main.rs` `CountingAlloc` |

Result (2026-10-20, `%LOCALAPPDATA%/OpenHL/scratch/ramfix/runs`, same route; working set / private MB): RC47 10734 / 17250 at the FE spot
after ~2 min, peak 13475 / 20794; RC48 10592 / 17112, peak 12601 / 20029; with the two fixes 8767 / 15282, peak
10852 / 18527 (Rust heap 5.9-6.2 GB at FE, 7.1 GB in the castle). Still open: ~6 GB of private memory outside the
Rust heap and mimalloc (mimalloc itself commits ~9.1 GiB for ~6 GiB live: ~3 GiB of partly used pages under the
loaders' allocation churn), main-world mesh copies (0.65-0.9 GB; the merge and the deferred collider builds read
them), ECS tables (~0.6 GB), avatar morph targets (~0.3 GB), and ~0.75 GB of heap kept after a castle round trip.

## Added with the late-session frame-time pass (perffight, 2026-10-20, after RC48b, no protocol change)

A 5-enemy fight and an idle view run early and late in one session at the same spot, camera and spawns
(`%LOCALAPPDATA%/OpenHL/scratch/perffight`, `drive.sh`, `seg.sh`, `stdiff.sh`). Bevy's skin joint upload grew with
every skinned mesh the session had ever shown (castle NPCs) and never shrank.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SKIN_TRIM` | client | on | `0`: stock Bevy: `prepare_skins` uploads the joint staging vector's high-water mark every frame. On: after `extract_skins`, the vector is cut back to the end of the highest live skin (offset + its joint count), so the upload covers only skins that are drawn now. GPU buffers are unchanged. | `crates/client/src/render/skintrim.rs` |
| `OPENHL_HEAP_CHURN` | client | off | Dev, with `OPENHL_HEAP_TRACE`. `1`: each report also names the top *allocators* by MiB/s allocated since the last report (`heap churn:` lines), whether or not the blocks are still live. | `crates/client/src/heaptrace.rs` |

## Added with the perf-2 pass (asset retention, texstream, allocator churn; 2026-10-20, after RC48b, no protocol change)

Same route as perffight (`%LOCALAPPDATA%/OpenHL/scratch/perf2`: `drive.sh`, `ana.sh`; fight at the forest edge, castle
round trip, fight again). One build, all of the below off (R3) vs on (R5), medium, 3400 MiB budget. Frame mean A0 / Af / B0 / Bf
18.2 / 19.1 / 21.7 / 23.6 -> 14.8 / 14.6 / 17.5 / 17.6 ms (MAIN 12.9-17.4 -> 9.6-12.4, RENDER 16.8-22.1 -> 13.6-16.4); texstream
`pump` 0.60 / 1.39-1.52 ms (early / late) -> 0.32 / 0.55-0.57; peak working set 11.8 -> 10.4 GB, private 19.2 -> 17.9 GB;
standard materials at the forest edge 17.3k -> 3.9k; growth over the round trip (entity meshes / standard materials /
images) +1.9k / +2.8k / +0.9k -> +0.2k / +0.5k / +0.4k. The machine was loaded by an unrelated compile in both runs.
`OPENHL_RAM_CENSUS=1` now also logs `ram census holders` (who holds every mesh / standard material / image).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_TIER_GLB_SCENES` | client | off | `1`: tier glbs keep their glTF scenes. Off: once a tier glb is loaded its scenes are dropped. Tiers build from nodes and meshes; the scenes held a `StandardMaterial` per glTF material (Bevy's `.../std` conversion) that nothing drew, ~13k of 17k at the forest edge, each prepared in the render world. | `crates/client/src/world/tier.rs` `strip_glb_scenes`, `strip_later` |
| `OPENHL_WARM_INTERIOR_FAR_M` | client | 250 | Metres. A warm (left, hidden) interior is dropped once the player is this far from its bounds, so its tier unloads and its assets are released; it streams again on return behind the door gate or transit curtain. `0`: the old count-only LRU (the last 3 interiors stayed loaded for the session). | `crates/client/src/world/areas.rs` `warm_interior_far_cm` |
| `OPENHL_WARM_TIER_FAR_M` / `OPENHL_WARM_TIER_AGE_S` | client | 250 / 60 | A tier in the warm LRU for at least `AGE_S` seconds whose bounds are more than `FAR_M` metres from the streaming focus is dropped (its meshes / materials / textures released). `OPENHL_WARM_TIER_FAR_M=0`: the old count-only LRU (6 tiers). | `crates/client/src/world/tier.rs` `drop_far_warm` |
| `OPENHL_TEXSTREAM_MAT_INDEX` | client | on | `0`: a pending swap scans every standard material for users of the old chain (before). On: an image -> material index kept from the materials' asset events; a material built from a chain that was swapped out before its `Added` event was read is re-pointed to the current chain. | `crates/client/src/texstream.rs` `TexStream::index_material`, `pump` |
| `OPENHL_TEXSTREAM_PUMP_INCREMENTAL` | client | on | `0`: `pump` makes a full pass over every texture for each step (before). On: steps 1-4 visit only textures with a load in progress, first loads start from a list of new requests, and the pool totals and downgrade / upgrade candidates come from one pass. The `texstream:` log line now ends its timings with `pump mean`. | `crates/client/src/texstream.rs` `pump` |
| `OPENHL_SPELLVFX_PULL_RECYCLE` | client | on | `0`: each spell VFX batch's per-frame geometry vectors move to the render world and the batch regrows ten vectors from empty every frame (before). On: the render world hands the emptied vectors back and the next frame reuses their capacity. | `crates/client/src/spellvfx/render.rs` `PullUpload::take_from`, `recycle` |
| `OPENHL_SPELLVFX_PREP_CACHE` | client | on | `0`: the CPU mesh-particle path (sections over 50k vertices, too heavy to instance) rebuilds its section reduction (a remap table the size of the mesh and the index list) per emitter per frame (before). On: kept per (mesh, section) while the mesh lives. Unit-tested only; not separately measured. | `crates/client/src/spellvfx/render.rs` `MeshPrep::cached` |
| `OPENHL_HW_ALLOC_PURGE_STEADY_MS` | client | 0 | Milliseconds of mimalloc purge delay once the world is playable (`0` = the RC20 immediate purge, unchanged). A/B at 50 ms on the same route (forest-edge windows): page faults 13-22k/s -> 7-8k/s, but kernel time (1.6-1.9 cores), frame time and working set unchanged within noise, so the default stays 0. | `crates/client/src/hw/mod.rs` `alloc_purge_steady_ms`, `relax_alloc_purge` |

## Added with the role-play loop pass (quests, tasks, achievements, collections; 2026-10-20, protocol `0x4f484c5f4d33002e`)

Design: [docs/design/rp-loop.md](../design/rp-loop.md). Tunables are the `quests.*` properties ([quests.md](quests.md)).
New store migration 8 (`quest_progress`, `quest_counters`, `quest_meta`); a store opened by this server can't be opened by an
older one (the migration guard refuses a newer schema).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_QUESTS` | server | on | `0` (or `quests.enabled = false`): no quests, tasks, challenges, collections or happenings. Nothing is sent, nothing is written; the hooks in gathering / inventory / collectibles find no bus and do nothing. Clients show an empty journal and no tracker. | `crates/server/src/quests/mod.rs` `enabled` |
| `OPENHL_QUEST_HUD` | client | on | `0`: no HL mission banner (tracker, quest started / complete banners); quest moments fall back to HL's text toasts. The journal (`J`), the challenge toast and the compass / map waypoint stay. | `crates/client/src/hlui/questhud.rs` `enabled` |

## Added with the world audio / jail pass (stream W, 2026-10-21, no protocol change)

Tunables are the new `jail.*` properties ([jail.md](jail.md)). The jail is server-only: it reuses the dungeon transit
(`DungeonFx`, `DungeonHold`) and `ServerNotice`, and plugins reach it through the existing `call-service` (no WIT change).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SFX_WORLD_EMITTERS` | client | on | `0`: every placed ambience emitter is placed in the Overland's frame and plays wherever the listener is (before: inside a dungeon you heard the castle's emitters at the same raw coordinates and none of the dungeon's own), and dungeons fall back to the Overland's global 2D bed. On: each emitter is tagged with its separate world (`<rt>/ambient_worlds.json`, `hlassets::export::ambient_audio::WorldAudio`), placed in that world's frame and heard only there; a dungeon plays the 2D bed its own `_Audio` level script starts (`Amb_2D_Azkaban_Loop`, `Amb_2D_Dungeon_Loop_Start`, ...) or none. | `crates/client/src/sfx/emitters.rs` `world_emitters_enabled`, `sfx/ambience.rs` `dungeon_bed` |
| `OPENHL_SFX_WILDLIFE` | client | on | `0`: ambient wildlife (cat, chicken, rabbit, rat, squirrel, grouse, owl, eagle), inferi and tomb protectors make no steps or calls (before). On: HL's own events from `ambientcreatures_*_akb` / `enemies_inferi_akb` / `enemies_tomb_protector_*_akb` (all names confirmed in the retail banks); birds call in the air. | `crates/client/src/sfx/foley.rs` `wildlife_sounds` |
| `OPENHL_PLUGIN_JAIL` | server | on | `0`: the built-in `openhl.jail` plugin service is not offered (a `call-service("openhl.jail", ...)` fails like an unknown service). Methods: `send {"player": id, "minutes": m}`, `release {"player": id}`, `status {}`; `send` / `release` need the `player.teleport` capability. The jail itself is off unless `jail.enabled = true`. | `crates/server/src/plugins/ctx.rs` `jail_service` |

## Added with the character-look pass (skin surface, SSS for every light; 2026-10-27, after RC50, no protocol change)

All read once at start; `OPENHL_CHAR_FX=<mask>` / `OPENHL_CHAR_SHADING=0` still override the whole set (bits 16384, 32768, 65536, 131072, 262144). Values are HL's own: the kit graph of `MF_Skin` (`hlassets` example `niagara_probe kitmat`) and the cooked `T_*_SSP` subsurface profiles. Write-up: `%LOCALAPPDATA%\OpenHL\scratch\notes\character-look-protocol.md`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SKIN_HL_SURFACE` | client | on | `0`: skin keeps `render::shading`'s constants (reflectance 0.42 everywhere, roughness floored at 0.5, no rise toward the silhouette) and the sun's SSS wrap at full strength everywhere (before). On: MF_Skin's surface from the raw `Skin SRXO` mask: specular `lerp(Skin Spec Min, Max, R)` (UE F0 = 0.08 x spec), roughness `G x Skin Roughness Scale + (T_Skin_MSK.A x pore mask x Detail Amount - 0.1) + Edge Roughness (0.35) x (1 - N.V)^2`, times the head's subsurface profile dual-lobe factor (T_Base_SSP 0.83, T_YoungMHead_SSP 0.86, T_OldHead_SSP 1.08); the SSS amount is `lerp(Skin Scatter Min, Max, SRXO.B)`, and each head uses its own profile's colours (young male heads `T_YoungMHead_SSP`, old heads `T_OldHead_SSP`, the rest `T_Base_SSP`). | `crates/client/src/appearance/avatar.wgsl` `skin_surface`, `appearance/material.rs` `FX_SKIN_HL_SURFACE`, `subsurface_profile` |
| `OPENHL_SKIN_DETAIL_NORMAL` | client | on | `0`: no pore detail normal (before). On: MF_Skin's `Detail Normal` (`T_Skin_N`, UV x `Detail Scale` 15) over the skin normal, strength `Detail Mask` (`T_HUM_Head_Pore_MSK`, zero on lips/eyes) G x `Detail Amount` 0.6. | `avatar.wgsl` `skin_surface`, `FX_SKIN_DETAIL_N` |
| `OPENHL_SKIN_SSS_ALL` | client | on | `0`: subsurface scattering only for the sun (before; local lights, probes and the sky lit skin as plain Lambert with the full normal map). On: for every light, the scattered share of the albedo (SSS amount x the profile's FalloffColor, red most) is lit with the geometric normal and no specular, the rest and all of the specular with the detailed normal (HL's separable SSS blurs sub-centimetre normal detail out of the diffuse light). Costs a second lighting pass on skin pixels only. | `avatar.wgsl` `skin_lighting`, `FX_SKIN_SSS_ALL` |

| `OPENHL_SKIN_WRINKLES` | client | on | `0`: no expression wrinkles (before: `Comp_1..4` / `Comp_Cavity_1..4` and the 12 `T_HUM_Head_mask_*_I` region masks were never read, so brow, frown, squint and smile creases never showed). On, for heads whose MI has `Enable Wrinkle Map`: every face within the face LOD gets its own skin material copy, and each frame `appearance::wrinkle` turns the head's FACS morph weights into MF_WrinklePram's 36 region weights (the kit graph's formulas, e.g. region 11 = `brows_up_in_l`, region 28 = `smile_l + mouth_mov_l + lips_stretch_l x 0.25 + dimple_l x 0.5`). The shader blends the four expression normal sets (deltas around 0.5) and cavity multipliers (neutral 0.25 x 4) as MF_WrinkleCompute does, including `WrinkleMapOffset`. The 20 extra samples run only while a weight is non-zero. | `crates/client/src/appearance/wrinkle.rs`, `avatar.wgsl` `skin_wrinkle` |
| `OPENHL_HAIR_HL_PARAMS` | client | on | `0`: hair ignores `EdgeMaskMin` and `Dye Roughness` (before). On: hair cards seen edge-on fade toward the THV mask's G (edge) channel, `opacity x clamp(lerp(THV.G, 1, lerp(EdgeMaskMin, 1, (V.N_vertex)^2)))` (MM_HairSheet, High quality, every hair MI that turns `SimpleHair` off; only in passes with the normal prepass, so depth and colour agree), and dyed strands take `lerp(Hair Roughness, Dye Roughness, DAO.R x Dye Opacity)`. | `avatar.wgsl` `hair_edge`, `appearance/mod.rs` `build_ext` |
| `OPENHL_PPV_DOF_NOFOCUS` | client | off | `1`: a post volume's `DepthOfFieldFstop` without a `DepthOfFieldFocalDistance` still turns DOF on, focused at 10 m (before). Off: as UE's `DiaphragmDOF::IsEnabled`, DOF only with a focal distance > 0. HL's unbound `OverlandPostProcessVolumeWithBlendDomain` sets only `DepthOfFieldFstop 1.2`, so HL never blurs in play (only `RenderSettingsVolume_SW_AG` adds a focal distance, 5 m), while we blurred every character within a few metres of the camera at f/1.2, outdoors and in the castle alike. | `crates/client/src/render/postfx.rs` `dof_nofocus` |

Not behind an escape (data fixes): `MM_Eye`'s fallbacks for parameters an eye MI leaves to the master are now the cooked master defaults (`Depth Scale` 1.2, which every human eye MI leaves unset, so the iris now sits 3.0 mm rather than 2.5 mm deep; `Shadow Radius` 0.65, `Shadow Hardness` 0.3, `Pupil_Size` 0.7, `Sclera Brightness` 0.9, `Iris Spec` 0.3, `Eye Corner Darkness Color` (0.23, 0.083, 0.032)). `appearance/mod.rs` `build_ext`.

## Added with the character texture-protocol pass (face texels, lash coverage, NPC eyes; 2026-10-27, no protocol change)

Audit: `%LOCALAPPDATA%\OpenHL\scratch\research\character-asset-fidelity.md` gaps 1, 2 and 4. Write-up: `%LOCALAPPDATA%\OpenHL\scratch\notes\character-texture-protocol.md`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_AVATAR_FACE_STREAM` | client | on | `0`: character skin, hair and eye textures load as whole chains capped at `OPENHL_AVATAR_TEX_MAX` (1024), the local player's / creator preview's at `OPENHL_AVATAR_HERO_TEX_MAX` (2048, now on every skin part, arms and hands included, not head and hair only), outside the texture pool (before, apart from the arms). On: every character's (NPCs, remote players, the local player) `MM_Skin*` / `MM_HairSheet` / `MM_Eye` textures, including hlmaterial's base face normal and ORM for those materials, go through the texture streamer up to `OPENHL_AVATAR_FACE_TEX_MAX`, sized by screen size inside the one pool as HL streams them: a face seen close gets HL's 2048-4096 texels, a far one a small mip. Cloth keeps the crowd cap. Off on wasm32 and with `OPENHL_TEXSTREAM=0`. `OPENHL_AVATAR_TEX_STREAM=1` still streams every avatar texture (cloth too) at the crowd cap. | `crates/client/src/appearance/mod.rs` `face_tex_stream`, `face_tex_policy`; `crates/client/src/hlmaterial.rs` `Library::face_keys` |
| `OPENHL_AVATAR_FACE_TEX_MAX` | client | 4096 | The largest skin / hair / eye level the streamer may load (`0` = no cap). HL's head and arms diffuse are 4096, face normal / SRXO and hair masks 2048. | `appearance/mod.rs` `face_tex_max` |
| `OPENHL_EXPORT_COVERAGE` | client (and `hlassets`) | on | `0`: a translucent / masked character material whose coverage mask comes from its master, not a parameter (`MM_Eyelash`'s `T_Eyelash_A`), isn't exported, and the lash cards stay a uniform 22 % film (before). On: the skeletal-mesh material writer exports those masks with the parameter textures (also into an existing cache, through its texture repair when the mesh is first decoded), and hlmaterial exports one still missing at run time and binds its `__alpha` variant. | `crates/hlassets/src/export/skelcache.rs` `coverage_textures`; `hlmaterial.rs` `coverage_export` |
| `OPENHL_NPC_EYE_DETAIL` | client | on | `0`: NPC eyes, eyelashes, eye occlusion, tear line and lacrimal sections are hidden beyond `OPENHL_NPC_DETAIL_M` (8 m) (before: dark sockets on LOD0 heads at 8-12.7 m). On: only teeth and tongue are hidden by distance; HL's LOD section map hides lashes / occlusion at LOD2 and eyes at LOD4. | `crates/client/src/net/npcs.rs` `is_face_detail` |
| `OPENHL_SPELLVFX_RIBBON_UE` | client | on | `0`: ribbons as before 2026-10-28 (particles oldest first, so U = 0 at the tail; `UVnSettings` default ScaledUniformly; no Leading / Trailing edge SmoothTransition). On: UE 4.27's order (youngest first: `RibbonLinkOrder` descending, else NormalizedAge ascending), its struct default ScaledUsingRibbonSegmentLength (HL cooks ScaledUniformly explicitly, so it is not the default) and `CalculateUVScaleAndOffsets` edge transitions. | `crates/client/src/spellvfx/render.rs` `ribbon_ue`, `RibbonUv::fit`, `ribbons` |
| `OPENHL_SPELLVFX_MATRANDOM` | client | on | `0`: the material's ParticleRandom from the particle's buffer index (jumps whenever Niagara compacts dead particles). On: UE's `MaterialRandom` binding per particle (sprites, ribbons lerped, meshes), 0 when the emitter doesn't write it. | `crates/client/src/spellvfx/render.rs` `mat_random_ue`, `particle_random` |
| `OPENHL_SPELLVFX_VISTAG` | client | on | `0`: mesh and ribbon renderers ignore `RendererVisibilityTag` and light renderers ignore `LightRenderingEnabled` (as before 2026-10-28). On: a particle draws only when its tag equals the renderer's `RendererVisibility` (Glacius impacts hide their `VFX_SM_ArrowXAxis_Debug` trace arrows; Petrificus debris picks one of two renderers). | `crates/client/src/spellvfx/render.rs` `vistag_all`, `vis_filter` |
| `OPENHL_SPELLVFX_MAX_LIGHTS` | client | 16 | Particle lights drawn per frame (1-64), brightest at the camera first. Was a fixed 6. | `crates/client/src/spellvfx/render.rs` `max_lights`, `draw_effects` |
| `OPENHL_SPELLVFX_LIGHT_MERGE` | client | on | `0`: no merging. On: particle lights of the same falloff closer than a quarter of the smaller radius merge into one (colours summed, weighted position, larger radius) before the cap. | `crates/client/src/spellvfx/render.rs` `light_merge`, `merge_lights` |
| `OPENHL_SPELLVFX_MESH_LOCKED` | client | on | `0`: mesh renderers ignore `bLockedAxisEnable` / `LockedAxis` / `LockedAxisSpace`. On: UE 4.27 `GetFacingMatrix` locked-axis facing (Protego AOE shockwaves, Imperio rings). | `crates/client/src/spellvfx/render.rs` `mesh_locked_axis`, `MeshFacing` |

### Spell VFX simulation runtime (spellpass runtime, 2026-10-28)

HL's Niagara runtime (`crates/hlassets/src/niagara/{sim,gpu,asset}.rs`) brought closer to UE 4.27's.
Coverage over every spell stage system (183 systems, 914 emitters) comes from
`cargo run --release -p hlassets --example spellvfx_coverage -- <outdir> [secs] [quality]`.
Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\spellpass-runtime-protocol.md`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_NIAGARA_PREV_FRAME` | client | on | `0`: GPU emitters get this tick's Global / System / Owner / Emitter / External buffers as their previous-frame buffers too, and CPU `PREV_` copies are taken at each spawn (before). On: last tick's buffers, refreshed every tick, so interpolated spawning spreads a moving owner's particles along its path (bolt and wand-trail sparks no longer drop in one clump per tick). | `crates/hlassets/src/niagara/sim.rs` `run_gpu`, `tick_once`; `gpu.rs` `GpuTick::prev` |
| `OPENHL_NIAGARA_SUBSTEP` | client | on | `0`: a step longer than `OPENHL_NIAGARA_MAX_STEP` runs as one tick clamped to it and the rest of the time is dropped (effects slowed under load). On: up to 8 equal sub-steps, the owner moving along a line from its last position. | `sim.rs` `Instance::tick` |
| `OPENHL_NIAGARA_MAX_STEP` | client | 0.1 | Longest single simulation tick in seconds (1/240..0.25). | `sim.rs` `max_step` |
| `OPENHL_NIAGARA_SKEL_FIX` | client | on | `0`: CPU skeletal-mesh bone reads take the data interface's handle (input 0) as the bone, so every particle reads one body point; `GetSkinnedBoneData[Interpolated]` answer in world space; unseeded random bone / triangle picks repeat per lane each tick (before). | `sim.rs` `Ext::call` |
| `OPENHL_NIAGARA_PARTICLE_READ` | client | on | `0`: `UNiagaraDataInterfaceParticleRead` answers zeros on CPU and is unbound on GPU (before). On: CPU scripts read the source emitter's particles by index / ID (Accio's target spiral ribbon and light, Crucio's beam); GPU shaders get the source's buffers, count and attribute components (Confringo tap-hit and Diffindo debris GPU trails, Glacius' fizzle receiver), names resolved from the frozen shader map. | `sim.rs` `particle_reads`, `gpu_reads`; `gpu.rs` `ReadParams`, `frozen_names`; `asset.rs` `DataInterface::ParticleRead` |
| `OPENHL_NIAGARA_WORLD_COLLISION` | client | on | `0`: spell particles collide with the floor plane only (`sim::Instance::ground`), and traces must start above it (before). On: CPU collision traces and GPU depth-buffer collisions also see `sim::Instance::world`, the client's `sim::SceneQuery` snapshot of the colliders around the effect (walls, props, bodies). GPU emitters get scene depth and per-texel normals traced from the camera over the effect's region. Traces may start up to 5 cm behind the floor. | `crates/hlassets/src/niagara/sim.rs` `SceneQuery`, `SceneShapes`, `scene_view`, `trace_scene`; `gpu.rs` `SceneGround::normal_tex` |
| `OPENHL_NIAGARA_COLLISION_RAYS` | client | 256 | Most world traces per script run (CPU) and per GPU scene view (camera rays, grid sized to fit). Past it, only the floor plane answers. 16..65536. | `sim.rs` `collision_rays` |
| `OPENHL_NIAGARA_GPU_IDS` | client | on | `0`: GPU emitters hand out IDs 0..spawned every tick and their ID → row table starts zeroed (before). On: UE's free-ID list and ID → row table persist between ticks, so by-ID particle reads work (Ancient Magic / Diffindo-talent prep metaballs read their own spawned particles). | `gpu.rs` `GpuState`, `settle_ids` |
| `OPENHL_NIAGARA_DETERMINISM` | client | on | `0`: emitters HL marks `bDeterminism` get a random seed like the rest (before). On: their `Emitter.RandomSeed` is their own `RandomSeed`, and their VM random stream restarts from a hash of it, the tick and the run. The two such emitters are the `SparksShort_Collide` in Transformation's swirl and Bombarda's explosion. | `sim.rs` `Instance::new`, `det_rng` |
| `OPENHL_NIAGARA_TRACE_LOG` | client (dev) | off | `1`: every CPU collision trace (inputs, hit) to stderr. | `sim.rs` `trace_log` |
| `OPENHL_SPELLVFX_FLARE_OCCLUSION` | client | on | `0`: sprites of emitters that query HL's `NiagaraDataInterfaceOcclusion` (the v02 / v03 lens-flare modules, 26 spell emitters) draw at full strength through walls, as before 2026-10-28 (the runtime answers that data interface with "visible"). On: the renderer fades them by the fraction of five camera rays (the module's `Pos_OcclusionTest`, else the particle, plus a 25 cm circle round it) the static world leaves clear. Needs `OPENHL_SPELLMAT_FLARE_OCCLUSION` (the ray source) on. | `crates/client/src/spellvfx/render.rs` `flare_occlusion_di`, `flare_occl_di`, `FlareVis`, `sprites` |
| `OPENHL_SPELLMAT_MAIN_ATLAS` | client | on | `0`: VFX_MM_Main ignores its *UseFlipbookAtlas* switch and draws the whole 8 x 8 atlas as one image (Protego's impact blast, `VFX_MI_ProtegoBlast_White`), as before 2026-10-28. On: `VFX_MF_FlipbookAtlas(clock x FlipbookSpeed + DynamicParameter.r + ParticleRandom, Rows, Columns)`, clock = RelativeTime with *ParticleRelativeTime*. | `crates/client/src/spellvfx/render.rs` `main_atlas`, `flag::ATLAS`; `spellvfx.wgsl` `F_ATLAS` |
| `OPENHL_SPELLMAT_RADIAL_LEGACY` | client | off | `1`: VFX_MM_Warp and VFX_MM_PanningMesh draw their radial mask as before 2026-10-28 (the unclamped gradient, 0 at the centre, 1 at the edge). Off: the graph's `VFX_MF_RadialGradient` output 2 "Cheap Gradient" (1 centre, 0 edge), so Bombarda's caustic flash, its muzzle crackle and the Wisps / MagicStatic rings draw as a soft blob bright at the centre, not a hollow ring. | `crates/client/src/spellvfx/render.rs` `radial_legacy`, `flag::RADIAL_LEGACY`; `spellvfx.wgsl` `warp_sprite`, `panning_mesh` |
| `OPENHL_SPELLVFX_SYSTEM_ORDER` | client | on | `0`: one translucent batch per HL material across every effect, sorted by its particles' centroid (before 2026-10-28; an impact's smoke and flares swapped order with where their particles sat). On: UE's order: a material's particles batch per effect, sorted at the system's origin (UE sorts a Niagara component as one primitive), and inside a system the renderers draw by `SortOrderHint`, then emitter, then renderer order (0.5 mm toward the camera per rank). Empty per-effect batches are dropped after 120 frames. GPU-instanced mesh particles keep their shared groups. | `crates/client/src/spellvfx/render.rs` `system_order`, `renderer_ranks`, `batch_for`, `draw_effects` |
| `OPENHL_SPELLVFX_BATCH_DROP` | client | on | `0`: empty per-effect batches are never dropped (before rc118: the drop rule never fired, so every effect ever drawn kept its batch entity, last mesh and buffer for the session and the client's heap / VRAM grew with travel). | `crates/client/src/spellvfx/render.rs` `idle_expired` |
| `OPENHL_SPELLVFX_MEMLOG` | client | off | Dev. `<s>`: every `s` seconds a `spellvfx mem:` line (batches, per-effect and idle ones, batch entities, pull-buffer MiB, instanced groups, templates, mesh preps). | `crates/client/src/spellvfx/render.rs` `memlog` |

### Spell VFX fixes after the RC52 gate (spellpass fixes, 2026-10-28, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\spellpass-fixes-protocol.md`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SKINFX_UPGRADE_FILTER` | client | on | `0`: every `MultiFX2_SkinFx` bundle of a stage plays, talent / Ancient Magic ones included (before; a plain Glacius drew its mastery talent's DeepFreeze, `Caustics_EmStrength` 150 and `TalentPulse`, over the plain one). On: bundles HL filters on `FXFilter_SpellUpgrade` / `FXFilter_Spell` (without `bIsNot`) never play for a plain cast, as with the Niagara bundles. | `crates/client/src/spellvfx/skinfx.rs` `upgrade_filter_enabled`, `plain_cast`; `hlassets::niagara::spells::SkinFxRef::upgrade_only` |
| `OPENHL_WORLDFX_FIRE_SURFACE` | client | on | `0`: HL's prop fire (`VFX_NS_FireProp_Flames`) reads a flat camera-facing surface through each fire point as its scene, so a burning crate's flames fill a large flat sheet in front of it (before; RC52 Incendio). On: its scene reads see only the burning object's bounds box (`spellvfx::ObjectSurface`, riding the object), so the flames stay on the object as HL's custom-stencil test keeps them. | `crates/client/src/worldfx/mod.rs` `fire_surface_enabled`; `hlassets::niagara::sim::SurfaceObject`, `scene_view_in` |
| `OPENHL_SKINFX_HDR` | client | on | `0`: SkinFX layers whose HL texture is BC6H (`TC_HDR_Compressed`, Petrificus' `VFX_T_Petrificus_SkinFX_D_HDR`) fail to decode and sample white (before; RC52 "skinfx: could not decode HL texture"). On: they decode through the float BC6H decoder and upload as `Rgba16Float`, HDR range kept. | `crates/client/src/spellvfx/skinfx.rs` `hdr_enabled` |
| `OPENHL_SPELLVFX_PREWARM` | client | on | `0`: a projectile system with a long warmup (Petrificus' `VFX_NS_Petrificus_Projectile`, 29 x 1/15 s) warms up inside its first simulation step, off-frame after the bolt starts (before; ~70-85 ms, longer than a short bolt flies, so the beam first drew after the hit, already deactivating). On: systems with >= 8 warmup ticks start warming on the simulation threads when the bolt is spawned (the caster's press, an observer's replicated projectile), with the seed the stage will be played with, and the projectile stage starts from the warmed instance. | `crates/client/src/spellvfx/mod.rs` `prewarm`, `take_prewarmed`; `hlassets::niagara::sim::Instance::warm_up` |
| `OPENHL_NET_SHUTDOWN_EXIT` | client | on | `0`: after the server's shutdown notice (`/quit`, `/restart`, Ctrl+C) `openhl play` waits for 6 s of silence and exits with code 1 as a lost connection (before). On: the link's drop, or 1 s of silence after the notice (10 s at most), ends the session with exit code 0. The launcher is unchanged (its Disconnected panel). | `crates/client/src/net/mod.rs` `shutdown_exit_enabled` |

## Added with the firefly pass (2026-10-28, no protocol change)

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_OBJECT_LIGHT_DEDUPE` | client | on | `0`: every light an objects-layer fixture carries (lanterns, candles, braziers, desk lamps, chandeliers, the Forbidden Forest's green `PointLight_FireFly*`) also keeps its objects-layer duplicate on top of its `level.json` copy, so it shines twice where the duplicate is within the fixture cull and cap (RC53 and before). On: once the level copy exists the objects duplicate is stripped and its fixture switch (`NightFixture`) drives the level copy's own authored intensity (`LevelTwin`; with HL's flicker unless `OPENHL_TWIN_FLICKER=0`); the level copy keeps its radius, shadows, no distance cull and no count cap. Level copies the day/night rig or HL's controller drives (`NightOnlyLight`, `DaylightFill`, `dnlights`) keep that drive and get no flicker. An objects light with no level copy (unlit torches' lit setup) is untouched. (The 2026-10-28 first version dropped the level copy instead and left interiors to the capped objects copy: RC54 gate, Undercroft x0.24.) | `crates/client/src/objects/light.rs` `pair_level_copies`, `drive_level_twins`, `LevelTwin`, `TwinRegistry`; `objects/mod.rs` (light `source`) |
| `OPENHL_TWIN_FLICKER` | client | on | `0`: a level light that took over its objects duplicate stays steady (RC54b). On (interiors pass 2026-10-29): it plays HL's `AnimatedLightComponent` flicker (MinIntensity..1). RC54b had turned it off after a Medium run measured the forest firefly view x2.19, read as volumetric scatter reaching only lights changed every frame; Medium has no volumetric fog, and on the current tree flicker on vs off gives the forest view x1.001 (Medium) / x1.002 (High) with the same bright-blob count, the crypt x0.97-0.98, and the same fog light list. | `crates/client/src/objects/light.rs` `twin_flicker`, `drive_level_twins` |

### Far-field flicker on the broom (farflicker, 2026-10-28, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\farfield-flicker-protocol.md`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_FLIGHT_SCALE_STICKY` | client | on | `0`: the streaming distance scales follow the area context, as in RC53. A broom crossing a castle room volume switched Flight to Interior and back, so the wing padding went 0.6 to 0.8 at once and the mount scale eased back to 1.0. Wings and features 1-1.5 km away then swapped detail and proxy every few seconds. On: HL's `DistScaleWhenUsingMount` (0.6) holds for the whole flight, whatever volume the player crosses. | `crates/client/src/world/areas.rs` `flight_scale_sticky`; `world/stream.rs` mount scale target |
| `OPENHL_TIER_SWAP_ATOMIC` | client | on | `0`: a tier reloaded from another dir (an Overland tile proxy switching LOD1 and LOD2 at ~3.3 km, a seasonal proxy) unloads the old level at once, as in RC53. The far landscape tile was then a hole for 0.4-11 s. On: the old level stays drawn and the new one spawns hidden. They swap in one step once the new one is complete and shown, so there is no hole and no half-drawn overlap. `OPENHL_TIER_HOLD_OLD=1` still keeps the old one without hiding the new. | `crates/client/src/world/tier.rs` `atomic_reload`, `Tiers::replacing`, `swap_held`; `world/areas.rs` `apply_visibility` |
| `OPENHL_TAA_MIP_BIAS` | client | unset | A/B only. Sets the TAA camera's texture mip bias; Bevy's default when unset is -1.0. | `crates/client/src/render/mod.rs` `taa_mip_bias` |
| `OPENHL_SHARPEN_DENOISE` | client | on | `0`: CAS (TAA presets, strength 0.35) sharpens every pixel, as in RC53, which amplified TAA's leftover shimmer on distant hillsides and foliage on the broom. On: Bevy's CAS `denoise` leaves noise-like pixels unsharpened. In the scripted flights the far-band one-frame spikes fell from 0.0027 % to 0.0011 % while near detail held (CAS off loses 18 % of near detail). | `crates/client/src/render/mod.rs` `sharpen_denoise` |

## Added with the interiors / GI / local-lights pass (2026-10-29, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\lighting-interiors-protocol.md`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_HL_PROBES_PLACE` | client | on | `0`: HL probe volumes whose `_BuiltData` box is in their level's own space stay where the data put them (before the pass: the Undercroft's 45 x 30 x 12 m main grid, the North Hall basement's and ~260 vault volumes sat near the UE world origin, 36 km from their rooms, so the crypt had no HL probe light). On: probes data META 3 places each such volume with its level's placement (the streaming placement HL applies, or once per vault instance; copies share the payload) and turns its SH into the placed frame (`ProbeVolume::sh_rot`). An existing `probes.json` is upgraded in the background (no payload rewrite, used from the next launch); with `0` the placed volumes of an upgraded file are left out at load. | `crates/client/src/render/probes.rs` `place_enabled`, `place_level_local`, `extract_impl::place_volumes`, `upgrade_meta`, `sh_frame_dir` |
| `OPENHL_LOOK_HOTSWAP` | client | on | `0`: HL's global lighting volumes (`globallighting.json`) and post-process volumes (`ppvolumes.json`) and the day/night-driven light table (`daynightlights.json`) extracted during a fresh home's first run are used from the next launch only. On: they are swapped in as soon as they are written (the probes' dark-room flags and masks are recomputed with them; lights spawned before the table arrived get their controller), so a first run gets HL's pseudo-sun rooms, exposure volumes and dark rooms like every later run (the RC54b gate's fresh-home run was 1.06-1.7x brighter with a blue fill). | `crates/client/src/render/ppv/areafog.rs` `look_hotswap`, `swap_in_extracted_look`; `render/ppv.rs` `take_extracted_pp`; `render/probes.rs` `update_probes`; `render/ppv/dnlights.rs` `attach`, `take_extracted` |
| `OPENHL_VOLFOG_FLAG_ORDER` | client | stock | `counted` (test-only, vendored `bevy_pbr` OpenHL patch pending the reviewer): a point / spot light's volumetric flag counts the volumetric lights per type instead of Bevy's `index < volumetric count`, which assumes volumetric lights sort first; lights sort shadowed first and our fixtures scatter without a shadow map, so a shadowed light ahead can push a steady unshadowed one out of the fog list. Not the cause of the RC54 "steady lights get no scatter" note: the census (`OPENHL_PERF_CENSUS=1`, crypt at 23:30 High) gives the same fog list (6-8 of 16 volumetric lights, the rest out of view) either way, and the RC54 fog balls were measured on Medium, which has no volumetric fog. | `vendor/bevy_pbr/src/render/light.rs` `openhl_volfog_flag_by_count`, `prepare_lights`; `crates/client/src/render/volfog.rs` `assign_fixture_scatter` (re-extracts the light when it gains `VolumetricLight`) |
| `OPENHL_HL_PROBES_NIGHT_SKY` | client | off | Off since RC55b: the sky term of HL's probe volumes follows our sky model alone at night (moon x 0.45 x sin(alt) + starlight against the reference day sky, ~1.4e-5 of day with the moon at 27 deg). `1` (RC55's default): it never falls below HL's own night-to-day level at the same hour, read off HL's probe data (Overland tiles' probe L0 per time key against the brightest key: ~8e-5 at night, 2.8e-3 at 18:17; probes data META 3 `key_sky_ratio`, a measured fallback table for older data). Turned off because the RC55 gate found hard pale-cyan rectangles on the lake at the castle cliffs at 18:30 (fainter at 23:30): the floor multiplies the sky term x7 (night) to x23 (18:30, where the hour-keyed ratio still holds HL's sunset bounce), and HL's feature volumes over the water and the GI / tile light around them disagree on sky visibility at their box faces; amplified, that shows as the boxes. Lifting our GI and fill alike (`OPENHL_SKY_FLOOR_GI`) halved the contrast but kept the edges. | `crates/client/src/render/probes.rs` `night_sky_from_hl`, `hl_sky_ratio`, `key_sky_ratios`, `HL_KEY_RATIO_FALLBACK`, `update_probes` |
| `OPENHL_SKY_FLOOR_GI` | client | on | Only with `OPENHL_HL_PROBES_NIGHT_SKY=1`. `0`: the night-sky floor lifts only HL's probe volumes, as in RC55. On (RC55b): it also lifts our own GI volumes' level and the uniform fill (`probes::HlSkyFloor`, `floored_ambient`, applied in `render::apply_sky_state`), by the same factor as the probes' sky term. RC55's gate found hard pale-cyan rectangles on the lake at the castle cliffs at 18:30: HL's boxes over the water got the floor (~1.4e-3 of day against our 6e-5, +4.5 stops) while the water around them, outside every HL volume's inside mask, was lit by our unfloored GI. | `crates/client/src/render/probes.rs` `HlSkyFloor`, `sky_floor_everywhere`, `floored_ambient`, `update_probes`; `render/mod.rs` `apply_sky_state` |
| `OPENHL_HL_PROBES_SO_ZERO` | client | on | `0`: only a volume exported without sky-occlusion data blocks the sky. On: a volume whose sky occlusion sees no sky from any probe (band 0 <= 2/255 everywhere; 208 of 2,692 volumes: the Undercroft's main grid, DADA, Clock Tower, North Hall and Astronomy Tower rooms, caves) is treated the same: bounce only, no hemisphere floor at 7.5 % of the day sky (which put the Undercroft ~14 stops over its own bounce at noon and, under the room's HL clamp EV100 <= 1, rendered the crypt white), and it counts for HL's dark-room flag. | `crates/client/src/render/probes.rs` `sky_blocked`, `so_zero_blocks` |
| `OPENHL_HL_PROBES_AREA_SKY` | client | on | `0`: the sky term of HL's probe volumes ignores HL's per-area `SkyLight.Basic.Intensity`. On: it is scaled by the camera area's sky light (global lighting volumes: 0 in the Central Hall, Library Storage, North Hall basement and 65 dungeon volumes), as the environment-map sky light already was. | `crates/client/src/render/probes.rs` `area_sky_on_probes`, `update_probes` |

## Added with the day / weather lighting pass (2026-10-29, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\lighting-day-protocol.md`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_CLOUD_COOKIE_COVER` | client | drawn | `hl`: under overcast the sun's cloud-shadow cookie is pushed to HL's preset `CoverageChance` as its shaded share (RC31-RC54: 0.62-0.715 of the ground in deep cloud shade from Overcast_01 up, wherever the drawn sky had gaps). Default: the cookie is the drawn clouds' own mask in every weather. HL's `M_CloudsLightFunction` samples the clouds' own `WeatherMap`, so the ground shade and the drawn clouds are one field; the weather sets how dark the shade is (`CloudShadowMinMax`) and the preset's coverage ratio, not where it falls. Measured with the other two day-pass defaults (Hogsmeade, 13:00, display luma mid): overcast 0.2 24 -> 42, Overcast_Heavy 18 -> 37; all three escapes together reproduce the before frames exactly. | `crates/client/src/render/clouds.rs` `cookie_hl_cover`, `update_cookie` |
| `OPENHL_OVERCAST_EV` | client | 0 | EV of exposure bias at full overcast (`-x * overcast^0.7`, outdoors only). Default 0 (day pass): HL has no weather exposure term (`OvercastPPV` has no exposure field, no weather sequence touches exposure). `0.6` = RC32-RC54 (-0.19 EV at Overcast_01, -0.47 at LightRain, -0.6 at Heavy / Misty), which cost ~0.6 stop of display by day and at night. | `crates/client/src/render/postfx.rs` `OVERCAST_EV_MAX_DEFAULT`, `overcast_ev_bias` |
| `OPENHL_WEATHER_PIN` | client | on | `0`: `OPENHL_WEATHER=<kind>` reaches only the `WeatherPlugin` path (play), as before; a `level --world` capture or a client with no server kept the season's expected overcast (0.52 spring / 0.53 summer) whatever it asked for. On: the preview kind's overcast pins `postfx::Weather` from the first frame (sun, sky light, Mie, cloud shadow, `OvercastPPV`). `OPENHL_OVERCAST` still wins. Cloud presets and fog definitions still need the `WeatherPlugin` (play), not the `level` viewer. | `crates/client/src/weather.rs` `pinned_preview_overcast`; `render/postfx.rs` `Weather::default` |
| `OPENHL_WEATHER_MOON` | client | moon | `sun`: the moon takes the sun's overcast `CloudShadowMinMax` (moon light x the lit-gap factor, x0.79 at overcast 0.7; its cloud cookie at the sun's shade / lit), as RC30-RC54. Default: HL's `OvercastGlobalBlendable` overrides `Dir.Advanced.CloudShadowMinMax` only (the moon's `Dir2` range is set by the forest volumes alone), so the moon keeps the clear range under any overcast: full moon in the gaps, the cookie at the clear 0.02 under drawn clouds. | `crates/client/src/weather/lighting.rs` `moon_follows_sun`, `WeatherLighting::moon`; `daynight/mod.rs` `drive_lights`; `render/clouds.rs` `update_cookie` |
| `OPENHL_LEVEL_WEATHER` | client | on | `0`: the `level` viewer adds only the overcast lighting plugin, as before (no cloud presets, weather fog, surface fog or rain in `level --world` gate frames). On (night agent's daylight pass 2026-10-29): with `OPENHL_WEATHER` set, the viewer runs play's `WeatherPlugin` (and registers the `SfxEvent` message it writes, the viewer having no SfxPlugin). | `crates/client/src/world/inspect.rs` `level_weather_plugin`, `level_weather_full` |
| `OPENHL_CLOUD_COOKIE_DEPTH` | client | density | `mask`: the sun's cloud cookie is the drawn clouds' coverage edge as a near-binary mask, so every cloud casts the light function's full shade (`CloudShadowOnSurfaceStrength` 0.98: 2 % of the sun under the clear range, 7 % under heavy overcast), as RC31-RC54. Default (day pass 2): the light function's input is the drawn cloud's own normalised density, `saturate((shape - (1 - cover)) / cover)`, 0 at a cloud's edge and 1 at its densest core: HL's `M_CloudsLightFunction` reads the weather map's coverage, the same value that scales the march's density, so a thin fair-weather cloud casts a light shade and only a dense core the full one. | `crates/client/src/render/clouds.rs` `cookie_depth_mode`, `depth_at`, `cookie_occlusion`, `bake_cookie_rows` |
| `OPENHL_CLOUD_DRIFT_FROZEN` | client | on | `0`: the cumulus layer, its shadow cookie and the cirrus layer drift with real time even with the game clock frozen (`--time-scale 0`), as RC54: identical captures put the cloud shadows elsewhere (Hogsmeade mid tones 32-54 between runs). On: while the clock's scale is 0 the wind scroll holds at its start, so frozen-clock captures repeat. | `crates/client/src/render/clouds.rs` `drift_frozen`, `update_clouds`; `render/skyart.rs` `update_domes` |

## Added with the NPC schedule pass (2026-10-30, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\npc-schedule-protocol.md`; design: docs/design/npc-schedules.md §5c.
Tunables: the `npc.*` properties `free_block_mins`, `bed_stagger_mins`, `village_share`, `rain_shelter`,
`rain_thin`, `spell_clear_m`, `spell_step_m`, `spell_react_secs` (docs/properties/npc.md).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_NPC_HL_FREETIME` | server | on | `0`: students' free time as before: any `HOG_` `FreeTime` / `Mingle` activity location (professors' offices, portraits, the kitchens, other houses' common rooms included), re-drawn every game hour, everyone to the common room at 20:00 and to bed at `npc.bedtime`. On: HL's own student seat-filler places (`SeatFillerSchedule` `*Student` rows) inside their hours, weighted by HL's count, house places only for that house, held per `npc.free_block_mins` block with per-clique offsets; staggered common-room arrival, bedtime and wake; weekend Hogsmeade blocks for Years 3+. | `crates/server/src/population.rs` `hl_freetime`, `Population::free_spot` |
| `OPENHL_NPC_RAIN` | server | on | `0`: NPCs ignore the weather. On: at `weather.rain` >= `npc.rain_shelter`, open-air places leave the students' free-time pool (they walk indoors), outdoor seat-filler rows thin to `1 - rain x npc.rain_thin` of HL's count, Hogsmeade's shops and pubs take half that share more, and outdoor strollers walk faster. | `population.rs` `rain_reactions`, `CrowdRow::wanted` |
| `OPENHL_NPC_SPELL_REACT` | server | on | `0`: NPCs ignore spells landing beside them. On: standing NPCs within `npc.spell_clear_m` of an impact (or a cone spell's reach) step back to `npc.spell_step_m`, face it for `npc.spell_react_secs`, then go back. Movement only; no combat state. | `population.rs` `spell_clear` |
| `OPENHL_NPC_YIELD` | server | on | `0`: named NPC walkers walk into players as before. On: they sidestep a player in their path or wait for one standing on their waypoint (the crowd strollers' `nav::yield_to_bodies`). | `population.rs` `steer` |
| `OPENHL_NPC_LOD` | client | on | `0`: no NPC detail tiers (the pre-2026-10-30 cost path: screen-size animation rates only, every NPC within `OPENHL_NPC_DRAW_M` drawn, every NPC within `OPENHL_NPC_SHADOW_M` casting, head turns to 30 m). On: the `OPENHL_NPC_LOD_*` tiers below (docs/design/living-npcs.md §9). The `npcs: cost` line (`OPENHL_FRAME_LOG=1`) prints the tiers and frame mean / p95. | `crates/client/src/net/npcs.rs` `lod_tiers` |
| `OPENHL_NPC_LOD_NEAR_M` | client | 12 | Full animation rate, look-at (to 1.5x) and nothing culled by the cap within this many metres. | `lod_tiers::near_m` |
| `OPENHL_NPC_LOD_MID_M` | client | 22 | NPC rigs between the near ring and this are evaluated at most every 2nd frame, beyond it every 4th. | `lod_tiers::mid_m` |
| `OPENHL_NPC_LOD_FAR_M` | client | 32 | Beyond this an NPC rig holds its pose (re-posed every 12th frame, no per-frame skinning updates); beyond `OPENHL_NPC_DRAW_M` (40) it is not drawn. Creatures keep the screen-size ladder. | `lod_tiers::far_m` |
| `OPENHL_NPC_LOD_CAP` | client | 64 | At most this many NPC bodies drawn, nearest first, never one inside the near ring; a drawn one is kept until 8 ranks past the cap. `0` = no cap. | `lod_tiers::cap`, `npc_lod` |
| `OPENHL_NPC_FADE` | client | on | `0`: NPC bodies are cut, not faded. On: a body dithers away over the last 5 m before `OPENHL_NPC_DRAW_M`, fades in when it turns visible (revealed whole, back under the cap) and fades out before the cap hides it or the server takes it away (0.3 s, the region tiers' dither; also off with `OPENHL_LOD_FADE_S=0`). Ghosts are not faded. | `crates/client/src/net/npcs/fade.rs` |
| `OPENHL_NPC_DETACH` | client | on | `0`: bound NPC rigs and pieces keep their scene root, so a late reload event for a piece's file respawns every bound copy of it and hides those NPCs until they have re-bound. | `npcs.rs` `detach_scenes` |
| `OPENHL_NPC_LOD_SHADOWS` | client | 12 | At most this many NPCs (the nearest, within the shadow distance) cast shadows. `0` = no limit. | `lod_tiers::shadows`, `npc_shadows` |
| `OPENHL_NPC_LOD_AB` | client | unset | Dev A/B. `<s>` (s >= 5): the tiers above flip off and on every `s` seconds within one session (logged `npcs: lod ab: on|off`; the `npcs: cost` line says which), so an A/B shares the machine's load. Unset: never flips. | `lod_tiers::ab_period`, `npc_lod_ab` |

## Added with the PvP / PvE gameplay pass (combat agent, 2026-10-30, protocol `0x4f484c5f4d330032`)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\combat-protocol.md`; plan `combat-plan.md`; design: docs/design/combat-feel.md §10.
Tunables: the `combat.*` properties `pvp_consent`, `pvp_flag_off_secs`, `enemy_spell_hl_damage`, `melee_view_delay`,
`melee_parry_stagger_secs` (docs/properties/combat.md). Protocol 0032: `CombatState.duel` appended, `SetDuelFlag` (client → server).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_PVP_CONSENT` | both sides | off | `1` (boot default of `combat.pvp_consent`, an admin's opt-in; the shipped default is the owner's 2026-10-06 unrestricted PvP): consent mode. In the Overland world a player's spells, blasts and cones hurt another player only when both have opened duelling (the Duelling key, default P; a duel bot opens it); a closed player is no target (bolts pass through, lock-on and auto-target skip them). Closing waits `combat.pvp_flag_off_secs` after the last PvP hit. Dungeons stay Contested in both modes. Off: the Duelling key, its notification strip and its Keyboard Controls row are hidden / ignored. | `crates/shared/src/combat.rs` `pvp_allowed`; `crates/server/src/combat.rs` `pvp_spared`, `consent_gate`, `receive_duel_flags`; `crates/client/src/net/lockon.rs` `DuelView`, `net/combat.rs` `duel_input`, `hlui/settings.rs` |
| `OPENHL_ENEMY_SPELL_DAMAGE` | server | on | `0` (boot default of `combat.enemy_spell_hl_damage`): an enemy's bolt deals the player spell table's damage (Basic Cast 10, Confringo 30), unscaled by group size, as before. On: its attack's own HL damage (`EnemyAttackData.DamageLevel` → `EnemyDamageLevels` x 0.5) x the group scale, blast splash included. | `crates/server/src/combat.rs` `ServerCasts::damage`, `BoltDamage`; `crates/server/src/enemies.rs` |
| `OPENHL_MELEE_FAIR` | server | on | `0` (boot default of `combat.melee_view_delay`): an enemy's melee strike is judged at its hit frame on the server. On: a strike on a player waits that player's view delay (≤ `combat.max_rewind_secs`), so a dodge or Protego timed on the swing they see counts. | `crates/server/src/combat.rs` `propose_melee`, `melee_delay` |
| `OPENHL_MELEE_PARRY` | server | on | `0` (boot `combat.melee_parry_stagger_secs` 0): a Protego that blocks a melee strike does nothing more, as before. On: it opens the Stupefy counter, and a perfect one (raised within HL's `PerfectTime` of the strike) staggers the attacker 1.2 s. | `crates/server/src/combat.rs` `apply_hits` |
| `OPENHL_ENEMY_PERFECT_BLOCK` | server | off | `1`: an enemy's freshly raised shield perfect-blocks and reflects a player's bolt like a player's Protego (before; a new coloured shield then turned back even the spell of its colour). Off: perfect Protego is the player's only. | `crates/server/src/combat.rs` `step_projectiles` |
| `OPENHL_SPAWN_WAIT_GROUND` | server | on | `0`: `/spawn` places a member where it is even with no ground loaded under it (it fell through the world: 20 test poachers ended at y -3000 in the first PERF run). On: such a member waits, like a spawn volume's, and is placed in the group's 3 m square once the ground loads (20 s limit). | `crates/server/src/enemies.rs` `/spawn` |

## Added with the seat / camera polish pass (2026-10-30, after RC55b, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\polish-protocol.md`. The owner saw students "sitting in the middle of
nowhere in the air" (RC55b, Hogwarts grounds): HL's ground-sit stations (`BP_StationGroundSit{1P,4P}_C`,
`BP_Station_Ground_Studying_2P_C`) took the seated task, and OpenHL's only seat clip is a bench sit. The census
`openhl-server seats census [--world <dir>]` counts HL's seated stations against the furniture around them, before
and after the rule.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SEAT_VALIDATE` | server | on | `0`: as before. Ground-sit stations seat their people (a bench pose on open grass), an arrived NPC sits wherever its path ended (up to 2 m short of its seat), and a crowd member's seated place is lifted onto whatever the ground ray from 0.5 m above the station hits first (bench top, desk). On: a ground-sit place is a standing one (2-4 places: a conversation circle; 1 place: looking around); an NPC sits only at its seat point (snapped onto it within 2.5 m / 1 m vertically, standing beyond that); a crowd seated place stays at HL's station point (the seat clip's root). The server logs `seats: seated check: N seated NPC(s): ... on a seat, ... off their seat, ... with no seat within 2.5 m` every 10 s while anyone sits. | `crates/server/src/seats.rs` `validate_on`, `station_task`, `sit_point`, `check_seated`, `census`; `stations.rs` `read_markers`; `population.rs` `steer`, crowd spawn |
| `OPENHL_CAM_FOOT_FILTER` | client | on | `0`: on foot the camera follows the body rigidly (before), so every vertical step of its rendered motion (the float spring's per-tick settle, steps, the heightfield's bumps under a jog) moves the whole view. On: the orbit pivot's height follows through a short filter (half-life 0.07 s, never more than 0.3 m off; teleports start over), as HL filters its camera location (`LocationFilterHalflife`, see `OPENHL_FLIGHT_CAM_RIGID`); the horizontal follow stays rigid. Not used while flying or under a transition's pivot override. | `crates/client/src/camera.rs` `foot_pivot`, `follow` |
| `OPENHL_CAM_FRAMELOG` | client (dev) | off | `1`: every 5 s a `camframe:` line from the follow camera: frame time mean / spread / max, the yaw rate (deg/s) over the frames the camera turned with its spread and frame-to-frame change, the RMS second difference of the orbit pivot and of the player's position on screen, arm pull-ins, and virtual / real frame time. The bot step `pan <still|walk|jog|sprint> <deg per s> <secs>` turns the camera at a constant rate for it. | `crates/client/src/camera.rs` `cam_frame_log`, `CamFrameAcc`; `net/bot.rs` `Step::Pan` |

## Added with the fixes pass (2026-10-30, after RC55b, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\fixes-protocol.md`. Three owner-visible RC54b/RC55b playtest issues: the
HUD's red "Voice: microphone stream error: A buffer underrun or overrun occurred." line, the lighter rectangles on
the Black Lake at the castle cliff base in the 23:30 vista, and the green disc at the player's feet in the rain
gate captures.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_VOICE_XRUN_FATAL` | client | off | `1`: as before. Every report from the microphone stream's error callback ends the stream, including cpal's `ErrorKind::Xrun` (WASAPI's `DATA_DISCONTINUITY` buffer flag: the device dropped a packet; the stream itself carries on). The worker then reopened the device, which glitched again on the owner's Razer Kiyo X, every 3 s for the whole session (`openhl-20261029-114943.log`), and the HUD showed the xrun as an error throughout. Off: an xrun is counted (`CaptureStatus::xruns`, the `--voice-stats` line) and the gap dropped; the stream keeps going and the HUD stays on its normal line. Only a real device error (device gone, stream invalidated, permission) ends the stream; it is reopened after 1, 2, 4, then 8 s (a source that ran 10 s or more starts the backoff over), and only then is the error on the HUD. The microphone is never opened with `OPENHL_CAPTURE_DIR` set unless `OPENHL_MIC` / `--mic` names a source (unchanged). | `crates/client/src/voicechat/capture.rs` `StreamFaults`, `xrun_fatal`, `backoff_after`, `run_feed` |
| `OPENHL_WATER_PROBE_DIFFUSE` | client | off | `1`: as before. The water's ambient (`E`, the body colour is `E × albedo`) came from Bevy's environment diffuse, which inside one of HL's box reflection captures (`render::probes`) takes that probe's irradiance instead of the sky's; the castle's and the boathouse's boxes cross the Black Lake, and at the RC54b/RC55b 23:30 vista (camera (260, 60, -420)) their footprints showed as the faint lighter axis-aligned rectangles on the lake at the castle cliff base (`scratch\fixes\sheets\vista_probes_proof.png`: every rectangle goes with `OPENHL_HL_PROBES=0`). Off: the ambient is the sky's irradiance from the view's diffuse environment map (`sky_irradiance`, Bevy's own sample and intensity), as HL's water takes it; the probes still light everything else. Not the water proxies, the chunk LOD, the water column (debug views 1 and 4 checked) or the night-sky GI floor. | `crates/client/src/water/material.rs` `build`; `water/water.wgsl` `sky_irradiance`, `E` |
| `OPENHL_WATER_LOD_FADE` | client | on | `0`: as before. A water chunk (64 m) switches material by camera distance (`WaterSettings::lod_distances` 300 / 1200 m, 10 % hysteresis), and LOD 0's Gerstner wave normals and shore foam, and LOD 1's detail normals, were cut at the switch (the LOD 0 / 1 line runs across the lake just below the island in that vista). On: the shader fades each of those out per pixel from 0.7× to 1× the chunk's switch-back distance (270 m, 1080 m), so the per-chunk switch cuts nothing still visible. Found while bisecting the rectangles above; it is not their cause. | `crates/client/src/water/mod.rs` `WaterSettings::lod_fade`; `water/material.rs` `WaterParams::lod_fade`; `water/water.wgsl` `lod0_f`, `lod1_f` |
| `OPENHL_FLOO_GLOW` | client | on | `old`: the 2026-10-12 idle Floo glow (`floo::travel::spawn_hearth_glow`, kept on the nearest `FastTravelLocations` point within 12 m, discovered or not): a 60 000 lm, 5 m green point light 0.3 m above the point. HL's Floo Flames are not all in fireplaces, and OpenHL places no brazier at the outdoor ones: `FT_HW_FlyingClass` (the Flying Class Lawn flame, at (-115, -33.5, -208), 11 m from the owner's castle-wall spot) showed in the RC54b/RC55 rain gate captures as a hard-edged green disc on the grass with a small green flame in it (a light that low is still ~190 lux at its range cutoff). On: the light sits 1 m higher, at the flame, at a lantern's 800 lm over 4 m (about 40 lux under it, 2.5 lux at the cutoff; a first try at 12 000 lm / 6 m still painted a saturated pool under the night exposure). `0`: no idle glow. The client logs `floo: hearth glow on <point> at (x, y, z)` when one lights. | `crates/client/src/floo/travel.rs` `glow_mode`, `spawn_hearth_glow`; `floo/prompt.rs` `glow` |

## Added with the perf hitch pass (2026-10-30, after RC55b, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\perf-hitch-protocol.md`. The owner's RC55b session (High, 1280x720, AutoVsync) ran
at 24-38 fps with 127 frames over 50 ms in 50 s of play; three skinned avatar pipeline variants compiled live for 8 s each.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_WARMUP_AVATAR` | client | on | `0`: as before. The render pipeline warm-up skipped skinned meshes, so an NPC's `AvatarMaterial` variants (SKINNED alpha-blend hair, SKINNED opaque + normal-map body, each with / without `HAS_PREVIOUS_SKIN`) compiled the first time such an NPC was in view (RC55b owner log: `pipeline: slow compile 8185 / 8185 / 8257 ms`, two at a time, in play). On: every new (avatar material key, vertex layout) seen on a piece gets a synthetic one-triangle proxy in the piece's exact attribute set with a one-joint `SkinnedMesh` under a texture-less copy of the material, so the variant compiles as soon as the material is attached (before the look is revealed), and the keys are written to `<home>\cache\gpu\warm_avatar_keys.txt` (at most 64, rewritten at most every 10 s) and replayed at the next launch behind the loading screen, whose pipelines gate counts them through `warmup::backlog()`. Avatar keys jump the proxy queue like the slow blended keys. The client logs `warmup: N avatar pipeline keys to replay from <file>`. | `crates/client/src/render/warmup.rs` `avatar_warm_enabled`, `collect`, `spawn_proxies`, `synthetic_mesh`, `material_from_key` |
| `OPENHL_STEADY_SPAWN_PACE` | client | on | `0`: as before. On foot the streamer's steady spawn cap was the tier's flat value (500 entities a frame at High, `OPENHL_SPAWN_PER_FRAME`) whatever the frame cost; each entity also costs the render world ~25 us, so the frames that spawned 300-500 entities in the owner's RC55b log (jogging off the spawn, 28-35 ms baseline) were 50-94 ms. On: the flight rule (`flight_pace`: grows 10 % a frame under 20 ms, cut 20 % above 25 ms, halved above 40 ms, floor 100, ceiling the tier cap) applies on foot too, except while a door waits on its room (`gate_active`), which keeps the flat cap. Behind a transition's curtain nothing changes. | `crates/client/src/world/stream.rs` `steady_spawn_pace`, `flight_pace` |
| `OPENHL_COLLIDERS_PER_FRAME` | client | 24 | Level colliders the tier loader spawns per frame on foot and in flight, all tiers together (`0`: no cap, as before; they only shared the entity budget, so ~100 a frame landed in avian while flying or arriving by Floo). BASE2 of the perf hitch pass: those frames' fixed ticks cost 9-13 ms each instead of ~1 and a long frame then ran 5-12 catch-up ticks (fixed loop 37-160 ms). Behind a transition's curtain, on the initial load and while a door waits on its room the cap is off. | `crates/client/src/world/stream.rs` `colliders_per_frame`; `world/tier.rs` `TierSettings::colliders_per_frame`, `Budget::collider_left` |
| `OPENHL_FRAME_CSV` | client | off | Dev. `=<path>`: every frame's wall time as `t_s,dt_ms` lines (flushed every 5 s), for p50 / p95 / p99 sheets over a whole route; the `hitch:` lines keep only frames over 33 ms. | `crates/client/src/perf.rs` `frame_csv` |

## Added with the combat round 2 pass (combat2 agent, 2026-10-30, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\combat2-protocol.md` (TTK and XP tables). Design: `docs/design/combat-feel.md` §11.
No wire change (protocol stays `0x4f484c5f4d330033`); no persistence change (XP rides the existing `character_progress` record).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SPELL_DAMAGE_TABLE` | server | `hlpvp` | Boot default of `combat.spell_damage_table`, the base damage table player spells use. `m6`: as before (Basic Cast 10 / finisher 20, Stupefy 15, Confringo 30, Levioso / Accio / Glacius 5, Flipendo 6, Depulso 10). `hl`: HL's `SpellDefinition.DamageCharacter` × 0.5 (Basic Cast 2.5, Stupefy 1.5, Confringo 12.5, Descendo 5.5, Diffindo 22.5, Bombarda 17.5, the set-up spells 0). `hlpvp` (default): Basic Cast 5 / finisher 10, Stupefy 8, Confringo 15, Expelliarmus 10, Incendio 25, Diffindo 22, Bombarda 17, Descendo 6, Levioso / Accio / Glacius / Flipendo / Depulso 0 (the combos add their damage). Spells not in a table (Ancient Magic, Unforgivables, Petrificus, Arresto) keep their M6 damage. An explicit `combat.spell.<x>.damage` still wins. Live: `/prop set combat.spell_damage_table m6`. | `crates/shared/src/spell_props.rs` `damage_table`, `damage_in`, `table_damage` |
| `OPENHL_COUNTER_HL_DAMAGE` | server | on | `0`: as before. An enemy counter-attack's cast (dodge-roll, retaliate, apparate, escape) used the player spell table's damage. On: the `CounterAttack*` row's own HL damage (`DamageLevel` → `EnemyDamageLevels` × 0.5 × the group scale): `Dmg3_Moderate_1Low` 27.5, the captain's `CounterAttackEscape` `Dmg4_Large_1Low` 37.5 (property `enemy.counter_hl_damage`). Rookwood's apparate attack and the riot-shield goblin's punch keep the table. | `crates/server/src/enemy_ai.rs` `COUNTER_HL_DAMAGE`, `CounterDef::damage`; `enemies.rs` `Data::load`, `start_counter_cast` |
| `OPENHL_XP_HL_FAMILIES` | server | on | `0`: as before (every family's kill pays `10 × level × rank`). On: rank-1 and elite kills are weighted by HL's `ExperienceActions` `Challenge_Progress_*Kill` normalised to the dark wizard's 20: goblins and spiders 0.5, wolves and inferi 1, trolls, dugbogs and acromantulas 2.5; bosses keep their rank (property `school.xp_hl_families`). | `crates/shared/src/school.rs` `family_weight`; `crates/server/src/school/xp.rs` `pvm` |
| `OPENHL_XP_CURVE_HL` | both | off | `1`: Combat Levels follow HL's `ExperienceLevels` (500, 530, 565 … 3500 XP per level, 74 000 to level 40; HL's last step for our levels 40-49) instead of ours (`120·L + 2.4·L³`). Property `school.xp_curve_hl` (replicated: the HUD's XP meter reads the same curve). | `crates/shared/src/school.rs` `xp_to_next`, `xp_to_next_hl`, `HL_EXPERIENCE_LEVELS` |
| `OPENHL_XP_CAMP_CLEAR` | server | 80 | `0`: as before (no bonus). Otherwise a bandit camp whose volume is cleared pays HL's `Challenge_Progress_BanditCamps` 80 × the level difference, split like a kill among up to 5 players of that world within the camp's wake radius + `enemy.group_scale_extra_m` (15 m) (property `school.xp_camp_clear`; the log line is `school: <name> +N combat XP for clearing camp <volume> ...`). | `crates/server/src/enemies.rs` `CampClears`, `spawners`; `school/xp.rs` `pvm` |

## Added with the server hardening pass (server2 agent, 2026-10-30, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\server2-protocol.md`. Hosting guide: `docs/release/server-hosting.md`.
No wire change (protocol stays `0x4f484c5f4d330033`); no schema change. New properties: `cheats.*`, `session.*`,
`server.max_players`, `server.panic_resume_max`, `persist.backup_on_start`, `persist.checkpoint_s`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_CHEATS` | server | on | `0`: no validation ledger (`/cheats` reports nothing, no flood kick, no speed monitor); every handler's own refusal log line stays as before. On: each refusal an honest client never produces (cast rate / cooldown / locked spell / bad aim, utility aim, trade far / qty / money, bank far, lock picked too fast, re-dress rate, repeated Hello, non-finite input, speed, packet flood) is counted per player and check, logged once per offender per check (then every 100th), and listed by `/cheats` (`/cheats reset` clears). | `crates/server/src/cheats.rs` `note`, `summary`; one-line hooks in `combat.rs` `receive_casts`, `inventory.rs` buy `deny`, `bank.rs`, `locks.rs`, `utility.rs`, `main.rs` `receive_hello`, `receive_appearance` |
| `OPENHL_CHECK_<NAME>` | server | on | `0`: that one check is off (`NAME` = the `/cheats` column in upper case: `SPEED`, `INPUT`, `CAST_RATE`, `CAST_LOCKED`, `CAST_COOLDOWN`, `CAST_AIM`, `UTILITY_AIM`, `TRADE_FAR`, `TRADE_QTY`, `TRADE_MONEY`, `BANK_FAR`, `UNLOCK_FAST`, `APPEARANCE_RATE`, `MSG_FLOOD`, `HELLO_REPEAT`). `OPENHL_CHECK_MSG_FLOOD=0` also stops the flood kick (a link over `cheats.flood_pkt_s` = 300 packets/s for 10 s is told "too many requests" and unlinked; `cheats.flood_kick = false`: count only). The speed monitor (4 Hz, a body moving faster than its mode's cap × `cheats.speed_slack` with 1 m allowance, skipped 2 s around a hold, transit, Floo or world change) only counts: the server simulates every body itself, so it catches physics blow-ups. | `crates/server/src/cheats.rs` `enabled`, `monitor_speed`, `monitor_flood` |
| `OPENHL_INPUT_SANITISE` | both | on | `0`: inputs are used as sent. On: a non-finite yaw, pitch or move direction in a `PlayerInput` is zeroed before the movement controller reads it (the same on both sides, so prediction agrees); a NaN yaw used to NaN the body it drove. | `crates/shared/src/net.rs` `apply_net_input`, `sanitise_input` |
| `OPENHL_SESSION_RESUME` | server | on | `0`: as before (a body despawns with its link; a dev name already online joins as `name#2`). On: a dropped link's body stays `session.park_secs` (60 s) where it was, standing still and hittable, then despawns (saved); a kicked link's body goes at once. A rejoin of the same character (account, or dev name whose body is parked or whose link has been quiet 3 s) saves and removes that body, then loads the character through the normal join, so every join sync is sent as usual; cooldowns and an in-flight transit restart clean. A link quiet for `session.idle_after_s` (2 s) drives its body with a neutral input (it used to repeat the last one: a crashed client kept running). `/kick` removes a parked body. | `crates/server/src/session.rs`; `persist.rs` `advance_joins`; `main.rs` `spawn_joins`, `kick_expiry` |
| `OPENHL_SERVER_SILENCE_S` | server | 30 | Seconds a placed player's link may stay silent before the server unlinks it ("timed out") and parks the body, instead of netcode's 60 s; `0`: never (netcode's timeout only). Property `session.silence_s`. Kept above the clients' cold-load stalls (20-26 s measured). | `crates/server/src/session.rs` `watch_links` |
| `OPENHL_AUTO_RECONNECT` | client | on | `0`: as before (the Disconnected panel reconnects by itself only after a `/restart` notice). On: a session that was up and dropped ("lost the connection to ..."), not a kick or a failed first connect, reconnects by itself too, with the same 3/5/10/20/30 s backoff and 8 tries; the server hands the parked body back. | `crates/client/src/launcher/frontend.rs` `auto_reconnect_on_drop`, `link_lost`, `net_failure` |
| `OPENHL_SERVER_PANIC_RESUME` | server | on | `0`: as before (a panicking system unwinds through `app.run()` and ends the process; the crash report is still written). On: every frame and fixed-tick schedule runs under `catch_unwind` inside its own schedule scope, so a panicking system is reported and the server carries on with that frame's other schedules; each caught panic queues `/save`; the same panic site caught more than `server.panic_resume_max` (3) times in 60 s starts the graceful shutdown ("server error"), saves everyone and exits with code 101. | `crates/server/src/crash.rs` `run_guarded`, `after_panic`, `CrashPlugin::cleanup` |
| `OPENHL_SERVER_CRASH_DIR` | server | `<db dir>\crashes` | Where `server-crash-<UTC stamp>.txt` reports go (message, site, backtrace with `RUST_BACKTRACE=1`, version, uptime, players online, the last 40 log lines); the newest 10 are kept. | `crates/server/src/crash.rs` `install_panic_hook`, `write_report` |
| `OPENHL_BACKUP_ON_START` | server | on | `0`: no backup at start (as before). On: `openhl-start-<stamp>.db` in the backup folder each start, newest 3 kept apart from the 7 daily ones (property `persist.backup_on_start`). | `crates/server/src/persist.rs` `backup_on_start` |
| `OPENHL_WAL_CHECKPOINT` | server | on | `0`: only SQLite's automatic checkpoints (as before). On: a WAL checkpoint on the store's writer every `persist.checkpoint_s` (300 s), so a long-running server's `-wal` file stays small. | `crates/server/src/persist.rs` `checkpoint_wal` |

Flags (no escape needed; defaults unchanged except the cap now being enforced): `--max-players <n>` (property
`server.max_players`, default 100, which `/v1/health` already advertised; joins over it are refused with "the
server is full"; parked bodies don't count), `--public` (`--bind 0.0.0.0`, `--auth accounts` (since 2026-12-01:
`--auth openhl`), `--max-players 32` unless set, plus the port-forwarding checklist at start), `openhl-server db check`, console `/status`, `/cheats`.

## Added with the NPC alive round 2 pass (npc2 agent, 2026-10-30, protocol `0x4f484c5f4d330033`)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\npc2-protocol.md`; design: docs/design/npc-schedules.md, docs/design/living-npcs.md.
Wire: `NpcTask::React` and `NpcTask::GroundSit` appended (an older peer would mis-decode `Npc`). New property:
`npc.spell_flinch_secs` (1.6 s). The `openhl-schedules` plugin now matches the built-in scheduler (staggered free
time, bedtimes, weekend village visits); `schedules_plugin_parity` runs in `cargo test -p server` when the wasm is built.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_NPC_REACT_CLIPS` | server | on | `0`: round 1 (an NPC beside a spell impact steps back at once; its task never changes). On: it first holds still `npc.spell_flinch_secs` with task `React`, under one of HL's `HU_Stn_Stnd_FreeStanding_DragonFight_React_{Scared,Small,StepBack}` one-shots (client, by stable key), then steps back as before. | `crates/server/src/population.rs` `react_clips`, `spell_clear`, `npc_tasks`; client `net/npc_life.rs` `single`, `net/npcs.rs` `task_overlays` |
| `OPENHL_NPC_GROUND_SIT` | server | on | `0`: the seat-polish rule (a ground-sit place is a standing conversation / look-around). On: HL's ground-sit stations (`BP_StationGroundSit1P/4P`, `BP_Station_Ground_Studying_2P`) give task `GroundSit`: a standing body under HL's `STUM/STUF_STN_SIT_FreeSit_Bored` / `_Observe` loops in turn (`npclife.sit_pick_secs`); no bench pose. Needs `OPENHL_SEAT_VALIDATE` on. | `crates/server/src/seats.rs` `ground_sit_on`, `station_task`; client `net/npc_life.rs` `single` |
| `OPENHL_NPC_SEAT_PIN` | server | on | `0`: as before (a seated named body is a live tnua capsule: its float ray finds the bench under it and lifts it `FLOAT_HEIGHT` above the bench top, 0.43-0.50 m above its seat). On: its rigid body is disabled (`RigidBodyDisabled`) from the seated edge to the standing edge, so it stays on the seat point. | `crates/server/src/population.rs` `seat_pin`, `steer` |
| `OPENHL_NPC_LOOKS_PER_FRAME` | client | 2 | New NPC looks whose scenes (rig and pieces) start spawning per frame, nearest the camera first; `8 x` that many pieces bound per frame. `0`: unlimited (as before: every NPC replicated in a frame spawned and bound its whole look in that frame). | `crates/client/src/net/npcs.rs` `looks_per_frame`, `release_queued_looks`, `bind_look_pieces` |

## Added with the wall-contact prediction pass (wallpred agent, 2026-10-30, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\wallpred-protocol.md`. The ~30 rollbacks/s "against every wall" the server
hardening pass measured were headless bots colliding with HL's default look while the server collided with its calendar
season (Halloween courtyard decorations): a bot never applied `SeasonSync`. Windowed clients already did. The same
bots also had no locked-door blockers (a windowed client mirrors them with its objects module's leaf colliders).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_BOT_SEASON` | client (headless bot) | on | `0`: as before (a `--headless` bot drains `SeasonSync` and collides with the default look: no `@<season/holiday>` variant regions, spring selector parts). On: the server's season / holiday becomes the bot's collision season (`shared::worldcol::set_active_season`) and its Overland collision is rebuilt, as a windowed client's `world::seasons` does. | `crates/client/src/net/bot.rs` `headless_season` |
| `OPENHL_BOT_DOORS` | client (headless bot) | on | `0`: as before (a `--headless` bot has no door colliders and predicts walking through a padlocked door the server holds it at: ~25 rollbacks/s while pushing it). On: the server's own door parse (`shared::worldcol::door_defs`) for Overland regions within 40 m; a padlocked door's closed leaf collider blocks while it is locked (its data, then the replicated `NetLocked`). Also off with `OPENHL_DOOR_BLOCKERS=0`. | `crates/client/src/net/bot.rs` `headless_doors`; `crates/shared/src/worldcol.rs` `door_defs` (server `doors.rs` `read_doors` now calls it) |
| `OPENHL_SEASON_GUESS` | client (windowed) | on | `0`: as before (an online client starts in HL's default look and switches when the server's `SeasonSync` arrives; tiers streamed before that, e.g. the launcher's world around the spawn ~75 s before connecting, keep the default look's season-selector collision parts for the session). On: the launcher and `play --connect` start in today's calendar season (UTC, the server's `worldcol::calendar` rule); the sync still wins (a pinned server season). Offline / `level` / previews unchanged. | `crates/client/src/world/seasons.rs` `set_online_session`, `calendar_guess`; `main.rs`; `shared::worldcol::utc_month_day` |

## Added with the baseline frame-time pass (frametime agent, 2026-10-30, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\frametime-protocol.md`; vendored-patch review `scratch\notes\vendor-review-frametime.md`.
The owner plays 1280x720 windowed, High, AutoVsync and saw 24-38 fps; at those settings the frame was GPU-bound by the main
opaque pass. Both vendored patches are on by default since the review fixes (D1, D2, K1, K2) and the review's frozen-clock
capture set; `=0` turns each off.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_PREPASS_DEPTH_READONLY` | client | on (vendored) | `0`: stock Bevy. On: the main opaque / alpha-mask pass does not write depth when the view has a depth or normal prepass and the material is drawn in it (the prepass wrote the same depth; the test stays `GreaterEqual`). A shader that can `discard` while writing depth forces late depth testing, so every masked foliage / heather / grass fragment behind a nearer surface was shaded in full. Kept writing: any pipeline whose compare is not Bevy's `GreaterEqual` (review D2) and any material that pushes `OPENHL_MAIN_DEPTH_WRITE` into its fragment shader defs (review D1: layers `MM_Prop` with `MaskOnDiffuse` < 1 and `MM_Cobweb_Masked` without `Use Packed Texture`, whose main-pass cut-out differs from the prepass's; `LayersKey::main_depth_write`). Frozen-clock captures, 1280x720 High: Grounds p50 18.3 -> 13.0 ms, p95 23.2 -> 16.2 (GPU opaque 12.2 -> 5.4 ms); 1920x1080 p50 32.1 -> 23.2; Lake shore 22.5 -> 18.5; Medium Grounds p50 20.3 -> 14.6. The first launch after switching compiles every main-pass pipeline again. | `vendor/bevy_pbr/src/material.rs` `MaterialPipelineSpecializer::specialize`, `openhl_main_depth_readonly_applies`, `openhl_prepass_depth_readonly`; `crates/client/src/hlmaterial/layers.rs` `main_cutout_differs` |
| `OPENHL_MAT_KEYCHECK` | client | on (vendored) | `0`: stock Bevy. On: a material asset modified without a change to anything specialization reads (`bind_group_data`, alpha mode and cutoff, depth bias, opaque method, transmission, the depth-only flag) no longer re-extracts, re-specializes and re-bins every entity drawing it (the texture streamer modifies materials on every mip swap). A frame's events are folded per material against the start-of-frame hash, and an Added / Loaded material always re-specializes (review K1). A binding that moves slab re-dirties its entities and has its instances' material slot patched in PrepareMeshes the same frame (review K2, `openhl_patch_rebound_material_slots`). Jog route, 1280x720 High: `despecialized` 900-2400 -> 2-150 / frame, MAIN 46 -> 21.5 ms, RENDER 44.6 -> 25.5 ms, p99 194 -> 62 ms. The VRAM audit line counts `modified with an unchanged key so far`. | `vendor/bevy_pbr/src/material.rs` `OpenhlMaterialKeys`, `openhl_fold_material_events`, `openhl_material_spec_hash`, `openhl_dirty_rebound_materials`, `openhl_patch_rebound_material_slots`; `crates/client/src/render/vram.rs` |
| `OPENHL_FOCUS_CATCHUP_CAP` | client | on | `0`: as before. For 2 s after the window regains focus one frame simulates at most 100 ms (6 fixed ticks) instead of the 250-500 ms adaptive cap; the owner's RC55b frames right after a refocus ran 9-17 catch-up ticks each (150-285 ms frames). The skipped time costs at most one rollback. | `crates/client/src/net/mod.rs` `note_focus_regained`, `adapt_catch_up` |
| `OPENHL_CONTACT_SHADOWS` | client | preset | Dev A/B. `0`: no screen-space contact shadows (camera and sun flag); `N`: N march steps (max 64). Changes the view key, so every pipeline compiles again on the first launch. | `crates/client/src/render/mod.rs` `contact_shadow_override` |
| `OPENHL_PERF_HIDE_MASK` | client | off | Dev A/B. `1`: hides every alpha-masked StandardMaterial / layers / wind mesh (their share of the opaque pass). | `crates/client/src/perf.rs` `hide_mask` |
| `OPENHL_UNFOCUSED_CONTINUOUS` | client | off | Dev. `1`: an unfocused window keeps updating continuously. Bevy's default is reactive-low-power at 60 Hz when unfocused, so a capture window (never focused) could not measure a frame under 16.7 ms. | `crates/client/src/perf.rs` |
| `OPENHL_PERF_GPU` (extended) | client | off | `1` now also times every shadow view (`GPU shadow_directional_light_1_cascade_N`, `shadow_spot_light_N`; vendored `view_shadow_pass` span, active only with the diagnostics plugin). | `vendor/bevy_pbr/src/render/light.rs` `view_shadow_pass` |
| `OPENHL_PERF_CENSUS` / `OPENHL_FRAME_PHASES` (extended) | client | off | `tri census:` lines: meshes, triangles and vertices drawn per render view. `frame phases` splits the old `first..postupdate` into `first+preupdate`, `fixed loop`, `update`. | `crates/client/src/perf.rs` `tri_census`, `MAIN` |
| `OPENHL_NPC_COARSE_M` | client | 12 | Beyond this distance (m, 1 m hysteresis) an NPC look's fine joints (face, fingers) are not animated whatever its mesh LOD (frame-time hand-off: 3.3-3.6k joint `Transform` writes a frame standing, 2.1-4.3 ms of transform propagation). `0`: as before (fine joints dropped only at mesh LOD >= 2). | `crates/client/src/net/npcs.rs` `coarse_m`, `rig_detail` |
| `OPENHL_NPC_SEATED_HALF_M` | client | 6 | Seated, eating and ground-sitting NPCs beyond this distance (m) are animated every 2nd frame at most (frame-time hand-off: a full Great Hall's diners inside the 12 m full-rate ring wrote most of the ~4k joint `Transform`s a frame). `0`: as before. | `crates/client/src/net/npcs.rs` `seated_half_m`, `npc_anim_lod` |
| `OPENHL_NPC_COARSE_AB` | client | unset | `<s>` (>= 5): `OPENHL_NPC_COARSE_M` and `OPENHL_NPC_SEATED_HALF_M` flip off and on every `s` seconds in one session (`npcs: coarse ab: on|off` in the log), for A/B runs. | `crates/client/src/net/npcs.rs` `npc_coarse_ab` |
| `OPENHL_VIDEO_PAGE_CPU` | client | off | `1`: as before. Moving-portrait flipbook pages (11 MB of BC1 each) kept their main-world copy after upload although only the canvas material reads them; now loaded `RENDER_WORLD` only. Hogsmeade: CPU-side image data 272 -> 186 MiB. | `crates/client/src/objects/video.rs` `keep_page_cpu` |
| `OPENHL_PREPASS_AUDIT` | client | off | Dev (review check D3). `1`: every frame, counts main-pass entities of prepass-enabled materials that are missing from the prepass phases of the same view; logs `prepass audit:` every 5 s. Streaming jog: 0 entity-frames. | `crates/client/src/perf.rs` `prepass_audit`; `vendor/bevy_render/src/render_phase/mod.rs` `openhl_binned_entities` (read-only accessor) |

## Added with the seat-pin crash fix (seatpin agent, 2026-10-31, after RC57, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\seatpin-crash-protocol.md`. `OPENHL_NPC_SEAT_PIN=0` (above) still turns the seat pin off.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_PHYS_DISABLE_FLAG_FIX` | server | on | `0`: avian 0.7's own behaviour, for A/B only (RC57 crashes: `prepare_contact_constraints` index out of bounds after seated NPCs stand up). On: two observers keep the collider-tree `BODY_DISABLED` proxy flag equal to "the body has `RigidBodyDisabled`" (`Add` sets it, `Remove` clears it). Avian sets it only on `Discard` from `Has<RigidBodyDisabled>`, so it was never set on disable and was set on re-enable; new pairs of a re-enabled body then had their manifolds added to the constraint graph and island twice. | `crates/shared/src/phys_disable.rs`, `crates/server/src/main.rs` |
| `OPENHL_SERVER_FATAL_EXIT` | server | on | `0`: no deadline. On: once a fatal shutdown is under way (a lost nested schedule such as avian's physics step, or the panic cap), the process exits with 101 if it is still up `FATAL_EXIT_S` (10 s) later; follow-on panics while going down are logged as such and do not start a new verdict. Also new (no escape): one crash report per panic (a panic seen on two threads is written once; RC57 interleaved two writes into one file). | `crates/server/src/crash.rs` `guarded_main`, `after_panic`, `report_once` |

## Added with the arrival pass (arrival agent, 2026-10-31, after RC57b, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\arrival-protocol.md`. A debug `/tp` into the Grand Staircase well released the body onto a floor 24 m below, in an interior the windowed client streams only once the body is inside it: ~8 s of predicted falling (a rollback per server update).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_ARRIVAL_RETARGET` | server | on | `0`: as before (release from the pin onto the landing). On: once a player's landing is known (ground loaded, the far-below wait done) and it is more than `transit.arrival_retarget_m` (0.1 m) from the hold's pin (a target in the air, a placement off furniture, a footing), the hold moves to the landing as a new jump (`Transit.seq` bumps even under 1 m), so the owner's curtain prefetches and gates on the ground it will stand on and answers again; both sides then release from the same pin (no release snap). Players only; NPC travellers release as before. | `crates/server/src/transit.rs` `release_held`, `ArrivalRetargeted`, `sync_transit` |
| `OPENHL_ARRIVAL_HOLD` | client | on | `0`: as before (reveal as soon as the server releases). On: a release more than 1 m from the destination the curtain gated on (an older server, an answer timeout, a return to the teleport's start) moves the destination to the released feet and starts the near / ground gates over there; the curtain stays down and the predicted body is held where the server's stands (at rest, while the server's body is still) until they hold, at most `OPENHL_ARRIVAL_HOLD_CAP_S` (default 20) s after the release. | `crates/client/src/transit.rs` `gates`, `pin_predicted` |
| `OPENHL_ARRIVAL_HOLD_CAP_S` | client | 20 | Seconds after the release the arrival hold above waits at most (then reveals with a warning). | `crates/client/src/transit.rs` `TransitSettings::arrival_hold_cap_s` |
| `OPENHL_ARRIVAL_BODY_FOCUS` | client | on | `0`: as before (the curtain's stream focus is the destination's feet). On: it is the held body's point (feet + float height), which is what the streamer, the area volumes, texture and LOD focus read as "the player" once released. Room volumes start at their floor: with the feet as focus, a landing on `hwi_slytherin_int`'s floor sat in the dungeon volume under it and the room was only wanted after the reveal. | `crates/client/src/transit.rs` `curtain`, `TransitSettings::body_focus` |

## Added with the curfew catch pass (curfew agent, 2026-10-31, after RC57b, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\curfew-protocol.md`. Also new (log only, no escape): the `school: curfew trace` line names a catch channel in progress (`CATCHING by <watcher> 1.9/3.0 s[, unseen 0.2 s]`) or the watchers that lost the student (`lost by <watcher> 8 s`).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_CURFEW_ROW_FIX` | server | on | `0`: as before. The caretaker Gladwin Moon and his cat share one suspicion row per student; on, the row decays once a tick and only when neither of them sees or hears the student. Before, the eye that didn't perceive decayed the row the other one was raising: Moon seeing a student 7 m away reached 15 suspicion after 1 s instead of 30 (the cat behind him can't see that far), so he caught only within ~10 m. | `crates/server/src/school/curfew.rs` `row_fix`, `tick` (perception) |
| `OPENHL_CURFEW_HOLD_CATCHER` | server | on | `0`: as before. During a catch channel the catching watcher's body stops and turns to the student (its walk input is overridden in `PostUpdate`, after the population's `steer`); it walks on when the channel ends. Before, a patrolling prefect walked on along his route mid-channel: the curfew repro had the Hufflepuff prefect start a catch at 1 m, walk 9 m on and turn a corner 2.9 s into the 3 s channel, so a student who never moved "escaped". | `crates/server/src/school/curfew.rs` `hold_catchers`; `crates/server/src/school/mod.rs` (PostUpdate) |

## Added with the PvP bots pass (pvpbots agent, 2026-10-31, after RC57b, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\pvpbots-protocol.md`. The RC57 gate's duel bots fought 480 s without a KO: ~65 % of casts missed because a player's spell leaves the wand HL's `FireWand` delay (0.2-0.4 s) after the press, and neither the cast direction nor the bots' lead accounted for it.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_AIM_FROM_FIRE_ORIGIN` | client | on | `0`: as before (the cast direction is the press-time wand-to-aim line). On: the direction runs from where the bolt will leave the wand (`fire_origin`: the body moved on through the wind-up) to the aim point, so a moving caster's bolt passes through what the crosshair was on instead of beside it by the caster's own wind-up travel (~1.5 m strafing at a jog). An aim point at or behind the moved wand keeps the press line. Affects every player's casts; the server takes the direction as sent. | `crates/client/src/net/combat.rs` `aim_from_fire_origin`, `send_casts` |
| `OPENHL_BOT_PVP_BRAIN` | client (bots) | on | `0`: the RC57 `duel` / `hunt` brains. On: a bot leads a moving target by the spell's wind-up plus its flight (was the flight alone, ~0.1 s), with PvP consent on the `duel` brain targets only players `pvp_allowed` lets it hurt (both duelling, or a Contested dungeon) instead of the nearest player, and the wander scripts (`random`, `duel`, `hunt`) re-anchor where a teleport put them (a jump of more than 10 m in a frame: `/tp`, `/dungeon send`, a respawn) instead of walking back toward their first spawn point. | `crates/client/src/net/bot.rs` `lead_point`, `bot_pvp_brain`, `duel` |
| `OPENHL_PHYS_STARTED_GEN_FIX` | server | on | `0`: avian 0.7's own. On: after each narrow phase, `STARTED_GENERATING_CONSTRAINTS` is cleared on every active contact pair. Avian's "started touching" branch adds a pair's manifolds but leaves that flag set, so a pair that began generating constraints while not touching, or in the step it began touching, had its manifolds and island link added a second time at its next manifold-count change (the RC57 solver panic's mechanism). Only live route found: the stale `BODY_DISABLED` flag that `OPENHL_PHYS_DISABLE_FLAG_FIX` fixes; this guard holds the RC57 sequence on its own. | `crates/shared/src/phys_disable.rs` `clear_started_generating` |

## Added with the client main-thread pass (mainthread agent, 2026-10-31, after RC57b, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\mainthread-protocol.md`. On the Grounds ~70 % of the ~3.6k joint `Transform` writes a frame were looping level props and armour idles (not NPCs), and UI layout walked the whole HUD every frame.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_PROP_ANIM_SEEN` | client | on | `0`: as before (every looping prop within its draw distance and every armour idle within 30 m is posed every frame). On: a looping prop or armour idle none of whose meshes any view (camera or shadow cascade) drew last frame, whose bounds (grown 25 % + 1 m) are outside the camera frustum and which is more than 8 m from the camera is not posed: its clip stops, so `animate_targets` and transform propagation leave its joints alone. Its pose is a pure function of the shared clock (and the object id), so it is exact again the frame it is seen. | `crates/client/src/objects/behave.rs` `PropSeen`, `drive_anims`; `crates/client/src/objects/magic.rs` `armour_idle` |
| `OPENHL_PROP_FAR_STOP` | client | on | `0`: as before. On: a looping prop past its distance budget (`cull_radius("animated")`) and an armour idle past 30 m stop their clip instead of leaving it active and paused. The pose is unchanged; before, `animate_targets` re-applied that same pose to every joint every frame, which on the Grounds was ~2.3k of ~3.6k joint `Transform` writes (five Merlin Trial vine rigs ~490 m away, whose drive was skipped by distance but whose paused clips stayed active). | `crates/client/src/objects/behave.rs` `drive_anims`, `far_stop_enabled`; `crates/client/src/objects/magic.rs` `armour_idle` |
| `OPENHL_UI_LAYOUT_GATE` | client | on | `0`: Bevy's UI layout every frame. On: `UiSystems::Layout` runs only on a frame where a layout input changed (`Node` by value, `ContentSize`, render target, `UiTransform`, `ScrollPosition`, `Outline`, `LayoutConfig`, `IgnoreScroll`, the UI hierarchy, `UiScale`, removals), and at least once a second. The minimap icons no longer rewrite identical `Node` / colour / `Visibility` values; also with the gate on, compass beacons are placed on whole pixels (Bevy rounds layout to pixels anyway) and the play readout (top-left speed / position text) refreshes at 10 Hz instead of every frame. | `crates/client/src/hlui/layout_gate.rs`; `crates/client/src/hlui/minimap_icons.rs`; `crates/client/src/hlui/hudextra.rs` (beacons); `crates/client/src/play.rs` `hud` |
| `OPENHL_TRIAL_VINES_HOLD` | client | loop | Unset / `0`: as before (the Merlin Trial vine pieces, `BP_Sphinx_Puzzle_*` parts other than the Lumos / pulley trials, loop HL's one-shot grow clip `VFX_SK_MerlinPuzzle_Vines_*` forever). `end`: they hold the clip's last frame; `start`: its first. Either hold removes the ivy over the trial stones (sheet `scratch/mainthread/sheets/trial_vines.png`), so it is opt-in pending an owner decision. Five of them (308-708 joints each) were ~2.3k of the Grounds' ~3.6k joint `Transform` writes a frame, ~490 m away. | `crates/client/src/objects/behave.rs` `trial_vines_hold`, `HoldPose`, `bind_skeletal` |
| `OPENHL_SPELLVFX_IDLE_SKIP` | client | on | `0`: `draw_effects` runs its full pass every frame. On: with no live (unculled) effect and nothing drawn by the last full pass, it returns at once. | `crates/client/src/spellvfx/render.rs` `draw_effects` |
| `OPENHL_LOD_PARK_MARGIN` | client | `30,0.3` | `<min m>,<fraction>`: the margin past a tier part's `VisibilityRange` before `lodpark` parks it (max of the two). Smaller = fewer out-of-range parts walked by every view's visibility pass. The `lodpark:` log line now also counts live ranged parts outside their range. | `crates/client/src/world/lodpark.rs` `margin`, `parse_margin` |

## Added with the scene-cost pass (scenecost agent, 2026-10-31, after RC57b, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\scenecost-protocol.md`. Vendored `bevy_pbr` volumetric fog. Both switches were opt-in until the vendor review (`%LOCALAPPDATA%\OpenHL\scratch\notes\vendor-review-fog.md`, 2026-10-31), which turned them on by default: Hogsmeade 1920x1080 Ultra fog 9.5 -> 1.8 ms GPU in-session, sheets at noise level, lighting within 0.07 stop of RC57b; `=0` restores the stock pass. In-session A/B, Hogsmeade Sat 09:30, 1280x720 High: fog GPU 4.0-4.15 ms stock, 2.3 ms with `FAST`, 0.79 ms with `FAST` + `HALF` (night 2.53 -> 0.63 ms); frozen-frame sheets (Hogsmeade day / night, Forbidden Forest, Great Hall) differ from stock by less than stock differs from itself.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_VOLFOG_FAST` | client | on (vendored; default since the fog vendor review 2026-10-31) | On: the fog shader is compiled with `OPENHL_FOG_FAST`: one raymarch per fog volume instead of one per volumetric directional light plus one for the local lights (each re-evaluated the step's density, HL noise or ground-fog graph and extinction), and the listed volumetric point / spot lights culled per pixel by a ray / range-sphere test before the march (a light the ray never enters adds exactly 0 at every step). Same terms per step; only the floating-point summation order differs. `0`: the stock march. The stock cluster loop (no light list, `OPENHL_VOLFOG_LIST=0` or > 16 lights) keeps the stock path either way. | `vendor/bevy_pbr/src/volumetric_fog/volumetric_fog.wgsl` (`OPENHL_FOG_FAST` block, `openhl_fast_directional`, `openhl_fast_local`); `render.rs` `openhl_volfog_fast`, `VolumetricFogPipelineKey::openhl_fast` |
| `OPENHL_VOLFOG_HALF` | client | on (vendored; default since the fog vendor review 2026-10-31) | On: the fog volumes are raymarched at half resolution into an Rgba16Float target (in-scatter, background transmittance; each volume blended as the stock pass blends it onto the view) and composited onto the view with a depth-aware upsample (bilinear neighbours whose depth matches, else the nearest-depth one). Views with MSAA keep the full-resolution pass; while the half pipelines compile the frame draws at full resolution. The march and the composite share one block depth (nearest of each 2x2, `openhl_block_depth`; review fix H1), and the half path runs only for views whose viewport covers the target. `0`: stock. | `volumetric_fog.wgsl` (`OPENHL_FOG_HALF`), `openhl_fog_composite.wgsl`; `render.rs` `openhl_volfog_half`, `OpenhlFogHalfTexture`, `OpenhlFogCompositePipeline`, the node's half path; `mod.rs` |
| `OPENHL_VOLFOG_AB` | client | unset | `<s>` (>= 5): the fog alternates every `s` seconds between the configured switches above and a baseline (`volumetric fog: ab: configured|baseline` in the log), for in-session A/B timing. | `render.rs` `openhl_volfog_ab`, `openhl_volfog_mode` |
| `OPENHL_VOLFOG_AB_BASE` | client | stock | What stays on in the A/B's baseline phases: `fast` or `half` (unset = stock). | `render.rs` `openhl_volfog_ab` |

## Added with the pipeline warm-up pass 2 (warmup2 agent, 2026-10-31, after RC57b, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\warmup2-protocol.md`. The pipeline log is diagnostic only (vendored `bevy_render` / `bevy_pbr` patches that log and draw nothing differently; off by default).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_PIPELINE_LOG` | client | off | `1`: every pipeline compile logs `pipeline: compiled #<id> in <ms> (<shader>, <driver>) \| frames queued / start / done \| in flight \| label \| variant \| defs`; every main-view key change logs `pipeline: view <view> key changed at frame <n>: added <bits>, removed <bits>`; and the first entity each pipeline was specialized for logs `pipeline source: #<id> <main\|prepass\|shadow> <view> \| <entity\|warm-up proxy\|warm-up probe> material <type> hl "<HL material>" name "<name>" owner "<parent>" [skinned] \| key <mesh key>`. Join by id: `scratch\warmup2\tools\pipesum.py`. | `vendor/bevy_render/src/render_resource/pipeline_cache.rs` (`openhl_pipelines::log_enabled`, `FRAME`, `note_queued`, the compile line); `vendor/bevy_pbr/src/material.rs` (`openhl_pipeline_sources`), `prepass/mod.rs`, `render/light.rs`, `render/mesh.rs` (view key line); `crates/client/src/render/warmup.rs` `log_pipeline_sources` |
| `OPENHL_WARMUP2` | client | on | `0`: the perf hitch pass's warm-up (avatar keys only in `warm_avatar_keys.txt`, ghost pieces not proxied, layers / surfaces variants that differ only in their extension key deduplicated into one proxy). On: ghost pieces (`net::npcs::GhostMaterial`, skinned alpha blend) and skinned meshes under a plain `StandardMaterial` (Hogsmeade's cats and owls, the field-guide parchment, glasses) get synthetic skinned proxies as avatar pieces do; a ranged proxy gets a cross-fading `VisibilityRange` like every tier part's, so it compiles the parts' `VISIBILITY_RANGE_DITHER` variant (the old abrupt range warmed a variant no ranged part draws with); a key carries its extension's pipeline bits (layers wind / foliage / imposter / main-pass depth write, surfaces projected / river); and every key any family drew (standard, wind, surface, layers, avatar, ghost) is written to `<home>\cache\gpu\warm_keys.txt` (this session's first, at most 1024, rewritten at most every 10 s) and replayed at the next launch behind the loading screen on a synthetic one-triangle mesh with the key's attribute set under a material rebuilt from the key (keys whose rebuilt material would not reproduce them are skipped and counted in the `warmup:` line). The old avatar file is read once for migration. | `crates/client/src/render/warmup.rs` `warmup2_enabled`, `manifest_path`, `layers_ext_bits`, `surface_ext_bits`, `replay_material`, `collect`, `spawn_proxies` |
| `OPENHL_GOVERNOR_KEEP_VIEW_KEY` | client | on | `0`: a hardware-governor step (`hw governor: ... quality Medium -> Low`) applies the lower tier's whole camera preset, as before. On: the camera keeps the view-key settings of the last tier the player / detector chose (MSAA, AA method, SSAO, contact shadows, shadow filter), so no mesh re-specialises; the tier's other knobs (texture pool, mip bias, stream radius, shadow map sizes and cascades, env map size, LUTs, far plane) still step down. The courtyard storm's 43 fps outlier (scenecost r6) was this step: SSAO off + Gaussian -> Hardware2x2 changed the main view key mid-play and 107 pipelines compiled in play (2-16 s each on a cold driver cache, 30+ s of 40-50 ms frames). Logged as `render: governor tier ... keeps the ... view key`. | `crates/client/src/render/mod.rs` `governor_keeps_view_key`, `view_key_preset`, `apply_cameras` |

## Added with economy Stage A (econ-stageA agent, 2026-10-31, after RC57b, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\econ-stageA-protocol.md`; design `docs/design/economy.md` §10 Stage A. Server only. Every switch below restores the pre-Stage-A behaviour of its part; the econ sim (`crates/server/src/economy/sim.rs`) runs with all of them set as its "before".

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_ECON_LEDGER` | server | on | `0`: `audit_log.kind` for gold is inferred from the 30 s inventory diff again (`buy` / `sell` / `loot` / `gold` / `change`, or the one pushed reason). On: every gold change is recorded with its reason by `economy::credit` / `debit` and written as one exact row per reason (`quest`, `happening`, `chest`, `dungeon_purse`, `sell`, `buy`, `floo`, `fine`, `exam_fee`, `pvp`, `bank`, `admin`, `plugin:<id>`), with any unexplained remainder under the inferred kind. | `crates/server/src/economy/ledger.rs`; `persist.rs` `audit_diff_ledger` |
| `OPENHL_ECON_PRICE_SCALE` | server | on | `0`: HL's raw shop prices (`EconomyValue`, 10 g floor; `SellPrice`), Floo Powder 12 / 20 g, HL loot Knuts unscaled, Contested KO cap 200. On: HL prices ÷ `economy.price_divisor` (5; floor `economy.price_floor` 2, sell floor 1), Floo `economy.floo_price_hogsmeade` / `_castle` (6 / 9 g), chest Knuts ÷ 5 (quest gold is ours and unscaled), KO cap `dungeon.pvp_drop_cap` (40). | `crates/server/src/economy/mod.rs` `buy_price`, `sell_price`, `floo_prices`, `loot_coin`, `pvp_cap`; `inventory.rs` `ItemCatalog`; `dungeon_world.rs` `pvp_drop_with` |
| `OPENHL_ECON_BUYBACK_CAP` | server | on | `0`: any shopkeeper buys any gear, at full price, without limit. On: gear sells only to a shop that stocks gear; per account per UTC day the buy-back pays full price up to `economy.buyback_daily` (60 g), then `economy.buyback_over_frac` (10 %), at most `economy.buyback_daily_max` (100 g) in all (store table `economy_daily`). | `economy/mod.rs` `buyback`, `pay_sale`, `EconomyDaily`; `inventory.rs` `sale_refusal`, `handle_sell` |
| `OPENHL_DUNGEON_PURSE_DAILY` | server | on | `0`: every dungeon cycle pays its purse and Knuts, and `dungeon.loot` at its default is the old table (T1 8–20 … T5 60–140, caches × 3, +2 rolls, Legendary bonus pool). On: gold only in an account's first cycle of a dungeon per UTC day and in at most `dungeon.purses_daily` (2) dungeons a day; later cycles' Knuts become one more band-material roll; the new table (T1 2–4 … T5 12–28, caches × 1.5, +1 roll, bonus pool = HL gear-trait recipes and beast by-products + Legendary at weight 5). Also the property `dungeon.purse_daily`. | `dungeon_loot.rs` `LootConfig::default` / `legacy` / `load_with`, `goods_only`; `dungeon_world.rs` `chests`; `economy/mod.rs` `EconomyDaily::purse` |
| `OPENHL_ECON_CHEST_COIN_ACCOUNT` | server | on | `0`: an Overland chest's Knuts are paid to every character that opens it. On: once per account (an alt gets the gear, not the coin); the account's claims are loaded at join. Also the property `economy.chest_coin_per_account`. | `economy/mod.rs` `AccountChests`; `inventory.rs` `grant_chest_loot` |
| `OPENHL_ECON_FLOO_UNTRADEABLE` | server | on | `0`: Floo Powder can be deposited in the Gringotts vault (and so moved between an account's characters). On: refused ("Floo Powder can't be stored"); shops never bought it. Stage D's trade window and Owl Post must call `economy::untradeable`. | `economy/mod.rs` `untradeable`; `bank.rs` `apply` |
| `OPENHL_ECON_CHALLENGE_GOLD` | server | on | `0`: an HL challenge tier with no gear reward pays 50 × (tier + 1) g. On: `quests.challenge_gold_per_tier` (20) × (tier + 1). Read at startup. | `quests/content.rs` `challenge_gold` |

## Added with economy Stage B (econ-stageB agent, 2026-10-31, after RC57b, protocol 0034 with Stage D)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\econ-stageB-protocol.md`; design `docs/design/economy.md` §2, §6.5, §10 Stage B. Server switches; the client needs none (a server with `OPENHL_SHARED_NODES=0` never sends a node at stock 0). The Stage B sim (`crates/server/src/gathering/sim.rs`) runs the same nodes with `NodeRules::OFF` as its "before".

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SHARED_NODES` | server | on | `0`: every gathering node is per player again (your own regrowth timer, HL's yield: Moonstone 3/2/1, forageables 1; `gathering.forage_respawn_s` 600 s, wild plants HL's `RegrowthTimeSec`), no regional tile yield, no Contested yield. On: inside `gathering.allowance_regions` (castle, Hogsmeade, the valley) nodes stay per player with `shared_regrow_s.allowance_s` (1,800 s) and yield 1; everywhere else (the Wilds, Contested regions, dungeons) a node holds `gathering.node_stock` picks for everyone (forageables 2, wild plants 1, Moonstone A/B/C 3/2/1, Contested 4/3/1) that grow back one at a time (`gathering.shared_regrow_s`: forageables 900 s, Moonstone 1,800 s, wild plants HL × 2), saved in the store's `node_state` (migration 11); a pick gives the tile yield (HL `TileForegeableSpawning`, top quarter of a category's tiles: 2) × 2 in Contested ground. Without HL region outlines the whole Overland is the ring. | `crates/server/src/gathering.rs` `act`, `NodeDef`, `build_placements`; `gathering/stock.rs`; `gathering/regions.rs` `RegionIndex` |
| `OPENHL_NODE_SEASONS` | server | on | `0`: shared nodes ignore the season, rain and full moon. On: `gathering.season_mods` (economy.md §2.2: spring plants ×0.75 and Dittany/Knotgrass/Mallowsweet +1; summer Lacewing ×0.75, Horklump ×1.25; autumn Leaping Toadstool and Fluxweed +1; winter outdoor wild plants dormant, Moonstone ×0.75, Ashwinder Eggs +1; rain Leech Juice and Horklump ×0.5, Lacewing ×1.5; full moon Fluxweed +1) from `seasons::ServerSeason`, `weather::WeatherDirector::wet` and the real moon at game night. | `gathering/stock.rs` `SeasonMods`, `Climate`; `gathering.rs` `tick_climate` |
| `OPENHL_CONTESTED_REGIONS` | server | on | `0`: only dungeons are Contested (as before). On: `gathering.contested_regions` (`ForbiddenForestRegion`, `NorthSwamp`, `SouthSwampRegion`) are Contested ground: shared nodes there yield × 2 with bigger Moonstone deposits, a player standing there is tagged `ContestedGround` (a "Contested ground" notice on the way in, "You leave Contested ground" on the way out), PvP consent (`combat.pvp_consent`) treats it like a dungeon, and a knock-out there takes the Contested purse share. Also the property (an empty list = only dungeons). | `gathering/regions.rs` `zone_of`, `tag_players`, `ContestedKo::place`; `combat.rs` `consent_gate`, `receive_casts`, `step_projectiles`; `dungeon_world.rs` `contested_pvp` |
| `OPENHL_PVP_MATERIAL_DROP` | server | on | `0`: a Contested knock-out takes only the purse share (10 %, at most 40 g), as before. On: also `gathering.ko_material_frac` (25 %, rounded down) of one random raw-material stack (HL `ItemType` Forageable, PlantByProduct, EnemyDrop, Resource; never gear, potions, recipes, seeds, by-products or beasts), at most `gathering.ko_material_cap` (10), straight to the victor; both characters are written in one store transaction with paired `pvp` audit rows (detail `ko:<other character id>`). | `gathering/regions.rs` `material_share`, `ContestedKo::take_material` / `commit`; `store/nodes.rs` `commit`; `dungeon_world.rs` `contested_pvp` |
| `OPENHL_DUNGEON_NODES` | server | on | `0`: gathering nodes in dungeon maps are skipped (as before: the Haunted Shop's 51 wild Mandrake were unreachable). On: nodes in a dungeon's maps (matched to HL's `DungeonEntrances` keys by folder or map name) stand in that dungeon's own frame, replicate only in its room, and are shared and Contested. | `gathering.rs` `dungeon_of`, `build_placements`, `stream_nodes`, `Placements::node_in` / `near_in` |

## Added with economy Stage D (econ-stageD agent, 2026-10-31, after RC57b, protocol `0x4f484c5f4d330034`, bumped for the wave with Stage B)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\econ-stageD-protocol.md`; design `docs/design/economy.md` §6.1, §6.2, §9, §10 Stage D. Store migration 12 (`trades`, `mail`, `mail_items`). With both set, nothing can change hands between characters except through the Gringotts vault, as before Stage D.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_TRADE` | server | on | `0`: no trade window (every `TradeRequest` refused: "trading is closed on this server"). On: invite a player by name within `trade.range_m` (5 m), same world, neither knocked out nor hit within `floo.combat_lock_s`; up to 8 carried stacks + galleons a side; both *Accept* → 3 s freeze → both *Confirm*; both inventories, paired `audit_log` rows (kind `trade`, detail `trade <id> with <character id>`) and the `trades` row (id = idempotency key) in one store transaction; cancelled on moving `trade.move_cancel_m` (2 m), leaving range or world, a hit, a KO or a disconnect. HL quest / curriculum / systemic items, the House Token and Floo Powder (`OPENHL_ECON_FLOO_UNTRADEABLE`) are refused. Cheats ledger: `trade_rate`, `trade_invalid`, `trade_flag` (≥ 50 g for nothing, flagged not blocked). | `crates/server/src/trade.rs`; `store/trade.rs` `commit_trade`; client `hlui/trade.rs` |
| `OPENHL_OWLPOST` | server + client | on | Server `0`: no Owl Post (every `MailRequest` refused). Client `0`: the Field Guide's Owl Post button stays hidden (as before). On: letters (≤ 500 chars, ≤ 4 stacks + galleons, optional Cash on Delivery) to any character by name, sent from HL's Owlery (`HOG_Owlery`) or the Hogsmeade Post Office (`HM_PostOffice`, `owlpost.offices`) within `owlpost.range_m`; postage `owlpost.postage_letter` 2 g + `postage_per_stack` 1 g + `cod_pct` 2 % (ledger `postage`, a sink); delivered after `owlpost.delivery_game_min` (60 game minutes ÷ `clock.scale`); parcel and gold leave the sender in the transaction that writes the letter and reach the recipient in a conditional collect transaction (COD galleons go back as a new letter in the same transaction); uncollected letters go back after `owlpost.expiry_days` (7); `owlpost.inbox_max` (40) waiting per character; no galleons from characters under `owlpost.gold_min_playtime_h` (5 h). Cheats ledger: `mail_rate`, `trade_invalid`, `trade_flag`. | `crates/server/src/owlpost.rs`; `store/trade.rs` `commit_mail`, `expire`; client `hlui/owlpost.rs`, `hlui/fieldguide.rs` |

## Added with economy Stage C (econ-stageC agent, 2026-10-31, after RC57b, protocol `0x4f484c5f4d330035`, bumped for the wave with Stage E)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\econ-stageC-protocol.md`; design `docs/design/economy.md` §3, §3.2, §4, §4.3, §10 Stage C. Store migration 13 (`craft_jobs.uses_left/fertilised`, `beasts.fed_until/brushed_until`, `plots`, `generators`, `vivarium`). Server switches (`plots::HusbandryRules`); the client needs none. All `=0` together = the crafting rules before Stage C (the Stage C sim's "before", `cargo test -p server stage_c -- --nocapture`).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SEED_HARVESTS` | server | on | `0`: a planted seed regrows forever (HL's `IsMultiHarvestable`, as before), whatever the pot was planted with; no wild seed drops. On: a seed gives `plots.seed_harvests` harvests (3; Mandrake, Chomping Cabbage, Tentacula 1), the last one empties the pot (pots growing at migration 13 get a fresh seed's 3); picking a wild herb drops its seed `plots.wild_seed_chance` (10 %) of the time (not the combat plants). | `crates/server/src/plots.rs` `plant`, `harvest`, `wild_seed`; `gathering.rs` `act` |
| `OPENHL_PLOTS` | server | on | `0`: no Room of Requirement plot (`ROR_PLOT_STATION` refused) and no generators. On: inside the Room (world `Sanctuary`; `plots.require_room`) a week's rent (`plots.rent`: 6 pots for 20 Moonstone + 10 g, 12 pots for 50 Moonstone + 25 g; ledger `plot_rent`) gives a plot worked like a potting table; an unpaid plot stops growing (its timers move on by the unpaid time when paid again); HL's four generators (`SanctuaryItemGeneratorData`) conjured once for Moonstone (`plots.generators`) and run on HL's timers from an input (Composter: 1 Vivarium dung → `Fertiliser`; Chopping Station: 2 Mallowsweet → a `SANCT_ChoppingStation` herb; Material Refiner: 4 Wolf By-product → HL's `RONE_Materials`, 10 Moonstone; Hopping Pot, Year 5: a potion's ingredients → that potion). | `plots.rs` `pay_rent`, `plot_pots`, `conjure`, `run_generator`, `collect_generator`; `gathering.rs` `act`, `pots_for` |
| `OPENHL_VIVARIUM_NEEDS` | server | on | `0`: beasts make HL's by-products every cycle with no care, no dung, no pens or licence (`gathering.max_beasts` 24 caps the collection), no breeding (as before). On: a cycle yields only if the beast was fed for it (1 `CreatureFeed` or `Mallowsweet_Byproduct`, `vivarium.feed_items`) and brushed within `vivarium.brush_s` (1 day; HL's `CreaturePettingBrush`, given with the first beast); an unfed beast stops after the cycle it is in, and feeding starts a fresh cycle; each yielding beast leaves 1 dung for the Composter; `vivarium.pens` per HL biome (4, +4 per expansion for 40 Moonstone + 30 g, ledger `pen`); a Beast-keeping licence (`vivarium.licence`: 60 g, Year 2+, ledger `licence`) above 4 beasts; licence holders breed two adults → HL's `<Species>Offspring` after `vivarium.breed_s` (2 h), coloured by `CreatureColorVariationBreeding`. Feeding, brushing, breeding and pens are done inside the Room; by-products are collected there or anywhere in the Overland. | `crates/server/src/vivarium.rs` `collect`, `feed`, `brush`, `breed`, `can_keep`, `buy_licence`, `expand_pen`; `gathering.rs` `capture_outcomes` |
| `OPENHL_POACHER_FENCE` | server | on | `0`: no fence. On: within `vivarium.fence.reach_m` (15 m) of an HL poacher camp (camp spawners with `DW_Poacher_*` members), beast by-products sell for `price_mul` (1.5) × the scaled shop price (ledger `fence`) from a server-wide `budget_daily` (300 g a UTC day, kept in `world_state`), no per-player cap; each sale has a `patrol_chance` (20 %) Ministry patrol: a `fine_per_year` × Year fine (25 g, ledger `fine`), −`house_points` (10) and a `DarkFlag` for `dark_s` (30 min; server-side, nothing shows it yet), in the same transaction as the sale. | `vivarium.rs` `FenceSpots`, `fence_deal`, `fence_sales`; `gathering.rs` `handle_requests`; `main.rs` (camps) |
| `OPENHL_POACHER_RAIDS` | server | on | `0`: the happenings rotation has no poacher raid (as before). On: a `PoacherRaid` happening (`vivarium.raid`: 30 min) pitches HL poachers (3 grunts, 2 soldiers, a captain via the enemies console's new `/spawn <id> <n> at:<x>,<y>,<z>`) by a den; dens within 150 m refuse captures and refill after 3,600 s instead of `beasts.den_refill_s`; 6 poacher defeats by anyone reach the goal: the dens refill at once and everyone who took part gets 10 house points (no gold; the Brood & Peck commission is Stage E). | `crates/server/src/quests/happenings.rs` `Kind::PoacherRaid`; `vivarium.rs` `raid_tick`, `DenLock`; `beasts.rs` `den_spawns`, `captures`; `enemies.rs` `/spawn ... at:` |


## Added with economy Stage E (econ-stageE agent, 2026-10-31, after RC57b, protocol `0x4f484c5f4d330035` with Stage C)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\econ-stageE-protocol.md`; design `docs/design/economy.md` §6.3, §6.4, §7, §9, §10 Stage E. Store migration 14 (`orders`, `fills`, `price_history`, `vendor_stock`, `commissions`, `commission_days`, `commission_accounts`). Wire: `exchange::ExchangeRequest` / `ExchangeSync`, `QuestKind::Commission`, `QuestAction::Deliver` (under C's 0035). All four `=0` together = the economy before Stage E (fixed prices, infinite stock, no Exchange, no commissions, no market events).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_LIVING_PRICES` | server | on | `0`: every shop line has a fixed price and infinite stock, and goods sell under the old rules (HL's `Sellable` items only, anywhere). On: lines of raw materials, seeds, by-products, potions, Moonstone and Fertiliser (HL `ItemType` `Forageable`, `PlantByProduct`, `PlantUsable`, `EnemyDrop`, `BeastByProduct`, `PotionUsable`, `Recipe_Plant`, `Resource`, `SanctuaryItem`) hold `economy.stock_target` (40; `stock_target_rare` 10 for combat plants and rare by-products) and restock target/24 an hour; each unit costs the scaled HL price × clamp((target/stock)^0.5, `price_min_mul` 0.7, `price_max_mul` 2.5); such goods sell only to a shop that stocks them, at `sellback_frac` (25 %) of its current price, through the account's daily buy-back, up to `stock_max_mul` (4) × target on the shelf; `VendorLine.stock` carries the real stock; stock is saved every `stock_save_s` (30 s) and restocks for the time a restart took. | `crates/server/src/economy/stock.rs`; `inventory.rs` `handle_vendor_open`, `handle_buy`, `handle_sell`, `live_lines` |
| `OPENHL_EXCHANGE` | server | on | `0`: no Gringotts Exchange (every `ExchangeRequest` refused: "the Exchange is closed on this server"; also closed when `OPENHL_OWLPOST=0`, since it delivers by owl). On: an order book per item at the goblin banker's counter (`bank.banker_location`, within `exchange.counter_m` 6 m) or by owl from the Owlery (+`exchange.owl_order_fee` 2 g, ledger `postage`): limit buys (galleons in escrow, ledger `exchange`) and sells (items in escrow), price-then-time matching at the resting price, partial fills, never against the same account; 1 % listing fee (min 1 g, ledger `exchange_fee`, kept on cancel); the goblins' tax on each sale `exchange.tax_permille` 50 ‰ (25 ‰ on Saturdays, `market_day_tax_permille`; 70 ‰ during Goblin Unrest, `unrest_tax_permille`; audit `exchange_tax` on the seller); fills, cancels and expiries reach both sides as Owl Post letters (kind `exchange`, from "Gringotts", never returned); `max_open_orders` 20 per account; orders lapse after `expiry_days` 7; prices within `band_low` 0.25 × – `band_high` 4 × the reference (the scaled HL price, or the 7-day traded median after `median_min_trades` 20); one account holds at most `max_listed_share` 25 % of an item's sell book beyond `listed_free_units` 20. Every change to the book is one store transaction with the placer's inventory. Cheats ledger: `exchange_rate`, `exchange_band`, `trade_invalid`. `/economy item <id>`, `/economy escrow`. | `crates/server/src/economy/exchange.rs`; `store/exchange.rs` `commit`; client `hlui/exchange.rs` |
| `OPENHL_COMMISSIONS` | server | on | `0`: no commission board. On: every UTC day the Hogsmeade shopkeepers post `economy.commissions` (J. Pippin: Maxima, Focus, Thunderbrew; the Magic Neep: Mallowsweet, Knotgrass; Dogweed and Deathcap: Mandrake, Tentacula; Brood and Peck: Puffskein, Kneazle; Gladrags and Tomes and Scrolls: Moonstone; Spintwitches: Fwooper, Jobberknoll by-products) plus the day's market-event orders, sized to a budget of `commission_budget_per_active_hour` (40 g) × yesterday's active player-hours (at least `commission_min_active_hours` 2); each unit pays `commission_pay_mul` 1.2 × the scaled price (× `commission_market_day_mul` 1.5 on Saturdays), plus a house point per `commission_hp_per_units` 5; delivered at the shop (`/deliver`, `QuestAction::Deliver`), first come, one account at most `commission_account_share` 50 % of an order; a delivery is stored only while the order has room and the day's paid total stays within the budget (one transaction with the inventory, ledger `commission`). Shown on the quest screen as `QuestKind::Commission` with a `Matcher::Deliver` objective. Cheats ledger: `commission_rate`. `/economy market`. | `crates/server/src/quests/commissions.rs`; `quests/model.rs` `Matcher::Deliver`; `store/exchange.rs` `deliver` |
| `OPENHL_MARKET_EVENTS` | server | on | `0`: no market events. On: one UTC day in `economy.market_event_chance` (35 %) rolls Dragon Pox Scare (1 day: Pippin's Wiggenweld stock to 0, a Wiggenweld commission at 3 × pay), Troll Season (2 days: Troll Mucus stock 3 × target everywhere, an Invisibility commission) or Goblin Unrest (1 day: Exchange tax 70 ‰); Halloween and Christmas follow HL's calendar (`seasons`) with themed commissions; the Full Moon (`gathering::Climate`) posts a Mooncalf commission; the Ashwinder incursion happening posts an Edurus commission; Stage C's poacher raid raises by-product prices 50 % and posts Brood and Peck commissions. | `crates/server/src/quests/happenings.rs` `MarketEvent`, `MarketEvents`; `quests/commissions.rs` `tick_board`; `economy/stock.rs` `apply_effects` |
| `OPENHL_CHECK_HARVEST_RATE` | server | on | `0`: the `harvest_rate` check is off. On (§9 bots): more than `cheats.harvest_rate_per_h` (120) gathering picks in each of `cheats.harvest_rate_hours` (2) consecutive real hours is counted once per hour in the cheats ledger (logged, not blocked). Counted from the quest engine's harvest events. | `crates/server/src/cheats.rs` `note_harvest`; `quests/mod.rs` `process` |
| `OPENHL_CHECK_COMMISSION_RATE`, `OPENHL_CHECK_EXCHANGE_RATE`, `OPENHL_CHECK_EXCHANGE_BAND` | server | on | `0`: that check is off. On: more than `cheats.commission_rate_per_min` (10) deliveries a minute (the rest refused), more than `exchange.requests_per_s` (4) Exchange requests a second (dropped), and orders priced outside the band, are counted in the cheats ledger. | `cheats.rs`; `quests/commissions.rs`; `economy/exchange.rs` |

## Added with economy Stage F (econ-stageF agent, 2026-10-31, after RC57b, protocol `0x4f484c5f4d330036`)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\econ-stageF-protocol.md`; design `docs/design/economy.md` §5.1, §5.3, §8, §10 Stage F. Store migration 15 (`gear_instances`, `craft_skills`, `house_projects`, `house_project_items`, `house_project_donors`). Wire: `InventorySync.gear` appended; `inventory::EquipGear`, `crafts::CraftsRequest`, `crafts::CraftsSync`. All `=0` together = the economy before Stage F.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_LOOM` | server | on | `0`: the Enchanted Loom is closed (upgrades and traits refused; `FGC_Increase_Gear_Stats` locked again). Pieces already worked keep their levels. On: in the Room of Requirement (`loom.require_room`), Rare / Epic / Legendary gear takes offence and defence levels 1-3 for HL's `GearStatUpgrade` by-products + `loom.moonstone` (2/5/10) + `loom.fee_rare/_epic/_legendary` (10/25/50 g, ledger `loom`); traits consume a `Recipe_GearTrait_*` and HL's `GearTraitRecipeDefinition` by-product + `loom.trait_fee` × tier. Level 3 on Epic/Legendary and every trait need an Enchanting master, or a master within `loom.assist_m` (8 m) who offered `/loom assist <name>` in the last `loom.assist_s` (120 s). Worked gear becomes a bound `GearInst` (never a stack: no trade, Owl Post, Exchange, bank or shop). Each level adds `loom.level_pct` × rarity step (1 / 1.5 / 2) % to its stat; a trait adds tier × `loom.trait_pct` % (Armor traits defence, the rest offence). | `crates/server/src/economy/loom.rs`; `crafts.rs` `loom_requests`; `inventory.rs` `recompute_power` |
| `OPENHL_GEAR_BINDING` | server | on | `0`: Epic and Legendary gear stays a plain stack when worn. On: wearing one binds it (progression.md §6.5): it becomes a bound instance that keeps its own state and can't be traded, posted, listed, banked or sold. | `inventory.rs` `equip_stack`; `economy/loom.rs` `binds_on_equip` |
| `OPENHL_CRAFT_MASTERY` | server | on | `0`: no mastery caps, gates, unlocks or house bonus (skills still count; Beast-keeping licence gates breeding as in Stage C). On: four craft skills (Potioneering: collecting brews; Herbology: harvesting planted pots; Beast Husbandry: by-products and breeding; Enchanting: the Loom) gain by job difficulty (orange below difficulty + `crafts.gain_orange` 10, half the time below + `gain_yellow` 25), capped at `crafts.cap_per_year` 15 × Year and `non_master_cap` 50 unless mastered; at most `crafts.masteries` 2 (`/craft master <craft>`; a third is refused; `/craft drop` sends the skill to 50). A master with `crafts.master_unlock` 60+: Thunderbrew and Focus brew two at a time; one harvest more per seed; one by-product more per collection and breeding (instead of the licence); Loom level 3 on Epic/Legendary and traits. House flavour: `crafts.house_bonus` 5 % chance of one unit more in your house's craft. | `crates/server/src/crafts.rs`; hooks in `gathering.rs` `handle_requests`, `vivarium.rs` `breed` |
| `OPENHL_HOUSE_PROJECTS` | server | on | `0`: no house projects. On: each term every house gets the same project from `school.projects` (in turn: Restore the Greenhouses, Stock the Hospital Wing, Restock the Potions Classroom, Rethread the Enchanted Loom), filled with **materials only** (`/project donate <item> [qty]`; galleons are refused). rc121: a donation is taken only within 3 m (`CHEST_REACH_M`, the token deposit's reach) of the donor's own house chest in the Overland, where the screen opens; with flying keys off (no chest list) it is taken anywhere. Each project's units-per-point pay house points within `school.project_hp_week_cap` (60) per character a week and the Cup's `school.hp_week_cap`. The donation that meets every need finishes it: every contributor gets the title "Benefactor: <project>" and every student hears it. One store transaction per donation with the donor's inventory (audit `project`). | `crates/server/src/school/house.rs` (projects); `store/crafts.rs` `donate` |
| `OPENHL_ECON_CHALLENGE_BUNDLE` | server | on | `0`: HL challenge tiers pay galleons only. On: a tier with no gear reward also pays `quests.challenge_bundle` (Moonstone and Loom by-products, by tier). | `crates/server/src/quests/content.rs` `challenge_bundle` |

## Added with economy Stage G (econ-stageG agent, 2026-10-31, after RC57b, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\econ-stageG-protocol.md`; design `docs/design/economy.md` §6.4, §7.3, §8, §10 Stage G. No store migration (holiday capes and stall rents live in `world_state`, keys `stageg:*`). All `=0` together = the loop as Stage E left it (events move prices only, no stalls, no Plaza crowd, no event toasts, holiday commissions pay galleons and points, no Gladrags gear order).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_EVENT_SPAWNS` | server | on | `0`: market events change no spawns (as before). On: while an event runs, HL's Overland spawn volumes of its families wake with more members (`worldloop.event_spawns`: Troll Season trolls × 1.5; Goblin Unrest goblins × 1.5 and poachers × 1.25; the fraction past whole members by the volume's roll), and its patrol groups (`worldloop.event_patrols`: Goblin Unrest 2 `GoblinMelee` + 1 `GoblinSniper` off each of the first `worldloop.patrol_groups` (6) of HL's goblin camps; Troll Season a `Troll_Forest` off 6 troll volumes; `worldloop.patrol_offset_m` 30 m out) stand as ordinary dormant Overland volumes. When the event ends no volume wakes surged and the patrols are retired (a fight in progress finishes, then the group never wakes again). | `crates/server/src/worldloop/mod.rs` `surge_count`, `plan_patrols`; `enemies.rs` `spawners` (wake), `event_patrols` |
| `OPENHL_MARKET_CROWD` | server | on | `0`: the Plaza's crowd is HL's count every day. On: on Market Day (Saturday, UTC) HL's Plaza seat-filler rows (`SeatFillerSchedule` keys `HM_ThePlaza*`) hold `worldloop.market_crowd_mul` (1.5) × their count, at most 40 (before the rain's thinning). | `worldloop/mod.rs` `crowd_count`; `population.rs` `CrowdRow::wanted` |
| `OPENHL_EVENT_ANNOUNCE` | server | on | `0`: no toasts. On: Dragon Pox Scare, Troll Season, Goblin Unrest, Halloween and Christmas starting or ending, and Market Day opening and closing, reach everyone online as HL's happening toast (`QuestNotice` `Happening`) with the lore line and what changed in the world; a player who joins during one is told on joining. The happenings' own events (the Ashwinder incursion, the poacher raid) and the full moon (it follows the game's nights) keep their own banners. | `worldloop/mod.rs` `follow`, `announced`, `event_toast` |
| `OPENHL_HOLIDAY_COSMETICS` | server | on | `0`: Halloween / Christmas commissions pay galleons and house points only (Stage E). On: an account's first delivery to a holiday commission each holiday and year also gives the character HL's house cape (`REW_HouseChest_Gryff/Huff/Raven/Slyth` → `Back_099..102_Legendary`) and HL's seasonal Room of Requirement decoration recipe (`Recipe_Transfiguration_Sanc_HalloweenPumpkins` / `..._ChristmasTree`), in the same transaction as the delivery, once per account (recorded as `world_state` `stageg:holiday:<holiday>:<year>:<account>`; Christmas in January counts for the December before). | `worldloop/mod.rs` `HouseCapes`, `HolidayAwards`; `quests/commissions.rs` `deliver_requests` |
| `OPENHL_RARE_GEAR_COMMISSION` | server | on | `0`: no gear order. On: Gladrags posts `worldloop.rare_gear_commission` (`AugustusHill:2`): Rare gear of any slot (the class item `@RareGear`), priced at `worldloop.rare_gear_price` (18 g) × the usual commission pay, filled from carried plain Rare gear stacks (worn pieces and Stage F's bound instances are never taken). | `worldloop/mod.rs` `extra_board`, `class_take`; `quests/commissions.rs` `post_today`, `deliver_requests` |
| `OPENHL_MARKET_STALLS` | server | on | `0`: no stalls (`/stall` lines go to the plugins; `stall:` vendor ids are unknown vendors). On: `/stall licence` (`market.stall_licence` 100 g, Year `market.stall_min_year` 3+, ledger `licence`; kept as the school title "Market Stall Licence" in the same transaction); on Market Day `/stall open` inside HL's `HM_ThePlaza` volume (`market.stall_pitch`), `market.stall_spacing_m` (3 m) from another stall, `market.stall_rent` (10 g) once a day (ledger `stall_rent`, a sink); `/stall sell <item> <qty> <price>` (up to `market.stall_lines` 8, the Exchange's price band; goods stay in the bag); buyers within `market.stall_reach_m` (6 m) use HL's vendor screen (client `/stall visit <name>` → vendor id `stall:<name>`) or `/stall buy <name> <item> <qty>`: both inventories and paired audit rows (`stall`, a transfer; the keeper's `stall_tax` at the Exchange's tax in force, a sink) in one transaction; the stall packs away when its keeper walks `market.stall_leave_m` (4 m) off, leaves or the day ends. Console `/worldevent marketday on|off|auto` pins Market Day. | `crates/server/src/worldloop/stalls.rs`; `inventory.rs` `handle_vendor_open` / `handle_buy` (stall ids); `plugins/mod.rs` (the `/stall` line); client `hlui/stall.rs` |
| `OPENHL_MAP_HOGWARTS_OUTLINE` | client | on | `0`: the map's castle region has no outline (as before). On: HL's spline enum name `HogwartsInitialRegion` is read as the DB's `HogwartsRegion`, so the Hogwarts region outline and label show on the map (the server's `gathering::regions` already had the alias). | `crates/client/src/hlui/mapdata.rs` `spline_region` |

## Added with the guidance and access pass (guidance agent, 2026-11-01, after RC58, no protocol change)

Fun-review backlog 1, 3, 4, 5 ("What next?" knows the economy, HL interactions, the Room of Requirement by Floo, classes teach recipes). Notes: `scratch\notes\guidance-protocol.md`.

| Variable | Side | Default | Effect | Code |
|---|---|---|---|---|
| `OPENHL_GUIDE_ECONOMY` | server | on | `0`: the guide as before (classes, happenings, quests, finds). On: up to 3 economy suggestions after the class and the happening: hungry / unbrushed beasts and by-products ready, pots / brews / generators / offspring done (waypoint: the greenhouse station or the Room's door), plot rent due within 6 h, owls waiting (inbox counted every 30 s), a commission your bag can fill (the shop), a house-project need you carry (your house chest), Market Day (the Plaza), and for Years 1-2 barred from Hogsmeade the Owlery's owl orders. | `crates/server/src/quests/econ_hints.rs`; `quests/guide.rs` `Me::econ`, `suggest` |
| `OPENHL_HELP_GAME_COMMANDS` | server | on | `0`: `/help` and tab completion list only whisper / reply / house / global chat. On: also `/trade`, `/owl`, `/ex`, `/deliver`, `/room`, `/fence`, `/loom`, `/craft`, `/project`, `/stall`, one line of usage each (`plugins::GAME_COMMANDS`; not core names, so plugin registration is unchanged). | `crates/server/src/plugins/mod.rs` `GAME_COMMANDS`, `game_commands`, `run_command` |
| `OPENHL_ECON_INTERACT` | client | on | `0`: chat commands only, as before. On: on the goblin banker's vault screen `X` opens the Gringotts Exchange; on a shopkeeper's screen `C` delivers this shop's commission (both are the `/ex` / `/deliver` requests); `E` at your own house chest with no House Tokens opens the house project on HL's `UI_BP_Vendor` (needs, your bag; `F` donates what you carry of the picked need = `/project donate`); letters are written on the trade window's offer grid (`/owl write [name] [text]`, or `W` on a letter in the Owl Post to reply; `Enter` sends the same `MailRequest::Send` as `/owl send`). | client `hlui/vendor.rs` `route`; `hlui/project.rs`; `flykeys.rs` `NearHouseChest`; `hlui/hints.rs` `PromptSet::Project`; `hlui/trade.rs` `LetterDraft`; `hlui/owlpost.rs` |
| `OPENHL_ROR_FLOO` | both | on | `0`: HL's `FT_HW_RoomOfRequirement` Floo row stays filtered out (the Room only by its castle door). On: the row is a castle map point at the Room's 7th-floor door (discovered there or by being inside the Room); travelling to it takes you into the Room (`Sanctuary`) at HL's row through the ordinary entrance hold, for a castle hop's Floo Powder; during curfew only your own common room's hearth sends you there, free. Never a flame to depart from. | `crates/client/src/floo/data.rs` `room_point`; server `floo.rs` `RoomFloo`, `curfew_trip`, `discover_room`, `receive_requests`; `main.rs`; client `floo/mod.rs`, `floo/prompt.rs` |
| `OPENHL_CURFEW_ROOM_SAFE` | server | on | `0`: a player inside a separate world is judged by the Overland cell they left by (the Room's corridor, so the Room counted as out of bounds and the Room's frame overlapped castle watchers). On: inside a dungeon or the Room you are never in the castle grounds; the Room shows as a safe place ("Room of Requirement"). | `crates/server/src/school/curfew.rs` `outside_overland`, `tick` |
| `OPENHL_CLASS_RECIPES` | server | on | `0`: only a carried recipe card teaches a potion (as before). On: a potion recipe learned in class (`Recipe:X` in the student's learned set, given by a Potions practical at ≥ 50 %, e.g. Maxima in Year 3, Focus in Year 4) counts as known: bound by nature (knowledge, nothing to trade, lend or lose). | `crates/server/src/gathering.rs` `Crafting::taught`, `knows_recipe`, `taught_recipes`, `track_taught`; `plots.rs` (Hopping Pot) |
| `OPENHL_SHARP_Y1` | server | on | `0`: HL's `ZSD_01` (field test a Maxima, an Edurus and a Focus Potion) is a Year 1 assignment, as before. On: `ZSD_01` waits for Year 4 (Focus is taught then) and Year 1 gets `asg_ZSD_01_y1`: field test the Wiggenweld from the first lesson (no recipe card; Horklump Juice and Dittany) and attend Potions. | `crates/server/src/quests/content.rs` `assignments`, `sharp_year_one` |

## RC58 economy network fix (econ-netfix agent, 2026-11-01, after RC58, no protocol change)

No new escape: the old behaviour sent nothing. Trade / Owl Post (`hlui/trade.rs`), the Exchange and commission delivery (`hlui/exchange.rs`), the Loom / craft mastery / house projects (`hlui/loom.rs`) and the banker's vault screen (`hlui/vendor.rs` `bank_net`) each read their sender and their receivers through separate queries. lightyear 0.30 puts a `MessageSender<M>` on the link from the start but a `MessageReceiver<M>` only when the first `M` arrives, so one query over both never matched and no request left the client. Requests queued before the link is up now wait in their queue until it connects. Test: client `hlui::econ_net_test`. Notes: `scratch\notes\econ-netfix-protocol.md`.

## Added with the economy integrity pass (integrity agent, 2026-11-01, after RC58, no protocol change)

Notes: `%LOCALAPPDATA%\OpenHL\scratch\notes\integrity-protocol.md`; review `docs/design/fun-review.md` §5.2, §7; design `docs/design/economy.md` §10 "Integrity pass". Store migration 16 (`account_claims`). All `=0` together = the economy as Stage G left it.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_ECON_ACCOUNT_ONCE` | server | on | `0`: every new character starts with `inventory.starting_money` (150 g) and every character is paid the galleons of starter, side, assignment, challenge, collection and daily / weekly quests (a delete-and-recreate re-pays them). On: the starting purse is paid once per account (later characters start with `economy.reroll_start_money`, 0 g); those quests' galleons are paid once per account (daily / weekly once per account and period while `economy.repeat_gold_per_account` is true); items, house points and titles still go to every character. Claims live in `account_claims` (migration 16, backfilled from every existing claim and saved purse) and outlive deleted characters, which also closes Stage A's chest coin to re-rolls. | `crates/server/src/economy/mod.rs` `starting_money`; `quests/mod.rs` `gold_once`, `pay_as`; `persist.rs` `apply_restore`; `store/economy.rs` |
| `OPENHL_FENCE_LIVING` | server | on | `0`: the poacher fence pays `price_mul` × the static shop price from one server-wide day's budget, first come (Stage C). On: it pays `price_mul` (1.5) × the by-product's living value (Exchange 7-day median with at least `min_trades` 5 trades, else `no_history_frac` 0.35 × the shop price), never more than `max_mul` (1.0) × the shop price; the day's budget opens in `tranches` (4) six-hour slices and one account takes at most `account_share` (25 %) of it (all in `vivarium.fence`). | `crates/server/src/vivarium.rs` `fence_unit`, `FenceBook::left_for`, `fence_sales` |
| `OPENHL_COMMISSION_LIVING_PAY` | server | on | `0`: commissions pay `economy.commission_pay_mul` × the static scaled shop price (a Maxima ~72 g). On: × the item's living value (Exchange median with at least `economy.commission_min_trades` trades, else `economy.commission_no_history_frac` 0.5 × the shop price, never above it); gear-class orders keep their class price. | `crates/server/src/quests/commissions.rs` `pay_basis`, `price_of` |
| `OPENHL_COMMISSION_SPREAD` | server | on | `0`: the whole budget and every order open at midnight UTC (the reset race). On: the day's budget and each order open in `economy.commission_tranches` (4) equal slices across the UTC day, and one account's commission gold a day is capped at max(`economy.commission_account_daily_share` 25 % of the budget, `economy.commission_account_daily_min` 60 g). | `quests/commissions.rs` `units_to_take_now`, `deliver_requests` |
| `OPENHL_DARK_SHOPS` | server | on | `0`: the Dark flag closes nothing. On: NPC shopkeepers, commission deliveries and Market stalls refuse a Dark player (`HogsmeadeBarred::refusal`); the Gringotts goblins (bank, Exchange counter) still deal. | `crates/server/src/conduct.rs` `follow_dark`; `school/hogsmeade.rs`; `bank.rs`, `economy/exchange.rs` (`permission_refusal`) |
| `OPENHL_DARK_CURFEW` | server | on | `0`: watchers treat a Dark student like any other. On: during curfew any watcher who sees a Dark student fills their suspicion at once (as professors do). | `school/curfew.rs` (`Out.dark`) |
| `OPENHL_DARK_PVP` | server | on | `0`: consent mode spares Dark players like anyone else. On: with `combat.pvp_consent` on, any player may attack a Dark player (bolts, cones, blasts and the hit gate). No effect while PvP is unrestricted (the default). | `conduct.rs` `dark_id`; `combat.rs` (4 call sites) |
| `OPENHL_DARK_KO_RULE` | server | on | `0`: knock-outs never set Dark. On: knocking out a player `conduct.dark_ko_levels` (8) or more Combat Levels below you marks you Dark for `conduct.dark_ko_s` (30 min) and costs your house `conduct.dark_ko_house_points` (10); not when both had duelling open, never for knocking out someone already Dark. | `conduct.rs` `ko_rules`, `ko_marks_dark` |
| `OPENHL_DARK_BOUNTY` | server | on | `0`: no bounty. On: the first player to knock out a Dark player earns their house `conduct.bounty_house_points` (5), once per flag. | `conduct.rs` `ko_rules` |
| `OPENHL_DARK_PERSIST` | server | on | `0`: a Dark flag is lost on logout (Stage C). On: kept in `world_state` (`conduct:dark:<character>`) and restored on joining while it runs. | `conduct.rs` `mark_dark`, `restore_dark` |
| `OPENHL_SPAWN_GRACE` | server | on | `0`: no grace after a respawn. On: for `conduct.spawn_grace_s` (12 s) after waking in the Hospital Wing (counted from the end of the respawn's loading hold) other players' hits on you are cancelled; it ends at once when you attack a player. PvP stays unrestricted otherwise. | `conduct.rs` `grace_gate`, `start_grace` |
| `OPENHL_MARKET_DAY_GAME_WEEK` | server | on | `0`: Market Day is the real UTC Saturday (Stage G). On: Market Day is the game Saturday, the day exams are sat (about every 5.6 real hours at `clock.scale` 0.5): the Plaza crowd, stalls (rent once per Market Day), the Exchange's Market Day tax and the toasts follow it. The commission board's × 1.5 stays on the real Saturday (the weekly "grand market"). | `worldloop/mod.rs` `market_day`, `market_day_id`, `publish_game_day`; `worldloop/stalls.rs`; `economy/exchange.rs` `tax_permille` |
| `OPENHL_LESSON_FARM_GUARD` | server | on | `0`: unlimited catch-up lessons, and attendance Knowledge paid without study fatigue. On: `lessons.catchup_daily` (3) catch-up lessons per character per UTC day, and study fatigue covers attendance too (past the day's fatigued limit a lesson pays nothing), so an AFK auto student running catch-ups no longer climbs Years. | `school/lessons.rs` `farm_guard`, `lesson_kp` |

## Added with the social pass (social agent, 2026-11-01, after RC59, protocol `0x4f484c5f4d330037`, store migration 17)

docs/design/social.md; notes `scratch\notes\social-protocol.md`. Each `=0` restores the behaviour before the pass.

| Variable | Side | Default | Effect | Where |
|---|---|---|---|---|
| `OPENHL_STUDY_GROUPS` | server | on | `0`: no study groups (`/group` is refused; the three below go with it). On: `/group invite <name>`, accept, leave, kick, lead; up to `groups.max_size` (5). | `groups/mod.rs` `group_cmd`, `groups/party.rs` |
| `OPENHL_GROUP_SHARED_CREDIT` | server | on | `0`: kills and commission deliveries credit only who did them. On: study group mates within `groups.share_m` (60 m, same world) of a kill share its quest credit and combat XP (the existing party share `xp × (1 + 0.15 (n − 1)) / n`); a commission delivery counts for mates within `groups.share_near_m` (30 m) toward their tasks (the pay stays the deliverer's). | `groups/mod.rs` `credit_mates`, `on_quest_events`; hooks in `quests/feed.rs` `feed_hooks`, `school/xp.rs` `pvm`, `quests/mod.rs` `process` |
| `OPENHL_GROUP_CACHE_SHARE` | server | on | `0`: a dungeon cache goes whole to whoever opens it. On: a cache opened by a study group member is split across the accounts of the mates within `groups.share_near_m`: one roll's gold split evenly (never more), its items dealt round-robin, one share per account, each share under its account's daily purse rule. | `dungeon_world.rs` `chests`, `groups/party.rs` `split_cache` |
| `OPENHL_GROUP_FRIENDLY` | server | on | `0`: study group mates can hurt each other. On: player hits between mates are cancelled in the `HitGate` (unless they are in a formal duel with each other). | `groups/mod.rs` `social_gate` |
| `OPENHL_NAMEPLATES` | server, client | on | Server `0`: no `Nameplate` on players. Client `0`: plates show the plain name. On: house crest and colour, the chosen title, the Dark marker (HL's enemy level triangle with the Combat Level). | `groups/mod.rs` `nameplates`; client `hlui/combat.rs` `bind_plates`, `apply_plate` |
| `OPENHL_MENTORING` | server | on | `0`: `/mentor` is refused and milestones pay nothing. On: a Year 5+ mentors a Year 1-2 of another account; milestones in a study group with the mentor pay the mentor `groups.mentor_points` (3) house points, at most `groups.mentor_week_cap` (30) a week, once per mentee account; `groups.mentor_title_at` (5) paid milestones = the "Mentor" title. | `groups/mod.rs` `mentor_cmd`, `milestones`; `groups/mentor.rs` |
| `OPENHL_FORMAL_DUELS` | server | on | `0`: `/duel` is refused (open-world PvP and consent mode are unchanged). On: challenge / accept, a `groups.duel_ring_m` (12 m) ring, rounds end at the yield line (nobody is knocked out), outsiders can't interfere, the Crossed Wands standings at the Viaduct Courtyard. | `groups/mod.rs` `duel_cmd`, `duel_watch`, `social_gate`; `groups/duels.rs` |
| `OPENHL_DUEL_WAGERS` | server | on | `0`: duels carry no wager. On: up to `groups.duel_max_stake` (50 g) each, at Lucan's Crossed Wands club only, never between characters of one account; escrowed on accept (audit kind `duel`, a transfer), the pot to the winner, back on a draw. | `groups/mod.rs` `duel_cmd`, `duel_watch` |

## Added with the polish pass (polish agent, 2026-11-01, after the social pass, protocol `0x4f484c5f4d330037` unchanged, `DuelCmd::Club` appended under it; no store migration)

| Variable | Side | Default | Effect | Code |
|---|---|---|---|---|
| `OPENHL_PLANTS_SPARE_MATES` | server | on | `0`: a thrown plant or Thunderbrew aims at the nearest player, the thrower's study-group mates included (the hit gate then cancels the strike, wasting it). On, while `OPENHL_GROUP_FRIENDLY` is on: mates are no target, so it strikes the nearest rival instead. | `gathering.rs` `nearest_rival`; `groups/mod.rs` `plants_spare_mates` |
| `OPENHL_DUEL_HP_FLOOR` | server | on | `0`: a formal duellist's health is kept above the yield line only by the hit gate's clamp, so a combo judged live, a blast or a damage-over-time tick can still knock them out (and a knock-out counts as a PvP result). On: duellists carry `combat::HpFloor` at the yield line; every damage path in `apply_hits` and `combat_tick`'s damage over time stops there and undoes the knock-out. | `combat.rs` `HpFloor`, `hold_floor`, `apply_hits`, `combat_tick`; `groups/mod.rs` `duel_floors` |
| `OPENHL_GUIDE_SOCIAL` | server | on | `0`: "What next?" never suggests mentoring. On: a pending mentor offer, a mentor or mentee online but outside your study group, and (for a Year 5+ with room) a nearby Year 1-2 without a mentor are suggested before the economy's chores (at most 2). | `groups/hints.rs`; `groups/mod.rs` `social_hints`; `quests/mod.rs` `send_syncs` |
| `OPENHL_DUEL_CLUB` | server | on | `0`: no Tuesday bracket; `/duel club` says the club is closed. On: entries on the game Tuesday (`groups.club_day`) until the draw at `groups.club_draw_hhmm` among entrants at the Viaduct Courtyard, a seeded single-elimination bracket of rated best-of-three formal duels, walkovers after `groups.club_show_s`, `groups.club_champion_points` + the "Duelling Club Champion" title, `groups.club_finalist_points` for the runner-up. | `groups/club.rs`; `groups/mod.rs` `club_cmd`, `club_night`, `club_awards` |
| `OPENHL_MENTOR_FREE_POST` | server | on | `0`: mentors and mentees pay postage like anyone. On: a letter between a mentor and their mentee (either way) travels postage-free (the attached gold and COD rules are unchanged). | `owlpost.rs` `send_letter`, `check_send_with`, `take_parcel_with`; `groups/mod.rs` `post_free`, `has_pact` |

## Added with the UI-fix pass (uifix agent, 2026-11-01, after the RC59 gate, protocol `0x4f484c5f4d330037` unchanged, no store migration)

| Variable | Side | Default | Effect | Code |
|---|---|---|---|---|
| `OPENHL_ECON_WALKAWAY_CLOSE` | client | on | `0`: the shop / stall / Gringotts, Exchange, Owl Post, Loom, house-project, trade and letter windows stay open until `Esc` (RC59: the Exchange stayed up through two teleports and hid "What next?"). On: they close once the player is more than 8 m from where the window opened (walking off, `/tp`, Floo, a transit, the Hospital Wing respawn) or is knocked out; an open trade is cancelled on the server as `Esc` does. | `hlui/walkaway.rs` |
| `OPENHL_OWL_LIST_OPENS` | client | on | `0`: `/owl list` (and the `owl list` bot step) only asks for the inbox. On: it opens the Owl Post page with the inbox, as `/owl` does. | `hlui/trade.rs` `command` |
| `OPENHL_OWL_REPLY_BLOCK` | client | on | `0`: `W` (reply) in the Owl Post lets the page's own close clear the input block a frame later, so movement keys reached the player under the letter being written. On: the letter window keeps the block. | `hlui/owlpost.rs` `keys`; `hlui/trade.rs` |
| `OPENHL_SPAWN_GRACE_AT_WAKE` | server | on | `0`: the Hospital Wing grace starts when the respawn hold ends (RC59; a hit could land in the ~0.2 s between waking and the hold release). On: it starts the moment the body wakes, lasts through the hold, and runs `conduct.spawn_grace_s` after the hold ends. Needs `OPENHL_SPAWN_GRACE` on. | `conduct.rs` `start_grace` |

## RC60 gate: level-viewer capture readiness (rc60 release agent, 2026-11-01, after the UI-fix pass, protocol `0x4f484c5f4d330037` unchanged, no store migration)
| Variable | Side | Default | What `0` restores | Where |
|---|---|---|---|---|
| `OPENHL_LEVEL_WAIT_PIPELINES` | client (`level` viewer only) | on | `0`: `level --views` / `--yaws` shots wait only for textures / tiers / GI (RC59). On: each shot also waits until no render pipeline is waiting (Bevy's queue, held or compiling, plus the warm-up backlog) for 1 s, up to 420 s per view; the line says "(N pipelines still waiting)" when it gave up. RC59's pure-black High Hogsmeade shots were taken while the warmup2 manifest's cold-cache compiles held the 2-compile cap and the camera's own pipelines had not compiled (metered scene EV100 -10, exposure +16.5 stops, until the queue drained). The game's loading screen already waits for both. | `world/inspect.rs` `pipelines_ready` |
| `OPENHL_FERTILISER_ICON` | client | on | `0`: the potting page's Fertiliser button has no icon (RC59's grey square; HL has no `UI_T_Fertiliser`). On: HL's `UI_T_Mooncalf_Fertilizer` (the dung composter's fertiliser), bound on the button's nested `Icon/TheImage` once loaded (post-RC60). | `hlui/mod.rs` `icon_path`; `gathering/hl_screen.rs` `icon_image` |
| `OPENHL_LOOM_CLOSES_LETTER` | client | on | `0`: the Loom opens on top of a letter being written and both stay up (RC59). On: opening the Loom closes the letter draft and keeps input blocked while the Loom is open. | `hlui/loom.rs` `keys` |

## Added with the contraband pass (contraband agent, 2026-11-01, after RC60, protocol `0x4f484c5f4d330037` unchanged, no store migration)

| Variable | Side | Default | What `0` restores | Where |
|---|---|---|---|---|
| `OPENHL_CONTRABAND` | server | on | `0`: none of the pass (no moonlit yield, no seizure, no smuggler; the fence and stalls take every by-product as before). | `contraband.rs` `switches` |
| `OPENHL_MOONLIT_HARVEST` | server | on | `0`: a castle-grounds allowance-ring pick during a curfew outing yields the normal amount and is not tagged. On: `contraband.moonlit_mul` × (2), and the whole pick is that outing's contraband until the student is home or the curfew ends. | `contraband.rs` `moonlit_pick`; hook in `gathering.rs` `handle_requests` |
| `OPENHL_CONTRABAND_SEIZE` | server | on | `0`: a curfew catch takes no goods (only the Restricted Section tome rule of the ladder). On: from catch `contraband.seize_from_catch` (1) on, every unit of `contraband.items` carried and tonight's moonlit haul are destroyed (audit `contraband_seized`, school `contraband` rows in state `seized`, never returned by a detention), in the catch's transaction. | `contraband.rs` `seize_on_catch`; hook in `school/curfew.rs` `apply_catch` |
| `OPENHL_NIGHT_SMUGGLER` | server | on | `0`: no smuggler body at the Hog's Head alley; his vendor id is an ordinary (unknown) vendor again. | `contraband.rs` `smuggler_night`, `claim_*`; hooks in `inventory.rs` `handle_vendor_open` / `handle_buy` / `handle_sell` |
| `OPENHL_SMUGGLER_ONLY` | server | on | `0`: the poacher fence buys Unicorn / Thestral hair again and Market stalls list contraband. On: only the smuggler buys `contraband.items`. | `vivarium.rs` `fence_sales`; `worldloop/stalls.rs` `/stall sell` |
| `OPENHL_SMUGGLER_DARK` | server | on | `0`: the smuggler deals with players marked Dark. On: he refuses them while the flag lasts. | `contraband.rs` `at_table` |

Econ-smuggler sim (2026-11-01): no new escape. The smuggler's heat sources are properties in `contraband.smuggler` (`catch_heat` 1, `haul_heat` 0, `raid_heat` 1); the contraband pass's behaviour is `haul_heat` 1, `raid_heat` 2. Why: `scratch\notes\econ-smuggler-sim.md`.
| `OPENHL_RETARGET_KIND_FIX` | server | on | `0`: an arrival retarget takes the kind of the player's last `Transit` even when that describes a previous jump (RC59). On: only a `Transit` for this pin lends its kind, otherwise the retargeted jump is a Teleport. RC60 gate: a `/tpnpc` hold retargeted in the tick it began went out as a Dungeon jump after a Room of Requirement exit; the client started a world swap into its own world and every later jump (the curfew escort) waited for "world" forever. | `server/transit.rs` `release_held` |

## Added with the transit hardening pass (transit-hardening agent, 2026-11-01, after the RC60 gate, protocol `0x4f484c5f4d330037` unchanged, no store migration)

| Variable | Side | Default | Effect | Where |
|---|---|---|---|---|
| `OPENHL_TRANSIT_KIND_CHECK` | server | on | `0`: a new jump goes out with whatever kind it was given. On: a `Dungeon` kind needs a `DungeonHold` (a world change) and a `Floo` kind a `FlooHold`, unless it continues the active jump of that kind (its tail or arrival retarget); otherwise it is sent as a `Teleport`, with a warning. | `server/transit.rs` `sync_transit`, `checked_kind` |
| `OPENHL_TRANSIT_SAME_WORLD_DEGRADE` | client | on | `0`: a world-swap jump (a `Dungeon` kind, or a world swap carried into a later jump behind the same curtain) that arrives in the world the client already renders waits for a swap that never comes: the World gate never holds and the curtain never lifts (RC60 item 11, "waiting for world" for 1,478 s). On: after 2 s arrived with no swap running or pending it goes on as an in-world teleport; a swap that starts later makes it a world swap again. Windowed only (headless bots never judge world swaps). | `client/transit.rs` `gates` |
| `OPENHL_TRANSIT_FAILSAFE_S` | client | 300 | Seconds since a jump started after which its curtain fails safe: dropped (fade in on what is loaded), the server answered with `TransitReady` if it still holds the jump (it releases onto its own position), and a rendered world that is not the server's is swapped again. Also fires 30 s after the server released the jump without our answer. `0`: never (the curtain waits for every gate, as before). | `client/transit.rs` `failsafe` |

Server logging only (no escape): a jump still active when a new one starts is logged as superseded (a warning when its client had not answered); a hold ready on the server and waiting only for its client logs a warning every 30 s; a release without the client's answer is a warning.

## Added with econ-smuggler pass 2 (econ agent, 2026-11-01, protocol `0x4f484c5f4d330037` unchanged, no store migration)

| Variable | Side | Default | What `0` restores | Where |
|---|---|---|---|---|
| `OPENHL_CONTRABAND_RULE_B` | server | on | `0`: rule A, a curfew catch seizes every unit of `contraband.items` carried (a keeper's own Unicorn / Thestral hair, dungeon Stench of the Dead) plus tonight's moonlit haul. On (rule B, the coordinator's decision): only tonight's moonlit haul and the goods bought from the smuggler that are still carried (tracked per character from his table until the student's common room or the end of the curfew). | `contraband.rs` `seize_on_catch`, `note_smuggled`, `expire_hauls`; `handle` `Req::Buy` |

Property-only changes of the pass (no escape; the old value restores the old behaviour):
- `vivarium.shed` (new): `full_per_day` 1, `fall` 0.5. A groomed Unicorn / Thestral gives HL's 3 hair on its first collection of a UTC day, then 1, then rests until the next day (4 a day instead of up to 172). `full_per_day` 0: HL's rate all day.
- `economy.commission_board_hours` (new): 120. The board's units scale with yesterday's active player-hours ÷ 120. `0`: the fixed board.
- `economy.commissions`: gained `LeonaPeck:Unicorn_Byproduct:2,LeonaPeck:Thestral_Byproduct:3` (Brood and Peck buys shed hair; HL's `VEND_LeonaPeck` stocks both). Drop the two entries to restore.
- `school.projects`: the Loom project (`loom`) also needs `Unicorn_Byproduct:30+Thestral_Byproduct:45` (HL's `GearStatUpgrade` threads both into gear). Drop them to restore.

Why and the numbers: `scratch\notes\econ-smuggler-sim.md` "Pass 2".

## Added with the Room of Requirement decorating pass (ror-decor agent, 2026-11-01, protocol `0x4f484c5f4d330038`, store migration 18)

| Variable | Side | Default | What `0` restores | Where |
|---|---|---|---|---|
| `OPENHL_ROR_DECOR` | server | on | No decorating: every `RorRequest` is refused, no `RorSync` is sent, no recipe sources, and HL's Sanc decoration recipes keep the "keepsake" label. | `server/ror.rs` `decor_enabled`; `quests/model.rs` `item_label` |
| `OPENHL_ROR_INSTANCES` | server | on | One shared Room of Requirement for everyone (the 0029 behaviour): one lightyear room, FX scoped by world, no cross-instance hit gate, `/room visit` refused. On: each player's Room is its own instance (one lightyear room per host). | `server/ror.rs` `room_key`, `ror_gate`; `dungeons.rs` `advance`; `dungeon_world.rs` `occupancy` |
| `OPENHL_ROR_RECIPE_SOURCES` | server | on | No new recipe sources: Tomes and Scrolls sells no decor recipes, its commission adds none, dungeon chests roll none. | `server/ror.rs` `vendor_lines`, `commission_gift`, `recipe_drops`; `inventory.rs`; `quests/commissions.rs` |
| `OPENHL_ROR_STUDY` | server | on | No house points for a study group meeting in a member's Room. | `server/ror.rs` `study_sessions` |
| `OPENHL_ROR_HUD` | client | on | No conjuration HUD (Conjuration in the Room does nothing new); chat `/decor` commands only. | `client/ror/hud.rs` |
| `OPENHL_ROR_DECOR_MESHES` | client | on | The Room's decor isn't drawn. | `client/ror/render.rs` |
| `OPENHL_ROR_TINT` | client | on | Decor shows in its own colours (no Colovaria tint from HL's swatches). | `client/ror/render.rs` `tint` |

Tunables: `ror.*` (docs/properties/ror.md). Notes: `scratch\notes\ror-decor-protocol.md`.

## Added with the RC61 follow-ups (rc61-followups agent, 2026-11-01, after the RC61 gate, protocol `0x4f484c5f4d330038` unchanged, store migration 19)

| Variable | Side | Default | What `0` restores | Where |
|---|---|---|---|---|
| `OPENHL_SMUGGLER_NIGHT_TRACK` | server | on | His night is keyed by the clock's day count, which `/time` never moves and a restart resets (RC61: `/time` to the next evening kept "night Some(0)", the same table and unhalved heat; a restart replayed night 0's table with heat 0). On: a night serial that starts a new night when the clock enters his hours, is set back within them (`/time` to the next evening) or runs a whole game day between two looks; the serial and the heat are kept in `world_state` `contraband.smuggler_night`, and whole game days of real downtime count as nights gone by. | `server/contraband.rs` `NightTrack`, `smuggler_night`, `poll_book_load` |
| `OPENHL_NIGHT_PERSIST` | server | on | Rule B's tracking (tonight's moonlit haul, the goods bought from the smuggler) is in memory only: a restart lets them slip past a catch. On: rows in `contraband_night` (migration 19), written in the same transaction as the pick (`commit_craft`) or the buy (`commit_school`), forgotten in the catch's own transaction, at the common room, and when the curfew ends; reloaded at startup. | `server/contraband.rs`, `server/store/night.rs`, `server/school/curfew.rs` (`has_ops`) |
| `OPENHL_SHED_PERSIST` | server | on | A beast's shed-hair collections today are in memory only: a restart hands out a fresh day's hair (3 + 1 again). On: `beasts.shed_day` / `shed_count` (migration 19), written with the collection. | `server/vivarium.rs` `shed_collect`, `server/store/night.rs` |
| `OPENHL_TRANSIT_SUPERSEDE_STRICT` | server | on | Every superseded jump whose client had not answered logs a WARN (RC61: a normal dungeon arrival retarget did, twice per trip). On: a WARN only when the jump had waited only for its client (ground ready) for 30 s or more, the same bar as "waiting only for the client's answer"; otherwise INFO, saying whether the client could have answered yet. | `server/transit.rs` `superseded_stuck` |
| `OPENHL_BOT_SHOT_WAIT` | client | on | A bot `shot` step moves on at once, so the next step can land in the captured frame (RC61: the "Smuggler buy grid" shot showed the Sell tab the next step opened, mid-load). On: the step holds until its capture is saved (at most 5 s; never headless). | `client/net/bot.rs` `shot_done`, `client/play.rs` `take_bot_shots` |

Property-only change (no escape): `contraband.smuggler` gained `budget_hours` 200 and `budget_max_mul` 6. His day's budget is `budget_daily` (400) × yesterday's active player-hours ÷ 200, never below 400 g and at most 6 × it; one account's share stays 30 % of 400 g. `budget_hours` 0 restores the fixed 400 g. Why and the numbers: `scratch\notes\rc61-followups-protocol.md`.

## Added with fun pass 2 (fun2 agent, 2026-11-01, protocol `0x4f484c5f4d330038` unchanged, no store migration)

| Variable | Side | Default | What `0` restores | Where |
|---|---|---|---|---|
| `OPENHL_GROUP_LOOT_TURNS` | server | on | An enemy's drop goes to whoever landed the last hit. On: in a study group the drops go round the mates within `groups.share_m` of the kill (same world), in turn; solo play is unchanged. `OPENHL_STUDY_GROUPS=0` also turns it off. | `server/groups/mod.rs` `loot_taker`, `groups/party.rs` `loot_turn`; `inventory.rs` `drain_enemy_loot` |
| `OPENHL_HAPPENING_ORDERS` | server | on | No happening orders and no reserve: the board takes its whole budget and orders. On: the board posts its orders × (1 − `economy.happening_reserve`) and a cleared poacher raid or incursion posts `economy.happening_orders`' order from what the board gave up, the students who took part first for `economy.happening_priority_s`. | `server/quests/commissions.rs` `happening_orders`, `reserve_board`, `happening_room`, `post_happening_row` |
| `OPENHL_OWL_ORDERS` | server | on | No owl orders: `/owl order` is answered "the Hogsmeade shops don't take owl orders". On: at the Owlery or the Post Office, `/owl order <item> [qty]` buys from the cheapest Hogsmeade shop in `owlpost.order_shops` at its living price + `owlpost.order_fee_pct` + postage; the goods come by owl. | `server/owlpost.rs` `owl_order`; `shared/trade.rs` `ORDER_TO` (parser only) |
| `OPENHL_PROFESSOR_CUPBOARD` | server | on | No store cupboards. On: a Year 1-2 with Sharp's Year 2 assignment open is handed a Thunderbrew and an Invisibility Potion in the Potions classroom, and with Garlick's a Chinese Chomping Cabbage at the Greenhouses, once per account (`quests.cupboard`). | `server/quests/cupboard.rs` |
| `OPENHL_SOIL` | server | on | Pots ignore their last crop and the season (Stage C). On: the same plant again in a pot yields `plots.soil.repeat_loss` fewer a harvest per repeat (at most `max_loss`, never below `min_yield`); Fertiliser freshens the pot; `gathering.season_mods`' extra yield applies to pots. | `server/plots.rs` `SoilTable`, `plant`, `harvest`, `fertilise` |
| `OPENHL_EARLY_TO_CLASS` | server | on | No early-to-class points, and the guide's class line doesn't mention them. On: students of two or more accounts in their classroom in the last `lessons.early_window_min` game minutes before the bell, then in the lesson, get `lessons.early_points` house points each. | `server/school/early.rs`; `quests/guide.rs` |

Property-only changes (the old value restores the old behaviour):
- `economy.commission_tranches` 4 → **24** (hourly), `vivarium.fence.tranches` 4 → **24**, `contraband.smuggler.tranches` 4 → **24**.
- `economy.account_pace_floor` **0.25** (new; 1 = an account may take its whole daily share at once, as before): an account's commission gold, fence and smuggler share follow the day.
- `economy.happening_reserve` **0.15** (0: none), `economy.happening_orders`, `economy.happening_priority_s` 900.
- `groups.cache_share_m` **0** = every mate in the dungeon shares a cache (30: the social pass, mates within 30 m).
- `owlpost.order_shops`, `order_types`, `order_fee_pct` 10, `order_max_qty` 10; `quests.cupboard`, `cupboard_max_year` 2, `cupboard_m` 15; `plots.soil`; `lessons.early_window_min` 20, `early_points` 1, `early_min_accounts` 2.

Also fixed: Garlick's Year 2 assignment listed `ChineseChompingCabbage_Byproduct`, which isn't an HL item; HL's is `ChompingCabbage_Byproduct` (both now count). Notes: `scratch\notes\fun2-protocol.md`.

## Added with the Room of Requirement lighting pass (ror-lighting agent, 2026-11-01, after RC61, protocol `0x4f484c5f4d330038` unchanged, no store migration)

The Room (`Sanctuary`) rendered near black before any decor (RC61 `ror2`: meter EV100 ~2, auto exposure +11 stops, only
speculars visible). Root causes, all in HL data the client misread: (1) the hub's five probe volumes (`SUB_Study_Hub_Light`:
Main, Skylight, two Alcoves, Entrance) were never extracted: their sky occlusion is stored at 2x the probe grid (header words
`2,2,2`), so the parser read SO bytes as the next header ("bad probe volume header") and dropped the whole block; (2) the Room's
probe volumes hold one key per *lighting identity* (HL `ESanctuaryIdentity`: Default, Potioneer, Herbologist, Magizoologist,
DarkWizard; `TimeSourceSanctuaryIdentityLightProbeCapture`), not per time of day: the Overland clock picked key 4 (DarkWizard,
a 1 AM identity, L0 0.02 vs 190 for HL's default Magizoologist); (3) HL lights the Room with its identity's sun
(`DA_Sanc_Mzoo_PHYSICAL_LightingIdentity`: 100 000 lux at pitch -30 through the roof) and per-identity roof spots
(`BP_Environment_Light_Master`: 0 lm by default, 2 000 000 lm for the Magizoologist); we spawned the exported default sun
(2 598 lux pointing 2.6 degrees *up*) and skipped the 0-lm spots; (4) the identity's sky light (2.0) never reached the probes'
sky term (every separate world is skyless). Probe data v5 (`probes_v5.json` / `probes_v5.bin` / `probes_v5_inside.bin`;
v4's `probes.json` + `probes_v4.bin` are left for older builds and light the Overland until v5 is extracted, about 10 s once).
HL's player default identity is read from `MiscDataDynamic` (`SanctuaryLightingIdentity` = `Mzoo`); the identity data is
extracted once to `look/sanctuary_lighting.json`.

| Variable | Side | Default | What `0` restores | Where |
|---|---|---|---|---|
| `OPENHL_ROR_LIGHTING` | client | on | The Room as before: its probe volumes follow the Overland clock, the exported sun stays, zero-lumen local lights in separate worlds are skipped, no sky term on its probes, no identity extraction. | `client/render/sanctuary.rs`, `render/probes.rs` `update_probes`, `world/mod.rs` `spawn_lights` |
| `OPENHL_ROR_IDENTITY` | client | HL default (`Mzoo`) | (not a 0/1 switch) `Default`/`Intro`, `Potioneer`/`Potnr`, `Herbologist`/`Hbgst`, `Magizoologist`/`Mzoo`, `DarkWizard`/`Dwiz`: light the Room with that identity (probe key, sun, sky, spot overrides). | `client/render/sanctuary.rs` |
| `OPENHL_PROBES_SO_SUPERSAMPLE` | client | on | Probe volumes whose sky occlusion HL stores finer than the probe grid stay out (v4 could not read them: the Room's hub had no probe light). At extraction `0` also refuses such blocks as v4 did. | `client/render/probes.rs` `parse_block` / `downsample_so` / `without_placed` |

## Added with the Room of Requirement shell pass (ror-shell agent, 2026-11-01, after RC62, protocol `0x4f484c5f4d330038` unchanged (no new wire type; the Room's style rides `RorSync.items` as uid 0), no store migration)

| Variable | Side | Default | What `0` restores | Where |
|---|---|---|---|---|
| `OPENHL_ROR_SHELL` | both | on | The Room streams every Study level again (HL's pre-reveal Room of Hidden Things, expansions, unlock levels, dressing), HL's `TransfigurationPlaceholder`s collide with nothing and the client draws no shell; the probe volumes of those levels light the Room again. | `hlassets/worldindex.rs` `ror_dropped_levels` / `build_separate_world`, `hlassets/decode/level.rs` `gather_placeholder`, `client/ror/shell.rs`, `render/sanctuary.rs` `drops` |
| `OPENHL_ROR_TRANSFORM` | both | on | No Room transforms: the server refuses `/room style` and the HUD's Transform page, sends no style; the client draws HL's default style and lights every Room with HL's default identity. | `server/ror.rs` `transform`, `client/ror/shell.rs`, `ror/hud.rs` |
| `OPENHL_ROR_IDENTITY_LOOK` | client | on | The Room's lighting identity sets no post-process (no `C_Sanctuary_UberExposure_Compensation` bias curve, grading, bloom, vignette from the identity): the Room's in-level volumes only. | `client/render/ppv.rs` `extract_world` / `identity_volume`, `render/sanctuary.rs` `select_identity_look` |
| `OPENHL_ROR_BP_PARTS` | client | on | A conjured object's Blueprint meshes as the ror-decor pass read them: each component's own relative transform (no `AttachParent`), no HL material overrides (`MI_Invisible` slots drawn), hidden components and decal cards drawn. | `client/ror/render.rs` `blueprint_meshes` / `prop_asset` |
| `OPENHL_ROR_BAR8` | client | off (`1` = on) | `1`: the conjuration HUD's item bar shows eight per page again (the eighth touches HL's right bracket). | `client/ror/hud.rs` `bar` |

## Added with the RC62 fixes (rc62-fixes agent, 2026-11-01, protocol `0x4f484c5f4d330038` unchanged, no store migration)

| Variable | Side | Default | What `0` restores | Where |
|---|---|---|---|---|
| `OPENHL_HAUL_CURFEW_CLOCK` | server | on | Moonlit hauls expire on the curfew's own `active` flag alone: a restart into the curfew drops the haul restored from `contraband_night` (and deletes its row) before the curfew's first tick, so the catch seizes nothing (the RC62 gate FAIL). | `server/contraband.rs` `expire_hauls` / `in_curfew_by_clock` |
| `OPENHL_BOT_ROOM_DIRECT` | client | on | A headless bot's `craft room ...` / `craft fence ...` is queued for the Vivarium screen, which only a window drains (headless: dropped, so no rent, feed or fence). | `client/gathering/mod.rs` `run_bot_steps` |

## Added with RC63 (release agent, 2026-11-03, protocol `0x4f484c5f4d330039` (the RoR shell bump), no store migration)

The Room of Requirement ships in a later update: property `ror.enabled` (replicated, default `false`) closes it. Off: its castle
door is sealed (`dungeons.disabled` treats `Sanctuary` as listed, so clients hide its beacon and map icon), its Floo is refused and
never discovered, `dungeons::resume_inside` (relog inside the Room, `/dungeon send`, the Floo) refuses it, decor requests get no
answer and no `RorSync` is sent, no recipe sources (Tomes and Scrolls lines, chest drops, commission gift) or study points, the
curfew guide and economy hints don't point at it, and the Loom challenge is locked. Room-only work (plot, generators, Vivarium,
Loom) is refused with "... which is closed on this server" unless `plots.require_room` / `loom.require_room` are set false.
`ror.enabled = true` in server.toml `[properties]` restores RC62 behaviour.

| Variable / property | Side | Default | What the old value restores | Where |
|---|---|---|---|---|
| `ror.enabled` (property) | both (replicated) | `false` | `true`: the Room of Requirement as in RC62 (door, Floo, decor, syncs, recipe sources, study points, hints). | `shared/ror.rs` `tuning::ENABLED`; `shared/net.rs` `dungeon_sealed`; `server/dungeons.rs` `resume_inside`; `server/ror.rs` `decor_enabled`; `server/floo.rs`; `server/quests/{econ_hints,guide,content}.rs`; `server/gathering.rs`; `server/crafts.rs` |
| `server.idle_exit_s` (property) | server | `0` (off) | `0`: never exits when empty. Set: with no player body (parked or not) and no link for that long, the normal `/quit` shutdown runs (players saved, shutdown backup) and the process exits with code 75; logs `idle: no players for Ns, exiting to sleep`. | `server/shutdown.rs` `IdleTimer` / `watch_idle`; `server/main.rs` `server_tuning` |
| `OPENHL_SERVER_EXIT_CODES` | server | on | `0`: a graceful Ctrl+C / SIGTERM shutdown exits 0 again (RC62). On: 130. Other codes always pass through: 0 `/quit` and `/restart`, 101 repeated panics, 75 idle. SIGTERM/SIGHUP now take the graceful path on unix (ctrlc `termination` feature): before RC63 they killed the process without a save. | `server/main.rs` end of `main`; `server/Cargo.toml` `ctrlc` |
| `OPENHL_REALMS` | client (launcher) | on | `0`: no realms rows; the server list is as in RC62. | `client/launcher/realms.rs` `url` |
| `OPENHL_REALMS_URL` | client (launcher) | built-in `REALMS_URL` | (not a 0/1 switch) the realms service base URL; wins over the launcher setting `realms_url`; empty: no realms. | `client/launcher/realms.rs` |
| `OPENHL_ASSET_READS` | client, server (hlassets) | off (`1` = on) | Diagnostic only: prints each HL install file the first time its data is read (`asset-reads: first read from ...`). | `hlassets/provider.rs` `note_read`, `pak.rs` `open` |
| `OPENHL_LAZY_UCAS` | client, server (hlassets) | on | `0`: every `.ucas` partition is opened when the provider opens, so a missing one stops it (RC62). On: each is opened on its first read, so a server box may leave out containers it never reads (`deploy/aws/hl-files.txt`); a read from a missing one fails that read. | `hlassets/provider.rs` `Partition` |
| `OPENHL_CTRLC_OVERWRITE` | server | on | `0`: the Ctrl+C / SIGTERM / SIGHUP handler is installed only if those signals are at their default (ctrlc `try_set_handler`): a server started with them inherited as ignored (a background start from a script, `nohup`) logs "no Ctrl+C handler" and a systemd / Spot stop kills it unsaved (the first aarch64 realm). On: the server's handler replaces whatever was inherited. | `server/shutdown.rs` `install_signal_handler` |

## Added with RC64: lore-loop items 1-2 (lore agent, 2026-11-03, protocol `0x4f484c5f4d330039` unchanged, no store migration, server only)

Item 1 fixes fun-review §3.2's visible lore errors; item 2 is the Daily Prophet (`docs/design/lore-loop.md`). No wire or client
change: the agent's name rides the existing `PlayerName`, lines go out as `QuestNotice`s, and the paper is an ordinary Owl Post
letter (kind `prophet`, no sender, no parcel). Store: `world_state` keys `prophet:issue` and `prophet:notes` only.

| Variable / property | Side | Default | What the old value restores | Where |
|---|---|---|---|---|
| `bank.banker_name` (property) | server | `Gringotts' Hogsmeade agent` | `Gringotts Goblin`: the banker's old nameplate. | `server/bank.rs` `spawn_banker` |
| `bank.desk_line` (property) | server | `Gringotts keeps an agent at a desk behind Honeydukes' counter.` | empty: no line. Set: said once a session on a player's first vault request in reach (HL toast, header "Gringotts"). | `server/bank.rs` `desk_line` |
| `economy.commissions` (property) | server | Gladrags' `AugustusHill:Moonstone:30` removed, `ThomasBrown:Moonstone` 20 -> 50 | The RC63 string (with `AugustusHill:Moonstone:30,` and `ThomasBrown:Moonstone:20`). Gladrags keeps only its Rare gear order (`worldloop.rare_gear_commission`); the board's value is unchanged. | `server/quests/commissions.rs` `COMMISSIONS` |
| `economy.unrest_order` (property) | server | `Lodgok:Moonstone:20` | empty: no order (RC63). Set: while Goblin Unrest runs, HL's pro-wizard goblin Lodgok posts it once a day from the happening reserve (`economy.happening_reserve`, so no new gold; house points as every order, inside the weekly cap); everyone online gets a "Lodgok" toast. HL spawns no Lodgok body in Hogsmeade (only mission schedules), so it is delivered at Gringotts' agent. `OPENHL_HAPPENING_ORDERS=0` also removes it (no reserve). | `server/quests/commissions.rs` `unrest_orders`, `vendor_near`, `bring_to` |
| `OPENHL_PROPHET` | server | on | `0`: no Daily Prophet (RC63). | `server/prophet.rs` `enabled` |
| `prophet.every_s` (property) | server | `0` (one game week at `clock.scale`: 20,160 s = 5.6 h at 0.5) | (not a switch) real seconds between issues; issue number = Unix time / this. | `server/prophet.rs` `every_s` |
| `prophet.min_lines` / `prophet.max_lines` (properties) | server | `2` / `6` | (not switches) a week with fewer lines has no paper; at most this many lines. | `server/prophet.rs` `compose` |
| `prophet.move_frac` (property) | server | `0.15` | (not a switch) how far an item's price since the last issue must be from its 7-day median to print. | `server/prophet.rs` `pick_movers` |

## Added with the RC64 cold-start join fix (lore agent, 2026-11-03, protocol `0x4f484c5f4d330039` unchanged, no store migration, server only)

On a cold start the HTTPS auth service answered (`/v1/health` 200, connect tokens issued) about 70 s before the world loaded and
the netcode UDP server listened, so a player joining a waking realm got a token that expired (`TokenExpired`). Now, until
lightyear's server has `Started`, `GET /v1/health`, `POST /v1/login` and `POST /v1/connect` answer **503**
`{"ok":false,"starting":true,"error":"the castle is still waking"}`; the server logs "auth: the netcode server is listening;
/v1/health is ready ..." when it flips. The RC63 launcher reads the 503 as `Http { status: 503 }`: the row shows Offline with
that text, and the realms wake loop keeps polling (it joins only on `Online`, gives up only after `GIVE_UP_S`), never Incompatible.

| Variable / property | Side | Default | What the old value restores | Where |
|---|---|---|---|---|
| `OPENHL_HEALTH_WAITS_FOR_UDP` | server | on | `0`: health, login and connect answer as soon as HTTPS is up (RC63, the TokenExpired race). | `server/auth/mod.rs` `ServerStatus::starting` / `ready`; `server/auth/http.rs` `route`; `server/main.rs` `mark_ready` |

## Added with RC65: lore-loop items 3-4 (lore agent, 2026-11-03, protocol `0x4f484c5f4d330039` unchanged, no store migration, server only)

Item 3 is shop talk and the Saturday rush; item 4 is the Relief Fund (`docs/design/lore-loop.md`). No wire or client change: lines
are `QuestNotice` toasts, `/fund` is a chat line the server intercepts (like `/stall`). Store: `world_state` keys `fund:<event>:<end>`
(written in the giver's inventory transaction, `Repo::commit_fund`), audit kind `relief_fund`. `item_label("WoundCleaning")` now
reads "Wiggenweld Potion" (HL's id for it).

| Variable / property | Side | Default | What the old value restores | Where |
|---|---|---|---|---|
| `OPENHL_SHOP_TALK` | server | on | `0`: opening a shop says nothing (RC64). On: one toast from the shop's real state, once per player, shop and game day. | `server/economy/shoptalk.rs`; hook in `server/inventory.rs` `handle_vendor_open` |
| `economy.talk_dear_mul` / `economy.talk_cheap_mul` (properties) | server | `1.25` / `0.8` | (not switches) price ÷ scaled HL price at which a line is "dear this week" / "cheap: the shelves are full". | `server/economy/shoptalk.rs` `line` |
| `economy.rush_order` (property) | server | `PercivalPippin:WoundCleaning:10` | empty: no game-Friday order (RC64). Set: posted once per game Friday from the happening reserve (budget unchanged), toast to all online. | `server/quests/commissions.rs` `rush_orders` |
| (no switch) order reasons | server | on | Every commission's description now opens with why it exists (its market event's line, its happening's line, else the shop's standing trade). Text only. | `server/quests/commissions.rs` `why`, `def_of` |
| `OPENHL_RELIEF_FUND` | server | on | `0`: no Relief Fund; `/fund` answers "There's no Relief Fund on this server." (RC64: `/fund` was an unknown command). | `server/economy/fund.rs`; intercept in `server/plugins/mod.rs` chat routing |
| `economy.fund_g_per_active_hour` / `economy.fund_min_goal` (properties) | server | `2.5` / `100` | (not switches) the fund's goal: this × yesterday's active player-hours (about 200 g at 20 players), at least the minimum. | `server/economy/fund.rs` `goal_for` |
| console `/fund <name> <n>`, `/shoptalk <name> <vendor>` | server | - | Operator / test tools: the gift or the shop open goes through the same handler as the player's own `/fund` or shop open. | `server/main.rs` console; `server/economy/{fund,shoptalk}.rs` `push_console` |

## Added with RC66: lore-loop item 5 (lore agent, 2026-11-03, protocol `0x4f484c5f4d330039` unchanged, no store migration, server only)

The Market Day crowd buys at player stalls (`server/worldloop/crowd.rs`): a Plaza crowd body standing near an open stall buys what
the town is short of at no more than its living value, from a pot the board holds back. No wire or client change (the keeper gets a
`QuestNotice`). Store: `world_state` `crowd:<UTC day>` written with the keeper's inventory (`Repo::commit_with_state`, renamed from
RC65's `commit_fund`), audit kind `crowd_sale`; never an Exchange trade.

| Variable / property | Side | Default | What the old value restores | Where |
|---|---|---|---|---|
| `OPENHL_CROWD_BUYS` | server | on | `0`: no crowd buys and no hold-back from the board (RC65). | `server/quests/commissions.rs` `crowd_enabled` / `crowd_share`; `server/worldloop/crowd.rs` |
| `economy.crowd_share` (property) | server | `0.03` (the share that passed the gold gate; 0.10 / 0.08 / 0.06 / 0.05 failed it: +1.5 to +2.5 g a player-hour at 20 players) | `0`: the board keeps its whole share (RC65). Set (e.g. `0.10`): this share of the day's commission budget is held back from the board and is the crowd's pot, released hourly, each account's share paced like the board's. | `server/quests/commissions.rs` `board_budget`, `reserve_board`, `happening_room` |
| `market.crowd_every_s` / `market.crowd_reach_m` / `market.crowd_max_units` (properties) | server | `60` / `12` / `3` | (not switches) how often a shopper visits a stall, how near a crowd body must stand, the most units a visit buys. | `server/worldloop/crowd.rs` |

## Added with RC66: launcher v3 (launcher agent, 2026-11-03, protocol `0x4f484c5f4d330039` unchanged, client only)

The front end is a main menu (Play, Servers, Character, Settings, Quit) with a one-press PLAY that finds, wakes, signs in to
and joins the official realm (`launcher/flow.rs`, docs/design/launcher.md "Launcher v3"). Sign-ins are remembered on this PC.

| Variable / property | Side | Default | What the old value restores | Where |
|---|---|---|---|---|
| `OPENHL_LAUNCHER_V2` | client | unset (v3) | `1`: the v2 shell (Home / Play / Characters / Friends / Profile / Settings tabs, Home's Continue / Play offline), RC65's except sign-in: after 1.0.7 its name screen takes only a display name and it joins without an account (no server account form). | `client/launcher/mod.rs` `v3`; every v3 branch reads `LauncherState::v3` |
| `OPENHL_REMEMBER_SESSION` | client | on | `0`: sign-ins are not kept (no `session.json` or `openhl_account.json` written or read); every launch asks to sign in again. | `client/net/account.rs` `remember_enabled`, `Sessions`, `AccountSession::{remember, restore}` |
| `OPENHL_SESSION_FILE` | client | `<OpenHL home>/session.json` | (path override, tests) where remembered sign-ins live: one refresh token per server, re-saved on every rotation, removed on Sign out or when the server refuses it. Never a password. | `client/net/account.rs` `sessions_path` |
| `OPENHL_NO_WAKE` | client | unset | `1`: PLAY never wakes a sleeping realm (it stops with "<realm> is asleep."): test runs against the live directory. | `client/launcher/flow.rs` `PlayFlow::no_wake` |
| `OPENHL_UPDATE_URL` | client | the built-in `UPDATE_URL` (empty) | (not a switch) where "Update OpenHL" opens when a realm runs a newer protocol; empty: the button reads "Try again". | `client/launcher/flow.rs` `update_url` |

Server list (v3 only): "This PC" sorts last and the first realm stays selected until the player picks a row
(`ServersState::{this_pc_last, picked}`); `OPENHL_LAUNCHER_V2=1` restores the old order and selection.
| `OPENHL_SETTINGS_ADVANCED` | client | unset | `1`: v3 Settings > Graphics shows Texture memory (− / +) again; otherwise it follows the quality (`hw::TierKnobs::for_quality`). Settings' new `quality_auto` (Quality "Auto" = the hardware detector's recommendation) defaults to false. | `client/launcher/shell.rs` `settings_v3`, `ui.rs` `Act::QualityCycle` |
| `OPENHL_CREATOR_COVER` | client | on | `0`: the launcher's creator shows its frame at once (before RC66), even while the preview avatar builds and the first 3D view's shaders compile. On: a "Loading…" cover until the preview is settled and no pipeline has compiled for 20 frames (cap 90 s), then the creator redraws its frame. | `client/launcher/frontend.rs` `creator_cover`, `spawn_creator_cover` |

## Added with RC67: lore-loop item 6 (lore agent, 2026-11-03, protocol `0x4f484c5f4d330039` unchanged, no store migration, server only)

Isidora's papers and the Keepers' trail (`server/quests/isidora.rs`, `docs/design/lore-loop.md` §6). A Year 6-7 student who reads a
Restricted Section tome gets the next of 7 papers (HL `RichPaperDefinition` body keys, text read from the install's dictionary at
runtime) as an Owl Post letter with no parcel (kind `isidora`, no sender id). After papers 3, 5 and 6 the trail waits at Percival
Rackham's tower (T4), then the two Pensieve tombs (T5), each cleared by a study group inside it. The 7th paper earns a title. No
gold. No wire or client change (letters, `ServerNotice` toasts, a "What next?" line). Store: quest counters `isidora:read` and
`isidora:cleared` (`quest_counters`), the title as `SchoolOp::Title`. `enemies::Enemies` gains `volume_clears` (a dungeon volume
cleared) and `dungeon_volumes`; nothing else reads them.

| Variable / property | Side | Default | What the old value restores | Where |
|---|---|---|---|---|
| `OPENHL_ISIDORA` | server | on | `0`: no papers, no trail, no guide line (RC66: a tome read gives only its Study Notes). | `server/quests/isidora.rs` `enabled` |
| `isidora.min_year` / `isidora.group_min` / `isidora.clear_share` (properties) | server | `6` / `2` / `0.6` | (not switches) the lowest Year that finds papers; study group mates (you included) who must be inside a trail dungeon for a volume clear to count (`1`: alone); the share of the dungeon's spawn volumes the group clears in one dungeon cycle. | `server/quests/isidora.rs` `watch_reads`, `watch_clears`, `tally` |
| `isidora.title` / `isidora.sender` (properties) | server | "Keeper of Isidora's Papers" / "Isidora's papers" | (text) the last paper's title; the letters' sender line. | `server/quests/isidora.rs` |

## Added with the shared store, phase 1 (lore agent, 2026-11-04, protocol `0x4f484c5f4d330039` unchanged, no store migration)

`docs/design/shared-store.md` phase 1: the store's SQL is portable (`server/store/db.rs`) and runs on SQLite (unchanged default) or
Postgres (`server/store/pg.rs`, `PgRepo`, baseline `store/pg/0001_baseline.sql` = SQLite schema v19). The SQLite path is unchanged
in behaviour; a store opens on Postgres only when given a `postgres://` URL.

| Variable / property | Side | Default | What the old value restores | Where |
|---|---|---|---|---|
| `--db postgres://user@host:port/db` / `OPENHL_SERVER_DB` | server | the SQLite file | (not a switch) a `postgres://` or `postgresql://` location opens the store on Postgres (baseline created on an empty database); anything else is the SQLite file as before. Logs, `/status` and the hosting checklist print it without its password; crash reports and backups stay beside the default SQLite location. | `server/store/mod.rs` `Store::open`, `location`, `file_anchor`; `main.rs` |
| `OPENHL_PG_PASSWORD` | server | unset | (secret) the Postgres password, so it needn't be in the URL. Never logged. | `server/store/db.rs` `PgDb::connect` |
| `OPENHL_TEST_PG_URL` | tests | unset (Postgres half skipped) | (tests only) a throwaway Postgres database: the store contract tests (`store::tests::backends`) and `store::db` tests also run there, each in its own schema, dropped afterwards. Dev Postgres: `scratch\pg\pg.sh start` -> `postgres://openhl@127.0.0.1:55432/openhl_test`. | `server/store/tests.rs`, `server/store/db.rs` |

## Added with the shared store, phase 1 leftovers + phase 2 (lore agent, 2026-11-04, protocol unchanged, no store migration)

| Variable / property | Side | Default | What the old value restores | Where |
|---|---|---|---|---|
| `OPENHL_PG_CA` | server | unset | (path) the PEM CA bundle a Postgres server certificate must chain to (e.g. RDS's us-east-2 bundle). Set: TLS (rustls, ring), chain *and* host name verified. URL `sslmode`: `disable` = plain; `require` / `verify-ca` / `verify-full` = TLS, refused at start without `OPENHL_PG_CA` (stricter than libpq's `require`, which skips verification); none / `prefer` = TLS if a CA is set, else plain (local development). | `server/store/db.rs` `PgDb::connect_with`, `tls_config` |
| (Postgres store) auth lane | server | on for Postgres, off for SQLite | (not a switch) a Postgres store opens a second connection on its own thread (`store-auth`) for the HTTPS auth endpoints (`Store::auth_blocking`), so logins never queue behind saves. A SQLite store keeps the single writer (no change). | `server/store/mod.rs` `spawn_with_auth`; `server/auth/http.rs` |
| `openhl-server db check --db postgres://...` / `db export --db <file or URL> --out <file.db>` | tool | — | `db check` on a Postgres store: version, schema, row counts, orphans, impossible values, sessions (read-only session); `db export`: a portable SQLite copy at this schema from one consistent snapshot (holds the store's secrets). | `server/store/check.rs`, `server/store/export.rs` |
| `OPENHL_TEST_PG_ALL` | tests | unset | `1` (with `OPENHL_TEST_PG_URL`): every in-memory test store is a Postgres schema, so the whole server suite runs on Postgres. | `server/store/sqlite.rs` `memory` |
| `OPENHL_TEST_PG_TLS_URL` / `OPENHL_TEST_PG_CA` / `OPENHL_TEST_PG_OTHER_CA` | tests | unset (skipped) | a `postgres://...@localhost` URL of a TLS-enabled Postgres, its CA and an unrelated CA: `store::db::tests::tls_verifies_the_server_certificate`. Dev set-up: `scratch\pg\tls` (30-day test certs), `ssl = on` in `scratch\pg\data\postgresql.conf`. | `server/store/db.rs` |

## Added with the shared store, phases 3 and 4 (shared-store agent, 2026-11-04, protocol `0x4f484c5f4d330039` unchanged, store migration 20)

`docs/design/shared-store.md` phases 3-4: several realms on one Postgres store stay correct. Migration 20 (both backends): the account
lease (`accounts.lease_realm`, `lease_character`, `lease_until`), realm-local `world_state` / `node_state` rows (`realm` in the key), the
audit log's and `vendor_stock`'s writing realm, shared pots (`pots`), the change feed (`store_changes`), realm slots (`realms`). On a
SQLite store (self-hosted) the realm is `""` and alone: every check passes as before, and the same code runs.

| Variable / property | Side | Default | What the old value restores | Where |
|---|---|---|---|---|
| `OPENHL_REALM_ID` | server | unset (then `OPENHL_SERVER_NAME`) | (not a switch) the realm a Postgres store speaks for: its leases, its channel's rows, its id slot; players read it in "<character> is in <realm>". A Postgres store refuses to start with neither set. SQLite ignores it. | `server/store/realm.rs` `configured_id`; `server/store/mod.rs` `Store::open` |
| `OPENHL_LEASE` | server | on | `0`: no account lease and no write fence: a join never checks another realm, connect tokens are issued as before, a realm writes any account (one realm only). | `server/store/realm.rs` `lease_enabled`, `take_lease`, `holder`, `fence`; `server/realm_sync.rs` |
| `realm.lease_s` / `realm.lease_renew_s` (properties) | server | `90` / `30` s | (not switches) how long an account's lease lasts unrenewed (a lost host frees its players after it), and how often a realm renews everyone in it (a lease lost to another realm unlinks the player here: "your account is playing in another realm"). | `server/store/realm.rs`, `server/realm_sync.rs` `renew_leases` |
| `OPENHL_REALM_REFRESH` | server | on (shared stores only) | `0`: a realm never reloads its caches (Exchange book, commission board, funds, house projects, social standings, Dark flags, holiday awards) from other realms' changes. | `server/realm_sync.rs` `poll_changes` |
| `realm.refresh_s` (property) | server | `2` s | (not a switch) how often a realm on a shared store polls the other realms' change counters (`store_changes`), and syncs its shops' trades. | `server/realm_sync.rs`, `server/economy/stock.rs` |
| `OPENHL_EXCHANGE_DB_MATCH` | server | on | `0`: the realm's cached book is the authority again (the commit writes its own guess; one realm only). On: every placement, cancel and expiry is matched against the stored book under the item's lock (`store::exchange::derive`), and a realm whose guess differed reloads its book. | `server/store/exchange.rs` `db_match_enabled`, `commit`; `server/economy/exchange.rs` `derive` |
| (behaviour) commission deliveries, Market Day crowd sales, the smuggler's and the fence's purchases | server | — | (not switches) the galleons are drawn from the shared pot first (commission: the stored board's room and the day's budget; crowd / smuggler / fence: `pots` `crowd:`, `smuggler:`, `fence:<day>` under the same caps), and the player is paid on its yes (a frame or two later on a store; at once without one). A refused draw: "Someone else filled that order first." / the NPC is short of gold. RC61's `world_state` day books seed the smuggler's and fence's pots once. | `quests/commissions.rs` `deliver_requests`, `worldloop/crowd.rs`, `contraband.rs` `handle`, `vivarium.rs` `fence_sales` |
| (behaviour) Relief Fund gifts and house project donations | server | — | (not switches) applied to the stored fund / project under its lock; what it no longer has room for (another realm's givers got there first) comes back by owl (kind `returned`, from "The Relief Fund" / "<House> prefects"). RC67: refused, or over-counted. | `store/sqlite.rs` `update_with_state`, `store/crafts.rs` `donate`, `economy/fund.rs` |
| (behaviour) shop stock | server | — | (not a switch) trades leave as deltas merged into each stored line (restocked from its time) instead of every line overwritten every 30 s; on a shared store other realms' lines come back each `realm.refresh_s`. | `store/exchange.rs` `sync_stock`, `economy/stock.rs` |
| `/economy order <name> buy\|sell <item> <qty> <price>` / `cancel <name> <id>` / `deliver <name> [commission]` (console) | server | — | (operators, drills) an Exchange order (by owl, wherever the player stands), cancel or commission delivery as if the player had sent it; the same rules. | `server/economy/mod.rs` `console`, `economy/exchange.rs` `push_console` |
| `OPENHL_SHARED_SIGNIN` | client | on | `0`: a remembered sign-in serves only its own server (RC66). On: one sign-in per realms directory; joining another realm of it refreshes the session there (accounts and sessions are shared) and replaces the sibling's entry in `session.json`. | `client/net/account.rs` `Sessions::get_in`, `AccountSession::restore_at`; `client/launcher/ui.rs` `directory_of` |

## Added with the shared store, phase 6a: database outages (shared-store agent, 2026-11-04, protocol `0x4f484c5f4d330039` unchanged, no store migration)

`docs/design/shared-store.md` "Failure modes": a realm on a Postgres store rides out its database going away. The writer reconnects with
backoff (TLS again, statements prepared again, realm and search path set again) and holds every later job in order; a job the drop cut
off runs again, unless the drop cut off its COMMIT and `txid_status` says it landed. While the database is away: health, login, register,
refresh and connect answer a retryable 503, new joins are refused, money actions answer "The ledgers are closed for a moment. Try again
shortly.", play goes on. After `realm.outage_stop_s` the realm saves what it can and stops with exit 69; a start waits for the database.
SQLite stores (self-hosted) never go away, so nothing changes for them (store jobs are `FnMut` now so a Postgres writer can run one again;
on SQLite each still runs once).

| Variable / property | Side | Default | What the old value restores | Where |
|---|---|---|---|---|
| `OPENHL_STORE_OUTAGE` | server | on | `0`: phase 5's behaviour: no reconnect (a job the database drops fails, and so does every later one), no boot wait (a realm started while the database is down exits 1), no closed ledgers, no 503s, no outage stop. | `server/store/mod.rs` `outage_handling`, `run_job`, `until_reachable`, `Store::down_for` |
| `realm.outage_stop_s` (property) | server | `300` s | (not a switch) how long a realm plays on without its database before it saves what it can and stops with exit 69 (`shutdown::STORE_EXIT`, BSD `EX_UNAVAILABLE`; systemd's `Restart=always` starts it again; keep 69 out of `RestartPreventExitStatus`). | `server/realm_sync.rs` `watch_store`, `outage_stop` |
| `realm.outage_queue_max` (property) | server | `20000` jobs | (not a switch) most store jobs held while the database is away; reaching it stops the realm early, the same way (nothing is dropped before that stop's flush). | `server/realm_sync.rs` `outage_stop` |
| `realm.outage_flush_s` (property) | server | `30` s | (not a switch) at any stop, how long the store still waits for an unreachable database; what is left then is logged by kind ("store: N queued job(s) were never written ...: character state xN, ...") and lost. | `server/store/mod.rs` `StoreThread::shutdown` |
| `OPENHL_LEASE_GUARD` | server | on | `0`: the phases 3-4 lease: a renewal takes back any free lease (so a realm back from an outage could take back an account another realm played and released, then write its queued saves over it), the fence checks only who holds the account now, no renewal before writes, no fence on non-inventory writes. | `server/store/realm.rs` `guard_enabled`, `renew`, `guard`, `fence`, `fence_local` |
| (behaviour) the lease across an outage | server | — | (not a switch) the writer renews this realm's leases before any job once one may be near its end by the local clock (`realm.lease_s` minus a quarter, 5-30 s); a lease is renewed only while the stored row still names this realm (lapsed or not), and one another realm took is lost for good: every later write for that account (inventory, position, quests, school, crafts, bank, mail sent, loadout, collectibles, Floo) is refused ("lease fence") and the player unlinked ("your account is playing in another realm"). Inventory writes lock the account row (Postgres) so a realm taking a lapsed lease waits for, then loads, the write. | `server/store/realm.rs`, `server/store/sqlite.rs` |
| (behaviour) TCP keepalives | server | — | (not a switch) Postgres connections connect within 5 s, send keepalives after 10 s idle (every 5 s, 3 tries) and (Linux) give up on unacknowledged sends after 30 s, so a silent network shows up in seconds; a job running 10 s on a shared store also counts as an outage. The URL's own `connect_timeout` / `tcp_user_timeout` win. | `server/store/db.rs` `PgDb::connect_with`, `server/store/mod.rs` `STALL` |

## Added with the shared store, phase 6 (shared-store agent, 2026-11-04, protocol `0x4f484c5f4d330039` unchanged, no store migration)

A Postgres store is backed up by the database (RDS automated snapshots with point-in-time recovery), so the server no longer tries a
file backup it can't take (it logged a WARN at start and an ERROR every night). SQLite stores are unchanged.

| Variable / property | Side | Default | What the old value restores | Where |
|---|---|---|---|---|
| `persist.db_backups` (property) | server | `RDS snapshots/PITR` | (not a switch) on a Postgres store: no start-up, nightly or `/backup` file backup; one INFO line at start ("backups: <this>"), and `/status` and `/backup` say the same. Set it to how a self-hosted Postgres is backed up (e.g. "pg_dump nightly"). Ignored on SQLite. There is nothing to restore: the old path only logged the failure. | `server/persist.rs` `PersistConfig::db_backups_for`, `nightly_backup`, `admin_commands`; `server/main.rs`; `server/status.rs` |
| `OPENHL_TRUST_CONFIRM` | client | off | `1`: PLAY's "Trust it" on a realm whose certificate changed opens RC66's confirmation (forget the old pin; the next contact trusts whatever it is shown). Off: the click pins exactly the fingerprint the realm presented and presses PLAY again (one step). | `client/launcher/ui.rs` `trust_in_one_step`, `client/net/account.rs` `trust` |
| `OPENHL_DIRECTORY_CERTS` | client | on | `0`: never trust a changed realm certificate from the directory. On: when the realms directory was reached over verified HTTPS (WebPKI) and its entry carries `"cert": "<SHA-256 AA:BB:..>"` equal to the realm's new certificate, the launcher re-pins it without asking (once per press) and carries on. Inert until the directory publishes `cert` (it doesn't yet); a listed realm without it gets the one-step "Trust it". | `client/launcher/flow.rs` `on_health`, `Do::Repin`; `client/launcher/realms.rs` `Realm::cert` |

## Added with the infirmary respawn fix (rc73, 2026-11-04, protocol `0x4f484c5f4d330039` unchanged, server only)

The server picked the KO respawn spot once at boot, from the first surface under the Hospital Wing's fast-travel point, while
the world's colliders were still streaming in. Whichever region had loaded first won: on 4 of the rc72 gate's 9 boots the spot sat
6.4 / 8.7 / 14.0 m under the ward's floor (a roof or the courtyard below), for the whole run. The probe now waits until the ward's
collision is in (`WorldCollision::ground_ready` at the point, the same rule `transit` releases a jump on); the `InfirmaryWarmup`
focus keeps it resident. A KO before then wakes at the fast-travel point itself, held by `transit` (frozen, behind the owner's
curtain) until that ground is ready, then dropped onto the first floor under it. The server logs the resolved spot once
("combat: infirmary respawn point on the ground at (x, y, z), N m below the fast-travel point (after K probe(s))").

| Variable / property | Side | Default | What the old value restores | Where |
|---|---|---|---|---|
| `OPENHL_RESPAWN_GROUND_WAIT` / `combat.respawn_ground_wait` (property) | server | on | `0` / `false`: the first surface found under the infirmary point wins, even while the ward is still loading (RC63-rc72: respawns 6-14 m under the floor on some boots). | `crates/server/src/combat.rs` `find_respawn_ground`, `infirmary_ground_ready` |

## Added with prefects who report (rc74, 2026-11-04, lore-loop §7, protocol `0x4f484c5f4d330039` unchanged, server only)

Year 5-7 students stand for prefect (`/prefect stand`); each house's places (`prefect.per_house`, `prefect.per_big_house` at
`prefect.big_house_members` term-active members) are filled from the stands by the term before's house points. On duty during
curfew (`/prefect duty`) a prefect isn't out of bounds, and `/prefect report <name>` (within `prefect.report_m`, in line of sight,
out of bounds, not disillusioned; `prefect.reports_per_student` a night, `prefect.reports_per_shift` a shift) raises the portraits'
alarm. `prefect.pay_spots` patrol spots pay `prefect.pay_hp` house points a night, `prefect.pay_week_cap` a week; reports pay
nothing and nothing pays gold. Marked Dark: the badge is lost for the term and the Daily Prophet prints the name. The roster is
`world_state` `school:prefects:<term>`, shared by every realm on the store. The server logs "school: prefect X reports Y" and
"school: Prefect X raises the alarm about Y; W comes to investigate".

| Variable / property | Side | Default | What the old value restores | Where |
|---|---|---|---|---|
| `OPENHL_PREFECTS` | server | on | `0`: no prefects (rc73): `/prefect` answers "There are no prefects on this server", no picks, duty, reports, pay or badge, and the roster rows are left as they are. | `crates/server/src/school/prefects.rs`; intercept in `server/plugins/mod.rs` chat routing; `school/curfew.rs` `PrefectReport`, `on_duty` |

## Added with the Term's Tale (rc75, 2026-11-04, lore-loop §8 without its finale, protocol `0x4f484c5f4d330039` unchanged, server only)

Each 28-day term tells one tale, chosen by its house project (`tale.tales`: Restore the Greenhouses and Restock the Potions
Classroom tell Rookwood's dark wizards, Stock the Hospital Wing the Dragon Pox, Rethread the Enchanted Loom Ranrok's loyalists),
in four weekly acts: rumours, incidents, the Ministry's crackdown, the reckoning. Each act gives the tale's incursions
`tale.act_share` of the incursions' slots in the happening rotation and its day-long market event `tale.market_share` of the
daily roll; every happening and event keeps a slot, and the incursions' total share is unchanged. Act 3 holds the smuggler's heat
at `tale.crackdown_heat`, kept below his `lie_low_at`. A public Threat (`tale.threat_start`, held below `tale.hold_below`): +
`tale.rise` for a raid that ends uncleared while anyone is online, − `tale.fall` ÷ the server's size for one cleared, − 1 per
`tale.project_goods` × the size of house-project goods; the size is yesterday's active player-hours ÷ `tale.threat_hours`
(within `tale.min_scale`-`tale.max_scale`). It pays nothing. Act 4 only reports the outcome (no finale yet). The Daily Prophet
prints one line an issue; "What next?" says the act with a happening; an act's start is a toast. `world_state` `tale:<term>`,
shared by every realm on the store. The server logs "tale: term N tells ...", "tale: a raid ended uncleared ...", "tale: a raid
was cleared", "tale: Threat x (term N: ...)" and "tale: term N is over: held|lost". Console `/tale`, `/tale advance [days]`
(the tale's own clock, memory only), `/tale reset`.

| Variable / property | Side | Default | What the old value restores | Where |
|---|---|---|---|---|
| `OPENHL_TALE` | server | on | `0`: no tale (rc74): the plain happening rotation and daily roll, no heat floor, no Threat, no Prophet or guide line, no toast; stored `tale:<term>` rows are left as they are. | `crates/server/src/tale.rs`; hooks in `quests/happenings.rs` (`Happenings::weights`, `MarketEvents::weights`), `contraband.rs` (`set_heat_floor`), `prophet.rs` (`Facts::tale`), `quests/guide.rs` (`GuideWorld::tale`) |

## Added with the launch economy (rc76, 2026-11-14, protocol `0x4f484c5f4d330039` unchanged, server only)

Dungeon chests pay goods, not gold: every chest pays a small purse (`dungeon.loot` bands T1 1-3 ... T5 6-12 g x the Contested
1.25), but an account takes at most `dungeon.gold_daily_max` (40 g; 20 since rc140) a real day from dungeon chests, every dungeon, character and
realm together (`economy_daily` tallies, no migration). HL's loot coin always becomes a roll of the band's materials, and a
dungeon with more than `dungeon.run_chests` (16) chests pays a 16-chest run (DeathlyHallows_Dungeon has 133). Gear comes from
each band's gear odds: a chance per chest, then a rarity that falls as power rises (T1 tops out at Rare, Legendary only from T3
boss caches and T4/T5), from HL's own `RONE_Gear_<Slot>_<Rarity>` pools; an account finds at most `dungeon.rare_daily` (3)
Epic-or-better pieces a day (the rest come out Rare), and a Legendary find is announced in its dungeon. Stashes are looted once
per account a cycle. Gladrags no longer lists Legendary gear and prices Epic x4 (`economy.shop_gear_mul`). New students start in
HL's school uniform and robe, Basic and bound (`economy.starter_kit`). Launch audit fixes: formal duels only for quest duel wins;
no player damage to a student in a lesson; text mutes and account bans (`/mute`, `/ban`, shared `world_state` `mod:list`, refused
at `/v1/connect`, admins in game); reserved names (`admin` made only by the console's `/admin claim`); Room-only hints, help and the
Enchanting mastery hidden or refused while the Room is closed; trade-window gold needs the owl's playtime; a 1 % bank withdrawal
fee. Owner rulings: Hogsmeade is soft (nobody barred; staff in the village send under-age students back through the curfew's
catch ladder), the castle is a safe zone with a professor stepping in, and missing your own class is truancy.

| Variable / property | Side | Default | What the old value restores | Where |
|---|---|---|---|---|
| `OPENHL_DUNGEON_GOODS` | server | on | `0`: rc75's dungeon chests: Stage A's `dungeon.loot` table (every chest's purse, HL's loot coin, HL's gear pools and the Legendary pool in caches), no daily gold or rare-find allowance, no run thinning, stashes per character. | `crates/server/src/dungeon_loot.rs`, `dungeon_world.rs` (`chests`), `economy/mod.rs` (`Switches::dungeon_goods`, `DayRow` tallies) |
| `OPENHL_STARTER_ROBES` | server | on | `0`: a new character wears nothing (rc75; the look is the creator's, no stats either way). | `crates/server/src/inventory.rs` (`starter_kit`), `persist.rs` (`apply_restore`) |
| `OPENHL_SHOP_GEAR_CURVE` | server | on | `0`: shops list every rarity of HL's gear pools at the scaled HL price (Legendary 100 g at Gladrags). | `crates/server/src/inventory.rs` (`VendorCatalogRes::price_gear`) |
| `OPENHL_FORMAL_DUELS_ONLY` | server | on | `0`: any player knock-out counts as a duel win for tasks and the Duelling Hour (rc75). | `crates/server/src/quests/feed.rs` |
| `OPENHL_LESSON_PROTECT` | server | on | `0`: players can hit students in a lesson (rc75). | `crates/server/src/conduct.rs` (`lesson_gate`) |
| `OPENHL_MODERATION` | server | on | `0`: no mutes or bans (rc75: `/kick` only); a stored `mod:list` is left as it is. | `crates/server/src/moderation.rs`; hooks in `plugins/mod.rs` (chat), `auth/http.rs` (`connect`), `main.rs` (console) |
| `OPENHL_RESERVED_NAMES` | server | on | `0`: any account or character name the format allows (rc75). | `crates/server/src/auth/names.rs`, `auth/http.rs` |
| `OPENHL_HIDE_CLOSED_ROOM` | server | on | `0`: while the Room is closed, `/help` still lists `/room`, `/decor`, `/loom`, "What next?" shows beast, rent and generator chores, a full-pen capture says the beast "got away", and Enchanting can be mastered (rc75). | `plugins/mod.rs` (`game_commands`), `quests/econ_hints.rs`, `gathering.rs` (`capture_outcomes`), `crafts.rs` (`master_craft`) |
| `OPENHL_TRADE_GOLD_GATE` | server | on | `0`: any character can offer galleons in the trade window (rc75). | `crates/server/src/trade.rs` (`gold_gate`) |
| `OPENHL_BANK_FEE` | server | on | `0`: withdrawals are free (rc75); `bank.withdraw_fee_pct` 0 does the same. | `crates/server/src/bank.rs` (`withdraw_fee`) |
| `OPENHL_HOGSMEADE_WATCH` | server | on | `0`: nobody watches Hogsmeade (no staff detection, no caretaker errands, no guide line). `school.hogsmeade_hard_bar` true restores rc75's shop refusal; `school.hogsmeade_weekday_years` 2 is HL's Year 3+ rule (0: any day). | `crates/server/src/school/hogsmeade.rs`, `school/curfew.rs` (`tick`), `quests/guide.rs` (`school_lines`) |
| `OPENHL_CASTLE_SAFE` | server | on | `0`: player hits land inside the castle (rc75). Regions: `school.castle_safe_regions`. | `crates/server/src/school/discipline.rs` (`castle_gate`, `castle_intervene`) |
| `OPENHL_TRUANCY` | server | on | `0`: missing a class has no consequence (rc75). | `crates/server/src/school/discipline.rs` (`truancy`) |
| `school.exam_enrol_end` | server | 1400 | `1030`: rc75's half-hour window (one real minute every 5.6 h at the default clock). | `crates/shared/src/school.rs`, `server/src/school/exams.rs` |
| `school.projects` | server | Loom project in wild and dungeon goods; rc120: the Potions Classroom (`potions`) also takes `Wolf_Byproduct:1000+Dugbog_Pellet:100` (fight drops, house points only) | rc75's value: the Loom project's beast by-products (Jobberknoll, Mooncalf, Puffskein, Unicorn, Thestral). rc119's value: drop the two `potions` rows. | `crates/server/src/school/house.rs` |
| `OPENHL_ISIDORA_OPEN_T5` | server | on | `0`: Isidora's last place is `Pensieve_Tomb_2` again (closed by `dungeons.disabled`, so the last paper and title are out of reach). | `crates/server/src/quests/isidora.rs` (`places`) |

## Fixed after the rc76 end-to-end checks (rc77, 2026-11-14, protocol `0x4f484c5f4d330039` unchanged, server only)

The castle safe zone is decided by the most specific place a body stands in (the smallest castle wing or interior box
holding its feet; HL's coarse `hw_cluster_*` streaming cells skipped), and a hall or interior counts only under a roof (a
ray 60 m up hits something); the courtyards count open to the sky. rc76 also counted any safe region's box, and those boxes
take in the suspension, stone and viaduct bridges and the grounds by the west wall. Either side inside stops the hit (the
attacker's spot or the victim's). Truancy counts a slot of the timetable once (Charms and Potions side by side are one
class), only a detention being served excuses it, and a class is missed only when it runs out with the student connected
to its end (a client that dies mid-class, a parked body or an admin `/time` jump is not a miss). Reserved names no longer
refuse ordinary names that start or end with a short staff word (Gustaf, Falstaff, Stafford, Downer, Observer), and now
also catch Cyrillic / Greek / accented look-alikes and "Mr / Mrs / Madam" + a staff surname. A gold withdrawal tells the
player the fee; the trade window's gold refusal says when galleons unlock. Console `/chatas <name> <line>` (test hook):
a chat line enters the chat loop as that player's client would send it.

| Switch | Side | Default | What `0` / the old value does | Code |
|---|---|---|---|---|
| `OPENHL_CASTLE_ROOF` | server | on | `0`: rc76's rule (the streaming cell, or any safe region's box, holds the feet; no roof needed). | `crates/server/src/school/discipline.rs` (`in_castle`, `castle_rule`, `specific_region`) |

## Added for launch (rc78, 2026-11-14, protocol `0x4f484c5f4d330039` unchanged, server only)

The roleplay layer (`crates/server/src/rp.rs`): `/me`, `/ooc`, `/looc` and `/roll` go out through the chat route (rate
limit, mutes, plugins' `player.chat`) on the say or global channel; `/bio`, `/inspect`, `/ignore`, `/unignore`, `/report`
and the moderators' `/reports` are kept in shared `world_state` rows (`rp:bios`, `rp:ignores`, `rp:reports`). The
repeatable gold sinks (`crates/server/src/sinks.rs`): titles lettered at Tomes and Scrolls, Gringotts vault tiers
(`bank:tiers`) and house-banner gifts (`banner:<week>`, named in the Daily Prophet). While the Room of Requirement is
closed the commission board is `economy.commissions_room_closed` (no beast by-products), and no order pays more for an
item than a shop's floor price for it. Console: `/reports [n]`, `/sink <name> </titles ...|/vault ...|/banner ...>`.

| Switch | Side | Default | What `0` / the old value does | Code |
|---|---|---|---|---|
| `OPENHL_RP` | server | on | `0`: no `/me /ooc /looc /roll /bio /inspect /ignore /unignore /report /reports` (they fall through to the plugins as unknown commands, rc77); stored rows are left as they are. | `crates/server/src/rp.rs`; hooks in `plugins/mod.rs` (`chat_command`, `collect`, chat delivery) |
| `OPENHL_TITLE_SHOP` | server | on | `0`: no titles for sale (`/titles` unknown, no shop line or "What next?" line). Titles bought stay owned. | `crates/server/src/sinks.rs`, `economy/shoptalk.rs`, `quests/econ_hints.rs` |
| `OPENHL_VAULT_TIERS` | server | on | `0`: every vault holds `bank.max_stacks` (120) kinds of item (rc77) and `/vault` is unknown; bought tiers are kept. | `crates/server/src/sinks.rs` (`vault_room`), `bank.rs` |
| `OPENHL_HOUSE_BANNER` | server | on | `0`: no banner gifts (`/banner` unknown); the Prophet prints no banner line. | `crates/server/src/sinks.rs`, `prophet.rs` (`banner_line`) |
| `OPENHL_ROUND` | server | on | `0`: no rounds at the Three Broomsticks (`/round` unknown, left out of `/help`). Off too while `wellfed.on` is false. | `crates/server/src/sinks.rs` (`round_enabled`, `round`) |
| `OPENHL_LAUNCH_BOARD` | server | on | `0`: the board is `economy.commissions` whatever the Room (rc77: beast by-product orders while the Room is closed). An empty `economy.commissions_room_closed` does the same. | `crates/server/src/quests/commissions.rs` (`board_spec`) |
| `OPENHL_COMMISSION_SHOP_CAP` | server | on | `0`: orders pay `commission_pay_mul` x the living value with no shop cap (rc77; a shop's goods could be bought and delivered for more on Market Day). `economy.commission_shop_pay_cap` 0 does the same. | `crates/server/src/quests/commissions.rs` (`shop_cap`, `cap_rows`) |
| `sinks.vault_free_stacks` | server | 40 | `120` (= `bank.max_stacks`): every vault as large as rc77's before any tier. | `crates/server/src/sinks.rs` |

## Fixed by the new-player walk (rc80, 2026-11-14, protocol `0x4f484c5f4d330039` unchanged, server only)

A brand-new Year 1 walked headless on a local launch-config server (accounts, NPC population, Room closed). New console
diagnostic: `/dungeon reach <player>` (a walking route, no spells, from where the player stands in their dungeon to every
chest; blocked routes name the shut door, gate or web nearest the stop). New properties: `school.truancy_lead_min` (20),
`quests.first_dungeons` (the T1 dungeons with a chest a Year 1 walks to).

| Switch | Side | Default | What `0` / the old value does | Code |
|---|---|---|---|---|
| `OPENHL_TRUANCY_FAIR` | server | on | `0`: rc77's truancy (online by `school.truancy_grace_min` into a class, decided at its end): a new character spawning before a bell, or a late joiner in the lesson's 30-minute late window, was truant. | `crates/server/src/school/discipline.rs` (`slot_counts`, `is_miss`, `truancy`) |
| `OPENHL_SOFT_BAR_HINTS` | server | on | `0`: "What next?" calls Hogsmeade's shops shut to Years 1-2 on school days (rc79) even though `school.hogsmeade_hard_bar` false lets them buy. | `crates/server/src/quests/econ_hints.rs` (`gather`) |
| `OPENHL_GUIDE_QUEST_ORDER` | server | on | `0`: active quests listed by id (rc79: three commission rows for goods the student lacks came before the starter chain). | `crates/server/src/quests/guide.rs` (`suggest`, `kind_rank`) |
| `OPENHL_GUIDE_FIT_DUNGEONS` | server | on | `0`: dungeon waypoints go to the nearest entrance of any band, sealed ones included (rc79: the closed Room's door, or the chestless Hogwarts_Dungeon_02, for "Into the Depths"). `quests.first_dungeons` empty: every open T1 for Year 1. | `crates/server/src/quests/guide.rs` (`waypoint`) |
| `OPENHL_GUIDE_SHORT_CLASS` | server | on | `0`: the guide names the next class of the day (rc132). On: a student short for their exam is pointed at the next class of a subject the exam still needs, at the same bell, or later that day when every class before it can be missed without truancy (`Student::truancy_from`). | `crates/server/src/quests/guide.rs` (`class_for`, `short_subjects`) |
| `OPENHL_SOLO_TASKS` | server | on | `0`: daily, weekly and house-board picks include the duel-win tasks (rc79), which since rc76 need a consenting formal-duel partner. | `crates/server/src/quests/content.rs` (`build`) |
| `OPENHL_CASTLE_INTERIOR_AREA` | server | on | `0`: `hwi_*` castle interiors count as the Highlands (rc79: a page in the Great Hall never moved "pages in the castle"). | `crates/server/src/quests/model.rs` (`Area::of_region`) |
| `OPENHL_BALLOON_SWEEP` | server | on | `0`: balloons pop only from region objects hit by a wall impact within 3 m (rc79: none exist, so no balloon could pop). | `crates/server/src/collectibles.rs` (`balloon_sweep`, `db_balloons`) |

## Fixed by the player-loop walk (rc81, 2026-11-14, protocol `0x4f484c5f4d330039` unchanged)

The headless bot now sends what a player's screens send (client `net/bot_headless.rs`, bots only): shop buy / sell,
Floo, E-use, chat lines (`/stall`, `/ex`, `/trade`, `/owl`); the hunt brain casts at its target; `tail <file>` runs steps
appended to a control file. Every economy loop was then walked on a local launch-config server (Postgres).

| Switch | Side | Default | What `0` / the old value does | Code |
|---|---|---|---|---|
| `OPENHL_EX_BAND_TEXT` | server | on | `0`: an Exchange price outside the band is refused with "the goblins won't take that price" only (rc81: on an empty book nothing told a first seller the band); on, the refusal adds "they take <item> at <lo>-<hi> g". | `crates/server/src/economy/exchange.rs` (`band_refusal`) |
| `OPENHL_SELL_ZERO_REFUSE` | server | on | `0`: past the day's buy-back a cheap item sells for 0 g (rc81: 7 Spider Fangs went for nothing, "Trade complete"); on, such a sale is refused and the goods stay. | `crates/server/src/economy/mod.rs` (`sale_pays_nothing`), `crates/server/src/inventory.rs` (sell handler) |
| `OPENHL_SELL_BOUND_TEXT` | server | on | `0`: selling a bound piece (the starter robe taken off) says "not carried"; on, "bound to you: shops don't buy it". | `crates/server/src/inventory.rs` (`not_carried_reason`) |
| `OPENHL_BOT_HUNT_TARGET` | client (bots) | on | `0`: the `hunt` brain's casts carry no target (rc80: all its Basic Casts missed). | `crates/client/src/net/bot.rs` (`hunt`) |

## Fixed by the launch-crafts and Year 1 combat audit (rc82, 2026-11-14, protocol `0x4f484c5f4d330039` unchanged, server only)

Every potion ingredient and seed is in HL's own shop stock and our import keeps it (Dittany: The Magic Neep, the
Hogsmeade station's travelling vendor, five hamlet shops; Dittany seeds: The Magic Neep). Two HL shopkeepers were never
tradable: their `Registry` kind is not "Vendor". Test `every_launch_craft_has_a_source` (HL data) checks every recipe
ingredient, seed, launch-board item, house-project item and Year 1-2 assignment item against a shop with a keeper.

| Switch | Side | Default | What `0` / the old value does | Code |
|---|---|---|---|---|
| `OPENHL_HL_SHOPKEEPERS` | server | on | `0`: only `Registry` "Vendor" NPCs trade (rc81): Arn the goblin travelling vendor by the castle bridge (castle-side Floo Powder, Dittany, Wiggenweld) and Penny the house-elf could never be traded with. On, an NPC whose id has a shop and whose current activity is an HL vendor activity trades too. | `crates/server/src/inventory.rs` (`keeps_shop`) |
| `OPENHL_STOCK_CANONICAL_IDS` | server | on | `0`: a shop line keeps its stock row's spelling of the item id (rc81: Arn's `Mandrake_ByProduct`, which `ItemDefinition`'s case-blind key accepts, sold a stack that never counted as `Mandrake_Byproduct` for orders, projects, assignments or stacking). On, every line is HL's own `ItemID`. | `crates/server/src/inventory.rs` (`canonical_item`) |
| `quests.first_dungeons` (property) | server | `Castle_Dungeon_19,OneEyedWitch_Dungeon` | `Castle_Dungeon_1,Castle_Dungeon_10,Castle_Dungeon_19,OneEyedWitch_Dungeon` restores rc80's list. HL's `DungeonEntrances` asks for Alohomora, Depulso, Revelio, Confringo and Accio at Castle_Dungeon_1 (the Goblin Chieftain's) and Glacius, Incendio, Arresto Momentum and Accio at Castle_Dungeon_10 (4.4 km north); a solo Year 1 was knocked out in both (rc82). Test `first_dungeons_ask_only_year_one_spells`. | `crates/server/src/quests/mod.rs` (`FIRST_DUNGEONS`), `quests/guide.rs` |
| `OPENHL_BOT_HUNT_PLAYER` | client (bots) | on | `0`: the `hunt` brain casts once every 0.9-2 s and blocks 35 % of the bolts it sees (rc81). On, it fights at a player's pace: Levioso and Stupefy openers, four chained Basic Casts to the finisher, Protego on 60 %, a Wiggenweld under 40 % health. | `crates/client/src/net/bot.rs` (`player_pick`, `hunt_potion`) |

## Added with the rc83 launcher (2026-11-15, client only, protocol `0x4f484c5f4d330039` unchanged)

Owner playtest of rc69: the server list never showed Hogwarts online, the list was full of old local test servers, the
Back button was hard to find, the menus lagged while the world loaded. Owner follow-ups: real servers only, hosting
from the client, and a clearer first-run folder screen.

| Switch | Side | Default | What `0` / the old value does | Code |
|---|---|---|---|---|
| `OPENHL_DIRECTORY_CERTS` | client | on | `0`: a realm is never trusted because the directory lists its certificate. On (now also in the server list's checks, not only on PLAY): when the realms directory came over verified HTTPS and a realm presents exactly the `cert` it lists, the pin is replaced silently and the row shows Online with players / capacity. Any other certificate still shows "certificate changed" + Trust it. Tests `a_vouched_realm_is_repinned_by_the_list_check`, `the_directory_vouches_only_for_its_own_certificate`. | `crates/client/src/launcher/servers.rs` (`check_one`, `vouches`) |
| `OPENHL_SERVERS_REAL_ONLY` | client | on | `0`: rc69's list: every pinned server (`known_servers.json`) and every recent one in All. On: All lists the realms, the servers the player added or favourited, servers joined by address this session and This PC only while a server answers there; recent servers stay in Recent; loopback addresses are never listed (old local test servers). Nothing on disk is changed. Test `v3_lists_real_servers_only`. | `crates/client/src/launcher/servers.rs` (`load_listed`, `is_loopback`, `rows`) |
| `OPENHL_SERVER_EXE` | client | unset | Path to the `openhl-server` that Servers > Host starts (default: next to `openhl.exe`, else `..\server\`). Host runs it with `--public --port 5000` (OpenHL accounts; up to 1.0.7 `--auth local`) without a console window (log `<home>\logs\hosted-server.log`); the launcher shows the LAN address with Copy and Stop and "Internet: forward UDP and TCP 5000 to this PC"; quitting the launcher stops it (`/quit`, killed after 20 s). `openhl host [--port N] [--secs S]` does the same headless. | `crates/client/src/launcher/host.rs` |
| `OPENHL_HOST_BIND` | client | unset | An IP: Host's server keeps its arguments but listens on that address only (`--bind`; tests on a shared PC, no firewall prompt). A loopback or private address also lets this PC and the LAN join with a ticket that names the public address. | `crates/client/src/launcher/host.rs` (`args`) |
| `OPENHL_NAV_HEADER` | client | on | `0`: no top bar (rc69). On: every launcher screen but the loading screen and the game has a top bar: the OpenHL mark (main menu) and Play / Servers / Character / Settings, the current tab gold and underlined. Back on every sub-screen is a large button at the top left (Esc does the same; on the main menu Esc closes a PLAY failure). | `crates/client/src/launcher/menu.rs` (`nav_bar`, `header`), `ui.rs` (`to_main`, `escape_back`) |
| `OPENHL_MENU_GI_MS` | client | 6 | `0`: the GI bake under the menus uses the tier's budget (30 ms on High) as in rc69, where it ran ~18 s of 60-110 ms menu frames after the world's initial set. A number: the bake's per-frame budget (ms) while the menus or the creator are up; the loading screen and the game keep the tier's. | `crates/client/src/launcher/frontend.rs` (`menu_budget`), `crates/client/src/render/gi.rs` (`GiMenuBudget`) |
| `OPENHL_GI_ROW_WAVES` | client | on | `0`: a GI bake / refresh step bakes a whole slice of a volume (152 x 42 voxels x 48 rays), however long it takes. On: rows are baked in 16-voxel chunks and a step bakes one wave of chunks (one per compute thread), so the frame budget holds (a whole row took ~40 ms). | `crates/client/src/render/gi.rs` (`wave_rows`) |
| `OPENHL_GI_ASYNC_CACHE` | client | on | `0`: the GI cache (106 MB) is read and written on the main thread. On: on worker threads. | `crates/client/src/render/gi.rs` (`CacheRead`, `async_cache`) |
| `OPENHL_FOLDER_V3` | client | on | `0`: rc69's folder screen (helper sentences, the full error). On: the OpenHL lockup, "Find Hogwarts Legacy", Browse, the path field with Use this folder, and one short line when a folder is refused ("That folder doesn't exist." / "That's not the Hogwarts Legacy folder." / "Hogwarts Legacy is still installing or updating."); the full reason and what auto-detection checked (Steam registry + `libraryfolders.vdf` libraries, Epic manifests) go to the log. A saved folder that stopped being an install falls back to auto-detection before the folder screen. Settings > Graphics > Game folder picks another folder (applies on Restart). | `crates/client/src/launcher/ui.rs` (`folder_screen_v3`, `set_game_folder`), `launcher/mod.rs`, `crates/hlassets/src/locate.rs` (`short_bad_dir`, `search_report`) |

## Added with the rc84 launcher / doors pass (2026-11-15, client + shared collision rules, protocol `0x4f484c5f4d330039` unchanged)

Owner playtest of rc83: the creator's stage was a black floor under a white sky band and its preset tiles were blank;
switching body type showed a second character; the recovery code could not be copied; the Gryffindor common room had
no way out ("the door has me locked in").

| Switch | Side | Default | What `0` / the old value does | Code |
|---|---|---|---|---|
| `OPENHL_PORTRAIT_PASSAGE` | client + server + bots | on | `0`: the Fat Lady portrait (`VFX_BP_PortraitPainting_FatLady`, the Gryffindor common room's only way in and out) collides as exported: its frame's 2.1 x 5.3 m box and the painting plane seal the portrait hole, so a player spawned in the common room (curfew escort, log-in) is trapped. On: neither collides (`gates::record_is_portrait_passage`, applied where level.json collision is read on the server, the headless bots and the client), and the client swings the portrait open as a door when you walk up (frame = leaf, the painting hangs on it; the level's static copies are taken over). Tests `the_fat_lady_portrait_is_a_passage`, `the_fat_lady_swings_open_as_a_door`. Set it the same on server and clients. | `crates/hlassets/src/decode/gates.rs`, `crates/shared/src/worldcol.rs` (`drop_gated`), `crates/client/src/world/tier.rs` (`drop_gated`), `crates/client/src/objects/data.rs` (`portrait_doors`), `objects/mod.rs` (`spawn_object`) rc177: also covers the hidden box and sphere HL keeps in the hole behind it (`BP_GryffindorEntrance`). |
| `OPENHL_STATION_PROP_COLLISION` | client + server + bots | off | `1`: HL's NPC station props under `/Game/Gameplay/Stations/` that have no simple collision collide again as trimesh fallbacks (before rc177). Off (default): they never collide, like the other decorative trimesh fallbacks (UE's pawn sweep only meets simple collision). Nearly all of them are the stations' 1 cm placeholder triangles (`SM_FreeStanding_*`, `SM_*_NoProp*`, `SM_GreatHall_Table_PoseProp_1P`): 1,238 placed in 85 regions of the local cache, a few prop crumbs among them (pears, a blanket fold, a hay pile, a sink's water plane; every one but the hay pile and the water plane is under 0.8 m). The Fat Lady's apparate station sits 1.72 m over the sill of her hole, inside the walking body, so with the hole's hidden box gone (`OPENHL_PORTRAIT_PASSAGE`) it still blocked the way through. Furniture stations keep their simple shapes. Test `station_placeholders_never_collide`; `shared/examples/passage_audit.rs` walks every doorway. Set it the same on server and clients. | `crates/client/src/world/colliders.rs` (`station_prop`, `decorative_trimesh`; compiled into `shared::worldcol` too) |
| `OPENHL_DOOR_AT_DOOR_S` | client | 2 | `0`: only the RC35 phase caps hold a door for its far side (45 s loading, 10 s settling / hidden, 60 s in all; a far side nobody requested restarts its clock), so a player could stand at a shut door for up to a minute. A number (s): a door the player stands at (within the gate's 4 m check) opens after that long whatever its far side is doing; the rooms behind it keep streaming (requested from 8 m). Padlocked (Alohomora / key) doors are untouched. Test `a_door_never_stays_shut_on_the_player`. | `crates/client/src/world/areas.rs` (`door_gate`, `DoorHold::at_door`) |
| `OPENHL_CREATOR_BACKDROP` | client | on | `0`: the creator stage of rc66-rc83 (a dark 600 m disc out to the horizon and a grey pedestal under the world's sky: a black floor under a white sky band). On: an unlit dome and floor around the studio (night blue overhead, a lighter band at eye height, a pool of light under the feet), also behind the creator thumbnails. | `crates/client/src/appearance/creator.rs` (`spawn_backdrop`), `launcher/frontend.rs` (`enter_creator`), `appearance/thumbs.rs` |
| `OPENHL_CREATOR_FIT` | client | on | `0`: rc83's creator layout: HL's nav-bar brackets drawn over the first and last of our ten tabs (HL's bar is laid out for six), icon grids a fixed 180 units tall (the quick presets' third row cut in half), hue-stepped purple / green tiles while a thumbnail is filmed, face tabs framed at 0.75 m (the head left the frame when the idle animation looked down). On: no brackets, grids show whole rows (all 15 presets; big grids four rows + scroll), a dim empty tile while filming, face tabs at 0.95 m. Test `grids_show_whole_rows`. | `crates/client/src/hlui/creator.rs` (`fit_on`, `spawn_frame`), `hlui/creator_grid.rs` (`fit_height`), `appearance/creator.rs` (`placeholder_color`), `launcher/frontend.rs` (`studio_camera`) |
| `OPENHL_RECOVERY_COPY` | client | gone | Removed after 1.0.7 with the recovery code itself: the launcher has no password, recovery code or claim for any account (docs/design/login.md "Game servers"). | - |
| `OPENHL_TEST_SHEET_ONLY` | client (tests) | unset | Comma list of `--launcher-test sheet` stops to shoot (the others are skipped). | `crates/client/src/launcher/frontend.rs` (`sheet_step`) |

Not switches (bug fixes with no old behaviour worth keeping): the creator thumbnail rig stands 5.6 km from the studio
(it stood on the studio's spot, so every thumbnail filmed the player's preview too and the creator showed it as a
second character), thumbnails wait for the render pipelines and must show a figure (the female presets were cached
as empty sky), and the thumbnail cache moved to `avatar/thumbs_v3` (v2's pictures are wrong). Test
`thumbnails_need_a_subject`. `--launcher-test creator-tour` shoots every creator tab and the body type switch.

## rc84 audio: HL's soundscape per area (2026-11-15, no protocol change)

How HL does it: `SUB_Audio_Hogwarts`' level script posts `Amb_2D_Hogwarts_Lerp_Location_Loop_Start` on the
player; its layers are switched by TimeOfDay and the castle room state and crossfaded by the `Indoor` RTPC.
The room and `Location_General` states come from `LerpVolume` / `LerpVolumeAttached` tag interpolants placed
in every castle interior and in `SUB_Audio_Hogsmeade` (swept into `<rt>/lerp_volumes.json`).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SFX_BEDS` | client | on | `0`: ambience and rain beds play through the single-layer loop again (first media of the event, no states, no RTPCs). | `crates/client/src/sfx/beds.rs`, `sfx/ambience.rs`, `weather.rs` |
| `OPENHL_LERP_STATES` | client | on | `0`: HL's level-volume states (`Location_General`, castle rooms, Hogsmeade streets and the `Amb_2D_Hogsmeade_TownAll` scalar) are never read; beds fall back to region-named room values. | `crates/client/src/sfx/areastate.rs` |
| `OPENHL_AMBIENCE_DB` | client | -4 | The ambience bed's level under the SFX bus, in dB (HL's layers add their own authored volumes). | `crates/client/src/sfx/ambience.rs` |
| `OPENHL_RAIN_INDOOR_DB` | client | -18 | How far the rain bed drops indoors when HL's bed has no `Indoor` curve of its own, in dB. | `crates/client/src/weather.rs` |
| `OPENHL_SFX_BUS` | client | on | `0`: loops (beds, placed emitters, rain, wind) play outside the SFX bus again, so the Sound Effects slider and mute don't reach them (the pre-rc84 behaviour). | `crates/client/src/sfx/mod.rs` |
| `OPENHL_EMITTER_ROOMS` | client | on | `0`: placed emitters ignore rooms: outdoor wind, rain and foliage emitters play indoors and other rooms' sources aren't muffled through walls (pre-rc84). | `crates/client/src/sfx/emitters.rs` |
| `OPENHL_EMITTER_BANK_ATTEN` | client | on | `0`: placed emitters left at the sweep's default radius fade over 30 m again, ignoring their own sound's attenuation curve from the bank. | `crates/client/src/sfx/emitters.rs` |
| `OPENHL_MUSIC_HL_STATES` | client | on | `0`: the music sees only rules.ron's states. On, HL's level-volume states fill the groups the rules leave unset, and in a dungeon `Level` is the dungeon's map name, which HL's dungeon suites key on. | `crates/client/src/audio/mod.rs` |

Not switches (bug fixes): the winter wind loop has its own key (`winter_wind`; it shared `weather` with the rain bed
and stopped `Amb_2D_Rain` every frame, so rain was never heard), and rules.ron now covers castle interiors (`hwi_*`,
kind `interior`) and Hogsmeade (`hm_*`). Before, those areas had no `Location_General` state and played the
Overland suite with its 150 s silent rests.
## rc84 render: dark interiors, tier switches, ghosts, Ultra cost (2026-11-15, no protocol change)

Owner playtest (rc83): a black Gryffindor common room at 04:30, Low "pitch black", ghosts solid white, lag on the top tier.
Notes and measurements: `scratch\notes\rc84-render-protocol.md`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_GHOST_FLOOR` | client | display | `legacy`: the ghost glow's floor is `0.3 x view.exposure` again (before the eye: in a dark room the eye's +12..+16 stops blew every ghost to solid white). Default: the floor is display-referred (`GHOST_FLOOR_DISPLAY` 0.05 after the eye, read back from `postfx::AppliedExposure`). | `crates/client/src/net/npcs.rs`, `net/ghost.wgsl` |
| `OPENHL_TIER_WARM` | client | on | `0`: a tier picked mid-play applies its view key (TAA / SSAO / contact shadows / shadow filter) at once, re-specialising every visible mesh under pipelines never compiled (nothing drawn until they are: the owner's "Low is pitch black"). On: the cameras keep the old key while a hidden 64x36 camera with the new tier's preset compiles the new variants; the key moves once the pipeline queue has been quiet 1 s (45 s at most). | `crates/client/src/render/mod.rs` (`TierSwitch`) |
| `OPENHL_ULTRA_SHADOWS` | client | 2048 | `4096`: Ultra keeps the RC28 4096² sun cascades. Default: HL Epic's `MaxCSMResolution=2048` (four cascades over 250 m kept; PCSS size halved so the penumbra stays): in the Gryffindor common room at 1280x720, GPU 11.2 -> 9.2 ms, client VRAM -450 MiB, p99 60 -> 42 ms. | `crates/client/src/render/mod.rs` (`ultra_epic_shadows`) |
| `OPENHL_HL_PROBES_BLOCKED_FLOOR` | client | on | `0`: HL probe volumes exported without sky occlusion keep their bounce only everywhere (pre-rc84). On: outside HL's dark designs they take the night hemisphere floor their zero-occlusion neighbours get (by day no more than that floor): the Gryffindor common room's secret-room nook was 4.3 stops under the room beside it at night (atlas 0.0017 vs 0.033) and rendered black. | `crates/client/src/render/probes.rs` (`blocked_floor_enabled`) |

## rc85: dungeon / dark-room exposure, creator studio look (2026-11-15, client only, protocol `0x4f484c5f4d330039` unchanged)

Notes and measurements: `scratch\notes\rc85-protocol.md`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_STUDIO_LOOK` | client | on | `0`: the creator studio runs on the world's eye and light again (auto exposure metering the dark backdrop, the world's sun / moon / sky light on the character, the day/night grade, no back light). On: while the studio is up the eye is fixed (`OPENHL_STUDIO_EXPOSURE`), the world's sun, moon and sky light are off for the camera, the grade has no day/night shift, and a cool back light (4000 lx, from behind) separates the student from the surround. | `render/studio.rs`, `launcher/frontend.rs` `enter_creator` |
| `OPENHL_STUDIO_EXPOSURE` | client | -0.8 | The studio's fixed exposure in stops on the camera's EV100 (pinned auto-exposure histogram + flat curve; the world's eye had the studio at +0.8..+2.2 and washed the robes out). The unlit backdrop takes the matching gain (2^(2.2 - exposure)) so the surround keeps its rc84 look. | `render/studio.rs` |
| `OPENHL_CREATOR_FIT` (rc85 addition) | client | on | `0` also keeps the Wand tab's "none (choose a wand style first)" (it overran its row; now "none") and the House tab's "choose your house" caption (it sat under the first crest; now dropped). | `appearance/creator.rs` |
| `OPENHL_DARK_FLOOR` | client | on | `0`: no dark-room floor (pre-rc85: HL's volume exposure alone). On: in separate worlds (dungeons) and enclosed rooms, the frame's median (read-back histogram, pre-exposure) is put through the applied eye, the camera's grading exposure and the volume's own grade + film curve; when it would show under `OPENHL_DARK_FLOOR_CODE`, the bias rises until it does (at most `OPENHL_DARK_FLOOR_MAX_LIFT` stops, 3 stops/s, snapped behind the curtain). Frames whose middle already shows are untouched. Castle_Dungeon_19 mid 3 -> 15-18, Cav_Dungeon_05 3 -> 16-24, Potions classroom at night 4 -> 25; Castle_Dungeon_1, Cairn_Dungeon_8, OneEyedWitch, the Hufflepuff / Ravenclaw common rooms at night and the West Hall unchanged. | `render/postfx.rs` `update_dark_floor` |
| `OPENHL_DARK_FLOOR_CODE` | client | 20 | The floor for the frame's median on screen (sRGB code 0-255; HL's yardstick for dark interiors and dungeons: mid 12-40). | `render/postfx.rs` |
| `OPENHL_DARK_FLOOR_MAX_LIFT` | client | 3 | The most the floor lifts, in stops. | `render/postfx.rs` |
| `OPENHL_HL_PROBES_BLOCKED_FLOOR` (rc85 addition) | client | day + night | `night`: the rc84 floor for sky-blocked room volumes at night only. Default: by day too (the Ravenclaw rotunda by day: 73 % black / mid 3 -> 9 % / mid 24 with the sunlit column unclipped; the Slytherin common room and the West Hall, already right, unchanged). `0` still turns the floor off at all hours. | `render/probes.rs` `blocked_floor_day` |

## rc86 audio: castle soundscape by measurement (2026-11-15, client + hlassets, no protocol change)

Owner playtest (rc85): wind-like noise in the castle, a "robotic" artifact, no music. Notes, WAV analysis and plots:
`scratch\notes\rc86-audio-protocol.md`, `scratch\rc86\audio\`. Dev tool: `openhl assets soundscape-render <place> [--night] [--secs N] [--out f.wav] [--only bed|emitters|music]`
(the client's soundscape mixed offline into a WAV; no window, no speakers).

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_WEM_PACKET_CHECK` | client (hlassets) | on | `0`: trust ww2ogg's packet-format guess for Wwise's 0x2A `vorb` layout again. On: both framings are converted and the clean, quiet one kept (`pick_framing`); HL's 6-12 kHz castle bed layers (e.g. 651735800, 923835281, 461966099) were decoded one bit off into loud random tone bursts with clipping, 13-17 dB over the real room tone. SFX conversions move to `<rt>/sfx/v2/` (re-converted once on first use). | `crates/hlassets/src/wwise.rs` (`vorbis`), `sfx.rs` |
| `OPENHL_SFX_LOOP_POINTS` | client (hlassets) | on | `0`: looping SFX loop the whole file again. On: the `.wem`'s own `smpl` loop (lead-in once, then start..end), as Wwise plays it; HL's castle layers loop from 1-3 s in, and the whole-file loop replayed the lead-in and jumped at the seam. | `crates/hlassets/src/wwise.rs` (`smpl_loop`), `sfx.rs`, `crates/client/src/sfx/mod.rs`, `sfx/beds.rs` |
| `OPENHL_LERP_INT_GIANTS` | client (hlassets) | off | `1`: keep the castle interior sub-levels' mis-scaled lerp volumes (nine Hufflepuff dorm / Greenhouse / Gryffindor stair boxes 20-45 km wide). Off: they set no state; one of them put `HuffPuff_UpBedroom6` on the clock tower courtyard and flipped the faculty tower to the Hufflepuff common room (bed and music). | `crates/hlassets/src/export/lerp_volumes.rs` (`mis_scaled`) |
| `OPENHL_AUDIO_ROOM_INDOOR` | client | on | `0`: the audio's indoors is the interior-region test only. On: under a roof in a castle room HL's volumes name (a `Location_Hogwarts_Ambience` value set there, not `*_Exterior`) is indoors too: the Central Hall, faculty stairs and clock tower airlock lie in `castle_wing` regions and played as outdoors (room tones off, outdoor wind / tree / bird emitters on). | `crates/client/src/sfx/areastate.rs` (`in_castle_room`) |
| `OPENHL_SFX_BED_STATE_PROPS` | client | on | `0`: bed layers ignore their nodes' state properties. On: HL's per-room offsets apply (castle layer 15888019 is -6 dB in its one room). | `crates/client/src/sfx/beds.rs`, `crates/hlassets/src/wwise.rs` (`Obj::State`, `state_volume_db`) |
| `OPENHL_MUSIC_LATE_STOP` | client | on | `0`: every music clip's end stop is sent with the clip again. kira applies `stop` to the playback state at once, so with a fade-in the clip faded from silence to silence: every segment entered with a fade-in (the first after each transition, how the castle suites start) was silent to its end. On: the end stop is sent 0.3 s before the clip ends. | `crates/client/src/audio/engine.rs` (`late_stop_enabled`) |

## rc87 render: position-dependent lighting steps, mesh decals (2026-11-16, client only, protocol `0x4f484c5f4d330039` unchanged)
Owner playtest (rc86): the lighting on some models changed several times as the camera walked towards / away from them;
a black rectangle with white cloud blotches on the Bell Tower garden fountain's cobbles. Notes, dollies, plots and sheets:
`scratch\notes\rc87-render-protocol.md`, `scratch\rc87\render\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_PROBE_FADE` | client | on | `0`: HL probe volumes pop in / out the frame they become resident or leave. On: every arrival and departure crossfades over 1.5 s through the atlas alpha (the volume's weight; 12 uploaded steps on an exponential 24-bit ramp, so a room / EXT volume 1-4 priority levels above the tile takes over across about a quarter of the fade instead of at its first frame); a volume that comes back while fading out resumes from its weight; a world swap still drops at once. | `crates/client/src/render/probes.rs` (`fade_probes`, `fade_weight`, `atlas_with_weight`) |
| `OPENHL_PROBE_KEEP_WANT` | client | on | `0`: the resident set's `keep` list is not widened by `want`. Rooms (25 / 40 m reach) filled `keep` ahead of an Overland tile `want` still held 100 m away, so that tile volume was despawned and rebuilt (a new entity, its light gone for the frames in between) every 0.5 s tick while the camera stood there. | `crates/client/src/render/probes.rs` (`update_probes`, `keep_wanted_too`) |
| `OPENHL_REFLECTION_BUDGET` | client | on | `0`: Bevy picks the 8 drawn reflection captures by *centre* distance among the up to 16 resident ones. On: the 8 nearest influence *boxes* with the irradiance budget's 2 m hysteresis (`probes::budget_pick`), so neighbouring captures stop swapping as the camera moves a few metres (each swap re-lit every polished surface in the box). | `crates/client/src/render/reflections.rs` (`budget_reflections`) |
| `OPENHL_MESH_DECAL_FIX` | client | on | `0`: deferred-decal materials whose master has no surface family are drawn with the generic mapping on HL's mesh-decal planes, as before. On: `VFX_MM_Decal_Stain` with an `AlphaChannel` (the Sanctuary damp patches on courtyard cobbles) is a stain multiply (`Base Color` x the texture through the channel, 2x2 SubUV frame), and `M_P_Decal_Wet` (a puddle with no mask: drawn as a uniform 25 % rectangle) is not drawn. The generic mapping showed the damp mask as an opaque black plane with white blotches. | `crates/client/src/hlmaterial.rs` (`DecalKind::VfxStain`, `mesh_decal_fix`) |

## rc87 water: the lake "missing" in the rc86 playtest (2026-11-16, client only, no protocol change)

Owner playtest (rc86): "i went out to the lake and all the water was missing". The lake bodies (`water.json`) were loaded
and drawn; the water that vanished is HL's mesh water (ponds, rivers, pools, fountains: `surfaces.wgsl` water mode), whose
mirror term came from HL's box reflection captures, black at mirror roughness, over a nearly clear shallow body. Not an
rc86 regression (rc85 the same). Notes and sheets: `scratch\notes\rc87-water-protocol.md`, `scratch\rc87\water\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_WATER_PROBE` | client | on | `0`: no water census. On: every 10 s while the world camera is within 400 m of a loaded body, `water census:` (chunks, shown, in view, LOD mix, the camera's sky light, camera above / below the surface) and, from the render world, `water probe:` for the two nearest chunks in view (render mesh instance, prepared material, pipeline state per view, `Transparent3d` queueing), so a "no water" report names the stage that dropped it. | `crates/client/src/water/probe.rs` |
| `OPENHL_SURFACE_WATER_PROBES` | client | off | `1`: HL's mesh water (ponds, rivers, pools, fountains) reflects Bevy's reflection probes (HL's box captures) again. Inside a capture box (the forest pond at (-91, -48, -718), the river beside it) the mirror term was black and the shallow, nearly clear body showed the bed: the water looked gone at every tier whenever such a capture was resident. Default: the sky's reflection, as the lakes' (`water.wgsl`, RC55b); direct sun / moon glints unchanged. | `crates/client/src/hlmaterial/surfaces.wgsl` (`water`), `hlmaterial/surfaces.rs` (`F_WATER_PROBES`) |
| `OPENHL_WATER_LOD_ANY_CAM` | client | off | `1`: the chunk LOD follows the first active `Camera3d` again, which in play can be the HUD minimap's map camera (active at 10 Hz) or the rc84 tier warm-up camera. Default: the world camera (`water::is_world_camera`). | `crates/client/src/water/mod.rs` (`update_lod`) |

## rc88 load: early reveal, dark world, invisible player (2026-11-16, client only, protocol `0x4f484c5f4d330039` unchanged)
Owner playtest (rc87): "it loaded me into the game early before everything was ready ... dark everywhere ... then it slowly
loads in but my character is now invisible". rc87 edited `surfaces.wgsl` (the water mirror term), so every surface pipeline
missed the driver cache; that module inlined Bevy's lighting ~15 times, each variant took 17-22 s to create, two at a time,
and ~900 pipelines (the terrain's and the player's among them) queued behind them. The pipelines gate called the busy driver
"stalled" (no compile landed for 15 s), the drawn gate passed on the sky alone, and the screen lifted at the 180 s cap on an
undrawn world. Notes, timings and sheets: `scratch\notes\rc88-protocol.md`, `scratch\rc88\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SURFACE_ONE_LIGHT` | client | on | `0`: the rc87 surface module (`surfaces_legacy.wgsl`: a Bevy lighting call per family, ~15 inlined copies). On: every family (decal, glass, window, fake exterior, water, waterfall, sky dome) returns its lighting inputs and how to combine them, lit at one call site with one material input (`Shade` / `resolve`), so a cold pipeline variant compiles in a fraction of the time. | `crates/client/src/hlmaterial/surfaces.wgsl`, `hlmaterial/surfaces.rs` (`one_light`) |
| `OPENHL_PIPELINE_STALL_INFLIGHT` | client | on | `0`: the loading screen's pipelines gate counts only a drop in the waiting count or a slow compile as progress (rc87: a driver compile over 15 s read as a stall and the gate gave up). On: a compile running in the driver or any compile landing is progress too. | `crates/client/src/loadscreen.rs` (`pipelines_progressed`) |
| `OPENHL_LOAD_WAIT_PLAYER` | client | on | `0`: the drawn gate doesn't wait for the local player. On: it waits until every visible part of the player draws (its main-pass pipelines compiled in every view it is specialised for), within the drawn cap; the reveal line and the first minute after it log `player parts drawn N/M`. | `crates/client/src/loadscreen.rs` (`PlayerParts`, `count_player_drawable`) |
| `OPENHL_LOAD_WAIT_LIGHTING` | client | on | `0`: neither of these (rc87). On: the drawn gate waits until the HL probe lighting of the camera's spot is in (the resident set picked within 2 m of the camera, nothing building, every volume drawn at full weight), and behind the loading screen or a transit curtain volumes arrive and leave at full weight at once (the rc87 crossfade is for volumes arriving in view). | `crates/client/src/render/probes.rs` (`lighting_settled`, `curtained`, `track_settled`), `loadscreen.rs` |
| `OPENHL_MEDIUM_RAW_INDOORS` | client | off | `1`: the atmosphere medium drops the area's fog ratios (density, falloff) whenever the raw region-bounds-and-cover test says indoors, as rc88. Off (RC89 atmosphere pass): only in an enclosed room (`ppv::mood::enclosed`, the test the own-colour fog and the post-process domains use), so a tree canopy in the Forbidden Forest (inside `hwi_sanctum_int`'s 5.8 km bounds) no longer switches the forest's fog off. | `crates/client/src/render/mod.rs` `medium_indoors`, `apply_medium` |

## rc89 atmosphere 2: first-session mood cards, weather sun, Default-fog falloff (2026-11-16, client only, no protocol change)
Owner (rc88): the Forbidden Forest "lost all its aura". A fresh cache had no HL light shafts, fog sheets or ground fog
until its second launch; under Misty / Overcast / LightRain / Stormy the sun stayed at the light function's lit-gap 71 %
with hard shadows. Notes and sheets: `scratch\notes\rc89-atmos2-protocol.md`, `scratch\rc89\atmos2\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_MOODCARDS_HOTSWAP` | client | on | `0`: a fresh cache's mood-card placements (`look/moodcards.json`: the godray / fog-sheet / sky-card blueprint variables, the ground-fog placements and `groundfog_noise.bin`) are used from the next launch only, as rc88 (the first session drew every card at its material-instance values and no ground fog). On: the background extraction hands them over the moment it writes them; godrays and fog sheets already adopted get their blueprint parameters in place, sky cards go back through the adopt path, the ground-fog boxes are matched again and drawn. | `crates/client/src/render/fogcards.rs` (`hotswap`, `fresh`, `rematch`), `render/groundfog.rs` (`late_load`) |
| `OPENHL_WEATHER_SUN` | client | mean | `gap`: the weather's sun is the cloud light function's lit-gap value everywhere (rc88: 0.706 at full overcast). Default: the light function at the weather map's mean transmittance `1 - overcast x WeatherCoverage.Chance` (the preset row's chance, `cloud_presets`): Misty x0.34, Overcast_Heavy x0.25, LightRain x0.47, Overcast_01 x0.83, clear x1. The cloud cookie keeps the drawn clouds' shade at its absolute `CloudShadowMinMax` value; the forest's `ForestClouds` ratio divides the weather's mean out (0.02 of clear there at any weather); sky light and moon unchanged. | `crates/client/src/weather/lighting.rs` (`mean_transmittance`, `factors`), `render/clouds.rs` `update_cookie`, `render/ppv/areafog.rs` `cloud_sun_ratio` |
| `OPENHL_WEATHER_BASE_FALLOFF` | client | on | `0`: Overcast_01, LightRain and Stormy keep the rig's height-fog falloff 0.1, as rc88. On: HL `D_Fog_WeatherDefinitions` `BaseFog`'s `FogHeightFalloff` 0.07 under the `Default` definition those sequences play (atmosphere medium falloff x0.7, eased with the weather). | `crates/client/src/weather.rs` (`uses_base_fog`, `fog_definition_ratios`, `bridge_postfx`) |

## rc89 join + fall-through recovery: a minute to be placed, a rescue that never let go (2026-11-16, server + shared, protocol `0x4f484c5f4d330039` unchanged)

The owner's two live joins were both placed by the server's 60 s fallback ("placed us 59.9 s after joining"): the ground
under the save never counted as loaded. A rescue there then held 170 s and released into the void. Causes: the 2-vCPU
realm host built collision on one loader thread, nearest-first by plain distance, so a joining player's ground queued behind
the ~80 boot warm-up regions (which also sit at distance 0); every wake is a fresh host whose world cache came from a
snapshot older than several tier format bumps, so each region is rematerialised from the install (5-45 s each); and a panic
in a build killed that single thread for good. Notes, timings and logs: `scratch\notes\rc89-protocol.md`, `scratch\rc89\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_WORLDCOL_THREADS` | server, bots | half the cores, at least 2, at most 4 | Collision loader threads. `1`: the 2-vCPU host's old count (one region at a time). | `crates/shared/src/worldcol.rs` (`loader_threads`) |
| `OPENHL_WORLDCOL_PRIORITY` | server, bots | on | `0`: the loader queue and the collider spawn order score every focus by plain distance again. On: a focus someone waits on (a joined player not placed yet, a teleport / rescue / Floo / dungeon pin, a departure's destination, a connect-token prefetch: `UrgentFocus`) puts its place radius (8 m) first; standing warm-ups (spawn, common rooms, infirmary: `WarmFocus`) go after every player's ring. | `worldcol.rs` (`focus_score`), `crates/server/src/joinwarm.rs` (`sync_urgent`) |
| `OPENHL_WORLDCOL_KEEP` | server, bots | 64 | Built regions kept after they unload (LRU, per collision season); one walked back into spawns from memory, no tier read or rebuild. `0`: off. | `worldcol.rs` (`keep_regions`, `take_built`) |
| `joinwarm.PREWARM_MAX_S` (property) | server | 120 | `/v1/health` turns ready once the ground under the default spawn and the four common rooms is in, or after this many seconds. `0`: ready as soon as UDP answers (before rc89). | `joinwarm.rs` (`gate`), `main.rs` (`mark_ready`) |
| `joinwarm.PREFETCH_TTL_S` (property) | server | 90 | A `/v1/connect` token starts loading the character's saved Overland ground at once; that focus lives this long unless the character is placed near it. | `joinwarm.rs` (`note_connect`, `prefetch_foci`), `auth/http.rs` (`connect`) |
| (always on) | server | | A panic in a collision build is that region's error (logged; the region counts as built, empty) instead of the loader thread's death; a region still loading after 30 s is logged. | `worldcol.rs` (`run_job`, `LOADING_SLOW_S`) |
| (always on) | server | | A join whose ground is still not loaded after 60 s goes to the nearest Floo flame whose ground is in, else the spawn, instead of being placed where it stood; a save under the kill plane, or with no floor in its column once its ground is in, does the same at once. Placed regardless after 170 s. | `main.rs` (`place_players`) |
| `transit.KILL_PLANE_MARGIN_M` (property) | server | 100 | Kill plane = the lowest region over the body's 64 m column minus this (was the world's lowest region minus 100 m everywhere). Below it: back to the last safe footing. | `transit.rs` (`KillPlanes`, `fall_guard`) |
| `transit.FALL_RESCUE_S` (property) | server | 15 | Falling on foot this long without landing: back to the last safe footing (was a fixed 15 s). | `transit.rs` (`FallGuard::step_checked`) |
| `transit.INSIDE_SOLID_S` (property) | server | 2 | A walking body whose standing capsule overlaps world geometry this long is rescued ("inside solid geometry"). `0`: never. | `transit.rs` (`fall_guard`) |
| `transit.RESCUE_GROUND_WAIT_S` (property) | server | 20 | A rescue whose ground is still not in after this long goes to the nearest loaded Floo flame / the spawn (was: up to 170 s, then a release into the void). | `transit.rs` (`escalate_rescues`) |
| `transit.RESCUE_LOOP_N` (property) | server | 3 | That many rescues within 60 s: the next goes to the nearest loaded Floo flame / the spawn instead of the same footing. | `transit.rs` (`FallGuard::note_rescue`) |
| `transit.STUCK_COOLDOWN_S`, `transit.STUCK_COMBAT_S` (properties) | server | 120, 10 | `/stuck` (chat; console `/stuck <name>`): the same return to the last safe footing, once per `STUCK_COOLDOWN_S`; refused within `STUCK_COMBAT_S` of the last hit or while knocked out, while caught at curfew / escorted / in detention, and while already travelling. | `transit.rs` (`intercept_stuck`, `stuck_plan`, `stuck_requests`), `plugins/mod.rs` |
| `transit.STUCK_ANCHOR_WINDOW_S`, `transit.STUCK_ANCHOR_NEAR_M`, `transit.STUCK_ANCHOR_COOLDOWN_S`, `transit.STUCK_POCKET_M` (properties, rc96) | server | 60, 4, 300, 8 | `/stuck` again within `STUCK_ANCHOR_WINDOW_S` of the last one while still within `STUCK_ANCHOR_NEAR_M` of where it put you (the footing did not help), or a footing whose walkable floor ends within `STUCK_POCKET_M` (`nav::Fill`: a dead-end pocket), goes to a safe anchor through the same hold: your house common-room flame, else the nearest always-loaded anchor (`joinwarm`), else the spawn; a dungeon keeps its arrival spot. Once per `STUCK_ANCHOR_COOLDOWN_S` (the footing cooldown does not apply); refused in a fight, while cursed, in a duel, and wherever `/stuck` is. `STUCK_ANCHOR_WINDOW_S` 0 / `STUCK_POCKET_M` 0 = off. | `transit.rs` (`stuck_plan`, `anchor_refusal`, `safe_anchor`, `is_pocket`) |
| (always on) | server | | While a body is falling (on foot, 1 s+), below its kill plane, or held at a pin, its saves write the last safe footing instead (`Persisted::save_feet`): a player who quits mid-fall comes back on the ground. | `transit.rs` (`FallGuard::unsafe_to_save`), `persist.rs` (`state_of`) |

## World collision vs drawn mesh (rc89 collision audit, no protocol change)

Owner report at the HN_AU moon bridge: "an invisible barrier in the sky you can walk on and the bridge makes
you fall through to the river below". Audit tool: `cargo run --release -p shared --features worldcol --example
col_audit -- <world dir> audit [out.tsv] | probe x y z` (every colliding instance's collider, built as server
and client build it, against the drawn mesh's world AABB; `probe` names every body under a point).

| Escape | Side | Default | What it does | Where |
|---|---|---|---|---|
| `OPENHL_VT_PATH_COLLISION` | both | off | `1`: HL's runtime-virtual-texture path ribbons (`/Game/Environment/Overland_Baked_VT_Paths/`, `*VirtualTexturingPath*` / `*VirtualTexturePaths*` merged meshes, 127 instances in 14 tiers) collide again as trimeshes. Off: they never collide (`gates::record_never_collides`, read by both loaders; the exporter also drops collision for any component with `VirtualTextureRenderPassType = Never`). HL draws them only into the landscape's virtual texture and they have no simple collision; the client never draws them, so they were walkable sheets floating where the ribbon was authored (the owner walked 4-5 m over the forest path by the moon bridge). Test `vt_path_ribbons_never_collide`. | `crates/hlassets/src/decode/gates.rs`, `decode/level.rs` (`finish`), `crates/shared/src/worldcol.rs` + `crates/client/src/world/tier.rs` (`drop_gated`) |
| `OPENHL_TRIMESH_MIRROR` | both | on | `0`: negatively scaled (mirrored) trimesh instances are baked by avian's `Collider::set_scale` again, which takes `scale.abs()`: the collider is un-mirrored, up to 17 m from the mesh it draws (105 instances, the Sanctum antechamber's floor and stairs among them). On: `colliders::scale_trimesh` bakes the signed scale (winding reversed for an odd mirror), the one bake server, bots and client use. Tests `mirrored_trimesh_collides_where_it_draws`, `baked_scale_matches_avian`. | `crates/client/src/world/colliders.rs`, `crates/shared/src/worldcol.rs` (`scaled_trimesh`, `build_tier_colliders_from`), `crates/client/src/world/tier.rs` (`bake_scale`) |
| `OPENHL_HIDDEN_SHAPE_COLLISION` | gather (client + server materialise) | on | `0`: hidden (`bHiddenInGame` / `!bVisible`) pawn-blocking `/Engine/BasicShapes/` components are dropped at gather as before. On: kept collision-only like HL's `_COL` meshes (UE collides with hidden components), unless a light-blocker card or a run-time gate (`blocker_gate`). The moon bridge's deck is 19 invisible `Cube` HISM instances under visual pieces that have `NoCollision`; without them the deck had no collision. Needs a re-gather: `GATHER_VERSION` 6. | `crates/hlassets/src/decode/level.rs` (`hidden_shape_collision`, `Gatherer::hidden_shape_blocker`), `export/world.rs` |

## rc89 perf: frame lag flying and turning the camera fast (2026-11-16, client only, protocol `0x4f484c5f4d330039` unchanged)
Owner report (rc88): "when flying/moving fast/moving camera around fast we get a bit of frame lag". Scripted play-mode paths
(courtyard and Hogsmeade 360° spins, corridor sprint, broom flight to the Forbidden Forest edge) measured per frame. A fast
turn doubled frame time: the third-person camera swings ~2 x its arm around the player and texture demand was measured
from the camera, so every demand pass re-planned the mips of everything nearby (~1200 uploads, ~1500 material swaps per
5 s, worker pools saturated). Courtyard spin, High, 3 clean pairs: p50 31-32 -> 19-21 ms, p95 42-44 -> 27-28 ms. Notes, tables and
tools: `scratch\notes\rc89-perf-protocol.md`, `scratch\rc89\perf\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_TEXSTREAM_ORBIT` | client | on | `0`: rc88 (texture demand measured from the camera). On: from the third-person camera's orbit pivot with every distance shortened by the arm (≤ 8 m), i.e. for wherever the camera can swing around the player, so a fast turn (the camera crossing ~2 × the arm behind the player) no longer halves and doubles the distance to everything nearby and re-plans its mips every pass. LOD draw ranges are still checked from the real camera. | `crates/client/src/texstream.rs` (`orbit_demand`, `DemandView::orbit`, `instance_demand`) |
| `OPENHL_TEXSTREAM_SEEN_HOLD_S` | client | 8 | `0`: rc88 (a texture is off screen from the first demand pass that did not draw it: half demand, first cut when the pool is short). `<s>`: a texture seen on screen keeps that pass's demand, and counts as on screen, for that long after it left the view (while something still uses it), so turning the camera does not reload what was just behind it. | `crates/client/src/texstream.rs` (`seen_hold`, `apply_seen_hold`) |
| `OPENHL_DESPAWN_BUDGET_MS` | client | 3 | `0`: rc88 (a frame despawns up to `OPENHL_DESPAWN_PER_FRAME` tier entities whatever it costs; the owner's flight had 488 taking 22.8 ms). `<ms>`: the batch also stops at this much main-thread time and the rest goes back to the front of the queue, in order. | `crates/client/src/world/tier.rs` (`despawn_queue`, `TierSettings::despawn_budget_ms`) |
| `OPENHL_PERF_HITCH` | client | off | Diagnostic. `<ms>`: frames longer than this log a `perf hitch:` line (main phases of the slow frame, the slowest render frame beside it, the GPU pass sum with `OPENHL_PERF_GPU=1`), a tier step over 12 ms logs `perf hitch: tier ...`, `OPENHL_FRAME_CSV` gains `main_ms,render_ms,gpu_ms` columns, and with the `systrace` feature `systrace hitch` lines list the frame's spans. | `crates/client/src/perf.rs` (`hitch_threshold`, `log_hitch`, `systrace::log_hitch_spans`), `world/tier.rs` |

## rc89 prebuild: a realm snapshot that holds every server tier (2026-11-16, server + hlassets + shared, protocol unchanged)
A realm host boots from an EBS snapshot whose world cache held only what the server's first start built, so every region a
player walked into was gathered on the 2-vCPU host (5-45 s each), partly for materials and textures the server never reads,
and each tier format bump made the whole snapshot stale. Notes and timings: `scratch\notes\rc89-prebuild-protocol.md`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SERVER_ONLY_TIERS` | server | on | `0`: the server builds full tiers, as before. On: tiers a server builds (on demand or `--prebuild-world`) skip materials, textures, terrain layer textures, the water pool, the static merge, grass, terrain shading and level VFX; their `tier_report.json` says `"server_only": true`, which a client counts as not built and redoes (pooled meshes reused). A server takes full and server-only tiers. | `crates/hlassets/src/export/world.rs` (`RtWorld::for_server`, `tier_state`, `report_current`) |
| (always on) | server | | `openhl-server --prebuild-world [--jobs <n>]`: builds every tier the server can load (the collision loader's regions in every season, the always-loaded water regions, every dungeon entrance's separate world) into `OPENHL_HOME`, skipping current ones; exit 0 only when every one is current after the run. | `crates/server/src/prebuild.rs` (`cli`, `overland_dirs`) |
| (always on) | server | | Start-up log `world cache: N/M server tiers current[, S stale, X missing]; dungeons D/K`: the same set's state from tier reports alone (a background thread). | `prebuild.rs` (`census`), `main.rs` |

## rc90 perf: broom-flight hitches entering new areas (2026-11-16, client only, protocol unchanged)
Owner (rc89): "when flying/moving fast ... we get a bit of frame lag". Notes, tables and tools: `scratch\notes\rc90-perf-protocol.md`, `scratch\rc90\perf\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_PROBE_FADE_SHADER` | client | on | `0`: rc87-rc89 crossfade (each of 12 steps rebuilds the volume's whole atlas with the weight in its alpha on the main thread and uploads it as a new 3D texture; an Overland tile's atlas is ~100 MiB, so flying into a tile cost ~1.5 s of 70-115 ms main frames and 60-170 ms render-world uploads). On: the atlas is uploaded once and the weight rides in the volume's packed intensity (`128 × q`, weight `2^(-q/4)`, decoded by the vendored `irradiance_volume.wgsl`); the fade has 96 quarter-stop steps instead of 12 two-stop ones, same 1.5 s. | `crates/client/src/render/probes.rs` (`fade_in_shader`, `with_fade`, `fade_probes`), `vendor/bevy_pbr/src/light_probe/irradiance_volume.wgsl` |
| `OPENHL_IMAGE_CHUNK_MIB` | client | 4 | `0`: stock Bevy (an image is written to the GPU in the frame it is prepared, however big). `<MiB>`: an image bigger than this with no previous texture to write into is created empty and written in pieces of at most this size (whole mips, row bands of a big mip, depth-slice bands of a 3D texture) inside the frame's `RenderAssetBytesPerFrame` budget, over as many frames as it takes; it binds only once complete (its users wait as for a budget-deferred image). Only while a byte budget is set (world mode). | `vendor/bevy_render/src/texture/gpu_image.rs` (`openhl_image_chunk_bytes`, `openhl_pieces`, `GpuImage::prepare_asset`; OpenHL patch) |
| `OPENHL_STEADY_UPLOAD_MIB` | client | 0 (off) | Opt-in. `<MiB>`: in steady play (past the loading screen, no transit curtain) Bevy's `RenderAssetBytesPerFrame` and texture streaming's per-frame cap are capped to this; loading screens and curtains keep the tier budgets (High 32 / 24 MiB, Ultra 48 / 32). Off by default: at 8 MiB (rc90 a3) arrivals queued up (75-107 images, 300+ meshes waiting) and waiting assets cost more render time than they save (unprepared entities are retried every frame). | `crates/client/src/world/stream.rs` (`steady_upload_mib`, `steady_play`, `steady_upload_cap`), `crates/client/src/texstream.rs` (`STEADY_UPLOAD_CAP`, `pump`) |
| `OPENHL_GRASS_MESH_MAX_VERTS` | client | 131072 | `0`: one grass mesh per cell, material and shadow class (rc89; a dense cell's mesh reached 786k vertices padded, 32 MiB uploaded in one frame). `<n>`: split into meshes of at most n vertices (~5 MiB each at the default), so the byte budget can spread them. | `crates/client/src/terrain/grass.rs` (`mesh_max_verts`, `new_piece`, `build_cell`) |
| `OPENHL_PATHS_SWATCH_ASYNC` | client | on | `0`: a new path material's swatch (up to three textures read and CPU-decoded) loads on the main thread when the path overlay rebuild starts (rc89: a ~170 ms frame flying onto the forest-edge paths). On: the rebuild task loads it and hands it to the cache when it lands. | `crates/client/src/terrain/paths.rs` (`swatch_async`, `resolve_swatches`, `update`) |
| `OPENHL_PERF_HITCH` | client | off | (diagnostic, rc89) rc90 adds to each `perf hitch` line `gpu wait` (the capture canvas' wait for the GPU) and, when the render frame's asset prepare took ≥ 4 ms, `uploads:` (images / meshes it had to upload: count, MiB, the biggest by size, format, mips); every 5 s an `upload cost:` line (render frames bucketed by MiB written: prepare ms mean / max). | `crates/client/src/perf.rs` (`note_uploads`, `UploadCost`), `crates/client/src/shot.rs` (`CANVAS_WAIT_US`) |

## rc90 light: room lighting that follows the camera (2026-11-16, client only, protocol unchanged)
Owner (rc89): "I walk through a place and it gets darker, then I stand in a small sliver of light and the whole room lights up". Notes, plots and tools: `scratch\notes\rc90-light-protocol.md`, `scratch\rc90\light\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_PROBE_COMPOSITE` | client | on | `0`: rc89 residency (the 5 HL probe volumes nearest the camera, Overland tiles first: in the Faculty Tower 4 HN_BB tiles + 1 of the 65 room volumes within 25 m, so every room surface in view but one room's took the tile's light or none, and each camera step swapped the one room). On: every room volume (not tiles / LODs / HL dark designs, box half-diagonal ≤ 20 m) overlapping an 80 x 48 x 80 m box snapped to a 16 / 8 m world grid is baked on a worker into one 1 m irradiance volume with the shader's own blend (box falloff x inside mask x 8^priority, leak offset per face); the box moves only when the camera crosses a grid line and the new one crossfades over the old (same light where they overlap). | `crates/client/src/render/probes/comp.rs`, `crates/client/src/render/probes.rs` (`update_probes`, `finish_comp`, `fade_probes`, `track_settled`, `camera_sky_visibility`) |
| `OPENHL_DARK_FLOOR_HOLD` | client | on | `0`: rc85 dark-room floor reading a frame whose median is under the histogram range as the range floor (+3 stops at once; the owner's log shows 0 -> +3.0 -> +2.1 -> +0.07 within 20 s in the Faculty Tower). On: such a readback leaves the lift where it is. | `crates/client/src/render/postfx.rs` (`update_dark_floor`, `median_below_range`) |
| `OPENHL_GRASS_TERRAIN_BLEND` | client | on | `0` (or `OPENHL_TERRAIN_BLEND=0`): grass-placed meshes ignore their instance's terrain blend (rc89). On: an instance with `Use_Virtual_Texturing_Terrain_Blend` on (not the Sanctuary RVT, not Epic-only) carries HL's `MF_Virtual_Texturing_Terrain_Blend` values to its grass material, and `grass_frag.wgsl` blends colour / roughness / normal toward the ground (`terrain::vt`) as `layers.wgsl` does for layered rocks. The Forbidden Forest's moss mounds (`MI_MossMounds_01_A`, `MM_MossLayered`) then take the forest floor's colour instead of full moss green (3-4 stops over the floor at night, which set the eye by how much moss was in view). | `crates/client/src/terrain/grass.rs` (`GrassExt`, `GrassParams`), `terrain/grass_frag.wgsl`, `objects/wind_lib.wgsl` (`OPENHL_GRASS_VT` layout), `crates/client/src/hlmaterial.rs` (`terrain_blend_params`) |
| `OPENHL_MOSS_FRESNEL_ALBEDO` | client | on | `0`: rc89 generic mapping of `MM_Moss_Fresnel_Fade` instances that leave `Base color` at the master's default (`MI_Moss_Fresnel_Fade`, the moss shell on the forest's moss clumps): their HDR `Tint` (1.12, 2.0, 0.17) alone was the albedo (~1 in green against a ~0.05 floor) with the season noise mask as opacity. On: the albedo is the kit graph's default `Base color` sample (`T_MossCluster_Cards_01_D`, exported from the install on demand) times `Tint`, with that texture's alpha. Not ported: the season swatch recolour (`Use_Foliage_Swatch_Painting`). | `crates/client/src/hlmaterial.rs` (`master_default_albedo`, `map_generic`) |

## rc90 doors: frames that never drew, leaves that swung through walls (2026-11-16, hlassets + client + shared, protocol unchanged, world-cache GATHER_VERSION 6 -> 7)
Owner (rc89, faculty tower `SUB_FacultyTowerHalls_INT:BP_Door_Template56`): "you failed to render in a door frame, i see many doors/models that have this same issue ... when doors open sometimes they go through walls". Notes and audits: `scratch\notes\rc90-doors-protocol.md`, `scratch\rc90\doors\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_CLAIM_BY_MESH` | client | on | `0`: rc89 take-over of a moving part's static copy (pose + a shared material for render entities, pose + size for colliders). HL door Blueprints place the leaf and the frame at the same pivot, often with one material (`MI_HM_Door1a`), so the frame's copy was despawned as the leaf's: 64 door frames / gate posts and 324 static Blueprint pieces (book rows, spring-decor bells) in the local cache never drew. On: a render entity is taken only if its mesh comes from the part's own glb (or its `_LOD<n>`; meshes made at run time fall back to the material rule), and a part without level collision takes no collider. Test `a_door_leaf_never_takes_its_frame`. | `crates/client/src/objects/mod.rs` (`Claims::matches_glb`, `claim_new`, `same_glb`) |
| `OPENHL_DOOR_NATIVE_TURN` | exporter (client + server loaders) | on | `0`: rc89 export: HL's native `ADoor` quarter turn of `DoorMesh` / `FrameMesh` (a C++ constructor default no asset holds) is missing, so every door's leaf and frame stood 90° off its doorway: frames across the opening, leaves ajar, locked-door blockers beside the doorway; only frameless leaves got the RC27 client turn. On: the gatherer and the objects export give both components UE yaw -90° when they serialise no rotation; objects.json marks `params.door.native_turn` and the RC27 turn (`door_leaf_closed_fix`, client + `shared::worldcol`) is skipped for such doors. Needs world-cache GATHER_VERSION 7 (re-gathered per tier on first visit; the realm snapshot must be rebuilt). Test `door_meshes_take_the_native_turn`, `frameless_doors_rest_closed`. | `crates/hlassets/src/decode/gates.rs` (`door_native_rotator`), `decode/level.rs` (`native_rotation`, `relative_xf`), `export/objects.rs` (`rel_xf`, door params), `export/world.rs` (`GATHER_VERSION`), `crates/shared/src/worldcol.rs`, `crates/client/src/objects/mod.rs` (`door_leaf_closed_fix`) |
| `OPENHL_DOOR_SWING` | client | on | `0`: rc89 swing (every door 92° away from you over 1 s, both ways on `C_Door_Open`). On: each door's HL data (`MaxDoorAngle` / `MinDoorAngle`, default 90° [I]; `TimeToOpenDoor` / `TimeToCloseDoor`; `CloseCurve` while closing, a reversal continues from the drawn pose) and, as it starts to open, each side stops where the leaf's box would first meet static level collision (5° steps; skipped as the doorway itself: what touches the shut leaf, its own frame, and any body met within 30° on both sides); a side blocked under 60 % of its limit gives way to the other side; at least 60°. Tests `shared::door_swing`, `a_door_reverses_mid_swing_without_a_jump`, `door_swing_systems_initialise_in_world`; audit `cargo run --release -p shared --features worldcol --example door_audit -- <world dir>`. | `crates/shared/src/door_swing.rs`, `crates/client/src/objects/behave.rs` (`plan_door_swings`, `doors`, `Door::eased`) |

## rc90 fire: a blue, blocky flame in the Hospital Wing (2026-11-16, client only, protocol unchanged)
Owner (rc89, after a knock-out): "a torch which is not properly burning the right color (it's blue and has artifacts)". The flame was the objects layer's flipbook (`objects::vfx`) of the wall Floo bowl `BP_FastTravel_Brazier_C` (`VFX_NS_Floo_Bowl_Flames_V2`, material `VFX_MI_AncMag_BrazierFire_01`, the Ancient Magic torches' too). Notes: `scratch\notes\rc90-fire-protocol.md`, `scratch\rc90\fire\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_VFX_TEX_COLOR` | client | on | `0`: rc89 colour (every flipbook's `Remap BaseColor Min -> Max` ramp driven by its opacity mask; `VFX_MM_PackedPyro` and `VFX_MM_FireFlipbook_CIN_Dragon_` on the default orange ramp). On: each master's graph (Creator Kit): `VFX_MM_Main` ramps by the texture's colour ^ `Remap Exp` (`Use Texture For Emissive Color`, default on), opacity = the `AlphaChannel` mask; `VFX_MM_PackedPyro` lerp(`Emissive Color`, `Emissive Color B`, e ^ `Emissive Remap Exp`) x e x `Emissive Strength`, e = its `EmissiveChannel`; the dragon fire flipbook `Dark -> Param` by its green ^ `Exp_1`; and `VFX_MM_Main`'s x particle colour for the 5 flame emitters whose HL emitter sets one (`FLAME_PARTICLE_COLOR`, read with `niagara_probe sim`: the Floo bowl / fireplace flames green, the Ancient Magic torch (8, 6.6, 2.3) warm, its brazier (1, 0.9, 0.6); every other fire flipbook's is white). Without it the Floo / Ancient Magic ramp (`Remap BaseColor Min` blue (0, 0.19, 0.87) -> `Max` (20, 11.4, 5)) drew blue-white. Grey flipbooks whose mask is a colour channel (`VFX_MI_Fire_Flipbook_LRG`) shade as before. | `crates/client/src/objects/vfx.rs` (`tex_params_with`, `flame_particle_color`), `crates/client/src/objects/vfx.wgsl` |
| `OPENHL_VFX_TEX_MAX` | client | 1024 | Largest side (px) a flipbook loads at, through `texstream::load_capped` (the install's top mips included). `0`: rc89 (the asset loader read only the cache file, whose `external_top` leaves every mip over 64 px in the install: an 8 x 8 flipbook drew 8 px frames, blocky sprites with the neighbouring frames bleeding in). | `crates/client/src/objects/vfx.rs` (`draw_particles`, `vfx_tex_max`) |

## rc91 doors: shut in behind a locked door (2026-11-17, server only, protocol unchanged, no world-cache change)
Owner (rc90, Faculty Tower, `SUB_FacultyTowerHalls_INT:BP_Door_Template56`, Alohomora level 1): "im stuck in a room it says 'your alohomora is not strong enough to open this door' if someone is inside a room a locked door should just open so they never get stuck". Notes and audit: `scratch\notes\rc91-doors-protocol.md`, `scratch\rc91\doors\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `doors.inside_open_s` (property) | server | 120 | A locked door opens for a player on its inside (the side nobody reaches without passing it: each side's walkable floor is flooded with the NPC grid's step rules, the door's own doorway walled off; a side whose floor ends within `doors.inside_escape_m` (40 m) is enclosed) and stays unlocked for everyone this many seconds, then locks again once nobody is in its doorway. From the inside the Alohomora tier never refuses a pick; outside it still does (the lore message). `0`: rc90 (locked from both sides; a player placed or let into the room stays shut in until someone outside picks it). Tests `a_locked_door_always_opens_for_the_player_inside`, `the_flood_finds_the_owner_room_enclosed`, `the_tier_never_applies_from_the_inside`; audit `every_locked_door_has_an_inside` (ignored, `OPENHL_TEST_WORLD`). | `crates/server/src/doors.rs` (`judge_insides`, `drive_doors`, `Doorway`, `Inside`), `crates/server/src/nav.rs` (`Fill`), `crates/server/src/locks.rs` (`tier_refuses`) |

## rc92 doors: leaving a locked room never unlocks it (2026-11-17, server only, protocol unchanged, nothing persisted)
Owner (rc91, same door): "i was able to leave the room but the alohomora lock is no longer working going into the room (rooms should still be locked but if someone is inside a locked room they should be able to leave easily) it seems like leaving the door permanantly unlocked it". rc91 unlocked the door for everyone for `doors.inside_open_s` (120 s) on an inside exit, and let an inside pick skip the tier (a real unlock). Replaces `doors.inside_open_s`. Notes: `scratch\notes\rc92-doors-protocol.md`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `doors.inside_exit` (property) | server | true | A locked door opens for a player on its inside (judged as in rc91, `doors.inside_escape_m`) as a normal door opens, without unlocking it: `NetLocked` stays on, a pick from outside still meets the tier. It stays open while that player is at its inside or in its opening (1 m either side of the leaf), then shuts 1.5 s (`CLOSE_AFTER`) later and its leaf blocks again; anyone outside never opens or holds it, so someone right behind can follow in only during that cycle. A pick from the inside needs the tier like any other (rc91's inside tier bypass is gone). An Alohomora unlock is for the players at the door only (`doors.unlock_group_m`, below). `false`: rc90 (locked from both sides). Tests `a_locked_door_lets_the_player_inside_out_and_stays_locked`, `inside_verdicts`, `the_tier_refuses_a_weak_pick`. | `crates/server/src/doors.rs` (`drive_doors`, `in_doorway`), `crates/server/src/locks.rs` (`tier_refuses`) |

## rc92 stairs: falling through the Grand Staircase's flying stairs (2026-11-17, server + shared + client, protocol unchanged, no world-cache change)
Owner (rc91 playtest, log `openhl-20261117-095736.log` 10:03): "i am ending my gameplay here at the shifting staircases where i walked onto it as it shifted and fell through the map - you should make sure this area works well for multiplayer maps". Two causes: the Middle `TopLower` flight had begun building ~0.4 s before they stepped onto it and only *landed* sections were solid (a 15 m fall), and the windowed client's stair proxies were tagged client-only, so its prediction fell through every flight the server stood it on (climbing with `grounded=0 anim=Fall`, 54-145 rollbacks per 5 s). HL's own rule is read from `BP_FlyingStairManager`'s bytecode. Notes: `scratch\notes\rc92-stairs-protocol.md`, evidence `scratch\rc92\stairs\`. Server and clients must run the same setting.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_STAIR_SOLID` | server + client (both) | (HL rule) | HL's rule: a flight's whole set of `_COL` proxies is solid from the first tick of a build until it has fully come apart (`TurnOn` blocks pawns on every part at once, `TurnOff` unblocks them after the last section has flown away); the parts never move, so nothing is carried. `landed`: rc91 (a section solid only once its own clip has landed; walking onto a building flight dropped you). Tests `stair_flight_is_solid_from_turn_on_until_fully_apart`, `stair_colliders_follow_the_phase_in_world`, `owner_path_onto_a_flight_that_just_began_building_holds`, `owner_spot_builds_the_whole_flight_at_once_in_world`. | `crates/shared/src/ambient.rs` (`solid_sections`), `crates/shared/src/stairs.rs` (`sync_stair_colliders`, used by the server and headless bots), `crates/client/src/objects/behave.rs` (`staircases`) |
| `OPENHL_BOT_TRACE_S` | client (headless bot) | off | Test only: every that many seconds a bot logs `bot trace:` its predicted feet, vertical speed and grounding, the server's grounding of the same body (`NetLoco`) and the flying-stair proxies live in its prediction (the rc92 stair runs). | `crates/client/src/net/bot.rs` (`trace_body`) |
| `OPENHL_STAIR_LEAD_M` | server | 1.0 | A character this far (m, every way) outside HL's trigger cylinder already starts a build, so the server turns a flight on before a client's prediction (about a round trip ahead) reaches its first step (the `TopLower` trigger ends 1.5 m from its flight). At most 4. `0`: HL's exact trigger (rc91). | `crates/server/src/ambient.rs` (`build_lead_m`, `drive_staircases`) |
| (no escape: a fix) | client | | The windowed client's online stair proxies carry `SharedCollider` in their spawn bundle; before, it was inserted one command after `ObjectOwned` and `net::tag_client_only_collider` had already tagged the proxy client-only. Test `shared_stair_proxies_stay_on_the_predicted_layers`. Headless bots now build the same proxies (`shared::stairs::StairLoaderPlugin`, with `--world`). | `crates/client/src/objects/behave.rs` (`spawn_shared_stair_collider`), `crates/client/src/net/bot.rs` |

## rc92 ambience: wind in the castle (2026-11-17, client only, protocol unchanged, no cache change)
Owner (rc90, Faculty Tower -> corridors -> Grand Staircase): "i still hear a lot of wind effects for some reason when im in the castle". Measured with `openhl assets soundscape-render` (new `at:x,y,z` place, and `emit shot/loop` debug lines listing what the emitters start) and a sweep of all 318 castle room volumes against HL's own attenuation (WindowWind 10-15 m, wind howl 15 m, trees 20 m, bushes 10 m, bridge 30 m). Notes and tables: `scratch\notes\rc92-ambience-protocol.md`, `scratch\rc92\ambience\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_EMITTER_AKROOMS` | client | on | `0`: rc91 room test (an emitter is indoors when it lies in any interior *region* box; those boxes are whole streamed sub-levels: `hwi_astronomytower_int` spans the Grand Staircase, the Great Hall and the undercroft, `hwi_northtower_int` reaches the trees 50 m below), so outdoor tree / bridge wind, the undercroft's wind howls and other rooms' window wind played at full level in 61 of 318 castle rooms. On: HL's `AkSpatialAudioVolume` rooms (the reverb sweep) decide: same indoor room 0 dB, another indoor room `THROUGH_WALL_DB` (-15), an outdoor wind / rain / foliage source outside every indoor room is outdoors (not heard from inside) whatever box it is in; with no indoor room around, the region test as before. Needs the reverb rooms (`OPENHL_REVERB=0` falls back to the region test). | `crates/client/src/sfx/emitters.rs` (`Space`, `space_of`, `room_db`), `crates/client/src/sfx/reverb.rs` (`room_index_at`) |
| `OPENHL_MENU_AMBIENCE` | client | off | `1`: the world's ambience bed and placed emitters play behind the launcher and loading screen (rc91). Off: silent until in game, as HL's front end (its castle bed is posted by the in-game level script). The menu's clock-tower view flipped between `hw_woodenbridge` and `hwi_clocktowerairlocks_int` every 1-5 s and started / stopped HL's open-air gust layer 198032372 each time for the whole menu (9 starts in the owner's 2 menu minutes). | `crates/client/src/sfx/ambience.rs` (`menu_ambience`, `in_menu`), `crates/client/src/sfx/emitters.rs` |
| `doors.unlock_group_m` (property) | server | 15 | rc92 (owner: "unlocks door for everyone nearby not on the world"): an Alohomora unlock of an Overland door is for the picker and every Overland player within this many metres of the door at the pick, only those present then (nobody joins later). Their clients alone get a `WorldObjectId` + `NetLocked(false)` entity (`Replicate::to_clients(NetworkTarget::Only(their peers))`); the door's shared entity never carries an unlock, so everyone else still sees it locked and is refused at the tier. The door opens as a member nears it (open for whoever is there: a player right behind can follow through). It ends once no member has been within this distance for 10 s (`GROUP_LINGER_S`), or `RELOCK_SECS` (300 s) after the pick, never on a member at the door: `NetLocked(true)` to the group, the entity despawned 2 s later. Client: `net/doors.rs::apply_server_locks` holds a door unlocked while any remote entity with its id says so, and locks it again once none does. No new wire type, protocol id unchanged. `0`: the unlock is for the picker only. Tests `an_alohomora_unlock_opens_the_door_for_the_players_there`, client `a_door_is_unlocked_here_while_any_group_says_so`. | `crates/server/src/doors.rs` (`UnlockGroup`, `Doors::unlock`, `drive_doors`), `crates/server/src/locks.rs` (group gathering), `crates/client/src/net/doors.rs` (`apply_server_locks`, `lock_wants`) |

## rc93 stairs: sunk in the Grand Staircase, "falling" on the spot (2026-11-17, client + server, protocol unchanged, no world-cache change)
Owner (rc92 client + rc92 server, log `openhl-20261117-120658.log` 12:57): "i tested the staircase and i fell through it again but this time it caught me in while im stuck in the stairs". The server stood the body on `InnerMiddle` / `UpperMiddle`; the client's prediction fell through them (`grounded=0 anim=Fall`, 78-151 rollbacks per 5 s, the drawn body sunk in the steps). Those flights were already built when the staircase tier streamed in: the objects layer spawned their proxies before `net::npcs` had copied the server's phase onto the object (client-only layers), and rc92 never re-tagged a live proxy. Notes: `scratch\notes\rc93-stairs-protocol.md`, `scratch\rc93\stairs\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_STAIR_RETAG` | client | on | `0`: as rc92 (a flying-stair proxy keeps the collision layers it was spawned with, so a flight built before its server phase arrived stays client-only and the prediction falls through it). On: a live proxy whose layers no longer match (server-simulated online, client-only offline) is respawned on the right ones the same frame. | `crates/client/src/objects/behave.rs` (`sync_stair_proxies`) |
| `OPENHL_STAIR_HOLD` | server | on | `0`: as rc92 (only placed characters build a flight, and a join / `/tp` / rescue lands on whatever is solid the moment its region's ground is in: a body saved or pinned on an apart flight came out under it or, for a `/tp` onto `OuterTop` at y 40.5, on the roof at y 77.7; the flight then turned solid around or under the wrong spot). On: a joined player not placed yet and a held body at its pin build flights like any character, and the landing probe waits (at most 5 s) until the flight under the spot has had all its proxies live for 0.15 s, or, in a Grand Staircase region, until its managers are read. | `crates/server/src/ambient.rs` (`Staircases::pending_at`, `stair_bodies`, `note_solid`), `transit.rs` (`release_held`), `main.rs` (`place_players`) |
| `transit.HELD_RESCUE_S` (property) | server | 4 | A body on foot that has been falling (no ground) this long while its feet stayed within 0.5 m is held in the air by geometry: back to its last safe footing through the ordinary rescue hold ("held in the air (falling, not moving)"). Before: only after `transit.FALL_RESCUE_S` (15 s). `0`: never. | `crates/server/src/transit.rs` (`FallGuard::step_checked`) |

## rc93 fire and ambience audio (2026-11-17, client only, protocol unchanged, no cache change)
Leftovers of rc90 fire and rc92 ambience. Notes: `scratch\notes\rc93-fire-audio-protocol.md`, evidence `scratch\rc93\fire\`, `scratch\rc93\audio\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_SFX_ATTEN_ONCE` | client | on | `0`: as rc92, a placed ambience one-shot carries its distance gain and the playback worker applies the bank's attenuation curve again (quieter than HL; HL's window wind 13 m away fell under the -48 dB cull). On: the worker's bank curve is the only attenuation (the emitter sends base + room + rain); a sound with no bank curve is faded by the emitter's radii and the worker is told not to attenuate it (`SfxEvent::distance_applied`). HL's emitter radius only gates where the sound runs. Not behind this escape: HL's outdoor wildlife (`WorldFXs/Shared` songbirds, rooks, buzzards, crickets, `_Outdoor_` creaks) also counts as an outdoor source for the room rule (`is_weather_or_foliage`; before, the courtyard finches 13-28 m from the Grand Staircase were culled only by the double attenuation). | `crates/client/src/sfx/emitters.rs` (`shot_gain`, `is_weather_or_foliage`), `crates/client/src/sfx/mod.rs` (`start_voice`) |
| `OPENHL_EMITTER_PRIORITY` | client | on | `0`: as rc92, the 14 nearest candidates share one budget (loops and one-shots, skipped ones counted too), so a crowded room's portrait and fire loops took every slot and farther creaks / window wind rarely played. On: every audible candidate (estimated level at or above the -48 dB cull) competes on HL's Wwise priority from the bank (`Priority` with its distance offset; portraits 40, one-shot WorldFX 35, fire 30, each -10 at max distance), then level; at most 6 loops and `MAX_SHOT_EMITTERS` (12) one-shot emitters physical, each loop event twice / one-shot event 4 times; the rest run virtually (their timers advance). `OPENHL_SFX_LOG=1` also logs every emitter loop / shot and a voice report every 5 s. | `crates/client/src/sfx/emitters.rs` (`select`), `crates/hlassets/src/wwise.rs` (`Bank::priority_of`) |
| `OPENHL_VFX_HL_FIRE` | client | on | `0`: as rc92, placed fires are drawn by the objects layer's CPU flipbooks only (no flame-ring meshes, scrolling flames, real embers, oil-torch flames; Floo / wall-torch / Ancient Magic flames as a made-up 7-sprite blob). On: the 26 placed fire Niagara systems play through HL's own Niagara runtime within 40 m (with the ambient effects, nearest 24), every emitter with its master's graph port and the component's scale; after 1.5 s unculled, an emitter that drew nothing (no live particle, or for a `SourceMode = Emitter` "spriteless" flame no real `SpriteSize`) goes back to the CPU flipbook, a system with none drawing stays CPU only, and a culled effect shows the CPU layers. Captured before/after on every fire type (rc93 notes, r4 sheets). | `crates/client/src/objects/ambient_fx.rs` (`FIRE_SYSTEMS`, `FireHealth`), `crates/client/src/objects/vfx.rs` (`FireLayers`) |
| `OPENHL_VFX_CELL_FADE` | client | on | `0`: as rc92, the objects layer's flipbook sprites sample their cell up to its edge, where filtering pulls in the neighbouring frame (the hard rectangular top / sides of a CPU flame). On: the mask fades over the outer 4 % of the cell (`vfx.wgsl`, grid passed in `exposure.w`). | `crates/client/src/objects/vfx.rs` (`cell_fade`), `crates/client/src/objects/vfx.wgsl` |
| `OPENHL_SFX_BANK_ASYNC` | client | on | `0`: as before, SFX code on the main thread loads soundbanks synchronously on first use: placed emitters' events, the footsteps' bank on the first stride (61 ms in the perf trace), the ambience bed's event and layers, `set_loop` loops (bank parse + `.wem` -> Ogg conversion: ambience, broom / weather wind, underwater, train), the weather's RTPC check. On: a background thread does all of it (`SfxInner::bank_now` / `loop_ready`, emitters' `Prefetch` resolving every event within 80 m before it can be heard); `footsteps_akb` is loaded at startup; a caller whose bank or media isn't ready skips that frame and retries (a step, bed or loop starts a few frames later, never blocks `Update`). One-shots were already off the main thread (playback worker). | `crates/client/src/sfx/mod.rs` (`bank_now`, `loop_ready`, `bank_loader`), `crates/client/src/sfx/emitters.rs` (`Prefetch`, `resolve_now`), `footsteps.rs`, `ambience.rs`, `beds.rs` |
| `OPENHL_SFX_BANK_CACHE_MB` | client | 192 | Budget (bank-file MB) of the parsed Wwise bank cache: past it the least recently used banks are dropped (a holder keeps its copy; the next use parses it again). `0`: every parsed bank kept for the session, as before. | `crates/hlassets/src/sfx.rs` (`BankLru`) |

## rc93 perf: main-thread spikes while flying (2026-11-17, client only, protocol unchanged, no cache change)
Owner: "when flying/moving fast ... as smooth as possible". Each spike named with the `systrace` build (`--features client/systrace`, `OPENHL_PERF_HITCH=<ms>`: per-frame spans). Notes, tables and tools: `scratch\notes\rc93-perf-protocol.md`, `scratch\rc93\perf\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_REGROW_INDEX` | client | on | `0`: rc92. A re-check of the regrowing / depleted / living-proxied harvest nodes tests every tier instance in the world (95-99 ms main-thread frames in flight whenever a node with a depleted state or a living stand-in streamed in or out). On: tier instances are kept in a 1 m cell index as they stream in, and a re-check looks up the nodes' parts in it (same instances hidden). | `crates/client/src/gathering/ui.rs` (`regrow_index_enabled`, `Hidden::at_parts`, `hide_regrowing`) |
| `OPENHL_VRAM_BREAKDOWN_SLICED` | client | on | `0`: rc92. The 30 s `vram breakdown` diagnostic runs all its parts in one frame (a 28 ms main-thread frame every 30 s). On: its four parts (allocator report, images, meshes, tier meshes) run on four consecutive frames. Same lines, in a slightly different order. | `crates/client/src/render/vram.rs` (`breakdown_sliced`, `breakdown_step`, `breakdown`) |
| `OPENHL_TERRAIN_COLLIDER_ASYNC` | client | on | `0`: rc92. A landscape component's heightfield / trimesh collider is built on the main thread in the frame it comes within 150 m (8-14 ms frames in flight). On: it is built on a background task and spawned a frame or two later. | `crates/client/src/terrain/mod.rs` (`collider_async`, `update_colliders`) |
| `OPENHL_MESH_FIX_ASYNC` | client | off (pending measurement; `=1` on) | `0` / unset: rc92. A spawned mesh that still needs its after-spawn fix (vertex colours dropped, mikktspace tangents; morph-target heads and the like) is fixed inside `apply_materials` on the main thread (14 heads took 265 ms in one frame flying past Hogsmeade; 20-50 ms frames were common). On: the fix runs on a background task; the entities drawing that mesh get their material (and so are drawn) when it lands, a frame or two later. | `crates/client/src/hlmaterial.rs` (`mesh_fix_async`, `fix_mesh`, `apply_materials`) |
| `OPENHL_PERF_HITCH` | client | off | (diagnostic) rc93: in a `systrace` build, a `systrace hitch` line is written for every frame whose own main-thread work or the render frame that finished beside it passed the threshold (rc89 keyed it to `Time<Real>`'s lagging delta). It lists that frame's spans largest first, with its schedules after `\|\|`. | `crates/client/src/perf.rs` (`systrace::log_hitch_spans`) |

## rc94 corridor: polished floors lit by the outdoor reflection captures (2026-11-17, client + vendored bevy_pbr shader, protocol unchanged, no cache change)
Owner (rc93, Slytherin dungeon corridor outside the common room, `SUB_SlytherinDungeon`, feet (57.6, -16.9, -126.7), MON 15:09): "a room which might have a weird effect we are not mapping over correctly" (near black, a ring of white sparkles on the floor, the Grand Staircase through the doorway blown to white). Notes and sheets: `scratch\notes\rc94-corridor-protocol.md`, `scratch\rc94\corridor\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_CAPTURE_STACK` | client | on | `0` / `off`: Bevy's weighted average of every reflection probe containing the fragment (rc93). Inside the castle that average always includes the HN_BB Overland tile box (AverageBrightness ~1000, daylight) and the 15 km `SUB_HM_RiversEdge_Lighting` sphere (2248 x 0.125) next to the room's own capture (~0.001-0.03), so every pixel with roughness under ~0.3 (the corridor's metal coil floor `MI_HW_SD_CoilFloor`, polished stairs, glass, fittings) reflected the sunlit outdoor capture at 10^4-10^5 x the room's level. On: UE's `GatherRadiance` order, each capture weighted by its falloff x (1 - weight) of every smaller capture at the fragment (the room's own capture covers, bigger ones fill what it leaves, the rest goes to the view's environment map). Also the capture budget (Bevy draws 8): with 4+ room captures within 30 m, only the 2 nearest / smallest Overland fillers (every half extent >= 75 m) keep their rank in the drawn and resident sets; before, the fillers (all at distance 0) pushed the corridor's own `SUB_SlytherinDungeon` / `SUB_GrandStaircase` captures out. `reflections at the camera` log lines list the shares stacked and averaged. | `vendor/bevy_pbr/src/light_probe/environment_map.wgsl` (`openhl_capture_stack`, OpenHL patch), `vendor/bevy_pbr/src/render/mesh.rs` (`openhl_capture_stock_blend`, `OPENHL_CAPTURE_STOCK_BLEND` def), `crates/client/src/render/reflections.rs` (`stack_weights`, `filler_penalties`, `budget_reflections`, `update_probes`, `log_camera_stack`) |

## rc94 NPC stairs: NPCs on the Grand Staircase's flying stairs (2026-11-17, server only, protocol unchanged, no world-cache change, nothing persisted)
Owner (rc93 live): "i see some npcs having issues where they spawn in standing on stair handrails / floating on stairs that are currently rescessed , npcs should be able to walk on them as well." The seat-filler crowd never built a flight and was grounded on whatever its spot's down-ray met first (a flight a player had built, a balustrade's top rail); named NPCs built flights through HL's whole trigger and their route searches sampled the flights as they happened to be. HL's `RemoveFromStairs` counts every overlapping `Pawn`: its NPCs build and hold flights. Notes: `scratch\notes\rc94-npc-stairs-protocol.md`, evidence `scratch\rc94\npcstairs\`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_NPC_STAIRS` | server | on | `0`: as rc93 (named NPCs build a flight through HL's trigger, the crowd never; NPC spots, routes and strolls take the flights as they happen to be). On: every NPC but ghosts builds a flight within `npc.stair_lead_m` of its walkable parts and holds it within `npc.stair_hold_m` (not HL's trigger: that covers the landings); NPC ground queries count every flight's `_COL` parts as ground whether built or not, with the live stair colliders left out (routes, the nav cache and strolls are the same at any phase) and a walker waits at a flight that is not standing yet (`npc.stair_wait_secs` at most); a spawn / idle / goal point in the staircase volume must be real floor: the region's managers read, no flight within `npc.stair_lead_m + 0.3`, floor all round (not a rail's top or a ledge), the body clear of geometry, else the nearest such point (or another spot / a later try). | `crates/server/src/npc_stairs.rs`, `ambient.rs` (`drive_staircases`, `stair_bodies`), `population.rs` (`embody`, `crowd`, `stroll_crowd`, `plan_paths`, `steer`, `spell_clear`), `nav.rs` (`ExtraGround`, `NavCache::set_extra`) |
| `npc.stair_lead_m` / `npc.stair_hold_m` / `npc.stair_wait_secs` (properties) | server | 1.5 / 2.5 / 6 | See `OPENHL_NPC_STAIRS`. | `crates/server/src/npc_tuning.rs` |
| `npc.crowd_path_budget` / `npc.crowd_path_max` (properties) | server | 600 / 12000 | rc94 follow-up (with `OPENHL_NPC_STAIRS` on): a strolling crowd member in the staircase volume whose straight walk to a free station is refused searches the walkable grid (`nav::Search`, the named NPCs' nav cache and flight ground) for a path, and walks it waypoint by waypoint (up a flight to another landing, waiting at the flight for it to build). Budget = grid expansions per frame for all strolls together; max = expansions for one stroll before its station is given up. In the volume a step that would put a crowd body into geometry sidesteps up to 0.3 m. Path sweeps also probe at handrail height (0.95 m) and keep 0.25 m off every flight's parts at any phase. `crowd_path_budget = 0`: straight strolls only. | `crates/server/src/population.rs` (`stroll_crowd`, `StrollSearch`, `CrowdWalk::via`, `crowd_spot`), `nav.rs` (`passable_with`, `WAIST`) |
| `OPENHL_NPC_STAIR_AUDIT` | server | off | (diagnostic) A csv path: once a second every NPC in the staircase volume is classified against the server's collision (`on-floor`, `on-built-flight`, `on-apart-flight`, `on-handrail`, `airborne`, `embedded`, `seated`) and appended (`t_s,game,name,kind,x,y,z,class,flight`); a `npc stairs audit:` summary line every 60 s (counts, flights standing, builds, the NPC stair work's total ms). | `crates/server/src/npc_stairs.rs` (`audit`, `classify`) |
| `OPENHL_NIAGARA_RIP_FILL` | client | on | `0`: a Niagara script's `Constants.*` parameters keep only the cooked execution store's values, as before. On: a constant the execution store left all-zero takes the script's `RapidIterationParameters` value of the same name (UE binds those into the execution store at init when the cook didn't bake them into literals). HL's wall torch `VFX_NS_Fire_Torch_Med` cooked every `VFX_NE_Flame_Spriteless` range / curve scale as 0: loop duration one tick, sprite size NaN, nothing drawn; now 49 x 69 cm, embers spawn. Applies to every Niagara system (spells too); only zero constants change. | `crates/hlassets/src/niagara/asset.rs` (`fill_from_rapid_iteration`) |
| `OPENHL_SPELLMAT_GRADIENT_REMAP` | client | on | `0`: `VFX_MM_lit`'s `Use Gradient Remapping` is ignored, as before (the texture's colour went straight into Remap BaseColor Min / Max). On: MF_Gradient_Remapping as its Creator Kit graph: the colour is the `Gradient Texture` at (texture red, 0.1, or the particle's relative time with `Animate Gradient`), then Remap Min / Max (HL's oil torch flame). | `crates/client/src/spellvfx/ports.rs` (LITPORT), `crates/client/src/spellvfx/ports.wgsl` (`lit_port`) |

## rc94 locomotion (HL movement model; protocol 003a)

The on-foot model, broom pitch / yaw and mount gaits are predicted properties (`movement.*`, `flight.*`, see
`movement.md` / `flight.md`): set them in `server.toml`, clients follow. These are the process switches.

| Variable | Side | Default | Effect | Code |
|---|---|---|---|---|
| `OPENHL_BOOST_FOV` | client | on | `0`: no broom boost / turbo dolly zoom (before rc94). On: HL `BP_DollyZoom_Broom_Boost` (83° horizontal, ~52.9° vertical at 16:9) while boosting or in turbo, eased in and out over a 0.25 s half-life. Texture streaming (`texstream.rs`) and tier LOD (`world/tier.rs`) size by `camera::streaming_fov`, the un-boosted base, so their demand is unchanged by the zoom. | `crates/client/src/camera.rs` `boost_fov`, `streaming_fov` |
| `OPENHL_FLIGHT_DEBUG` | server / client | off | `1`: a log line every 0.5 s while a flyer descends (height above the ground, axis speeds, velocity): headless landing diagnosis only. | `crates/shared/src/flight.rs` `flight_debug` |

## rc95 red eyes: glowing eye slits in dark rooms (2026-11-18, client only, protocol unchanged, no cache change)

| Variable | Side | Default | Effect | Code |
|---|---|---|---|---|
| `OPENHL_EYE_OVERLAY_SHADING` | client | on | `0`: the eye-occlusion shell (`MM_Eye_Occlusion`) and the lashes (`MM_Eyelash`), whose MI names carry `_Heads`, are classed as skin again and take skin's diffuse transmission 0.12, which Bevy lights from the environment map (the reflection capture or the outdoor sky), unshadowed and never relit by HL's probes: in dark rooms the shell over each eye and the lashes glowed orange-white on a black face. On: they are DefaultLit as in HL (kit `ShadingModelField=2`), no transmission, no skin specular. Every character (NPCs and players). | `crates/client/src/render/shading.rs` (`class`, `eye_overlay`) |

## rc97 clubs: HL's school clubs meet (2026-11-18, server only, protocol unchanged, no store migration)
progression.md §1A.1 / §4.2: the bells announced a club every evening and nothing happened there. HL's `Club` rows now meet at HL's day, hour and place (the Grubs, Music, Art Appreciation, Dare, Troll and Rat Race clubs; the Tuesday Duelling Club keeps its bracket). Notes: `scratch\notes\rc97-loop-protocol.md`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_CLUBS` | server | on | `0`: clubs pay nothing, the guide doesn't mention them, and the bells keep their old fixed lines (Art on Friday, no Dare / Troll / Rat Race). On: `clubs.attend_min` game minutes inside the club's HL location volume during a meeting pay `clubs.points` house points (weekly cap, once per meeting and character) when `clubs.min_accounts` accounts attended; quest counter `club:<activity>` counts meetings and the `clubs.title_meetings`th gives "<Club> Member"; the Grubs turn the soil of the attending student's greenhouse pots (`clubs.grubs_soil`); the bells announce every HL club at its own day and place; "What next?" names the next meeting. Console `/clubs`. | `crates/server/src/school/clubs.rs`, `school/data.rs` (`ClubDef`), `school/bells.rs`, `quests/guide.rs` |

## rc102 recipes: HL's story recipes are locked (2026-11-18, server only, protocol unchanged, no store migration)
A new Year 1 knew Edurus and Felix Felicis (HL's cards cost 0 because its story hands them out). Now only Wiggenweld (no lock) is known from the start. Notes: `scratch\notes\rc102-recipes-protocol.md`.

| Variable | Side | Default | Effect | Source |
|---|---|---|---|---|
| `OPENHL_STORY_RECIPES_LOCKED` | server | on | `0`: a potion whose HL card costs 0 (Edurus, Felix Felicis) is known from the start, as before. On: it needs its card (`Recipe_Edurus` / `Recipe_FelixFelicis` carried) or the class (`Recipe:Edurus`, Year 3 Potions practical); the station list (`CraftSync.recipes`), the brew and the Hopping Pot agree. | `crates/server/src/gathering.rs` (`CraftCatalog::load`, `story_recipes_locked`) |

## rc109 room acoustics: sound between HL's rooms (2026-11-19, client + hlassets, protocol unchanged, runtime-cache sweep bump)
Owner: "if somone is in the next room over they hear muffled/barely anything compared to someone in the audible room". HL carries sound between spaces with Wwise Spatial Audio: 1,581 `AkSpatialAudioVolume`s (909 with the `Room` enabled; `WallOcclusion` = transmission loss, 1.0 on 819 of them), 1,141 `AkAcousticPortal`s (243 shut at start) and `Init.bnk`'s obstruction / occlusion curves. The client now does the same for one-shots, placed emitters and voice chat. `ak_rooms.json` v2 / `reverb.json` v2 (rooms + portals + curves) re-sweep once in the background (seconds). Notes: `scratch\notes\rc109-room-acoustics-protocol.md`.

| Variable | Side | Default | Effect | Code |
|---|---|---|---|---|
| `OPENHL_ACOUSTICS` | client | on | `0`: no room propagation, as rc108: one-shots use the one-ray occlusion only (-9 dB, 1.1 kHz), placed emitters the fixed -15 dB through-wall offset, voice the wall count (-4 / -9 dB); no reverb on voices. On: a source in another HL room is heard by the louder of the shortest open-portal path (path length as distance, Wwise diffraction through HL's obstruction curve, from the doorway's direction) and the wall (the two rooms' larger `WallOcclusion` through HL's occlusion curve: silent at 1.0); a portal with a door follows the door's swing; same room / both outdoors = direct. Voices also get the listener room's reverb (HL's bus). With `OPENHL_SFX_LOG=1` each decision is logged (`acoustics:` / `voice: speaker .. acoustics:` lines: listener room, source room, path, gain, low-pass). Also `soundscape-render --source at:x,y,z [--portal i=0..1] [--cases]` (evidence renders). | `crates/client/src/sfx/acoustics.rs`, `sfx/mod.rs` (`play_queued`, `start_voice`, `set_loop_heard`), `sfx/emitters.rs`, `sfx/reverb.rs`, `voicechat/mod.rs`, `crates/hlassets/src/export/ak_rooms.rs`, `crates/hlassets/src/reverb.rs` (`parse_envs`) |

## rc110 room acoustics in game (2026-11-19, client + hlassets, protocol unchanged, runtime-cache sweep bump)
Verified in game with headless bots (notes: `scratch\notes\rc110-acoustics-ingame-protocol.md`). `ak_rooms.json` v3 / `reverb.json` v3 (each portal records the HL door standing in it) re-sweep once in the background. Fixed: a held-open doorway read "silent" for one update (the door state was reset then re-applied while voice chat read it on another thread); a door beside a wide open archway shut the archway (open-at-start portals now take a door only within 30 cm of their box); empty doorways HL starts shut follow our world's collision (passable = open); a source in plain view within 25 m is heard directly whatever the room boxes say; a wall-mounted emitter a hair (≤ 50 cm) outside its room's box is in that room. Headless bots now load HL's rooms and follow the server's doors (voice log lines, the `acoustics` bot step).

| Variable | Side | Default | Effect | Code |
|---|---|---|---|---|
| `OPENHL_ACOUSTICS_LEAK_DB` | client | 0 (off: HL's behaviour, castle walls and shut doors silent) | A negative dB value: a room one portal away (doors shut, wall silent) is never quieter than this, low-passed to about 320 Hz. Suggested for the owner to try: `-30`. | `crates/client/src/sfx/acoustics.rs` (`leak_db`, `LEAK_LPF`) |
| `OPENHL_VOICE_TAP` | client (headless bots, tests) | unset | `<file.wav>`: a headless bot mixes the voices it hears through the client's kira voice mixer (3D position, path gain, low-pass, room reverb) into a 32-bit float WAV, paced at real time, instead of a sound card. No speakers. | `crates/client/src/voicechat/mod.rs` (`spawn_tap`) |

## rc111 voice by room on the server (2026-11-19, server + client + hlassets, protocol unchanged, runtime-cache sweep bump)
The room model moved to `hlassets::acoustics` so the server's voice relay uses it: a talker → listener pair HL's rooms make silent for sure is not relayed (`voice.room_cull`, default `false`; docs/properties/voice.md). Rooms next door are always relayed (a client may set `OPENHL_ACOUSTICS_LEAK_DB`), doorways the server holds no door for count open. `ak_rooms.json` v4 / `lerp_volumes.json` v2 / `reverb.json` v4 re-sweep once: levels HL streams in with a transform (the Grand Staircase, the Restricted Library, the Hogsmeade shop interiors: 32 levels) are now placed by the world index's streaming hints instead of at their local coordinates. Separate dungeon worlds use HL's rooms of their own maps where HL gives them at least two (otherwise the previous rules). No new environment variable.

## rc122 school fixes from the first-hour run (2026-11-21, server only, protocol unchanged, no store migration)
A truancy or castle punishment now writes its discipline row (kind `truancy` / `castle`) before its detentions, so the step's detentions and house points are stored (rc76-121: from the 3rd miss the commit failed, "detention without a discipline row", and took its points with it). "Your First Lesson" counts a class attended before the tour ended. A class slot counts for truancy only when the student was online and out of any lesson for `school.truancy_lead_min` (20 game minutes) before its bell.

| Variable | Side | Default | What `0` restores | Code |
|---|---|---|---|---|
| `OPENHL_TRUANCY_AFTER_LESSON` | server | on | `0`: a bell just after the student's lesson ended counts (rc80-121: a 10:00 lesson ends about 13:45 and History of Magic at 14:00 was a miss). | `crates/server/src/school/discipline.rs` (`free_for_bell`, `truancy`) |
| `OPENHL_STARTER_CREDIT` | server | on | `0`: a starter step's "Attend a class" counts only a class attended after the step opened (rc121: a class before the tour left "Your First Lesson" waiting for the next bell). | `crates/server/src/quests/model.rs` (`Book::refresh`, `credit_attended`) |

## rc124 challenge rewards wear as HL Legendary gear (2026-11-21, server only, protocol unchanged, no store migration)
Owner: the challenge rewards have powers and trade player to player as bag items. HL's `GearAesthetic` pieces (its appearance unlocks: `Face_011_Legendary`, the house capes, all `RarityTier` Legendary, HL price 0) now wear at their HL rarity like stated gear (Legendary: offence and defence +7 % each, Loom, bind on equip), and the Exchange prices them as HL's stated gear of that rarity (Legendary 100 g, band 25-400 g; was the 2 g floor, 1-8 g). Shops still don't stock them and the buy-back still pays the 1 g floor. Notes: `scratch\notes\rc124-legendary-protocol.md`.

| Variable | Side | Default | What `0` restores | Code |
|---|---|---|---|---|
| `OPENHL_AESTHETIC_POWER` | server | on | `0`: appearance pieces wear as looks only (Basic, no power, no binding, no Loom) and their Exchange reference is the 2 g floor, as rc76-123. | `crates/server/src/inventory.rs` (`aesthetic_power`, `GearCatalog::load`, `ItemCatalog::exchange_base`) |

## rc124 commissions and truancy from the four-player run (2026-11-21, server only, protocol unchanged, no store migration)
A commission delivered at a shop whose keeper sleeps is refused with the shops' closed line (`The shop is closed until 06:00.`), and the guide says the same instead of "press C at the counter". A filled order leaves every player's quest screen within 5 s (and an expired or removed quest now leaves the client's journal: the server cleared its removal list before the journal sync since the list was added), and a delivery to it says `That commission is already filled.` wherever the player stands, taking nothing. An order's text promises a house point only when one account's share can earn one (a 1-unit order promised one and paid none). New property `school.truancy_per_game_day` (1): only the first missed class of a game day counts as truancy; `0` restores rc123 (every miss counts). No new environment variable. Notes: `scratch\notes\rc124-commission-truancy-protocol.md`.

## rc126 every resource has a use (2026-11-21, server only, protocol unchanged, no store migration)
With the Room closed, the twelve kept beasts' by-products (and Phoenix feathers, sold by two shops) had no use but selling, and Timber none at all. `school.projects` now gives them one: the Loom's project takes HL's Loom by-products and its Moonstone again (rc124 beasts regrow outside the Room); its Stench of the Dead and Troll Mucus moved to the Potions Classroom, its Knotgrass to the Greenhouses, which also take Timber 100. House points only. The rc120 value restores it. A chest or quest claim's `audit_log` row (kind `chest`) names its coin as galleons (`"20 g"`), not `"Knuts x20"`. No new environment variable. Notes: `scratch\notes\rc126-resources-protocol.md`.

## rc127 wolf hair sinks (2026-11-21, server only, protocol unchanged, no store migration)
Two new switches, both at HL's behaviour by default. `plots.refiner_outside_room` (false): true lets a player conjure, run and empty HL's Material Refiner anywhere in the Overland while the Room of Requirement is closed (`/room conjure|run|take refiner`, the beast-care rule of `vivarium.care_outside_room`; not in dungeons): 120 Moonstone once, 4 Wolf hair a run, HL's `RONE_Materials` (10 Moonstone) after HL's 600 s. `combat.byproduct_drop_chance` (1.0): the chance each of a kill's HL drops reaches the bag, rolled from the kill (deterministic). `school.projects`: the Greenhouses lose rc126's Timber 100 (HL places no wood node in its levels, so the project could never finish); the rc126 value restores it. No new environment variable. Notes: `scratch\notes\rc127-sinks-protocol.md`.

## rc129 small server (2026-11-21, server only, protocol unchanged, no store migration)
One new property, off by default: `exchange.reference_hold` (0.0). Above 0, an item's traded-median reference stays within its scaled HL price divided and multiplied by it, so with a value of 4 or less the shop price always stays inside the band. It is meant to go with a lower `exchange.median_min_trades` on a small server (recommended: 5 and 2.0). `school.projects` is unchanged. No new environment variable. Notes: `scratch\notes\rc129-smallserver-protocol.md`.

## rc130 house projects sized by active members (2026-11-21, server only, protocol unchanged, store migration 21)
One new property, off by default: `school.project_members` (0). Above 0, each need of a house's term project is multiplied by that house's active members divided by it, within 0.5x-3x, rounded up and at least 1. Active members are counted as the House Cup counts them, for the term that just ended (characters of the house whose progress was saved since it began, plus unpersisted players online), once when the term's projects load, and stored in the new nullable column `house_projects.members` (SQLite and Postgres migration 21). A project that started while the property was 0 keeps its needs as written for the rest of its term. No new environment variable (`OPENHL_HOUSE_PROJECTS=0` still turns projects off). Notes: `scratch\notes\rc130-scaling-protocol.md`.

## rc131 wash trades (2026-11-21, server only, protocol unchanged, no store migration)
One new property, on by default (today's rule): `economy.traded_pay_rises` (true). False: an item's Exchange median can only lower the pay that prices from its living value (commissions, the poacher fence, the night smuggler, the Market Day crowd) below each one's no-history share of the shop price, never raise it, so a few accounts trading one unit back and forth can't lift that pay. Recommended: false. No new environment variable. Notes: `scratch\notes\rc131-wash-protocol.md`.

## rc132 first week (2026-11-21, server only, protocol unchanged, no store migration)
One new property, off by default (today's rule): `school.truancy_week_max` (0). Above 0, only that many missed classes of a real week count as truancy; later misses that week cost no house points and no detention. A student out of class 2 h a day has about 15 counted a week (-70 points, 12 detentions); at 4: 5 counted, -20 points, 2 detentions. Also: the exam refusal now names how many more subjects need the Knowledge (`3 more subjects need 400 Knowledge (...)`; it said `5 subjects short of 400` to a Year 1 who needs 6 of 8), the exam line gives the wait in real time as well (`In 5 game days (4 h)`), and an Exam Season objective the student can't sit yet has no waypoint, says why, and is not auto-tracked. No new environment variable. Notes: `scratch\notes\rc132-week-protocol.md`.

## rc133 guide and week-one gold (2026-11-21, server only, protocol unchanged, no store migration)
One new environment variable, on by default: `OPENHL_GUIDE_SHORT_CLASS` (0: rc132's next class). The guide's class line names the next class of a subject the student still needs for their exam: at the same bell always, and past other classes only when missing them counts as no truancy. A student at the Year's Combat Level cap who isn't ready for the exam gets "Combat Level is capped at 14 in Year 1: pass your exam to go further" with the exam's reason, pointed at the next class it needs. No new property, no reward, cap or price changed. Week-one gold: no code; the recommended retune is `economy.buyback_daily` 30 and `economy.buyback_daily_max` 50 (defaults 60 / 100 unchanged). Notes: `scratch\notes\rc133-guide-gold-protocol.md`.

## rc134 a lone student (2026-11-21, server only, protocol unchanged, no store migration)
One new property, off by default (today's rule): `lessons.placing_beats` (false). True: a lesson place pays its `school.hp_top3` points only when it beat someone (a section of n pays its top min(3, n - 1)), so a student alone in a section no longer earns 10 points a lesson (about 280 of a lone student's 300-point weekly cap). Recommended on a small server: true. Changed by default (text and announcements only, no reward): Duelling Club Hour is passed over in the happening rotation while fewer than two students are online; Lucan's Tuesday call to enter goes out only once `groups.club_min` students are online; the guide's early-to-class sentence appears only while a classmate could be online (`lessons.early_min_accounts` students); the exam refusal reads `6 more subjects need 400 Knowledge (any 6 of ...)`, and the guide's lines give the reason without the list. No new environment variable. Notes: `scratch\notes\rc134-solo-protocol.md`.

## rc137 Years 3 to 7 and the end game (2026-11-22, server only, protocol unchanged, no store migration)
One new property, at today's rule by default: `awards.remedial_below` ("E"). The O.W.L. grade that keeps a subject's N.E.W.T. classes (Years 6-7) at full Knowledge; below it a lesson pays `awards.remedial_kp`. The O.W.L. line of "What next?" names the grade it holds. Three new environment variables, on by default:

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_ISIDORA_SANCTUM` | server | on | `0`: Isidora's last place is `DeathlyHallows_Dungeon` again (rc76). No `DungeonEntrances` row opens that world, so the last paper and title are out of reach; on, the last place is `Sanctum_Dungeon_Cavern2`. | `crates/server/src/quests/isidora.rs` (`places`) |
| `OPENHL_EXAM_CORE_PASS` | server | on | `0`: every graded subject, electives too, counts toward a sitting's overall and its "at most two below A" rule (rc136). On, only the Year's core subjects do, as `exams::eligibility` asks; an elective with lessons is still graded for the record. | `crates/server/src/school/exams.rs` (`conclude`) |
| `OPENHL_GUIDE_NEWT_FULL` | server | on | `0`: in Years 6-7 the guide's subjects for the exam are the ones with the most Knowledge (rc133). On, the subjects whose N.E.W.T. classes pay full Knowledge come first, then the remedial ones by Knowledge. | `crates/server/src/quests/guide.rs` (`short_subjects`) |

The promotion line about Hogsmeade on any day now follows `school.hogsmeade_weekday_years` instead of a fixed Year 3 (same text at the default).

## rc138 dungeon levels and small cleanups (2026-11-22, server only, protocol unchanged, no store migration)
One new property, off by default (today's rule): `dungeon.enemy_level_by_tier` (false). True: a dungeon enemy's level, and so its combat XP, comes from the dungeon's danger band, the middle of the Combat Level range its entry warning names plus HL's archetype offset (T1 6-10, T2 15-19, T3 24-28, T4 34-38, T5 43-47). False: every dungeon enemy is level 4-8, so from CL 12-16 dungeons give no XP. Health, damage, drops and chest gold don't change. `dungeon.loot`'s default bands: `Sanctum_Dungeon_Cavern2` is T2 by name (it was T2 by `default_band`); the dead keys `Sanctum_Dungeon_Cavern` and `DeathlyHallows_Dungeon` are gone. Two new environment variables, on by default:

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_GRADUATE_CLASS_TASKS` | server | on | `0`: graduates are offered class-attendance tasks (daily, weekly, house board) as before. On, a graduate's picks come from the rest of each pool. | `crates/server/src/quests/model.rs` (`Book::offered`) |
| `OPENHL_ROOM_TOOLS_QUIET` | server | on | `0`: a lesson that teaches Transformation (Year 3) or Conjuration (Year 4) names it while the Room of Requirement is closed, as before. On, it is learned and kept but not named until decorating the Room is open. | `crates/server/src/school/lessons.rs` (`named`) |

Notes: `scratch\notes\rc138-dungeons-protocol.md`.

## rc139 enemies that never spawned for want of ground (2026-11-22, server + hlassets exporter, protocol unchanged, no store migration)
One new property, on by default: `enemy.spawn_drop_m` (12 m). A member whose spot in HL's volume has no surface within 4 m (the old and still first search) stands on the first walkable floor straight down from the volume's top, at most this far under the volume's bottom (a top inside rock retries from the centre, then the bottom). `0`: the 4 m search alone, as rc138. About one dungeon volume in six floats 4-11 m over its floor; those never spawned (45 of 257 dungeon volumes, 118 bodies, before this RC).

Exporter change (hlassets, all builds): a separate world's or castle region's detail tier now takes the landscape of every sublevel that has one, not only the first (`terrain::export_levels`; `SUBLEVEL_TERRAIN_VERSION` 3). Sanctum_Dungeon_Cavern2 held 371 landscape components in 7 sublevels and exported 44, so most of its cave floor had no collision (and no terrain drawn). Components on a different grid size than the first landscape's stay out (`skipped_other_grid` in terrain.json: Sanctum 15, Hogwarts_Dungeon_02 79). Only v2 tiers missing components are rebuilt (Sanctum, Cairn_Dungeon_3/8, Castle_Dungeon_10/19, GobMine_Dungeon_07, Hogwarts_Dungeon_02 among the dungeons); single-landscape tiers are kept. No environment escape (the exporter's output is the tier cache).

Notes: `scratch\notes\rc139-ground-protocol.md`.

## rc146 streamed-level placement (2026-11-22, hlassets exporter, protocol unchanged, no store migration)
| Variable | Default | Effect |
|---|---|---|
| `OPENHL_DUNGEON_ROOT_PLACEMENT` | on | A separate world whose root streams one of its own levels with a `LevelTransform` that moves it has every level placed by its root, as HL does (tier render, collision, objects, PlayerStarts and spawn volumes together). Only two worlds have one: Hogsmeade_Dungeon_02 (`Sub_Hogsmeade_Dungeon_02_CaveRender`, turned 180 degrees onto the dungeon) and Hogwarts_Dungeon_02 (`_Tech`, `_Render1-3`, `_Lighting`, `_AlwaysLoadedLighting`, `_FX`, moved 114 m onto the `_Transition` door and HL's own probe lighting). Worlds with shared levels (the Pensieve tombs) are placed by `OPENHL_DUNGEON_SHARED_LEVELS` as before. `0`: those two worlds unplaced, as rc145. Their index and `dungeon/detail` tier rebuild on a flip (`hl.root_placed`, tier report `root_placed`); the spawn-volume sweep (cache v5) needs `openhl assets encounters --force` after one. |

Notes: `scratch\notes\rc146-levels-protocol.md`.

## rc144 Pensieve tomb boss arenas (2026-11-22, hlassets exporter + server, protocol unchanged, no store migration)
| Variable | Default | Effect |
|---|---|---|
| `OPENHL_DUNGEON_SHARED_LEVELS` | on | A separate world also takes the levels its root keeps always loaded from a sibling folder of its family, and its levels are placed by the root (HL's `LevelTransform`). Only the two Pensieve tombs have such levels: both stream `Sanctum_Dungeon/Maps/Pensieve_Boss_Room` (the Tomb Protector boss arena), and Pensieve_Tomb_2's `_Tech` level moves 1.1 km onto the tomb. `0`: as rc143 (no arena, no boss spawn). Their world index rebuilds on a flip; the spawn-volume sweep (cache v4) needs `openhl assets encounters --force` after one. |

Server data change (no escape, like rc143's GobMine_Dungeon_07): both tombs join `dungeons::START_ARRIVAL`, so a player arrives at HL's `_Tech` PlayerStart, not at the origin, which now lies under the arena's floor; a PlayerStart at the origin (Pensieve_Tomb_1's `_LightBlockers` one) is passed over in those worlds. Pensieve_Tomb_2 arrived at its PlayerStart before too; Pensieve_Tomb_1 arrived on a lone tile at the origin.

Notes: `scratch\notes\rc144-boss-protocol.md`.

## rc140 gold defaults (2026-11-22, server only, protocol unchanged, no store migration)
No new property or environment variable. Two defaults change: `quests.repeat_gold_scale` 0.6 (was 1) and
`dungeon.gold_daily_max` 20 (was 40). Set the old value in `server.toml` to restore either. `economy.buyback_daily` /
`_max` (60 / 100) and `shops.recipe_year_gate` (false) are unchanged: with them at rc136's values the econ gates fail. Notes: `scratch\notes\rc140-gold-defaults-protocol.md`.

## rc144 Year 5-7 quests (2026-11-22, server only, protocol unchanged, no store migration)
No new property. Nine one-time quests for Years 5-7 (`quests::content::later_years`); the "Enter a dungeon" objective
can name one dungeon world. Notes: `scratch\notes\rc144-years-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_LATER_YEARS` | server | on | `0`: no Year 5-7 quests (rc143). | `crates/server/src/quests/content.rs` (`later_years`) |
| `OPENHL_GUIDE_NEW_YEAR` | server | on | `0`: "What next?" offers the first quest waiting to be accepted by id (rc143). On, the highest-Year one. | `crates/server/src/quests/guide.rs` (`suggest`) |

## rc146 Year 5-7 quests played (2026-11-22, server only, protocol unchanged, no store migration)
No new property. A quest that names a dungeon ("Enter ...", then kills or a chest "in the mine", "its guardians",
"its chest") counts those steps only while the student is in that dungeon. Notes: `scratch\notes\rc146-quests-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_NAMED_DUNGEON_STEPS` | server | on | `0`: once the named dungeon was entered, its kill and chest steps count in any dungeon (rc145). | `crates/server/src/quests/model.rs` (`Book::apply`) |

## rc147 dungeon swap reads the right world's files (2026-11-22, client only, protocol unchanged, no store migration, no export change)
No new property and no cache rebuild. A tier still loading when the client swaps to or from a dungeon materialises from,
and reads its meshes from, the world that holds it; `hl://` paths always resolve against the Overland world they were cut
from. Before, the reader followed the dungeon as soon as `enter_dungeon` returned, so Overland proxy tiers finishing during
the swap asked the dungeon's pool for their meshes (`unknown mesh key`, 48 `Path not found: meshes/SM_SUB_ViaductCourtyard_EXT_LOD1_Baked_*`
lines entering Hogsmeade_Dungeon_02; `SM_HN_BB_Feature_BridgeHouse_LOD1_Baked_0` entering Pensieve_Tomb_2). Notes: `scratch\notes\rc147-proxy-protocol.md`.

| Variable | Side | Default | Off | Where |
|---|---|---|---|---|
| `OPENHL_DIRECT_FOLLOW_ACTIVE` | client | off | `1`: `hl://` reads, tier materialisation and mesh regeneration follow the active world (rc146). | `crates/client/src/world/direct.rs` (`world_of`, `source_world`) |

## rc147 two students at one beast den (2026-11-22, server only, protocol unchanged, no store migration)
No new property. A capture's start and hold are guarded so a contested den never loses its beast for nothing. Notes: `scratch\notes\rc147-dens-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_CAPTURE_GUARDS` | server | on | `0`: as rc146: a student may hold several beasts at once, a collection that is full (Room open) is found only when the Nab-Sack's time is up (the beast is gone for everyone and the den refills), a den culls a beast mid-capture with no answer to the capturer, and a capturer taken out of the Overland keeps holding it. | `crates/server/src/beasts.rs` (`guards`, `start_refusal`, `den_culls`, `captures`) |

## rc147 loot names HL's items (2026-11-22, server only, protocol unchanged, no store migration)
No new property. A chest roll's `ITEM_<name>` entry grants the item HL's container holds (`ITEM_Invisibility` ->
`InvisibilityPotion`, `ITEM_EdurusPotion` -> `Edurus`, `ITEM_Mandrake` -> `Mandrake_Byproduct`), and an id spelt in another
case grants HL's spelling (`Venomoustentacula_Seed` -> `VenomousTentacula_Seed`). Before, those stacks matched no recipe,
shop, order or project. Overland chests, the house chest, Flying Keys and dungeon pools. Notes: `scratch\notes\rc147-econ-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_LOOT_HL_ITEM_IDS` | server | on | `0`: the roll's own names (rc146). | `crates/server/src/inventory.rs` (`roll_loot`, `hl_item_id`) |

## rc147 dead ends closed (2026-11-22, server only, protocol unchanged, no store migration)
One default changes: `quests.happening_goal_daily_max` 2 (was 0 = no cap): a character is paid galleons for at most two
happening goals a UTC day (house points still pay). Coordinator's choice under "gold somewhat hard", not an owner ruling;
`[properties.quests] happening_goal_daily_max = 0` in `server.toml` restores it. Notes: `scratch\notes\rc147-econ-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_TRAIT_RECIPES_LOOM_GATE` | server | on | `0`: dungeon caches roll HL's trait recipes (`RECIPE_GearTrait`) even while the Loom can't weave them (`loom.require_room` true and the Room closed) (rc146). On, those rolls land on the cache's other entries; gold and the number of rolls are unchanged. | `crates/server/src/dungeon_loot.rs` (`trait_recipes_roll`, `roll`) |
| `OPENHL_DECOR_RECIPES_ROOM_GATE` | server | on | `0`: shops list HL's decor recipes (`Recipe_Transfig`, Thomas Brown's 18) while the Room's decor is unavailable (rc146). | `crates/server/src/inventory.rs` (`closed_decor_recipe`) |
| `OPENHL_LOOT_DROP_UNKNOWN` | server | on | `0`: a rolled id HL doesn't define (`Back_Aesthetic_01_Common`, `SingleKnut`) lands in the bag as before (rc146). On, the roll leaves it out (one debug line per id). | `crates/server/src/inventory.rs` (`roll_loot`, `hl_defines`) |
| `OPENHL_SPAWN_WALK` | server | on | `0`: as rc146: a `/spawn` group beside a player goes to the point ahead snapped from 5 m above it (in a mine tunnel the tunnel's roof or a ledge; over a hole nothing, and the group falls through). On: it walks out from the player's feet over walkable floor and stops before a hole, a drop or a wall. | `crates/server/src/enemies.rs` (`walk_out`, `commands_in`) |

## rc148 a new student's first hours (2026-11-22, server only, protocol unchanged, no store migration)
No new property, no gold amount changed. A Year 1-2 on a school day was sent to Hogsmeade by the starter chain (its own
journal says "weekends only") and the fight, the dungeon and the keys waited behind it until Saturday (about 3.7 real hours
from the default Monday start). Notes: `scratch\notes\rc148-newplayer-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_STARTER_FIGHT_FIRST` | server | on | `0`: "Wand at the Ready" opens only after "A Trip to Hogsmeade" (rc147). On, it opens after "The Floo Network", beside the village trip. | `crates/server/src/quests/content.rs` (`starter_fight_first`, `starter`) |
| `OPENHL_GUIDE_HOGSMEADE_PERMISSION` | server | on | `0`: the guide points at Hogsmeade whatever the student's permission (rc147). On, a Hogsmeade step without permission (Years 1-2 on a school day, curfew, a detention, a suspension) shows the reason and no waypoint, and the tracker follows another starter step the student can do. | `crates/server/src/quests/guide.rs` (`blocked`, `tracked_quest`), `quests/mod.rs` (`track_of`) |
| `OPENHL_GUIDE_DORMANT_FOES` | server | on | `0`: a "Defeat" step has no waypoint until an enemy of its family is awake (rc147); the Overland's groups sleep until a player comes within their wake range, so a new student's "Wand at the Ready" said "(no waypoint)". On, it points at a sleeping group of the family that isn't cleared: of those up to 300 m further than the nearest, the one with the least health (its members' most bodies x HL's `NPCLevelScaling` health; HL's `Level` is 1 for them all) (never for a dungeon step; awake bodies first; world bosses' lairs left out). | `crates/server/src/quests/guide.rs` (`dormant_foes`, `waypoint`), `quests/mod.rs` (`GuideRes::world`), `crates/server/src/enemies.rs` (`Enemies::overland_groups`) |

## rc148 a shop with nothing for sale (2026-11-23, server + client, protocol unchanged, no store migration)
No new property. A shop left with nothing for sale (Tomes and Scrolls while the Room's decor is off: its HL stock is
only the 18 decor recipes rc147 took off the shelf) is left out of the vendor list. Talking to its keeper then delivers
his commission (the shop window's C key, `/deliver`, with its existing replies) instead of opening a window with an
empty Buy tab. Stock back (decor on), he is listed and his shop opens as before. Notes: `scratch\notes\rc148-live-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_EMPTY_SHOP_UNLISTED` | server | on | `0`: as rc147: the shop stays in the vendor list, and talking to Thomas Brown opens his shop window with nothing to buy. | `crates/server/src/inventory.rs` (`VendorCatalogRes::list`, `empty_shop_unlisted`); `crates/client/src/hlui/vendor.rs` (`talk_route`) |

## rc149 a new student's guide (2026-11-23, server only, protocol unchanged, no store migration)
No new property, no gold amount, cap, price or reward changed. The rest of rc148's audit of a new Year 1's first two hours:
the tracker taken by a quest that can't be done yet, a dungeon's chest step pointing at another dungeon, no key waypoint,
spell steps before the spell, no word of catch-up lessons, the castle errands crowded out, and beasts, growing and the
Exchange never met. Notes: `scratch\notes\rc149-guide-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_GUIDE_ACCEPT_WAITS` | server | on | `0`: accepting a quest always makes it the tracked one (rc148: Exam Season, accepted, left the tracker on "Pass your end-of-year exam" with no waypoint). On, it takes the tracker only when its step can be done now; tracking it by hand still does. | `crates/server/src/quests/mod.rs` (`accept_waits`, `takes_tracker`, `act`, `send_syncs`) |
| `OPENHL_GUIDE_DUNGEON_CHEST` | server | on | `0`: inside a dungeon a chest step points at the nearest dungeon entrance in the Overland (rc148: 1,187 m off, another dungeon). On, at the nearest chest of that dungeon the student can still open this cycle (no padlock, not a cache taken, not a boss cache while its guardian lives), else no waypoint. | `crates/server/src/quests/guide.rs` (`dungeon_chests`, `waypoint`), `quests/mod.rs` (`GuideRes::dungeon_chests`), `crates/server/src/dungeon_world.rs` (`DungeonWorlds::open_chests`) |
| `OPENHL_GUIDE_KEY_WAYPOINT` | server | on | `0`: "Catch a Daedalian Key" has no waypoint (rc148). On, it points at the nearest placed key the student hasn't caught, where it waits. | `crates/server/src/quests/guide.rs` (`key_waypoint`, `waypoint`), `crates/server/src/flykeys.rs` (`FlyingKeys::waiting`) |
| `OPENHL_GUIDE_SPELL_CLASS` | server | on | `0`: a step needing a spell not yet learned reads as if it could be done (rc148). On, its row says where the spell is taught (`taught in Defence (DADA)`) and points at today's class of it; the tracker follows another step unless the student tracks it. Learned, a spell to cast on enemies points at a fight, as a "Defeat" step does (rc148: "Levitate 3 enemies with Levioso" had no waypoint). | `crates/server/src/quests/guide.rs` (`blocked`, `unlearned`, `step_at`) |
| `OPENHL_GUIDE_CATCHUP` | server | on | `0`: no catch-up line (rc148: the first spells came at 46 min, through a catch-up the guide never named). On, when no class of the subject teaching the Year's first unlearned spells starts within 90 game minutes, "What next?" offers its catch-up lesson (before the class line while the student knows no spell but Basic Cast, else after it), while catch-ups are left today. | `crates/server/src/quests/guide.rs` (`catchup_line`), `crates/server/src/school/lessons.rs` (`Lessons::catchups_had`) |
| `OPENHL_GUIDE_ERRANDS_FIRST` | server | on | `0`: "What next?" lists quests by kind (starters, assignments, dailies, errands; rc148: Halls and Towers never reached the rows). On, the first quest of each kind before the second of any, errands before the day's tasks, steps that must wait last. | `crates/server/src/quests/guide.rs` (`errands_first`, `errand_rank`, `suggest`) |
| `OPENHL_GUIDE_FIRST_STEPS` | server | on | `0`: no first steps (rc148). On, once the starter chain has nothing left to do now, "What next?" offers one first step at a time (10 real minutes each) into a system the student hasn't tried and can use now: a beast to rescue at the nearest den out now, a carried seed to plant (none carried: the cheapest seed the shops send by owl that the purse covers), the most valuable goods carried (ingredients, by-products, potions, seeds) to sell on the Exchange by owl. | `crates/server/src/quests/econ_hints.rs` (`FirstSteps`, `first_steps`, `FirstWorld::facts`, `gather`), `quests/guide.rs` (`starters_settled`, `suggest`), `quests/model.rs` (`Ev::Trade`), `crates/server/src/economy/exchange.rs` (`handle_requests`) |
| `OPENHL_GUIDE_QUIET_FOES` | server | on | `0`: a sleeping fight is weighed by its own group's health (rc148: 5 hp spider babies, with a 110 hp Woodlouse Tank 15 m away that woke too). On, by every group that wakes when the student stands at it. | `crates/server/src/quests/guide.rs` (`quiet_foes`, `woken_health`, `waypoint`), `crates/server/src/enemies.rs` (`Enemies::overland_groups`) |

## rc149 leaving a dungeon, unwearable gear, the loot toast (2026-11-23, server + client, protocol unchanged, no store migration)
No new property, no gold, price or reward amount changed. rc148's bot that "fell through the castle floor" after leaving
OneEyedWitch_Dungeon never left it: its way out was refused (out of reach of the exit), and the console `/tp`s that followed
used the Overland's coordinates in the dungeon's own frame, where the body dropped 85 m onto a ledge under the Great Hall's
coordinates, was saved there and relogged there. HL's `Back/Head/Neck_Generic_01` are slot placeholders (no `GearItems`
row): nothing to wear, and an equip of one got no reply. Notes: `scratch\notes\rc149-exit-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_TP_LEAVES_DUNGEON` | server | on | `0`: a console `/tp <name> x y z` / `start` / `<player>` keeps a player inside a dungeon in that dungeon's frame, whatever world the spot belongs to (rc148). On, coordinates and `start` are the Overland's: a player inside a dungeon is taken out by the ordinary way out and placed on the ground there; `/tp` to a player in another dungeon is refused with the `/dungeon send` line; `/list` names the dungeon a player is in. | `crates/server/src/dungeons.rs` (`tp_route`, `ConsoleLeaves`, `console_leaves`), `crates/server/src/main.rs` (`console`) |
| `OPENHL_DUNGEON_RESUME_FLOOR` | server | on | `0`: an arrival at a saved dungeon spot (a relog, `/dungeon send ... x y z`) with no floor near it is released there, and a fall rescue with no footing in a dungeon goes to its raw origin (rc148). On, both go to the dungeon's arrival spot. | `crates/server/src/dungeons.rs` (`no_floor_back`, `arrival_of`, `advance`), `crates/server/src/transit.rs` (`world_fallback`) |
| `OPENHL_DUNGEON_LANDING_JUMP` | server | on | `0`: a jump in the 2 s an arrival settles (a console `/tp` inside, a rescue) still records where it ends as the instance's landing, and the exit stand-in (dungeons without a door object, OneEyedWitch_Dungeon among them) follows it there for the rest of the run, so every way out says "not near the way out" (rc148). On, such a jump cancels the record and the next ordinary arrival sets it. | `crates/server/src/dungeons.rs` (`record_landing`) |
| `OPENHL_SAVE_FOOTING_WORLD` | server | on | `0`: a save writes the fall guard's last safe footing whatever world it was recorded in (rc148; a save in the frame of a world change could write a dungeon's footing as an Overland spot). On, a footing from another world is ignored. | `crates/server/src/persist.rs` (`state_of`), `crates/server/src/transit.rs` (`fall_guard`) |
| `OPENHL_LOOT_DROP_GEAR_PLACEHOLDERS` | server | on | `0`: HL's gear slot placeholders (`GearStated` with no `GearItems` row: `Back/Head/Neck/Jewelry/Outfit_Generic_01`) land in the bag as before (rc148). On, the roll leaves them out. Every refused equip is now answered (`UseResult`, "can't be worn" / "not carried"), with or without this. | `crates/server/src/inventory.rs` (`roll_loot`, `hl_gear_placeholder`, `equip_refusal`, `handle_equip`) |
| `OPENHL_CHEST_COIN_REAL_IDS` | server | on | `0`: an Overland chest is told from other claims by having no colon in its id, which no real chest satisfies (`<level>:<actor>`), so `economy.chest_coin_per_account` never applied and every character of an account was paid the chest's coin (rc149). On, a claim whose namespace before the colon has an uppercase letter is an Overland chest and its coin is paid once per account. | `crates/server/src/economy/ledger.rs` (`is_overland_chest`), `crates/server/src/inventory.rs` (`grant_chest_loot`) |

## rc150 a dungeon arrival rescued every 2 seconds (2026-11-23, server only, protocol unchanged, no store migration)
No new property, no reward or price changed. Cav_Dungeon_06's arrivals were rescued by the fall guard every 2 s ("inside
solid geometry", then "rescue loop"), released 0.13 m from where each rescue began: the origin's "open floor" was a pocket
under a leaning rock (`SM_CavernDun_Rock_LG_BHISMA2`), clear with the feet on the floor, but the floating body rides the
rock 0.13 m up under its sensor disc, where the standing capsule is inside it; the release's clearance tested the
capsule at the floor only. Notes: `scratch\notes\rc150-rescue-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_STANDING_REST` | server | on | `0`: a placement's room to stand is the capsule at the given feet only (rc149). On, it is also tested where the floating body really rests (the highest surface under the controller's sensor disc within the 0.45 m step window), the fall guard's own measure: `transit::footing_ok`, the release's clearance (`worldcol::clear_feet`), the rescue's nearest footing, and the dungeon arrival rule all use `worldcol::standing_blocked*`. | `crates/shared/src/worldcol.rs` (`standing_blocked_by`, `standing_blocked`, `standing_blocked_in`), `crates/server/src/transit.rs` (`footing_ok`, `nearest_footing`) |
| `OPENHL_ARRIVAL_STANDING` | server | on | `0`: a dungeon's arrival candidates (the origin, HL's PlayerStarts, the furniture) need only a floor (rc149). On, a candidate must also have room to stand there or on 6 of 8 sides 1 m out (`usable`): an origin that has neither is passed over for a PlayerStart / furniture spot that does (Cav_Dungeon_06 now arrives beside its entrance at (62.3, 8.1, 22.9)). | `crates/server/src/dungeons.rs` (`arrival_for`, `beside_objects`, `roomy`, `usable`, `room_ring`) |
| `OPENHL_ARRIVAL_QUIET` | server | on | `0`: an arrival inside an enemy group's wake radius stays there (rc149). On, it gives way to HL's first usable PlayerStart outside every group's radius, when there is one (Castle_Dungeon_10, HM_ExtortionistHideout_Dungeon). | `crates/server/src/dungeons.rs` (`quiet_arrival`, `poll_instance_builds`), `crates/server/src/enemies.rs` (`Enemies::wake_spheres`) |
| `OPENHL_RESCUE_AWAY` | server | on | `0`: a rescue may land within 1 m of where the body was rescued from (rc149: the loop). On, the fall guard's target and the release's landing both go to the nearest real footing outside that circle (a WARN when there is none within 4 m). | `crates/server/src/transit.rs` (`RescuedFrom`, `away_from_rescue`, `fall_guard`, `release_held`) |

## rc150 the resource loop with two players (2026-11-23, server only, protocol unchanged, no store migration)
No new property, no gold, price, cap or reward changed. Two headless students played find, grow, brew, trade (Exchange and
the trade window), deliver and use on loopback. Brood and Peck's market-event order (Full Moon, Mooncalf by-products) came
with no waypoint: its shop place `HM_BroodandPeck` is not one of HL's `Locations` (HL's is `HM_BeastShop`), so the closed-shop
rule never found its door either. The board and Gringotts' letters named potions by their split ids ("A M Fill Potion",
"Auto Damage Potion"). Notes: `scratch\notes\rc150-loop-protocol.md`.
Follow-up (more demand for grown and brewed goods): two property defaults gain an entry, `economy.commissions_room_closed`
(J. Pippin's Wiggenweld) and `school.projects` (Dittany 200 for the Potions Classroom), and the Post Office takes Exchange owl
orders; no gold amount, price or fee changed. Notes: `scratch\notes\rc150-demand-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_BEAST_SHOP_PLACE` | server | on | `0`: Brood and Peck's commissions stand at `HM_BroodandPeck` (rc149): no waypoint, and a delivery at its door while Leona Peck is away is told "Nothing you carry is wanted" instead of the closed-shop line. On, they stand at HL's `HM_BeastShop`. | `crates/server/src/quests/commissions.rs` (`shop`, `beast_shop_place`) |
| `OPENHL_POTION_LABELS` | server | on | `0`: a brewed potion is named by its split HL id ("A M Fill Potion", "Auto Damage Potion") on the commission board, in its delivery lines and in Gringotts' letters (rc149). On, by the potion's own name ("Focus Potion", "Thunderbrew", "Exceptional Maxima Potion"); by-products and other items are unchanged. | `crates/server/src/quests/model.rs` (`item_label`, `potion_labels`) |
| `OPENHL_BOARD_WIGGENWELD` | server | on | `0`: the Room-closed (launch) board without J. Pippin's Wiggenweld order (rc149). On, `economy.commissions_room_closed`'s default also holds `PercivalPippin:WoundCleaning:10`, inside the same daily budget (no history: 0.5 x 20 g x 1.2 = 12 g a bottle; the 5 g buy-back otherwise). The escape applies only while that property is at its default. The Room-open board (`economy.commissions`) is unchanged: with it there, `sim_e`'s 20 bots fill it and their gold rises past week 1 (571 g a bot at week 4 against 567 g). | `crates/server/src/quests/commissions.rs` (`board_spec`, `board_with_wiggenweld`) |
| `OPENHL_PROJECT_DITTANY` | server | on | `0`: "Restock the Potions Classroom" takes no grown good (rc149). On, `school.projects`' default also asks it for Dittany 200 (Dittany_Byproduct; 5 a house point, so 40 points), only while that property is at its default. Saved progress loads as it was: a house that finished keeps its title, one that had not now also needs the Dittany. | `crates/server/src/school/house.rs` (`project_for`, `projects_spec`) |
| `OPENHL_POST_OFFICE_ORDERS` | server | on | `0`: Exchange owl orders only from the Owlery; at the Hogsmeade Post Office "orders are placed at the Gringotts counter, or by owl from the Owlery" (rc149). On, `HM_PostOffice` / `HM_PostOffice_Vendor` (`owlpost.offices`, within `owlpost.range_m`) take them too, for the same `exchange.owl_order_fee` (2 g); the refusal names both. | `crates/server/src/economy/exchange.rs` (`post_office_orders`, `sends_orders`, `where_at_feet`, `handle_requests`) |

## rc151 rc150's changes seen live (2026-11-23, server only, protocol unchanged, no store migration)
No property, price or reward changed. On a `--no-plugins` server no text chat line was handled at all ("Unhandled messages
ChatSend"): the plugin host, which carries chat and the core's chat commands (`/stuck`, `/stall`, `/fund`, `/prefect`,
`/titles`, `/room release`), was never added, so a player's `/stuck` did nothing. Notes: `scratch\notes\rc151-live-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_NO_PLUGINS_CHAT` | server | on | `0`: `--no-plugins` adds no plugin host (rc150): chat, `/stuck` and the other chat commands go unhandled, and server.toml's `[permissions]` are not read. On, `--no-plugins` runs the host with no plugin runtime and nothing loaded from the plugin folder. | `crates/server/src/plugins/mod.rs` (`PluginsConfig::load`, `host_without_plugins`, `PluginsPlugin::build`), `crates/server/src/main.rs` |

## rc151 server memory (2026-11-23, server only, protocol unchanged, no store migration)
One new property, `dungeons.unload_clean_after_s` (120 s); no gold, price or reward changed. Each dungeon world a player
enters stays loaded until it has stood empty for `dungeons.unload_after_s` (900 s), and its static collision (the
trimeshes, 22-600 MB a world by the build's own estimate) is most of the 0.3-0.6 GB the server grew per world: a sweep
through many worlds within 15 minutes kept every one. And when a world did unload, the Windows process heap kept the freed
pages committed, so the process stayed near its high-water mark (about +1.4 GB over the start after 48 rebuilds). Now a
world with nothing to remember unloads after 120 s empty, and the heap gives its pages back after each unload. Notes:
`scratch
otes
c151-mem-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_UNLOAD_CLEAN` | server | on | `0`: every empty dungeon world waits `dungeons.unload_after_s` (900 s) before it unloads (rc150). On, one with nothing a rebuild would forget (`DWorld::cycle_dirty` false: no door open, brazier lit, puzzle solved, gate unlocked, chest looted or boss down this cycle) unloads after `dungeons.unload_clean_after_s` (120 s, never longer than `unload_after_s`); a dirty one waits for its empty reset (`dungeon.reset_secs`, 600 s), after which it is clean. The next entry rebuilds it: the same arrival spot and collision, with the build's usual 0.3-0.8 s server stall. | `crates/server/src/dungeons.rs` (`unload_idle`, `unload_wait`, `unload_clean_enabled`), `crates/server/src/dungeon_world.rs` (`cycle_dirty` now `pub(crate)`) |
| `OPENHL_HEAP_TRIM` | server | on | `0`: an unloaded world's freed memory stays committed in the heap (rc150: the process does not shrink). On, the frame after an unload the server hands free heap pages back to the OS (Windows `HeapSetInformation(HeapOptimizeResources)` + `HeapCompact` on the process heap; glibc `malloc_trim(0)`), 3-95 ms on the main thread measured, logged as `dungeons: heap trimmed`. | `crates/server/src/dungeons.rs` (`trim_heap`, `heap_trim_enabled`, `unload_idle`) |

## rc152 dungeon build stall (2026-11-23, server only, protocol unchanged, no store migration)
No property, price or reward changed. A dungeon world's collision was already built on a background thread, but its
3-20k static colliders were then spawned in one frame (and despawned in one frame when the world unloaded): every
build stalled the whole server for 0.3-1.0 s (`server stall:` WARN), so everyone hitched whenever anyone entered a
world that was not loaded. Now they go in (and out) a chunk a frame within a measured main-thread budget; the traveller
stays in their arrival hold until the last one is in. Notes: `scratch
otes
c152-stall-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_DUNGEON_PACED` | server | on | `0`: a built dungeon world's colliders are all spawned in the frame its build arrives, and an unloaded world's all despawned in one frame (rc151: the whole-server stall on every build). On, both run a chunk a frame, each cut off by the clock after 4 ms of main-thread time (one collider costs 2 µs to over 1 ms: avian computes a trimesh's mass properties as it goes in; the budget is shared by every world spawning at once); the world is ready, and its travellers released, after its last collider; an unloaded world keeps its layer bit until its last collider is gone, and a rebuild of the same world waits for that before spawning; the despawned colliders are freed on a thread (one big trimesh took up to 37 ms), and the heap trim (`OPENHL_HEAP_TRIM`, 0.3-88 ms on the main thread) runs on that thread after them; a world's puzzles, chests and movers are parsed from its `objects.json` on a thread and join the world the frame they arrive (GobMine_Dungeon_06: 70-103 ms on the main thread). Logged as `dungeon <key>: N colliders spawned over F frame(s)` and `dungeon <key>: collision despawned over T ms`. | `crates/server/src/dungeon_world.rs` (`load_worlds`), `crates/server/src/dungeons.rs` (`poll_instance_builds`, `pace_spawns`, `pace_despawns`, `run_paced`, `DungeonInstances::drain`, `unload_idle`, `paced_enabled`) |
| `OPENHL_DUNGEON_QUERY_MASK` | server | on | `0`: the fall guard, `/stuck` and the transit release's ground probe use the body's own collision filter only (rc151). A player who has never entered a dungeon keeps avian's default filter (every layer), so near the Overland origin, where every dungeon's local frame sits, its probes hit a dungeon world being built there: a player standing at the spawn was "rescued" out of a `DungeonCollider` while someone else entered Cav_Dungeon_06. On, an Overland body's probes skip every dungeon slot's layer bit. | `crates/server/src/dungeons.rs` (`query_mask`, `DUNGEON_BITS`), `crates/server/src/transit.rs` (`fall_guard`, the `/stuck` plan, `release_held`'s probe) |

## rc152 mid-year loop (2026-11-23, server only, protocol unchanged, no store migration)
No property, price, pay or cap changed. Played live with a Year 4 brewer and a Year 1 grower on a loopback server
(notes: `scratch
otes
c152-loop-protocol.md`).

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_COLLECT_NEARBY` | server | on | `0`: a collect works on the one cauldron asked; with none of the player's brews there it is refused "nothing brewing here" (rc151). Live: a Focus Potion brewed at the Potions Classroom's `BP_StationPotion1p2` was refused at the cauldron 1 m away (the classroom's cauldrons stand 1-2 m apart and the client asks the nearest). On, a cauldron holding none of the player's brews hands over the player's brew from another cauldron within reach (`REACH_M`): ready first, else "not ready yet (N s left)"; a cauldron holding the player's own brew still answers for itself first; only the player's own jobs are ever taken. | `crates/server/src/gathering.rs` (`act`, `GatherAction::Collect`, `collect_nearby`) |

## rc153 board demand (2026-11-23, server only, protocol unchanged, no store migration)
No property, price, pay, cap or budget changed. rc152 played days 20780 and 20781 and neither board asked for a potion
above Wiggenweld (notes: `scratch\notes\rc153-board-protocol.md`).

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_BOARD_BREW_DEMAND` | server | on | `0`: the board is fit from the front of the day's rotation and sized at the pay before the shop cap (rc152): on a small budget only its first few lines are posted, so an order for a potion above Wiggenweld (J. Pippin's Maxima 36 g, Focus 60 g a unit with no Exchange history) was on 10 of the 30 days from 20780 at a fresh server's 80 g, 16 of 30 at 159 g. On (29/30 and 30/30): a day whose board carries no order for a potion a Year 2-4 student brews (Edurus, Maxima, Focus: `practical::class_potion` of Years 2-4 less Year 1's) moves one of the board's such lines, in turn by the day, to the front of the board behind the market events' orders, keeps the brewed lines already posted (Wiggenweld on its days), sizes that board at the capped pay, and promises no more than the old board or than the events' orders, the potion and the kept brewed lines alone; the gathered-goods lines at the back give way. Same lines, units, pay and budget; a day that already asks for one is unchanged; market events still come first (Troll Season's 60 g Invisibility order leaves no room on an 80 g day). | `crates/server/src/quests/commissions.rs` (`plan`, `plan_with`, `plan_capped`, `mid_year_brew`, `brew_demand`, `post_today`) |

## rc153 arrival wait (2026-11-23, server only, protocol unchanged, no store migration)
No property, price or reward changed. A cold 23-dungeon sweep of rc152 held its traveller 1.9-11 s: on a home whose
cache lacked the world's tier, its export (1.3-8.3 s, HauntedShop_Dungeon_03 8.3 s) was most of it and starved the whole
server (10 `server stall` WARNs, 0.27-0.52 s); the rest was the paced collider spawn (0.2-2.5 s of wall time). Notes:
`scratch\notes\rc153-wait-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_DUNGEON_PREWARM` | server | on | `0`: a dungeon world's tier is exported by the first entry into it (rc152: the traveller waits for it). On, a background thread exports, at start-up, every dungeon world's tier the home's cache doesn't hold (open entrances first, sealed ones after; a home that holds them all just checks), one at a time, stepping aside while a traveller's own build runs; a traveller entering a world the prewarm is exporting waits for that export instead of starting a second one (one lock per world around opening it and exporting). Logged as `dungeons: prewarm <key>: tier exported in N ms` and `dungeons: prewarm done`. | `crates/server/src/dungeons.rs` (`prewarm`, `tier_lock`, `BUILDS_ACTIVE`, `start_build`), `crates/server/src/main.rs` (start-up) |
| `OPENHL_EXPORT_THREAD_CAP` | server | on | `0`: the tier exporter (rayon's global pool) uses every core (rc152). On, it gets a quarter of the cores, 2-8 (this PC: 7 of 28), unless the operator set `RAYON_NUM_THREADS`. With all cores busy the server's own frame and physics tasks were starved: every cold export stalled everyone 0.3-0.5 s; capped, none, and the exports took as long. Applies to every tier a fresh home materialises (Overland regions too). | `crates/server/src/main.rs` (`cap_export_threads`, `export_threads`) |
| `OPENHL_DUNGEON_FAST_INSERT` | server | on | `0`: dungeon colliders go in through avian's own insert from a `Transform`, and the server's collider-mass pass computes every new one again on the next fixed tick (rc152). On, each goes in by `Position` / `Rotation` with its mass properties worked out on the build thread (once per shared mesh): from a `Transform`, avian derived a `GlobalTransform` whose scale came back out of the rotated matrix as 1 +- 1e-7 and "rescaled" the shape to it (a rotated trimesh copied with a fresh BVH, a ball turned into a hull) until the first physics step put the unit shape back. Same mass properties, density, unit scale and no `Sensor` bit for bit, the same pose (`Transform` within 1e-7 rad), on every collider of 8 real worlds (`arrival_wait_bench`); main-thread insert 3-9x cheaper (Cav_Dungeon_06: 821 -> 94 ms for 10,417 colliders, the first physics step after it 251 -> 8 ms). | `crates/server/src/dungeons.rs` (`spawn_collider`, `premass`, `fast_insert_enabled`), `crates/server/src/main.rs` (`update_non_world_collider_mass`) |
| `OPENHL_DUNGEON_PACE_ADAPT` | server | on | `0`: spawns get 4 ms a frame (rc152). On, a frame's spawn budget is its headroom under one 60 Hz fixed tick (16.7 ms less 2 ms of slack, less the rest of the last two frames' work, less the despawns' 4 ms while a world drains), never under 4 ms: no frame grows past a tick, so the fixed loop never catches up and nobody's simulation slows. | `crates/server/src/dungeons.rs` (`spawn_budget_ms`, `FrameClock`, `frame_start`, `frame_end`, `pace_spawns`) |
| `OPENHL_DUNGEON_PACE_SOLO` | server | on | `0`: the headroom budget only. On (with `OPENHL_DUNGEON_PACE_ADAPT`), while every player on the server is in a dungeon hold (behind the loading curtain) spawns get 24 ms a frame: nobody is playing to notice a longer frame. | `crates/server/src/dungeons.rs` (`spawn_budget_ms`, `SOLO_BUDGET_MS`, `poll_instance_builds`) |

## rc154 the board order played by two students (2026-11-24, server only, protocol unchanged, no store migration)
No property, price, pay, cap, budget, licence, tax or reward changed. A Year 1 grower and a Year 4 brewer played rc153's
board order live on a loopback server (notes: `scratch
otes
c154-trade-protocol.md`).

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_COMMISSION_WHOLE_UNIT` | server | on | `0`: a delivery waits until the hour's opened slices of the day's budget and of the account's paced cap (`economy.commission_tranches` 24, `economy.account_pace_floor` 0.25) each cover a unit's whole pay (rc153): on a fresh server's 80 g board (account cap 60 g) the one-bottle Maxima order (36 g) could not be delivered before 14:00 UTC and Focus (60 g) before 23:00 UTC, while the refusal named the next hour ("J. Pippin's Potions wants the rest after 07:00 UTC"). On, a unit dearer than one slice (of the budget, of the account's cap) is taken whole once anything of that slice is open, so an account runs at most one such unit ahead of its pace; cheaper units keep the hourly trickle; the day's budget, the account's daily cap and the order's own slices still hold. | `crates/server/src/quests/commissions.rs` (`units_to_take_at`, `units_to_take_paced`, `whole_unit_pace`) |
| `OPENHL_GUIDE_POTION_ORDERS` | server | on | `0`: the guide names a commission only to a student carrying what it asks for (rc153): live, the Year 4 brewer was never told of J. Pippin's Maxima order and the Year 1 gatherer carrying its Leech Juice was sent to the house chest with it. On, when no carried good fills an order, a student who knows the recipe of an open potion order is told "J. Pippin's Potions wants Maxima Potion" / "Brew it from Leech Juice, Spider Fang, then press C at the counter" (waypoint: the shop), and else a student carrying one of its ingredients "Sell your Leech Juice on the Gringotts Exchange" / "J. Pippin's Potions wants Maxima Potion, brewed from it" (waypoint: the nearest post office, else the Owlery). At most one line of each, the brew first, before the house project's. | `crates/server/src/quests/econ_hints.rs` (`hints`, `gather`, `Facts::potion_orders`, `potion_order_hints`) |

## rc154 dungeon stall and build wait with a client on the same PC (2026-11-24, server + shared, protocol unchanged, no store migration)
No property changed. With a windowed client on the server's PC, the client's first load of a dungeon (7-10 s of parsing,
every core busy) left the server with no CPU for 0.2-0.6 s (`server stall` WARNs 8-15 s after an arrival) and made its
one-thread collider build wait on file reads (holds up to 7.1 s). Notes: `scratch\notes\rc154-stall-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_SERVER_QOS` | server | on | `0`: Windows' default scheduling (rc153): with a windowed client loading a dungeon, the server's threads were preempted for 0.2-0.6 s (process CPU 0-141 ms over 194-611 ms frames, machine 95-100 % busy; 7 WARNs in 3 windowed runs) and its build thread ran on E-cores (60 of 64 samples; on: 2 of 96). On: the process opts out of power throttling (high QoS: P-cores on a hybrid CPU) and the frame's threads (the main thread, Bevy's compute pool: systems and physics) run one step above normal; IO, async, export, build and free threads keep normal priority. 4 windowed runs on: 0 WARNs, no frame over 100 ms during the loads. A no-op off Windows. | `crates/server/src/main.rs` (`server_qos_enabled`, `qos`, `raise_server_qos`, `task_pools`) |
| `OPENHL_DUNGEON_BUILD_THREADS` | server | 8 | `1`: a traveller's build reads its world's meshes one file at a time (rc153). With the client loading the same dungeon a read took ~20 ms (2.0-4.1 s for 4-12 MB, holds 2.2-4.4 s). `<n>` (2-16): the new meshes' sidecars, glbs and trimeshes are read and built on `n` threads before the ordered pass, which makes the same colliders in the same order with the same stats and warnings (`parallel_mesh_reads_build_the_same_tier`); measured 4 threads 2.5-3.5x, 16 threads 8.6x less wall time on the reads. | `crates/server/src/dungeons.rs` (`build_threads`, `start_build`), `crates/shared/src/worldcol.rs` (`build_tier_colliders_par`, `prebuild_all`) |
| `OPENHL_STALL_PROBE` | server | off | Diagnostic only. `1`: a frame over `OPENHL_STALL_PROBE_MS` (default 100) logs `stall probe:` with each schedule's wall time (fixed schedules summed over its ticks), the main thread's and the process's CPU in that frame, the machine's busy share and the page faults; each dungeon build logs its thread's CPU per phase, the processors it ran on and its file-read time. | `crates/server/src/stallprobe.rs`, `crates/server/src/dungeons.rs` (`start_build`) |

## rc155 the server loop polished (2026-11-24, server only, protocol unchanged, no store migration)
No property, price, pay, cap, budget, licence, fee, tax or reward changed. Notes: `scratch/notes/rc155-polish-protocol.md`.
Log and audit-text corrections without an escape: the loot hook's line ("N enemy drop(s) since start", not "waiting for a
consumer"), and a withheld once-per-account chest coin's audit row ("0 g (withheld: 1 g paid to this account before)", not
"1 g").

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_GUIDE_FRESH` | server | on | `0`: the guide's economy lines are rebuilt every `quests.suggest_every_s` (5 s) from owl counts taken every 30 s (rc154): live, "1 owl is waiting at the Post Office" stayed up to 30 s after `/owl collect all` and "Collect your potions" ~2 s after the collect. On, a character's owls are recounted as soon as their post box changes (a collect, a list, a send), and a player's economy lines are rebuilt, and the guide re-sent, in the frame their finished jobs, bag, purse or owl count change. | `crates/server/src/quests/econ_hints.rs` (`fresh_guide`, `count_owls`, `stamp`, `gather`) |
| `OPENHL_REPORT_START_APART` | server | on | `0`: `/economy report` counts the starting purses (`start` rows) as gold created (rc154: a fresh Year 1 read "created/h 150", the 150 g purse alone). On, they are left out of the created total, the created/destroyed ratio and each Year's created/h, and shown on their own line ("starting purses N g (not counted as created)"); the kinds table still lists `start`. | `crates/server/src/economy/report.rs` (`start_apart`, `render`), `crates/server/src/store/economy.rs` (`report`, `YearRow::start`) |
| `OPENHL_COMMISSION_DELIVER_TO` | server | on | `0`: a delivery advances every open journal entry for the same item (rc154): live, 1 Moonstone delivered to Tomes and Scrolls also completed Lodgok's Goblin Unrest Moonstone order in the journal (no gold paid), and the real delivery to Lodgok later advanced nothing. On, a commission's objective counts only deliveries to its own order (`Matcher::Deliver::commission`, `Ev::Deliver::commission`). | `crates/server/src/quests/commissions.rs` (`deliver_to_order`, `def_of`, `deliver_requests`), `crates/server/src/quests/model.rs` (`Matcher::hits`) |
| `OPENHL_POP_OVERLAND_EYES` | server | on | `0`: every placed player pulls the castle's and village's NPCs and crowds in around their position, whatever world they are in (rc154): live, a traveller arriving in DADA_Forgotten_Dungeon (dungeon-local feet at the DADA tower) embodied ~25 castle NPCs in one `Update` frame of 200 ms (stall probe: process CPU 188 ms, the `npc ...: embodied` lines 13 ms apart), for nobody to see. On, only players in the Overland are eyes for `population::embody` and `population::crowd`. | `crates/server/src/population.rs` (`overland_eye`, `embody`, `crowd`) |
| `OPENHL_TEST_CLOCK_OFFSET_S` | server | unset (0) | Test only, for throwaway servers: `<s>` shifts the server's wall clock (`store::now`: the board's UTC day and hour, letters, the Exchange, audit rows) by that many seconds, so another day's board or a midnight roll-over can be played; a warning is logged. Never set on a real realm. | `crates/server/src/store/mod.rs` (`now`, `clock_offset`) |

## rc156 Overland streaming follows Overland bodies only (2026-11-24, server + shared, protocol unchanged, no store migration)
No property changed. A dungeon's local frame shares raw coordinates with the castle, and a player inside one still streamed
the Overland's collision around their dungeon-local feet (DADA_Forgotten_Dungeon: the DADA tower's 6 regions), its hold
waited for that ground, and stations, seats, doors, collectibles, water, staircases, wildlife, world events and the train
woke around it. Notes: `scratch\notes\rc156-stream-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_OVERLAND_EYES` | server | on | `0`: every body counts in the Overland wherever it is (rc155): a player in a dungeon keeps its `CollisionFocus` (6 castle regions loaded and 6 regions' seats scanned on a DADA_Forgotten_Dungeon arrival, the first one on a cold home holding the arrival 8.4 s for "hw_transfigurationcourtyard, hw_northhall, hw_cluster_d"), and dungeon bodies (players and enemies) wake Overland stations, seats, doors (and open them), collectibles, water volumes, staircases, wildlife herds, world events and the Hogwarts Express around their local coordinates. On, `dungeons::overland_focus` gives a player its own `CollisionFocus` only while it is in the Overland (ordered after `dungeons::advance` / `leave_on_respawn` and before `shared::worldcol::CollisionStreamSystems`, so a traveller coming back streams from its landing the frame its departure focus goes); a hold in a dungeon waits for its instance's colliders (`transit::hold_ground_ready`; a respawn / curfew escort out of a dungeon still waits for the Overland's ground); `/stuck`'s pocket test and dungeon enemy volumes stop reading Overland ground; the content systems take only Overland bodies as eyes. Regions an Overland player stands in stay loaded as before. | `crates/server/src/dungeons.rs` (`overland_eye`, `overland_focus`), `crates/server/src/transit.rs` (`overland_ground`, `hold_ground_ready`, `release_held`, `escalate_rescues`, `stuck_requests`), `crates/server/src/enemies.rs` (`streamed`), `stations.rs`, `seats.rs`, `doors.rs`, `collectibles.rs`, `spelldoors.rs`, `swim.rs`, `ambient.rs`, `wildlife.rs`, `worldevents.rs`, `train.rs`, `crates/shared/src/worldcol.rs` (`CollisionStreamSystems`) |

## rc157 the recommended pricing profile (2026-11-24, server only, protocol unchanged, no store migration)
Off by default: with neither switch set nothing changes (every economy gate sim and test as before). On, five
properties take the profile's values in the `server.toml` layer *under* the file, so any of them set in the file, on the
command line, by a plugin or at the console still wins, and each can be set back alone (`/prop set ...`). The server
prints the values it applied at start. Notes and measurements: `scratch/notes/rc157-profile-protocol.md`.

| Property | Off (default) | `recommended` |
|---|---|---|
| `exchange.owl_order_fee` | 2 g | 0 (an Exchange order placed from the Post Office or the Owlery) |
| `exchange.tax_min` (new) | 0 | 1 g least goblin tax on a sale worth 2 g or more (never more than half the sale) |
| `economy.commission_lift_margin` (new) | 0 (off) | 0.15: a losing brew order is lifted to one player-supplied input plus 15 %, never to the shops' input floors less 1 g nor past the potion's own shop cap (in practice Wiggenweld 12 -> 13 g) |
| `economy.buyback_daily` | 60 g | 40 g |
| `market.stall_min_year_market_day` (new) | 3 | 1: Years 1-2 may buy the stall licence on Market Day (the game Saturday) |

Measured and left out of the profile (each tips one gold gate sim; an owner may still set them alone):
`economy.commission_brew_min_units` (new, default 1; 2 = the board's Year 2-4 potion order holds two units when the
budget does, all for one account) and `shops.brew_cost_floor` (existing, false; true lets the lift raise Wiggenweld to 19 g).

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_ECON_PROFILE` | server | unset (no profile) | Not an escape: `recommended` turns the profile on (the same as `[properties] economy.profile = "recommended"`); unset, empty, `0` or `off` leaves it off whatever the file says; any other name refuses to start. Test only: with it set in a `cargo test` process the econ sims run with the profile (`OPENHL_ECON_PROFILE_LESS` / `OPENHL_ECON_PROFILE_PLUS=<keys>` drop profile values or add the extras). | `crates/server/src/economy/profile.rs` (`values`, `extras`, `requested`, `layer_entries`), `crates/server/src/props_cfg.rs` (`apply_server_toml`), `crates/server/src/economy/exchange.rs` (`sale_tax`, `Market::place`), `crates/server/src/quests/commissions.rs` (`lift_pay`, `lifter`, `plan_full`, `brew_floor`, `row_share`, `post_today`), `crates/server/src/worldloop/stalls.rs` (`licence_year`, `licence_check_on`) |

## rc158 who buys a brewer's potions (2026-11-24, server only, protocol unchanged, no store migration)
Default behaviour unchanged except one guide line. Notes and measurements: `scratch/notes/rc158-potions-protocol.md`.

| Property | Default | `recommended` profile |
|---|---|---|
| `dungeon.loot_buff_potions` (new, restart) | true: dungeon chests hold Maxima, Edurus and Focus (the T2-T5 pools since rc75; a T3 clear finds ~7 Maxima and ~7 Edurus, a T5 clear ~19 Maxima and ~8 Focus) | false: each of those entries holds the potion's HL ingredients instead (same weight, split evenly: Maxima -> Leech Juice, Spider Fang; Edurus -> Ashwinder Eggs, Wolf by-product; Focus -> Lacewing Flies, Fluxweed, Dugbog Pellet). Wiggenweld (HL's own `DUNG_General_Small`) and the cache's Felix Felicis stay. |

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_GUIDE_POTION_SELLERS` | server | on | `0`: no such line (rc157). On, a student who has defeated an enemy and carries no Wiggenweld (from Year 3 also no Maxima, then no Edurus) is told "A student sells Wiggenweld Potion for 15 g" / "On the Gringotts Exchange; the apothecary asks 20 g" (waypoint: the nearest post office, else the Owlery) when another account's sell order asks at most the cheapest stocked shop shelf's price now; one line, Wiggenweld first, after the commission lines. | `crates/server/src/quests/econ_hints.rs` (`potion_seller_hints`, `potion_offers`, `FIGHT_POTIONS`, `Facts::potion_offers`, `hints`, `gather`) |

## rc158 dungeon paths verified live (2026-11-25, server only, protocol unchanged, no store migration)
No property changed. Found by running rc156's untested paths live (two headless bots). Notes:
`scratch\notes\rc158-paths-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_OVERLAND_LAYERS` | server | on | `0`: a body spawned without collision layers keeps avian's default (memberships the Overland's bit, filters every layer). A player who had never been inside a dungeon (and every NPC) walked with every dungeon's colliders in its movement mask: Bea at the castle spawn was shoved 2.2 m and dropped 5 m onto Cairn_Dungeon_8's floor when another player's entry built it there, rubber-banded on her client (150 rollbacks / 5 s) for 2 minutes and was rescued by the fall guard when that dungeon unloaded. On, `dungeons::overland_layers` gives every newly added `Character` whose layers are avian's default (or none) `layer_of(OVERLAND_LAYER)`, what a body coming back from a dungeon already gets. | `crates/server/src/dungeons.rs` (`overland_layers`), `crates/server/src/main.rs` |
| `OPENHL_PLUGIN_TP_LEAVES_DUNGEON` | server | on | `0`: a plugin `host.teleport` of a player inside a dungeon always moves the body inside that dungeon's frame: to an Overland spot it held the player 20 s over nothing and put it back, while the plugin was told it worked. On, `dungeons::plugin_teleports` keeps the teleport inside the dungeon when the dungeon's own colliders have a floor at the spot, and otherwise takes the player out by the ordinary way out (`ConsoleLeaves`, as a console `/tp` since rc149). | `crates/server/src/dungeons.rs` (`PluginTeleports`, `plugin_teleports`), `crates/server/src/plugins/mod.rs` (`apply`, `teleport_body`), `crates/server/src/main.rs` |
| `OPENHL_TPNPC_LEAVES_DUNGEON` | server | on | `0`: `/tpnpc` of a player inside a dungeon moves the body inside its dungeon to the NPC's Overland coordinates (held 20 s, put back). On, the player is taken out by the way out to the spot 3 m from the NPC. | `crates/server/src/population.rs` (`commands_in`, `tpnpc_leaves_dungeon`) |
| `OPENHL_CURFEW_DOOR_TRIP` | server | on | `0`: a student held at a dungeon's door is judged by the Overland cell: a catch that finishes during the door hold takes the points, fine and detention and starts the escort, and the door trip then puts the student inside the dungeon. On, a `DungeonHold` (in or out) is outside the grounds for the curfew: no catch starts or finishes then. | `crates/server/src/school/curfew.rs` (`door_trip_outside`, `tick`) |

## rc159 Market Day economy (2026-11-25, server only, protocol unchanged, no store migration)
Defaults change only the Market Day toast text and the economy guide line (item 1) and the two curfew / jail fixes below.
Notes and measurements: `scratch/notes/rc159-market-protocol.md`.

| Property | Default | What it does |
|---|---|---|
| `market.crowd_fee_share` (new) | 0 (the board's pot alone) | This share of the stall licences and rents paid this UTC day goes into the Market Day crowd's purse, on top of `economy.crowd_share` of the board's budget, unpaced; a keeper may take that part past the pot's account cap. The crowd never pays out more than the traders took. Not in the `recommended` profile. |
| `market.stall_tax_min` (new) | 0 (the per-mille tax alone) | The goblins' least cut of a stall sale (to a player or the crowd) worth 2 g or more, never more than half the sale: `exchange.tax_min`'s rule for stalls. Not in the profile. |

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_CURFEW_DOOR_ESCAPE` | server | on | `0`: a catch channel on a student who goes through a dungeon's door (or is in another world) just ends, with no line and no log (rc158 a2). On, it is an escape like breaking line of sight: counted, logged "escaped <watcher> (through a door)", the student told "You slipped away from <watcher> — they're searching the area", and the watcher searches the spot and can't start a new catch on them for a while. | `crates/server/src/school/curfew.rs` (`door_escape`, `lose`, `tick`) |
| `OPENHL_JAIL_DIRECT` | server | on | `0`: a player jailed inside another world is taken out to that world's Overland exit first and sent into the jail from there (rc158: seen at the exit for a moment, one more loading curtain). On, straight from that world into the jail (`resume_inside`, the path `/dungeon send` uses between dungeons); if the jail can't be built (no dungeons, too many worlds) the old way out. | `crates/server/src/dungeons.rs` (`jail_direct`, `sentence_text`, `enforce_jail`) |

Text fix (no escape): the Market Day toast quotes the tax in force (`worldloop::market_cut`: "half their usual cut (25‰)"
on a quiet Market Day, "the goblins take 70‰" under Goblin Unrest), and the guide's Market Day line drops "lower Exchange
tax" while the tax in force is not below the usual (`econ_hints::Facts::market_tax_up`).

## rc159 a fought dungeon clear, measured (2026-11-25, server only, protocol unchanged, no store migration)
Defaults change nothing. Notes and measurements: `scratch/notes/rc159-clear-protocol.md` (live loopback clears by a
headless bot, T1-T3; the brewer's income recomputed with the measured bottles a clear).

| Property | Default | What the other value does |
|---|---|---|
| `dungeon.loot_wiggenweld_max_band` (new, restart) | 5: every band's chests hold Wiggenweld (as since rc75) | 1-4: chests of a higher band hold Wiggenweld's HL ingredients instead (Horklump Juice, Dittany leaves; the entry's weight split evenly, same quantity range). 1 = Wiggenweld only in T1 chests (HL puts it only in its small dungeon chest). |
| `dungeon.health_regen` (new, live) | 1: natural health regeneration inside a dungeon as on the Overland (`combat.health_regen` after `combat.health_regen_delay`) | that share inside a dungeon (0 = none: Wiggenweld is the dungeon's healing). The Overland is untouched. |

| Variable | Side | Default | Off / on | Where |
|---|---|---|---|---|
| `OPENHL_HEALTH_LEDGER` | server | off | `1` (test tooling): per player, health lost to damage, given back by natural regeneration and by anything else (potions), and knock-outs, cumulative since the player joined, one `healthledger:` log line on every knock-out and at most every 5 s while something moved. | `crates/server/src/combat.rs` (`health_ledger_on`, `HealthLedger`, `combat_tick`) |

Console (test tooling): `/enemies volumes <dungeon world key>` lists every spawn volume of that dungeon (index, centre,
state, bodies, defeated, members), for a scripted clear's route (`crates/server/src/enemies.rs`).

## rc160 dungeon threat: tier scaling, champions, spawn floors (2026-11-25, server only, protocol unchanged, no store migration)
Property defaults change nothing; the spawn floor rule is on by default (a defect fix, escape below). Notes and
measurements: `scratch/notes/rc160-threat-protocol.md` (why T3 is easier than T1, live loopback T3 clears with and
without each lever and buffs, the spawn-height census).

| Property | Default | What the other value does |
|---|---|---|
| `dungeon.band_enemy_health` (new, live) | `[1.0, 1.0, 1.0, 1.0, 1.0]`: HL's health in every band | per danger band T1..T5, a dungeon enemy's health share on top of group and boss scaling (read when its volume wakes; its damage stays `dungeon.band_enemy_damage`'s). With `band_enemy_damage` it is the tier threat lever. |
| `dungeon.champion_from_band` (new, restart) | 0: no champions | dungeons of that band and above get one champion: a body of the toughest enemy type of the volume farthest from the arrival (none where the dungeon has a boss), named "Champion <name>", waking and respawning with that volume. |
| `dungeon.champion_health` (new, live) | 8.0 | the champion's health, x its body's scaled health (only with `champion_from_band`). |
| `dungeon.champion_damage` (new, live) | 2.0 | the champion's damage, x its body's scaled damage (only with `champion_from_band`). |
| `dungeon.champion_drops` (new, live) | 3 | how many times a champion drops its HL drops (ingredients; no gold, so the daily dungeon gold allowance is untouched). |

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_SPAWN_FLOOR` | server | on | `0`: an enemy's spot is the first surface down from 4 m above its sample, as before rc160: under a low ceiling or beside rock that is the rock's top or a wall ledge (Cav_Dungeon_05's spiders 5-7 m over the floor, out of reach and sight). On: of the four probes' surfaces the one nearest the sample's height that is walkable with 1.7 m headroom; when none is, the first surface as before. | `crates/server/src/enemies.rs` (`spawn_spot_with`, `spawn_floor_on`) |

Test tooling: `enemies::ground::spawn_heights` (ignored, real data, `OPENHL_TEST_GROUND_SCRATCH`,
`OPENHL_TEST_GROUND_ONLY=<keys>`) prints every volume's spots with the rule off and on: steep, no headroom, or a lower
floor under them.

## rc160 the launch profile (2026-11-25, server only, protocol unchanged, no store migration)
Default behaviour unchanged, and `recommended` unchanged. A second opt-in profile: `OPENHL_ECON_PROFILE=launch` or
`[properties] economy.profile = "launch"`, with the same rules as `recommended` (its values sit under the file's own keys;
the environment wins; an unknown name refuses to start; the server prints the values it applied at start). Notes and
measurements: `scratch/notes/rc160-tune-protocol.md`. Since the beast-loop pass `dungeon.loot_buff_potions` false and
`dungeon.loot_wiggenweld_max_band` 1 are the defaults, so neither profile sets them any more.

| Property | Off (default) | `recommended` | `launch` |
|---|---|---|---|
| `exchange.owl_order_fee` | 2 g | 0 | 0 |
| `exchange.tax_min` | 0 | 1 g | 1 g |
| `economy.commission_lift_margin` | 0 (off) | 0.15 | 0.15 |
| `economy.buyback_daily` | 60 g | 40 g | 40 g |
| `market.stall_min_year_market_day` | 3 | 1 | 1 |
| `dungeon.health_regen` (rc159) | 1 | 1 | 0.25: natural regeneration inside a dungeon at a quarter of the Overland rate (the Overland is untouched) |
| `market.crowd_fee_share` (rc159) | 0 | 0 | 0.2: a fifth of the UTC day's stall licences and rents back into the crowd's purse |
| `market.stall_tax_min` (rc159) | 0 | 0 | 1 g least goblin cut of a stall sale (never more than half the sale) |

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_ECON_PROFILE` | server | unset (no profile) | Not an escape: `launch` turns the launch profile on (`recommended` as in rc157). Test only: with it set in a `cargo test` process the econ sims run with that profile (`OPENHL_ECON_PROFILE_LESS` drops values of it). | `crates/server/src/economy/profile.rs` (`values`, `launch_values`, `LAUNCH_HEALTH_REGEN`, `requested`, `active`, `set_named_for_test`), `crates/server/src/props_cfg.rs` (`apply_server_toml`: the start-up line names the profile in force) |

## rc160 a new player's first minutes (2026-11-25, client only, protocol unchanged, no store migration)

| Variable | Side | Default | Off (`0`) / On (`1`) | Where |
|---|---|---|---|---|
| `OPENHL_DEBUG_HUD` | client | unset (hidden under HL's HUD) | `1`: the developer readouts come back with HL's HUD on: the top-left speed / feet / facing / keys text and the bottom-left "ONLINE ... rtt" status line (rc159 and before: always drawn; they sat under the school panel on a first-time player's first screen). Without HL's HUD (`OPENHL_HLUI=0`) they are drawn as before. | `crates/client/src/play.rs` (`debug_hud`, `hud`), `crates/client/src/net/avatar.rs` (`status_line`) |

## rc161 first-session polish (2026-11-25, client + server, protocol unchanged, no store migration)

Notes: `scratch/notes/rc161-polish-protocol.md`.

| Variable | Side | Default | Off (`0`) / On (`1`) | Where |
|---|---|---|---|---|
| `OPENHL_TRACKED_MARKER` | client | on | `0`: every HUD / minimap marker white and the class-in-session / next-class beacons always on, as before rc161. On: the tracked objective's marker is HL's active-mission icon in HL's UI gold on screen, pinned to the minimap's rim, and beside the tracker's objective line (that icon shows only when the objective has a waypoint); the class beacons step aside while a tracked objective has a marker (they stay on the minimap and the map). | `crates/client/src/hlui/questhud.rs` (`tracked_marker`, `tracked_tint`, `tracker`), `hudextra.rs` (`beacons`, `class_beacons_shown`), `minimap_icons.rs` |
| `OPENHL_SCHOOL_PANEL` | client | compact | `full`: the five-line school panel as before rc161 (Year · house · time, period, class, house points, spells · lessons · Combat Level). Compact: the class now / next with its room and countdown, and one alert line only while it matters (out of bounds, infirmary pass, detention, a bell, curfew); the rest is on the record page `[` (day, time, period, Combat Level, XP, lessons today), the House Cup page `]` (your house's points), the spell menu and the Field Guide. | `crates/client/src/school/ui.rs` (`compact_panel`, `class_line`, `alert_line`, `record_line`) |
| `OPENHL_QUEST_SETTLE` | server | on | `0`: a quest completed by an event opens what it unlocks at the next 5 s refresh, as before (the tracker showed a daily for 1-4 s between the tour and "Your First Lesson"). On: the book refreshes again in the completing tick. | `crates/server/src/quests/mod.rs` (`process`, `settle_unlocks`) |
| `OPENHL_OWL_AFTER_TOUR` | server | on | `0`: the Daily Prophet reaches a new character at login, as before (its owl toast landed on the welcome hint). On: it waits until the character's starter tour is done plus 30 s (at most 20 min of a session; no wait for a character with no tour under way). | `crates/server/src/prophet.rs` (`owl_waits`, `deliver`) |

## rc161 launch performance (2026-11-25, client + server, protocol unchanged, no store migration)

Notes: `scratch/notes/rc161-perf-protocol.md`.

| Variable / property | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_LOAD_BAR_PARTIAL` | client | on | `0`: the loading screen's bar moves only when a whole gate holds, as before (a warm launch's 106 s "Preparing shaders" wait stood at one value). On: while textures or shaders are the wait, the bar moves through that gate's share as its backlog drains (peak seen vs left). | `crates/client/src/loadscreen.rs` (`partial_bar`, `Readiness::fraction`, `note_work`) |
| `enemy.dungeon_wake_cap` (property, live) | server | 4 | `0`: every dungeon volume wakes on its own radius, as before (Castle_Dungeon_1's final room woke six volumes, up to 12 goblins, at once). On: a dormant dungeon volume whose centre is within `enemy.dungeon_wake_cluster_m` (25 m) of awake volumes holding this many bodies (standing or still to place) waits until fewer stand there; bosses and world bosses never wait. Off: `[properties] "enemy.dungeon_wake_cap" = 0` in the server's config (live). | `crates/server/src/enemies.rs` (`tuning::DUNGEON_WAKE_CAP`, `DUNGEON_WAKE_CLUSTER_M`, `wave_holds`, `spawners`) |
| `OPENHL_QUIET_TOUR` | server | on | `0`: the batched "New Quests: N quests are waiting in your journal" banner shows at a new character's first login, as before (it landed on the welcome hint and HL's zone banner at spawn). On: none while the starter tour is under way; the quests are in the journal all the same. | `crates/server/src/quests/mod.rs` (`quiet_tour`, `settle`) |

## rc162 first lesson, first spell, creator (2026-11-25, client + server + shared, protocol unchanged, no store migration)

Notes: `scratch/notes/rc162-class-protocol.md`.

| Variable | Side | Default | Off (`0`) / `full` | Where |
|---|---|---|---|---|
| `OPENHL_LESSON_PANEL` | client | compact | `full`: the lesson panel as before rc162 (subject · Year · room · "(catch-up, half Knowledge)" · professor; activity n/m · activity and lesson seconds left · section · students; the cue; "Wand drill · key · round · hits"; "Score % · participation %"; the result's "+KP · activities % · rank · grade so far"). Compact: the subject, a bar for the whole lesson, what to do now with its key ("Press 1 to cast Lumos": the active spell set's slot holding the spell, Protego's key, else Lumos' Shift+7), then what it needs (drill hits, the quiz options, the potion's recipe and actions); the result says what was gained ("You learned Lumos" or "Lumos, Reparo: learned at your next Charms lesson", "+N Knowledge · score %", house points). | `crates/client/src/school/ui.rs` (`compact_lesson`, `cast_key`, `drill_action`, `lesson_rows`, `result_rows`) |
| `OPENHL_LUMOS_DRILL_FOLLOWS` | server | on | `0`: a Lumos drill's calls alternate by round for everyone (Lumos, Nox, ...), as before; a missed Nox left the light on, so the next "Lumos!" needed two presses (off, on). On: each round asks each student for the opposite of their own light as the round opens, so one press always answers. | `crates/server/src/school/lessons.rs` (`lumos_follows`, `lumos_call`), `crates/shared/src/school.rs` (`LUMOS_CUE`, `NOX_CUE`), the auto student `crates/client/src/school/mod.rs` |
| `OPENHL_FIRST_LESSON_SPELL` | server | on | `0`: no exception: a lesson below `school.learn_threshold` (50 % of the activities) only introduces its spells, so a first lesson could end with nothing new to cast. On: a student who has learned no castable spell yet learns the first castable spell the lesson teaches (Charms Y1 Lumos, DADA Y1 Protego) when the lesson ends, if they took part (20 % of the activities or half the professor's questions); the lesson's other spells, Knowledge, XP and every later lesson are unchanged. | `crates/server/src/school/lessons.rs` (`first_lesson_spell`, `first_spell`, `finish`) |
| `OPENHL_FIRST_SPELL_HINT` | client | on | `0`: no hint after the first learned spell. On: once, when a lesson result names the character's first castable spells: "Lumos is yours: press 1 to cast it." (its slot / Protego's key), or with it in no active slot "K opens your spells: put Lumos in a slot, cast with 1-4." | `crates/client/src/hlui/hints.rs` (`first_spell_text`, `first_learned`) |
| `OPENHL_CATCHUP_OBJECTIVE` | client | on | `0`: "Your First Lesson" keeps "Attend a class" with no marker when no class is left today. On: the tracker's objective line reads "Press [ then 3 for Charms" (the timetable row of the first class that teaches a spell; its number starts a catch-up there and then). | `crates/client/src/hlui/hints.rs` (`catchup_objective`), `crates/client/src/hlui/questhud.rs` (`tracker`) |
| `OPENHL_NOTICE_ORDER` | client | on | `0`: quest banners in arrival order and a happening's banner and toast at once. On: a new quest's banner waits behind the "Quest available" banners queued with it (the new objective is read last), and a happening is announced once the quest banners are done (the tour's end brought five notices in one second). | `crates/client/src/hlui/questhud.rs` (`notice_order`, `settle_order`, `notices`) |
| `OPENHL_CREATOR_HL_ICONS` | client | on | `0`: the quick-preset grid shows our rendered thumbnails, filmed one at a time in the background (a first creator showed 5 of 15 and ten empty frames). On: HL's own preset art (`/Game/UI/Icons/CharacterCreator/UI_T_Body{Male,Female}001..015`, 15 per body type); a missing one falls back to the thumbnail. | `crates/client/src/appearance/creator.rs` (`preset_icon`, `hl_preset_icons`, `grid_spec`) |
| `OPENHL_THUMB_RETRY` | client | on | `0`: a creator thumbnail that never settles (40 s) or films flat is dropped for the session, as before (its tile stays an empty frame). On: queued again at the back, twice. | `crates/client/src/appearance/thumbs.rs` (`retry_on`, `requeue`) |
| `OPENHL_CREATOR_COVER_THUMBS` | client | on | `0`: the creator's loading cover lifts once the preview is ready. On: it also waits (at most 25 s more) until the open tab's thumbnails are filmed. | `crates/client/src/launcher/frontend.rs` (`cover_lifts`, `creator_cover`) |

## rc162 lighting: character light rig, Floo glow (2026-11-25, client only, protocol unchanged, no store migration)

Notes: `scratch/notes/rc162-light-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `OPENHL_CHAR_RIG` | client | on | `0`: no character light rig, as before rc162 (the player and NPC students read as near-silhouettes in dark corridors, dungeons and at night). On: HL's `BP_Avatar_Dynamic_LightRig` (fill, two rims, hair light; lighting channel 1 only) is evaluated in the character material for the 8 nearest characters within 30 m, its strength following HL's eye adaptation (EV -5..4, knees -4 / 3) and `D_CharacterLightRigAdjustments` (day 1, night indoors 0.2, night outdoors 0.03, dungeons 0.1). Under the sun and in daylit halls it is negligible, as in HL. | `crates/client/src/render/charrig.rs`, `crates/client/src/appearance/avatar.wgsl` (`rig_light`) |
| `OPENHL_CAPSULE_SHADOWS` | client | blob | `analytic`: the vendored indirect capsule term as before rc162 (each character was shadowed by its own capsule and lost most of its indirect light: near-silhouettes in the Great Hall and every shaded place); `0`: none. Default: HL's blob shadows (`CharacterLightingFeatures`: character indirect capsule shadows off, blob shadows on), the forward-decal blob under the 8 nearest characters (0.45 indoors, 0.2 outdoors, 35 m; `OPENHL_CAPSULE_BLOBS=<n>` sets how many: a decal each for the ~80 characters of a full Great Hall cost ~1.3 ms). | `crates/client/src/render/capsule.rs` (`mode`, `limit_blobs`) |
| `OPENHL_FLOO_GLOW_SNAP` | client | on | `0`: the nearby-Floo glow's homemade green flame burns on the Floo point itself, the floor arrival spot (the floating green dot on the Great Hall floor). On: where HL's own Floo flame (`VFX_NS_Floo_Bowl_Flames_V2` / `_Fireplace_Flames_V2`) burns within 4 m of the point, only the glow's soft green light sits on that flame and HL draws the flame. | `crates/client/src/floo/prompt.rs` (`glow`, `flame_near`), `floo/travel.rs` (`spawn_flame_light`) |

## rc162 client memory and shader warm-up (2026-11-25, client only, protocol unchanged, no store migration)

Notes: `scratch/notes/rc162-mem-protocol.md`.

| Variable | Side | Default | Off (`0`) / on (`1`) | Where |
|---|---|---|---|---|
| `OPENHL_MEM_TRIM` | client | on | `0`: no periodic allocator collection. On: every `OPENHL_MEM_TRIM_S` (5 s) the main thread runs `mi_collect(true)` (reclaims abandoned segments, purges arenas), the render thread and every Bevy pool / rayon thread `mi_collect(false)` (freed blocks waiting on idle threads go back). Measured: ~760 MiB of commit and ~110 MiB of working set returned over a 6-minute route, worst main-thread pass 1.4 ms. A pass over 20 ms doubles the wait to the next one (up to 120 s; quick passes halve it back): on a 16 GB laptop whose heap Windows had paged out, the 5 s passes lined up with 1.8 s freezes (1.0.10). | `crates/client/src/hw/memory.rs` (`trim_main`, `next_trim_s`, `trim_render`, `collect_workers`) |
| `OPENHL_STALL_DUMP_PLAY_S` | client | 0.5 | Seconds without a frame, in play, before the main thread's stack and both threads' phases are logged (`stall dump: ... play dump`); at most 12 a session, 20 s apart. `0`: only the long dump (`OPENHL_STALL_DUMP_S`, 5 s). | `crates/client/src/stalldump.rs` (`due`, `watch`) |
| `OPENHL_MEM_EAGER_COMMIT` | client | - | No effect (rc163-mem2 correction). rc162 set mimalloc option 3 as `mi_option_eager_commit = 0`; the bundled mimalloc is 3.3.2 (`libmimalloc-sys` 0.1.49 builds `c_src/mimalloc/v3`), where option 3 is `deprecated_eager_commit` and ignored. The saving rc162 measured with it was the trim's. See `OPENHL_MEM_COMMIT_ON_DEMAND` below. | `crates/client/src/hw/memory.rs` (`configure_commit`) |
| `OPENHL_MEM_LEDGER` | client | off | `<s>`: one `mem ledger:` line every `s` seconds (process working set / private, live heap, mesh / image data kept in the main world, collision shapes, ECS rows, asset and tier counts, the player's feet). Dev only. | `crates/client/src/hw/memory.rs` (`ledger`) |
| `OPENHL_HW_RAM_BUDGETS` | client | on | `0`: the tier's knobs whatever the system memory. On: a 16 GB machine (15-23 GB reported) keeps its tier's preset and texture pool with 2 warm tiers (High keeps 6); 24 GB and up are unchanged. `OPENHL_HW_RAM_MIB` (detector override, test only) pretends a total. | `crates/client/src/hw/tiers.rs` (`TierKnobs::for_machine`, `capped_for_ram`), `hw/memory.rs` (`ram_class`), `hw/mod.rs` (`apply_knobs`, `preflight`, `set_tier`) |
| `OPENHL_OBJECT_MIRROR_PRUNE` | client | on | `0`: every reversed-winding copy of a mirrored object part stays cached for the session. On: copies whose source mesh is unloaded are dropped (parts still drawing them hold their own handle). | `crates/client/src/objects/mod.rs` (`fix_mirrored_parts`) |
| `OPENHL_MENU_WARMUP` | client | on | `0`: replayed pipeline keys and tier probes compile only once the world camera is on (after Play). On: while the launcher's menus are up and the warm-up has work, a hidden 64x36 camera with the active tier's whole preset (the rc84 tier warm camera) is the camera the proxies follow, so they compile under the menus; it goes when the launcher leaves its menus or the queue has been quiet 3 s. | `crates/client/src/render/warmup.rs` (`menu_warm_camera`, `menu_warm_step`) |
| `OPENHL_CREATOR_LAYOUT` | client | on | `0`: HL's creator widgets at their own design size in fixed holders, as before: at 1280x720 each `UI_BP_CharCreatorButton` hex spilled into the next grid cell (overlapping frames, last row cut by the scroll box) and the `UI_BP_MenuTextButton` art overflowed its 54-unit holder, so the content column cut the Save / Back row. On: the tile is scaled to its cell, the button holder takes the button's design height, the action row (Randomize / Next preset / Reset / Save / Back) is pinned under the scrolling column so Save is on screen on every tab at 1280x720 and 1920x1080 (Complexion and Gear scrolled it away, Face cut it at 1080p), the house crests' pane starts 60 units lower and is 290 tall (both crest rows were cut), and option values read "3 / 24" (was "Skin colour 3 (3/24)" under the swatch, "Marking 0c (3/13)", gear as "GA_Outfit_003"). | `crates/client/src/hlui/creator_grid.rs` (`tile_fit`), `crates/client/src/hlui/creator.rs` (`layout_on`, `action_height`, `spawn_frame`, `spawn_footer`, `Frame::foot`), `hlui/house.rs` (`spawn`), `crates/client/src/appearance/creator.rs` (`option_label`, `gear_label`) |
| `OPENHL_HINTS` (rc162 note) | client | - | Hints also hold while a curfew catch's fade is up (3.5 s), so a hint queued then (the first-spell hint at a lesson's end) shows after it. | `crates/client/src/hlui/hints.rs` (`show`) |

## rc163 client memory, second pass (2026-11-25, client only, protocol unchanged, no store migration)

Notes: `scratch/notes/rc163-mem2-protocol.md`.

| Variable | Side | Default | Off (`0`) / on (`1`) | Where |
|---|---|---|---|---|
| `OPENHL_MEM_LARGE_BLOCKS` | client | on | `0`: every heap block comes from mimalloc (rc162). On: blocks of 80-512 KiB (81 921 bytes and up, the sizes mimalloc puts in 4 MiB pages) come from the system heap. mimalloc 3.3 packs 10-82 KiB blocks into 512 KiB pages and 82-512 KiB blocks into 4 MiB pages, one set per thread and size class, and a page stays committed while one block in it lives: the page census measured 2.8-3.1 GB held in 4 MiB pages for 1.0-1.1 GB in use, and 1.6 GB in 512 KiB pages for 1.2 GB in use. `<min>-<max>` (KiB) sets another range (dev; `16-512` also covers the 512 KiB pages: a further ~0.15-0.25 GB on the castle tour, not verified over the full route, so not the default). Read once, first thing in `main`. | `crates/client/src/main.rs` (`CountingAlloc`, `LARGE_MIN` / `LARGE_MAX`), `crates/client/src/hw/memory.rs` (`configure_large_blocks`, `large_block_range`) |
| `OPENHL_OBJECT_GLB_PRUNE` | client | on | `0`: the object layers' glb cache keeps a strong handle to every mesh / skeletal / animation glb any layer loaded, for the session (the glb, its meshes in both worlds and its clips stay after the objects are gone). On: every 15 s, a glb nothing else holds on two passes in a row is dropped; a layer that needs it again loads it again. | `crates/client/src/objects/mod.rs` (`prune_glbs`, `prune_unheld`) |
| `OPENHL_ASSET_WHOLE_FILE` | client | on (since rc164-mem3; was off, opt-in `1`) | `0`: level, dungeon, material and animation-set directories load through Bevy's default file reader (`AssetSourceBuilder::platform_default`), which gives every open file an 8 MiB pipe buffer while it is read (`async_fs` over `blocking::Unblock`): a tier asks for thousands of glbs at once, and a dungeon entry committed 1.08 GiB/s of those buffers for 20 s (allocator committed peak 7.2 -> 14.9 GiB, private 13.0 -> 21.8 GB). `1`: one `std::fs::read` per file on the loading task and a `VecReader`, as the Overland's `hl://` source already did. | `crates/client/src/world/filesrc.rs` (`source`), used by `world/mod.rs` (`hlworldN`), `hlmaterial.rs` (`hlmatN`), `anim/mod.rs` (`animsetN`) |
| `OPENHL_ANIM_GLB_STRIP` | client | on (since rc164-mem3; was off, opt-in `1`; now per set, as soon as the set has compiled) | `0`: animation clip glbs stay whole for the session: every clip file carries its skeleton again as glTF nodes, skins and a scene (~150k node assets and ~770 scenes for the ~790 clips of a play session, each with its own handle, path and asset-server record), whichever creatures are around. `1`: once every animation set has compiled or failed (the only reader of those nodes), each clip glb keeps only its animations. | `crates/client/src/anim/runtime.rs` (`strip_set_glbs`, `strip_clip_glb`) |
| `OPENHL_MEM_PAGES` | client | off | `1` (dev, with `OPENHL_MEM_LEDGER`): after each ledger line a `mem pages:` line, the allocator's pages by block-size class (pages, MiB held, MiB in use, and the pages at most a quarter used). Reads page headers while other threads allocate, so the numbers are approximate. | `crates/client/src/hw/memory.rs` (`page_census`) |
| `OPENHL_MEM_COMMIT_ON_DEMAND` | client | off | `1` (dev, not measured): mimalloc commits a page's memory as its blocks are first handed out (`mi_option_page_commit_on_demand`), not the whole page at once. Lowers private bytes, not the working set. | `crates/client/src/hw/memory.rs` (`configure_commit`) |

## rc164 first session: short drills, unlearned spells, tracker, creator wait (2026-11-26, client + server, protocol unchanged, no store migration)

Notes: `scratch/notes/rc164-first-protocol.md`.

| Variable | Side | Default | Off (`0`) | Where |
|---|---|---|---|---|
| `lessons.drill_rounds` (property) | server | `10` | `0`: a wand drill has as many 6 s rounds as its activity's share of `school.lesson_secs` fits (45 at the default 600 s: a 270 s first Charms drill of one key), as before. Default: every drill (a lesson's, an exam's practicals) is 10 rounds (60 s) and the next activity starts when it ends; scores are hits / rounds, so the same share of hits pays the same Knowledge. Lessons are shorter by the drill time saved (Charms Y1 445 s to 235 s, Defence Y1 595 s to 175 s); the bell, enrolment windows, sections and the day's Knowledge caps (study fatigue, catch-ups a day) are unchanged. | `crates/server/src/school/lessons.rs` (`DRILL_ROUNDS`, `drill_rounds`) |
| `OPENHL_UNLEARNED_HINT` | client | on | `0`: a spell asked for before class has taught it does nothing on screen (the server refuses it silently), as before. On: HL's error banner says "You haven't learned Lumos yet: classes teach spells." (Lumos, Revelio, Reparo through the utility casts, key or bot step alike; Protego's key), at most 3 times a session and 12 s apart; never with progression off, in a lesson (its spells are practised there) or for a learned spell. Decided from the client's `SchoolSync` (no message). | `crates/client/src/hlui/hints.rs` (`unlearned`, `unlearned_due`, `unlearned_blocked`), `crates/client/src/utility.rs` (`ASKED`) |
| `OPENHL_TRACKER_FIT` | client | on | `0`: each tracker line keeps the one-line height HL's `CollapsingSizeBox` pins it to, so a long objective's wrapped second line ran up into the quest title (as before). On: the line's text and its `CollapsingSizeBox` get its laid-out text height as a minimum, so the objective wraps within its own block (at HL's `WrapTextAt`) and the block grows upwards. | `crates/client/src/hlui/questhud.rs` (`fit_tracker`, `line_min_height`) |
| `OPENHL_CREATOR_FIRST` | client | on | `0`: the pipeline warm-up keeps spawning proxies under the creator's loading cover, and the cover shows only the spinner (as before: on a fresh install ~400 world pipelines queued ahead of the preview character's, the cover held to its 90 s cap). On: while the cover is up only character (avatar) keys spawn warm-up proxies (they warm the preview's own variants; world keys wait in the queue and resume when the cover lifts), and a thin bar under the spinner shows the pipelines compiled against those waiting (half until the preview is built). | `crates/client/src/render/warmup.rs` (`hold_for_creator`, `creator_holds`), `crates/client/src/launcher/frontend.rs` (`creator_cover`, `cover_progress`) |
| `OPENHL_UNGATED_LESSON_TEXT` | client | on | `0`: with `--progression off` a lesson result still says "You learned Lumos, ..." and the first-spell hint fires, as before. On: with spells ungated (every spell castable from the start) neither claims a spell was taught, and the server's "You learned Lumos!" events (HUD toasts, school panel line) are dropped on the client. | `crates/client/src/school/ui.rs` (`result_rows`, `ungated_text`), `crates/client/src/school/mod.rs` (`ungated_drop`), `crates/client/src/hlui/hints.rs` |

## rc164 client memory, third pass (2026-11-26, client only, protocol unchanged, no store migration)

Notes: `scratch/notes/rc164-mem3-protocol.md`.

| Variable | Side | Default | Off (`0`) / on (`1`) | Where |
|---|---|---|---|---|
| `OPENHL_MEM_LARGE_VIRTUAL` | client | on | `0`: the 80-512 KiB heap blocks routed away from mimalloc (`OPENHL_MEM_LARGE_BLOCKS`) come from the process heap (rc163). On (Windows): each such block is its own `VirtualAlloc` and goes back to the OS with `VirtualFree`. The process heap kept what these blocks freed: over three laps of the standard route its resident bytes rose ~250 MiB per lap with the live bytes in it flat (run a3-before: 932 -> 1190 -> 1440 MiB resident at the same stop for 774 / 749 / 904 MiB live), the one part of the lap-over-lap growth that did not slow down. Read once at start (the source of a routed block must never change while one is live). | `crates/client/src/main.rs` (`CountingAlloc::os_alloc`, `LARGE_VIRTUAL`), `crates/client/src/hw/memory.rs` (`large_virtual_enabled`, `configure_large_blocks`) |
| `OPENHL_ANIM_ON_DEMAND` | client | on | `0`: every registered animation set (57 on this install) loads at start and stays for the session (rc163). On: the creature sets (enemies, beasts, world-event rigs, plants: every set that is not the biped, `npc`, `ghost`, the broom or a mount, and that shares no clip file with another set) load when the first character of the kind appears and are released `OPENHL_ANIM_HOLD_S` after the last one is gone. No T-pose: a character whose set is not compiled does not get its scene (`WorldAssetRoot` is withheld in `HeldScene` right before Bevy's scene spawner and handed back when the set is ready), so its rig cannot be drawn before its animations exist. | `crates/client/src/anim/runtime.rs` (`gate_scenes`, `release_idle_sets`, `on_demand_enabled`), `crates/client/src/anim/mod.rs` (`register_sources_lenient`), `crates/client/src/play.rs` (the on-demand list) |
| `OPENHL_MEM_LARGE_CACHE` | client | on | `0`: every routed block is a fresh `VirtualAlloc` and every free a `VirtualFree` (~1400 a second on the standard route, each with fresh page faults). On: a freed routed block waits for the next request of its 16 KiB size class (8 blocks per class at most); the allocator trim gives the waiting blocks back to the OS every 5 s. | `crates/client/src/main.rs` (`LARGE_CACHE`, `CountingAlloc::flush_large_cache`) |
| `OPENHL_ANIM_HOLD_S` | client | 120 | Seconds an on-demand animation set stays loaded after its last character is gone (walking away from a creature and back does not load it twice). | `crates/client/src/anim/runtime.rs` (`hold_s`) |
| `OPENHL_ANIM_COLLAPSE` | client | on | `0`: animation clips keep every key of their constant tracks, as written. On: as an animation set's clip glb is read (IO pool), each track whose keys are all bit-identical keeps its first key only, which Bevy's glTF loader holds as a constant curve; one track reaching the clip's end stays whole, so clip lengths do not change. The exporter writes translation, rotation and scale for every animated bone at every frame, and most never change: the resident sets' 266 clip files held 345 MiB of keyframes, 91 MiB collapsed. The pose is the same at every time. Needs the whole-file reader (`OPENHL_ASSET_WHOLE_FILE`). The `mem ledger` logs the clips loaded and their keyframe bytes. | `crates/client/src/anim/clipmem.rs`, `crates/client/src/world/filesrc.rs` (`source_mapped`) |
| `OPENHL_MEM_VMMAP` | client | off | `1` (dev, with `OPENHL_MEM_LEDGER`): after each ledger line a background thread walks the address space (`VirtualQuery` + `QueryWorkingSetEx`) and logs `mem vmmap`: committed and resident MiB by region type, protection, allocation size class, the Windows heap segments by owning heap and the largest private allocations; the render app logs `mem wgpu` (live wgpu objects by kind), the main app `mem tables` (ECS table capacity against rows in use, the tables with the most unused capacity) and `mem large` (routed blocks allocated so far). `2`: also `HeapSummary` of every heap other components created. | `crates/client/src/hw/vmmap.rs` |
| `OPENHL_SHADOW_OPACITY` | client | on | `0`: a HL text's drop shadow / outline keeps its authored alpha whatever the widget's `RenderOpacity`, as before: a faded-out error banner ("Not ready", "You haven't learned ...") left a dark copy of its text on screen. On: the shadow fades with its text. | `crates/client/src/hlui/anim.rs` (`HlShadowTint`, `apply_opacity`), `crates/client/src/hlui/build.rs` |
| `OPENHL_SET_KEY` | client | on | `0`: a lesson drill's key comes from the active spell set only, else "1-4" (as before: with `--progression off` every set is filled, so a lesson's Stupefy usually sat in another set and "Press 1-4 to cast Stupefy" sent the player to other spells). On: a spell in another set reads "Press Shift+3 then 2 to cast Stupefy at the lit target" (Shift + a slot key switches sets). | `crates/client/src/school/ui.rs` (`cast_key_sets`) |

## rc165 second-launch lighting (2026-11-26, client only, protocol unchanged, no store migration, no cache bump)

Notes: `scratch/notes/rc165-relight-protocol.md`.

| Variable | Side | Default | Off (`0`) / on (`1`) | Where |
|---|---|---|---|---|
| `OPENHL_REFLECTIONS_IN_DUNGEONS` | client | off | `1`: HL's reflection captures (Overland data) stay in use inside dungeon worlds, as before. Off: entering a dungeon world drops every resident capture and none load there (the view's environment map lights speculars, as with `OPENHL_REFLECTIONS=0`); they reload back in the Overland. Before, Castle_Dungeon_1 sat inside a sunlit Hogsmeade capture and glossy rock and eyes went white. | `crates/client/src/render/reflections.rs` (`captures_apply`, `drop_outside_overland`) |
| `OPENHL_REFLECTIONS_HOTSWAP` | client | on | `0`: captures extracted during a fresh home's first session are used from the next launch only, as before (the first session reflected the daylight sky everywhere: shinier Great Hall metal, a blown-white Slytherin corridor). On: they are swapped in as soon as the extraction has written them (about a minute after the first start). | `crates/client/src/render/reflections.rs` (`swap_in_extracted`) |

## rc165 client memory, fourth pass (2026-11-26, client only, protocol unchanged, no store migration)

Notes: `scratch/notes/rc165-mem4-protocol.md`.

| Variable | Side | Default | Off (`0`) / on (`1`) | Where |
|---|---|---|---|---|
| `OPENHL_MEM_VMTRACE` | client | off; dev builds with `--features memtrace` only (not compiled into a shipped client) | `1` (dev): first thing in `main` the three ntdll system-call stubs every user-mode virtual-memory request goes through (`NtAllocateVirtualMemory`, `NtAllocateVirtualMemoryEx`, `NtFreeVirtualMemory`) are redirected to counters, which then make the same call. Every `OPENHL_MEM_VMTRACE_EVERY_S` (60) seconds `mem vmtrace` lines: reserve / commit / decommit / release MiB/s and calls/s with a request-size histogram, every live reservation of 8-128 MiB grouped by the call stack that made it (module and symbol), and the call sites with the most committed / decommitted bytes (one call in `OPENHL_MEM_VMTRACE_SAMPLE`, 16, keeps its stack). Patches ntdll in this process's memory only; never on unless set. x86-64 Windows. | `crates/client/src/hw/vmtrace.rs` |
| `OPENHL_VK_POOL_RELEASE` | client | on (`1`: every reset) | `0`: stock wgpu, a recycled Vulkan command pool keeps the largest pass it ever recorded. On: `vkResetCommandPool` gets `VK_COMMAND_POOL_RESET_RELEASE_RESOURCES_BIT` (`<n>` = on one reset in `n`). rc164's "unidentified 32 MiB private regions" are the NVIDIA Vulkan driver's command memory (user-space mappings its kernel side makes, filled with GPU command streams; they never pass `VirtualAlloc`): every wgpu command encoder owns a pool, wgpu-core keeps finished encoders in a free list for the life of the device and wgpu-hal recycles them without the release flag, so each pool sits at its high-water mark. Three laps of the test route: 72 -> 130 -> 442 MiB with stock resets, 39-69 MiB with every reset releasing, 60 -> 99 -> 241 MiB with one in 128. Frame time +0.8 % / +0.1 % in the two steady back-to-back pairs. The proper fix is in wgpu-hal (`vulkan/command.rs`, `CommandEncoder::reset_all`) or wgpu-core (`CommandAllocator`); project code cannot reach the pools, so the one `vkResetCommandPool` pointer in the `ash` function table of wgpu-hal's device is redirected to a shim that adds the flag (a write through a shared reference, documented in the module). Vulkan only; nothing is installed on other backends or when off. | `crates/client/src/hw/vkpool.rs` |
| `OPENHL_MEM_VMTRAP` | client | off; dev builds with `--features memtrace` only (not compiled into a shipped client) | `1` (dev, with `OPENHL_MEM_VMMAP`): from 60 s on, every census puts `PAGE_GUARD` on every 16th page of each unowned 8-128 MiB private allocation; the first touch of such a page is logged with the faulting instruction and stack (`mem vmtrap`) and the access goes on. For allocations the kernel makes for a driver, which never pass the stubs `OPENHL_MEM_VMTRACE` counts. On the NVIDIA command memory it armed nothing (those pages cannot be re-protected). Short diagnostic runs only. | `crates/client/src/hw/vmtrace.rs` (`trap`, `trap_report`) |
| `OPENHL_MEM_VMMAP` (rc165 note) | client | off | The census now recognises mimalloc's arenas (it asks mimalloc about 24 addresses across each allocation; rc164 asked about the base only, where an arena keeps its own bookkeeping, so no allocation was ever tagged `/mi`) and prints the first 16 bytes of every unowned 8-128 MiB private allocation in the `top` list (`#<hex>`). Each such allocation of 1 MiB or more committed is also probed when it appears and when its commit changes (`mem vmprobe`: zero / text / float share of 64 pages, the modules its pointer-sized words point into, 48 bytes at three places), and a `mem threads` line gives the kernel and user CPU seconds since the last census by thread name. | `crates/client/src/hw/vmmap.rs` |

## rc166 first-hour walk (2026-11-26, client + server, protocol unchanged, no store migration)

Notes: `scratch/notes/rc166-walk-protocol.md`. Also: the tour's last objective reads "Find the Hospital Wing" (the
bracket was helper text; quest id and matcher unchanged, saved progress counts by index).

| Variable | Side | Default | Off (`0`) / on (`1`) | Where |
|---|---|---|---|---|
| `OPENHL_NOTICE_HOLD` | client | on | `0`: quest banners, the complete banner and quest toasts show at once even under the travel curtain (a step that completes on arrival, such as the tour's last room, "Travel by Floo" or "Enter a dungeon", was announced behind the loading screen), and notices that arrive before the HUD's banner is built become plain text toasts (the first quest's "New Quest" at spawn). Also an onboarding hint started under the curtain (the knock-out hint under "Waking up in the Hospital Wing"). On: they wait for the curtain to lift, and up to 20 s for the banner. | `crates/client/src/hlui/questhud.rs` (`notice_hold`, `curtain_up`, `wait_for_banner`), `crates/client/src/hlui/hints.rs` (`hold_for_curtain`) |
| `OPENHL_CATCHUP_IN_LESSON` | client | off | `1`: "Your First Lesson" with no marker shows the catch-up line ("Press [ then 3 for Charms") and the "No class left today" hint during a lesson too, as before (a class whose bell has ended still runs its lesson, so both showed during the lesson that completes the step). | `crates/client/src/hlui/hints.rs` (`catchup_due`) |
| `OPENHL_WELCOME_FIRST` | client | on | `0`: a nearby player's hints (chat, then the duel warning) are queued at once, as before: with another player at the spawn they came before the welcome (duel warning at 15 s, chat at 27 s, welcome at 39 s). On: they wait until the welcome has shown, chat first. | `crates/client/src/hlui/hints.rs` (`player_hint_now`) |
| `OPENHL_GUIDE_BUILT_CLASS` | server | on | `0`: "Attend a class" (no subject) leads to the very next class, as before. On: to the next class today whose lesson opens with something to do; Transfiguration, Beasts, Flying and Astronomy practicals are attendance only (a newcomer's first lesson was four minutes of standing on the Flying grounds), Herbology only with its practical on; with none left, the next class. | `crates/server/src/quests/guide.rs` (`next_built_class`, `lesson_built`) |
| `OPENHL_CURFEW_LESSON_SAFE` | server | on | `0`: a student in a running lesson can be caught after curfew, as before (a catch-up lesson, taken where the student stands, ran past 22:30 and a prefect caught the newcomer mid-quiz: -5 points, escorted, the lesson result under the curtain). On: a running lesson is a safe place; the usual rules apply once it ends. | `crates/server/src/school/curfew.rs` (`lesson_safe`, `safe_in_lesson`) |
| `OPENHL_CURFEW_TRACK` | server | on | `0`: the quest step stays tracked during curfew, as before (its gold marker led a newcomer through the castle at night into a prefect: caught, detention). On: while curfew applies in the castle and grounds the tracker follows the guide's own "It's after curfew: get back to your common room" (marker on the common room); the step is tracked again in the morning. | `crates/server/src/quests/mod.rs` (`track_of`), `crates/server/src/quests/guide.rs` (`curfew_track`, `CURFEW_LINE`) |
| `OPENHL_OWLPOST_EXCHANGE_KEY` | client | on | `0`: no X on the Owl Post page; the Gringotts Exchange opens only with `/ex`, as before. On: the Owl Post page (Field Guide, Esc) shows "X Exchange" and X sends the same request as `/ex` (the server still requires the Owlery or a counter). | `crates/client/src/hlui/owlpost.rs` (`exchange_key`) |
| `OPENHL_GUIDE_TYPED_LINES` | server | off | `1`: guide lines name chat commands again ("/ex at the Owlery", "/owl order <item>", the seed-by-owl line), as before. Off: the Exchange is named as "Owl Post (Esc), then X"; the seed-by-owl line (no screen, only `/owl order`) is left out. | `crates/server/src/quests/econ_hints.rs` (`typed_lines`, `EXCHANGE_WAY`) |
| `OPENHL_ONE_NOTICE` | client | on | `0`: as before (a lesson's end showed its result, item pop-ups, four toasts, the complete card, an "available" banner, the next quest's card and a challenge toast within ~6 s). On: quest notices wait while the lesson result shows (14 s), the complete card / challenge toast never overlaps a quest banner, a step's progress notice is dropped when its quest completes in the same batch, text toasts show one at a time and at most three wait (progress counts dropped first). | `crates/client/src/hlui/questhud.rs` (`one_notice`, `drop_superseded_progress`), `crates/client/src/hlui/hudextra.rs` (`trim_toasts`) |
| `OPENHL_FIRST_SPELL_LEAD` | server | on | `0`: after "Your First Lesson" the next starter step is tracked even when that lesson taught no spell, as before. On: with no castable spell learned, the guide's catch-up line is tracked next and the client shows it as "Press [ then 3 for Charms" (the `OPENHL_CATCHUP_OBJECTIVE` line), until a spell is learned. | `crates/server/src/quests/guide.rs` (`first_spell_lead`), `crates/client/src/hlui/hints.rs` (`catchup_lead`) |
| `OPENHL_TRANSIT_SAFE` | server | on | `0`: creatures can hit a player still pinned in a jump (TpHold / FlooHold / DungeonHold, behind the client's travel curtain), as before: a newcomer arriving by teleport at the fight marker was knocked out twice by Woodlouse Spiders before the curtain lifted. On: those hits are cancelled until the hold releases; player hits there stay `OPENHL_SPAWN_GRACE`'s. | `crates/server/src/conduct.rs` (`transit_gate`) |
| `OPENHL_ERROR_BACKDROP` | client | on | `0`: HL's centre error banner (refused casts, "Stunned", "Disarmed!", "You can't fly while knocked out", "You haven't learned Lumos yet") is bare small text over the world, as before (hard to read over a bright floor). On: its text gets the hint's dark backdrop (black at 55 %). | `crates/client/src/hlui/hud.rs` (`error_backdrop`) |

## rc167 gear rewards (HL names, rolled stats, source-gated quality)

Properties: `gear.rolls` (off switch for rolls, tier gating and swaps), `gear.drops`, `gear.stat_range`, `gear.defence_cap`, `gear.damage_cap`, `gear.fixed_tier`, `gear.overland_chest_tier` (docs/properties/gear.md).

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_GEAR_HL_NAMES` | server | on | `0`: the server's own lines (quest and challenge rewards, chat, letters, world boss loot) name a gear piece by its split id, as before ("Back 013 Legendary"). On: by HL's own name of the piece, HL's slot title when HL has none. | `crates/server/src/quests/model.rs` (`item_label`), `crates/server/src/gear.rs` (`label`) |

## rc168-gather first gold (2026-11-26, client + server, protocol unchanged, no store migration)

Notes: `scratch/notes/rc168-gather-protocol.md`. Property: `owlpost.shop_sales` (docs/properties/owlpost.md): at an owl
office gathered goods sell by owl to the shop that stocks them, through that shop's own buy-back.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_GUIDE_HARVEST_NODE` | server | on | `0`: a harvest step ("Harvest 3 plants or ingredients") and a brew step carry no marker, as before. On: the nearest node this player can pick now within 400 m (shared stock left, own regrowth over), and the nearest potion station. | `crates/server/src/quests/guide.rs` (`waypoint`), `gathering.rs` (`NodeGuide`) |
| `OPENHL_GUIDE_SELL_LEAD` | server | on | `0`: no "Sell at the Owlery" line. On: while gathered goods a shop buys by owl are carried and today's buy-back still pays, the line with the nearest owl office's marker ("Owl Post (Esc), then S" there); it takes the tracker right after a harvest step or when no quest step is tracked, never from an active starter step. | `crates/server/src/quests/guide.rs` (`sell_lead`), `quests/mod.rs` (`track_of`), `quests/econ_hints.rs` (`SellLead`) |
| `OPENHL_OWLPOST_SHOP_KEY` | client | on | `0`: no S (Sell) on the Owl Post page; goods sell only at a shop's counter. | `crates/client/src/hlui/owlpost.rs`, `hlui/vendor.rs` (`owl_shop_answer`) |

## rc169-accept launch fixes (2026-11-27, server, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc169-accept-protocol.md`.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_GUIDE_BLOCKED_FALLTHROUGH` | server | on | `0`: when the auto-tracked quest is blocked (the Hogsmeade trip without permission) and no starter step can be done, nothing is tracked (the guide's top line), as before. On: the next active quest that can be done, in the tracker's usual order (assignments before the day's tasks). | `crates/server/src/quests/guide.rs` (`tracked_quest`), `quests/model.rs` (`auto_track_where`) |
| `OPENHL_GARLICK_AUTO` | server | on | `0`: Garlick's first assignment ("Harvest 3 plants") waits in the journal to be accepted, as before. On: it starts itself once "The Floo Network" is done. | `crates/server/src/quests/content.rs` (`assignments`) |
| `OPENHL_JOIN_SAFE` | server | on | `0`: a character restored at login can be hit by creatures while its client loads, as before. On: creature hits are cancelled until the player moves 1.5 m, attacks, or 60 s pass (`conduct::JoinHold`). Off with `OPENHL_TRANSIT_SAFE=0` too. | `crates/server/src/conduct.rs` (`JoinHold`, `transit_gate`), `persist.rs` |
| `OPENHL_GUIDE_LESSON_MARKER` | server | on | `0`: during a running lesson "Attend a class" keeps a marker on the next class, as before. On: no marker until the lesson ends. | `crates/server/src/quests/guide.rs` (`waypoint`) |
| `OPENHL_GUIDE_SUNK_FOES` | server | on | `0`: a fight marker can follow any hostile body. On: a body more than 15 m below where it spawned (falling through the world) is ignored. | `crates/server/src/quests/guide.rs` (`sunk`), `quests/mod.rs`, `enemies.rs` (`EnemyBrain::home`) |

## rc170 first-session leftovers (2026-11-27, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc170-first-protocol.md`.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_GUIDE_KEY_PATIENCE` | server | on | `0`: "Catch a Daedalian Key" keeps the tracker until a key is caught, as before. On: 5 real minutes after the step began (its quest's prerequisite completed), while the player is not chasing a key, the tracker treats it like a step that must wait and moves on (Garlick's harvest); the step stays active in the journal, and a player who tracks it keeps it. | `crates/server/src/quests/guide.rs` (`key_step_stale`, `tracked_quest`) |
| `OPENHL_GUIDE_KEY_CHASE` | server | on | `0`: while chasing a key the marker stays where the key waited, as before. On: it points at the key's cabinet (`flykeys::FlyingKeys::chased_by`). | `crates/server/src/quests/guide.rs` (`waypoint`), `quests/mod.rs`, `flykeys.rs` |
| `OPENHL_GUIDE_NODE_LEVEL` | server | on | `0`: a harvest marker picks the nearest ready node in a straight line, as before. On: height beyond 4 m counts 4 m of walking per metre (`gathering::walk_cost`). | `crates/server/src/gathering.rs` (`NodeGuide::nearest_ready`) |
| `OPENHL_GUIDE_LESSON_TRACK` | server | on | `0`: during a lesson the tracker keeps the quest step (and its marker), as before. On: "<Subject> lesson / catch-up / exam" and "Stay to the end", no marker. | `crates/server/src/quests/guide.rs` (`lesson_track`), `quests/mod.rs` (`track_of`), `school/lessons.rs` (`Lessons::running`) |
| `OPENHL_LESSON_CREATURE_SAFE` | server | on | `0`: creatures can hit a student in a lesson, as before. On: creature hits on a student in a running lesson are cancelled (`conduct::lesson_gate`). Off with `OPENHL_LESSON_PROTECT=0` too. | `crates/server/src/conduct.rs` |
| `OPENHL_GUIDE_NEAR_FOES` | server | on | `0`: a fight marker with nothing awake picks the easiest sleeping group up to 300 m beyond the nearest, as before. On: the easiest group within 150 m; with none, the nearest cleared group within 150 m waiting to respawn; only then the old rule. | `crates/server/src/quests/guide.rs` (`waypoint`), `enemies.rs` (`Enemies::overland_respawns`) |
| `OPENHL_TRACKER_TITLE_LINE` | client | on | `0`: the tracker's quest title wraps at HL's 365 design units, as before. On: it stays on one line. | `crates/client/src/hlui/questhud.rs` (`build`) |

## rc171 render fixes (2026-11-27, client only, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc171-render-protocol.md`.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_DUNGEON_FOG_PLACEMENTS` | client | on | `0`: a dungeon's ground fog boxes (`MI_VolFog_3D_*`) are matched against the Overland's `BP_GroundFog` placements, as before (a dungeon shares the Overland's frame, so Overland banks inside a dungeon box gave it their parameters: 13 of Cav_Dungeon_06's 23 boxes). On: a separate world matches its own levels' placements, read in the background on arrival. | `crates/client/src/render/groundfog.rs` (`Data::cards_for`, `adopt_box`) |
| `OPENHL_QUEST_COMPLETE_CLOUD` | client | off | `1`: the Quest Complete card keeps HL's smoke cloud (`WinCloud`), which we draw as a solid white oval, as before. Off: the cloud is left out. | `crates/client/src/hlui/questhud.rs` (`pops`) |

## rc171-play key chase, stall screen (2026-11-27, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc171-play-protocol.md`.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_FLYKEY_FAR_NOTICE` | server | on | `0`: a slap from further than `flyingkeys.slap_reach_m` from the lock is dropped without a word, as before. On: the claimer is told "Too far from the lock (N m): get within 4 m to slap the key.", at most every 4 s. | `crates/server/src/flykeys.rs` (`far_notice`, `receive_slaps`) |
| `OPENHL_GUIDE_KEY_LEVEL` | server | on | `0`: "Catch a Daedalian Key" points at the nearest key not yet caught, as before. On: the nearest key whose cabinet's keyhole is within 3 m of the height it waits at (`guide::KEY_LEVEL_M`), and only with none of those the nearest key. Property change in the same pass: `flyingkeys.claim_timeout_s` default 30 -> 60 (set it to 30 for the old timing). | `crates/server/src/quests/guide.rs` (`waypoint`, `key_level`), `flykeys.rs` (`FlyingKeys::waiting`) |
| `OPENHL_FLYKEY_BANNER` | server | on | `0`: the chase's lines ("A flying key! Follow it to its cabinet.", "Slap the key into the lock when it lines up.", "got away", "Caught!", the house chest's) reach only the client's log, as before (a `ServerNotice` is never drawn). On: they also go out as the HUD's progress line, headed "Daedalian Keys". | `crates/server/src/flykeys.rs` (`banner`, `say`) |
| `OPENHL_VENDOR_RARITY_INSIDE` | client | on | `0`: the gear rarity word on the shop / stall details panel sits flush with the panel's outer left edge, half of it on and past the frame (HL draws a tab behind it there; this screen does not), as before. On: its slot starts 15 % of the panel's width in, in line with the description. | `crates/client/src/hlui/vendor.rs` (`rarity_inset`, `details`) |
| `OPENHL_STALL_TITLE` | client | on | `0`: a stall the shop list doesn't name shows its id ("STALL:BEA") in the header, as before. On: "Bea's stall". | `crates/client/src/hlui/vendor.rs` (`shop_title`) |
| `OPENHL_BOT_SLAP_SD` | client (bots only) | 0.12 | Test tooling for the bot's `flykey` step: a scripted client's timing error (s, one standard deviation) when it slaps a key as a person does (`flykeys::BotHumanSlap`). Players are not affected. | `crates/client/src/flykeys.rs` (`slap_input`), `net/bot.rs` (`fly_key`) |

## rc172 castle floors (2026-11-27, client only, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc172-castle-protocol.md`.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_UNPARK_RESPECIALIZE` | client | on | `0`: a tier part that `lodpark` unparks gets only its `ViewVisibility` touched, as before. A part that parked while hidden (a room left behind) could come back shown, unparked and in range and still never be drawn: after a walk out of the castle's Central Hall and back, parts of the Viaduct Entrance floor and stairwell stayed undrawn and the owner saw through floors (rc171). On: its `Mesh3d` is touched too, so the renderer specializes, extracts and queues it again. Workaround on rc171 (no fix there): `OPENHL_LOD_PARK_HIDDEN=0` (hidden parts are not parked; clean in one run of the drive that reproduces it). | `crates/client/src/world/lodpark.rs` (`touch_render_instance`, `unpark_respecialize`) |

## rc173 castle interiors (2026-11-28, client only, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc173-castle-protocol.md`.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_INTERIOR_PRELOAD_M` | client | 15 | Metres. A castle room (any interior region) streams once the player or the lead point is this close to one of its volumes, on top of HL's own padding (0 for nearly every room). `0`: HL's padding only, as before: a room was asked for only when the player stood in it, and its tier took 2-8 s, so the player walked into rooms and looked down stairwells onto floors that did not exist yet. | `crates/client/src/world/areas.rs` (`interior_preload_cm`, `update`, `AreaIndex::containing`) |

## rc174 castle exposure (2026-11-28, client only, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc174-exposure-protocol.md`.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_AE_CATCHUP` | client | 4 | How many times faster the eye closes a large exposure gap. The volume's AutoExposure speeds and Bevy's exponential transition distance (1.5 stops) are scaled together, so the last 1.5 stops of any change (camera pans, a settled room) adapt as before and only big jumps are faster. Walking down the spiral stair into the Slytherin dungeon's volume (~7 stops), the view is within 2 stops of settled in about 0.4 s instead of 1 s. `1`: HL's speeds. Not switchable (a bug fix): after a curtain transit the eye kept the last snap frame's transition distance (400 x dt, 6-40 stops) and adapted purely exponentially at a fraction of HL's speed until the next transit, so the same stair took 3-5 s to show the dungeon. | `crates/client/src/render/postfx.rs` (`ae_catchup`, `catchup_speeds`, `apply_postfx`, `transit_exposure`) |

## rc175 Slytherin dungeon: room range (2026-11-28, client only, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc175-slytherin-protocol.md`.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_ROOM_RANGE` | client | on | `0`: the rc85-rc174 dark floor alone, and the meter clipped at the volume's `HistogramLogMax`. On, in the dark floor's scope (enclosed rooms, separate worlds): the meter reads bright pixels up to the fixed range's top; while a volume's `AutoExposureMaxBrightness` clamp holds the eye (the window meter is above it), the frame's median is never shown brighter than middle grey (the bias drops by at most the stops the clamp lifted; 9 stops/s); and when the floor is at its most and the median still shows under the floor code, the frame's log luminance is compressed around middle grey (at most 0.35, i.e. 1/gamma >= 0.65, via Bevy's colour-grading sections) so the dark part rises without the lit part blowing out. Rooms as dark as HL designs them (meter under the clamp) and frames whose middle already shows are untouched. Slytherin dungeon stairs (clamp EV100 1, stairs meter ~7): white (luma 218) -> 120; the stair landing above: the room below black (p50 0) -> dim but readable (p50 2, p90 11); Great Hall, Central Hall, Library, the viaduct bridge, Lower Grand Staircase and the Slytherin common room unchanged. | `crates/client/src/render/postfx.rs` (`update_dark_floor`, `room_ceiling`, `room_squash`, `squash_section`, `apply_postfx`), `crates/client/src/render/meter.rs` (`set_clamp_max`) |

## rc175 near pop-in (2026-11-28, client only, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc175-stream-protocol.md`. A tier is *near* when its stream load priority is under `OPENHL_NEAR_LANE_M` (the room the player is in, the rooms behind the door ahead, regions that close to the player or the lead point). The `tier ... ready` line now says `queued` (ms waiting for a loading slot) and `(near)`; a `stream near:` line every 30 s gives the near loads' median / worst time and the near tiers still waiting; the `texstream:` line gives `near (<= 8 m): textures, short of wanted (by the pool), longest short`.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_PREPARE_TIME_ONLY` | client | on | `0`: a tier's Prepare step (glb walk, no entities) again needs the frame's entity budget too. Then a big room spawning first (its 100-500 entities a frame) left every other tier stuck in Prepare, still holding its loading slot, so the rooms after it could not even start parsing (owner 11-28: `hwi_northhall_int` queued 15.6 s at 0 m, `hw_clocktowercourtyard` 13 s at 24 m). On: Prepare is bounded by the frame's time budget only. | `crates/client/src/world/tier.rs` (`progress`, `prepare_step`, `Budget::time_left`) |
| `OPENHL_NEAR_LANE_M` | client | 60 | Load priority (m) under which a tier is near. Near tiers may start parsing beyond the tier's `max_loading` slots (up to 2 more), so far tiers holding every slot (a castle exit asks for ~70 far-foliage regions at once) no longer hold up the room you walk into. `0`: no near lane, and no near spawn bonus. | `crates/client/src/world/tier.rs` (`TierSettings::near_lane_m`, `progress`) |
| `OPENHL_NEAR_SPAWN_PER_FRAME` | client | 400 | Entities a frame that only near tiers may spend on top of the paced cap (HL's `s.PriorityLevelStreamingActorsUpdateExtraTime` for high-priority levels). On foot the paced cap sits at its 100 floor whenever frames run over 25 ms, so a 20k-entity room took 220 frames (owner: the library 12.5 s). `0`: off (near tiers share the paced cap). | `crates/client/src/world/tier.rs` (`TierSettings::near_spawn_bonus`, `progress`) |
| `OPENHL_TEX_NEAR_KEEP_M` | client | 8 | Textures an on-screen instance within this many metres uses keep their wanted mips while the pool is short: every other texture gives up to 3 levels first (after the off-screen ones' 2), then the old shared level-by-level sweep. `0`: the old sweep (a near wall lost a level in every round like everything else; owner 11-28 at a 1000 MiB pool, 2.2 GB wanted). | `crates/client/src/texstream.rs` (`near_keep_m`, `fit_pool`, `plan_step`) |

## rc175 distant flicker (2026-11-28, client only, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc175-lod-protocol.md`. A `stream: churn over N s` line every 60 s (when anything switched) gives the region switches, those back to their previous representation within 10 s, and the downgrades the exit hold cancelled.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_LOD_EXIT_HOLD_S` | client | 3 | Seconds. A region's downgrade (detail -> proxy -> none) applies only once it has been wanted that long without a break; upgrades apply at once. Never held: the interior far drop and the VRAM shed, transition curtains, scheduled meals, interior rooms and shell swaps. `0`: every downgrade at once, as before (a flight lead point swinging in a turn, a wing volume edge or the mount scale easing swapped far features, wings and tiles detail <-> proxy <-> none and back within seconds). | `crates/client/src/world/stream.rs` (`lod_exit_hold_s`, `hold_downgrade`, `choose_tiers`) |
| `OPENHL_FAR_PROXY_BAND` | client | on | `0`: a feature / town drops its proxy the moment it is past 2 km. On: one already drawn keeps it to 2.1 km (at exactly 2 km, Feldcroft from the castle flipped proxy <-> none every few seconds). | `crates/client/src/world/areas.rs` (`far_proxy_m`, `want_for`) |
| `OPENHL_SHELL_EXIT_HOLD_S` | client | 5 | Seconds. A shell (castle / Hogsmeade HLOD) the player was inside counts as inside until every interest point has been beyond its exit distance that long. `0`: leave at once (the flight lead point swinging over Hogsmeade's 500 m trigger swapped its 56 regions for the HLOD shell and back). | `crates/client/src/world/areas.rs` (`shell_exit_hold_s`, `shell_still_inside`, `update`) |
| `OPENHL_INTERIOR_DROP_EXIT_S` | client | 3 | Seconds outdoors before the interior far drop ends. `0.5`: the old hold; the camera's shelter flips at every doorway and airlock, so the drop went OFF / ON every 4-6 s and 5-96 regions went back to detail and were released again each time. | `crates/client/src/world/stream.rs` (`interior_exit_s`, `InteriorFarState::update_for`) |
| `OPENHL_DROP_RETURN` | client | on | `0`: indoors a region the far drop released stays released for the whole indoor stay (the memo), even after the player walks up to it. On: one box per region and a return band, as the VRAM shed outdoors: within 150 m of the player's position it never drops, and a released one returns inside 120 m. | `crates/client/src/world/stream.rs` (`drop_return`, `shed_far_now`, `choose_tiers`) |

## rc176 level dither (2026-11-29, client only, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc176-fade-protocol.md`. A region tier arriving while the world is on screen spawns held (drawn, dithered fully away, no shadow), then fades in over HL's `LevelStreaming.DitherTransitionTime` (0.3 s) once complete and shown; the region's previous tier stays drawn and fades out from HL's `LevelStreaming.DitherOutBias` (0.9 of the fade-in), then unloads. A region going to no tier fades its tier out first. Never behind a transition curtain, under the VRAM far-tier shed, or for interior rooms. Shadows are not dithered: they switch once, when the old tier starts fading. A `fade: over N s` line every 60 s (when anything faded) gives the fade-ins, fade-outs and part writes. Vendored: `vendor/bevy_pbr` (`OpenhlMeshFade`, see the note for the file list).

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_LOD_FADE_S` | client | 0.3 | Seconds a tier swap takes to dither (read once; clamped to 4). `0`: no fades, every tier part spawns as before (hard swaps: the new version appears and the old one goes in one frame, a region going to none vanishes, unranged parts keep Bevy's no-dither shader variant). | `vendor/bevy_pbr/src/render/mesh.rs` (`OpenhlMeshFade`, `openhl_lod_fade_s`), `vendor/bevy_pbr/src/render/mesh_functions.wgsl` (`openhl_fade_level`, `openhl_fade_casts_shadow`), `crates/client/src/world/fade.rs`, `crates/client/src/world/tier.rs` (`Tiers::start_fade_in`, `fade_out`, `release_fading`, `release_retiring`, `PartSpawn::spawn`), `crates/client/src/world/stream.rs` (`choose_tiers`) |

## rc176 VRAM return (2026-11-29, client only, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc176-vram-protocol.md`. Freed video memory now goes back to the driver: the GPU allocator (vendored `gpu-allocator` 0.28.0, Vulkan) packs new allocations into its fullest blocks and gives allocations of 1 MiB or more a block of their own, mesh slabs are compacted up to 70 % live, and a texture-pool cut is judged by the allocator's texture side once it has had time to free. A `vram split:` line every 10 s (every 2 s for 30 s after a pool change) gives shared blocks (reserved / used / textures / free, blocks under 25 % used), own blocks (textures / mesh slabs / other), staging, mesh slab occupancy (buffers / live / high-water), driver minus allocator, and live memory objects. Each switch is read once.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_VK_BLOCK_FIT` | client | on | `0`: gpu-allocator's stock block order (newest block first). On: the fullest general block that can take the allocation first, so lightly used 4 MiB blocks drain and are freed. | `vendor/gpu-allocator/src/vulkan/mod.rs` (`openhl_block_order`, `MemoryType::allocate`) |
| `OPENHL_VK_OWN_BLOCK_KIB` | client | 1024 | Allocations of at least this many KiB (and a quarter of a block) get their own `vkDeviceMemory`, so freeing one returns it at once instead of leaving a hole that pins a shared block. Stops above 2500 live memory objects (Windows drivers allow 4096). `0`: stock (own blocks only above the block size). | `vendor/gpu-allocator/src/vulkan/mod.rs` (`openhl_own_block`, `OPENHL_DEVICE_MEMORY_OBJECTS`) |
| `OPENHL_MESH_COMPACT_OCC` | client | 0.7 | Mesh slabs whose live data fills at most this share are compacted (one every 30 frames; the gain a compaction needs shrinks to match, never under 10 %). `0.5`: before rc176. Range 0.1-0.9. | `crates/client/src/render/vram.rs` (`VramPlugin::build`) |
| `OPENHL_VRAM_CUT_JUDGE` | client | textures | `total`: a texture-pool cut is judged 4 s after it drains by the whole allocator's use (meshes loading meanwhile made effective cuts read as "freed nothing", and the pool was held at its floor). Default: by the textures' own blocks plus the shared blocks; an effective cut is accepted at once, one still freeing gets up to 20 s, and no further cut is made while one is being judged (unless our own 85 % of the card is passed). | `crates/client/src/render/vram.rs` (`cut_measure`, `cut_judgement_due`, `texture_reserved_mib`, `guard`) |
| `OPENHL_VRAM_DRIVER_BUDGET_MIB` | client | unset | Tester knob: the driver's VRAM budget (`VK_EXT_memory_budget`) reads at most this many MiB, to reproduce a desktop that holds more video memory (the owner's 8 GB card gave the game ~6.6 GB). | `crates/client/src/render/vram.rs` (`driver_budget_mib`) |

## rc179 Hufflepuff barrel entrance (2026-11-29, client + server + bots, protocol unchanged, no store migration, no property, GATHER_VERSION 8)

Notes: `scratch/notes/rc179-huff-protocol.md`. Mesh sidecars carry `collision.body` (`simple`, `complex_as_simple`, `complex_only`, `no_simple`), read from the mesh's BodySetup (hlassets `export::mesh::BodyKind`). HL's project default is `CTF_UseSimpleAsComplex`, so a mesh without `AggGeom` shapes and without its own trace flag has no cooked collision at all (its cooked physics is an empty container): nothing in HL meets it. Our trimesh fallback made those render triangles solid; the Hufflepuff barrel tunnel was sealed by one of them (`SUB_SealedDoor_INT:SM_HW_SD_SealedDoor_Ceiling_1`, from the tier below). GATHER_VERSION 8 re-gathers every tier once; pooled sidecars from older gathers get `body` added in place (BodySetup only, `world::upgrade_sidecar_body`). A sidecar without `body` collides as before.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_NO_SIMPLE_COLLISION` | client + server + bots | off | `1`: trimesh fallbacks of meshes HL cooked no collision for (`body: no_simple`) collide again, as before rc179 (the Hufflepuff barrel tunnel is sealed again). Off (default): they never collide. `complex_only` meshes (an explicit `CTF_UseSimpleAndComplex`: HL cooked their triangles, e.g. the Hogsmeade shops' floors and stair collision) and everything with shapes or complex-as-simple keep colliding. Tests `meshes_without_simple_collision_never_collide`, `col_mesh_proxy_falls_back_to_the_glb_trimesh`, `hufflepuff_barrel_tunnel_is_walkable_both_ways`; `shared/examples/passage_audit.rs` `OPENHL_AUDIT_FLOORS` / `OPENHL_AUDIT_POINTS` audit it. Set it the same on server and clients. | `crates/client/src/world/colliders.rs` (`no_simple_collision`; compiled into `shared::worldcol` too), `crates/shared/src/worldcol.rs` (`read_sidecar`), `crates/client/src/world/tier.rs` (`read_sidecar`), `crates/hlassets/src/export/mesh.rs` (`BodyKind`) |

## rc180 portraits (2026-11-29, client + server, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc180-paint-protocol.md`. Owner rc178: the Fat Lady stood on the floor beside her frame; some paintings flickered or never moved.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_NPC_PORTRAITS_STAY` | server | on | `0`: HL's painted characters (`Registry.SubtypeID` `PortraitCharacter` / `AmbientPortrait`: the Fat Lady, Sir Cadogan, the Librarian's portrait and 11 more with `Main` rows) join the population as walkers again, standing on the floor at their painting's station site (before rc180). On: they are not spawned; HL seats them inside the frame through the portrait Blueprint (`BP_StationPortrait_*`, `FlattenPercent`, frame mask), which we do not draw yet. Tests `painted_subtypes_are_not_walkers`, `painted_characters_stay_in_their_frames`. | `crates/server/src/population.rs` (`lives_in_painting`) |
| `OPENHL_CLAIM_MID_AS_PARENT` | client | on | `0`: a moving part's level copy is taken over only when its material name matches exactly (before rc180). Since render lead v29 the export names a placed MID `<parent>__mid<hash>` while the objects JSON names the parent, so 1,601 level copies were never taken over: every moving painting's canvas (1,054) left a static poster copy under the playing canvas (z-fighting flicker, or a still that never moves), and swinging lamps / floating lanterns / burnable webs left a static copy of their glass. On: `<parent>__mid<8 hex>` counts as `<parent>`. Test `a_painting_canvas_mid_copy_is_taken_over`. | `crates/client/src/objects/mod.rs` (`claim_material`) |
| `OPENHL_VIDEO_SLOT_KEEP` | client | on | `0`: the 10 playing portrait canvases are the nearest by distance alone (before rc180): canvases behind the camera hold slots while ones in view show the poster, and two canvases at equal distance trade a slot frame to frame (the loser snaps to its poster). On: canvases in view first; a playing canvas keeps its slot until a waiting one is 2 m closer and plays on 2 m past the 22 m radius. Test `playing_slots_go_to_canvases_in_view_and_stay_put`. | `crates/client/src/objects/video.rs` (`pick_playing`) |

## rc181 painted characters (2026-11-29, client only, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc181-portrait-protocol.md`. HL's portrait paintings (`VFX_BP_PortraitPainting_*`) seat their character (`EntityName`, `/Game/Data/CC/PortraitCharacter/DA_*`) at the frame's station (`BP_StationPortrait_*` / `BP_Station_CustomPortrait*`) playing that station's idles, flattened into the canvas (`FlattenPercent`) and cut to the frame mask. The client now does the same from the object layer: the 4 nearest portraits within 16 m and in view get their body (NPC look path, on-demand animation set `portrait_*`), flattened along the canvas normal and cut to the canvas in the avatar shader; the Fat Lady's hangs on her swinging frame.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_PORTRAIT_SITTERS` | client | on | `0`: portrait frames stay empty, showing only their painted background (rc180); no `portrait_*` animation sets are registered. On: see above. Tests `the_fat_lady_resolves_to_her_station_and_flatten`, `a_portrait_with_two_stations_takes_the_portrait_one`, `the_seated_body_is_flattened_into_the_canvas_and_cut_to_it`, `the_fat_lady_follows_her_door`, `portraits_come_to_life_near_and_in_view_and_stay_a_while`, `every_portrait_station_has_its_animation_set`, `portrait_systems_initialise_in_a_world`. | `crates/client/src/objects/portrait.rs`, `crates/client/src/appearance/avatar.wgsl` (`portrait_keep`, `portrait_normal`), `assets/animsets/portrait_*.ron` |

## rc182 far terrain shadow (2026-11-29, client only, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc182-light-protocol.md`. Owner rc180: at a low, clouded sun the far hillsides, cliffs and forest floor went black and turned normal when walked up to. Beyond the sun's last cascade the heightfield far shadow (WP-FL3, HL's far cascade / distance-field landscape shadow analogue) subtracted `albedo/pi x NoL x sun colour` from the lit colour, but the sun Bevy had added was much smaller (atmosphere transmittance at a 6° sun ~0.1-0.6 per channel, cloud cookie 0.02-0.15, Burley < Lambert at grazing angles), and in the cascade fade band it was taken off the cascade's own shadow again; the excess ate the sky / GI light and clamped to black. Now the subtraction is exactly the sun term Bevy applied (cookie, atmosphere, Burley, contact shadow) times `max(cascade - far visibility, 0)`, so the far shadow multiplies only the sun, as HL's does.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_HS_SUN_MATCH` | client | on | `0`: the pre-rc182 far-shadow loss (`hs_sun_loss`: albedo / pi x NoL x the sun's colour x (1 - visibility) x fade, no cloud cookie, no atmosphere, on top of the cascade shadow): far terrain and rocks go black at evening / overcast suns. On: `hs_sun_loss_pbr`. Tests `sun_match_escape_flips_the_constant`, `height_shadow_matched_loss_composes`. | `crates/client/src/terrain/heightshadow.rs` (`sun_match`, `shader_source`), `crates/client/src/terrain/heightshadow.wgsl` (`hs_sun_loss_pbr`), `crates/client/src/terrain/terrain.wgsl`, `crates/client/src/hlmaterial/layers.wgsl` |

## rc183 robe cloth mesh guard (2026-11-30, client only, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc183-ccglitch-protocol.md`. Owner rc182: a student hit by a spell "glitched out", a long thin spike of robe from his back to a point metres away. Not the reaction: the NPC mesh LOD (`npc_mesh_lod`, LOD0 to ~10 m, LOD2 to ~40 m) swaps a section's `Mesh3d` and leaves its `SkinnedMesh`, while robe cloth (`animdyn::cloth`, nearest 4 robes to 45 m) had swapped in its sim copy over a particle skin. The LOD0 / LOD2 mesh then drew under the particle skin; a hood's 32-57 particle joints against the robe's 110-joint skin left 300-577 hood vertices (and half a sleeve on two robes) indexing past it, and `bevy_pbr` read the next skin's matrices for them. Walking up to a robed student (LOD2 -> LOD0 at ~9 m), as when casting at one, showed it. Now a simulated primitive always draws the sim copy over its particle skin (the LOD's mesh is kept and given back with the original skin) and an unsimulated one never draws the copy. Player avatars have no mesh LOD and were not affected.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_CLOTH_MESH_GUARD` | client | on | `0`: the pre-rc183 swap (the sim copy goes on once, the build-time mesh comes back out of budget, mesh LOD swaps land under the particle skin: spikes off robed NPCs' hoods / sleeves). Test `mesh_lod_swaps_never_draw_under_the_particle_skin`. | `crates/client/src/animdyn/cloth.rs` (`mesh_guard`, `simulate_cloth`) |

## rc183 living castle (2026-11-30, server only, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc183-npclife-protocol.md`. Owner rc182: NPCs "doing wrong animations in wrong places / spawning the same character twice", pathing "a bit random". Each rule follows HL's own data (`Registry`, `Schedule_Overland`, `SocialStationActionChoices`, the placed stations); `/npcs audit` (server console) counts what a player would call wrong: duplicate named ids and names, bodies inside each other, look twins within 12 m, seated clips standing, station clips off their station, the planter loop where nothing is browsed, bodies on HL site markers, churn (a body back within 15 s of vanishing), by area and task.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_NPC_HL_ROSTER` | server | on | `0`: every Year 1-7 character but vendors is a student on the synthesized week (before rc183): HL's Year-carrying townsfolk (the Feldcroft Sallows, the Abrils, the Bickles, Sirona, Patrick Redding, Thaddeus Travers...), Professor Fig and the calibration extra sat Year 3 / 5 lessons in the castle, and HL's named students left their own places for lessons. On: only `Registry.SubtypeID` `Student` / `T3Student` / `Prefect` with a Year are students; a student with HL `Main` rows keeps them (one place all day, then gone) and the synthesized week stays for the rest. Tests `hl_roster_and_own_days`, `census_day`. The `openhl-schedules` plugin port predates it (parity test uses the old rule). | `crates/server/src/population.rs` (`hl_roster`, `is_hl_student`, `Population::load_roster`) |
| `OPENHL_NPC_HL_STATIONS` | server | on | `0`: station tasks from the class keywords alone, and HL's bare `BP_Station_C` site markers (`Area_HOG_Class_Astronomy`, mission anchors: 504 in 212 regions) are stations (before rc183). On: no body takes a site marker; HL's action per prop type: lone rails / stand spots / look-around / queue / fireside places are `Observe` (`Idle`: the idle with HL's idle breaks), shared ones a conversation, the planter loop only at shelves, window shops, displays, telescopes, planters, potion stations, `GroundEat` sits on the ground. Test `hl_station_actions_table`. | `crates/server/src/seats.rs` (`hl_station_actions`, `hl_station_task`), `population.rs` (`usable_station`) |
| `OPENHL_NPC_PLACE_EXCLUSIVE` | server | on | `0`: only the exact (station, slot) is exclusive (before rc183): two bodies stood on one point where HL stacks stations or a circle slot reaches the next station's place. On: no two held places closer than 0.45 m on one storey. Test `places_are_exclusive`. | `crates/server/src/stations.rs` (`places_exclusive`, `Stations::overlaps_held`) |
| `OPENHL_NPC_TASK_IN_PLACE` | server | on | `0`: a station's task plays wherever the body stopped (up to 2 m off, seated clips on a standing body) and `Browse` (the planter loop) is the fallback in the open (before rc183). On: a station clip only within 0.75 m of its place, seated ones only seated; otherwise talk with someone near or `Idle`. Tests `station_clips_stay_at_their_station`, `audit_counts_each_defect`. | `crates/server/src/population.rs` (`task_in_place`, `station_task_here`, `npc_tasks`) |
| `OPENHL_NPC_STAY_INSIDE` | server | on | `0`: someone who walked into an interior the server has no floor for was embodied again at once and walked into the doorway again (the same character vanishing and reappearing every few seconds; before rc183). On: they stay inside until the schedule moves them; a classroom seat within reach is sat on instead of going inside. | `crates/server/src/population.rs` (`stay_inside`, `embody`, `steer`) |
| `OPENHL_NPC_DOOR_TRICKLE` | server | on | `0`: everyone leaving an interior appears on its doorway point in the same frame (before rc183). On: one at a time, 1.2 s apart, each a step to the side. | `crates/server/src/population.rs` (`door_trickle`, `embody`) |
| `OPENHL_NPC_DISTINCT_LOOKS` | server | on | `0`: a crowd member's look is its id's hash (before rc183). On: the least-repeated face and hair among NPCs within 12 m, from re-rolls of the same capped variety (no new textures). Test `look_keys_tell_twins`. | `crates/server/src/population.rs` (`distinct_looks`, `look_key`, `crowd`) |
| `OPENHL_NPC_CLONES_DUTY_ONLY` | server | on | `0`: the curfew watchers' extra prefects (`Generic<House>Prefect<Boy/Girl>#2/#3`, not HL characters, sharing the generic prefect's name) keep a student's day and walk about in daylight (before rc183). On: they have a body only on a night patrol. Test `prefect_copies_only_on_duty`. | `crates/server/src/population.rs` (`clones_on_duty_only`, `off_duty_clone`) |
| `OPENHL_NPC_STAY_PUT` | server | on | `0`: a named NPC with no free station walks to a random point of its location every 25-45 s (a third of the time even with a partner at hand; before rc183). On: joins someone standing near for a chat, else stands where it is. | `crates/server/src/population.rs` (`stay_put`, `use_stations`) |

## rc183 load time (2026-11-30, client only, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc183-load-protocol.md`. Owner rc182: "it took a long time" (Play to playable 250.9 s). 210 s of it was the loading screen's pipelines gate on cold `layers.wgsl` variants (rc182 edited the shader; ~2.6 s each in the driver, two at a time under the vendored RC36 cap, which the client cannot raise for the loading screen alone: a vendored proposal, not applied). Every launch, the menus streamed the world around the world's start while the online character spawned where it logged out, so its room and neighbours loaded after Play (10-25 s in five of six owner sessions). The owner's pipeline cache file (561 MiB) is over the vendored 512 MiB cap: the next launch would have started it empty. Startup now logs `startup:` lines for the phases before the app's logger.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_LAST_SPOT` | client | on | `0`: the launcher's menus stream the world (and park the menu body) around the world's start, as before. On: in game (online, Overland) the local player's feet go to `<home>\last_spot.ron` every 10 s when moved and at exit; at the next launch, when PLAY will use the same character online, the menus' initial set and parked body go there, so the server's placement finds its room loaded. A wrong guess (another server, the character moved by the server) costs what the start costs. Measured (character saved ~250 m from the start): Play to playable 10.0 / 11.1 s on, 14.3 / 16.4 s off. Log `launcher: the world loads behind the menus around ...`. Tests `guess_needs_online_and_the_same_character`, `saves_when_moved_and_due_or_exiting`, `spot_round_trips_through_ron`. | `crates/client/src/launcher/lastspot.rs`, `launcher/frontend.rs` (`FrontEndPlugin`, `park_at_start`), `world/direct.rs` (`in_separate_world`) |
| `OPENHL_EARLY_PREP` | client | on | `0`: the launcher's prep (install containers, world index) starts once the app is built. On: it starts before `play::build`, so the world streams behind the menus as soon as the first frame runs (no measurable change on a warm start, where prep takes ~0.4 s; the owner's rc182 prep took 1.5 s after the first frame). | `crates/client/src/launcher/frontend.rs` (`run`, `early_prep_enabled`), `launcher/prep.rs` |
| `OPENHL_PIPELINE_CACHE_CAP_AUTO` | client | on | `0`: the vendored pipeline cache cap stays 512 MiB. On: with 24 GB RAM or more the client sets `OPENHL_PIPELINE_CACHE_MAX_MIB=2048` at process start (unless set), so a cache that grew past 512 MiB is kept instead of started empty (every pipeline the driver's own cache dropped then compiles cold behind the loading screen). Test `pipeline_cache_cap_follows_ram`. | `crates/client/src/render/adapter.rs` (`pipeline_cache_cap_mib`, `apply_pipeline_cache_cap`), `main.rs` |
| `OPENHL_PIPELINE_SAVE_EXIT` | client (+ vendored `bevy_render`) | on | `0`: the pipeline cache file is saved only by the periodic save (at most every 15 s when idle, every 120 s while compiles never stop), so whatever compiled after the last one is lost at exit and compiles again next launch (1.0.8 laptop: 135 slow compiles on a second launch). On: every exit path (`AppExit`, `release::session::end`, i.e. a clean exit, a panic and the watchdog's exits 4/5/6 before `process::exit`) saves it once, on a side thread waited for at most 2 s (a periodic save in flight is waited for, never two writes at once; past 2 s the process exits and the file keeps its last save, written `.tmp` + rename), skipped when nothing compiled since the last save or when the RAM and page file left can't hold two copies of the cache plus 128 MB (an allocation failure would abort). Refreshes the `.variants` list beside it. Logs `pipeline cache: at exit: saved N KiB in M ms` or `... not saved (nothing new / no cache / timed out ... / too little memory ... / failed ...)`, then the `pipeline cache: at exit (...)` summary. Tests `the_exit_save_runs_once_and_only_when_needed`, `the_exit_save_waits_checks_memory_and_writes_whole` (`crates/client/src/perf.rs`). | `vendor/bevy_render/src/render_resource/pipeline_cache.rs` (`openhl_pipelines::save_now`, `openhl_pipelines::exit`), `crates/client/src/release/session.rs` (`end`), `crates/client/src/perf.rs` (`save_pipelines_on_exit`) |

## rc184 seats and hall load-in (2026-11-30, server (+ shared), protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc184-seats-protocol.md`. Owner rc183: "students in the great hall are sitting in the table and facing the wrong way, it also took them like 30s to load in". A station marker's transform is its blueprint's actor root, and HL's character there does not face the actor's +X: chair, desk, sofa, bar, rail and wall stations face its local +Z (UE +Y); the Great Hall's bench places and the classroom double desks its -X (their point is under the table edge; HL's seated clips put the hips 0.4 m behind the feet, on the bench). Reading +X sat all 192 diners inside the table with their backs to the food and every chair sitter sideways (614 of 625 judged castle seats, 47 of 47 in Hogsmeade). The load-in wait was the crowd's "wait for the place's markers" rule: ~10 regions over the Great Hall never load markers (off-season variants, meal food levels), so every row waited its full 20 s and then one 12-body pass per 20 s.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_NPC_STATION_FACING` | server, shared | on | `0`: a station's character faces the actor's +X with its feet on the marker point (before rc184: diners inside the Great Hall tables facing away, chair sitters sideways, rail pairs one behind the other). On: `shared::ambient::station_pose`: local +Z, -X for `*Table_GreatHall*` / `StationDesk2P` / `Desk_BeforeClass_2P`; where a seat mesh is the station point (chairs, benches, stools, sofas, single desks, drinking tables) the feet go 0.4 m in front so the hips land on the seat. Tests `station_pose_faces_hl_character`, `great_hall_seats_face_the_tables`, `castle_seats_face_their_furniture` (real world: `OPENHL_TEST_WORLD` or the newest local cache); `openhl-server seats census` prints the per-place audit. | `crates/shared/src/ambient.rs` (`station_pose`), `crates/server/src/stations.rs` (`marker_station`), `seats.rs` (`facing_audit`) |
| `OPENHL_NPC_FILL_AHEAD` | server | on | `0`: a crowd row with a place waits until every region over its centre has loaded markers, at most `npc.crowd_station_wait_secs` (20 s), and the wait starts again after each pass (before rc184: the Great Hall's diners 18-20 s after the player came within `FillDistance`, the rest 20 s later). On: a row whose place already has stations fills at once (12 bodies per 0.5 s pass); regions whose markers never load (off-season variants, `SUB_Meal_*`, tiers nothing materialises) don't count; one wait per row; markers load smallest region first among equally near ones and never for an off-season variant. | `crates/server/src/stations.rs` (`fill_ahead`, `never_loads`, `settled_at`, `load_near`), `population.rs` (`crowd`) |
| `OPENHL_NPC_CLASS_SEATS` | server | on | `0`: a classroom seat (a desk / chair / bench mesh near a classroom, `Seats::take`) faces its location's yaw (HL `Locations.ZRot`: near world +X in every classroom) with the feet on the mesh origin, and two in three sitters hold the plain seat pose `sit_loop` (`STU_STN_SIT_Desk_BeforeClass_BookRead`, authored turned round): students knelt in front of chairs or lay across desks (before rc184). On: the seat faces where its mesh says (away from a backrest, a desk's built-in seat toward its top) with the hips on the seat, and its sitter holds HL's desk clip `task_read` (`HUM_STN_SIT_TableChair_Read`); only upright seat meshes on the classroom's floor with nothing piled on them count (a heap of tilted chairs beside Transfiguration, `hwi_dada_1_int`, seated students in mid-air and on the floor among the junk). Test `classroom_desks_face_their_tops`. | `crates/server/src/seats.rs` (`class_seats_on`, `seat_pose`, `read_seats`, `Seats::face`), `population.rs` (`embody`, `npc_tasks`) |

## rc185 load time: startup and fast travel (2026-11-30, client + one owner-approved vendored patch + one server console command, protocol unchanged, no store migration, no property)

Notes: `scratch/notes/rc185-load-protocol.md`. Owner 1.0 ask: "optimise loading the game on startup/fast travel". The loading screens' and the transit curtain's gates are unchanged (what the player sees when they lift); only the work behind them runs wider or stops waiting for rooms nobody looks at. Floo levers that measured no gain or a loss (map-selection prefetch, prefetch during the flame, releasing unused textures behind the curtain) were taken out again; see the notes.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_PIPELINE_LOAD_CONCURRENCY` | client (+ vendored `bevy_render`) | on (the async compute pool's threads) | `0`: render pipelines compile at most RC36's 2 at once everywhere (rc184: a shader-changing release spent minutes on "Preparing shaders"). `N`: N at once. On: while nothing is played (launcher menus / creator, a loading screen, a transit curtain) up to the async compute pool's threads compile at once (half of them, at least 2, while the world's initial set is still loading: the compiles share that pool with tier parsing) (`openhl_pipelines::set_load_cap`, `// OpenHL:` in `vendor/bevy_render/src/render_resource/pipeline_cache.rs`); in game the load cap is 0 and RC36's cap (`OPENHL_PIPELINE_CONCURRENCY`) applies again. Log `pipelines: ... render pipeline compiles at once`. Test `load_cap_only_while_nothing_is_played`. | `crates/client/src/loadscreen.rs` (`load_concurrency`, `load_cap_for`, `pipeline_load_cap`), `vendor/bevy_render/src/render_resource/pipeline_cache.rs` (`LOAD_CAP`, `set_load_cap`, `effective_cap`, `render_at_cap`) |
| `OPENHL_AREAS_WHY` | client | off | `1` (diagnostic): whenever rooms join the area streamer's wanted set, one `areas why:` line names the source of each (player / lead volumes, camera room, inside, door) with the interest points. | `crates/client/src/world/areas.rs` (`areas_why`, `update`) |
| `OPENHL_SHADER_SALT` | client | off | Test runs only: `1`..`999` moves the far terrain shadow's march limit by that many mm (`terrain/heightshadow.wgsl` `HS_MAX_M`, invisible), which changes the compiled code of every terrain / layers pipeline importing it: what a release that edits a shared shader does to the driver's pipeline cache (each salt compiles cold once). Used to measure `OPENHL_PIPELINE_LOAD_CONCURRENCY`. Test `shader_salt_changes_only_the_march_limit`. | `crates/client/src/terrain/heightshadow.rs` (`shader_salt`, `salted`) |
| `OPENHL_AREAS_LEAD_HOLD` | client | on | `0`: the area streamer's lead point (`player + velocity x 1.5`) follows the velocity estimate under the launcher's menus and loading screen too (rc184). There the body only moves by being placed: PLAY's placement at an indoor logout spot read as a ~15 m/s heading and put the lead point 24 m away in the next rooms (the owner's rc184 session at the Great Hall flame and run I1on: `hwi_quadsouthhall_int`, `hwi_sealeddoor_int`, the Deathday dungeon, the Grand Staircase airlock), which the near-tiers gate then waited for. On: no velocity while `Readiness` is held or not playable, so the lead point stays on the body. Test `lead_point_holds_while_nobody_can_move`. | `crates/client/src/world/areas.rs` (`lead_held`, `update`) |

Server console (no variable): `/floo discover <name> <point|all>` makes a Floo flame (or all of them) known to a player as if visited (load-time tests seed bot characters, which the server never persists). Test `console_discover_names_one_point_or_all`. `crates/server/src/floo.rs` (`console`, `push_command`), `main.rs`.

## Community servers, server pages and openhl:// links (2026-12-01, client + server HTTPS API, protocol unchanged, no store migration, one property)

| Variable / property | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_COMMUNITY` | client (launcher) | on | `0`: no community servers in the server list (the realms, saved servers and direct connect are unchanged). Off too whenever the realms service is (`OPENHL_REALMS=0` or an empty URL). | `crates/client/src/launcher/directory.rs` `enabled` |
| `OPENHL_LINK_HANDOFF` | client (launcher) | `<OpenHL home>/join-link.txt` | (not a 0/1 switch) the file a second `openhl.exe` started with an `openhl://` link writes for the open launcher (tests). | `crates/client/src/launcher/link.rs` `handoff_path` |
| `server.country` (property) | server | `""` | Two capital letters (ISO 3166-1 alpha-2): `/v1/health` reports it as `country` and the launcher shows its flag. Empty or anything else: not reported. | `crates/server/src/main.rs` `server_tuning::COUNTRY`, `auth/http.rs` `country` |

## OpenHL accounts and join tickets (2026-12-01, client + server HTTPS API, protocol unchanged, store schema 22, four properties)

Design: docs/design/accounts.md (the contract), docs/design/launcher.md "OpenHL account and join tickets". `--auth` takes
`openhl` (the default on a non-loopback `--bind` and with `--public`), `local` (`accounts` is its old name) or `dev`.
After 1.0.7 the launcher signs in to `openhl` servers only (docs/design/login.md "Game servers"). Since 2026-12-05
`--auth` takes `openhl` or `dev` only: `local` and `accounts` stop the server ("servers use OpenHL sign-in"), and the
password, recovery and claim routes, `/resetpassword`, `/admin claim` and `openhl play --account` are gone.
Store migration 22 adds `accounts.openhl_sub` (unique where set) and `sessions.bind_ip`. Plugins can't set `auth.*`.

| Variable / property | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_ACCOUNT_FILE` | client (launcher) | `<OpenHL home>/openhl_account.json` | (path override, tests) where the OpenHL sign-in token lives, sealed with DPAPI; replaced on every refresh, removed on Sign out, Delete account or when the service ends it. Never a password. `OPENHL_REMEMBER_SESSION=0`: not written or read. | `crates/client/src/net/openhl.rs` `path`, `CentralAccount::{save, load}` |
| `auth.ticket_ip_check` (property) | server | `true` | `false`: a ticket whose `ip` differs is taken from a loopback or private peer on any server (a server bound only to loopback / private addresses always allows that). A public peer must always match. | `crates/server/src/auth/mod.rs` `tuning`, `auth/http.rs` `checked_ticket` |
| `auth.reject_banned` (property) | server | `true` | `false`: tickets with an OpenHL network ban are taken; `/status` and `/bans` show who. `/ban allow <name>` lets one player in while it is on. | same |
| `auth.service_url` (property) | server | `shared::account::SERVICE_URL` | Where the ticket keys are fetched (`<url>/v1/keys`, cached 1 h; on an unknown `kid` at most once a minute). Empty: never fetched (only built-in and `auth.trust_key` keys). Restart. | `crates/server/src/auth/ticket.rs` `service_fetch`, `main.rs` `openhl_verifier` |
| `auth.trust_key` (property) | server | `""` | Development only: one more ES256 key, as `directory-local.py --print-key` prints it. Restart. | `auth/ticket.rs` `parse_trust_key` |

## Economy consistency pass (2026-12-01, server only, protocol unchanged, no store migration, no new property)

Code, design docs and the player guide now agree on Market Day, dungeon gold and exam enrolment (docs only for
those three). Two gold rules changed: the happening goal-gold cap counts per account, and paying Cash on Delivery
follows the 5-hour galleon rule. The day book keeps the
count as the tally `hgoal` on the account's day row (rc107 used `hgoal.<character>`; no migration, old keys lapse
with their UTC day).

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_COD_GOLD_GATE` | server | on | `0`: a character with fewer than `owlpost.gold_min_playtime_h` (5) hours played may pay Cash on Delivery (before: a fresh character could send any sum to anyone for one junk parcel, past the gate on galleons by owl and in the trade window). On: collecting a COD letter is refused with when galleons unlock; the letter waits or can be sent back. Test `sending_rules`. | `crates/server/src/owlpost.rs` (`cod_gate`, `Collect`) |
| `OPENHL_HAPPENING_GOAL_PER_ACCOUNT` | server | on | `0`: `quests.happening_goal_daily_max` counts per character (rc107), so each character of an account takes its own two goals' gold a day. On: per account, every character together, like every other daily gold cap. Test `goal_gold_cap_is_per_account`. | `crates/server/src/quests/happenings.rs` (`goal_gold_per_account`, `settle_goal_rewards_with`) |

## Loom-sink pass (2026-12-02, server only, protocol unchanged, no store migration, two properties)

While the Room of Requirement is closed, the Enchanted Loom works at Gladrags Wizardwear in Hogsmeade, so kept beasts'
by-products have HL's use (gear upgrades and traits). Its by-product counts are HL's `GearStatUpgrade` counts × 3, except
hair shed once a day. Dungeon caches roll trait recipes again (the Loom can weave them). The gear challenge
`FGC_Increase_Gear_Stats` stays locked until the Room opens (its tiers would pay Galleons). Tests `economy::sim_loom`,
`economy::loom::tests::where_the_loom_works`.

| Property | Side | Default | What the old value restores | Code |
|---|---|---|---|---|
| `loom.outside_room` | server | `true` | `false`: the Loom only in the Room, closed while the Room is (no `/loom` line in `/help`, no trait recipes in caches). | `crates/server/src/economy/loom.rs` (`outside_room`, `place`, `reachable`); `crafts.rs` (`at_gladrags`, `work`) |
| `loom.byproduct_mul` | server | `3` | `1`: HL's by-product counts per Loom level. | `crates/server/src/economy/loom.rs` (`byproduct_mul`, `upgrade_cost`) |

## Composed shaders kept on disk (2026-12-05, client only, vendored bevy_shader, protocol unchanged, no property)

Every launch, warm or not, composed each (shader, shader defs) variant again with naga_oil, one at a time under
Bevy's one shader cache lock. Measured with the new `shader translate:` line (release, RTX 3070, launcher menus
warming pipelines, `--launcher-test sheet`): 427 modules in the first 17 s, 11.1 s composing against 0.6 s in wgpu's
`create_shader_module`, the lock held 11.8 s of those 17 s, and 56 s of pipeline tasks waiting for it (that wait is
most of the "shader modules incl. cache lock" time on the `slow compile` lines). A composed naga module is now
written to `<home>\cache\gpu\shaders\<key>.bin` (about 47 KiB each) and read back by the next launch; wgpu validates it
and writes its SPIR-V as before. The key is a hash of the file format, the naga build, the device's shader
capabilities, the shader and every shader it can import (source, import path, defs) and the defs, so an edited
shader or another GPU feature set is another file. A missing, truncated or altered file, or one wgpu refuses, is
composed as before and rewritten. Same 305 warm-up modules, one launch after the other: composing 4,685 ms to
211 ms, lock held 4,990 ms to 573 ms, lock wait 27,952 ms to 1,961 ms. Tests: `cargo test -p bevy_shader`
(`openhl_cache::tests`, `shader_cache::openhl_tests`).

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_SHADER_CACHE` | client | on | `0`: every shader variant is composed at every launch, as before (nothing read or written). `OPENHL_PIPELINE_CACHE=0` turns it off too. | `vendor/bevy_shader/src/openhl_cache.rs` (`set_dir`), `vendor/bevy_shader/src/shader_cache.rs` (`openhl_key`, `get`) |
| `OPENHL_SHADER_CACHE_MAX_MIB` | client | `256` | The folder's size limit: over it, the oldest files are deleted at start until it is under three quarters. `0`: no limit. | `vendor/bevy_shader/src/openhl_cache.rs` (`trim`) |

## Memory budget, shed stages and the exit rule (2026-12-05, client only, protocol unchanged, no store migration, no property)

1.0.8 closed itself on a 15.3 GB laptop with 7 GB free at launch (exit 4, twice in five minutes). The memory is now
shed in three stages above the watchdog's floor, the last resort before the exit is handing the working set back to
Windows, and the exit waits for the stages and never fires while available RAM is rising. Design, measurements and
what is left: `docs/design/hardware-scaling.md` section 7. Every 60 s the log has one `mem:` line (stage, private
bytes, working set, available RAM, heap and the holders that can be counted).

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_MEM_PRETEND` | client | off | Test only. `1`, with `OPENHL_HW_RAM_MIB` and `OPENHL_HW_RAM_FREE_MIB`: the memory budget, the watchdog and the governor see a machine with that much RAM, of which that much was available at launch and every MB the client's working set has grown since is gone. The real machine's commit numbers stay, and so does its real safety: a 64 GB PC sheds and exits at a 16 GB laptop's numbers. | `crates/client/src/hw/memory.rs` (`pretend_machine`, `pretend_sample`, `seen`), `crates/client/src/safety.rs` (`system_mem`) |
| `OPENHL_MEM_STAGE` | client | unset | Test only. `ease`, `tight` or `critical`: at least that shed stage from the start, whatever the machine has free. | `crates/client/src/hw/memory.rs` (`forced_stage`) |
| `OPENHL_SAFETY_MIN_FREE_MB` | client | a twelfth of total RAM, 1024-4096 | The exit floor in MB of available RAM. The stage lines sit one, two and three steps above it (a step is a 32nd of total RAM, 384-1024 MB). | `crates/client/src/safety.rs` (`mem_floor_mb`), `crates/client/src/hw/memory.rs` (`budget_for`) |

## First load: what Play waits for (2026-12-05, client only, protocol unchanged, no store migration, no property)

Field reports from the 16 GB / 6-core laptop (1.0.8): every launch took 190-200 s from the window to
the menus' bar reading "Ready to play", always on the streamer's 180 s cap, against ~26 s on the dev PC.
Reproduced with `scratch/playgate/run.sh` (the launcher's own `--launcher-test ingame`, Medium, 12 worker
threads, the laptop's memory class, the process pinned to six E-cores of the 14700K; not the laptop):
1.0.8 took 128 s to the initial set. The load's own main-thread work was 1.0 s; its tiers spent
71 s each waiting to spawn. Causes and changes:

- **The menus' budgets were per frame.** 4 ms of tier work and an entity count that backed off to 40
  whenever a frame passed 34 ms. Menu frames over a loading world were 40 ms here and 127 ms on the
  laptop whatever the load did, so the rate sat at its floor: ~55 entities a frame of a 175,000-entity
  set. Now the budgets are per 60 fps frame of real time (a 100 ms frame gets six frames' worth), the
  floor is 120, and the frame-time band the rate aims between follows the machine's own frame time at
  the floor rate (a quarter to a half over it) wherever that is past the fixed 22 / 34 ms.
- **Play waited for everything HL would draw.** 400 of the castle start's 650 tiers were proxies and
  far-foliage tiles 1-4 km away. Now only what stands within 1 km holds the set (with the always-loaded
  levels and detail within 290 m, as before); the rest loads right behind it, at the menus' budgets
  and loading slots until Play.
- **Every tier parse listed the shared materials folder** (32,000 files, 17 ms on a fast disk, ~650
  times). A folder is listed again only once its modification time has moved.
- **The menu warm camera drew the world** while it loaded. It now looks at the sky until the set is
  in (its proxies still compile the replayed keys), then takes the world camera's view.
- **Pipeline compiles took half the cores** from the load. While the initial set loads they run at
  half their load concurrency again, as before the tier parses got their own pool.
- `world: initial set ready in N s: ...` is now one summary line: the tiers that held the set, each
  phase's mean wall time per tier (queued, parse, glbs, prepare, spawn, layers + colliders), the
  slowest tier, main-thread tier work, frames, pipeline compiles and texture jobs pending. The menus'
  bar counts the tiers that hold the set.

Measured (`world: initial set ready` / `launcher: world initial set ready`, `launcher: TIMINGS`):

| Same profile, warm tier cache | 1.0.8 | now |
|---|---|---|
| Waiting in the menus: initial set / the bar reads ready | 127.8 s / 129.6 s (649 tiers held it) | 9.5 s / 11.4 s (249 tiers) |
| Play pressed 5 s after the bar: in the world | (Play at 202 s: 209 s, 7 s of loading screen) | 44.4 s (28 s of loading screen, 27 s of it textures) |
| Play pressed at once (5 s): initial set / in the world | 32.7 s / 40.3 s | 12.7 s / 40.5 s (the screen then waits on textures and pipelines) |
| Peak private bytes, menus run | 9.8 GB | 9.3 GB |

Not re-measured on the dev PC's own profile (28 threads): the budget changes do nothing while menu frames
stay under 22 ms; the horizon, the folder listing and the sky view apply there too. The first run that
pressed Play at once compiled 92 pipeline variants no earlier run of this cache had needed (528 s of driver
time, in the world at 118 s); the rows above are with those in the cache for both builds. The loading
screen's texture gate is now the longest wait after Play.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_INITIAL_HORIZON_M` | client | `1000` | Metres from the start within which a tier holds the initial set. `0`: every wanted proxy and far-foliage tile holds it (1.0.8). | `crates/client/src/world/stream.rs` (`beyond_horizon`, `WorldStream::initial_wait`) |
| `OPENHL_MATERIAL_SCAN_MEMO` | client | on | `0`: every tier parse lists its material folders (1.0.8). | `crates/client/src/hlmaterial.rs` (`scan_dir_background`) |
| `OPENHL_MENU_WARM_SKY` | client | on | `0`: the menu warm camera sits at the world camera while the initial set loads (1.0.8). | `crates/client/src/render/warmup.rs` (`menu_warm_view`) |

## Startup before the launcher, and the first load's slots (2026-12-07, client only, protocol unchanged, no store migration, no property)

1.0.10 on the 16 GB / 6-core laptop: 22 s from the process start to the launcher ("settings + hardware"
8.3 s, "app built in 12.8 s at 21.1 s") and 84 s to the initial set, its tiers waiting 56 s each for a
loading slot. The startup lines now split both steps: `startup: process to launcher ... (links + settings N
ms, hw N ms: memory + CPU N, GPU N (probed|cached), record + settings N)` and `startup: app built in N ms
... | parts (ms): world dir, world sources, avatar catalog, ..., safety` (standalone `play`:
`startup: play::build parts (ms): ...`). The pre-flight no longer opens sysinfo's performance-counter query
for the CPU name (CPUID gives the same string), and the GPU part comes from a cache when nothing it depends
on changed. The initial set's loading slots are a tier knob, and a memory shed stage or a quality change no
longer ends them for the rest of the load: they follow the stage (Normal the knob, Ease half, Tight and
Critical the play value) and come back when memory is normal again. The summary line says what ran:
`world: initial set ready in N s: ... | loading slots 12 (fewest N, 3 once playable; ...), N tiers loading
at most, tier parses on N threads`.

| Variable | Side | Default | Effect when changed | Code |
|---|---|---|---|---|
| `OPENHL_HW_PROBE_CACHE` | client | on | `0`: every launch creates a throw-away Vulkan instance to read the GPU (before: always; on a two-GPU laptop it loads both drivers and wakes the discrete card). On: `<home>\cache\gpu\adapter.ron` keeps the adapter part (name, kind, backend, driver, graphics memory) under a key of this build, every display adapter Windows has present (device id, started / problem state, driver version, read through cfgmgr32 without a graphics device) and the `VK_*` / `WGPU_*` / `DISABLE_LAYER*` / `__NV*` environment; any change probes again. Memory, CPU and the display are read every launch. If the renderer then opens another GPU than the cache named, the cache is dropped, the profile re-read and the Auto tier stepped down if the live card rates lower (`hw: the remembered GPU ...`). Never used while `OPENHL_HW_GPU`, `OPENHL_HW_GPU_KIND` or `OPENHL_VRAM_MIB` is set. Tests `adapter_key_changes_with_build_hardware_driver_and_loader`, `adapter_cache_carries_only_the_adapter_part`, `cpu_brand_matches_sysinfo`. | `crates/client/src/hw/detect.rs` (`detect_headless`, `AdapterCache`, `adapter_key`, `display_adapters`, `cpu_brand`), `hw/mod.rs` (`preflight`, `first_frame`) |
| `OPENHL_INITIAL_MAX_LOADING` | client | the tier's `load_max_loading`: Very Low 6, Low 8, Medium / High / Ultra 12; 8 in the 12 GB memory class, 4 in the 8 GB one | `N`: tiers loading at once (parse + glbs + prepare) while the world's initial set loads behind the launcher's menus or a loading screen, whatever the tier. The play value (`max_loading`, 2-4) returns once the world is playable. Under memory pressure the slots back off (Ease: half, Tight / Critical: the play value, which Critical makes 1) and return when the stage eases. Peak memory: 1.0.3 measured 4 against 12 slots on a 16 GB machine at Medium with the same peak working set (5654 vs 5630 MiB); tier conversions are bounded by the tier parse pool (a quarter of the CPUs, 2-6 threads), not by the slots. Tests `loading_slots_follow_tier_and_memory_class`, `load_slots_follow_the_memory_stage`, `foreign_writes_become_the_play_value_and_the_slots_come_back`. | `crates/client/src/hw/tiers.rs` (`TierKnobs::load_max_loading`), `hw/mod.rs` (`apply_knobs`), `crates/client/src/world/stream.rs` (`load_slots`, `hold_load_slots`, `update_level_state`) |
