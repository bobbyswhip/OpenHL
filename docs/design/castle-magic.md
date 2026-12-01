# Castle magic: HL's ambient enchanted props (2026-10-04)

Owner's ask: the castle's flying books, moving statues, ghosts, staircases and so on, in our world.
Everything here uses HL's own meshes, clips, splines, curves and Niagara; behaviour is ours (HL's
Blueprints cannot run), derived from the Blueprint data. Rules as in [ambient-life.md](ambient-life.md):
stateful things come from the server, looping/scheduled decoration is a pure function of the shared
ambient clock plus the actor's own HL seed or id, so every client and a late joiner agree with no traffic.

Ambient speech is parked (npc-schedules.md section 5b): nothing here plays voice lines.

## 1. Catalogue (census of the placed actors, `scratch\look\census.tsv`, `openhl assets census`)

Status: LIVE = drawn and moving, NEW = added by this pass, GAP = not built (reason).

| What | HL class | Count (maps) | Driven by | Status |
|---|---|---:|---|---|
| Self-arranging bookshelves | `BP_SelfArrangingBooks_C` | 18 (5): Tomes 3, Ravenclaw tower 4, Headmaster 1, haunted-shop dungeon 5, Sanctum cavern 5 | timer 5-20 s, 2 splines, `PathCurve` + `Rot1..4` curves | **NEW** (magic.rs, `selfarrange`) |
| Suits of armour | `BP_HW_Armor_Kit_C` | 83 (25) | pose clip + `ArmorPoseMap` Idles (Brush/Figit) | pose LIVE; idle breaks **NEW** |
| Standing clocks | `BP_HW_FreeStandingClock_Dwiz/Hbgst_C` | 9 + 2 | `StandingClock_*_PendulumLoop/WorkingLoop_anm` | **NEW** (stood in bind pose) |
| Wizard chess tables | `BP_Sanc_TableTopGameWizardingChess_01A_C` | 9 (7) | `WizardChess_Play01_anm` | **NEW** (stood in bind pose) |
| Flying stairs | `BP_FlyingStairManager_C` | 9 managers, 67 sections | skeletal build clip, server-owned `StairPhase` | LIVE (ambient-life.md) |
| Ghosts (named, crowd, spawners) | Registry `Ghost`, `T3Ghost`, `BP_GhostSpawner_C` | 23 + 6, 22 crowd rows, 9 spawners | server schedule + HL ghost material/locomotion | LIVE (npc-schedules.md) |
| Floating candles | `VFX_NS_FloatingCandles_Cheap` etc. | 1 + 3 | HL Niagara | LIVE (`ambient_fx`) |
| Floating lanterns / swinging lights | `BP_HW_FloatingLantern_C`, `*SwingingLight*` | 68 / 594 | HL timeline curves, shared clock | LIVE |
| Moving portraits | `VFX_BP_AmbientPainting_Frame_C` | 1,178 | Bink flipbooks | LIVE (polish agent) |
| Looping skeletal props (tea sets, violins, cellos, owl perches, flying key cabinets) | various `animated` | ~900 | `AnimToPlay` clip, shared clock | LIVE |
| Collectible flying books | `BP_HW_Collectible_FlyingBook_C` | 41 (29) | gatherable | polish agent |
| Mission flying books | `BP_HW_Ambient_FlyingBook_C`, `BP_COM_04_FlyingBook_C` | 8 + 5 (mission maps only) | spell-reactive mission props | GAP (mission maps are not streamed) |
| House-points hourglass | `BP_HousePointsHourglass_C` | 1 (Entrance Hall) | `CheckHousesScore` (native), 4 sand meshes + jewel particles | GAP: needs the sand-level rule; `HouseStandings` is replicated, hook it up next |
| Other hourglasses, quill pots, ink bottles | `BP_HW_HourGlass_*`, `BP_HW_FeatherQuill_pot_*`, `BP_HM_InkBottle_Quills_*` | 76 / 120 / 60 | `PhysicalResponse` wobble only | LIVE as wobble; HL has no ambient motion for them |
| Waving knight | `BP_WavingKnight_C` | 8 (Bell Towers) | plays HeadShake on overlap (mission) | GAP: reactive, not ambient |
| Frog choir, EyeStand, owls `BP_SlaveToLoop_Owl_C` | | 1 / 7 / 20 | AnimBP states, no looping ambient clip | GAP: state-machine driven |
| Levioso guardian statues | `BP_Guardian_Leviosa_Statue_C` | 17 | clip plays only while lifted | GAP on purpose (puzzle piece) |
| Floating torches / platforms | `BP_FloatingTorches_C`, `BP_FloatingPlatform_C` | 7 / 7 | dungeon puzzle spline | dungeon agents |
| Moving mannequins | `BP_MovingMannequin_C`, `BP_HauntedMannequin*` | 100 / ~100 | haunted-shop dungeon encounter | dungeon agents |
| Ambient Niagara | 39 systems on world objects | | HL Niagara | LIVE |

What HL itself does NOT animate (confirmed in the data): hourglasses, quill pots, globes (interactive only), gargoyles (mission only), toad statues. We do not invent motion for them.

## 2. Self-arranging books (the Blueprint, decoded)

`BP_SelfArrangingBooks_C` (parent native `SelfArrangingBooks`), read from the package and its bytecode:

- CDO defaults: `RandomTimer 3`, `MinTimerDelay 5`, `MaxTimerDelay 20`, `PlayRate 1.3`, `DistanceLoadInArea 2100` cm, tick 1.5 s.
- A placed actor holds its books as 4 static meshes 6 cm apart (the shelf row), two `SplineArray` flight splines (3 points, Hermite) in its local frame, and a `RandomStream` seed.
- Curves: `C_SelfArrangingBooks_Path` (0 to 1 linear over 6 s), `Roth1..4` (one per book, starting 0, 0.2, 0.4, 0.6 s, damped swing, back to 0 at 5.4-6.0 s).
- Bytecode: `MoveBooks` runs on a timer, rate = `PlayRate * 550 / splineLength`, each spline timeline does `PlayFromStart`, the next run `ReverseFromEnd`; only when the player is within `DistanceLoadInArea` and the shelf was recently rendered.
- Our model (`objects/magic.rs`): run `k` starts at `t_k`; the gap to the next is the run time plus a uniform `Min..Max` draw from a hash of (seed, k). Even runs fly spline `rand(k/2)` forward, odd runs fly the same spline back. Speed along the spline is constant (550 cm * PlayRate / 6 s); books lag 0.2 s each; tumble angle = `RotN` curve (radians, about the book's own vertical axis; the axis and unit are my reading of the data, adjustable in one line). A pure function of the clock: tests prove a late joiner equals a continuous watcher.
- Child-actor shelves (Ravenclaw tower, Headmaster office) have no serialised splines (the construction script makes them at run time); they borrow the two Tomes splines (same class, same book spacing).
- Exporter: family `selfarrange`, `params.books`; the scoped `MAGIC_VERSION` re-exports only tiers that contain castle-magic maps.

## 3. Armour idle breaks

`BP_HW_Armor_Kit_C.ArmorPoseMap[pose]` has `Pose`, `Attention`, `Reaction`, `Idles`. The pose clip was already used. Now the exporter also lists the idles whose name says Figit/Brush (not FallAsleep/SleepSlouch, which end slumped) as `params.armor.idles`; the client loads them onto the same animation graph (`SkeletalPart.extra`, `ObjectAnim.extra`). `ArmourIdle` plays one clip every 25-60 s per armour (`break_at`: slot length, start offset, clip index all hashes of the object id; nothing replicated) and holds the pose otherwise. Attention (approach) and Reaction (spell hit) clips are not used: they depend on the local player, so clients would disagree; a server event could drive them later.

## 3b. Second pass (2026-10-04, later)

- **House Cup hourglass** (`BP_HousePointsHourglass_C`, one, Entrance Hall `SUB_ReceptionHall_INT`). The sand rule is HL's native `CheckHousesScore` / `UpdateFinalHouseScore` (C++ in `/Script/Phoenix`, a 20 s timer; not in the data), so it cannot be decoded; the Blueprint only holds a preview `points` array `[10, 100, 150, 5]` (Gryffindor, Hufflepuff, Ravenclaw, Slytherin) and four `<House>Points` jewel-column meshes (`SM_HW_HouseHourglass_Jewel_Column`, y 0.63 to 2.43 m). Ours (`magic::houseglass`, family `houseglass`): each column's height = the house's counted points over the leader's (floor 8 %), eased, from the replicated `SchoolView.standings` (the same for every client); offline it shows the preview values. This is an inference from the preview array, not HL's exact rule.
- **Great Hall ceiling** (`VFX_BP_GH_MagicalCeiling_Stars_Constant_C`): audit found the dome stuck on the daylight materials (the level keeps the instance's `CloudsDaylight` + `SkyDaylight`). HL's Blueprint registers a `Scheduler` time event and branches on `IsDay` to swap the dome's slots 2 and 3 between that set and `CloudsNight` + `StarsMask` (all four named in its imports; which slot takes which is by analogy with the day set). New family `ceiling`: two coincident dome parts, the night one a synthetic copy; `magic::ceiling_switch` shows one by the day/night cycle (night when `sun_unit < 0.12`). The Blueprint's seven rafter meshes are `bHiddenInGame` in the CDO and stay hidden. The `Niagara_Clouds` component has no asset in the data (set at run time by native code), so nothing to draw.
- **Great Hall candles and banners** (audit, no change): `VFX_NS_FloatingCandles_Cheap` is placed once (`hwi_greathall_int`) and runs through `ambient_fx` (HL Niagara, within 40 m). `BP_Banner_C` (16) is not cloth: the actor is only a Cascade `VFX_P_Fire_Torch_Lrg_Blue_Burst` (blue torch flame) which the objects layer draws with its fire flipbook; the hall's hanging house banners are static meshes with wind materials. Nine boar braziers (`BP_HW_Braizer_Boar_C`) and 64 portraits are already live.
- **Hogsmeade survey** (all `hm_*` regions): swinging lights 100+ (live, some with `VFX_NS_MothGroup`), floating lantern 4, rope candles 96 (live), self-arranging bookshelves 3 (new), cauldron/teakettle/goblin-pipe steam, anvil sparks, mill drip, tea pour, fireplace systems (live via `ambient_fx`/objects vfx), a cello player with its HL clip, a tea set. Added: the shop-window toys whose AnimBPs hold only looping-style clips: `BP_NifflerToy_C` (Zonko's, `Niffler_Tightrope_A..D`) and `BP_CottonCandyStick_C` (Honeydukes window, `CottonCandy_Window_A..C`) now play their clips back to back on the shared clock (`params.cycle`, `magic::cycle_at`; the order is our reading, HL's AnimBP state machine is not decoded). Left alone because HL drives them from player interaction: `BP_Zonkos_BalloonLauncher_C` (`InteractionInitiated`), the jack-in-the-box, the marionette candy booth, the cotton-candy machine, the spell-chop stump, the grindstone, the splittoon.
- **Ghost vapor** (data audit): HL ships `VFX_NS_Ghost_BodyVapor` (generic) and per-garment vapor sets for Peeves (`Coat/CoatChest/Hat/Shoes`) and Fastidio (`Coat/CoatChest/Head/Shoes`); ours had the translucent `Ghostify` material, rim, aura, hover and bob but no vapor. `magic::ghost_vapor` gives every ghost avatar but those two the generic system through `ambient_fx` (within 40 m, shared 24-effect cap; `OPENHL_GHOST_VAPOR=0` disables). Whether HL's Niagara VM draws it right is for the screenshots to say (magic-3). Ghost routes were not changed: they come from the server schedule (npc-schedules.md), unaffected.

## 3c. BP_Torch intensity-0 lights (rendering lead's question, 2026-10-05)

Across the exported objects layer, 413 `BP_Torch_C` actors: 349 lit, 64 with every light at intensity 0 (the lead's 42/402 counted a slightly different cut). The split is exact and comes from the actor's own properties:
- All 64 have `bStartLit = false` and `bIsLit = false`; none of the 349 lit ones set `bStartLit` (CDO default: lit) and each lit one carries its own `PointLightIntensity` (e.g. 12 cd), `LightTemperature` 1850 K and flicker. The 64 carry no intensity of their own: HL never lights them at load.
- What lights a torch at runtime (BP_Torch's Kismet and imports): the native `Torch` class (`/Script/Phoenix`) with an `IncendioComponent` (the player's Incendio sets `bIsLit`), `OnLit` / `OnExtinguished` / `TorchDamaged` / `ArrestoStart` delegates, `BPI_Switch.SwitchOn/SwitchOff` (a puzzle or level Blueprint can light it) and `DayNightMasterComponent` events (`On During Day` governs the day/night switching of the already-lit ones, which the objects layer already does). Intensity when lit comes from the fixture tables (`DT_TorchLF_DefaultSetup`, environment index `Environment`/`EnvInt`), not from the instance.
- Therefore no torch in the intensity-0 set is "lit by default in the open world": none to light. They stay unlit until Incendio or a switch. Left unlit, and listed:
  - Placed by hand in interiors (Incendio candidates): Library Storage 8 (`BP_Torch2..9`), Sealed Door 7 (`BP_Torch4/6/11/13/15_0/16/21`), School Dungeon 2, Sanctum 1.
  - Child actors of other Blueprints (so lit by the owner's logic, e.g. bandit/ruins/train-station props), 33: `ol_hn_au` + `olf_hn_au_tech` (3+3), `olf_co_ag_tech` 3, `olf_co_ba_tech` 2, `olf_hn_as_feature_merlintrail_sphinx_01_tech` 3 (the Merlin trial), `olf_hn_bc_feature_hogsmeadetrainstation_tech` 3, `olf_hn_bg_tech` 3, `olf_hs_ai_tech` 3, `olf_tu_bb_tech` 3, graveyard 1.
  - Overland lighting-pass torches (`BP_TorchNN`, 20 in `olf_*_lighting`/`_tech`): same `bStartLit` false; HL lights them via story/world state we do not have.
- **Correction (polish lead, 2026-10-05):** `DT_TorchLF_DefaultSetup` holds only the light-function setup (texture, rotation, shadow), not intensity or colour. The lit intensity comes from the placed lit torches per `Environment` (medians 5 to 8 cd, 1850 to 2600 K, 4 to 7 m radius). The unlit set across all regions is 131 (67 in the dungeon region), more than the 64 counted above, which covered only the regions exported when I counted. Incendio now lights them (`objects/torch.rs`; server family `torch` in `collectibles.rs`, replicated `InteractState`; `NightFixture.gate` ramps 0 to 1).
- (Superseded) Not done: letting the player's Incendio light these (needs the spell hook into `worldfx` plus the fixture-table intensity); the data to do it is above. The Sealed Door room's darkness is therefore HL's own default, not an export bug.

## 4. Performance

- Books: only shelves within 2 x `DistanceLoadInArea` of the player run; an idle shelf writes nothing; 4 transforms per shelf.
- Armour: only within 30 m; one `AnimationPlayer` seek per armour; extra clips are retargeted once per clip set (cache).
- Clocks and chess ride the existing `drive_anims`/`LoopAnim` path. NOTE for the render lead: `drive_anims` has no distance budget (every bound looping prop seeks every frame); worth throttling by `Focus` like the other behaviours (not changed here).
- Frame cost to be measured by the tester (magic-1, magic-2 ask for p50/p99).

## 5. Verification

Unit tests (`cargo test -p client --release --bin openhl objects::magic`): schedule purity, out-and-back alternation, stagger, spline arc length, armour break sparsity, system access conflicts. Screenshot requests `testqueue\requests\magic-1.md` (books) and `magic-2.md` (armour, clocks, chess) use `OPENHL_MAGIC_AT` / `OPENHL_MAGIC_BREAKS`.

### Test results (tester, 2026-10-04; results\magic-1, -2, -3, -3b)

- Books: rest/mid/done verified at Tomes (staggered, tumbling, books leave the row; ends 1 to 1.5 m away, out of frame). Airborne "oversize" is perspective (Large_B books near the camera), not scale.
- Armour breaks: one armour in three distinct poses, no distortion. Chess and Niffler toy animate. Pendulum moves (bob left of centre at t=1, centred at t=3.1).
- Hourglass: columns of clearly different heights standing on their bases; per-house order not checked.
- Ceiling: swap works; day renders black and night shows no stars because the dome masters (`VFX_GH_MM_SkyDome_Day`, `VFX_MM_GH_SkyDome_StarsMask`) are untranslated: with the rendering lead (backlog); re-shoot `magic-3` after they land.
- NOT verified: ghost vapor (`VFX_NS_Ghost_BodyVapor`, needs a ghost recipe: no windowed ghost run yet), the cotton-candy window, armour breaks at other interiors, frame cost (every run was polluted by other agents' builds).

## 6. Research tools

`crates/hlassets/examples/magic_probe.rs`: `actors <map> <class>` (placed actors with their components' properties), `pkg <package> [export]` (blueprint CDOs, curves), `imports <package>` (what `Object(-n)` means), `bytecode <package> <function>` (crude Kismet listing of the names and constants a function uses). Anim lookups: `pkg_find`.

## 7. Next

1. House-points hourglass from `HouseStandings` (decode `CheckHousesScore` sand rule first).
2. Spell-driven reactions (armour Attention/Reaction, flying books): server event, same clips.
3. Mission flying books once mission maps stream.
4. `drive_anims` distance budget.
