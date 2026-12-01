# M2 — Walk the courtyard (design note, for approval)

**Done when:** you launch `openhl play`, spawn as the student in the real Clock
Tower Courtyard, and run around it in third person with WASD/mouse: smooth
idle→walk→jog→sprint blending, jump/fall/land, and you can't walk through walls.

## 1. Level conversion (hlconv `level` command)
- Find the courtyard's `.umap` + sublevels (Hogwarts world, near UE
  354430, -443246, -83000) by listing Hogwarts level packages; record them in
  `docs/catalog/levels.md`.
- Export per level: a JSON of placed actors (static mesh components, instanced
  static meshes/foliage, lights, transforms), plus each unique static mesh
  once as `.glb` and its materials (same pipeline as M1).
- Collision: export UE's own simple collision (BodySetup boxes/spheres/capsules/
  convex hulls) per static mesh into the sidecar; fall back to a trimesh of the
  lowest LOD only when a mesh has none.

## 2. World loading (client)
- `hlassets` gains a level cache: convert on first request, then load from
  `%LOCALAPPDATA%\OpenHL\cache\<build>\levels\`.
- Spawn with Bevy instancing for repeated meshes; the materials module from M1
  is reused. UE coordinates → Bevy happens once, in the loader.
- Lighting: one sun + skylight/environment map + shadows tuned for the
  courtyard; no attempt to reproduce UE's baked lighting yet.

## 3. Character controller (shared crate, so the server reuses it in M3)
- `avian3d` 0.7 + `bevy-tnua` 0.32: capsule sized from the biped
  (~1.8 m × 0.35 m), speeds from HL's own numbers:
  walk 1.56, jog 4.5, sprint 5.8 m/s; jump per MOVEMENT-MAP.
- Fixed-tick simulation driven by an input struct (move vector, camera yaw,
  sprint, jump) — the same struct M3 sends over the network.

## 4. Animation state machine (client, data-driven)
- A per-creature-type table (RON/JSON in `assets/animsets/biped.ron`; paths,
  not game data) mapping states → clips and blend rules.
- Locomotion = 1D blend by ground speed across idle/walk/jog/sprint, with
  playback rate synced to speed (walk clip covers 5.1 m in 3.4 s ≈ 1.5 m/s,
  matching HL's 1.56 m/s walk, so the feet won't slide).
- Root motion stripped from loops at load (the controller moves the body);
  jump → fall loop → land driven by grounded state and vertical speed.
- Same machine later drives remote players and NPCs from replicated speed/mode.

## 5. Camera & input
- Third-person orbit camera behind the shoulder with collision pull-in;
  `bevy_enhanced_input` for WASD, mouse look, Shift sprint, Space jump.

## Order of work (parallel agents)
A) hlconv `level` export + level catalog → B) client world loader + collision.
C) shared controller + input (on a flat test floor first).
D) animation state machine (in the viewer first, then on the controller).
Integration: `openhl play` = world + controller + anim + camera.

## Risks
- Finding the right sublevels (castle interiors aren't in the Creator Kit;
  we read retail directly now, so this should be fine).
- Foliage/instance counts and material variety in a real level (perf).
- UE simple collision may be missing on some meshes → trimesh fallback cost.
