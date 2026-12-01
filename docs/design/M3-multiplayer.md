# M3 — Multiplayer: server + two players (design note, for approval)

**Done when:** you start `openhl-server` and two `openhl play --world` clients (same PC or LAN),
both spawn in the courtyard and see each other walk, jog, sprint and jump around the castle with
smooth, correctly animated movement; your own character never feels laggy; with artificial lag
(e.g. 150 ms ± 30, 2 % loss) corrections are small and smooth; opening a door on one client opens
it for the other.

## 1. Stack (pinned, all Bevy 0.19)
`lightyear 0.30` (on bevy_replicon 0.44) for replication, prediction, interpolation, rooms and
transport (UDP now; WebTransport/Steam later). Server = headless Bevy app (`MinimalPlugins` +
physics + `shared::MovementPlugin`), same fixed 60 Hz simulation as the client.

## 2. What goes over the wire
- **Input, client → server, every tick**: `shared::PlayerInput` (already the controller's only
  input: move_dir, yaw, sprint, walk, jump, seq) — the server simulates it with the *same*
  movement code, so speed caps / wall-clipping are structurally enforced (no trust in positions).
- **State, server → clients**: position, velocity, facing, grounded/mode (the `Locomotion`
  fields the animation state machine already reads), at ~20–30 Hz with delta compression.
- **Once / on change**: identity + `Appearance` (for the M4 character creator), interactable
  state (`InteractState` from the objects module: door open, chest looted), chat later.

## 3. Feel
- **Your character**: client-side prediction with rollback; server corrections smoothed over a
  few frames, snap only if > 1–2 m (rubber-band). Camera never jumps.
- **Other players**: snapshot interpolation ~100 ms behind, extrapolate ≤ 250 ms on packet loss;
  animation driven by the same state machine from replicated `Locomotion` → identical look to
  local characters.
- **Interest management**: lightyear rooms keyed by world region/cell — a client receives only
  players/objects in and around its streamed area (what makes "many players" affordable).

## 4. Server scope for M3
Accounts = dev tokens (name only); spawn at the courtyard; server loads collision for the
regions players are in (colliders from the same world data, no rendering); authoritative doors;
admin console (`/tp`, `/list`, `/kick`). Persistence, real auth, NPCs, combat come later
(M4b NPCs, M6 spells, M8 persistence/auth).

## 5. Testing without a second person
`openhl play --world --bot <script>` runs a scripted client (reuses the autotest input driver),
so one PC can host server + your client + bots; a lag simulator (lightyear link conditioner) for
the lag tests; server logs per-client RTT, corrections and bandwidth. Only one *windowed* client
at a time on this PC (gpu.lock) — bots run headless (no window, no GPU).

## Risks
- lightyear API churn (pinned; upgrade deliberately).
- Server needs world collision without the renderer — reuse the tier loader's collider path
  headless.
- Native `openhl.exe`/`openhl-server.exe` builds are subject to Smart App Control (stop-on-block).

---

## As built (2026-09-30)

### Run it
```
openhl-server [--port 5000] [--bind 127.0.0.1|0.0.0.0] [--world-dir <dir> | --flat]
              [--lag ms[,jitter[,loss%]]] [--stats 5] [--radius 60]
openhl play --world --connect 127.0.0.1:5000 --name Player            # windowed, keyboard/mouse
openhl play --world --connect 127.0.0.1:5000 --name Bot1 --bot random-walk --headless
openhl play --world --connect ... --bot square|random-walk|<script file> [--screenshot x.png]
            [--lag 150,30,2] [--net-stats 5] [--interp-ms 100]
```
`openhl play` without `--connect` is unchanged (offline, its own body, `place_player_on_level`).
`--headless` needs `--bot`; it opens no window, touches no GPU and does **not** take the
gpu.lock (`main.rs` checks the flag before locking). Server console on stdin: `/list`,
`/tp <name> <x> <y> <z> | <other> | start`, `/kick <name> [reason]`, `/say <text>`, `/quit`.

### Stack (as pinned)
`lightyear =0.30.1` (features std, client, server, replication, prediction, interpolation,
input_native, netcode, udp, avian3d), bevy_replicon 0.44.2 underneath, UDP + netcode.io with a
fixed all-zero dev key (`shared::net::DEV_PRIVATE_KEY`; real auth is M8). All in
`[workspace.dependencies]`; `shared` gates it behind features `net` / `worldcol` so the wasm web
viewer (which also compiles `shared`) is untouched. No build-script binaries were blocked by
Smart App Control; `openhl.exe` and `openhl-server.exe` ran first time.

### Where the code is
| File | What |
|---|---|
| `crates/shared/src/net.rs` | Protocol: channel, messages (`Hello`, `ServerNotice`, `ClientReport`), replicated components (`PlayerName`, `NetLoco`, `Appearance` (now the M4 struct), `WorldObjectId` + `InteractState` for the objects module), avian `Position/Rotation/LinearVelocity/AngularVelocity` (replicate + predict with rollback tolerances 2 cm / 0.05 rad / 0.3 m/s / 1 rad/s), `ActionState<PlayerInput>` input, `apply_net_input`, speed caps, `TrafficPlugin` (wire bytes per link). |
| `crates/shared/src/worldcol.rs` | Headless world collision: world.json index (regions, overland grid cells, `cell_at`, `neighbours`), tier → colliders (sidecar simple shapes baked by the client's own `world/colliders.rs`, included via `#[path]` so both build byte-identical shapes; `use_trimesh` meshes from the glb's lowest-detail LOD nodes via the `gltf` crate), `CollisionStreamPlugin` (background thread, chunked spawn, hysteresis unload). |
| `crates/server/src/main.rs` | `openhl-server`. |
| `crates/client/src/net/mod.rs` | Client plugin: connect, local-player attach/placement, input bridge, rollback-correction smoothing, remote snapshot interpolation, stats. |
| `crates/client/src/net/avatar.rs` | Windowed remote avatars (student mesh + anim machine), name tags, status line. |
| `crates/client/src/net/bot.rs` | Bot input drivers and the headless app. |
| `play.rs` / `camera.rs` / `main.rs` | Small hooks: net flags, `local_player_bundle()` + `spawn_character_visual()` shared by offline and online, `PivotOffset` on the orbit camera, gpu.lock bypass for `--headless`. |

### How it works
- **Tick / rates**: 60 Hz fixed simulation everywhere; server state sent every 33 ms (~30 Hz);
  inputs every tick with 5-tick redundancy; no input delay (`InputDelayConfig::no_input_delay`).
- **Authority**: the client sends only `PlayerInput`; the server runs the same
  `MovementPlugin` (tnua + avian) on it. Server-side caps (ARCHITECTURE §4): horizontal
  ≤ sprint + 30 % (7.5 m/s), rise ≤ 10 m/s, fall ≤ 20 m/s, applied after each physics step on the
  server *and* in client prediction (so they agree). Offline play doesn't get them.
- **Join**: netcode connect → `Hello { name, version, bot, appearance }` → server spawns the
  player on the first free slot of a golden-angle spiral around world.json `player_start`
  (fixes simultaneous joins overlapping), `Replicate` to all, `PredictionTarget` to the owner,
  `ControlledBy` (despawned on disconnect). The body gets physics only once the colliders
  under it are in (server) / the world is `Ready` and the server has placed it (client).
  Windowed clients connect only after the world's initial set, the character glb and the
  animation sets are loaded.
- **Local player (prediction)**: lightyear rolls back and replays `FixedMain` when a
  confirmed state differs from the predicted history. We keep avian's standard plugins
  (identical to offline) instead of `LightyearAvianPlugin` — its position-authoritative mode
  disables transform→position sync, which zeroes every static collider the world streamer
  spawns from a `Transform`. Instead `pin_transforms` sets `Transform := Position` for every
  replicated entity right before each physics step (incl. replays), and prediction history is
  recorded after `PhysicsSystems::Last`. A rollback's jump becomes a world-space
  `VisualOffset` on the visual child and the camera pivot (`PivotOffset`), decaying with
  τ = 0.1 s; > 1.5 m snaps. (Writing the offset into the body `Transform` would reset avian's
  transform easing every frame.)
- **Remote players (interpolation)**: not lightyear `Interpolated` entities; the replicated
  entity is data only. `NetLoco.tick` stamps each state with the server tick; a server-clock
  estimate (fastest-packet offset, slow upward drift) places snapshots on a timeline, sampled
  an **adaptive** delay behind: ≥ `--interp-ms` (100 ms) and above the recent worst snapshot
  lateness (decays over 2 s; rises within ~0.25 s, relaxes at 5 %; capped at 400 ms). A 13 fps
  window needs ~130 ms, a 60 fps one 100 ms. Cubic Hermite with velocities between snapshots;
  past the newest one, velocity extrapolation (horizontal only when grounded) up to 250 ms,
  then hold + idle. Discontinuities > 5 cm are absorbed into a decaying offset; > 8 m snap.
  `Locomotion` for the anim machine comes from the interpolated velocity / grounded / facing,
  so remote characters walk, jog, sprint, jump and land with the same state machine as the
  local one. Remote visuals stay hidden until the machine is attached (logged:
  `remote avatar "X" animated N ms after spawn`) — no bind-pose frames.
- **Interest management**: one lightyear room per world.json region; a player is in the room
  of the smallest non-backdrop region containing it (`cell_at`); its client link is in the
  rooms of that region's neighbours (bounds within 40 m) — updated 4×/s.
- **World collision on the server / bots**: every detail tier whose region bounds (overland:
  grid cell) come within 60 m of a player (`CollisionFocus`), unloaded past 90 m. The courtyard
  start loads 15 regions / 6047 bodies in < 1 s on the loader thread.
- **Stats**: server logs per client every `--stats` s: RTT/jitter (lightyear ping), wire
  bandwidth in/out and packet rates (`TrafficPlugin`), position/region, plus the client's
  `ClientReport` (rollbacks, resimulated ticks, correction count/mean/max/snaps, remote
  extrapolation share/error, max pop, delay, fps). Clients log the same line locally.

### Verified (2026-09-30, one PC: server + 2 headless bots + 1 windowed client)
Setup: `openhl-server --stats 5`, Bot1 `--bot random-walk --headless`, Bot2 `--bot square
--headless`, window `--bot <look/shot script> --screenshot` (camera sweep, 6 shots), then the
console: `/list`, `/tp Bot2 Bot1`, `/list`, `/kick Bot2`, `/kick Bot1`, `/quit`. Every run
ended with all four processes exited (checked by PID). Numbers are per 5 s stats window.

| | no lag | lag: every receiver 75 ms ± 15, 1 % loss (RTT ≈ 150 ± 30, ~2 % round-trip loss) |
|---|---|---|
| RTT (lightyear ping) | 13–20 ms | 170–200 ms |
| local rollbacks (bots, steady) | 0 per window (up to 10, ≤ 4 cm, at spawn / when two players touch) | 0–11 per window |
| correction size | mean ≤ 0.03 m, max 0.04 m, 0 snaps | mean 0.05–0.4 m, max ≈ 1 m, 0 snaps |
| `/tp` (58.9 m / 4.2 m) | snapped (logged), one rollback | snapped |
| remote interp. delay | 100 ms (231 ms while the window was still loading, then 100) | 100–400 ms adaptive, 100–130 ms once settled |
| remote extrapolating | 0 % steady | 0–6 % steady; 18–29 % in the window where the windowed client's world load starved the bots to 10–14 fps |
| extrapolation error | — | mean ≤ 0.07 m steady (max 1.9 m during that starved window) |
| wire bandwidth, server → each client (3 players) | 7–9 KB/s, ~75 pkt/s | 7–9 KB/s |
| wire bandwidth, client → server | 5–7 KB/s (bots steer every tick), 2.5–3.5 KB/s (idle window) | same |
| join → body placed (server) | < 0.1 s (spawn area pre-warmed) | same |
| remote avatar spawn → animated | 37 ms (was 1.26 s before the startup preload; never drawn in bind pose) | 0.1 s |

- The courtyard's server collision: 15 regions / 6047 static bodies (627 in
  hw_clocktowercourtyard: 88 trimesh instances, 213 simple shapes) built in < 1 s.
- Screenshots (windowed client, `m3_yaw180b.png` etc., kept out of the repo): both bots
  visible with name tags, walking/jogging with the biped state machine; the status line reads
  `ONLINE 127.0.0.1:5000 as Player | 2 other player(s) nearby | rtt 16 ms`; with M4 landed,
  remote bots render as assembled avatars.
- Found on the way: simultaneous joins spawned on the same spot (fixed: spawn spiral);
  a bot wedged in the clock tower's ivy trimesh was launched to y = 144 (see gaps; speed
  caps added); a slow windowed client (13–30 fps while other work loaded the PC) extrapolated
  remotes 100 % of the time with a fixed 100 ms delay (fixed: adaptive delay).
- Smart App Control never blocked `openhl-server.exe`, `openhl.exe` or a build script.

### Known gaps / follow-ups
- **Remote players don't collide with the local prediction** (they're not bodies on clients);
  bumping into another player mispredicts (seen: 8–32 small rollbacks, ≤ 0.4 m, while two bots
  shared the same spot). Lag-compensated player colliders are a later step.
- **tnua's internal state is not rolled back** (its controller isn't `Clone`); jumps under lag
  can mispredict by a few cm and get corrected.
- **Terrain heightfields and water volumes are not loaded on the server** (only static
  meshes). The castle has none; overland ground needs `terrain.json` headless next.
- **Collidable ivy**: the converted data marks the clock tower's ivy (`SM_Ivy_*`,
  `SM_BCProps_Ivy_*`, `use_trimesh`) as collidable; a bot that walked into it got wedged in the
  leaf trimesh and tnua's float spring shot it to y = 144 (server and client agreed — physics,
  not netcode; offline play would do the same). The speed caps now bound it; the content fix
  (no collision on foliage/ivy profiles) belongs to the world/converter side.
- Bandwidth is ~5–8 KB/s per client each way at 30 Hz with everything uncompressed; easy
  wins later: send inputs only on change, drop `AngularVelocity` from remote replication,
  quantise positions.
- Doors: `WorldObjectId` + `InteractState` are registered for the objects module; the
  authoritative open/close flow is theirs to wire.
- Dev key, no auth, the server trusts which entity an input names (M8).

---

## Join rollback storm (found and fixed 2026-10-02)

**Symptom** (render-performance.md round 4): for the first 60–100 s after joining, a windowed
client logged 90–150 rollbacks per 5 s (~1,000 resimulated ticks, corrections 0.3–1.7 m) and ran
30–75 ms frames, while the server showed the player standing still at the spawn. Then it stopped
on its own (or when the player first jogged away) and frames fell to 13–17 ms. To the owner it
felt like "can't move + lag" right after joining.

### Measured, not guessed: `OPENHL_NET_DIAG=1`
Read-only diagnostics on both sides (`client/src/net/diag.rs`, `server/src/netdiag.rs`):
- client: every rollback's cause (predicted vs confirmed value of each predicted component at the
  rollback tick), replay wall time per tick, and 1 Hz probes: local tick vs newest confirmed tick,
  sync state / input delay / speed, and what is under / inside the capsule at the predicted and at
  the confirmed position (tier, object, worldcol region names);
- server: fixed ticks/s, frame mean/max, ticks per frame (catch-up bursts), longest gap between
  ticks, per-player input arrival (share of ticks simulated without that tick's input, the
  client's lead), and the same ground/overlap probe.

Repro: own server (scratch port, `--no-db`) + one windowed bot (`--novsync --no-voicechat`, the
round-4 sweep script). A headless bot never showed it (0–1 rollbacks): it builds its collision
with the server's own loader.

### What the hypotheses turned out to be
| Hypothesis | Measured | Verdict |
|---|---|---|
| Server tick starved by collision streaming | 60 ticks/s, frames 8.6 ms, max gap 18 ms from 5 s after start; the castle's regions were all in before anyone joined | not the cause (startup and join hitches exist, see below) |
| Rollback threshold too strict (float noise) | position errors 0.3–4.5 m, velocity 4–10 m/s; rotation / angular velocity never over | not noise |
| Inputs late / sync not converged | synced, input delay 0, lead 3–13 ticks, 0 % missing inputs during the storm | not the cause (missing inputs only in the join second and during client hitches) |
| Rollback cost unbounded | 2.9–3.0 ms per resimulated tick on a windowed client | real; it made the storm expensive |
| **Client and server simulate different worlds** | client capsule at the confirmed spawn position overlapped **29 door colliders**, ground "4.07 m" up; server: plain courtyard floor | **root cause** |

**Root cause 1: client-only colliders at the spawn.** The objects module spawns each door's
kinematic leaf collider at the leaf's *local* transform and moves it into the world from its
per-frame door system, which skips culled (far) doors. Every far door's collider therefore sat
near the world origin, which is exactly the courtyard spawn (29 of them). The predicted body was
pushed out on top of them (~4 m up); the server, which has no door colliders at all, kept it on
the floor; every server state mismatched, and each replay pushed it up again. It "stopped on its
own" when the player walked out of the pile.

**Root cause 2: the server collided with the Christmas courtyard.** The server loaded every
`<region>@<season|holiday>` variant region and ignored instance season selectors, while a client
without a season calendar builds HL's default look (no variants, selectors for `spring`). A bot
jogging into a `hw_clocktowercourtyard@christmas` decoration was stopped on the server only:
70–100 rollbacks per 5 s with position errors of a few cm and velocity errors up to 4.5 m/s.

### Fixes
- **Prediction collides only with the server's world** (`shared::net::CLIENT_ONLY_LAYER`, bit
  31; the server's dungeons use 1..=30): every collider the objects module spawns (`ObjectOwned`:
  door leaves, staircase steps, interior object parts) gets `client_only_layers()`, and the
  networked local player gets `predicted_player_layers()` (every filter but that bit); tnua's
  ground sensor honours collision layers too. Offline characters keep default filters and still
  collide with them. Follow-up: authoritative door / staircase collision means the server
  simulates them too, and then the layer comes off. `OPENHL_NET_PREDICT_ALL_COLLIDERS=1` restores
  the old behaviour (A/B only).
- **Door colliders are placed in the world while culled** (`objects/behave.rs`, a minimal hook in
  the objects module): fixes the pile at the origin for offline play as well.
- **Server collision follows the client's season** (`worldcol::COLLISION_SEASON`,
  `is_season_variant`): variant regions are never collidable, and season-selector parts collide
  only in `spring`, the same rule as the client's tier loader (incl. `OPENHL_SEASON_SELECTORS=0`).
  The courtyard start is now 72 regions / 44,955 colliders (was 98 / 48,693). When the server
  calendar lands, the season must be replicated and both sides switch together.
- **Rollbacks resimulate only the predicted bodies' physics**: avian's transform propagation and
  `Transform -> Position` sync walk every physics entity (tens of thousands of static world
  colliders on a windowed client) each tick. They no longer run during a replay, where only
  `pin_transforms` writes Transforms and keeps them equal to Position. Measured under 150 ms RTT
  with a jogging bot: 2.93–3.01 ms per replayed tick with the sync, 1.09 ms without
  (`OPENHL_ROLLBACK_TRANSFORM_SYNC=1` restores it, A/B only).
- **Released only after clock sync**: `place_local_player` also waits for lightyear's
  `LocalTimelineSync::is_synced()`, so the server never simulates the first inputs late as stale
  repeats. The loading screen holds until the body is placed.
- **Server collider spawning budget** cut from 4000 to 500 per frame
  (`CollisionSettings::spawn_per_frame`, `OPENHL_COLLIDER_SPAWN_PER_FRAME` A/B): the worst server
  frame during the castle's initial collision load fell from 433 ms to 179 ms (100 per frame:
  117 ms; the rest is other startup work).
- Rollback tolerances (2 cm / 0.05 rad / 0.3 m/s / 1 rad/s) are unchanged. With matching worlds,
  idling and jogging produced no rollbacks at all, so they are not too strict.

### Before / after (windowed bot, same sweep script)
| | before (w1) | after (w3) |
|---|---|---|
| rollbacks per 5 s, from join to ~75 s | 50, 103, 147, 151, 153, 149, 148, 123, 84, 71 | 1, then 0 in every window (idle, camera sweep, jogging) |
| resimulated ticks per 5 s | 805–1,363 | 1, then 0 |
| corrections | mean 0.3–0.7 m, max 1.1–3.2 m, with snaps | one of 0.05 m |
| client position while idle at the spawn | (-0.4, 3.4–4.7, 0.0), floating on the door pile | (0.0, 0.0, 0.0), same as the server |
| client frame mean in the storm windows (after the GI bake) | 26–36 ms | 16.7–18.0 ms |
| 150 ms RTT ± 15, 1 % loss (move script: jog, sprint, jump) | not measured | 1 rollback at the spawn, then 0 per window |

The windowed client's first ~25 s after the loading screen lifts are still slow (8–18 fps) with
**zero** rollbacks. That is the render GI bake (`render: GI bake done in 24.6–28.1 s`), not
netcode: it starts at load and runs on after the loading screen lifts (reported to the render
side).

### Still open (measured, not fixed here)
- A server frame of ~200 ms (12 catch-up ticks) at a player's join: the doors / collectibles /
  worldfx / seats modules scan every region near the new player synchronously in `Update`. The
  client is still behind its loading screen then, but the same scan runs when a player walks into
  new regions; it belongs on a worker thread.
- During client frame hitches (e.g. the GI bake's 300–400 ms frames), 10–17 % of a window's
  inputs reach the server after it simulated their tick (it repeats the previous input). The
  adaptive lead margin recovers within a few seconds; bigger hitches need a bigger margin cap or
  fewer hitches.
- ~~Rollback storm after every teleport / Floo arrival~~ (the client predicted a fall through its
  not-yet-loaded floor while the server held the body: 12–165 rollbacks and 1–3 snaps per long jump) —
  2026-10-02, docs/design/transitions.md: `TpHold` / `pin_held` / `release_held` moved to `server::transit`;
  held bodies are pinned exactly (position + zero velocity after every physics step) on the server **and**
  in prediction via the replicated `Transit`, and the release waits for the client's `TransitReady`.
- ~~The server has no door collision~~ — locked doors now block on the server and in prediction
  (2026-10-02, docs/design/asset-gaps.md "Doors"); unlocked doors open before anyone reaches the leaf
  (HL's overlap rule), so they need none. Moving-staircase collision is still client-only.

## M09 bandwidth: compact body state, owner-only prediction state, distance relevance (2026-10-06)

Gameplay v5, `server::netstate`, `shared::net::NetState`, `client::net::apply_net_state`. Protocol 0x…0021.

**Why.** At the v4 capacity run (`scratch\gameplay\v4cap\cap1`), 16 players in one area meant each client received ~176 KB/s (2.8 MB/s server egress, growing as N²). Every client received every body's avian `Position` / `Rotation` / `LinearVelocity` / `AngularVelocity`, `NetLoco` and, for players, `Flight` (its tick counter changes every tick), `Cooldowns` and `Stuck`. That is ~150 B per player per send at 30 Hz. Only the owner predicts with those components.

**What a client gets now:**
- **Owner only** (`BodyOwner`, a replicon `VisibilityFilter` on the component set, `ClientComponent = RemoteId`): the avian body, `Flight`, `Cooldowns`, `Stuck`. NPCs and creatures have `Entity::PLACEHOLDER` as owner, so nobody gets theirs.
- **Everyone**: `NetState`. It holds the tick (varint), position at 1/512 m (zigzag varints), rotation (2 bytes of yaw when it is a pure yaw, else the whole quaternion at 1/32767), velocity at 1 cm/s, grounded and seated as a flags byte, and `Option<NetAnim>` (mode, gait, mount, phase, bank, pitch, wading; `None` = one byte on foot). That is ~23 B in all. The server rebuilds it in `PostUpdate` before replicon's send, when the body, `NetLoco` or the velocity changed; `set_if_neq` drops sub-quantum noise. The client rebuilds `NetLoco` everywhere (on change only, so `Changed<NetLoco>` still means a new stamp), and `Position` / `Rotation` / `LinearVelocity` on bodies it doesn't predict.
- **NPCs** (`Npc`) publish at most every 4 ticks (15 Hz).
- **Relevance** (`relevance`, 4 Hz, on top of the region rooms): per viewer, players past 150 m and NPCs/creatures past 90 m are hidden (an entity-scope replicon bit, `ClientVisibility::set`). They are shown again under 130 m / 75 m. Bodies past 25 m / 50 m get replicon `PriorityMap` 1/2 and 1/3.

**Replicon's resend rule limits rate tiers.** A mutation is sent while `priority × (server tick − last acknowledged tick) ≥ 1`, and an unacknowledged change is resent every send. So source-side rate limits and `PriorityMap` save their full share only at low RTT. At 250 ms RTT, a component that changed within the last RTT goes out every send. Payload size and relevance cuts work at any RTT.
