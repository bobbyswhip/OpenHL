# Living NPCs — meals, conversations, look-at, walking groups (2026-10-10)

**Owner's verdict on the trailer:** "the npcs do not feel lifelike at all… standing still not
interacting with each other"; "in the great hall scene npcs are not moving/doing anything".

This builds on [npc-schedules.md](npc-schedules.md) (who is where, doing which task) and
[ambient-life.md](ambient-life.md) (the shared clock). Rule unchanged: **the server decides the
state** (`Npc::task`, positions, facings — replicated); **clients pick and animate it
deterministically** from the shared ambient clock and each body's stable key, so every client and
every late joiner sees the same diner raise the same cup at the same moment. Nothing new is
replicated except the properties below.

## 1. What HL does (read from the install)

Stations play **Station Architect** data assets (`/Game/Data/StationArchitect/Animations/UnrealAssets/SDA_*`):
a base loop plus weighted variation loops and Base2X / X2Base transitions, chosen by gameplay tags.

| Behaviour | HL source (SDA / clips) | Here |
|---|---|---|
| Great Hall bench, eating | `SDA_Animations_GreatHallTable_Update`: `STUM/STUF_STN_SIT_TableBench_Eat_Generic_V01..V08` (23-63 s each); `SDA_Animations_GreatHallTable_v2`: `_Eat`, `_Eat_Study`; `GreatHall_EatFood`, `_EatLook`, `_Napkin`, `_GrossFood`, `STUF_..._GreatHall_Drink` | 2 eat variations + EatFood + Eat_Look + napkin (m) / drink (f) per gender, cycled |
| Great Hall bench, talking | `SDA_Animations_GreatHall_Endcap_Conv_3p` (`StuM_STN_SIT_TableBench_Talk_L_V01`, `_Talk_LRFwd_V03`), `StuM_..._Talk_V01/V02/_R_V01`, `StuF_..._Talk_V01/V02/_LRFwd_*`, `StuF_..._Eat_Talk_V01/V02`, whisper variants | talk-left / talk-right / talk / talk-forward (m), talk / talk-forward / eat-and-talk (f) |
| Great Hall across the aisle | `SDA_Animations_Across_Isle_Chat_GreatHall`, `_GreatHall_180` (`StuM/StuF_..._TableBench_180_*`) | not used (sitting turned round; needs the 180 base) |
| Standing groups | `HU_STN_STND_3P_FS_Conversation_v01/v02_A1..A3` (25.2 s, one choreography), `HUM_STN_STND_4P_FS_Conversation_Shady_v01..v03_A1..A4` (23.6 s), `HU_STN_STND_Freestanding_Conversation_Shady_A1/A2` (2P, 30.7 s), `HU_STN_STND_Conv_Talk` / `_Conv_Listen` (64 s) | per-slot clips **phase-locked**; pairs take turns talk/listen |
| Benches | `HU_STN_SIT_Bench_Idle_ANM`, `_Idle_Looking_ANM`, `_Idle_Reading_ANM`, `_Idle_EatingApple_ANM` | idle / looking / reading cycled |
| Shopkeepers | `HUM_STN_STND_Counter_Lean`, `_FS_Ledger_Write_LookUp`, `_FS_Vendor_SipTea`, `_FS_CleanItem` | cycled |
| Look-at | `IKDriver_AimAtConstrained`, `DA_IdleAimEyes` (native) | procedural head / neck / eye turn (§3) |

Find more: `pkg_find /game/animation/human/stations/ <word>`; an SDA's clips:
`pkg_names /Game/Data/StationArchitect/Animations/UnrealAssets/SDA_<name>` (both hlassets examples;
set `MSYS_NO_PATHCONV=1` under Git Bash or the leading `/` is mangled). Durations / root:
`seat_clip_probe <clip package>`.

## 2. Audit — what played before (RC17)

Measured with the `npc-anim` log (§5) in phase A of each take (`npclife.enabled = false` = the RC17
client logic). Three causes, worst first:

1. **Nobody sat down in the Great Hall at dinner** (the trailer shot). The server loaded station
   markers one region per second in world-index order around *every* character, so the hall's 233
   stations (`hwi_greathall_int`) were still unloaded minutes after a player arrived; the seat-filler
   rows filled anyway as standing conversation circles and never re-seated, and named diners tried for
   a station once and gave up. 18:40 take before the fix: **0 `Eat`** — 98 standing `Talk`, 40 `Idle`,
   17 `Browse`; the benches empty.
2. **Some NPC rigs ran the player animation set** (`biped`, which has no station clips): look rigs
   were spawned on `biped` and renamed to `npc` by `npc_animset` before their machine attached; rigs
   that attached first (a burst of seat fillers) stayed on `biped` and sat frozen in the seat loop —
   up to 23 of 51 diners per take, varying run to run. Fixed by spawning the rig on its final set
   (`npc` / `ghost`; `attach` waits for it to compile; `biped` only if that set failed).
3. **One clip per task, forever, no heads turning**: a diner held `GreatHall_EatFood` (15.7 s) on
   loop; a talker held the freestanding loop or a slot clip started whenever it joined (slots of one
   group out of step); bench sitters held the classroom `Desk_BeforeClass_BookRead` sit loop (46 % of
   samples completely still in Hogsmeade); NPCs never looked at each other (`crate::lookat` only
   stares at the camera, and NPC heads have no morph targets, so it never applied to them).

## 3. Design (client: `crates/client/src/net/npc_life.rs`, `net/npcs.rs`)

`net::npc_life::choose(bodies, players, t)` is a pure function of the bodies the client sees (key,
feet, facing, task, kind, gender, moving, in class), the players' eye points and the shared clock
`t`. `net::npcs::task_overlays` calls it twice a second and puts each choice on the rig:
`AnimOverlay::hold` (the clip), `OverlayPhase` (where in the clip, from the shared clock) and
`NpcLook` (where the head looks).

- **Great Hall meals** (task `Eat`): diners side by side (same facing, within
  `npclife.meal_neighbour_m`) are one bench row, ordered left to right and cut into table groups of
  2-3 (`meal_group_max`). Each group runs turns of 7-13 s (`meal_turn_*`, by group key). In
  `meal_talk_share` of the turns one member talks — to the neighbour on its left or right
  (`Talk_L` / `Talk_R`, or the general / forward / eat-and-talk loops) — looking at them, while
  the others look at the speaker and either look up from their plate (`Eat_Look`,
  `meal_listen_look_share`) or eat on. Every diner also cycles its own eating action every
  14-26 s (`meal_pick_*`). A lone diner eats and glances.
- **Standing conversations** (task `Talk`): talkers within `npclife.talk_group_m`, **chained** (the
  old rule — "my neighbours within 3.2 m" — could give two members of one circle different groups).
  3-4 people hold HL's per-slot choreography, every member at the **same clip time**
  (`OverlayPhase` = the shared clock, wrapped by the clip: the slots are authored together); 2 or
  5+ take speaking turns (`talk_turn_*`), the speaker on `Conv_Talk`, the rest on `Conv_Listen`,
  roles swapping each turn. Listeners look at the speaker; the speaker looks at one listener after
  another (every ~3.5 s). The server already turns standing groups to face their middle
  (`population::talk_face`, crowd circles face their centre) — pairs face each other.
- **Look-at** (`net::npcs::npc_look_at`): Neck / Neck1 / Head take 80 % of the turn, the eyes a
  little more, so the gaze lands; at most 70° yaw / 25° pitch, in front only, eased (~0.35 s),
  within `npclife.look_max_m`, only within 30 m of the camera. Rigs skipped by the animation LOD
  keep last frame's pose (which carries last frame's turn), so each bone remembers what it wrote
  and removes it first — the turn never accumulates. NPC rigs no longer go through
  `crate::lookat`'s camera stare.
- **Glances at players**: anyone with nothing else to look at glances at the nearest player
  (local or remote) within `npclife.glance_m` in front of it, in `glance_share` of each
  `glance_cycle_secs` cycle (per-NPC offset).
- **Benches** (task `Sit` outside a lesson) and **shopkeepers** (`Vendor` at their place): HL's
  bench idles / counter actions in turn (`sit_pick_secs`, `vendor_pick_secs`). Classroom seats keep
  the seat pose (`Sit` with a `*Class*` activity).
- Clips: `assets/animsets/npc.ron` (`dine_*`, `sit_bench_*`, `vend_*`; each with an `a|b`
  fallback to the old single clip, so a missing clip never freezes anyone). The player set
  (`biped.ron`) is unchanged: until an NPC rig moves to the NPC set it falls back to the old clips.
- `OverlayPhase` (`crate::anim`): a held overlay starts that far into its clip (wrapped by its
  span), blending in as usual.

### Server (`crates/server/src/population.rs`)

- **Walking side by side**: friends (one clique) walking to the same goal aim off their path by their
  place in the group (`npc.walk_group_spacing`: a pair at ±0.3 m, three at -0.6/0/+0.6), closing up
  within `npc.walk_group_close_up_m` of a waypoint and on stairs, so doorways and stair feet are
  still reached (`side_slot`, unit-tested).
- **Strolling pairs**: when a crowd stroller (even member of its row) sets off for a new station,
  in `npc.crowd_pair_share` of its walks it takes the next member along if that one stands within
  `npc.crowd_pair_reach` and isn't seated: the companion walks parallel to a spot
  `npc.crowd_pair_gap` beside the stroller's new place (its own side if clear, else the other —
  `pair_spot`), and both stand there facing each other in `Talk`. The population log counts them
  (`strolls a/b no station/c refused/d in pairs`).

## 4. Properties

Client side, synced from the server (`scope = replicated`): [`npclife.*`](../properties/npclife.md)
(`enabled`, the meal, conversation, glance, bench and vendor timings). Server: the new
[`npc.*`](../properties/npc.md) `walk_group_spacing`, `walk_group_close_up_m`, `crowd_pair_share`,
`crowd_pair_gap`, `crowd_pair_reach`. `npclife.enabled = false` (`/prop set` or `server.toml`) is
the A/B switch back to the RC17 behaviour.

## 5. Diagnostics

`OPENHL_NPC_ANIM_LOG=1` (client): every 2 s one `npc-anim` line per NPC within 25 m of the camera —
task, role (`eat`, `meal-talk`, `meal-listen`, `talk-slot`, `talk-speak`, `talk-listen`,
`browse`, `bench`, `vendor`, `walk`…), machine state, held overlay, overlays playing
(`name:weight@clip time`), whether the head has a look target, and **motion over the window**: the
excursion of each hand and the head relative to the body (cm; a frozen NPC reads ≈ 0) and the
distance the body travelled. Scratch summariser: `scratch\livingnpc\summarise.py`.

## 6. Verification (2026-10-10)

Release builds, one windowed camera client per take (`OPENHL_CAPTURE_DIR` set: unfocused, never
activated), scratch home, volume 0.001, clock frozen, `--npcs 60`; each take is A/B in one session —
phase A `npclife.enabled = false`, phase B on (`scratch/livingnpc/run.sh`, `summarise.py`; runs
`runs/hall2`, `runs/hogs1` with `sheet_*.png` contact sheets of the bot shots). Motion numbers are
for NPCs **in view** (off-screen rigs are frozen by the animation LOD).

**Great Hall, Mon 18:40** (after the station-loading fix; before it: 0 diners, see §2):

| | phase A (RC17 logic) | phase B (living) |
|---|---|---|
| seated diners | 51 | 51 |
| distinct HL clips per diner over the phase | median 1, max 2 | median 4, max 8 |
| diner samples with a look target (speaker / addressee) | 0 % | 29 % |
| table turns | — | 2,032 eating, 500 listening, 327 talking samples |
| standing talkers looking at a partner | 0 % | 66 % (slot groups phase-locked) |
| speaker hand motion per 2 s (in view) | — | median 20 cm (listeners 3 cm) |
| frame rate (net stats, ~90 NPCs) | 56-60 fps | 56-60 fps |

**Hogsmeade, Mon 13:00**: bench sitters still 46 % → 2.5 % (head motion 0.4 → 4.8 cm, bench idle /
looking / reading cycled); shopkeepers cycle lean / ledger / tea / cleaning; talkers look at the
speaker or partner 56 % of the time; a speaker's hands move 24 cm per 2 s, a 3-person slot group 26 cm.

**Server**: station markers for the player's own region load first (`stations: 239 in
hwi_greathall_int` within seconds of arrival); stroll pairs 2 of 56 walks with the old
"next member" rule → now the nearest standing member (not yet measured in a take).

**Tests**: `net::npc_life` (bench rows → groups, eat/talk/listen turns and gazes, lone diners vary,
3-slot sync and pair turn-taking, lone talker talks to company, glances in front only, bench and
vendor variety), `population::walking_side_by_side`, `population::pair_spot_sides`; full client /
server / shared suites green; `props dump --check` current.

**Final take `hall8` (2026-10-10, client with the rig-set fix)**: 51 diners, 5,121 diner samples, **0
without their clip playing** (all on the `npc` set; before the fix 2,295-3,049 per take); in view
hand motion median 17 cm, 27 % of diner samples looking at a speaker, median 5 / max 8 HL clips per
diner. Close-ups: `scratch/livingnpc/runs/hall8/sheet_closeup_b.png` (a full bench eating, leaning,
turning to neighbours; a standing NPC gesturing) and `sheet_closeup_c.png` (a group of three over
2.5 s); the `frame npc` step's notion of a seated NPC's front is unreliable, so the close-up is a cine
(`closeup_hall.cine`, world coordinates of a logged seat). (Fixed in round 2, §7: the front was
right, the look point was wrong.)

## 7. Round 2 (2026-10-11): idle breaks, standers who talk, across the aisle, `frame npc` seated

### What was wrong

- **Standers at the Hogsmeade well hardly fidgeted** (render-126/127: ~4 NPC `idle fidget` lines a
  session). Root cause: HL's idle breaks (`anim::runtime::idle_fidgets`, `Hu_BM_IdleBreak_LF_*`)
  only play while nothing is held, and almost every stander holds a clip: talkers and listeners
  held HL's 64 s `Conv_Listen` / `Conv_Talk` loops, a lone talker held the freestanding 4-person
  loop (talking to the air), browsers the browse loop. In render-127's well take, talkers and idle
  standers had **0 idle breaks per minute** and a median of **2 clips** each. (The runtime's
  fidget log is also capped at 40 lines a session, mostly the players', so "4 a session"
  undercounted; the `npc-anim` log is the measure.)
- **Idle standers never conversed**: only `Talk` bodies formed conversations; two `Idle` NPCs
  standing side by side stood apart.
- **No across-the-aisle chat**: HL's `_180` table clips were not used.
- **`frame npc` on a seated NPC framed the air**: the look point took the head bone only if it was
  0.5 m above the avatar's *origin*, which floats `FLOAT_HEIGHT` (~0.9 m) over the feet. A diner's
  head is ~0.25 m above the origin, so it fell back to 1.55 m above the origin (1.3 m over the
  diner's head) whatever the yaw. The front itself (`GlobalTransform::forward`) was right: yaw 0
  is face-on, from across the table.

### Changes

- **Listener idle breaks** (`npc_life::listen` / `stand_break`): every `npclife.stand_break_min/max_secs`
  (7-13 s, per-NPC clock) a listener of a pair or of a 5+ conversation (and a talker's partner while
  listening) drops its listen loop for `BROWSE_BREAK_S` (4.5 s) and plays one of HL's 7 LF idle
  breaks (`fidget` → `AnimOverlay::play`), still looking at the speaker (role `listen-break`).
  Per-slot 3-4 person choreographies are left alone (their slots are authored together).
- **A truly lone talker stands** (role `stand`): no held clip, so HL's idle stance and the runtime
  idle breaks (6-16 s) play, with glances at players. Its partner search reaches 1.5 x
  `talk_group_m` (a talk station's other place, a browser at the next stall), so the well's
  "alone" talkers now talk to the browser 3.4 m off.
- **Idle standers converse** (`idle_joiner`): an `Idle` student / staff / townsperson standing still
  for `npclife.stand_settle_secs` (3 s; `net::npcs::task_overlays` tracks it per body, so a walker
  pausing at a waypoint never joins) joins standing conversations with talkers or other settled
  standers within `talk_group_m`. A lone idle stander is not a conversation.
- **Across the aisle** (`aisle_pairs`, `aisle_pair`): diners back to back across the aisle between
  adjacent tables (opposite facings, each behind the other within `npclife.aisle_reach_m`, lateral
  offset < 0.7 m; Great Hall back-to-back benches are 1.65 m apart, diners across a table 3.3 m)
  pair up nearest first. Each pair keeps stretches of 18-34 s (`aisle_turn_*`); in
  `npclife.aisle_share` (0.3) of them both sit turned round on the bench with one of HL's `_180`
  clips (`npc.ron` `aisle_m1..m4` = `StuM_STN_SIT_TableBench_180_v01 / _LeanBack_v01 / _LeanBack_v02
  / _whisper_v01`, `aisle_f1..f3` = `StuF_..._180_v01 / _180_v02 / _180LeanFwd_v01`; their root is
  turned 180 deg, blend 1.1 s) and look at each other. `Choice::turned` / `NpcLook::turned` makes
  `npc_look_at` turn the head from the body's back. Turned diners leave their table group for that
  stretch.
- **Optional overlay clips** (`anim::runtime::optional_clip`): any clip no state plays (table,
  bench, aisle, vendor, fidget clips) that the install can't provide now drops only its overlays
  (the `a|b` fallbacks take over) instead of failing the whole `npc` set.
- **`frame npc`** (`camframe::npc_look_point`): look point = the highest head bone above the knees
  (feet + 0.6 m), else eye height (seated 1.15 m / standing 1.6 m above the feet). New needle
  `role:<role>` (what `npc_life` has the NPC doing): `frame npc role:meal-talk 1.35 0 4` = a diner
  talking, face-on from across its table; `frame npc role:aisle 1.7 180 6` = an aisle chatter, whose
  face is on its back side. The NPC found is kept until the step changes.
- Properties: `npclife.aisle_share`, `aisle_turn_min_secs`, `aisle_turn_max_secs`, `aisle_reach_m`,
  `stand_settle_secs`, `stand_break_min_secs`, `stand_break_max_secs` (docs/properties/npclife.md
  regenerated; `props dump --check` current).

### Verification (2026-10-11)

Release build, one client per take with cine capture (`OPENHL_CAPTURE_DIR`, 960x540 offscreen,
unfocused), the trailer's warmed scratch home, volume 0.001, clock frozen, living NPCs on, `--npcs
60` (30 named diners embodied at 18:40). Scripts: `scratch/livingnpc/run2.sh`, `summarise2.py`;
runs `runs/hall90`, `runs/hall60`, `runs/hogs2` (bot-shot sheets `sheet_<c|d|e|f|t|l|s>.png`, cine
sheets `sheet_wide.png`, `sheet_well.png`; raw frames deleted).

| | render-127 well (before) | `hogs2` well | `hall60` Great Hall 18:40 |
|---|---|---|---|
| idle breaks per standing talker / idle stander per minute | **0.0** | **3.8** | 3.6 |
| idle breaks per stander incl. browsers, per minute | 1.8 | 3.5 | 3.7 |
| distinct clips per Talk NPC (held + fidgets), median | 2 | 10 | 8 |
| standing talkers with a look target | 88 % | 98 % | 73 % (incl. `stand`) |
| idle-stander samples in a conversation role | 0 | 295 of 424 | — |
| diners: distinct clips, median / max | — | — | 6 / 10 (51 diners) |
| diner samples with a look target | — | — | 35 % (hall90: 46 %) |
| diners turned round across the aisle at some point | — | — | 24 of 51 (hall90: 36 of 73) |

In-view hand motion per 2 s: listeners 7-20 cm, listen breaks 17 cm, speakers 19-25 cm, aisle
chatters 2 cm (HL's `_180` loops are calm), a lone `stand` 2.5 cm between breaks.

**Face-on table close-up**: `runs/hall60/sheet_c.png`, `sheet_d.png` and `runs/hall90/sheet_c.png`
(`frame npc role:meal-talk 1.35 0 4`): the talker face-on across the table, gesturing, the look
point on the seated head (`look point y 11.36`, was 12.65). The hall at 18:40 is dark, and the step
catches whoever talks nearest the player, often an end seat with few neighbours in frame: for the
trailer, start the step next to the middle of a bench, or pick a seat and moment from the
`npc-anim` log (`role=meal-talk`). Across the aisle: `runs/hall90/sheet_e.png` (a diner turned
round on the bench, head toward his partner).

**Crowd cap: not raised.** The same setup, back to back:

| | `hall60` (`--crowd 60`: 60 crowd + 30 named = 90 NPCs) | `hall90` (`--crowd 90`: 83 crowd + 30 = 113 NPCs) |
|---|---|---|
| frame p50 during the table close-ups (T0+35..95 s) | 16.6-20.7 ms, median ~19.5 | 19.1-26.0 ms, median ~24 |
| frame p50, whole take after T0+30 | median 21.8 ms | median 22.2 ms |
| rig evaluations per frame (LOD) | ~11 | ~14 |

About 90 NPCs (today's cap of 60 crowd plus the named diners) runs at 50-60 fps in the close-ups.
113 doesn't hold 56-60 fps; it runs at about 42. Caveat: other agents' cargo builds were running
on the PC during these takes, so the absolute numbers are pessimistic (render-127 measured 16.5 ms
p50 at 69 NPCs). The difference between the two takes is what to read. `DEFAULT_CROWD` stays 60. A
fuller hall needs the NPC render cost brought down first: rig evaluations, and the 579-687
unshadowed meshes per frame.

**Tests**: `net::npc_life`: the new tests are `listeners_take_idle_breaks` (2-10 breaks per
listening minute, at least 4 different fidgets, gaze kept), `idle_standers_converse` and
`aisle_pairs_turn_round` (back-to-back benches pair seat by seat and across-table seats never
pair; both turn together and look at each other, 12-50 % of the time). `lone_talker_talks_to_company`
is updated. Also `camframe::look_point_seated_and_standing`, `anim::runtime::optional_tests` and
`anim::def::shipped_animsets_parse_and_validate`.

**Unverified**: whether HL's `_180` clips sit exactly on our bench seat offsets at every seat (checked
by eye on one pair, `hall90/sheet_e.png`). Crowd strollers walking through players belongs to the
collision agent (server `nav.rs`); no hook in `population.rs` was needed this round.

## 8. NPC frame cost and the crowd cap (npcperf, 2026-10-11)

### Re-measured on a quiet box

The §7 takes (19.5 ms at 90 NPCs, 24 ms at 113) ran while other agents were building. The same
harness (`scratch/livingnpc/run2.sh` + `summarise2.py`; quiet copy `scratch/npcperf/run2q.sh`),
with `QUIET.lock` held and no cargo/rustc or other game running:

| take (Great Hall, Mon 18:40) | NPCs | p50, close-ups (T0+35..95) | p50, whole take | MAIN | RENDER |
|---|---|---|---|---|---|
| `before60` (living-NPC agent's `bin3`) | 90 | 16.55 (max 17.4) | 16.44 | 11.55 | 14.71 |
| `after60` (this round) | 90 | 16.60 (max 17.5) | 16.52 | 9.89 | 12.66 |
| `base90` (this build, old look-at/cloth paths) | 113 | 16.87 (max 18.4) | 16.46 | – | – |
| **`final90`** (this round, final build) | **113** | **16.64** (max 17.5) | 16.52 | 9.75 | 12.95 |

MAIN / RENDER are the per-thread schedule means (ms, `OPENHL_FRAME_PHASES=1`). In these takes the
window never runs faster than ~60 fps (p50 floor ~16.4 ms, even with every NPC hidden), so the
p50 shows "holds 60" or not; the schedule times show the headroom left: ~5-7 ms on the main
thread, ~4 ms on the render thread at 113 NPCs. One take (`after90`, 07:14-07:25) was discarded:
another agent ran a headless bot during it.

### Where an NPC's frame time goes (in-session A/B, `OPENHL_NPC_AB=15`, 113 NPCs, take `p1`)

Hidden → animation LOD on, the close-up / the whole hall from 18 m: main thread +1.8 / +3.4 ms
(transform propagation +1.0 / +2.7, Bevy's animation evaluation +0.5 / +1.8), render thread
+2.1 / +1.8 ms (draw encoding and batching). The state machines (`drive`, overlays, fidgets) cost
~0.1 ms, look-at + robe cloth ~0.2 ms of their own; their cost was the transform changes they
caused. Without LOD (`Full`) the main thread is +5.3 / +5.2 ms.

### Changes

- **Look-at only on evaluated frames** (`net::npcs::npc_look_at`): a head/neck/eye turn is written
  only when the rig's animation was evaluated this frame (real graph handle swapped in by
  `npc_anim_lod`); skipped and frozen rigs keep their pose, last turn included. Still LOD-safe:
  the "take last frame's turn off first" bookkeeping is unchanged, and the turn keeps easing on
  every frame. Test `look_at_writes_only_evaluated_rigs`. `OPENHL_NPC_LOOK_EVERY_FRAME=1` = old.
- **Robe cloth joints only when what they follow moved** (`appearance::cloth::drive_cloth_joints`,
  change-detected target / parent; the every-other-frame skip at 25-70 m only applies to the old
  path). Test `cloth_joints_follow_only_moved_targets`. `OPENHL_CLOTH_EVERY_FRAME=1` = old.
- **Off-screen NPCs cast no shadow beyond 4 m** (`NPC_OFFSCREEN_SHADOW_M`; on screen = a 2.5 m
  sphere in the frustum, re-checked every 0.2 s), and off-screen rigs beyond 4 m freeze
  (`freeze_offscreen_rigs`, was beyond the 15 m shadow range). On-screen NPCs within
  `NPC_SHADOW_M` (15 m) still cast.
- **Animation rate ladder** (`anim_period`): full rate at screen size ≥ 0.15 (within ~14 m at a
  55° FOV) unchanged; 30 Hz to 0.10 (was 0.08), 20 Hz to 0.06 (was 0.05), then 15 Hz; 5 Hz off
  screen.
- Overlay nodes: only the ones weighted last frame are zeroed (`anim::runtime::drive_overlays`).
- Diagnostics: `npcs: cpu | anim eval … | look-at + cloth … | machines …` every 5 s with
  `OPENHL_FRAME_LOG=1`; `OPENHL_NPCPERF_AB=<s>` flips all of the above between old and new every
  `s` seconds (`npcs: npcperf ab: old|new`), analysed by `scratch/npcperf/ab.py`.

In-session A/B old → new at 113 NPCs (take `ab3`, quiet): close-up main thread 10.64 → 10.06 ms
(transform propagation 3.28 → 2.62), animation evaluation 1.42 → 1.06 ms; whole hall 12.28 →
12.06 ms. (`ab2`, a busier moment: close-up 14.95 → 14.02, p50 17.09 → 16.71.)

**Crowd cap raised: `DEFAULT_CROWD` 60 → 90** (`crates/server/src/population.rs`, `--crowd`):
+30 crowd bodies, 113 NPCs in the hall at dinner instead of 90, holding 60 fps (`final90`).

Contact sheets: `scratch/npcperf/runs/{before60,after60,final90}/sheet_<c|d|e|f>.png`. Faces,
hands and hair up close are unchanged (full rate and LOD0 there); the newer builds look darker in
the hall because of lighting work in the same tree, not this change.

### Knobs for quality tiers (hardware scaling)

| knob | where | default | effect |
|---|---|---|---|
| `--crowd` / `DEFAULT_CROWD` | server | 90 | crowd bodies at once (named NPCs come on top) |
| `OPENHL_NPC_DRAW_M` / `NPC_DRAW_M` | client | 40 m | NPCs beyond aren't drawn or animated |
| `OPENHL_NPC_SHADOW_M` / `NPC_SHADOW_M` | client | 15 m | NPC shadow range (on screen) |
| `NPC_OFFSCREEN_SHADOW_M` | client | 4 m | off-screen NPCs beyond cast no shadow and freeze |
| `OPENHL_NPC_DETAIL_M` / `NPC_DETAIL_M` | client | 8 m | teeth and tongue hidden beyond (eyes, lashes and eye occlusion follow the LOD section map since 2026-10-27; `OPENHL_NPC_EYE_DETAIL=0` hides them by distance too) |
| `OPENHL_NPC_URO_SCALE` | client | 1.0 | scales the animation-rate thresholds (>1: lower rates nearer) |
| `anim_period` ladder | client | 1 / 2 / 3 / 4 frames at screen ≥ 0.15 / 0.10 / 0.06 / less; 12 off screen | URO |
| `OPENHL_NPC_MESH_LOD=0` | client | on | HL mesh LODs 0/2/4 by screen size (`mesh_lod_for`) |
| `OPENHL_NPC_ANIM_LOD=0` | client | on | (diagnostic) every rig evaluated every frame |

**Unverified**: the hall from the high table, Hogsmeade at 113+ NPCs, and machines slower than
the RTX 3070 box; and the 60 fps ceiling of the capture window hides how far below 16.7 ms the
frame actually is.

## 9. NPC detail tiers (schedule agent, 2026-10-30)

The schedule pass filled the Great Hall, courtyards and Hogsmeade (108-160 NPCs near the player), and a
storm take once dropped to 7.9 fps and the safety watchdog closed the client. Tiers in
`net::npcs::lod_tiers`, on top of §8 (screen-size URO ladder, 40 m draw distance, 15 m shadows):

| Tier | Rule | Escape |
|---|---|---|
| Near | within `OPENHL_NPC_LOD_NEAR_M` (12 m): full rate, head turns to 18 m, never culled by the cap | `OPENHL_NPC_LOD_NEAR_M` |
| Mid | 12-22 m: rig evaluated at most every 2nd frame; 22-32 m every 4th | `OPENHL_NPC_LOD_MID_M` |
| Far | 32-40 m: pose held, re-posed every 12th frame (no per-frame skinning); beyond 40 m not drawn | `OPENHL_NPC_LOD_FAR_M`, `OPENHL_NPC_DRAW_M` |
| Edge | 35-40 m: the body dithers away; it also fades when it turns visible, drops under the cap, or the server takes it away (`net/npcs/fade.rs`). Crowd rows in a player's view fill from 48 m (`npc.fill_seen_m`), hidden rows at HL's `FillDistance`; a filled row lingers 20 s and its members stay while watched | `OPENHL_NPC_FADE`, `npc.fill_seen_m`, `npc.crowd_linger_secs`, `npc.watched_m` |
| Cap | at most 64 NPC bodies drawn, nearest first, 8 ranks of hysteresis | `OPENHL_NPC_LOD_CAP` |
| Shadows | the nearest 12 NPCs within the shadow distance cast | `OPENHL_NPC_LOD_SHADOWS` |

`OPENHL_NPC_LOD=0` turns them all off; `OPENHL_NPC_LOD_AB=<s>` flips them in one session (the
`npcs: cost` line, `OPENHL_FRAME_LOG=1`, now also prints the frame mean / p95 and the tier state).
Creatures keep the screen-size ladder only (combat reads them). Face animation needs no new tier:
NPC heads load without morph targets, and the face module's own LOD is 15 m (`face::LOD_M`).

Measured (in-session A/B, 960x540 Medium, budget 3400, one capture client, `scratch\npcsched\m.sh 5 ab`):

| Scene | NPCs (drawn off -> on) | tiers off: mean / p95 | tiers on: mean / p95 |
|---|---|---|---|
| Great Hall, Mon 19:00 | 111 (88 -> 71) | 26.8 / 36.4 ms (37 fps) | 24.2 / 30.8 ms (41 fps) |
| Transfiguration courtyard, storm | 155 (39 -> 38) | 27.4 / 34.7 ms | 27.8 / 34.4 ms (36 fps) |
| Hogsmeade plaza, storm | 149 (27 -> 27) | 28.9 / 40.8 ms (35 fps) | 24.4 / 29.4 ms (41 fps) |

Where the frame goes (same takes): render thread 21-27 ms, of it graph encode + submit ~15.6 ms and
batching 3.5-5.6 ms; main thread 19-23 ms (transform propagation 3.5-4.5, visibility 5-6); the NPCs'
own CPU is small (animation evaluation 1.4-1.8 ms, look-at + cloth 0.3 ms, machines 0.2-0.26 ms).
The NPC share is draws (per-piece skinned draws in every pass) - hence the cap and the shadow limit.
In the storms most NPCs are already past the 40 m draw distance; the frame there is the world and
the weather. The 7.9 fps collapse did not recur in three storm takes (35-49 fps).

## 10. NPC alive round 2 (npc2 agent, 2026-10-30, protocol 0033)

- **Startled** (`NpcTask::React`): `npc_life::single` holds one of HL's `DragonFight_React_*` one-shots
  (`react_scared_1/2`, `react_small_1/2`, `react_stepback_1/2` in `assets/animsets/npc.ron`, Full body) from
  its start, picked by the body's stable key; `task_overlays` runs its pass in the frame a `React` task
  arrives instead of waiting for the next half second. The server holds the body still for
  `npc.spell_flinch_secs` (1.6 s), then steps it back (`population::spell_clear`).
- **Ground sitting** (`NpcTask::GroundSit`): HL's `FreeSit_Bored` / `_Observe` loops by gender
  (`groundsit_*`), changing per `npclife.sit_pick_secs`; eyes at `GROUND_EYES` (0.8 m) for look-at.
- **Look spawn cap** (`OPENHL_NPC_LOOKS_PER_FRAME`, default 2): new looks queue (`LookQueued`) and
  start their scenes nearest the camera first; `bind_look_pieces` binds at most 8 x that per frame.
- **Joint cost** (frame-time hand-off): fine joints off beyond `OPENHL_NPC_COARSE_M` (12 m) whatever the mesh
  LOD; seated / eating / ground-sitting bodies beyond `OPENHL_NPC_SEATED_HALF_M` (6 m) at most every 2nd frame
  (Great Hall dinner A/B: transform propagate 3.65 -> 3.34 ms, p95 26.0 -> 23.8 ms).
- Escapes: `OPENHL_NPC_REACT_CLIPS`, `OPENHL_NPC_GROUND_SIT`, `OPENHL_NPC_SEAT_PIN`,
  `OPENHL_NPC_LOOKS_PER_FRAME`, `OPENHL_NPC_COARSE_M`, `OPENHL_NPC_SEATED_HALF_M` (docs/properties/env-escapes.md). Numbers and sheets:
  `%LOCALAPPDATA%\OpenHL\scratch\notes\npc2-protocol.md`.
