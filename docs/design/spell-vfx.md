# Spell VFX — HL's real Niagara effects (design + as built, 2026-10-01)

**Owner's ask:** "you made your own spells instead of rendering the actual spells from the
game, please get the real spells in the integration."

**Result:** every spell stage now plays the Niagara systems HL itself plays for it, simulated
from HL's own compiled code. That covers prep, muzzle, projectile, hit-player, hit-world,
blocked, fizzle, Incendio's jet, Ancient Magic and Protego. CPU emitters run their VectorVM
bytecode; GPU emitters run their D3D11 compute shaders on a CPU interpreter. The visuals are
drawn with HL's renderer settings, textures and material parameters, and each stage plays HL's
own Wwise events, and casters and targets play HL's own cast and reaction animations (§7).
Gameplay is unchanged; the only protocol change is the Protego shield-break event (§5).
`OPENHL_SPELLVFX=placeholder` restores the old visuals for A/B.

## 1. The data chain (all retail, read at runtime)

```
SpellToolRecord (DA_*SpellRecord) ─► BP_*Spell (spell tool blueprint, class default object)
   ├─ PrepMuzzleFX2 / MuzzleFX2 / ProjectileFiredFX2 / HitActorFX2 / HitTerrainFX2 /
   │  HitBlockedFX2 / FizzleOutFX2 / FlameFX2 / HitFX2 / ProtegoActivateFX2 / NormalFX2 / …
   │     └─ MultiFX2_NiagraVfx.NiagaraVfx  → UNiagaraSystem
   │     └─ MultiFX2_Sfx.Sfx               → AkAudioEvent {RequiredBank, ShortID}
   └─ MunitionActor → BP_SubSonic_* (projectile) → NiagaraComponent.Asset (+ user overrides)
UNiagaraSystem ─► emitters (CPU: VectorVM bytecode; GPU: shader-map hash in frozen data)
               ─► renderers (sprite / ribbon / mesh / light) ─► material instances ─► textures
```

`hlassets::niagara::spells` walks this for each of our 17 spells plus Protego
(`spells::TOOLS`). The mapping to HL's tools:

| Ours | HL tool | Notes |
|---|---|---|
| Basic Cast | `BP_StupefySpell` | `Spell_Stupefy`, audio switch `BasicBlast` |
| Stupefy | `BP_StupefyHeavySpell` | |
| Bombarda | `BP_ExpulsoSpell` | the record's audio switch is literally `Bombarda` |
| Ancient Magic | `BP_AMBossKillerSpell` | HL's ancient-magic finisher tool |
| Protego | `BP_ProtegoSpell` | activate / normal block / fail |
| the other 13 | `BP_<Name>Spell` | |

Totals over the 18 tools: **157 Niagara systems**, **732 enabled emitters** (337 CPU, 395 GPU),
**188 Wwise events** (haptics-only `*_Motion` events excluded), and 14 legacy Cascade systems,
which are not drawn.

## 2. What the cooked data contains

| Piece | Cooked as | Used |
|---|---|---|
| CPU particle/system scripts | `CachedScriptVM.ByteCode` (unoptimised VectorVM), `ScriptLiterals`, `ScriptExecutionParamStore` (names → offsets + defaults), `CalledVMExternalFunctions`, `DataInterfaceInfo` | 2,138 scripts, **0 decode failures** |
| Data-set layouts | `SystemCompiledData` (system + instance-param data sets) and the system's native tail (`int32 N` + N tagged `FNiagaraEmitterCompiledData`: particle layout, spawn-info attributes) | yes |
| GPU particle scripts | no bytecode. The script's native tail holds the frozen `FNiagaraShaderMap`: the resource hash plus every `FShaderParameter` binding. The DXBC itself is in `ShaderArchive-Phoenix_chunk*-PCD3D_SM5.ushaderbytecode` (legacy pak, LZ4 per shader) | **395/395 found, extracted and decoded** (SM 5.1, RDEF stripped) |
| Curves | `ShaderLUT` (keys stripped) | yes, both paths |
| Renderers | tagged properties + attribute bindings | yes |
| Materials | instance parameters only; graphs exist only as compiled shaders | parameters drive our shader families |

## 3. Runtime paths (the choice) and coverage

1. **CPU emitters → VectorVM interpreter** (`hlassets::niagara::vm`): HL's own bytecode with
   UE4.27 semantics, worked out from the data and validated by decode-to-`done` on every script.
   - Constant table: `[Global 32][System 48][Owner 496][Emitter 32][external store]`.
     Interpolated spawn adds the previous frame's copy. System scripts use `[Global][external]`.
     Literals follow.
   - External-call inputs flag *registers* with bit 15.
   - Output-op type bits cover the value only.
   - `sim` drives it as `FNiagaraSystemInstance` does: system spawn/update scripts → spawn infos
     → particle update (compacting) → spawn per info. Parameters are bound by name.
2. **GPU emitters → DXBC wave interpreter** (`hlassets::{shaderlib, dxbc, dxvm}`,
   `niagara::gpu`): HL's compute shaders run exactly as compiled, executed per 64-lane wave with
   execution masks (if/else/loop/break/continue, groupshared, atomics, typed buffers).
   - Bindings come from the frozen `FNiagaraShader` layout (documented in `gpu.rs`): instance
     counts, I/O buffers, spawn-info arrays, Global/System/Owner/Emitter/External/View uniform
     buffers, and Curve data-interface parameter structs.
   - The View buffer is built from our camera, following the 4.27 `FViewUniformShaderParameters`
     order for the members these shaders read.
   - The scalar per-thread interpreter it replaced gave identical results on the Stupefy impact
     (cross-check). The wave version is 13× faster: about 2 ms per tick for the heaviest impact
     (2,250 sparks).
3. **Reimplementation from parameters**: not needed. The GPU modules' inputs are baked into the
   HLSL, so this route would have been an approximation anyway.

| | Emitters | Shader/bytecode runs | Simulated in game |
|---|---|---|---|
| CPU | 337 | 337 (100 %) | 330 (97.9 %) |
| GPU | 395 | 395 (100 %) | 377 (95.4 %) |
| **All** | **732** | **732 (100 %)** | **707 (96.6 %)** |

The 25 emitters in the table that were not simulated all sample a **skeletal mesh**
(spawn-on-body effects, for example Glacius break-out ice on the frozen target, Incendio's
`TargetAttached` fire).

**Skeletal / static mesh sampling (2026-10-02).**
- CPU emitters now run: the skeletal-mesh DI (`RandomBone`, `RandomFilteredSocketOrBone`,
  `GetSkinnedBoneDataWS[Interpolated]`, bone count, `IsValid`, …) samples **body points**
  (`Instance.body`).
  - The caller supplies these points: a character's bone positions, or points on an object's
    bounds.
  - When the caller gives none, the default is a 48-point human capsule (z 10–170 cm, radius
    22 cm) in the owner's frame.
  - Each point reads back as the owner's position plus rotation and velocity.
- Incendio `TargetAttached` now runs all five emitters on an object.
- **GPU** emitters that sample a mesh run too. This covers all 18 of them: Glacius' ice on
  the frozen body, its break-outs, the Ancient Magic snow burst and others.
  - We decode HL's `FNiagaraDataInterfaceParametersCS_SkeletalMesh` frozen bindings
    (`gpu::SkelParams`; the layout is in its doc comment). It was checked register-by-register
    against those 18 shaders.
  - From the body points we bind a synthetic skinned mesh (`gpu::SkelMesh`):
    - vertices and sampling bones are the points;
    - triangles are strung through consecutive points;
    - every skin-weight word is `0xFF`, so any 8- or 16-bit decoding lands on one of 256
      identity bones with weight 1;
    - triangle prob/alias is `(1.0, self)`;
    - sampling regions cover the whole mesh;
    - the instance transform is the owner's.
  - `dxvm` typed SRV loads now return multi-channel elements (`Buf::typed`).
  - `simall 2`: 157 systems OK, 0 NaN, every Glacius skeletal emitter running.
- **On characters** (`spellvfx::play_on_body`, `OnBody`): when a spell hits a character, its
  systems that sample a mesh follow that character. Every frame they get its animated
  skeleton: the joints of its biggest `SkinnedMesh`, at least 8 cm apart, at most 96, in owner
  space.
  - Stunning spells (Glacius) play HL's `Frozen` stage on the body for the stun
    (`FreezeFor`), then `BreakoutFrozen`.
  - `FXFilter_IsValidClass` is false for players, so they get the generic
    `VFX_NS_Glacius_OnSkelMesh`.

**Data interfaces.**
- Implemented:
  - Curves (float, vector2, vector, vector4, colour) via HL's LUTs, on both paths.
  - Camera via the View buffer.
  - Vector fields: HL's cooked `VectorFieldStatic` (half4 3D texels, bounds, tiling). These
    feed the curl-noise forces, for example `VectorField32`. CPU uses `SampleField`/`GetBounds`/…;
    GPU binds the 3D texture plus its parameters.
  - Textures: HL's noise textures, decoded at 256 px or less, bound to the GPU shaders.
  - Wind map (HL's own DI): we bind calm air. HL's shaders normalise the wind direction, so this
    is a unit direction with zero strength rather than zeros, which would make NaNs.
- Stubbed: occlusion (always visible); collision query (no hits); skeletal mesh = synthetic body mesh (see above);
  particle reads (none). These are the remaining fidelity gaps.
- GPU interpolated spawn reads two external cbuffers: current and `PREV_`. Each is packed from
  offset 0 (`gpu::pad_external(script, prev)`). Vector parameters follow UE's
  `AddPaddedParamSize`: 16-byte aligned and padded to whole rows. A vec3 left unpadded shifted
  every later parameter, which zeroed HL's prop fire.
- Scene textures (depth `t1`, GBuffer normal `t0`, custom stencil `t2`) that a GPU script
  declares but we don't bind are given a **flat surface at the owner**:
  - float textures read `[device z, z, 1, 1]`, so normal z points up;
  - integer textures read 0 (no stencil);
  - device z comes from the owner's view depth (`GpuTick.scene_device_z`).
  - This only happens for world effects (`Instance.surface_at_owner`). That is what lets
    `VFX_NS_FireProp_Flames`' `MoveToDepth_CullUnneeded` keep its particles.
- **Emitter-sourced renderers** (`SourceMode = Emitter`): HL's "spriteless" brazier and torch
  flames draw one sprite from emitter values in the system data set (`<emitter>.Color`,
  `SpriteSize`, `SubImageIndex`, `CameraOffset`). They draw while that emitter's
  `ExecutionState` is active. With no position written, the sprite sits at the system origin.

## 4. Drawing (`client::spellvfx::render`)

- **Renderers.**
  - Sprites: facing and alignment modes, `SubImageSize` flipbooks, rotation, pivot, camera offset,
    visibility tags, and HL's "Scale Particle by Camera Distance" (`MF_Particle_Camera_Scale`:
    size × (1 + min(distance, *Max Scaling Distance*) / 512 cm)).
  - Ribbons: grouped by `RibbonID`, ordered by link order or age, screen-facing strips or HL's
    tube shape, with UV distribution.
  - Mesh particles: HL's static meshes, oriented and scaled per particle, with the renderer's
    `OverrideMaterials` per mesh slot. Until 2026-10-01 these were ignored, so every Protego
    sphere, Depulso orb and Diffindo blade drew with the mesh's default material: solid black.
  - Lights: a pool of 6 shadowless point lights.
  - All geometry is rebuilt on the CPU into one mesh per HL material each frame.
- **Materials.** HL's master graphs were read from the Creator Kit (uncooked) *only to understand
  them* (`niagara_probe kitmat`; `niagara_probe spellmats` lists every spell material with its
  master: 57 masters). The runtime reads just each retail instance's parameters and textures;
  our WGSL families reproduce each master's structure:
  - `VFX_MM_Main`, as its graph: colour = particle.rgb × lerp(*Remap BaseColor Min/Max*,
    texture.rgb ^ *Remap Exp*) (or the sphere mask); opacity = `MF_Gain`(mask × particle.a,
    optionally through `MF_Alpha_Erosion`), where the mask is the texture's *AlphaChannel*
    (default: alpha).
  - Ribbon / panner masters (`Ribbon_Unlit/Lit`, `Panning*`, `SplineThicken_Pan`, `Swipe`,
    `Ribbon_Zap_Adv`): tiled and panned textures, ribbon edge mask.
  - Wispy-vapour tubes: texture.r × alpha, view-angle fade.
  - Glow masters: `BasicGlow` (radial^*SphereMask Power*), `radial_ramp` (radial⁴), `Metaball`,
    `Specks_Cheap`, and `GlowSharp` as its graph: min(0.01 / r, 1)^1.6 × (1 − r), a hot point
    with a short halo, with its world-position-offset clamp to *MaxScreenSize* (10 %) of the view.
    Before, GlowSharp drew radial × colour (×100 HDR): the screen-sized white discs at Glacius,
    Bombarda and Accio.
  - Flash / flare masters (`LensFlare*`, `Flash_Soften`, `FlashAndGlow`, `LightShaft`): the
    colour-and-alpha map (the master's own default, `VFX_T_Flare01_D`, when not overridden; never
    the screen-space dirt mask), sphere mask or procedural ring, through HL's
    `VFX_MF_SoftenAndFade` curve, x^e / max((1 − x) · strength, 0.01) × *Emissive Boost*.
    `Lensflare_TB_Soft` (the Diffindo blade) samples the master's own flare map.
  - `UltraFlare`: edge mask × shape texture (radial fallback), colour from *FlareColorCenter* to
    *FlareColorEdge* with the edge mask (before: a full-quad purple square at Flipendo).
  - `Shockwave`: a band of *Width* around the wipe position across V, panned noise mask, edge
    glow (before: drawn as a fresnel shell — the hard-edged Diffindo fan).
  - Protego's masters, each as its own graph (2026-10-03, docs/design/authenticity-audit.md):
    `VFX_MM_Bubble` (iridescence gradients by camera vector + panned iridescence normal, three
    fresnels, diffuse gradient), `VFX_M_ProtegoShield_WaveLines` (ring texture panned and
    noise-warped, rim fresnel, 200 cm depth fade), `VFX_MM_AOE_Blast_01` (`MF_Fresnel_TwoSided`
    cheap-contrast rim with wisps, intersection depth fade, noise erosion). Up to four textures
    per material (`tex2`/`tex3`).
  - Fresnel shells (`Radial_Blur_Refract_Glow`, shock rings, `Ice_Deep`): tint × particle colour,
    opacity from the view angle.
  - Lit (`lit`, `ambient_lit`, `SmokeAndFire_Lit`, smoke, snow, `Ribbon_Lit`) and solid debris
    (`BasicMRO*`, `Debris`, `IceChunks`, `SolidMesh`): HL's BaseColor under the **scene's own
    lights** — every directional light (sun, moon; wrapped Lambert) plus the ambient, at the
    view's exposure, like Bevy's PBR diffuse (`OPENHL_SPELLVFX_LIT` scales it, default 1).
    `VFX_MM_lit`'s *Use Color as Alpha* takes the texture's colour as opacity.
  - **Distortion** (`Refraction`, `RadialBlur*`, `Warp`, `TangentSpaceBlur`, `MotionBlur`): drawn
    in Bevy's transmissive pass (`reads_view_transmission_texture`), sampling the opaque scene
    behind at an offset from the instance's normal map × *Distortion Strength* × a soft radial
    mask × particle alpha. `OPENHL_SPELLVFX_DISTORTION=0` hides them.
  - Sprites bound to a non-particle position (e.g. a lens flare's occlusion-test sprite, bound
    to an emitter attribute) are skipped rather than drawn at the owner.
  - Negative colours (curves overshooting) are clamped: additive blending would subtract them.
  - Blend modes follow the instance (additive = colour × opacity, as UE's base pass does).
- **Brightness.** Almost every HL VFX master routes emissive through `MF_BloomAdaptation` or
  `MF_AutoExposureAdaptation` (`MP_EmissiveAdaptation`, driven at runtime by
  `D_EmissiveAdaptationSettings`). This divides the eye adaptation back out, so a spell reads
  the same by day and by night. We therefore show HL's emissive × a constant display gain
  (`OPENHL_SPELLVFX_GAIN`, default 0.25 since the glow/flare masks were fixed). Until
  2026-10-01 emissive was multiplied by the *scene* exposure, which in daylight is about 100×
  too dark: that is why the spells read as dark red or black blobs.
  - Our eye adaptation happens after the material (Bevy's auto exposure in tonemapping), so a
    fixed gain gets brightened by every stop the eye opens at night. `adapt_gain` follows the
    day/night rig's scene EV instead: the gain drops one stop per stop below the daylight
    reference EV 14.8, at most 8 stops. Particle lights no longer follow it (RC45 light pass).
  - Particle lights (RC45 light pass): UE simple-light units, colour / 10⁴ cd inverse-square, or
    `B × pow(1 − d²/R², exp)` without inverse-square falloff; × `OPENHL_SPELLVFX_LIGHT` (default 1).
    Before: UE unitless × 10 × the adaptation (`OPENHL_SPELLVFX_LIGHT_UE=0`); see env-escapes.md.
  - With HL's library loaded, a stage HL leaves empty draws nothing. Before, the placeholder
    burst (a 150 klm point light) filled in for e.g. Incendio's and Ancient Magic's `HitActor`:
    that light was what floodlit walls at night (run `n4`).
- **Fades.**
  - `MF_Near_Camera_Fade` (0 at 32 cm → 1 at 288 cm, per-instance overrides) on the masters
    that have it. Without it the wand-tip flashes filled the screen.
  - Soft particles (HL's `DepthFade`, *FadeDistance*) are in the shader under `DEPTH_PREPASS`.
    They switch on by themselves when the camera has a depth prepass (render settings' call;
    today only `OPENHL_OCCLUSION=1`). Verified compiling and running in run `r6`.
- **FX filters.** Each `MultiFX2` bundle's `FXFilter_*` conditions are read
  (`spells::FxFilter`) and evaluated at play time (`spellvfx::filters_pass`):
  - `FXFilter_Spell` (Ancient-Magic / talent-empowered variants): false;
  - `FXFilter_SpellUpgrade`: false;
  - `FXFilter_IsValidClass` (troll / goblin / dark-wizard-only variants): false for players;
  - `FXFilter_IsOnGround`: true;
  - `FXFilter_ScalabilityAndPlatforms`: by quality level.

  Before this every variant played at once (for example Depulso's normal *and* its AncMag prep
  muzzle).

## 5. Integration, sound, performance

- **Spell events** (`net::combat`):
  - Own casts are predicted (prep + muzzle + fired at the wand, projectile riding an invisible
    bolt).
  - Remote casts start their projectile system when the bolt starts on the remote timeline.
  - `SpellFx` Hit/Impact/Blocked/Fizzle → HitActor/HitTerrain/HitBlocked/FizzleOut, plus
    Protego's block reaction.
  - **`FxKind::ShieldBroken`** (protocol id `…_0010`): a `breaks_protego` spell shattering a
    raised shield. The server sends it next to the `Hit`; the client plays HL's Protego
    `FailedFX2` there and ends the shield effect.
  - When a bolt despawns, its projectile system is deactivated so trails finish as HL's do.
  - Every stage logs which HL systems it played (`spellvfx: <spell> <stage>: HL systems [...]`).
    A library that isn't ready logs a `PLACEHOLDER visuals` warning; nothing falls back silently.
- **Multiplayer parity (2026-10-28, protocol 0031)**: every stage starts at the same point of the shared timeline
  on every client. Another player's muzzle and fired beam wait for its FireWand (`ev.tick + amount`); our own
  stage sounds play with our predicted stages; remote statuses and shields follow the render timeline
  (`net::status::as_of`, `CombatState.protego_tick`); systems are seeded from the event's identity
  (`spellvfx::scope` / `event_seed`), so the caster and observers see the same sparks and bursts; a stage that
  began before a client saw it (a late joiner) fast-forwards to its phase; wand stages sit on the drawn wand's tip.
  Escapes in `docs/properties/env-escapes.md`.
- **Protego** plays HL's activation system (fresnel bubble, wavy lines, specks), re-triggered
  while held.
- **Sound.** Each stage queues its Wwise events (`RequiredBank` + `ShortID`).
  `OPENHL_SFX_LOG=1` logs every event as resolved, decoded or voice started. The final run
  started 80 spell voices. Whether the PC's own mixer is muted is not checked.
- **Simulation never runs on the frame** (`spellvfx::step_effects`):
  - Each effect's step goes to dedicated simulation threads (`niagara::sim::pool`: a quarter of
    the cores, 2–6, `OPENHL_SPELLVFX_THREADS`) and comes back as a `sim::Snapshot` (owner
    transform + live particle rows).
  - The renderer always draws the last finished snapshot while the next step runs (double
    buffering). A late step leaves the previous one on screen, and its time is folded into the
    next step.
  - Inside a step, big GPU-emitter dispatches (8 waves or more) are split over the same
    threads. Waves only meet through the output allocator, so each slice gets its own outputs
    and count, and the slices are concatenated. The result is identical to one dispatch
    (`OPENHL_SPELLVFX_GPU_SPLIT=0` turns it off).
  - The VectorVM evaluates kernels in 64-lane chunks with the op matched once per chunk
    (vectorisable loops) instead of once per lane.
- **HL's scalability** (`niagara::scalability`): each system's `UNiagaraEffectType` plus system
  and emitter overrides, resolved per UE quality level (our Low/Medium/High/Ultra → 0..3,
  `OPENHL_SPELLVFX_QUALITY`):
  - emitter `SpawnCountScale` → `Engine.<Emitter>.SpawnCountScale` (spell projectiles and
    impacts: 0.125 / 0.25 / **0.5 at High** / 1 at Epic), and emitter `Platforms` masks;
  - distance cull (`MaxDistance`, 100 m for spells at High) and instance cull (`MaxInstances`
    per effect type, nearest kept), with HL's cull reaction (`Deactivate`,
    `DeactivateImmediate`, or `DeactivateResume` = paused);
  - `Engine.Owner.LODDistance` is the real camera distance.
- **Load and pipelines.**
  - Everything loads once on a background task. GPU shaders are cached per game build in
    `<cache>/spellvfx_gpu_v1`.
  - Every spell material gets a pipeline warm-up proxy registered with `render::warmup`
    (`WarmProxy::external()`, kept in front of the camera for its 90 frames), so first casts
    don't hitch.
- **A/B:** `OPENHL_SPELLVFX=placeholder` keeps the previous placeholder visuals.

## 6. Verification

### Offline (`niagara_probe simall 2`, release, Epic spawn counts, 2026-10-01)

- 2,138 CPU scripts decode; 395/395 GPU shaders build; all 157 systems run 2 s with 0 NaN.
- Cost per step: mean **0.20 ms** (was 0.42). Heaviest: Accio muzzle charging 1.62 ms, Stupefy
  pop-up impact 1.49 ms (was 4.6), Petrificus projectile 1.17 ms (was 6.3), Glacius AOE 1.03 ms
  (was 5.0). These now run off the frame.
- Split vs single GPU dispatch: identical particle output (Petrificus projectile, 1 s).

### In game

Setup: `openhl-server --no-db` on a scratch port, a headless target bot, and a windowed caster.
Scripts and shots are in the session scratchpad `vfxrun/`:

- `caster4.txt`, `target3.txt`, `run.ps1`;
- `shots/<run>/vfx_<spell>_<cast|flight|impact|after>.png` and `sheet1-3.png`;
- runs: `r2` (before any fix), `r3`–`r5` (fixes landing), `r6` and `final` (current build).

The screenshot camera uses `OPENHL_CAM_NO_COLLIDE=1` (new: no camera pull-in for scripted runs;
the spawn's colliders put the camera inside the caster's head).

Frame time (`OPENHL_FRAME_LOG=1`, run `final`):

- Spell VFX main-thread work: **≤ 0.06 ms mean per frame for stepping, ≤ 1.8 ms max (mean 0.27)
  for drawing**. Simulation steps run off-frame (p50 0.05–0.3 ms, max 5 ms).
- Whole frames: 23 ms before the casts and 38–48 ms while casting, but also 37–42 ms between
  casts with **zero effects alive**. That view of the courtyard costs that much without spells
  (render-perf's area).
- Before (`r2`, on-frame simulation): 10.5 ms idle → 23–55 ms means during the casts.

Second pass (2026-10-02; runs `t1`–`t4`, `final2` by day, `n1`–`n6` at 23:30 with the server's
`--clock`; Ancient Magic via the dev-only `OPENHL_DEV_ANCIENT_FULL=1`, which keeps the meter
full on server and client and logs a warning). Frame time, `final2`: spell VFX main-thread work
0.03 ms mean / 0.18 ms max stepping, 0.09 ms mean / 2.1 ms max drawing; simulation steps
off-frame ≤ 3.9 ms. The frame spikes in that run (120–190 ms at 40–50 s) are world-tier
streaming, not spells. 86 spell voices started (`OPENHL_SFX_LOG=1`).

Per-spell status (current build, compared with HL's look and the Creator Kit graphs):

| Spell | Status |
|---|---|
| Basic Cast | Red-orange bolt with core and sparks; reads as HL's. |
| Stupefy | Red-orange bolt + pop-up impact; trail still thin at distance (wispy ribbons, as HL's). |
| Expelliarmus | Gold-orange bolt and charge; OK. |
| Levioso | Purple shimmer at the wand and the target; OK. |
| Accio | Blue-white charge at the wand, small projectile (HL's is a thin flame ribbon); faint but no longer missing. |
| Depulso | Purple-blue charge swirl + streak; OK. |
| Incendio | Flame jet, fire burst; the dark lit smoke reads heavy against daylight. |
| Confringo | Orange fireball, smoke, burst; dark smoke as Incendio. |
| Arresto Momentum | Purple wand flourish, small icy orb; faint. |
| Glacius | Icy mist + a small sharp core flare (fixed: was a screen-sized disc). |
| Descendo | Red wand glow, dust burst at the target; OK. |
| Diffindo | Sparkly blue arc + ice-white puffs (fixed: was a hard-edged fan). |
| Bombarda | Blue charge, electric impact; impact flash still large (`Flash_Soften` with strength 0 is ×100 in HL's own curve). |
| Flipendo | Purple sparks; OK (fixed: a full-quad purple UltraFlare square). |
| Petrificus | Cyan beam; OK. |
| Disillusionment | Small purple wand sparks; OK. |
| Ancient Magic | Captured: violet-white core at the target, golden glow, white streaks, distortion ring in flight; plausible. |
| Protego | Translucent blue-violet fresnel bubble; reads as HL's. (Needs to be cast before the finisher in the script: the finisher locks casting for a moment.) |

Night (`n6`): flashes and flares keep their size and brightness relative to the scene; nothing
floodlights the walls any more.

## 7. Cast and hit animations (`niagara::castanim`)

HL's own data chain, resolved from the install (`niagara_probe castanims` prints it):

```text
spell tool ExecutionClassMap["Default" | "Flourish"] ──► ABL_* ability
   (no entry: HL's generic ABL_WandCast / ABL_WandCast_LightCombo1)
ABL_* ── AblPlayAnimationArchitectTask.m_AnimationTags ──► AA.AnimPlayerName.<X>
ADA_Student_Male / ADA_Human / ... ConnectionArray ──► the animation asset
```

| Spell | Cast animation |
|---|---|
| Basic Cast | `Hu_Cmbt_Atk_Cast_Fwd_Lht_01` |
| Spells with no ability of their own | `Hu_Cmbt_Atk_Cast_Fwd_Hvy_01_Spin` |
| Expelliarmus, Depulso | their `Hu_Cmbt_Atk_Charge_*` |
| Glacius, Petrificus | `Hu_Cmbt_Atk_Charge_Expulso` (`ABL_WandFlourish`) |
| Diffindo | `Hu_Cmbt_Atk_Diffindo_Swipe_R2L` |
| Flipendo | `Hu_BM_Spell_Flipendo_Fwd` |
| Disillusionment | `Hu_BM_Spell_Disillusion_Enter` |
| Ancient Magic | `Hu_AM_Spell_Black_Particle_Explode` |

Reactions use HL's player names (`HitKnockDown_Fwd`, `HitStumble_Fwd`, `HitSplat_Fwd`,
`HitLevioso_Start`, `HitPetrificus_Start`, `HitSmall`) through the same tables. *Which* reaction
a spell causes is our mapping (`castanim::reaction_tag`): HL decides it in C++ from the
InteractionArchitect data, which isn't readable.

The clips are listed by name in `assets/animsets/biped.ron` and decoded natively from the
install. `net::combat` requests `spellvfx::cast_overlay` / `hit_overlay`, with a `|` fallback to
the generic overlays.

### Remaining gaps

- Skeletal-mesh emitters run on body points or joints, not HL's real skinned vertices.
  Triangles strung between joints approximate the body surface. Bone/socket names are not
  matched; every joint is a "filtered bone".
- 2026-10-12 audit (docs/design/spell-vfx-audit.md): HL's `bAttached` bundles (every wand prep /
  muzzle, Incendio's flame, actor impacts) now ride the caster's wand / the victim
  (`play_anchored`); linear BC5 normal maps stay linear; lens-flare dirt masks sample the screen;
  render High runs HL's Epic spawn counts. Still open there: soft particles need a depth prepass,
  impact orientation needs the hit normal, UltraFlare's wipe and the ribbon panning dynamic
  parameters, the target-attached stages.

### World fire (2026-10-02, for the spell↔world integration)

`spellvfx::play_system_with(commands, lib, path, pos, dir, follow, scale, user, body)` plays an
`EXTRA_SYSTEMS` world system (chain key `sys:<path>`).
- `dir = ±Y` stands the system upright.
- `user`: `User.*` float overrides, applied last.
- `body`: world points the mesh DIs sample, for example an object's bounds.
- **Prop fire defaults.** Systems that expose `User.RingWidth` and `User.SphereLocation`
  (`VFX_NS_FireProp_Flames`) get these defaults:
  - `SphereLocation` = the spawn point;
  - `SphereRadius` = 0;
  - `RingWidth` = 100 × scale (cm).
  - HL keeps only the flames whose surface distance from `SphereLocation` lies within
    `R ± 2·RingWidth`. A spreading burn front grows `SphereRadius`; set `RingWidth` to the
    object's size.
- World effects live 8 s (`Effect.max_age`) unless the caller extends it, as `ambient_fx` does.
- Fire materials:
  - `VFX_MM_Main` SubUV flipbooks (`Remap BaseColor Min/Max`, `AlphaChannel`);
  - `VFX_MM_FireFlipbook_CIN_Dragon_` (`Dark`/`Param`/`Exp_1` on the green mask);
  - `VFX_MM_FlameModUV` (`Emissive Color` × the flame mask);
  - `VFX_MM_SmokeAndFire_Lit`: dark lit smoke, `Smoke Color` × (1 − tex) with the
    `ParticleTexture` alpha. Before this mapping it drew its normal map as an olive square.
- Dev demo: `OPENHL_SPELLVFX_DEMO=<name>,body:<name>,…` plays the systems 4 m in front of the
  camera every 7 s. `body:` samples a 1 m crate. `OPENHL_SPELLVFX_DEMO_ONE=1` plays one system
  per round.
- Occlusion / collision DIs: stubbed. Wind: calm.
- Material families are hand-built from the graphs; single-use masters (`Swipe`, `AncMag_*`,
  `Ribbon_Zap_Adv`, `FireFlipbook_CIN_Dragon_`) and the Shockwave/UltraFlare modes are
  approximations.
- Night adaptation follows the day/night rig's scene-EV estimate, not the auto-exposure value
  itself (that lives in the render world; feeding it back is render's call).
- Lit particles use the directional lights + ambient only (no environment map / local lights).
- Soft particles need a camera depth prepass (render settings' call).
- Cascade systems: 14, not drawn.
