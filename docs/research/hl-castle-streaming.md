# The castle's streaming and door choreography: HL vs ours (2026-10-03)

The question: how does HL keep a door shut until the next room is ready, and make rooms appear without a seam? What exactly differs in ours?

This builds on area-streaming.md (volume sets, worked Clock Tower example), hl-streaming-method.md (door cvars, budgets), hl-lod-system.md (shell/wing swap) and transitions.md (curtain). Those are not repeated here, only corrected or extended.

New primary evidence this pass:
- strings, help texts and static defaults from the kit's `UE4Editor-Phoenix.dll` and `UE4Editor-Renderer.dll`;
- the retail `WindowsDeviceProfiles.ini`;
- cooked `BP_Door_Template` (class defaults);
- door instances and `BP_ProbeDoorFade_component` in `SUB_ClockTower_{Int,Ext}`;
- the door-open abilities `ABL_OpenDoor*` (read with `openhl assets props`).

## 1. The choreography, step by step (HL)

| # | What the player sees | What drives it (names from the DLL / data) |
|---|---|---|
| 0 | Walking down a corridor towards a closed door | `UAvaStreamingManager` ticks interest points (player + `AInterestPoint`s) against the volume sets. The room behind is usually **already loading**: interior sets are the room volumes themselves plus **door preload volumes** outside each doorway (`UAvaAssetStreamingVolumeComponent.bIsDoorPreloadVolume`, `AdditionalBoundsRadius` 300–333 cm). Overlapping keep-alive envelopes (`P___3__*`) and "airlock" sets straddle each threshold. |
| 1 | Within 50 m the door "wakes up" | `Doors.SlowPlayerInFrontOfDoorsFastTickDistance` = 5000 cm: closer doors tick every frame (`FDoorAsyncTick`, `eDoorTickingTime`). |
| 2 | If the far side isn't ready **and you face the door**, you're eased to a jog, then a walk; jump and dodge are disabled | `ADoor::SlowPlayerInFrontOfDoor` (per door, on by default) + `Doors.SlowPlayerInFrontOfDoors=1` (WindowsScalability, every preset): 375 cm → 450 cm/s, 250 cm → 240 cm/s, facing dot ≥ 0.87. `TrySlowPlayer` / `SlowPlayer` / `UnslowPlayer` adjust the speed limit and suppress dodge-roll and jump. |
| 3 | The door stays shut | "Use the visibility check to determine if the streaming is in progress (used to block doors)". The door waits until the levels of streaming priority ≥ `Doors.LevelPriorityToWaitForBeforeOpening` (100) behind it are **visible** (`LevelStreaming.CareAboutVisibilityForStreamingCompleteCheck`). Escape hatches: `EDoorState::OpenEvenIfStreaming`, `AllowStreamingDoorsToKeepOpen`, `Doors.NeverBlockPlayerAtDoors` ("locked doors still block"). The spinner widget (`UI_BP_LoadDoor`, "Show a spinner on the door while waiting to open") is behind **`Doors.EnableDoorSpinner`, default 0**: retail shows no spinner. `Doors.ShowTimeToOpenDoor` logs "Door Opened in %f seconds". |
| 4 | Room becomes visible behind the still-closed door | UE makes one streaming level visible at a time inside per-frame limits. **On PC the device profile sets them to 2.5 ms**: `s.AsyncLoadingTimeLimit=2.5`, `s.LevelStreamingActorsUpdateTimeLimit=2.5`, `s.UnregisterComponentsTimeLimit=2.5` (`[Windows DeviceProfile]`, overriding the 5 ms in DefaultEngine.ini), plus the priority extra time (+5 ms). Newly visible levels dither in (`LevelStreaming.DitherEnabled=1`, `EnableDitherOnShow`). |
| 5 | You walk into the door; it swings away from you as your hand pushes it | **The door is opened by its `EnterTriggerBox`** (`UDoorBoxComponent`; "The enter trigger is used to know when to open the door"; `ADoor::OnEnterTriggerBeginOverlap`), not by a radius. The swing direction is `EOpenDoorDirection::AwayFromPlayer`. **Swing speed follows the character**: "The expected speed of a character opening the door. Door opening speed will be scaled using the actual character speed" and "…distance to hinge", clamped. The player plays a **partial-body push**: `ABL_OpenDoor{Left,Right}Hand` with `_Jog` / `_Sprint` / `_Stealth` variants (`EOpenDoorAnimState::{LeftHand, RightHand, BothHands}`, `UAblAnimRateGetter_OpenDoor` "Scale the opening animation to match the door opening speed"). The animations are `/Game/Animation/Human/Hu_Door_Push_Open_{Lft,Rht}_anm` (Animation Architect names `DoorOpen_RightHand_Jog` etc.), 1.63 s long, play rate 0.72 when jogging, 0.133 s blend in. |
| 6 | While the door swings, nothing behind it pops | `Doors.TemporaryNeverOcclusionTestDistance` = **4000 cm** (static default): "Temporary NeverOcclusionTestDistance used … when a door is swinging to reduce brief white flashes caused by meshes being culled". Occlusion queries are suspended within 40 m. |
| 7 | Interior/exterior rendering follows the door | Renderer `r.CullInteriorExterior=1` (`FWInteriorExteriorCull`). Primitives carry a visibility group (`EVisibilityGroupMask::{Unset, Inside, Outside, InsideOutside}`; e.g. the Great Hall's shadow-only `SM_HW_GH_ShadowCaster` is `Inside`). **An open door counts as open**: `r.CullInteriorExterior.OpenDoorLingerTime` "Time (in seconds) that closed doors are treated as open by the interior/exterior culling system, before we consider them closed. (default: 0.5s)". Deep inside, `bPreventExteriorRendering` volumes hide non-exempt exterior levels and `bPauseTileStreaming` freezes tile streaming (area-streaming.md §1.5). |
| 8 | Lighting follows the door | `BP_ProbeDoorFade_component` (attached to a `WLightProbesVolume` at a doorway, e.g. `WLightProbesVolume_ClockTower_SideA_doorway` → `BP_Door_Template11`) fades that doorway's probe lighting with the door state. `r.WLightProbes.OutsideOpacityWhenInsideFadeTime=0.5`. Each door also has a `UShadowBoxComponent` ("automatically moves to the opposite side of the door frame"; purpose inferred: a light/shadow blocker in the frame). |
| 9 | Door closes behind you shortly after | `TimeToKeepDoorOpen` **0.25 s**, `TimeToCloseDoor` 0.25 s (`BP_Door_Template` defaults), gated by the `ExitTriggerBox`; "The minimum seconds to keep the door open before allowing it to close". |
| 10 | Nothing time-based keeps rooms warm | No time-based keep-alive is serialized. Rooms stay loaded while any padded volume of their set holds an interest point (envelopes, airlocks), then unload incrementally. NPC bodies are what's kept: `FleshCache.MaxCachedActors=20`, `MaxFleshCache=30` (device profile). |

**Fast-travel doors** are the slow-platform path: `UFastTravelForDoorsComponent`, `Doors.OverrideFastTravelDoors=1` on PC turns them off. `UDoorBoxComponent` volumes with `bActiveWithFastTravelDoors` are "active only when fast travel doors are in use (PS4/XB1)", and the other `UDoorBoxComponent` use is "preloading areas on platforms with fast storage (PS5/XSX)". `Doors.EnterHogwartsDoorWithCurtain` / `ExitHogwartsDoorWithCurtain` exist for curtain entrances. On PC: the seamless path above.

**Loading priorities** (what HL serves first):
1. Curtain-down "hard load" (transitions.md).
2. High-priority levels: door far sides, at priority ≥ 100, getting `s.Priority*ExtraTime`.
3. Interest-point sets by volume membership.
4. World Composition tiles by layer distance × `LevelStreaming.DistScale*` (eased 0.005 per update).

## 2. Ours today

`world/areas.rs` (`door_gate`, `slow_player`, `apply_visibility`, context state machine), `objects/behave.rs` (door auto-open, swing), `world/stream.rs` (priorities, budgets) and `transit.rs` (curtain).

| HL step | Ours | Same? |
|---|---|---|
| 0 door preload volumes, envelopes, airlocks | every set volume padded by `max(set, volume pad)` (door preload 3.33 m), player + lead point (velocity × 1.5 s) + door rooms within 12 m while facing | ✔ (lead point is extra) |
| 1 fast tick 50 m | `DOOR_TICK_M` 50 | ✔ |
| 2 slowdown values | 3.75 m / 4.5 m/s, 2.5 m / 2.4 m/s, 0.87, eased 6 / 3 m/s² | ✔ values; **✘ jump and dodge still allowed** |
| 3 hold until far side visible | readiness = tier spawned + colliders + shown + first textures on the GPU; no priority filter (every room tier) | ✔ (stricter: textures) |
| 3 spinner | none | ✔ (HL default off) |
| 4 per-frame budgets | tier work 2 ms steady + 5 ms while a door holds; visibility toggles 3 ms / 20k entities | ✔ (HL PC is 2.5 ms per stage) |
| 4 dither on show | popped when complete (swap-hide keeps it hidden until complete) | ✘ (invisible behind a closed door; visible only for exterior LOD swaps) |
| 5 enter trigger opens | radius `door_auto_radius` 2.2 + 0.8 m around the door pivot | ≈ (HL's trigger extents are built in C++; not readable) |
| 5 swing away from player | yes (`sign` picked away from the focus) | ✔ |
| 5 swing speed from character speed | fixed `open_s` from the door's curve | ✘ |
| 5 push animation | none | ✘ (animation system: not rendering) |
| 6 occlusion suspended while swinging | we use no occlusion culling | n/a (no pops possible from it) |
| 7 interior/exterior culling | exterior tiers hidden ~1 s after entering a `bPreventExteriorRendering` volume (unless an exterior-view volume holds the player), shown before the exit door opens (`exterior_vis_pending` gate); **doors play no part** | **✘ an open door doesn't re-show the exterior, and there is no 0.5 s linger** |
| 8 probe light follows the door | GI is static (our own bake) | ✘ (needs HL's probe GI; see hl-render-pipeline.md §3) |
| 9 close 0.25 s after the exit trigger | closes 1.5 s after the focus leaves the radius | ≈ (slower to close, harmless) |
| 10 warm rooms | the last 3 interiors stay loaded but hidden (`WARM_INTERIORS`) + 2 s / 5 m hysteresis | extra (helps backtracking; HL relies on envelopes) |
| pause tiles / `TileRenderingMaxLod` / flight / shell swap | implemented (areas.rs, hl-lod-system.md) | ✔ |
| fast-travel doors / curtain doors | `transit.rs` curtain for `/tp`, Floo, dungeon doors | ✔ for the cases that exist |

## 3. What to change (in the plan as "door choreography")

1. **Open doors re-show the exterior** (step 7): in a deep interior, an open door, or one being approached with an exterior side, cancels the exterior hide. Exterior tiers are shown nearest first and the door holds until the near ones are on screen. After the door closes, the hide waits HL's `OpenDoorLingerTime` (0.5 s) before resuming. Today a door inside a `bPreventExteriorRendering` volume can open onto hidden exterior tiers until the player steps out of the volume. The whole Great Hall set carries the flag.
2. **No jump or dodge while the door slows you** (step 2): HL's `TrySlowPlayer`.
3. **Door swing speed scaled by the player's speed** (step 5): a sprinting player gets a faster swing. Clamped; HL's own clamp values are compiled in (unknown), so a 0.6–1.6× clamp is used.
4. Not rendering (handed over): the push animation (`Hu_Door_Push_Open_{Lft,Rht}_anm` via the partial-body slot) belongs to the animation/movement owner. The door-aware probe light needs the WLightProbes GI port first.
