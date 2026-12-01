# M3b — Every movement mode, server-authoritative (design note, for approval)

Source: docs/research/movement-and-npcs.md Part A. Builds on M3 (inputs → server simulates →
replicate; client predicts its own player).

**Done when:** you can walk/jog/sprint/jump/fall, swim, mount a broom and fly (take-off, hover,
fly, boost, bank, land), and ride a hippogriff (ground + flight) and a graphorn — and another
player sees it smooth and correctly animated; speed/altitude hacks are impossible by
construction.

## Shared simulation (crates/shared, runs identically on server + predicting client)
- **Mode state machine**: `Ground` (walk/jog/sprint), `Air` (jump/fall, landing), `Swim`,
  `Broom` (hover/fly/boost/turbo), `MountGround` (hippogriff/graphorn/thestral gaits),
  `MountFly` (hippogriff/thestral flight/glide/dive), plus transitions (mount, dismount,
  take-off, land, water entry/exit) as **inputs** the server validates.
- **Physics**: tnua/avian for Ground/Air/Swim (as now); broom and mounted flight use a small
  deterministic kinematic integrator driven by HL's own data — `DA_FlyingBroomPhysics_FreeRoamAlt`
  per-axis impulse/max-speed/damping, speed-dependent yaw turn rate, tier multipliers
  (Tier01–04), `DA_BroomFlyHeights` regional altitude caps; mount gaits/flight from HL's mount
  data. Collision via avian shape casts.
- **Rider**: a child transform of the mount (never simulated separately); rider anim set chosen
  by mount type.
- **Input** gains: mount/dismount, boost/turbo, ascend/descend, mount selection.

## Replication
Mode byte, mount entity + type, velocity, lean/roll/pitch for animation, boost state — added to
the replicated movement state; remote mounts/riders interpolate like players.

## Animation
Per-creature anim-set files (existing data-driven schema): `broom_rider.ron`, `hippogriff.ron`
(~160 HL clips), `hippogriff_rider.ron`, `graphorn.ron`, `graphorn_rider.ron`, `swim` states in
`biped.ron`. Mount meshes/skeletons through the runtime asset core (hippogriff = 263 joints —
the 256-joint Bevy limit needs splitting or a raised limit).

## Anti-cheat
Per-mode caps from the same data (speed, altitude, turn rate); since the server simulates
inputs, no position is ever trusted.

## Order
Broom → hippogriff (ground+flight) → graphorn → swim → thestral/others.

## As built — broom slice (2026-09-30)

The broom is done in code; the hippogriff, graphorn, swim and thestral are not started.

### Shared simulation (`crates/shared/src/flight.rs`)
- **Model:** a deterministic per-axis integrator driven by `DA_FlyingBroomPhysics_FreeRoamAlt`'s own numbers (research §A.1).
  - Each gait (Hover / Passive / Boost / Turbo) has forward and vertical axes of (impulse, max speed, min→max damping while pushing, idle damping), plus the lateral axis.
  - Impulses are UE force per second on a 100 kg pawn, so `accel = impulse / 100 · 0.01` m/s².
  - Top speeds: 7 / 15 / 20 / 28 m/s forward, 6 / 8.5 m/s vertical, 5 m/s strafe.
- **Yaw:** a spring toward the camera yaw with half-life 0.45 s × (hover interp / gait interp). Turning is slower at speed, as in HL: 0.45 / 0.78 / 0.90 / 0.98 s.
- **Attitude:** bank follows the yaw rate and strafe (limits from `*MaxAnimTurn`); pitch follows the climb. Both are smoothed with `AnimSpeedHalflife` 0.2 s.
- **Height limits:** a `GroundBuffer` of 1.2 m (a down-cast sphere), and descending into the ground lands. `ALTITUDE_CEILING` is 172 m (HL's `HogwartsCastleBounds` height), with climbing fading through the 10 m `CeilingBuffer`.
- **State:** `Flight` holds all flight state (mode, gait, axis speeds, yaw, bank, pitch, the button edge, ticks). It is replicated and predicted with rollback like the body.
  - Every tick the mode drives tnua (`TnuaToggle::SenseOnly` while flying, so no motor forces) and `GravityScale`, so a rollback restores them.
  - The body keeps its collider, so walls stop brooms.
- **Input:** `PlayerInput` gains `broom` (edge toggles mount / dismount), `descend`, `turbo` and `pitch` (camera pitch; level at the default camera). Boost is `sprint` and up is `jump`.
- **Other rules:**
  - Knocked-out players are forced off the broom (`FlightBlocked` from `CombatState`).
  - Casting is refused on a broom, on both server and client.
  - The network speed cap for flyers is the total 32.2 m/s (turbo × 1.15), in place of the 12 m/s ground cap.

### Replication
`NetLoco` carries mode, gait, bank and pitch per snapshot, so remote attitude is time-aligned with position. `RemoteView` interpolates bank and pitch, and never blends across a mount change. The protocol id is `…0004`.

### Client
- **Controls:** B mounts / dismounts, Space climbs, C descends, Shift boosts, R turbos, and the camera pitch steers.
- **Rider animation:** HL's "NoStirrups" rider clips (`Hu_Broom_Mount_Hover`, `…Hover_Idle`, `…Hover_Fly_Fwd`, `…Idle_Fwd`, `…Turbo_Fwd`, exported to `scratch\m3b`, copied beside the biped clips).
  - They drive new `BroomMount` and `BroomFly` states. `BroomFly` is a speed blend over hover 0, hover-forward 7, passive 15 and turbo 28 m/s.
  - The anim schema gained `Cond::OnBroom` / `OnFoot` and `Param::Speed`. While on a broom, only transitions that name `OnBroom` are considered, so jump / fall / land never fire mid-flight.
- **Broom mesh:** `SK_FlyingClassBroom_01` (`net/broom.rs`), placed by inverting the broom skeleton's `playerAttachSocket`.
  - That socket is on bone `broomSocket` with roll −90°, which becomes −90° about X after the export's handedness flip. The placement is measured from the loaded scene.
  - Bank and pitch tilt the whole visual about the seat.
  - It works offline and online, for local and remote characters.
- **Bots:** `--bot flyer` mounts, climbs, flies a lap through every gait, hovers, lands and repeats. Script steps are `broom`, `fly <gait> <yaw> <pitch> <secs>`, `up`, `down`.
- **Asset source:** the `scratch://` asset source (play.rs) loads hlconv exports from `%LOCALAPPDATA%\OpenHL\scratch`, because Bevy refuses absolute paths. The M6 wand needed this too.

### Verified
- **Unit tests** are written (`flight.rs`: gaits reach HL's top speeds within 5 s, idle drift decays, turning slows with speed, caps hold) but **not run**: Smart App Control blocked the test binary `target\debug\deps\shared-62ab90c16eeea0eb.exe` earlier in the session.
- **Exports:** hlconv exported all rider clips except `Hu_Broom_FlyNoStirrups_Hover_Idle_Up_anm` (IndexOutOfRange in the exporter). `Hover_Idle_Dn` is additive and unused.
- **Anim set:** loads with 0 unresolved tracks (window log of run `m6_win1`); 6 states.
- **Builds:** everything builds, and clippy is clean for these files.

### Not yet verified live
The flight run (`scratchpad/m3b_test.ps1`: server + 2 `flyer` bots + a windowed client that mounts, flies each gait, banks, watches remote flyers and lands) has not run. Smart App Control blocked the rebuilt `target\debug\openhl-server.exe` at launch twice (the 02:30 and 03:00 builds), and I did not rebuild to re-roll. Things that need eyes when it runs:
- the broom's placement under the rider (the socket inversion is computed, but I haven't seen it);
- the bank sign;
- the ground-buffer landing.

### Next
- Hippogriff: 263 joints, which exceeds Bevy's 256-joint limit, so the rig must be split or the limit raised; ~160 `HIPP_` clips.
- Graphorn catalogue, swim, thestral.

### Update (2026-09-30): verified on screen, fixes, hippogriff
- **Broom placement fixed.** The socket-roll maths stood the broom upright beside the rider. It is now oriented from the broom's own bones (`headSocket` forward, `bristles_01` behind, seat `broomSocket` on the rider's root). Screenshots in `scratchpad/m3b_v5/`: side view (`m3b_hover_side.png`), front view (`m3b_hover_front.png`), and a banked turn (`m3b_bank_front.png`: the broom rolled into the turn with bristles trailing). The bot's new `orbit <deg>` step gives these side and front views.
- **Crash fixed.** `hlmaterial` panicked applying a material to a broom that had just been despawned. That insert is now `try_insert`, and the broom is hidden on foot instead of despawned.
- **Server-side flight:** the windowed player flew Hover / Passive / Turbo at 12–28 m altitude, landed, remounted and dismounted (server log `on broom (...)`). The flyer bots reached Boost 19.2 m/s and Turbo 28.0 m/s.
- **Caveat (low fps):** this machine's windowed client dropped to 7–10 fps after load in these runs. With no input delay, a slow client's input ticks reach the server after it has simulated them, so a 0.15 s scripted broom press could be missed; bot presses now last 0.6 s. A low-fps human client will feel the same lag on any input. That is a netcode tuning item: an input-timeline margin or a small input delay.
- **Hippogriff: the 263-joint limit is handled.**
  - `crates/client/src/skin_compact.rs` rewrites any skinned mesh over Bevy's 256 joints to just the joints its vertices weight: joint indices remapped, bind poses and joint list cut, cached per asset. The hippogriff's 7 primitives weight 3–137 joints each (219 in total).
  - `assets/animsets/hippogriff.ron` now has the ground gaits (idle, walk, trot, gallop at HL's 1.5 / 3.6 / 11.34 m/s), takeoff, hover / fly / glide by speed, landing and fall (clips in `scratch\m3b\hippogriff`).
  - Verified in the viewer: speed-ramp frames (`scratchpad/hipp/hippogriff_*.png`) and close-ups (`scratchpad/hipp/close_fly.png`, `close_gallop.png`), fully textured with no skinning distortion.
  - Next: the mount itself, a hippogriff controller (ground gaits + flight on the broom integrator with the mount's speeds) and the rider seat.

### Update 2 (2026-09-30): hippogriff mount
- **Simulation** (shared `flight.rs`): `MoveMode::MountGround` / `MountFly`. **G** summons / dismisses the mount.
  - On the ground, tnua drives the body at HL's mount gaits: walk 1.5, trot 3.6 (default), gallop 11.34 m/s (sprint).
  - Space takes off.
  - In the air, the broom integrator runs with the hippogriff's table: hover 3, slow 12, fast 18 m/s.
  - Descending onto the ground lands the mount; you stay mounted.
  - Casting is refused while riding.
  - The protocol id is `…0006`.
- **Visuals** (`net/mount.rs`): `SK_Hippogriff` with its own materials (`hlmaterial::add_dir`) is spawned beside the rider under the same body, animated by `hippogriff.ron`. The rider's root sits on the creature's `attachment_mount_01` bone, and the rider plays HL's paired `Hu_Ride_HIPP_*` clips (new `RideGround` / `RideTakeoff` / `RideFly` / `RideLand` states in biped.ron; `Cond::Mounted` / `MountFlying`). The camera pulls back while mounted.
- **Evidence:** `scratchpad/hipp_h2_sheet.png`:
  - the rider seated on the textured creature, from the back, side and front;
  - walking and galloping at 8.9 m/s;
  - take-off with wings up;
  - hover, fly and a banked turn.
- **Not done yet:**
  - mount / dismount transition clips;
  - the mount's own (larger) collider (the rider's capsule is used);
  - the graphorn;
  - swimming;
  - the thestral.
- **Low-fps inputs:** the client's lead over the server now tracks its worst recent frame time (`net::adapt_input_margin`: margin = 2 + worst frame in ticks, up to 16), with no input delay. In the runs it followed 94–312 ms frames with an 8–16 tick lead, and the scripted presses registered.

### Backlog item 8 live check (2026-10-01): thestral seat, graphorn/thestral animsets, camera, swim

Running `scratchpad/m3b_mounts/mounts.bot` (release build) surfaced three real bugs, all fixed
and re-verified live (screenshots in `%LOCALAPPDATA%\OpenHL\scratch\verify\mounts\`):

- **Graphorn and thestral never animated.** `play.rs`'s optional animset list
  (`crate::anim::register_sources_lenient`) only ever had `"hippogriff"` — `graphorn.ron` and
  `thestral.ron` existed on disk but were never registered, so mounting either logged
  `animset '…' was not registered` and rode a static, unposed mesh (and, for the thestral, no
  visible mesh at all in the shots taken — see below). Fixed by adding both to `play.rs`'s
  `optional` vec. Both now animate correctly (`mounts_graphorn_move.png`, `mounts_thestral_*.png`
  show walk/gallop/hover/fly cycling normally).
- **Thestral rider seat used the wrong bone** (the task's "wrong seat bone — camera inside its
  head"). `net/mount.rs`'s `SEAT_BONE` was hardcoded to `attachment_mount_01` for every mount
  kind. `cargo run -p hlassets --example mount_bones_probe -- <skeleton path>` (new dev tool,
  dumps bones + their bind-pose world position) showed why this only ever looked right for two
  of the three kinds: on the hippogriff and graphorn, `attachment_mount_01`'s bind-pose transform
  is bit-identical to `spine02`'s own (a zero-offset alias bone) — the bug was latent, not
  visible. The thestral's `attachment_mount_01` is a real, separately-placed bone a third of the
  way up its unusually long neck (bind-pose Z 135.6 vs. `spine02`'s 113.0, head at 169.6 — all in
  the skeleton's own local cm), so its rider (and the camera that follows it) sat up inside the
  neck/head. Fixed by preferring `spine02` (what HL's own `MountSocket` socket is actually
  anchored to) over `attachment_mount_01`, with the old bone kept as a fallback. Confirmed in
  `mounts_thestral_move.png`/`_air.png`: the rider now sits on the back, clear of the neck.
- **Graphorn chase camera clipped into its own bulk once it actually animated.**
  `camera.rs::follow` used one fixed mounted pull-back (`lift 1.0, arm 2.0`) for every kind,
  tuned against the hippogriff; the graphorn is roughly twice its bulk (bind-pose withers ~2.3 m
  vs. ~1.1 m, head ~2.7 m vs. ~1.9 m, same probe tool). With the animset fix above making it
  actually move, this produced a camera sitting right on the creature's back
  (`mounts_graphorn_idle.png` pre-fix: a close-up of the rider's own leg against grey flank).
  Fixed with a per-kind pull-back (`Graphorn => (1.8, 3.2, 0.0)`, others unchanged). Re-shot
  pulled the camera back correctly; the test's own spawn point (a narrow colonnade) still clips
  the camera into nearby walls for a graphorn specifically — an environment-size mismatch, not a
  camera-tuning bug, and not re-tested in an open field this pass.
- **Swim is further along than this doc's own "not started" said.** `MoveMode::Swim`,
  `server::swim` (water-volume-driven, from `water.json`'s `swim_volumes`) and `biped.ron`'s
  `swim_idle/slow/fwd` states all exist in code (built alongside the water backlog item, not
  cross-referenced back into this doc at the time). A live swim test was attempted this pass
  (Floo to `FT_HW_Boathouse`, on the Black Lake shore) but the point is undiscovered on a fresh
  character, so the request was refused and the map screen was left stuck open (no close-on-
  refusal feedback — a small UX gap, not chased further) with input blocked the whole run; the
  walk-to-the-lake live test did not happen this session. Needs either a known walk route/
  coordinates from the default spawn to open water, or a pre-discovered Floo point, next time.

### Bot scripting additions (backlog item 8)

- `cast`/`castat`'s spell-name matching (`net/bot.rs::find_spell`) now ignores case, spaces and
  underscores — every one of the 9 new spells plus Ancient Magic has a multi-word display name
  (`"Arresto Momentum"`, `"Ancient Magic"`, ...) that a whitespace-split bot script could never
  have typed as one token before (`arrestomomentum`, `ancientmagic`, etc. now resolve). Confirmed
  live: all 8 original + 9 new spells cast without error or refusal from a bot script
  (`scratchpad/verify/spells.bot`); the Ancient Magic finisher correctly stayed un-sent at 0 %
  meter (client-side gating, matching the HUD's "red-tinted until full" — never reached the
  server, so it shows as neither a cast nor a refusal in `combat stats`), not separately tested
  at a full meter (needs a real fight to charge it).
- New `openhl assets`-style dev example `crates/hlassets/examples/mount_bones_probe.rs`: dumps a
  skeleton's bones (name, parent, bind-pose world position) and sockets, used for the seat-bone
  diagnosis above and the M4b creature-art decode check.

### Polish-round pass (2026-10-01): swim test still not landed, owl perch gap found

The previous attempt's blocker (Floo to `FT_HW_Boathouse` refused — undiscovered on a fresh
character) is now avoidable: the dungeons polish-round pass proved the server's `/tp <name> <x> <y>
<z>` admin console command (piped stdin from a `System.Diagnostics.Process`, confirmed intended for
this — the code has its own ".NET redirected stdin" BOM-handling) places a bot anywhere instantly,
no discovery needed. Used it to jump straight to the Black Lake near the boathouse
(`olf_hn_bb_feature_dockarea`/`hw_boathousestairway`, the same area `docs/design/water.md`'s
`shot_lake.png` and this doc's own "boathouse" perf spot use) instead of walking there.

**Still not conclusively demonstrated.** Three guessed points near the boathouse (`170,-62,-240`;
`130,-65,-210`; `60,-66,-160`, picked from this doc's and water.md's own camera-vantage coordinates,
not a confirmed shoreline) landed the bot in rock/cliff collision geometry at one, apparently near
the castle viaduct (not the lake at all) at another, and grounded in near-total darkness at the
third — none clearly in open water, and no screenshot showed the HUD's movement state as anything
but the ordinary grounded/airborne labels (no distinct "swim" indicator seen). So this pass again
didn't land a real swim screenshot, for the same root reason as before: nobody has yet written down
the Black Lake's actual open-water coordinates (or its surface height) anywhere in this repo. Next
attempt should probably start from an `openhl level --world --at ... --screenshot` scouting pass
*at the lake itself* (cheap, no server/bot needed) to read real water-surface coordinates off the
camera HUD before ever trying a networked `/tp`, rather than guessing from documentation written for
an unrelated purpose (camera vantage points, not shorelines) as this pass did.

**Owl "perch" doesn't exist as a behaviour to verify.** `server::wildlife`'s `Doing` state machine
for `"Owl"` (`flies: true, flee_m: 0.0`) only ever has a `Circle` state (`angle` advancing every
10 Hz tick, around its spawn point) — there is no land/perch state at all, so an owl flies in a
permanent circle above its spot and never comes down. Confirmed from the code
(`crates/server/src/wildlife.rs`'s `behave`), not re-verified live this pass given the swim-test
time already spent; flagged as a real gap against the task wording ("owl perch behaviour") rather
than assumed equivalent to circling.

## As built — traversal polish (2026-10-03)

### The bot `broom` / `mount` bug
Earlier tests found that bot `broom` / `mount` steps never changed the movement mode online. Headless runs at 60 fps toggled fine. The cause was the toggle itself: it was **edge-triggered on held booleans** (`PlayerInput::broom` / `mount`).
- A slow client sends a burst of input ticks per frame. If a press's ticks reach the server after it has simulated them, the server never sees the press.
- The client had predicted the toggle, so the next correction rolled it back.

**The fix: press counters.**
- `PlayerInput::broom_presses` / `mount_presses` (wrapping `u8`) replace the booleans. A press is any change of the counter, so it survives late or lost ticks: the next tick that arrives carries it.
- `Flight::broom_seen` / `mount_seen` hold the last counter acted on. A new body adopts the client's current counters on its first tick without acting on them (`Flight::synced`).
- `PlayerInput::neutral()` keeps the counters. It is used wherever input is blanked: stun gating, the transit curtain, and unplaced input. Zeroing a counter there would read as a press.

**The bot:** `broom` / `mount` steps press once, then wait (up to 6 s) for the server's `NetLoco.mode` to change, logging `bot: Broom confirmed by the server after …`.

**The server:** it logs every mode or phase change (`move: <name> Ground/None -> Broom/None (…) at …`). The stats line names the mode.

### Shared simulation (`flight.rs`, `movement.rs`)
**`MovePhase`**, a short scripted stretch inside a mode, in `Flight` (predicted, rolled back) and `Locomotion`. Lengths come from the clips:

| Phase | When | Length | Rooted |
|---|---|---|---|
| `Mount` | summoning a mount | 1.67 s (`Hu_Ride_HIPP_Mount_To_Standing`) | yes |
| `Dismount` | mount press on the ground; mode is already `Ground` and `mount_kind` still names the creature | 1.0 s (`…Dismount_From_Standing`) | yes |
| `BroomLand` | descending onto the ground, or a broom press within 1.7 m of it | 0.5 s (the touchdown half of `Hu_Broom_Mount_Hover_Land`) | yes |
| `HardLand` | landing from a fall faster than 13 m/s | 1.0 s (the knees part of `Hu_BM_Land_Hard_v2`, 2.5 s) | yes |
| `Charge` | graphorn: jump while above 60 % of gallop | 0.8 s | no (rams on at gallop) |

- **Broom dismount high up:** a broom press far from the ground drops you (`Hu_Broom_Dismount_JumpAir`, then fall).
- **Rooted** phases zero the tnua motion. No jump or dodge, no toggles mid-phase.
- **Fall damage:** HL has **none for players**.
  - `BP_Biped_Player` and its movement component carry no fall-damage property.
  - The only fall-damage curve in the data, `/Game/Data/ObjectStateData/C_FallDamage`, is for objects and creatures dropped by spells: 0 below 4 m, 25 % at 4 m, 50 % at 4.75 m, lethal from 5.5 m. It is exposed as `flight::object_fall_damage` for whoever wires spell drops.
  - A long fall therefore costs only the hard-landing root.
  - The soft / medium / hard thresholds (8 / 13 m/s) are ours. HL picks them in its compiled anim graph.
- **Wading:** from HL's `Hu_BM_MoveLoopWithWadingFwd_Blendspace`.
  - Its axes are Wading 0..1 × Speed 0..2. At full wading every gait plays `Hu_BM_Water_Walk_Loop_Fwd` (3.8 m in 4.0 s) at rate 1.0 / 1.15 / 1.3.
  - `Flight::wading` = depth 0.15 → 0.7 m mapped to 0 → 1, set by `sense_water`.
  - Gaits slow towards 1.09 m/s (walk) or 1.24 m/s (jog / sprint).
- **Broom boost meter:** HL's `DA_FlyingBroomStats_Tier01.BoostStats`.
  - Within 30 m of the ground, boost is free and the meter refills at 20/s.
  - Higher up, boost drains it at 15/s and it refills at 10/s.
  - Turbo drains 27/s (`TurboDecayRate`).
  - An empty meter drops Boost / Turbo to Passive until it re-arms at 25.
  - Ground sensing for flyers now reaches 40 m.
- **Sprint:** HL's `C_SprintModeSpeedCurve` is a flat 580 uu/s, which our 5.8 m/s already matched.

### Wire
- `NetLoco` gains `phase` and `wading` (u8). Remote views carry both: phase is an edge, wading is blended.
- Protocol id `…001d`.

### Animation (all HL clips, decoded natively by name)
- **Anim schema:** new `Cond::PhaseIs(MovePhase)`, `WadingAbove/Below`, and `LandImpactAbove/Below`.
  - The touchdown speed is tracked by each character's own state machine, so remote players get it with no wire field.
- **biped.ron states:**
  - Broom:
    - `BroomMountAir` (`Hu_Broom_Mount_Hover_fAir`, mounting from a jump or fall);
    - `BroomMountRun` (`Hu_Broom_Mount_Fly_fJog`);
    - `BroomLand` (`Hu_Broom_Mount_Hover_Land`; the broom stays visible through it);
    - `BroomDismount` (`Hu_Broom_NoStirrups_Dismount`);
    - `BroomDismountAir` (`Hu_Broom_Dismount_JumpAir`).
  - Ground:
    - `JumpSprint` (`Hu_BM_Jump_Sprint_LU`);
    - `LandMed` / `LandHard` (`Hu_BM_Land_Med_v2` / `Land_Hard_v2`, by touchdown speed);
    - `LandRun` / `LandSprint` (`Hu_BM_Land_2Jog_v4` / `2Sprint_v2`);
    - `Wade` (the water walk).
  - Mounts:
    - `RideMount*` / `RideDismount*` per kind (`Hu_Ride_{HIPP,Thes,Grap}_Mount_To_Standing` / `Dismount_From_Standing`);
    - `RideChargeGrap` (`Hu_Ride_Grap_Charging_Attack`).
- **Creature sets** (hippogriff / thestral / graphorn) gain `Mount` / `Dismount` (`<KIND>_BM_Mount_To_Standing` / `Dismount_From_Standing`). The graphorn also gains `Charge` (`GRAP_CMBT_Ride_Charging_Attack`).
- **Paired mount clips** keep their root motion. Decoded: the rider's `Reference` rises 1.34 m and moves 0.67 m forward on mounting, and drops 1.32 m on dismounting; the creature walks 1.68 m off.
  - Rider and creature share the actor root, so they meet by animation.
  - `net/mount.rs` seats the rider on `spine02` only once `Mount` ends, and keeps the creature visible through `Dismount`.
- **Door push:** when a door within 3.2 m of the local player starts to swing (`objects::behave::DoorPush`), `crate::traverse` plays HL's `Hu_Door_Push_Open_{Lft,Rht}` as an upper-body overlay.
  - The hand is on the leaf's free side. It plays at rate 0.72 with a 0.133 s blend in (research: `ABL_OpenDoor*Hand`, `UAblAnimRateGetter_OpenDoor`).
  - Doors open client-side, so only your own push shows.

### Camera (`camera.rs`)
- Per-mode framing uses HL's own arm lengths: `DA_PitchToTransformCurves_*`, `CameraLocationCurve` X at level pitch.

  | Mode | Arm |
  |---|---|
  | Broom | 4.75 m |
  | Hippogriff ground | 5.4 m |
  | Hippogriff gallop | 4.35 m |
  | Hippogriff flight | 6.65 m |
  | Graphorn | 6.32 m |
  | Graphorn gallop | 5.38 m |
  | Graphorn charge | 3.89 m |

  - These are scaled to our zoomable 4 m default.
  - Boosting pulls the camera 1 m in (`BP_AddCameraSpaceTranslation_Broom_Boost_New`).
  - Mode changes ease over 0.35 s.
- HL's boost dolly zoom (FOV 83) and the ambient flight camera animations are not done. The FOV is shared with rendering.

### Verified
- `cargo test -p shared --lib`: 35 pass, including the original broom tests (first run since SAC blocked them) and the new `toggle_rules`, `boost_meter_bands`, `wading_and_object_fall_curve`.
- `cargo check --workspace --all-targets` is clean for these files.
- **Headless bots** (release build; `scratch	ravel	raverse.bot`), flat server and real world collision, the latter with `--lag 80,30,10` on server and client (10 % loss each way, ~180 ms RTT) plus a second `flyer` bot watching:
  - every transition fired as designed: broom on / off high up → `HardLand` → broom → touchdown `BroomLand` → hippogriff `Mount` → `Dismount` → graphorn `Mount` → `Charge` (flat; the interior spawn was too small to gallop) → `Dismount`;
  - every bot press was confirmed by the server, 0.10–0.14 s without lag and 0.32–0.37 s with it;
  - 0 rollbacks steady-state (5 at join under lag).
  - The windowed look at the new clips is tester request `travel-1`.

### Not done / next
- Directional broom leans (`Hu_Broom_FlyNoStirrups_{Slow,Fast,Turbo}_{Lft,Rht,Up,Dn}`): the visual is banked as a whole.
- Mount-while-moving variants (`*_Mount_To_Trot`).
- Ledge climb (`Hu_Climb_{1m,2m,3m,_5m}`: HL vaults ledges up to `MaxJumpUpOrVaultHeight` 170 uu on a jump).
- Floo `_Low` variants.
- Graphorn ram damage (combat's call).
- The paired mount clips need a windowed look: tester request `travel-1`.

### Note from combat feel (2026-10-03): the `server_late_input_mismatch` burst on join
Every headless run logs a burst of lightyear `server_late_input_mismatch` ERRORs (6–75) in the
first ~2 s after a client is placed, then the odd single one later. The first is "initial
input for an already-simulated tick". The rest show inputs arriving 4–12 ticks late
(e.g. `local_tick=367 mismatch_tick=355`). The cause is input-timeline sync converging at
join: the client runs `InputDelayConfig::no_input_delay()` (`client::net::input_timeline`),
so until its timeline settles ahead of the server, inputs land on ticks the server has already
simulated. The later singles line up with server frame hitches while collision regions
stream in.

This is **not caused by the press counters** (`broom_presses`/`mount_presses`): they change
input content, not timing. They actually make a late press survive, because a counter
compared on the next tick still fires. No combat input changed either (`protego`/`dodge`
bits only).

Options if the log noise or the join-time rollbacks matter:
- a small fixed input delay (1–2 ticks) during the first seconds after join;
- holding inputs at the default until `NetStatus::placed_at` plus the sync settling;
- demoting the log, since lightyear corrects it.

Owner's call (traversal/netcode); combat feel didn't change it.

### Update (2026-10-03): tester `travel-1`, broom fix
- **`travel-1`** (windowed, open meadow): hippogriff and graphorn mount, ride and dismount look plausible, and the server confirmed every transition. **No broom was visible in any broom shot.**
- **Cause:** since the avatar refactor, `appearance::prune_foreign` despawns every child of an avatar visual that its builder didn't spawn. The broom was a child of the rider's visual, so it died the frame after it spawned, and `HasBroom` then pointed at a dead entity.
- **Fix:** the broom hangs off a `BroomAnchor` under the body that copies the visual's transform (seat, bank, pitch) every frame. A despawned broom is respawned on the next mount.
- **Toggles:** a broom or mount press during a rooted phase is no longer dropped; it fires the tick the phase ends (HL buffers it). Headless check: `Ground/HardLand -> Broom/None` directly.
- **Re-check:** queued as tester request `travel-2`.

### Update (2026-10-03): the "wedged broom = 3 fps" spiral (render-7)
**What render-7 showed.**
- The viewer flew into the courtyard structure and stayed pinned at (9.6, 22.1, -3.5) for about 5 minutes.
- Frames fell 27 → 16 → 7 → 3 fps. The time was in `first..postupdate`, and frames ran 14–16 catch-up ticks; the input lead climbed to 16 ticks.
- Entity count (252k) and streaming work (about 0.1 ms per frame) stayed flat, and rollbacks were rare.

**Headless reproduction** (`OPENHL_TICKPROF=1`, below).
- Wedged at the airlock wall and on render-7's own courtyard route, server and client spent 1–4 ms of physics per tick at 1–2 ticks per frame, old behaviour or new. Narrow phase stayed under 0.2 ms; contacts stayed steady at about 5.8k on the server and 2.9k on the client.
- **The expensive part is windowed-only.** Bevy's default 250 ms catch-up (up to 15 ticks per slow frame) turned it into a spiral, and the integrator rewriting the velocity into the wall every tick kept the flyer pinned in one spot indefinitely.

**Changes.**
1. **Flight collision** (`flight::flight_walls` / `wall_slide`, after `fly`).
   - It sweeps the body's capsule along each tick's motion and clips the part of the velocity that would go into what it hits, two passes for corners, keeping a 5 cm gap. This follows HL's brooms, which trace ahead (`WallTraceLengthMax`) rather than ram.
   - Flyers slide along walls instead of pinning, and avian never gets a deep 20–28 m/s contact into castle trimesh.
   - The sweep ignores sensors and the client-only layer, so it is deterministic and the server and client slide alike.
   - `OPENHL_FLIGHT_NO_SLIDE=1` restores the old behaviour, for A/B only; set it on server and client alike.
2. **Catch-up cap.** Clients cap `Time<Virtual>::max_delta` at 100 ms: at most 6 ticks per frame, against Bevy's default 15.
   - Time lost past the cap leaves the client behind its sync objective. lightyear's input timeline speeds up to recover, and resyncs (a tick jump) beyond `max_error_margin` (10 ticks).
   - The server keeps the default. This is a single Startup line in `NetClientPlugin`; no schedule configuration changed. The only other fixed-time setting in the tree is `MovementPlugin`'s `from_hz(60)`.
   - `OPENHL_NO_CATCHUP_CAP=1` disables it, for A/B.
3. **`OPENHL_TICKPROF=1`** (`shared::tickprof`, server, bot and windowed client) logs every 5 s:
   - frame time p50 / p99 / max, and the worst frame's tick count and fixed-loop time;
   - ticks per frame, with rollback resimulation included;
   - per tick: game logic vs avian step (narrow, broad and solver maxima), and contact count;
   - body and collider counts.
- **Windowed A/B** of render-7's route: tester request `travel-3`.
- Also fixed on the way: the first cut of the sweep took `SpatialQuery` inside `fly`, which writes `Rotation`. That is a Bevy B0001 access conflict and it panicked every session; tester bin `20261003-1754` caught it, and it was fixed 17:55. `tests/movement_headless.rs` initialises every flight system, so `cargo test -p shared` now catches that class of error.
