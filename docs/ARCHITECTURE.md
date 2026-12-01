# OpenHL-rs — Architecture (DRAFT for approval, 2026-09-29)

A from-scratch multiplayer game in Rust on Bevy that draws its world, characters
and animations from the player's own installed copy of Hogwarts Legacy. The
repo ships **code only**. No game file, and nothing converted from one, is ever
committed or distributed.

The old mod repo (`../OpenHL`) is reference material. Its netcode specs,
movement numbers, game-DB knowledge and catalogs carry over; its UE4SS/Lua/
file-IPC machinery does not.

---

## 1. Legal model (the FiveM / OpenMW pattern)

| Rule | Why |
|---|---|
| Ship no HL files, extracted or converted. The converter runs on the player's PC against their own install; its cache stays in `%LOCALAPPDATA%`. | Same basis as OpenMW and FiveM: the user supplies the content they own. |
| No HL, Harry Potter, Wizarding World or WB names/logos in the product, launcher or store pages. | Trademark is the line a publisher can enforce regardless of assets. |
| No decryption step is needed. HL's paks are **unencrypted** (verified: pak v11 footer, zero encryption-key GUID; IoStore chunk0 not encrypted). | Keeps us clear of anti-circumvention (DMCA §1201) questions. |
| Oodle's DLL is **not** bundled or fetched (RAD/Epic licence; we host and download nothing). Blocks are decoded by a pure-Rust decoder built into the client (`oozextract`, verified byte-identical to oo2core 2.9.10 on HL's blocks; its GPL lineage is an open owner decision, see THIRD_PARTY.md and docs/design/portability.md). | HL links Oodle statically, so there is no DLL to borrow from the install. |

Known risk, stated once: shipping no assets did not stop Take-Two from closing
RAGE:MP (C&D, 2026). Staying unbranded, non-commercial and asset-free is what
keeps us defensible; it is not a guarantee.

## 2. System overview

```
 User's HL install ──► [hlconv] one-time convert ──► %LOCALAPPDATA%\OpenHL\cache\<build-id>\
  (Steam/Epic, found     .NET 8 CLI on CUE4Parse        .glb meshes+anims, .ktx2/.dds textures,
   automatically)        (Apache-2.0)                   material JSON, level JSON, game DB
                                                              │
                                                              ▼
            ┌──────────────── client (Bevy 0.19) ────────────────┐
            │ render · animation state machine · local prediction│
            │ remote interpolation · streaming · UI · VFX        │
            └───────────────▲──────────────────────┬─────────────┘
                            │ lightyear (UDP/WebTransport)
            ┌───────────────┴──────────────────────▼─────────────┐
            │ server (headless Bevy, same `shared` sim code)     │
            │ authority · interest mgmt · validation · combat    │
            │ persistence · auth                                 │
            └────────────────────────────────────────────────────┘
```

### Cargo workspace

| Crate | Contents |
|---|---|
| `shared` | Components, network protocol, fixed-tick movement (tnua/avian), spell rules, speed caps, world coordinates. Compiled into both client and server. |
| `client` | Rendering, animation state machine, input, camera, prediction/interpolation config, HUD, VFX, streaming. |
| `server` | Headless (`MinimalPlugins` + physics, no window/render). Authority, rooms/interest, anti-cheat validation, combat resolution, persistence, auth. |
| `hlassets` | Finds the install (Steam `libraryfolders.vdf`, Epic manifests), reads the pak index (`repak`), pulls the game SQLite, manages the cache manifest, launches `hlconv`, exposes typed lookups ("player skeleton", "gear item 42"). |
| `hlconv` (developer tool, not in this repository) | Small .NET 10 CLI (run via `dotnet hlconv.dll`) over CUE4Parse + CUE4Parse-Conversion. Converts on request, writes to the cache. Not Rust because no Rust crate decodes UE4.27 zen packages, ACL animations and skeletal meshes today; replacing it with Rust later stays possible because only `hlassets` talks to it. |

### Pinned stack (all verified compatible with Bevy 0.19, 2026-09-29)

`bevy 0.19.1` · `lightyear 0.30.1` (built on `bevy_replicon 0.44`) · `avian3d 0.7`
(enhanced-determinism) · `bevy-tnua 0.32` + `bevy-tnua-avian3d 0.12` ·
`bevy_enhanced_input 0.26` · `bevy_mod_inverse_kinematics 0.12` · `repak` · `rusqlite` ·
`kira 0.12.5` (M5b music; engine-independent, used directly for clock-scheduled playback —
`bevy_kira_audio 0.26` also targets Bevy 0.19 but exposes no clock scheduling).
hlconv adds `Ww2Ogg.Core 1.0.0` (BSD-3).
Bevy breaks its API every 3–5 months; we stay pinned and upgrade deliberately
between milestones, never mid-milestone.

## 3. Asset pipeline

1. **Locate** the install and read the build id; skip `~mods`, `LogicMods`
   and `*_P.pak` so other mods (including our old one) never leak in.
2. **Index**: list all ~94k packages once; store path → container.
3. **Convert on demand**, cached by build id + per-asset hash:
   - skeletal/static meshes + skeletons → `.glb`
   - animations (ACL-decoded) → `.glb` clips + JSON sidecar (additive, root-motion, skeleton)
   - textures → BCn passed through into `.ktx2`/`.dds` (no re-encode)
   - materials → JSON (parent + parameters) → our Rust mapping to `StandardMaterial`
     (custom WGSL later for hair, skin, water)
   - `.umap` → JSON actor/instance transforms, rebuilt into Bevy scenes
4. **Bulk-convert** the character, animation and starting-area sets at first
   launch; stream the rest as needed. A game patch → new build id → reconvert.
5. **Coordinate conversion lives in one place**: UE is Z-up, left-handed,
   centimetres; Bevy is Y-up, right-handed, metres. The castle at ~3.6 km from
   origin fits `f32` comfortably, so no floating-origin crate for now.
6. **Ground truth**: every converter change is checked against the Creator Kit
   (FBX export, `export_world_model.py`) and the old repo's `hl_rt_all` fixtures.

Gap to close in M1: the old repo has no catalog of the player body/head/hair
mesh and core locomotion animation paths. Building that list from the index is
the first real task.

## 4. Netcode

Design carried from `../OpenHL/docs/NETCODE.md`, `MMO-NETCODE-BUILD.md`,
`MOVEMENT-MAP.md` and `server/movement.py`, now implemented with lightyear
instead of by hand:

- **Server authoritative.** Clients send inputs (not positions) at a fixed tick.
- **Local player:** predicted with rollback; small errors are smoothed,
  big ones snap (rubber-band).
- **Remote players:** snapshot interpolation ~100–150 ms behind, extrapolate
  up to 0.25 s, snap beyond 8 m.
- **Replicated state per player:** position, velocity, yaw, movement mode
  (the 23-value mode byte from MOVEMENT-MAP §5), full-body state, aim offset;
  events for jump/land/dodge/mount/cast/teleport.
- **Validation** (server): speed caps jog 450 / sprint 580 / broom 3600 /
  mount 1543–2000 / fall 2000 uu/s, +30% tolerance; long jumps legal only onto
  one of the 176 fast-travel points; knockback grace after spell hits.
  Because the server simulates inputs itself, most of this becomes structural
  rather than heuristic.
- **Interest management:** lightyear rooms keyed by world cell, so each client
  receives only nearby players. This is what makes "draw as many players as
  possible" affordable.
- **Appearance** is replicated once (body preset + 6 gear ids), not per tick.

## 5. Animation

HL's own locomotion is ability-driven and doesn't carry over (TRANSFORM-ANIM
verdict), so we write a small state machine on Bevy's `AnimationGraph`:
idle / walk / jog / sprint blend by speed, jump/fall/land, broom poses, casting
as an upper-body masked layer, IK for feet and look-at. Remote players are
driven by the same machine from replicated speed + mode, so local and remote
characters animate identically. Far-away characters update at a reduced rate.

## 5a. Characters: customization and non-human NPCs (requirement, 2026-09-29)

**Customization is ours.** Players are assembled from modular pieces on the
shared `Biped_Skeleton` (head, hair, arms/skin, upper/lower body, shoes,
robe on `Biped_ClothJoints_Skeleton`, accessories) plus material parameters
(skin tone, hair colour, eye colour, house colours, face markings). A
`Appearance` component holds piece ids + parameters; one struct drives the
character creator UI, the renderer, and the network (replicated once, not per
tick). The DB's `GearItems`/avatar presets seed the catalog, but the catalog
is our data, so we can add, restrict, or rebalance options freely. The combined
`SK_Biped_M/F` meshes are only the M1 shortcut.

**Any skeleton, not just humans.** NPCs and creatures (trolls, hippogriffs,
spiders, house-elves, goblins, beasts) use their own skeletons and animation
sets. So nothing in the pipeline or runtime may assume `Biped_Skeleton`:
- the converter exports whatever skeleton an asset binds to and records it in
  the sidecar JSON; the cache indexes meshes and clips by skeleton;
- clips retarget by joint name only within the same skeleton family;
- animation state machines are **data-driven per creature type** (a table of
  states → clips/blend rules), not hard-coded for humans;
- movement params (speed caps, capsule size, gait set) come from the same
  per-type definition, seeded from the DB (`EnemyDefinition`,
  `CharacterDefinition`) and HL's `ADA_*` animation maps.

**Server-spawned NPCs** are ordinary replicated entities with an `NpcKind`
(type id → mesh set + anim set + movement params) and an AI brain that runs
on the server only. Clients render them exactly like remote players, so one
interpolation/animation path covers players, NPCs and creatures. No borrowing
of the single-player game's NPC logic.

## 6. World

Start with one area, loaded from its `.umap` sublevels: the castle around the
Clock Tower Courtyard (354430, -443246, -83000 in UE units), with the infirmary
respawn point nearby. Streaming (cell grid for Overland `CO_AA..` tiles, portal
cells for castle interiors) arrives in its own milestone, informed by the old
repo's CASTLE-STREAMING notes. Game data (locations, fast travel, spells, gear)
is read from the player's SQLite, not copied into our repo.

## 7. Working method ("measure twice")

- Every milestone starts with a one-page design note in `docs/` that the owner
  approves before code is written.
- Every milestone ends with something visible you can run and judge.
- No binaries or converted assets in git; `.gitignore` enforces it and a
  pre-commit check rejects `.glb/.ktx2/.dds/.uasset/.pak`-type files.
