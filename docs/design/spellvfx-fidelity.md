# Spell VFX fidelity pass: HL's data vs our sim and renderer (2026-10-10)

**Owner's ask:** "the spell bolts all have some inconsistencies."

An earlier audit had already confirmed that every duel stage plays HL's own Niagara systems, so
this pass compared *how* we simulate and draw them. For each duel spell's muzzle, projectile and
impact systems, it checked the values HL ships against what our decoder, simulation and renderer
do with them. The reference was the engine HL ships: the Creator Kit's UE 4.27 Niagara shaders
(`Engine/Plugins/FX/Niagara/Shaders/Private/Niagara{Sprite,Ribbon,Mesh}VertexFactory.ush`,
`NiagaraCommon.ush`).

## 1. Method and data sources

- **Systems per stage:** `niagara_probe chain`. The 75 duel systems (plus the 38 terrain,
  blocked and fizzle variants) were then dumped with `niagara_probe props <system> renderer`.
  Every non-default renderer property is in the table below.
- **System properties:** `WarmupTime`, `WarmupTickCount`, `WarmupTickDelta`.
- **Particle values:** `niagara_probe sim` (for example the Stupefy trail's HDR colour
  (800, 0, 0, a), and the light's 0.25 s loop).
- **Materials:** `niagara_probe spellmats` (57 masters). Each master's emissive adaptation
  function was grepped from the Creator Kit uassets.
- **Gameplay:** HL's `PhoenixGameData.sqlite` `SpellDefinition` (`ProjectileSpeed`,
  `ProjectileGravity`, `Range`), plus the munition blueprints `BP_SubSonic_*`
  (`SubsonicSpellMovementComponent` homing, lifetimes, deactivation delays).

Use of the renderer features across the duel set (enabled bundles only, our filters applied):

| Feature (HL data) | Count | Spells |
|---|---|---|
| Sprite `Alignment = VelocityAligned` | 65 | almost every spell (sparks, streaks) |
| Sprite `SortMode = ViewDistance` / `ViewDepth` / custom | 205 / 4 / 3 | all |
| Sprite `bSubImageBlend` | 21 | Incendio jet (10), Incendio wand tip, Bombarda explosion |
| Sprite `FacingMode` FaceCameraPlane / CustomFacingVector / distance blend | 5 / 2 / 2 | Bombarda explosion, Protego activate |
| Mesh `FacingMode = Velocity` / `CameraPosition` | 9 / 5 | Stupefy, Basic, Diffindo and Bombarda impacts; Accio, Depulso and Levioso muzzles |
| Ribbon `Shape = Tube` (13 subdivisions) / `MultiPlane` | 18 / 1 | Stupefy / Basic / Petrificus / Levioso bolts, Diffindo and Levioso prep |
| Ribbon `FacingMode = Custom` / `CustomSideVector` | 7 / 1 | Stupefy, Petrificus and Levioso bolts / Levioso target |
| Ribbon UV `TiledOverRibbonLength` / `ScaledUniformly` | 23 / 26 | bolts (tiled) / muzzle and impact swipes (uniform) |
| Light `ColorAdd` (100, 100, 100) | 6 | Expelliarmus (muzzle, bolt, impacts), Levioso impact |
| Light `ColorAdd` (2, 2, 2) | 4 | Petrificus impacts and blocked, Stupefy deflect |
| Light exponent falloff (`bUseInverseSquaredFalloff` false, exponent 2–4) | 13 | Confringo, Bombarda, Accio, Depulso, Incendio, Glacius impact |
| Light platform set High+ only (`QualityLevelMask` −4) | 3 | Confringo, Bombarda prep |
| System warmup | 11 | Stupefy / Basic bolt 2 × 1/15 s; Petrificus bolt and wand tip 29 × 1/15 s = 1.93 s; Confringo, Bombarda and Depulso bolts and 4 preps 1/15 s |

## 2. Discrepancies per spell

These are HL's values against ours *before* this pass. "Fixed" means fixed generically in the
decoder, sim or renderer (§3), never per spell.

| Spell (stage) | HL | Ours (before) | Status |
|---|---|---|---|
| **Basic Cast / Stupefy** bolt (`VFX_NS_Stupify_Projectile`) | warmup 2 × 0.0667 s: the bolt leaves the wand with its trail already built | no warmup: the bolt started empty and its trail grew in | fixed (W) |
| | 6 tube ribbons, 13 sides, `TiledOverRibbonLength` 800–1000 cm, cubic between particles (auto tessellation up to 16 per segment at 15°) | linear between particles (kinks at every particle on a curving trail) | fixed (R1) |
| | the plasma ribbon faces `Custom` (`RibbonFacing`): Right = cross(F, Dir) | Right = cross(Dir, F) (the texture mirrored across the ribbon) | fixed (R2) |
| | light renderer RadiusScale 5, loops every 0.25 s | same | ok |
| | speed 12000 uu/s (120 m/s), homing (`HomingAccelerationMagnitude` 40000) | 60 m/s (Basic) / 45 m/s (Stupefy), straight | **gameplay, not changed** (§5) |
| **Stupefy** muzzle / prep | 3 + 2 velocity-aligned spark sprites; the prep's 3 tube ribbons | rotation dropped on aligned sprites; linear ribbons | fixed (S1, R1) |
| **Basic / Stupefy** impact | 2 velocity-facing wisp meshes (`SM_Eropio_Proj`), 2 velocity-aligned spark renderers, 8 view-distance-sorted sprites, light RadiusScale 4–7 | meshes kept their spawn orientation (facing ignored); translucent sprites unsorted | fixed (M, S3) |
| | sparks (world space, ≤ 1.5 s) bounce and settle on the floor through depth-buffer collision | no scene depth for spell emitters: sparks fall through the floor; they linger in world space (correct: every pop-up impact emitter is world space in HL too) | fixed (§8) |
| **Expelliarmus** muzzle / bolt / impact | lights `ColorAdd` (100, 100, 100), RadiusScale 5–10; colour not scaled by alpha | ColorAdd dropped; colour × alpha | fixed (L) |
| | 1–2 plane ribbons `ScaledUniformly` (U by particle index) | U by distance | fixed (R3) |
| **Confringo** bolt (`VFX_NE_Confringo_Proj`) | warmup 1/15 s; 2 plane ribbons `ScaledUniformly`; exponent-3 light | no warmup; U by distance | fixed (W, R3); exponent falloff is a gap (§4) |
| **Confringo** prep | light High+ only (renderer `Platforms`) | drawn at every quality | fixed (P) |
| **Bombarda** (Expulso) bolt / prep | warmup 1/15 s; prep light High+ only | none / every quality | fixed (W, P) |
| **Bombarda** explosion (`VFX_NS_Expulso_Expl`) | velocity-facing mesh, 2 velocity-aligned sprites, exponent-4 light; the HitActor bundle also plays `VFX_NS_Glacius_ImpactA` (HL's own data) | facing ignored | fixed (M) |
| **Diffindo** prep / blade / impact | tube ribbon `Custom` facing + 3 `ScaledUniformly` plane ribbons; 2–3 velocity-aligned sprites; 2 velocity-facing meshes; warmup 1/15 s on the prep | mirrored custom ribbon, U by distance, mesh facing ignored, no warmup | fixed (R2, R3, M, W) |
| | `ProjectileSpeed` 4000 uu/s (40 m/s) | 22 m/s | gameplay (§5) |
| **Incendio** jet (`VFX_NS_Incendo_Pro_Blast_5M`) | 10 flipbook sprites with `bSubImageBlend` (frame A → A+1 crossfade), 13 sorted | hard frame steps; unsorted | fixed (S2, S3) |
| **Levioso** prep / bolt / impact | Custom-facing tube ribbon, `MultiPlane` ribbon (Levioso target, `CustomSideVector`), camera-facing muzzle mesh, impact light `ColorAdd` 100 | multiplane drawn as a tube; CustomSideVector crossed instead of used as the side; mesh facing ignored; ColorAdd dropped | fixed (R2, R4, M, L) |
| **Accio** muzzle / charge | camera-position-facing meshes; exponent-3/4 lights; prep warmup 1/15 s | facing ignored; no warmup | fixed (M, W) |
| **Depulso** bolt / muzzle | bolt warmup 1/15 s, one sprite renderer with a platform set; camera-facing muzzle mesh (`VFX_SM_BlurCone_1m`) | no warmup; platform ignored; facing ignored | fixed (W, P, M) |
| **Petrificus** wand tip / bolt | **warmup 29 × 1/15 s = 1.93 s** on both: the bolt and the wand glow start fully formed; 4 + 2 custom-facing tube ribbons; impact lights `ColorAdd` (2, 2, 2) | no warmup: both started empty and spent their whole flight growing in; mirrored ribbons; ColorAdd dropped | fixed (W, R1, R2, L) |
| **Protego** activate / block / parry | activate: velocity-aligned + custom-aligned sprites with `CustomFacingVector`; BlockFlash: 2 lights, 7 sorted sprites | custom-facing + aligned sprites built "up" along the raw alignment axis (not perpendicular to the facing); unsorted | fixed (S1, S3) |
| **Protego** activate shells (`FresnelSphere_Bubble` / `Blue` / `_Intersection`, `VFX_SM_SphereHiRes_1m` × 2–2.2) | `MeshOrientation` is normalised in the shader (`NiagaraQuatTo3x3(normalize(q))`); HL's random spawn rotations are not unit length (\|q\|² 0.58–1.09 in the sim) | `Mat3::from_quat` on the raw quaternion sheared and scaled the sphere; in take 4 the re-triggered shell spanned ~10 m of the frame | fixed (M), §6 |
| all | `MF_BloomAdaptation` / `MF_AutoExposureAdaptation` (and deprecated variants) scale emissive by runtime eye-adaptation values | one display gain 0.25 (`OPENHL_SPELLVFX_GAIN`) | unchanged (§4) |

## 3. Fixes (generic)

- **W: system warmup** (`niagara::sim::Instance::tick`).
  - The first tick now runs `WarmupTickCount` ticks of `WarmupTickDelta`, with the owner where
    it was spawned. When only `WarmupTime` is set, the count is `ceil(time / delta)`, at most 120.
  - This is what `FNiagaraSystemInstance` does on activation. The values were already decoded
    (`System::warmup_*`) but never used.
- **S1: sprite tangents as UE's `GetTangents`** (`render.rs` `sprites`).
  - `SpriteRotation` now applies after alignment in every mode. Velocity- and custom-aligned
    sprites used to drop it.
  - Custom facing + alignment uses up = cross(F, right).
  - `FaceCameraPlane` uses −ViewForward × ViewUp.
  - `FaceCameraPosition` is built on world Z, as UE's is (it used the camera's up).
  - `FaceCameraDistanceBlend` now lerps by `Min/MaxFacingCameraBlendDistance`.
  - Negative sizes flip the texture (UVFlip), not the quad.
  - The `UVScale` and `PivotOffset` bindings are now read.
  - The default size is UE's 50 cm (it was 10).
- **S2: sub-image blend.** A new per-vertex attribute (`ATTRIBUTE_SUB`, location 7) carries
  frame B's UV and the lerp. `VFX_MM_Main`'s ParticleSubUV crossfades A → B by the index's
  fraction when the renderer has `bSubImageBlend`.
- **S3: `SortMode`.** Sprites are emitted far to near for ViewDistance and ViewDepth, and by the
  `CustomSorting` attribute (NormalizedAge by default) for the custom modes. Before, emission
  order was random, which matters for the translucent smoke and flame masters.
- **R1: ribbon tessellation.**
  - Hermite interpolation between particles (UE's `CubicInterp`), with tangents from central
    differences scaled by the segment length × (1 − `CurveTension`).
  - Subdivisions = ceil(turn angle / `TessellationAngle`), capped by `TessellationFactor`.
  - `TessellationMode` Disabled and Custom (with `bUseConstantFactor`) are honoured.
  - Width, colour, dynamic parameters, age and twist are interpolated linearly, as the vertex
    factory does.
- **R2: ribbon facing.**
  - Custom facing uses Right = cross(F, Dir) in UE handedness.
  - `CustomSideVector` takes −F as the side (the facing becomes the old right).
  - `RibbonTwist` is applied.
- **R3: ribbon U.**
  - `ScaledUniformly` is by particle index, not distance.
  - `ScaledUsingRibbonSegmentLength` is distance / length.
  - `TiledFromStartOverRibbonLength` reads `RibbonUVDistance`.
- **R4: `MultiPlane`** ribbons draw `MultiPlaneCount` crossed planes (they were drawn as a tube).
- **M: mesh `FacingMode`** (Velocity, CameraPosition, CameraPlane), as UE's
  `GetFacingMatrix`. Rotation = Facing × MeshOrientation, in simulation space. Mesh quaternions
  are normalised as the shader does. Both the CPU and the instanced mesh paths are covered.
- **L: light renderer** colour = Color.rgb × (Color.a only when `bAlphaScalesBrightness`) +
  `ColorAdd`, as UE 4.27's `NiagaraRendererLights`. Lights also honour `RendererVisibility` tags.
- **P: renderer `Platforms`.** Every renderer's own `QualityLevelMask` is now honoured; before,
  only emitter-level masks were.

## 4. Known gaps (not changed, with reasons)

- ~~Depth-buffer collision for spell emitters~~: fixed in §8 against the floor plane under the
  effect. What remains: walls, props and bodies are not in our "depth buffer", so sparks only
  collide with the floor. The "sparks linger in world space" note is HL behaviour: all
  `VFX_NS_Stupify_PopUp_Impact` emitters are world space.
- **Exponent falloff lights** (13 duel lights): Bevy's point lights are inverse-square only.
  Colour and radius now follow HL exactly; the falloff curve does not.
- **Emissive adaptation.** The masters split between `MF_BloomAdaptation` and
  `MF_AutoExposureAdaptation`, and the deprecated daytime-boost variants
  (`VFX_MM_LensFlare_Master*`, `Flash_Soften`, `FlameModUVBasic`). The factors come from runtime
  parameter-collection values (`MP_EmissiveAdaptation`), which are not in the cooked data. Our
  single display gain (0.25, adapted per stop) is kept. A per-master factor cannot be derived
  offline.
- **Ribbon `UV1Settings`, and the Leading/Trailing edge modes:** the second texture still uses
  UV0 with its own tiling.

## 5. Gameplay data (reported, not changed)

Update 2026-10-18 / 10-20: bolt speeds now match HL (`shared::combat::SPELLS`: 120 / 80 / 40 m/s). HL's homing was
adopted on 10-18 and turned off again by the owner on 10-20 ("too easy mode" for multiplayer): bolts fly straight down
the cast line for every caster; lock-on still aims the cast; `OPENHL_SPELL_HOMING=1` restores homing (docs/properties/env-escapes.md).
The table below is the pre-10-18 state.

| Spell | HL `ProjectileSpeed` (uu/s) | Ours (m/s) | HL gravity | HL homing |
|---|---|---|---|---|
| Basic Cast / Stupefy | 12000 (120 m/s) | 60 / 45 | 0 | yes, 40000 uu/s² |
| Expelliarmus, Levioso, Accio, Depulso, Confringo, Bombarda, Petrificus, Glacius, Flipendo, Descendo, Arresto | 8000 (80 m/s) | 35–50 | 0 | yes (Accio 100000, max homing 4000 cm) |
| Diffindo | 4000 (40 m/s) | 22 | 0 | yes |
| Incendio | 3000, range 500 cm | cone, 35° | – | – |

There is no arc in HL either: `ProjectileGravity` is 0 for every duel spell. Our bolts fly at
about 0.5× HL's speed, by the M6 table's deliberate ~0.0056 scale (PvP readability). HL's trails
are authored for that speed: a time-based trail at half the speed is half as long on screen.
That is the one bolt inconsistency the VFX code cannot fix. It is the owner's call (the
`combat.spell.*.speed` properties).

## 6. Verification

- **Tests:** `cargo test --release -p client -p hlassets` passes: client 402, hlassets 102.
  - New client tests: `ribbon_u_follows_the_distribution_mode`, `hermite_hits_its_end_points` and
    `mesh_velocity_facing_points_x_along_velocity`.
- **Duel takes:** a server plus two bots, run back to back with the tree before this pass (the
  11:13 build) and after it. The same server binary, steps and camera were used for both;
  harness in `scratch/vfxfid/run/duel.sh`.
  - The steps cast all 11 duel spells in turn with no damage or mana cost (`vfx.toml`), then a
    second Stupefy and Protego. Every stage logged `HL systems [...]`, with no placeholders.
  - Takes 2 (fixed side shot), 3 and 4 (over the shoulder) went to
    `scratch/vfxfid/sheets2log`, `sheets3c`, `protego.png` and `stup_frames.png`. Each sheet row
    is before/after at prep +0.15 s, muzzle, mid-flight, hit, hit +0.4 s and hit +1 s, using the
    log's stage times relative to the cine start. The 1080p PPM captures (80 GB) were deleted
    after the sheets were made.
- **Visible changes:**
  - Petrificus' wand tip and bolt start formed: at prep +0.15 s, before shows nothing and after
    shows the glow and trail. That is the warmup.
  - Protego's re-triggered shell is a ~2 m dome around the caster where before it was an
    inflated shell filling the frame (quaternion normalisation).
  - Incendio's flipbook flames are smoother (sub-image blend).
  - No regressions seen in Basic, Stupefy, Expelliarmus, Confringo, Bombarda, Diffindo,
    Levioso, Accio or Depulso.
- **squares.py** (unchanged tool):

  | Take | before | after |
  |---|---|---|
  | 2 | 10 | 9 |
  | 3 | 10 | 9 |

  Every hit is at the same moment and place in both builds, and none is a quad.
  - The Stupefy pop-up impact's red UltraFlare ring and disc: a filled disc fills π/4 ≈ 0.79 of
    its box, above the tool's 0.6 threshold; ring blob fill 0.66.
  - Incendio's flipbook flames and the Confringo muzzle fireball (32–108 px soft organic
    shapes).
  - The zoomed crops (`sq_zoom.png`, `sq_incendio.png`) show soft, noisy edges. kd43 reads 0
    only because its framing kept these effects small. A 0 here would need the tool to tell
    discs from squares, or HL's ring to be drawn wrong.
- **Pre-existing, not from this pass:** in both builds, the Stupefy impact's ring is drawn for
  one frame low in the view, toward the camera, before it sits on the target
  (`stup_frames.png`: before at 4.659 s, after at 4.555 s). The offline sim places
  `Stupify_Flash001` at the owner on its first tick, so the cause is on the client side
  (follow-up).
- **Not exercised in game:** the Protego block/parry (`ProtegoNormal`). Opp was still
  petrified (4.87 s stun) when its block and casts were due, and the Opp character has only
  Basic Cast unlocked. The systems use the same renderer paths verified above.
- **No HL reference footage exists locally** (scratch only has loading-screen art), so the
  comparison is against HL's data and engine shaders, not video.

## 7. Follow-ups after RC18 (render-127 watch items, 2026-10-10)

Root-caused with a first-frames trace and before/after shoulder takes. The trace
(`OPENHL_SPELLVFX_FIRSTFRAMES=<system substr,...>`) logs every drawn renderer of a matching
effect younger than 0.3 s: particle count, first particle's world position, size, owner and
camera. Takes `g_before` (the RC18-equivalent build) and `g_after3`; strips are in
`scratch/vfxfid/g_{stup,expel,accio}.png`.

| Glitch | Root cause | Fix |
|---|---|---|
| **Stupefy impact ring drawn one frame low near the camera** | `draw_effects` runs after transform propagation. It rebuilt each material batch's vertices relative to this frame's centroid but only set `Transform`, so the `GlobalTransform` that renders kept last frame's centroid. A batch's first frame after a gap was drawn offset by (new − old centroid): the UltraFlare batch was last used by the Stupefy muzzle at the caster's wand. The trace showed `Stupify_Flash001` at the target from its first frame. Particle lights had the same one-frame lag. | Batches and lights now write `GlobalTransform` with `Transform`, with the queries made disjoint from the camera's. The new test `draw_effects_initialises_in_a_world` catches B0001 query conflicts, which only show up at startup (one crashed an intermediate build). |
| **Expelliarmus muzzle: thin white bar opening into a wedge** | Our own casts started the bolt's HL projectile system at the button press, not at `FireWand`: the 0.30–0.40 s prep before the bolt leaves. HL spawns the munition (and its Niagara component) at fire time. Meanwhile `VFX_NS_Expelliarmus_Proj`'s two trail ribbons piled 11–35 particles onto one point at the wand (trace: all at the owner, `Confringo_Trail_02` already 36 cm wide). When the bolt left, the coincident points had no tangent and drew as a bar, then a wedge. | Own casts mark the bolt `PendingHlProjectile` like remote bolts; `move_bolts` starts the projectile system when the bolt starts. This applies to every projectile spell. |
| **Accio impact: ~2 m blue sphere for ~0.1 s** | Not a bug. It's `VFX_NS_Accio_Muzzle`'s `VFX_NE_SimpleMesh` at the *caster's* wand, not at the target: HL's `SM_Dome` (a 50 cm-radius hemisphere, new `meshbounds` probe) at scale 0.59 → 0.42, so 60 cm across. It faces the camera (`CameraPosition`), is HDR blue (5, 9, 20) and fades out by about 0.15 s. Over the shoulder it encloses the caster's head. The trace shows scale 0.60 at the owner, identical before and after. | None (HL-faithful). |

**Found on the way: Niagara events were not simulated.** The VM already supported multiple data
sets, but the sim bound only the particle set. HL's location-event ribbons spawn *only* through
event handlers, so they never drew:
- Expelliarmus' muzzle trail (`TrailYellow_Source` → `_Receiver`) and its impact and terrain
  trails;
- the Levioso impact;
- the Incendio actor blast;
- the Accio, Confringo, Depulso, Expulso and other fizzles.

Implementation (UE 4.27 order):
- `asset::Emitter` decodes `EventGenerators` (merged per ID; an interpolated spawn script writes
  the update's event set too) and `EventHandlerScriptProps`.
- The source's update (and spawn) scripts write data sets 1..n.
- Each `SpawnedParticles` handler spawns `SpawnNumber` particles per event with the spawn
  script, then runs the event script on them with that event bound as data set 1.
- Offline: the Expelliarmus muzzle receiver grows 5 → 77 ribbon particles, 5 ribbons.
- `simall 2`: 157 systems OK, 0 NaN.

Verification:
- `squares.py`: `g_before` 0, `g_after3` 1. The one hit is the soft, filled Stupefy impact flash
  disc at 7.55 s, the known false positive. In g_before that frame's ring was elsewhere, which
  is the glitch being fixed.
- Tests: client 404, hlassets 102.
- One after-take attempt exited when its window was closed externally ("No windows are open");
  the rerun was clean.

## 8. Scene collision for spell emitters (2026-10-11)

**Before:** HL's impact sparks fell through the floor and kept falling. Every colliding emitter
in the duel impacts uses `UNiagaraDataInterfaceCollisionQuery`. The GPU ones (Stupefy
`V4_Sparks` / `V4_Sparks001`, Confringo `SparksShort_Burst_Collide` / `GPUTrail_Source`,
Bombarda `SparksShort_Burst_Advanced`, Glacius `SnowBurst`) use depth-buffer collision. Their
shaders read the view block's TranslatedWorldToClip, ScreenToWorld, InvDeviceZToWorldZTransform
and ScreenPositionScaleBias rows. They sample scene depth `.x` (register t0) and GBufferA `.xyz`
(t1) and decode the normal as `N × 2 − 1`. The CPU ones (Confringo `Flame_SpawnOnGround`,
Glacius `SpawnOnTerrain_Mesh`) call `PerformCollisionQueryAsyncCPU`, which is a physics line
trace. For spells we bound no scene depth (`scene_device_z` 0), and CPU traces returned zeros.
So nothing ever collided, the ground flames never spawned (their trace never hit), and
Glacius's terrain meshes hung at the impact point.

**Fix:** one floor plane per effect, which both paths see.
- **Client** (`spellvfx::ground_effects`, runs before `step_effects`):
  - Applies to effects whose system has a colliding emitter (`LoadedSystem::collides`).
  - Casts one avian ray down from 0.25 m above the effect, up to 8 m.
  - Only static, non-sensor colliders count, so characters and trigger volumes are ignored.
  - The hit becomes `sim::Ground` (point + normal, UE space) and is handed to every step.
  - Still impacts look once; effects that follow something (bolts) look every frame.
  - World-object effects (fires, `play_system_with`) are unchanged: they keep
    `surface_at_owner`.
  - `OPENHL_SPELLVFX_GROUND=0` turns it off for A/B runs.
- **GPU** (`Ground::scene`, `gpu::tick`):
  - The plane is rendered as the scene textures HL's shader expects. Depth is a 32×32 grid of
    reversed-Z device depth per screen UV. For a plane, device Z is affine in screen space, so
    the VM's bilinear filtering reproduces it exactly, apart from the outer half texel.
  - Rays above the horizon read ≤ 0, so there is no surface there and the shader's depth-bounds
    test fails, as with sky.
  - GBufferA holds the encoded normal (N × 0.5 + 0.5).
  - Depth and normal registers are told apart by the channels the shader's `sample*`
    instructions read (`texture_channels`): `.x` only means depth, more means GBuffer. Buffer
    `ld`s, such as particle reads, are never treated as scene textures.
  - The grid is built once per tick, only for programs that sample an unbound float texture
    (`reads_scene`).
  - Everything else is HL's own compiled collision code, running unchanged: on-screen test,
    depth-bounds test, plane reflection, friction and resting. Off-screen particles don't
    collide, as in UE.
- **CPU** (`Ext::call`):
  - Async queries are double-buffered as in UE's `FNiagaraDICollisionQueryBatch`: a trace
    submitted this tick gets an ID, and its result is read with that ID next tick. `SkipTrace`
    is honoured.
  - Traces hit the plane from above and return position, normal, and the default physical
    material (friction 0.7, restitution 0.3). Sync queries return at once.

**Not covered:** walls, props and bodies are not in our "depth buffer"; sparks collide only with
the floor plane under the impact. Bombarda's `SparksShort_Collide` and `Debris_Small_Burst` have
no collision interface in HL's data, so they still fall through, as authored.

### Verification
- **Offline:** `niagara_probe sim <system> 2.5` with `PROBE_GROUND=-100` (floor 1 m under a still
  impact) and with `PROBE_GROUND_OFF=1` (same statistics, no floor). Output in
  `scratch/vfxcol/probe_*_{on,off}.txt`; h is height above the floor in cm.

  | Emitter | No floor (below the floor at t≈0.6 s) | Floor |
  |---|---|---|
  | Stupefy `V4_Sparks` | 383 of 2447, down to −124 cm | 0 at t=0.3–0.8 s; lowest particles rest at h 1–4. From t≈0.9 s, 5–15 of 800–1600 fall below: off-screen sparks, which UE doesn't collide either |
  | Stupefy `V4_Sparks001` | 77 of 490 | 11–12 of 490: mostly sparks off-screen at their first contact |
  | Confringo `SparksShort_Burst_Collide` | all 161 by t=0.9 s, down to −12 m | all 161 resting at h 4 (their radius) from t=0.9 s to their death at about 2.4 s |
  | Confringo `Flame_SpawnOnGround` (CPU trace) | 0 particles: the trace never hits | 4–6 flames at h 2 |
  | Bombarda `SparksShort_Burst_Advanced` | 256 of 829, down to −6.8 m | 0, min h 1 |
  | Glacius `SnowBurst` / `SpawnOnTerrain_Mesh` (CPU) | 877 below / 24 meshes floating at the impact (h 100) | 0 below, min h 10 / 24 meshes on the floor (h 0) |

- **Duel takes:**
  - Setup: render-127's duel18 setup (night 21:50, side cine, all 11 spells). Same binary,
    `OPENHL_SPELLVFX_GROUND=0` (`d_before`) and `=1` (`d_after`), harness `scratch/vfxcol/run/`
    (session3.sh, duel.sh).
  - Sheets: `scratch/vfxcol/sheets/cmp_{Stupefy,Confringo,Bombarda}.png`, hit +0.1/+0.4/+0.8/
    +1.2/+1.6 s, top row before, bottom row after.
  - With the floor, Stupefy's red sparks land in a line on the floor beside the knocked-down
    target at +0.4 to +1.2 s. Confringo's embers spread along the ground and stay lit to +1.6 s.
    Some of Bombarda's blue sparks rest near the floor. Without it, all of them drop out of the
    frame.
  - The 1080p PPM frames were deleted after extraction.
- **Frame times:**

  | Run | Frames / 44 s | fps | p50 / p95 / p99 ms | >33 ms |
  |---|---|---|---|---|
  | render-127 r127d (RC18, before events) | 2570 | 58.4 | – | – |
  | d_before (events, no collision) | 2575 | 58.5 | 16.7 / 22.5 / 29.4 | 20 |
  | d_after (events + collision) | 2567 | 58.4 | 16.6 / 22.8 / 29.1 | 19 |

  - Neither the Niagara events nor collision cost frame time.
  - `OPENHL_FRAME_LOG`: spell-VFX main-thread step 0.02–0.07 ms mean and draw 0.1–0.5 ms in
    both. Off-frame sim steps were 0.1–0.3 ms p50 in both.
  - Both takes have one 26 ms worst sim step, in the Incendio/Levioso window.
  - Another agent's headless sims ran during both takes.
  - render-127's own frame files are gone; only its frame count is compared.
- **squares.py:** d_before 1 hit, d_after 5. Every hit is the Stupefy impact flash disc at 4.5 s
  and 34.8 s (`sheets/d_after/squares_zoom.png`, crops 3× zoomed): the known soft-disc false
  positive. No quads.
- **Tests:** `cargo test --release -p client -p hlassets`: client 433 passed, hlassets 117 passed.
  - New tests: `ground_trace_hits_from_above_only`, `ground_scene_depth_matches_the_plane`
    (grid device Z = near / view depth at sampled floor points; sky ≤ 0) and
    `ground_effects_initialises_in_a_world` (B0001 check next to `step_effects`, with physics).
  - The hlassets doc-test step failed to link (`can't find crate oodle_loader / repak` in
    `hlassets/src` re-exports on the shared target dir); unit tests are unaffected.
- **Unchanged:** warmup, events, `Sustain` (Protego) and the render-position sync code paths were
  not touched. Protego was not separately re-checked by eye in these takes.
