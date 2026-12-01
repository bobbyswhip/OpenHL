//! HL's spell-stage bundles beyond particles and sounds (spell gameplay pass 2, 2026-10-15), read
//! from the same `MultiFX2` arrays as the rest of a stage (`hlassets::niagara::spells`):
//!
//! - [`BoneBind`]: `MultiFX2_VfxBones`, Cascade systems riding named bones of the target
//!   (Imperius' eye ribbons, head and spine glow: the Imperius aura). `OPENHL_SPELLVFX_BONES=0`
//!   leaves them out.
//! - Camera shakes (`MultiFX2_CameraShake`, HL's Matinee shakes `BP_SpellImpact_CamShake` & co.):
//!   UE's `FOscillator` (amplitude × sin of a random start phase + frequency × t) with the class's
//!   blend in / out, added to the game camera after it is placed. `OPENHL_SPELL_CAMSHAKE=0` off.
//! - The wand glow (`MultiFX2_MaterialParameterColor/Curve`: `WandGlowColor` × `WandGlowScale`
//!   over `VFX_C_WandGlow_PrepMuzzle_Generic` / `_EndMuzzle_Generic`), shown through HL's wand
//!   glow mask `T_Wands_Wand01_MSK` as the wand material's emissive (`MM_Wand`'s
//!   `WandGlowTexture`). `OPENHL_WAND_GLOW=0` off.
//! - SkinFX (`MultiFX2_SkinFx`): the envelope and parameters of HL's body material effect on the
//!   target ([`SkinFxActive`], HL's ASR envelope per effect). HL draws these as layers inside its
//!   character master materials (ring distortion, hue shift, per-subtype masks), which our avatar
//!   material does not have yet; the state is kept on the body for the renderer
//!   (`OPENHL_SKINFX=0` off).
//! - Arresto Momentum's `CharacterTimeDilation` (0.02, `SlowDownTime` / `SpeedUpTime` 0.75 s,
//!   `BP_ArrestoMomentumSpell`) on the arrested body's animation clock ([`crate::anim::AnimTimeScale`]),
//!   from the replicated status. `OPENHL_ARRESTO_DILATION=0` off.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::sync::OnceLock;

use bevy::prelude::*;
use hlassets::niagara::spells::{self, CameraShake, MatParam, SkinFxRef};
use shared::combat::Status;

use super::{Attach, Effect, Stage, StageExtras};

fn env_on(key: &str) -> bool {
    !std::env::var(key).is_ok_and(|v| v.trim() == "0")
}

/// `OPENHL_SPELLVFX_BONES=0`: no bone-attached bundles (`MultiFX2_VfxBones`).
pub fn bones_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| env_on("OPENHL_SPELLVFX_BONES"))
}

/// `OPENHL_SPELL_CAMSHAKE=0`: no spell camera shakes.
pub fn shakes_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| env_on("OPENHL_SPELL_CAMSHAKE"))
}

/// `OPENHL_WAND_GLOW=0`: no wand glow.
pub fn wand_glow_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| env_on("OPENHL_WAND_GLOW"))
}

/// `OPENHL_SKINFX=0`: no SkinFX state on bodies.
pub fn skin_fx_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| env_on("OPENHL_SKINFX"))
}

/// `OPENHL_ARRESTO_DILATION=0`: an arrested body animates at full speed (before 2026-10-15).
pub fn arresto_dilation_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| env_on("OPENHL_ARRESTO_DILATION"))
}

/// HL `BP_ArrestoMomentumSpell`: `CharacterTimeDilation`, `SlowDownTime`, `SpeedUpTime`.
pub const ARRESTO_DILATION: f32 = 0.02;
pub const ARRESTO_SLOW_DOWN_S: f32 = 0.75;
pub const ARRESTO_SPEED_UP_S: f32 = 0.75;

/// A camera shake played away from the local player fades with distance from it (ours: HL plays
/// `MultiFX2_CameraShake` through UE's world shake, whose radii the bundle doesn't set): full
/// within this (m) ...
pub const SHAKE_INNER_M: f32 = 5.0;
/// ... none beyond this (m).
pub const SHAKE_OUTER_M: f32 = 25.0;

/// After a wand-glow curve ends on a lit value (the prep's 0 -> 1), the glow is held this long
/// (s, HL's prep tool-end `lifetime::PREP_MAX_S`) unless the next stage's curve takes over ...
pub const GLOW_HOLD_S: f32 = 1.5;
/// ... then fades out over this (s).
pub const GLOW_FADE_S: f32 = 0.5;

/// HL's wand glow mask (`MI_Wands_Wand01_*.WandGlowTexture`).
pub const WAND_GLOW_MASK: &str = "/Game/RiggedObjects/Props/Wands/Wand01/Textures/T_Wands_Wand01_MSK";

/// A `MultiFX2_VfxBones` effect waiting to be put on its bone: the `slot`-th bone of `bones`
/// found on `body` (each name HL lists, first match per name, in order).
#[derive(Component, Clone, Debug)]
pub struct BoneBind {
    pub body: Entity,
    pub bones: Vec<String>,
    pub slot: usize,
}

/// What `play_impl` asks of this module for one stage (a one-shot command entity).
#[derive(Component, Clone)]
pub struct ExtrasCmd {
    pub extras: StageExtras,
    pub stage: Stage,
    /// The caster's wand (wand stages) or the body (hits, statuses).
    pub anchor: Option<Entity>,
    pub pos: Vec3,
    /// The stage's run (`lifetime::StageRun`): SkinFX release when it ends.
    pub run: Option<Entity>,
}

pub(super) fn build(app: &mut App) {
    app.add_message::<crate::net::status::StatusEdge>()
        .init_resource::<CamShakes>()
        .init_resource::<WandMask>()
        .init_resource::<GlowPalette>()
        .add_systems(Update, (run_extras, arresto_dilation, skin_fx_tick, wand_glow).chain())
        .add_systems(PostUpdate, bind_bones.after(TransformSystems::Propagate).before(super::lifetime::stage_runs))
        // After a cine path too (spell feel G5: the capture shows the shakes the player gets).
        .add_systems(PostUpdate, apply_shakes.after(crate::camera::follow).after(crate::cine::drive).before(TransformSystems::Propagate));
}

// --- Bones ---------------------------------------------------------------------------------

/// The `slot`-th distinct bone of `bones` that `find` finds (HL's `BoneList` lists alternative
/// names for one bone, `eye_left` / `eye_l`, or several bones up to `MaxBoneFX`).
pub fn pick_bone(bones: &[String], find: impl Fn(&str) -> Option<Entity>, slot: usize) -> Option<Entity> {
    let mut found: Vec<Entity> = vec![];
    for b in bones {
        if let Some(e) = find(b)
            && !found.contains(&e)
        {
            found.push(e);
        }
    }
    found.get(slot).copied()
}

fn bind_bones(mut commands: Commands, mut q: Query<(Entity, &mut Effect, &BoneBind)>, children: Query<&Children>, names: Query<&Name>) {
    for (e, mut fx, b) in &mut q {
        let find = |want: &str| children.iter_descendants(b.body).find(|d| names.get(*d).is_ok_and(|n| n.as_str().eq_ignore_ascii_case(want)));
        match pick_bone(&b.bones, find, b.slot) {
            Some(bone) => {
                fx.follow = Some(bone);
                fx.attach = Attach::None;
                commands.entity(e).try_remove::<BoneBind>();
            }
            // HL plays nothing on a skeleton without that bone (a troll's eye ribbons on a human).
            None => {
                commands.entity(e).try_despawn();
            }
        }
    }
}

// --- Stage extras ----------------------------------------------------------------------------

/// Whether `e` is the local player or something under it (its wand, its rig).
fn is_local(e: Entity, local: Option<Entity>, parents: &Query<&ChildOf>) -> bool {
    let Some(l) = local else { return false };
    e == l || parents.iter_ancestors(e).any(|a| a == l)
}

/// The scale of a shake played at `dist` m from the local player (1 when it involves them).
pub fn shake_scale(involved: bool, dist: f32) -> f32 {
    if involved {
        return 1.0;
    }
    if dist <= SHAKE_INNER_M {
        1.0
    } else if dist >= SHAKE_OUTER_M {
        0.0
    } else {
        1.0 - (dist - SHAKE_INNER_M) / (SHAKE_OUTER_M - SHAKE_INNER_M)
    }
}

fn run_extras(
    mut commands: Commands,
    cmds: Query<(Entity, &ExtrasCmd)>,
    local: Query<(Entity, &GlobalTransform), With<crate::camera::LocalPlayer>>,
    parents: Query<&ChildOf>,
    names: Query<&Name>,
    mut shakes: ResMut<CamShakes>,
    mut glows: Query<&mut WandGlow>,
    mut skins: Query<&mut SkinFxActive>,
) {
    let me = local.single().ok();
    for (ce, c) in &cmds {
        commands.entity(ce).try_despawn();
        let involved = c.anchor.is_some_and(|a| is_local(a, me.map(|m| m.0), &parents));
        if shakes_enabled() && !c.extras.shakes.is_empty() {
            let dist = me.map_or(f32::INFINITY, |m| m.1.translation().distance(c.pos));
            let k = shake_scale(involved, dist);
            if k > 0.0 {
                for s in &c.extras.shakes {
                    shakes.start(s, k);
                }
            }
        }
        if let Some(a) = c.anchor
            && wand_glow_enabled()
            && names.get(a).is_ok_and(|n| n.as_str() == "Wand")
            && let Some(g) = WandGlow::from_params(&c.extras.wand_params)
        {
            match glows.get_mut(a) {
                Ok(mut cur) => cur.restart(g),
                Err(_) => {
                    commands.entity(a).try_insert(g);
                }
            }
        }
        if let Some(body) = c.anchor
            && skin_fx_enabled()
            && !c.extras.skin_fx.is_empty()
            && !names.get(body).is_ok_and(|n| n.as_str() == "Wand")
        {
            let runs: Vec<SkinFxRun> = c.extras.skin_fx.iter().map(|fx| SkinFxRun { fx: fx.clone(), t: 0.0, ended_at: None, run: c.run, impact: Some(c.pos) }).collect();
            match skins.get_mut(body) {
                Ok(mut s) => {
                    // One of each class at a time (a new hit restarts it).
                    s.effects.retain(|r| !runs.iter().any(|n| n.fx.class == r.fx.class));
                    s.effects.extend(runs);
                }
                Err(_) => {
                    commands.entity(body).try_insert(SkinFxActive { effects: runs });
                }
            }
        }
        let _ = c.stage;
    }
}

// --- Camera shakes ---------------------------------------------------------------------------

/// The local camera's live shakes.
#[derive(Resource, Default)]
pub struct CamShakes {
    pub live: Vec<LiveShake>,
    seed: u64,
}

pub struct LiveShake {
    pub shake: CameraShake,
    pub t: f32,
    pub scale: f32,
    /// Start phases (rad): pitch, yaw, roll, x, y, z (UE `EOO_OffsetRandom`).
    pub phase: [f32; 6],
}

impl CamShakes {
    /// Starts `s` at `scale` (HL's spell shakes are `bSingleInstance`: one of a class restarts).
    pub fn start(&mut self, s: &CameraShake, scale: f32) {
        self.live.retain(|l| l.shake.class != s.class);
        let mut phase = [0.0; 6];
        for p in &mut phase {
            self.seed = self.seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            *p = ((self.seed >> 33) as f32 / (1u64 << 31) as f32) * std::f32::consts::TAU;
        }
        self.live.push(LiveShake { shake: s.clone(), t: 0.0, scale, phase });
    }

    /// Advances by `dt`; the summed (pitch, yaw, roll degrees; x fwd, y right, z up cm) offset.
    pub fn step(&mut self, dt: f32) -> ([f32; 3], [f32; 3]) {
        let (mut rot, mut loc) = ([0.0f32; 3], [0.0f32; 3]);
        for l in &mut self.live {
            l.t += dt;
            let w = shake_weight(&l.shake, l.t) * l.scale;
            for i in 0..3 {
                let (a, f) = l.shake.rot[i];
                rot[i] += w * a * (l.phase[i] + f * l.t).sin();
                let (a, f) = l.shake.loc[i];
                loc[i] += w * a * (l.phase[3 + i] + f * l.t).sin();
            }
        }
        self.live.retain(|l| l.t < l.shake.duration);
        (rot, loc)
    }
}

/// UE's oscillation blend weight at `t` (blend in from 0, blend out over the last part).
pub fn shake_weight(s: &CameraShake, t: f32) -> f32 {
    if t >= s.duration {
        return 0.0;
    }
    let mut w = 1.0f32;
    if s.blend_in > 0.0 && t < s.blend_in {
        w = w.min(t / s.blend_in);
    }
    let left = s.duration - t;
    if s.blend_out > 0.0 && left < s.blend_out {
        w = w.min(left / s.blend_out);
    }
    w.clamp(0.0, 1.0)
}

fn apply_shakes(time: Res<Time>, mut shakes: ResMut<CamShakes>, mut cam: Query<&mut Transform, With<crate::camera::OrbitCam>>) {
    if shakes.live.is_empty() {
        return;
    }
    let (rot, loc) = shakes.step(time.delta_secs());
    let Ok(mut tf) = cam.single_mut() else { return };
    // UE: pitch up, yaw right, roll; Bevy camera local: -Z forward, +X right, +Y up.
    let r = Quat::from_euler(EulerRot::YXZ, -rot[1].to_radians(), rot[0].to_radians(), rot[2].to_radians());
    tf.rotation *= r;
    let local = Vec3::new(loc[1], loc[2], -loc[0]) / 100.0;
    let offset = tf.rotation * local;
    tf.translation += offset;
}

// --- Wand glow --------------------------------------------------------------------------------

/// HL's wand glow on one wand: `WandGlowColor` × `WandGlowScale` (a curve from the stage's start).
#[derive(Component, Clone, Debug, PartialEq)]
pub struct WandGlow {
    pub color: [f32; 4],
    pub keys: Vec<(f32, f32)>,
    pub t: f32,
    /// The last value written to the materials.
    pub shown: f32,
}

impl WandGlow {
    /// From a stage's material parameters (needs both the colour and the scale curve).
    pub fn from_params(params: &[MatParam]) -> Option<WandGlow> {
        let color = params.iter().find_map(|p| match p {
            MatParam::Color { name, rgba } if name == "WandGlowColor" => Some(*rgba),
            _ => None,
        })?;
        let keys = params.iter().find_map(|p| match p {
            MatParam::Curve { name, keys } if name == "WandGlowScale" => Some(keys.clone()),
            _ => None,
        })?;
        Some(WandGlow { color, keys, t: 0.0, shown: -1.0 })
    }

    fn restart(&mut self, next: WandGlow) {
        let shown = self.shown;
        *self = next;
        self.shown = shown;
    }

    fn curve_end(&self) -> f32 {
        self.keys.last().map_or(0.0, |k| k.0)
    }

    /// The scale now: the curve, then (ending lit) held for [`GLOW_HOLD_S`] and faded out.
    pub fn value(&self) -> f32 {
        let end = self.curve_end();
        let last = spells::eval_keys(&self.keys, end);
        if self.t <= end || last <= 0.0 {
            return spells::eval_keys(&self.keys, self.t).max(0.0);
        }
        let after = self.t - end - GLOW_HOLD_S;
        if after <= 0.0 { last } else { (last * (1.0 - after / GLOW_FADE_S)).max(0.0) }
    }

    /// Nothing more to show.
    pub fn done(&self) -> bool {
        self.t > self.curve_end() && self.value() <= 0.0
    }
}

/// The wand glow mask, decoded from the install once (RGBA8, linear) on a background thread.
#[derive(Resource, Default)]
struct WandMask {
    handle: Option<Handle<Image>>,
    started: bool,
}

static MASK: OnceLock<Option<(u32, u32, Vec<u8>)>> = OnceLock::new();

/// On a wand mesh while it glows: its own material copy (the wand materials are shared).
#[derive(Component)]
struct GlowClone {
    original: Handle<StandardMaterial>,
    clone: Handle<StandardMaterial>,
}

/// `OPENHL_WAND_GLOW_PALETTE=0`: the RC38 path (a fresh StandardMaterial copy per glowing wand
/// mesh per cast, its emissive rewritten every frame).
pub fn glow_palette_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| env_on("OPENHL_WAND_GLOW_PALETTE"))
}

/// Steps of a palette ladder (level 0 = the wand's own material).
pub const GLOW_LEVELS: usize = 24;

/// The ladder step showing glow `v` of a curve peaking at `max` (0 = unlit).
pub fn glow_level(v: f32, max: f32) -> usize {
    if !(v > 0.0) || !(max > 0.0) {
        return 0;
    }
    ((v / max).min(1.0) * GLOW_LEVELS as f32).round() as usize
}

/// RC38 combat frame time (perf38): every cast copied the wand's StandardMaterial and modified
/// the copy every frame. Each added / modified StandardMaterial costs a bindless slab write and
/// re-specialisation, and makes Bevy's `AssetChanged<MeshMaterial3d<StandardMaterial>>` filters
/// walk every StandardMaterial entity in the world. Here each (wand material, glow colour, curve
/// peak) gets its whole ladder of [`GLOW_LEVELS`] glow materials built once, the first time it is
/// needed, and kept; a glowing wand then only swaps its mesh's handle between them (a component
/// change on that mesh: no asset event).
#[derive(Resource, Default)]
pub struct GlowPalette {
    ladders: std::collections::HashMap<GlowKey, Vec<Handle<StandardMaterial>>>,
}

type GlowKey = (AssetId<StandardMaterial>, [i32; 4], i32);

fn glow_key(original: AssetId<StandardMaterial>, color: [f32; 4], max: f32) -> GlowKey {
    let q = |x: f32| (x * 256.0).round() as i32;
    (original, [q(color[0]), q(color[1]), q(color[2]), q(color[3])], q(max))
}

impl GlowPalette {
    /// Level `level` (1..=GLOW_LEVELS) of the ladder for `original`, building the whole ladder on
    /// first use (`None`: the original material is not loaded).
    fn get(&mut self, mats: &mut Assets<StandardMaterial>, original: &Handle<StandardMaterial>, mask: &Handle<Image>, color: [f32; 4], max: f32, level: usize) -> Option<Handle<StandardMaterial>> {
        let key = glow_key(original.id(), color, max);
        if !self.ladders.contains_key(&key) {
            let base = mats.get(original)?.clone();
            let gain = crate::world::light_units::EXPOSURE_GAIN;
            let ladder = (1..=GLOW_LEVELS)
                .map(|i| {
                    let v = max * i as f32 / GLOW_LEVELS as f32;
                    let mut m = base.clone();
                    m.emissive_texture = Some(mask.clone());
                    m.emissive_exposure_weight = 1.0;
                    m.emissive = LinearRgba::rgb(color[0] * v * gain, color[1] * v * gain, color[2] * v * gain);
                    mats.add(m)
                })
                .collect();
            self.ladders.insert(key, ladder);
        }
        self.ladders.get(&key).and_then(|l| l.get(level.clamp(1, GLOW_LEVELS) - 1)).cloned()
    }

    /// Whether `h` is one of the palette's materials (a mesh showing it is ours).
    fn owns(&self, h: &Handle<StandardMaterial>) -> bool {
        self.ladders.values().any(|l| l.contains(h))
    }
}

fn wand_glow(
    mut commands: Commands,
    time: Res<Time>,
    mut mask: ResMut<WandMask>,
    mut images: ResMut<Assets<Image>>,
    mut wands: Query<(Entity, &mut WandGlow)>,
    children: Query<&Children>,
    mut meshes: Query<(&mut MeshMaterial3d<StandardMaterial>, Option<&GlowClone>), With<Mesh3d>>,
    mut mats: ResMut<Assets<StandardMaterial>>,
    mut palette: ResMut<GlowPalette>,
) {
    if wands.is_empty() {
        return;
    }
    if !mask.started {
        mask.started = true;
        std::thread::Builder::new()
            .name("wand glow mask".into())
            .spawn(|| {
                let _ = MASK.set((|| {
                    let p = crate::world::direct::shared_provider().ok()?;
                    let x = hlassets::decode::texture::decode(&p, WAND_GLOW_MASK).ok()?;
                    let img = hlassets::export::texture::decode_rgba(&x).ok()?;
                    Some((img.w, img.h, img.d))
                })());
            })
            .ok();
    }
    if mask.handle.is_none()
        && let Some(Some((w, h, d))) = MASK.get()
    {
        let img = Image::new(
            bevy::render::render_resource::Extent3d { width: *w, height: *h, depth_or_array_layers: 1 },
            bevy::render::render_resource::TextureDimension::D2,
            d.clone(),
            bevy::render::render_resource::TextureFormat::Rgba8Unorm,
            bevy::asset::RenderAssetUsages::RENDER_WORLD,
        );
        mask.handle = Some(images.add(img));
    }
    let gain = crate::world::light_units::EXPOSURE_GAIN;
    let use_palette = glow_palette_enabled();
    for (wand, mut g) in &mut wands {
        g.t += time.delta_secs();
        let done = g.done();
        let v = if done { 0.0 } else { g.value() };
        // No mask (no install, or still decoding): nothing is lit (a whole-wand glow is not HL's).
        let Some(tex) = mask.handle.clone() else {
            if done {
                commands.entity(wand).try_remove::<WandGlow>();
            }
            continue;
        };
        if use_palette {
            let max = g.keys.iter().fold(0.0f32, |a, k| a.max(k.1));
            let level = if done { 0 } else { glow_level(v, max) };
            for d in children.iter_descendants(wand) {
                let Ok((mut mm, clone)) = meshes.get_mut(d) else { continue };
                // The wand's own material: what it showed before, unless something re-applied
                // another one since (then that is the original).
                let original = match clone {
                    Some(c) if c.clone == mm.0 => c.original.clone(),
                    _ if palette.owns(&mm.0) => continue,
                    _ => mm.0.clone(),
                };
                if done {
                    if clone.is_some() {
                        if mm.0 != original {
                            mm.0 = original;
                        }
                        commands.entity(d).try_remove::<GlowClone>();
                    }
                    continue;
                }
                let want = if level == 0 { Some(original.clone()) } else { palette.get(&mut mats, &original, &tex, g.color, max, level) };
                let Some(want) = want else { continue };
                if mm.0 != want {
                    mm.0 = want.clone();
                }
                if clone.is_none_or(|c| c.clone != want || c.original != original) {
                    commands.entity(d).try_insert(GlowClone { original, clone: want });
                }
            }
            g.shown = v;
            if done {
                commands.entity(wand).try_remove::<WandGlow>();
            }
            continue;
        }
        let changed = (v - g.shown).abs() > 0.01 || (v == 0.0 && g.shown != 0.0);
        for d in children.iter_descendants(wand) {
            let Ok((mut mm, clone)) = meshes.get_mut(d) else { continue };
            if done {
                if let Some(c) = clone {
                    mm.0 = c.original.clone();
                    commands.entity(d).try_remove::<GlowClone>();
                }
                continue;
            }
            let ours = clone.filter(|c| c.clone == mm.0).map(|c| c.clone.clone());
            let handle = match ours {
                Some(h) => h,
                None => {
                    // First glow frame, or the material was re-applied since: copy the current one.
                    let Some(base) = mats.get(&mm.0).cloned() else { continue };
                    let original = mm.0.clone();
                    let mut m = base;
                    m.emissive_texture = Some(tex.clone());
                    m.emissive_exposure_weight = 1.0;
                    let h = mats.add(m);
                    mm.0 = h.clone();
                    commands.entity(d).try_insert(GlowClone { original, clone: h.clone() });
                    g.shown = -1.0;
                    h
                }
            };
            if (changed || g.shown < 0.0)
                && let Some(mut m) = mats.get_mut(&handle)
            {
                let c = g.color;
                m.emissive = LinearRgba::rgb(c[0] * v * gain, c[1] * v * gain, c[2] * v * gain);
            }
        }
        if changed || g.shown < 0.0 {
            g.shown = v;
        }
        if done {
            commands.entity(wand).try_remove::<WandGlow>();
        }
    }
}

// --- SkinFX -------------------------------------------------------------------------------------

/// HL SkinFX running on a body (`MultiFX2_SkinFx`): read by the renderer for HL's body material
/// effect; [`SkinFxRun::strength`] is the ASR envelope now.
#[derive(Component, Default, Clone, Debug)]
pub struct SkinFxActive {
    pub effects: Vec<SkinFxRun>,
}

#[derive(Clone, Debug)]
pub struct SkinFxRun {
    pub fx: SkinFxRef,
    pub t: f32,
    /// When the stage that started it ended (s into the effect): the release starts there.
    pub ended_at: Option<f32>,
    pub run: Option<Entity>,
    /// Where the stage played (world, m): HL's `ImpactPoint` / `ImpactPointAttached` (the hit
    /// point, held relative to the body by `skinfx`).
    pub impact: Option<Vec3>,
}

/// UE `UKismetMathLibrary::Ease` for HL's `SkinFXEnvelopeEase` (`EaseIn` / `EaseOut` /
/// `EaseInOut` with `BlendExp`; anything else linear).
pub fn ease(kind: &str, exp: f32, a: f32) -> f32 {
    let a = a.clamp(0.0, 1.0);
    let e = exp.max(1e-3);
    match kind {
        "EaseIn" => a.powf(e),
        "EaseOut" => 1.0 - (1.0 - a).powf(e),
        "EaseInOut" => {
            if a < 0.5 {
                0.5 * (2.0 * a).powf(e)
            } else {
                1.0 - 0.5 * (2.0 * (1.0 - a)).powf(e)
            }
        }
        _ => a,
    }
}

impl SkinFxRun {
    /// HL's ASR envelope: attack ramp, sustain (held while the stage lasts when `bSustainHold`),
    /// release ramp; `JumpToRelease` ends jump straight into the release.
    pub fn strength(&self) -> f32 {
        let f = &self.fx;
        let attack_end = f.attack.max(0.0);
        let release_from = match (f.sustain_hold, self.ended_at) {
            (true, None) => f32::INFINITY,
            (true, Some(e)) => e.max(attack_end),
            (false, Some(e)) if f.end_style == "JumpToRelease" => e.min(attack_end + f.sustain.max(0.0)),
            (false, _) => attack_end + f.sustain.max(0.0),
        };
        let t = self.t;
        if t < attack_end {
            return if attack_end > 0.0 { ease(&f.attack_ease.0, f.attack_ease.1, t / attack_end) } else { 1.0 };
        }
        if t < release_from {
            return 1.0;
        }
        let r = f.release.max(1e-3);
        1.0 - ease(&f.release_ease.0, f.release_ease.1, (t - release_from) / r)
    }

    /// HL's `SkinFX_EnvelopeAttackPhase`, `_SustainPhase`, `_ReleasePhase` (each 0 -> 1 over its
    /// part of the envelope, held at 1 once past it; release 0 until it starts).
    pub fn phases(&self) -> (f32, f32, f32) {
        let f = &self.fx;
        let attack_end = f.attack.max(0.0);
        let release_from = match (f.sustain_hold, self.ended_at) {
            (true, None) => f32::INFINITY,
            (true, Some(e)) => e.max(attack_end),
            (false, Some(e)) if f.end_style == "JumpToRelease" => e.min(attack_end + f.sustain.max(0.0)),
            (false, _) => attack_end + f.sustain.max(0.0),
        };
        let t = self.t;
        let attack = if attack_end > 0.0 { (t / attack_end).clamp(0.0, 1.0) } else { 1.0 };
        let sustain_len = (release_from - attack_end).max(0.0);
        let sustain = if t <= attack_end { 0.0 } else if sustain_len.is_finite() && sustain_len > 0.0 { ((t - attack_end) / sustain_len).clamp(0.0, 1.0) } else if sustain_len.is_finite() { 1.0 } else { 0.0 };
        let release = if t <= release_from { 0.0 } else { ((t - release_from) / f.release.max(1e-3)).clamp(0.0, 1.0) };
        (attack, sustain, release)
    }

    pub fn finished(&self) -> bool {
        self.t > 0.0 && self.strength() <= 0.0 && (self.ended_at.is_some() || !self.fx.sustain_hold)
    }
}

pub(super) fn skin_fx_tick(mut commands: Commands, time: Res<Time>, mut q: Query<(Entity, &mut SkinFxActive)>, runs: Query<&super::lifetime::StageRun>) {
    let dt = time.delta_secs();
    for (e, mut s) in &mut q {
        for r in &mut s.effects {
            r.t += dt;
            if r.ended_at.is_none() && r.run.is_none_or(|run| runs.get(run).map_or(true, |x| x.deactivated)) && (r.fx.sustain_hold || r.run.is_some()) {
                r.ended_at = Some(r.t);
            }
        }
        s.effects.retain(|r| !r.finished());
        if s.effects.is_empty() {
            commands.entity(e).try_remove::<SkinFxActive>();
        }
    }
}

// --- Arresto Momentum -------------------------------------------------------------------------

/// An arrested body's animation clock (HL `CharacterTimeDilation`), easing to and from it.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct ArrestoClock {
    pub on: bool,
    pub scale: f32,
}

impl ArrestoClock {
    /// One step: towards [`ARRESTO_DILATION`] over [`ARRESTO_SLOW_DOWN_S`] while on, back to 1
    /// over [`ARRESTO_SPEED_UP_S`] after.
    pub fn step(&mut self, dt: f32) {
        if self.on {
            self.scale = (self.scale - dt * (1.0 - ARRESTO_DILATION) / ARRESTO_SLOW_DOWN_S).max(ARRESTO_DILATION);
        } else {
            self.scale = (self.scale + dt * (1.0 - ARRESTO_DILATION) / ARRESTO_SPEED_UP_S).min(1.0);
        }
    }
}

fn arresto_dilation(
    mut commands: Commands,
    time: Res<Time>,
    mut edges: MessageReader<crate::net::status::StatusEdge>,
    mut clocks: Query<(Entity, &mut ArrestoClock)>,
    children: Query<&Children>,
    sms: Query<(), With<crate::anim::AnimSm>>,
) {
    for ev in edges.read() {
        if ev.status != Status::Arrested || !arresto_dilation_enabled() {
            continue;
        }
        match clocks.get_mut(ev.body) {
            Ok((_, mut c)) => c.on = ev.on,
            Err(_) if ev.on => {
                commands.entity(ev.body).try_insert(ArrestoClock { on: true, scale: 1.0 });
            }
            Err(_) => {}
        }
    }
    let dt = time.delta_secs();
    for (body, mut c) in &mut clocks {
        c.step(dt);
        let done = !c.on && c.scale >= 1.0;
        for e in std::iter::once(body).chain(children.iter_descendants(body)).filter(|e| sms.contains(*e)) {
            if done {
                commands.entity(e).try_remove::<crate::anim::AnimTimeScale>();
            } else {
                commands.entity(e).try_insert(crate::anim::AnimTimeScale(c.scale));
            }
        }
        if done {
            commands.entity(body).try_remove::<ArrestoClock>();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shake() -> CameraShake {
        // HL `BP_SpellImpact_CamShake`.
        CameraShake { class: "BP_SpellImpact_CamShake".into(), duration: 0.55, blend_in: 0.0, blend_out: 0.1, rot: [(0.2, 150.0), (0.2, 150.0), (0.07, 150.0)], ..Default::default() }
    }

    #[test]
    fn shakes_blend_out_and_end() {
        let s = shake();
        assert_eq!(shake_weight(&s, 0.0), 1.0);
        assert!((shake_weight(&s, 0.5) - 0.5).abs() < 1e-4);
        assert_eq!(shake_weight(&s, 0.6), 0.0);
        let mut c = CamShakes::default();
        c.start(&s, 1.0);
        c.start(&s, 1.0);
        assert_eq!(c.live.len(), 1, "single instance: a second start restarts it");
        let mut peak = 0.0f32;
        for _ in 0..30 {
            let (r, _) = c.step(1.0 / 60.0);
            peak = peak.max(r[0].abs());
        }
        assert!(peak > 0.05 && peak <= 0.2 + 1e-4, "{peak}");
        for _ in 0..30 {
            c.step(1.0 / 60.0);
        }
        assert!(c.live.is_empty());
        assert_eq!(shake_scale(true, 100.0), 1.0);
        assert_eq!(shake_scale(false, 2.0), 1.0);
        assert_eq!(shake_scale(false, 40.0), 0.0);
        assert!((shake_scale(false, 15.0) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn bones_pick_alternatives_then_slots() {
        let (a, b) = (Entity::from_bits(5), Entity::from_bits(6));
        let find = |n: &str| match n {
            "eye_l" => Some(a),
            "LeftLeg" => Some(b),
            _ => None,
        };
        let eyes = vec!["eye_left".to_string(), "eye_l".to_string()];
        assert_eq!(pick_bone(&eyes, find, 0), Some(a));
        assert_eq!(pick_bone(&eyes, find, 1), None);
        let limbs = vec!["RightForeArm".to_string(), "LeftLeg".to_string(), "eye_l".to_string()];
        assert_eq!(pick_bone(&limbs, find, 0), Some(b));
        assert_eq!(pick_bone(&limbs, find, 1), Some(a));
    }

    #[test]
    fn wand_glow_follows_hl_curves() {
        let prep = [
            MatParam::Color { name: "WandGlowColor".into(), rgba: [50.0, 32.5, 14.3, 1.0] },
            MatParam::Curve { name: "WandGlowScale".into(), keys: vec![(0.0, 0.0), (0.5, 1.0)] },
        ];
        let mut g = WandGlow::from_params(&prep).expect("glow");
        g.t = 0.25;
        assert!((g.value() - 0.5).abs() < 1e-5);
        g.t = 1.0;
        assert_eq!(g.value(), 1.0, "held lit");
        g.t = 0.5 + GLOW_HOLD_S + GLOW_FADE_S * 0.5;
        assert!((g.value() - 0.5).abs() < 1e-4);
        g.t = 0.5 + GLOW_HOLD_S + GLOW_FADE_S + 0.1;
        assert!(g.done());
        let end = [prep[0].clone(), MatParam::Curve { name: "WandGlowScale".into(), keys: vec![(0.0, 1.0), (1.0, 0.0)] }];
        let mut e = WandGlow::from_params(&end).unwrap();
        e.t = 0.75;
        assert!((e.value() - 0.25).abs() < 1e-5 && !e.done());
        e.t = 1.01;
        assert!(e.done());
        assert!(WandGlow::from_params(&prep[..1]).is_none(), "colour alone is not a glow");
    }

    #[test]
    fn skin_fx_envelopes() {
        // `BP_SkinFX_ForceSpell`: 0.18 s attack, no sustain, 0.69 s release.
        let force = SkinFxRef { class: "BP_SkinFX_ForceSpell".into(), attack: 0.18, sustain: 0.0, release: 0.69, ..Default::default() };
        let mut r = SkinFxRun { fx: force, t: 0.09, ended_at: None, run: None, impact: None };
        assert!((r.strength() - 0.5).abs() < 1e-3);
        r.t = 0.18 + 0.345;
        assert!((r.strength() - 0.5).abs() < 1e-3);
        r.t = 1.0;
        assert!(r.finished());
        // `BP_SkinFX_Imperio`: held while the status lasts, then a 5 s release.
        let imp = SkinFxRef { class: "BP_SkinFX_Imperio".into(), attack: 2.0, sustain: 0.0, release: 5.0, sustain_hold: true, end_style: "JumpToRelease".into(), ..Default::default() };
        let mut i = SkinFxRun { fx: imp, t: 10.0, ended_at: None, run: None, impact: None };
        assert_eq!(i.strength(), 1.0);
        assert!(!i.finished());
        i.ended_at = Some(10.0);
        i.t = 12.5;
        assert!((i.strength() - 0.5).abs() < 1e-4);
        i.t = 15.1;
        assert!(i.finished());
        // Phases: attack done, release halfway at 12.5 s.
        i.t = 12.5;
        let (a, _, r) = i.phases();
        assert_eq!(a, 1.0);
        assert!((r - 0.5).abs() < 1e-4);
        // HL's eases (`BP_SkinFX_ForceSpell` attack `EaseIn` 1.585).
        assert!((ease("EaseIn", 1.584999, 0.5) - 0.5f32.powf(1.584999)).abs() < 1e-6);
        assert!((ease("EaseOut", 2.0, 0.5) - 0.75).abs() < 1e-6);
        assert!((ease("EaseInOut", 2.0, 0.25) - 0.125).abs() < 1e-6);
        assert_eq!(ease("", 3.0, 0.3), 0.3);
    }

    #[test]
    fn arresto_clock_eases_to_hl_dilation_and_back() {
        let mut c = ArrestoClock { on: true, scale: 1.0 };
        c.step(ARRESTO_SLOW_DOWN_S / 2.0);
        assert!((c.scale - (1.0 - (1.0 - ARRESTO_DILATION) / 2.0)).abs() < 1e-4);
        c.step(5.0);
        assert_eq!(c.scale, ARRESTO_DILATION);
        c.on = false;
        c.step(ARRESTO_SPEED_UP_S);
        assert!((c.scale - 1.0).abs() < 1e-4);
    }

    /// The systems initialise in a world (B0001: overlapping queries).
    #[test]
    fn systems_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<Assets<Image>>().init_resource::<Assets<StandardMaterial>>();
        build(&mut app);
        app.update();
    }

    /// The glow value maps onto the ladder: 0 unlit, the curve's peak the top step.
    #[test]
    fn glow_levels_quantise() {
        assert_eq!(glow_level(0.0, 1.0), 0);
        assert_eq!(glow_level(1.0, 0.0), 0);
        assert_eq!(glow_level(f32::NAN, 1.0), 0);
        assert_eq!(glow_level(1.0, 1.0), GLOW_LEVELS);
        assert_eq!(glow_level(5.0, 1.0), GLOW_LEVELS, "past the peak clamps");
        assert_eq!(glow_level(0.5, 1.0), GLOW_LEVELS / 2);
        assert!(glow_level(0.01, 1.0) <= 1);
    }

    /// A ladder is built once per (material, colour, peak) and reused: repeated casts add no
    /// materials and modify none (perf38: the RC38 per-cast copies churned the bindless slabs).
    #[test]
    fn glow_palette_builds_once_and_reuses() {
        let mut mats = Assets::<StandardMaterial>::default();
        let mut images = Assets::<Image>::default();
        let mask = images.add(Image::default());
        let wand = mats.add(StandardMaterial::default());
        let mut p = GlowPalette::default();
        let color = [50.0, 32.5, 14.3, 1.0];
        let top = p.get(&mut mats, &wand, &mask, color, 1.0, GLOW_LEVELS).expect("ladder");
        let n = mats.len();
        assert_eq!(n, 1 + GLOW_LEVELS);
        for _ in 0..3 {
            for lvl in 1..=GLOW_LEVELS {
                p.get(&mut mats, &wand, &mask, color, 1.0, lvl).unwrap();
            }
        }
        assert_eq!(mats.len(), n, "no new materials on reuse");
        assert_eq!(p.get(&mut mats, &wand, &mask, color, 1.0, GLOW_LEVELS), Some(top.clone()));
        assert!(p.owns(&top) && !p.owns(&wand));
        // The top step is the old path's full glow; half way is half of it.
        let gain = crate::world::light_units::EXPOSURE_GAIN;
        let m = mats.get(&top).unwrap();
        assert!((m.emissive.red - color[0] * gain).abs() < 1e-3 && m.emissive_texture == Some(mask.clone()));
        let half = p.get(&mut mats, &wand, &mask, color, 1.0, GLOW_LEVELS / 2).unwrap();
        assert!((mats.get(&half).unwrap().emissive.red - color[0] * 0.5 * gain).abs() < 1e-3);
        // Another colour is another ladder; an unloaded original builds none.
        p.get(&mut mats, &wand, &mask, [1.0, 0.0, 0.0, 1.0], 1.0, 1).unwrap();
        assert_eq!(mats.len(), n + GLOW_LEVELS);
        assert!(p.get(&mut mats, &Handle::default(), &mask, color, 1.0, 1).is_none());
    }

    /// A glowing wand mesh swaps between palette handles and gets its own material back at the
    /// end, without any StandardMaterial being modified.
    #[test]
    fn palette_glow_swaps_handles_and_restores() {
        if !glow_palette_enabled() {
            return;
        }
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<Assets<Image>>().init_resource::<Assets<StandardMaterial>>().init_resource::<GlowPalette>().add_systems(Update, wand_glow);
        let mask = app.world_mut().resource_mut::<Assets<Image>>().add(Image::default());
        app.insert_resource(WandMask { handle: Some(mask), started: true });
        let own = app.world_mut().resource_mut::<Assets<StandardMaterial>>().add(StandardMaterial::default());
        let glow = WandGlow { color: [10.0, 5.0, 1.0, 1.0], keys: vec![(0.0, 0.0), (0.2, 1.0), (0.4, 0.0)], t: 0.0, shown: -1.0 };
        let wand = app.world_mut().spawn((Name::new("Wand"), glow)).id();
        let mesh = app.world_mut().spawn((Mesh3d(Handle::default()), MeshMaterial3d(own.clone()), ChildOf(wand))).id();
        let mut seen_glow = false;
        for _ in 0..1000 {
            app.update();
            let cur = app.world().get::<MeshMaterial3d<StandardMaterial>>(mesh).unwrap().0.clone();
            seen_glow |= cur != own;
            if app.world().get::<WandGlow>(wand).is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(seen_glow, "the wand glowed");
        assert!(app.world().get::<WandGlow>(wand).is_none(), "the glow ended");
        assert_eq!(app.world().get::<MeshMaterial3d<StandardMaterial>>(mesh).unwrap().0, own, "own material back");
        assert_eq!(app.world().resource::<Assets<StandardMaterial>>().len(), 1 + GLOW_LEVELS);
    }
}
