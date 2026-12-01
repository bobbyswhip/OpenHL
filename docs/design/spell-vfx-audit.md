# Spell VFX audit: HL's spell data vs what we draw (2026-10-12)

**Owner's report (RC22 playtest):** "The spells look like they are partially rendering, but they
still don't look anything like actual in-game spells. The fire looks identical but it's not used
right, etc."

This pass audited every castable spell's HL data chain (spell tool blueprint → `MultiFX2` bundles
→ Niagara systems → emitters → renderers → material instances → masters → textures) against the
client's spell VFX path (`hlassets::niagara`, `client::spellvfx`). No rendering was possible
(owner playtest), so everything below comes from the cooked data, the Creator Kit master graphs
and the code; what needs eyes is listed in §6.

Data sources (all in the session scratchpad `probe/`, `sys/`, `bp/`, `kit/`):
- `niagara_probe chain` (per-stage systems; now also prints `attached` / `world`),
- `niagara_probe props BP_<Spell>Spell` (the `MultiFX2_NiagraVfx` bundles' `bAttached`,
  `bIgnoreDeactivate`, filters, `PreSpawnMunitionDelay`),
- `niagara_probe sys <system>` for the 39 systems of the owner's spell set (emitters, renderers,
  bindings), `props <system> RendererProperties` for renderer settings,
- `niagara_probe spellmats` (204 materials → 57 masters) and the new `niagara_probe spelltex`
  (117 textures: pixel format, `SRGB`, size),
- `niagara_probe kitmat` dumps of `VFX_MM_Main`, `Ribbon_Unlit`, `UltraFlare`, `LensFlare_Master`,
  `PanningMesh`, `FlashAndGlow_Master`, `SplineThicken_Pan`, `Shockwave`, `RadialBlurShockwave`,
  `Refraction`, walked with `kit/tree.py`,
- the owner's live log `openhl-20261012-134238.log` (read-only): every stage played HL's systems,
  zero spellvfx warnings, 609/609 GPU emitters on their shaders, quality 2 (High).

## 1. What the live log says we draw

Casts in the owner's session: Basic Cast, Accio, Levioso, Incendio, Depulso (all at terrain, no
player hits). Every stage resolved to HL's own system (`VFX_NS_Stupify_WandTip/MFlash/Projectile/
ImpactTerrain_V7`, `Accio_PrepMuzzle/Muzzle/Proj/ReelInBeam/AccioTarget`, `Leviosa_PrepMuzzle_V3
+ PrepRibbon_V3 / MuzzleFlash / Levioso_ProjV2 / SpellBeamV2 / Levioso_Impact`,
`Incendo_WandTip` + `Incendo_Pro_Blast_5M`, `Depulso_PrepMuzzle/Muzzle/Proj/Impact_Terrain/
Fizzle`). "HL has no Niagara system for this stage" only where HL has none (Incendio Muzzle /
ProjectileFired, Depulso / BasicCast ProjectileFired: sound-only bundles). So the *systems* are
right; the gap is in how they are placed, timed and shaded.

## 2. Shared root causes, by how many spells they touch

| # | Finding (HL data vs ours) | Spells / count | Status |
|---|---|---|---|
| A | **Attachment.** Every PrepMuzzle and Muzzle bundle of every spell, Incendio's `Flame`, Accio's `ReelInBeam`, Levioso's `SpellBeam`, the `AffectTarget` fires, Levioso's and Glacius' `HitActor`, Expelliarmus' arm/hand impacts are `bAttached = true`: HL attaches the Niagara component to the caster (wand) or the target, so the effect moves with the hand through the cast animation and with a strafing body. We played every stage in the world at the fire origin with `follow: None`. The wand glow stayed behind a moving caster, the muzzle flash hung in the air, and **Incendio's blast burned where the spin started instead of sweeping with the wand** (the owner's "fire not used right"). Impacts, fizzles and blocks are `world` in HL and were right. | all 14 castable spells, ~45 bundles | **fixed** (§3.1) |
| B | **Linear textures tagged sRGB.** 25 of the 117 spell textures are `PF_BC5 SRGB=false` normal maps (every lit smoke / dust flipbook's `_N`, every distortion ring's normal, Protego's iridescence `VFX_T_Wavy_N`, the ribbons' `VFX_T_RibbonOffset_N`). BC5 has no GPU pass-through in `ui_theme::load_tex`, so they were decoded to RGBA and uploaded as `Rgba8UnormSrgb`: a flat normal (128,128) read back as (0.22,0.22), a 34° tilt everywhere. Lit smoke (Stupefy / Confringo / Incendio / Expulso impact smoke, Glacius mist) was shaded off-axis and distortion rings bent the scene where their maps were flat. DXT1/DXT5/BC7/B8G8R8A8 (92 textures) pass through with their own colour space and were right. | every impact with smoke or a distortion ring: Basic, Stupefy, Confringo, Bombarda, Glacius, Incendio, Levioso, Flipendo, Expelliarmus, Protego | **fixed** (§3.2) |
| C | **Lens-flare dirt masks.** 17 muzzle / bolt / impact lens flares carry a `DirtMask` element (`VFX_MI_LensFlare_v02_DirtMask`, `_DirtMask`, `_DirtMask_Depulso`: `Use Dirt Mask = true`, Emissive Boost 3). HL multiplies that element by the dirt texture sampled in **screen space** (rgb × a, lerped by Dirt Mask Intensity), a faint smudge over the flare. We drew its anamorphic colour map clean at 3× boost: a bright horizontal streak at every wand. | Basic, Stupefy, Expelliarmus (muzzle), Confringo, Bombarda, Depulso, Accio, Glacius, Levioso, Diffindo, Flipendo | **fixed** (§3.3) |
| D | **Spawn counts at High.** HL's scalability gives spell projectile / impact emitters `SpawnCountScale` 0.5 at UE High and 1 at Epic. Our render quality High mapped to UE High, so the owner (quality 2) saw half of HL's sparks, trail particles and burst sprites: the "partially rendering" look. Ultra alone got the full counts. | all projectile and impact systems | **fixed** (§3.4): High → Epic counts |
| E | **No soft particles.** Every spell master has `DepthFade` (FadeDistance 50 cm default; Darken_Soft 105, Glow_Hard 150). Our shader does it only under `DEPTH_PREPASS`, which the camera has only with occlusion culling on. Without it every impact sprite that meets the floor or a wall is cut hard along the surface, and the ground flashes (`ImpactFlash_Ground`) show their lower half clipped. | every terrain impact | **not changed** (render domain: needs a depth prepass on the main camera; see §5) |
| F | **Impact orientation.** HL spawns `HitTerrain` systems with the hit normal (`MultiFX2` standard spawn info rotates to the impact); the server's `SpellFx` carries `pos` + bolt `dir`, and we aim impacts along `-dir`. For a bolt that hits the ground at a shallow angle the ground flash and sparks lean toward the caster instead of standing on the surface. | every terrain impact | **not changed** (protocol: needs the hit normal in `SpellFx`) |
| G | **Dynamic material parameters.** The masters read them: `Ribbon_Unlit` (Offset U/V, CustomTiling, ModUV strength, a colour-channel lerp), `UltraFlare` (Random, Lifetime, PanSpeed, Alpha Bias; Wipe Amount / Sharpen, Alpha Erosion Sharpen through `VFX_MF_AlphaErosion_Soft`), `LensFlare_Master` (AxisOffset, DepthBias), `PanningMesh` / `Refraction` (OffsetUV), `SplineThicken_Pan` (Bolt Position, Offset V, Thickness, WPO), `Shockwave` (WipePosition, WidthScale). We pass `DynamicMaterialParameter` to the shader (`ATTRIBUTE_DYN`) but only `Shockwave` (wipe) and `Radial_Blur_Refract_Glow` (emissive) read it. UltraFlare's **wipe erosion** is what shapes the Stupefy / Flipendo / Petrificus impact flashes over their life (HL's flash tears apart; ours fades as a soft disc, which `squares.py` kept flagging). | Stupefy, Basic, Flipendo, Petrificus, Accio flashes (UltraFlare 13 instances); ribbon panning on every bolt | **not changed** (needs `VFX_MF_AlphaErosion_Soft` and the ribbon UV functions from the kit; §5) |
| H | **Emissive adaptation.** HL routes emissive through `MF_BloomAdaptation` / `MF_AutoExposureAdaptation` (runtime collection values); we use one display gain (0.25, adapted per stop). HL's bolts read white-hot with heavy bloom from values like (800,0,0) × alpha; ours depend on the gain and Bevy's bloom. | all | **not changed** (needs a visual A/B) |
| I | Stage mapping gaps: `AffectTarget` (Incendio `TargetAttached` burning target, Confringo, Depulso `AttachToTarget`, Flipendo `TargetAttached`, Accio `AccioTarget` on the pulled target), `Explosion` (AOE munitions), `ChargingMuzzle` (Accio hold), `EndMuzzle` (Disillusionment) have no `Stage`. On a player hit Incendio plays nothing (`HitActor` is `!IsPlayer`) and never the burning-target fire. | Incendio, Accio, Depulso, Flipendo, Confringo | **not changed** (gameplay hooks needed: a target-attached stage on hit, an Accio hold) |

Smaller confirmations (correct as built, from the kit graphs): `Ribbon_Unlit`'s mask is
`(4·v·(1−v))² ^ Mask Power` on emissive and opacity (ours matches); `Ribbon_Unlit` has no edge
mask in its default `Use U Mask = false` path beyond that; `VFX_MM_Main`'s opacity is
`MF_Gain(mask × particle.a)` as implemented; `PanningMesh` opacity is
`VFX_MF_SharpHDRContrastCurve × Alpha` (our RIBBON family's edge mask does not apply to meshes
with that master: `VFX_SK_SplineThicken_*` circles / streaks / swirls at every muzzle use it —
a possible over-fade of their ends; needs eyes, §6).

## 3. Fixes in this pass (generic, never per spell)

### 3.1 Attached bundles ride the caster (`bAttached`)
- `hlassets::niagara::spells::FxRef::attached` reads the bundle's `bAttached` (munition
  components are attached to their munition). `niagara_probe chain` prints it.
- `client::spellvfx::StageSystem` carries it; `Effect` gets an `Attach` state
  (`None` / `Pending` / `Offset(local)`).
- New `spellvfx::play_anchored(…, anchor: Option<Entity>, …)`: attached systems follow `anchor`
  keeping the offset they spawned at, in the anchor's local frame (first frame resolves it from
  the anchor's `GlobalTransform`); world systems stay where the stage happened. `play` is
  unchanged for bolts (follow everything) and world stages. `play_on_body` now anchors attached
  actor impacts (Levioso, Glacius ImpactA, Expelliarmus arm / hand) to the victim.
- `spellvfx::wand_anchor(body)` = the character's `Wand` entity (`net::wand`, under
  `SKT_RightHand`), else that socket, else the body.
- `net::combat`: `send_casts` (our PrepMuzzle), `fire_local` (our Muzzle / ProjectileFired /
  Incendio Flame / cone hits, through `LocalFire.anchor`), `play_fx` (others' prep / muzzle,
  `RemoteCones` carry the anchor) pass the caster's wand. Minimal, additive edits in another
  domain's file (a `Query<&Name>` added to two systems' parameter tuples).
- Rotation stays the aim at cast (`rot_ue`); HL's socket rotation would also turn the system with
  the hand. Position follows the hand; the aim does not.

### 3.2 Linear textures stay linear
- `ui_theme::load_tex_vfx` (used only by the spell library) keeps the BCn pass-through and, for
  the RGBA decode fallback, tags `SRGB=false` textures as `Pixels::RgbaLinear` →
  `Rgba8Unorm`. UI loaders are unchanged (`hlui` byte-count matches gained the new arm).

### 3.3 Lens-flare dirt masks in screen space
- `render::mat_info`: `VFX_MM_LensFlare_Master(_v02)` with `Use Dirt Mask` binds the dirt map
  (`Dirt Mask Texture`, else the master's `VFX_T_LensFlare_DirtMask_E`) as `tex1` with
  `flag::DIRT`; `s0.z` = Dirt Mask Intensity, `s0.w` = Dirt Mask Tiling U.
- `spellvfx.wgsl` FLASH path: `m *= lerp(1, dirt.rgb × dirt.a, intensity)` with the dirt sampled
  at `clip.xy / viewport × tiling`, as the Creator Kit graph (`Multiply_24`:
  `TextureSample(ScreenPosition × tiling)` rgb × its alpha).

### 3.4 Spell effects quality
- `spellvfx::spell_quality`: render High and Ultra → UE Epic (HL's full spawn counts); Medium →
  UE Medium, Low → UE Low (HL's own halvings); `OPENHL_SPELLVFX_QUALITY=high` restores the old
  High. The sim runs off-frame (0.2 ms mean per step at Epic in the offline pass); the draw side
  gets up to 2× the sprites of projectiles and impacts.

### Tests
- `spellvfx::attach_tests`: `attached_effects_ride_their_anchor_from_where_they_spawned`
  (offset round trip, translation + rotation + scaled rig), `attach_state_follows_the_bundle_flag`
  (follow / anchor / attached decision), `high_render_quality_runs_full_spell_counts`,
  `linear_spell_textures_keep_a_linear_format`, and
  `hl_marks_wand_bundles_attached_and_terrain_impacts_world` (decodes `BP_StupefySpell` and
  `BP_IncendioSpell` from the install; skipped without one).

## 4. Per-spell table

Legend: **E** = emitter / renderer kinds HL ships (sprites / ribbons / meshes / lights, counts are
renderers), **masters → our family**, **A** = HL attaches the stage (`bAttached`). "Drops" lists
renderers we do not draw and why. Every system here simulates fully (CPU VectorVM or HL's own GPU
compute shaders); what differs is placement (A), shading (B, C, G, H) and density (D).

| Spell (HL tool) | Stage → system | E | Masters → family | Draws / drops | Status |
|---|---|---|---|---|---|
| **Basic Cast** (`BP_StupefySpell`) | PrepMuzzle `Stupify_WandTip` **A** | 7 sprites + light | LensFlare_Master, FlashAndGlow (Core), BasicGlow → FLASH / GLOW | all drawn | A fixed (was left behind a moving caster) |
| | Muzzle `Stupify_MFlash` **A** | 3 sprites + light | LensFlare_Master (horo streak), Main (WispyMagic_Loop), Refraction → FLASH / MAIN / DISTORT | all | A fixed; distortion normal linear (B) |
| | Projectile `Stupify_Projectile` (bolt) | 5 flare sprites, 6 tube ribbons, light | LensFlare_Master / v02 / FlashAndGlow; PM_WispyVapor_Ribbon (Splibon ×5, Plasma) → FLASH / WISPY | `VisTag_*` elements honoured; occlusion-test sprite (bound to `Pos_OcclusionTest`) skipped (HL hides it too) | warmup 2×1/15 s already; counts halved at High → D fixed |
| | HitTerrain `Stupify_ImpactTerrain_V7` | 4 sprites + light | Main (SparkDirectional, ImpactFlairs), lit (SmokySmoke), FlashAndGlow (ImpactFlash_Ground) → MAIN / LIT / FLASH | all; flash clipped by the floor without soft particles (E) | B fixed (smoke normal); E, F open |
| | HitActor `Stupify_Impact_Regular` | 8 sprites, 2 `SM_Eropio_Proj` meshes, light | + UltraFlare ×2 (flash), RadialBlur_Distortion → FLASH / DISTORT | all; UltraFlare wipe not eroded (G) | B fixed; G open |
| **Stupefy** (`BP_StupefyHeavySpell`) | PrepMuzzle `Stupify_popUp_WandTip` **A**, Muzzle `Stupify_PopUp_MFlash` **A** | as Basic | as Basic | all | A fixed |
| | Projectile `Stupify_Projectile` | as Basic | | | D fixed |
| | HitActor `Stupify_PopUp_Impact` / HitTerrain `_popUp_ImpactTerrain` | 9 sprites, 2 wisp meshes, light; FlareFlat + UltraFlare flashes, DistortionRipple | FLASH / MAIN / LIT / DISTORT | all; sparks collide with the floor plane (RC21) | G open (flash wipe), E/F open |
| **Expelliarmus** | PrepMuzzle `Expelliarmus_MuzzleTrail` **A**, Muzzle `Expelliarmus_Muzzle` **A** | event-spawned `Flame_Ribbon` ribbons, 2 spark sprites, `VFX_SM_Cone_2UVs_1m` shockwave mesh, light | Ribbon_Unlit → RIBBON; Main → MAIN; Shockwave → FLASH(SHOCK) | all (events since RC20) | A fixed |
| | Projectile `Expelliarmus_Proj` | 2 plane ribbons (`Flame_Ribbon`, `ScaledUniformly`), light ColorAdd 100 | Ribbon_Unlit → RIBBON | all; ribbon Offset U/V dynamic pan ignored (G) | D fixed |
| | HitTerrain `Expelliarmus_Impact_Terrain` | 2 event ribbons, 2 spark sprites, DistortionRipple, light | RIBBON / MAIN / DISTORT | all | B fixed |
| | HitActor `Impact_Avatar_V1` + `Attach_Arm` / `_ForeArm` / `_Hand` **A** | | | arm / hand systems now ride the victim (3.1); no socket match (play at the hit point offset) | partial |
| **Levioso** | PrepMuzzle `Leviosa_PrepMuzzle_V3` + `PrepRibbon_V3` **A**, Muzzle `Leviosa_MuzzleFlash` **A** | Glow_Soft_Tex sprite, LensFlare_Advanced (glow, streak, **dirt**, light), `SM_Dome`, `SplineThicken_Streak/Circle` meshes | FLASH / PanningMesh → RIBBON | all; dirt mask was a clean streak (C) | A, C fixed; PanningMesh edge-mask question (§6) |
| | Projectile `Levioso_ProjV2` **A**(munition) + ProjectileFired `SpellBeamV2` **A** | `Ribbon_Flame_Confringo` + 4 Splibon tube ribbons (Custom facing), sparks, light | Ribbon_Unlit / WispyVapor → RIBBON / WISPY | all | D fixed |
| | HitActor `Levioso_Impact` **A** | event ribbon, sparks, SmokySmoke, SplineThicken circle, light ColorAdd 100 | | now rides the lifted target | A fixed (body) |
| **Accio** | PrepMuzzle `Accio_PrepMuzzle` **A**, Muzzle `Accio_Muzzle` **A**, ChargingMuzzle (no stage) | LensFlare_RingSoft + v03 burst (9 sprites incl. **dirt**, Hex ×3 vis-tagged), `SM_Dome`, 2 `SplineThicken_Circle` meshes, 2 lights | FLASH / GLOW / PanningMesh → RIBBON | all | A, C fixed; `Muzzle_Charging` has no stage (I) |
| | Projectile `Accio_Proj` | 1 ribbon (`Flame_Ribbon`) | RIBBON | all (HL's thin flame ribbon, faint by design) | D fixed |
| | ProjectileFired `Accio_ReelInBeam` **A** | | | now rides the wand | A fixed |
| | HitActor `AccioTarget` **A** / `Accio_AOE` (upgrade, filtered) | SpiralRibbon, Specks_Cheap burst, light | RIBBON / GLOW | rides the target | A fixed |
| **Depulso** | PrepMuzzle `Depulso_PrepMuzzle` **A**, Muzzle `Depulso_Muzzle` **A** (AncMag variants filtered) | v03 burst (5 incl. **dirt**, Darken_Soft), RingSoft, sparks, `SM_Dome`, `SplineThicken_Circle/Streak` | FLASH / GLOW / MAIN / RIBBON | all | A, C fixed |
| | Projectile `Depulso_Proj` **A**(munition) | `Flame_Ribbon`, LensFlare_Advanced (glow, streak, light, Darken, **dirt**), `VFX_SM_BlurCone_1m`, `SM_WindShape_Graphorn`, `SM_Fan_02` meshes (camera facing) | RIBBON / FLASH / mesh defaults (PanningMesh, Refraction) | all | C fixed; BlurCone's PanningMesh edge mask (§6) |
| | HitTerrain `Depulso_Impact_Terrain` | `ShockRing_XAxis`, `Funnel_1m`, `SplineThicken_Circle` meshes, WispyMagic_Loop + ambient-lit dust sprites, light | FRESNEL / RIBBON / MAIN / LIT | all | B fixed (dust normal); E/F open |
| **Incendio** | PrepMuzzle `Incendo_WandTip` **A** | radial_ramp sparks, `Incind_WispSmoke`, `Flame_Ribbon_Incendio`, light | GLOW / LIT / RIBBON | all | A fixed |
| | Flame `Incendo_Pro_Blast_5M` **A** | 13 GPU sprite emitters: `FireFlip_01` (8×4), `Incendo_FireFB_Stream` ×3 (6×6, SubUV blend), `FireFlipbook_A/C` (6×6 / 5×5), `DragonFireFB_Dir`, `Fire_Torch_Med_Lick01`, `FlameModUVSprite`, `Smoke_FakeLit_Basic` ring, 2 radial_ramp spark sets, light | Main (Remap 3..30 / 3..100 HDR orange) / FireFlipbook_CIN / FlameModUV / Smoke_FakeLit → MAIN / LIT; GLOW | all drawn; **played as a world burst at the fire origin** — HL attaches it to the wand so the 5 m blast sweeps with the thrust animation and moves with the caster; all its emitters are world-space so particles trail the hand like HL's | **A fixed**: the owner's "fire looks identical but not used right" |
| | HitActor `Incendo_Impact_Actor_Blast` **A** (via `BP_AOE_Incendio2`'s bundle; the tool's own is `!IsPlayer`, world) / AffectTarget `Incendio_TargetAttached` **A** | event ribbon, 2 FakeLit smoke, FireFlipbook A/C, RadialBlur, light | | the actor blast now rides the victim; `TargetAttached` has no stage: a burning player never shows HL's lasting fire (I) | A fixed; I open |
| **Confringo** | PrepMuzzle `Confringo_PrepMuzzle` **A**, Muzzle `Confringo_Muzzle` **A** | sparks, 2 FakeLit smoke, RadialBlur_Distortion, light, `Ribbon_Lit_Confringo` streamer, v03 burst (GlowSharp, SoftGlow, **dirt**, Darken) | MAIN / LIT / DISTORT / RIBBON(lit) / FLASH / GLOW | all | A, C fixed; prep light High+ only honoured |
| | Projectile `VFX_NE_Confringo_Proj` **A**(munition) | SparksShort_CamScale, `Ribbon_Flame_Confringo` + `Ribbon_Lit_Confringo_Smoke` plane ribbons, light exp-3 | MAIN / RIBBON | all; exponent falloff light approximated | D fixed |
| | Hit `Confringo_Sm_TapHit` (actor + terrain) | FakeLit smoke, RadialBlur, colliding sparks ×3, GPU trail, ground flames (CPU trace), FireFlipbook_A, light | LIT / DISTORT / MAIN | all; ground flames need the floor plane (RC21) | B fixed; E/F open |
| **Bombarda** (`BP_ExpulsoSpell`) | PrepMuzzle `Expulso_PrepMuzzle` **A**, Muzzle `Expulso_Muzzle` **A** | RingSoft, Crackle flare, `SM_MagicTaco` crackle mesh, SparksLong ×2, v03 burst (incl. **dirt**), light | FLASH / MAIN / GLOW | all | A, C fixed |
| | Projectile `Expulso_Proj` **A**(munition) | SoftGlow ×2, LensFlare_Advanced (incl. **dirt**, Darken), `Ribbon_Zap_Adv` ribbon, light | FLASH / RIBBON | all | C fixed; `Ribbon_Zap_Adv` panning (G) |
| | Hit `Expulso_Expl` (actor + terrain; actor also `Glacius_ImpactA`) | `HGP_Dust_lit` smoke, `Expulso_CausticFlash` (Warp), `Flash_Soften_Expulso`, colliding sparks ×3, `RadialBlur3D` sphere, rock debris mesh, `Zap01` mesh, light exp-4 | LIT / DISTORT / FLASH / MAIN / mesh defaults | all; Flash_Soften strength 0 = ×100 in HL's own curve (known large flash) | B fixed; E/F open |
| **Glacius** | PrepMuzzle `Glacius_PrepMuzzle` **A**, Muzzle `Glacius_Muzzle` **A** | LensFlare_Advanced (glow, streak, **dirt**), RingSoft, 2 ambient-lit dust, sparks, light | FLASH / LIT / MAIN | all | A, B, C fixed |
| | Projectile `Glacius_Proj` **A**(munition) | v03 loop flare (9 incl. **dirt**, Hex vis-tags), `VFX_SM_RockA_1m`, `SM_Rock_Fracture_0`, `ShockRing_2UVs` meshes, ambient-lit dust, light | FLASH / mesh defaults (Ice_Deep → FRESNEL, BasicMRO → SOLID) / LIT | all | C fixed; Ice_Deep normal linear (B) |
| | HitTerrain `Glacius_Impact_Terrain` / HitActor `Glacius_ImpactA` **A** | DeepFreeze mist, SnowLit burst (depth collision), v03 burst, rock meshes on terrain (CPU trace), light | LIT / FLASH / SOLID | all; the `ArrowXAxis_Debug` trace visualiser is vis-tagged off | B fixed; ImpactA rides the body (A) |
| | Frozen / BreakoutFrozen (`OnSkelMesh` etc.) **A** | | | on body since RC19 | ok |
| **Diffindo** | PrepMuzzle `Diffindo_PrepMuzzle` **A** (Muzzle: none) | | | | A fixed |
| | Projectile `Diffindo_Melee_V2_AOE_Wide1` (the blade) | 2 `SplineThicken_Swirl` meshes, `Diffindo_AOE_Ring`, 2 `DomeSoftFalloff` shells, ambient-lit mist, ProtegoRefraction mist, debris dust / rock GPU trails, Specks, sparks, light | RIBBON(PanningMesh) / FRESNEL / LIT / DISTORT / GLOW / MAIN | all | B fixed (refraction normal) |
| | HitTerrain `Diffindo_TerrainImpact_V2` | L/R `SparkDirectional`, L/R `SM_Eropio_Proj` wisps (velocity facing), LensFlare_Advanced (incl. **dirt**) | MAIN / mesh defaults / FLASH | all | C fixed |
| **Petrificus** | PrepMuzzle `Petrificus_WandTip` **A**, Muzzle `Petrificus_MFlash` **A** | sparks, WispyMagic_Loop, `Petrificus__Chromatic` flash, light; warmup 29×1/15 s | MAIN / FLASH | all | A fixed |
| | Projectile `Petrificus_Projectile` + `_Wisps` | 4 Custom-facing tube ribbons (Splibon / Plasma), sparks, light ColorAdd 2 | WISPY / MAIN | all | D fixed |
| | HitTerrain `Petrificus_Terrain_Impact` | `Petrificus_Flash` sprite, 2 WispyMagic_Loop, sparks, light | FLASH / MAIN | all | E/F open |
| **Flipendo** | PrepMuzzle `VFX_NE_Flip_WandTip` **A**, Muzzle `Flipendo_MFlash` **A** | `Radial_Flair_ItemAttach` (UltraFlare, two colours), DistortionRing, sparks ×2, light | FLASH(ULTRA) / DISTORT / MAIN | all | A, B fixed; UltraFlare wipe (G) |
| | Projectile `Flipendo_Projectile` **A**(munition) | Splibon + 2 WispyVapor_Flippendo ribbons, Distortion splib ribbon, 2 spark trails, v03 loop flare (3), light | WISPY / DISTORT / MAIN / FLASH | all | D fixed |
| | HitTerrain `Flipendo_Impact_terrain` | sparks ×2, `Flippendo_WandTip_Flash`, 2 `SM_Eropio_Proj` wisps, light | MAIN / FLASH / mesh | all | E/F open |
| **Protego** | ProtegoActivate `Protego_Avatar_Activate_V3` **A** | `VFX_SM_Sphere` wavy lines, 3 `SphereHiRes_1m` shells (Bubble / Blue / Intersection), Specks ×3 | WAVES / BUBBLE / FRESNEL / AOE / GLOW | all (follows the caster already) | Bubble iridescence normal linear (B) |
| | Normal / Perfect / Failed | BlockFlash, Avatar_Impact / Reflect / Fail | | as RC20 | ok |

## 5. Not changed, with reasons

- **E, soft particles:** the camera has a depth prepass only with `OPENHL_OCCLUSION=1`
  (`perf.rs`). Turning it on for everyone is the render lead's call (cost: the scene drawn twice
  for depth). The shader already fades under `DEPTH_PREPASS`.
- **F, impact normal:** `SpellFx` would need the surface normal from the server's hit (the
  server has it from the raycast). One protocol field; the client would aim `HitTerrain`
  systems along it instead of `-dir`.
- **G, dynamic parameters:** `UltraFlare`'s wipe needs `VFX_MF_AlphaErosion_Soft` (not dumped
  yet) and `Ribbon_Unlit`'s panning needs the kit's `MF_TextureCoord_TileAndPan` /
  `MF_ModUV_Macro` inputs traced; both are mechanical with `kit/tree.py` on the function
  uassets. The emitters do write `DynamicMaterialParameter` (bound by default).
- **H, emissive adaptation:** needs a visual A/B against HL footage; no local reference exists.
- **I, missing stages:** `AffectTarget` on a player hit (Incendio / Confringo burning,
  Flipendo, Depulso), Accio's `ChargingMuzzle` during the hold, `Explosion` AOEs. Gameplay
  events exist for the hit but not for "target affected for N seconds".
- Rotation of attached effects follows the aim, not the hand's rotation.

## 6. What to verify visually (next render window)

1. **Attachment:** cast Stupefy while strafing: the wand glow (prep) and the muzzle flash must
   stay on the wand tip; no snap on the first frame (the offset is taken from the anchor's first
   read transform, so the effect must not jump by the hand → origin distance).
2. **Incendio:** the flame must start at the wand and sweep with the thrust / spin; while
   strafing the blast base moves with the caster; the fire sprites themselves are world-space and
   should trail. Compare the blast length (5 m) and that it is aimed where the camera aims.
3. **Levioso / Glacius on a player:** the actor impact rides the victim.
4. **Lit smoke:** Stupefy / Confringo / Bombarda impact smoke by day should be lit from the sun
   side, not uniformly dark; Incendio's smoke ring likewise. Distortion rings (Stupefy muzzle,
   Flipendo) should be flat where the map is flat.
5. **Dirt masks:** muzzle flares should lose the clean horizontal streak and show a faint
   smudge instead; check it is not too dark (Dirt Mask Intensity 1, map mean unknown).
6. **Density:** at render quality High the bolt trails and impact sparks should be twice as
   dense as RC22; watch frame time on a heavy duel (`OPENHL_FRAME_LOG=1`), fall back with
   `OPENHL_SPELLVFX_QUALITY=high` if the draw side spikes.
7. **PanningMesh meshes** (`SplineThicken_*` circles / streaks, `BlurCone`): our RIBBON family's
   `(4v(1−v))²` edge mask is not in `PanningMesh`'s graph; if their ends look pinched, give
   PanningMesh its own branch (opacity = SharpHDRContrastCurve × Alpha × texture).
8. The remaining open items E–I above.
