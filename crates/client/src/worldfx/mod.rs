//! Spell ↔ world interactions, client side (docs/design/spell-world-interactions.md). The server
//! decides everything (`server::worldfx`); this module only draws its replicated state:
//!
//! - [`WorldReact`] on a server entity, matched to our own objects-layer object by its stable id
//!   (`Level:Actor`, the same key doors use): the frost overlay (HL's `BP_SkinFX_DeepFreeze`
//!   envelope over HL's ice textures), the burn front (HL's `MaterialPropertyData` burn rate / ring
//!   width / char %, glowing with `VFX_T_Burnt_E`), and the object disappearing when it is burnt
//!   away, broken, shattered or exploded — always evaluated at the server tick being drawn
//!   ([`RenderTick`]), so a late joiner sees the same frame of the same thaw as everyone else.
//! - HL's own effects and sounds at the edges: the object's `FireFX2` (looping while it burns) and
//!   `DeathFX2` (when it goes) Niagara systems through `spellvfx::play_system`, and their Wwise
//!   events. Edges older than [`FX_WINDOW_SECS`] (a late join, an object streaming in) are drawn
//!   in their current state without replaying the effect.
//! - Gone objects' level colliders are disabled exactly as the server disables them.
//! - [`WorldPatch`]es (ground frost / scorch) become a quad with the same material on the
//!   replicated entity itself.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;

use avian3d::prelude::ColliderDisabled;
use bevy::{
    asset::uuid_handle,
    camera::primitives::Aabb,
    light::NotShadowCaster,
    pbr::{ExtendedMaterial, MaterialExtension},
    prelude::*,
    render::render_resource::{AsBindGroup, ShaderType},
    shader::ShaderRef,
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
};
use lightyear::prelude::client::Remote;
use shared::{
    movement::TICK_HZ,
    net::WorldObjectId,
    worldfx::*,
};

pub mod wobble;

use crate::{
    net::RenderTick,
    objects::{ObjectOwned, WorldObject},
    sfx::{SfxEvent, SfxTarget},
    world::LevelCollider,
};

/// Edges (ignite, break, ...) older than this when we first see them play no effect.
const FX_WINDOW_SECS: f32 = 3.0;
/// HL's textures for the overlay (tri-planar, metres → uv scale in the material).
const ICE_TEX: &str = "/Game/VFX/Textures/VFX_T_IceB_D";
const ICE_MASK_TEX: &str = "/Game/VFX/Textures/VFX_T_IceB_mask_D";
const BURNT_TEX: &str = "/Game/VFX/Textures/VFX_T_Burnt_E";
/// HL fire systems for a burning object's flames, laid over its bounds as the burn front
/// spreads. The objects' own `FireFX2` is mostly a legacy Cascade system (`VFX_P_Flames` on wood)
/// the spell library can't run, the vine fire's flame emitters sample the vine mesh (only its
/// sparks and ash run), and Incendio's `TargetAttached` fire samples the burning character's
/// skeletal mesh (skipped by our Niagara runtime: nothing to sample), so a world-placed HL fire
/// stands in. Their runnable-emitter counts are logged once the library is ready.
const FIRE_CANDIDATES: [&str; 5] = [
    "/Game/VFX/Niagara/FireProp/VFX_NS_FireProp_Flames",
    "/Game/VFX/Niagara/Basic/Fire/VFX_NS_Fire_Debris_Med",
    "/Game/VFX/Niagara/Basic/Fire/VFX_NS_Fire_Brazier_Med",
    "/Game/VFX/Social/Bandit_Camp/CampFire/VFX_NS_CampFire",
    "/Game/VFX/Particles/Magic/Incendio/Target_Attached/VFX_NS_Incendio_TargetAttached",
];

/// The flames put on a burning object: HL's prop fire by default; `OPENHL_WORLDFX_FIRE=<name
/// substring>` picks another candidate (dev knob, for comparing them on screen).
fn fire_system() -> &'static str {
    static PICK: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    PICK.get_or_init(|| {
        let want = std::env::var("OPENHL_WORLDFX_FIRE").unwrap_or_default().to_ascii_lowercase();
        FIRE_CANDIDATES.iter().copied().find(|c| !want.is_empty() && c.to_ascii_lowercase().contains(&want)).unwrap_or(FIRE_CANDIDATES[0])
    })
}
/// `VFX_NS_FireProp_Flames` samples the scene (depth, GBuffer normal, custom stencil) to put its
/// flames on the burning object's own pixels. Its scene reads used to see a flat surface through
/// the fire point, so a crate's flames filled a large flat camera-facing sheet in front of it
/// (RC52 gate, Incendio). Now they see the object's bounds box ([`crate::spellvfx::ObjectSurface`]).
/// `OPENHL_WORLDFX_FIRE_SURFACE=0`: the flat surface, as before.
fn fire_surface_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_WORLDFX_FIRE_SURFACE").is_ok_and(|v| v.trim() == "0"))
}

/// Emissive scale for embers (Bevy emissive is in nits against our physical exposure; tuned live).
const EMBER_NITS: f32 = 1200.0;

const SHADER: Handle<Shader> = uuid_handle!("7b1e4c2a-93d5-4f61-a0c8-5e2d9f3b7a14");

pub type WorldFxMaterial = ExtendedMaterial<StandardMaterial, WorldFxExt>;

#[derive(Clone, Copy, Debug, Default, ShaderType)]
pub struct WorldFxParams {
    pub a: Vec4,
    pub b: Vec4,
    pub c: Vec4,
    pub d: Vec4,
    /// HL's DeepFreeze layer on a frozen prop ([`hl_ice_enabled`], stream C 2026-10-19):
    /// xyz `ImpactPointAttached` (world m; far away when unknown), w `Erosion Alpha (S)` x Alpha
    /// (< 0: the pre-2026-10-19 rime overlay).
    pub e: Vec4,
    /// x `Iciness_Sharpen`, y caustic emissive (`Caustics_EmStrength` x `_EmScale` x the display
    /// gain x the live adaptation), z `Alpha` (the envelope), w `ImpactRadius` cm.
    pub f: Vec4,
}

/// Not bindless: only the handful of objects frozen / burning / marked right now use it.
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub struct WorldFxExt {
    #[uniform(100)]
    pub params: WorldFxParams,
    #[texture(101)]
    #[sampler(102)]
    pub ice: Option<Handle<Image>>,
    #[texture(103)]
    #[sampler(104)]
    pub mask: Option<Handle<Image>>,
    #[texture(105)]
    #[sampler(106)]
    pub burnt: Option<Handle<Image>>,
    /// HL's DeepFreeze textures (`VFX_T_Ice_D`, `_R`, `_N`, `VFX_T_SwirlNoise_05_Chroma_D`), the
    /// SkinFX layer's own decode (`spellvfx::skinfx::SkinFxTextures`).
    #[texture(107)]
    #[sampler(108)]
    pub ice_d: Option<Handle<Image>>,
    #[texture(109)]
    #[sampler(110)]
    pub ice_r: Option<Handle<Image>>,
    #[texture(111)]
    #[sampler(112)]
    pub ice_n: Option<Handle<Image>>,
    #[texture(113)]
    #[sampler(114)]
    pub caus: Option<Handle<Image>>,
}

impl WorldFxExt {
    fn new(params: WorldFxParams, tex: &FxTextures, deep: &[Option<Handle<Image>>; 4]) -> Self {
        WorldFxExt {
            params,
            ice: tex.ice.clone(),
            mask: tex.mask.clone(),
            burnt: tex.burnt.clone(),
            ice_d: deep[0].clone(),
            ice_r: deep[1].clone(),
            ice_n: deep[2].clone(),
            caus: deep[3].clone(),
        }
    }

    fn set_deep(&mut self, deep: &[Option<Handle<Image>>; 4]) {
        if self.ice_d != deep[0] || self.ice_r != deep[1] || self.ice_n != deep[2] || self.caus != deep[3] {
            [self.ice_d, self.ice_r, self.ice_n, self.caus] = deep.clone();
        }
    }
}

/// Frozen props in HL take the `VFX_MF_SkinFX_DeepFreeze` layer of their own master
/// (`VFX_MF_SkinFX_Object_Include`; `BP_SkinFX_DeepFreeze`'s sub-type `Deepfreeze`), not a
/// Niagara effect and not a separate shell: HL's ice albedo / roughness / normal eroded in from
/// `VFX_T_Ice_R`, the rest tinted `TintMinIce`, panning caustics in emissive. The shell here runs
/// that graph (the same port as the body layer, `appearance/avatar.wgsl::sfx_deepfreeze`) over the
/// prop, plus a multiply shell for the tint (a shell can't reach the prop's own base colour).
/// `OPENHL_WORLDFX_HL_ICE=0`: the pre-2026-10-19 rime overlay on `VFX_T_IceB_D` / `_mask_D`.
pub fn hl_ice_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_WORLDFX_HL_ICE").is_ok_and(|v| v.trim() == "0"))
}

/// `Caustics_EmStrength` on a frozen prop: the Glacius `Frozen` bundle's 150 (as on bodies; HL's
/// object freeze runs the same `BP_SkinFX_DeepFreeze`).
pub const PROP_ICE_CAUSTICS: f32 = 150.0;

/// The DeepFreeze inputs for a frozen prop at envelope `alpha` (graph defaults, see
/// `spellvfx::skinfx::pack`'s Deepfreeze arm): `impact` where the Glacius bolt struck it, if known.
pub fn ice_params(alpha: f32, impact: Option<Vec3>, gain: f32) -> (Vec4, Vec4) {
    let alpha = alpha.clamp(0.0, 1.0);
    let at = impact.unwrap_or(Vec3::splat(1.0e6));
    let e = at.extend(0.721_428 * alpha);
    let f = Vec4::new(0.331_745, PROP_ICE_CAUSTICS * crate::spellvfx::skinfx::ice_caustic_scale() * gain, alpha, 100.0);
    (e, f)
}

impl MaterialExtension for WorldFxExt {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
}

/// On an objects-layer root of a reactive family (inserted by `objects::spawn_object`): HL's
/// rules for it and the tier colliders it keeps (`keep_collider` parts' `level_t`).
#[derive(Component, Clone)]
pub struct ReactObject {
    pub def: ReactDef,
    pub colliders: Vec<Transform>,
    /// Puddles: the water plane (world); the tier draws the water, we lay the ice over it.
    pub surface: Option<Transform>,
}

/// World bounds of a reactive prop (kept by [`drive_visuals`] once its meshes load): what
/// `net::combat` tests a bolt's impact against to play HL's actor stages on the prop.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct ReactBounds(pub Vec3, pub Vec3);

/// A spell bolt struck a reactive prop (written by `net::combat` with the prop's `HitActorFX2`):
/// HL's lasting stages on it ([`prop_stage`]) and the spell a break is blamed on.
#[derive(Message, Clone, Copy, Debug)]
pub struct PropSpellHit {
    pub root: Entity,
    pub spell: shared::combat::Spell,
    /// Where the bolt struck (world).
    pub pos: Vec3,
}

/// The last spell that struck a prop and when (render tick): a break soon after plays that
/// spell's `DestroyedPieceFX2` (Stupefy's chunk debris, Confringo's burning chunks).
#[derive(Component, Clone, Copy, Debug)]
struct LastSpellHit {
    spell: shared::combat::Spell,
    at: f32,
    /// Where it struck (world): a Glacius hit's `ImpactPointAttached`.
    pos: Vec3,
}

/// HL's stage that stays on a prop a spell moved, and for how long at most (s): Levioso's
/// `LeviosoFX2` status (the float aura `LeviosoTarget`, `AttachToTarget` with its `Poof` end,
/// the ground beam, Cascade `P_Levioso_Float`) for HL's 60 s object hold; Accio's / Depulso's /
/// Flipendo's `AffectTargetFX2` while it flies (Flipendo's is `FXFilter_IsCharacter`, so HL
/// draws nothing on a prop: the filter decides, as in HL). Each ends with the motion it shows
/// ([`prop_statuses`]). Others leave nothing on a prop.
pub fn prop_stage(spell: shared::combat::Spell) -> Option<(crate::spellvfx::Stage, f32)> {
    use crate::spellvfx::Stage;
    use shared::combat::Spell;
    Some(match spell {
        Spell::Levioso => (Stage::Status, LIFT_SECS),
        Spell::Accio | Spell::Depulso | Spell::Flipendo => (Stage::AffectTarget, PROP_MOVE_STATUS_S),
        _ => return None,
    })
}

/// A prop's in-flight stage is cut here at the latest (s); it normally ends when the throw lands.
const PROP_MOVE_STATUS_S: f32 = 3.0;
/// A prop status started by a hit waits this long (s) for the server's state to show the motion
/// before an absent one ends it (own casts play their hit a round trip before the state arrives).
const PROP_STATUS_GRACE_S: f32 = 1.2;
/// A break this soon (s) after a spell struck the prop plays that spell's `DestroyedPieceFX2`.
const DESTROYED_BY_S: f32 = 3.0;

/// `OPENHL_WORLDFX_PROP_STAGES=0`: no HL status / AffectTarget stages on props (only the
/// displacement, as before 2026-10-19).
fn prop_stages_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_WORLDFX_PROP_STAGES").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_WORLDFX_PROP_LATE_STATUS=0`: a prop already floating when this client first sees it gets
/// no Levioso stage (before 2026-10-28; only a hit seen here started one).
fn prop_late_status_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_WORLDFX_PROP_LATE_STATUS").is_ok_and(|v| v.trim() == "0"))
}

/// What HL's attached / mesh-sampling emitters see of a prop with world bounds `lo..hi` played at
/// `centre`: a lattice over its bounds, its extents (`User.TargetSizeWS`), its half height.
pub fn object_body(lo: Vec3, hi: Vec3, centre: Vec3) -> crate::spellvfx::ObjectBody {
    let size = (hi - lo).max(Vec3::splat(0.05));
    crate::spellvfx::ObjectBody { points: body_points(lo, hi, centre), scale: 1.0, half_height: size.y * 0.5, extent_cm: crate::spellvfx::to_ue(size) }
}

/// A prop stage that ends with the motion it shows.
#[derive(Clone, Copy, Debug)]
struct PropStatus {
    root: Entity,
    spell: shared::combat::Spell,
    /// Render tick it started at.
    since: f32,
    /// The motion was seen (lifted / moving) at least once.
    seen: bool,
}

/// [`PropSpellHit`] → HL's stage on the prop (refreshed, not doubled, by a second hit), ended by
/// `SpellStatusFx { on: false }` when its motion ends: the float drops (Depulso / Descendo /
/// Flipendo knocked it, its 60 s ran out, a fourth lift took its place) or the throw lands.
fn prop_statuses(
    mut commands: Commands,
    render_tick: Res<RenderTick>,
    lib: Res<crate::spellvfx::Library>,
    mut hits: MessageReader<PropSpellHit>,
    objects: Query<(Entity, &ReactObject, Option<&ReactView>, &GlobalTransform)>,
    mut runs: Query<&mut crate::spellvfx::lifetime::StageRun>,
    mut status_out: MessageWriter<crate::spellvfx::SpellStatusFx>,
    mut sfx: MessageWriter<SfxEvent>,
    mut live: Local<Vec<PropStatus>>,
) {
    let t = render_tick.0;
    let hz = TICK_HZ as f32;
    for h in hits.read() {
        commands.entity(h.root).try_insert(LastSpellHit { spell: h.spell, at: t, pos: h.pos });
        let Some((stage, secs)) = prop_stage(h.spell).filter(|_| prop_stages_enabled() && lib.ready()) else { continue };
        let Ok((_, ro, view, gt)) = objects.get(h.root) else { continue };
        // HL `bOnlyAffectsMovable` / `bCanBecomeMovable`: fixed objects don't float or fly.
        if !ro.def.movable || view.is_some_and(|v| v.state.gone(t.max(0.0) as u32)) {
            continue;
        }
        let key = crate::spellvfx::spell_key(h.spell);
        if let Some(mut r) = runs.iter_mut().find(|r| r.anchor == Some(h.root) && r.key == key && r.stage == stage && r.status && !r.deactivated) {
            r.deactivate_at = Some(r.age + secs);
        } else {
            let (lo, hi) = view.and_then(|v| v.bounds).unwrap_or((gt.translation() - Vec3::splat(0.4), gt.translation() + Vec3::splat(0.4)));
            let centre = (lo + hi) * 0.5;
            let played = crate::spellvfx::play_on_object(&mut commands, &lib, h.spell, stage, centre, Vec3::Y, h.root, object_body(lo, hi, centre), Some(secs), Some(&mut sfx));
            info!("worldfx: HL {key} {stage:?} on prop {:?}: {} effects", h.root, played.effects.len());
        }
        live.retain(|p| !(p.root == h.root && p.spell == h.spell));
        live.push(PropStatus { root: h.root, spell: h.spell, since: t, seen: false });
    }
    // Multiplayer parity: a prop already floating when we first see it (we joined, or it streamed
    // in, after the Levioso hit; or our impact test missed it) gets HL's float stage at its phase,
    // as the caster's client shows it. `OPENHL_WORLDFX_PROP_LATE_STATUS=0`: only hits start it.
    if prop_stages_enabled() && prop_late_status_enabled() && lib.ready() {
        let tick = t.max(0.0) as u32;
        for (root, ro, view, _) in &objects {
            let Some(v) = view.filter(|v| ro.def.movable && v.state.lifted(tick)) else { continue };
            if live.iter().any(|p| p.root == root && p.spell == shared::combat::Spell::Levioso) {
                continue;
            }
            let Some((lo, hi)) = v.bounds else { continue };
            let centre = (lo + hi) * 0.5;
            let left = v.state.lift_until.saturating_sub(tick) as f32 / hz;
            let elapsed = tick.saturating_sub(v.state.lift_since) as f32 / hz;
            let seed = crate::spellvfx::event_seed(root.to_bits(), v.state.lift_since, 0x4C49_4654);
            let _scope = crate::spellvfx::scope(Some(seed), elapsed, Some(t));
            let played = crate::spellvfx::play_on_object(&mut commands, &lib, shared::combat::Spell::Levioso, crate::spellvfx::Stage::Status, centre, Vec3::Y, root, object_body(lo, hi, centre), Some(left.min(LIFT_SECS)), Some(&mut sfx));
            info!("worldfx: HL Levioso float on prop {root:?} already lifted {elapsed:.1} s: {} effects", played.effects.len());
            live.push(PropStatus { root, spell: shared::combat::Spell::Levioso, since: t, seen: true });
        }
    }
    // Ends: when the motion the stage shows is over (after it was seen, or never came).
    live.retain_mut(|p| {
        // A prop that streamed out takes its effects with it (their anchor is gone).
        let Ok((_, _, view, _)) = objects.get(p.root) else {
            return false;
        };
        let tick = t.max(0.0) as u32;
        let moving = view.is_some_and(|v| if p.spell == shared::combat::Spell::Levioso { v.state.lifted(tick) } else { v.state.moving(tick) });
        p.seen |= moving;
        let over = if p.seen { !moving } else { t - p.since > PROP_STATUS_GRACE_S * hz };
        if over {
            status_out.write(crate::spellvfx::SpellStatusFx::stop(p.root, p.spell));
        }
        !over
    });
}

/// Reactive props measured per frame at most (their meshes stream in; a prop is measured once,
/// then `drive_visuals` keeps a moved one's bounds current).
const BOUNDS_PER_FRAME: usize = 96;

/// [`ReactBounds`] on reactive props the server has not touched yet (no [`ReactView`]).
fn measure_bounds(mut commands: Commands, objects: Query<(Entity, &ReactObject), Without<ReactBounds>>, children: Query<&Children>, meshes: MeshQuery, mut cursor: Local<usize>) {
    let n = objects.iter().len();
    if n == 0 {
        return;
    }
    let start = *cursor % n;
    // Puddles are water, not an actor a bolt hits (their impact stays a terrain one).
    for (e, _) in objects.iter().skip(start).chain(objects.iter().take(start)).take(BOUNDS_PER_FRAME).filter(|(_, ro)| ro.surface.is_none()) {
        if let Some((lo, hi)) = bounds_of(&mesh_entities_of(e, &children, &meshes), &meshes) {
            commands.entity(e).try_insert(ReactBounds(lo, hi));
        }
    }
    *cursor = start + BOUNDS_PER_FRAME;
}

/// Our view of the server's state for one object.
#[derive(Component, Default)]
struct ReactView {
    state: WorldReact,
    shells: Vec<Entity>,
    material: Option<Handle<WorldFxMaterial>>,
    fire: Vec<Entity>,
    /// Flame points the burn front hasn't reached yet.
    unlit: Vec<FirePoint>,
    /// Where the level placed the object (spell moves are offsets from it).
    home: Option<Transform>,
    /// The break / burn-away FX already played for this `gone_since`.
    death_done: u32,
    /// Puddles: the ice sheet over the water plane while frozen.
    ice: Option<(Entity, Handle<WorldFxMaterial>)>,
    /// HL ice ([`hl_ice_enabled`]): the multiply shells carrying `TintMinIce`, and their material.
    tint_shells: Vec<Entity>,
    tint: Option<Handle<WorldFxMaterial>>,
    hidden: bool,
    colliders_off: bool,
    /// World bounds (from the drawn meshes, once loaded).
    bounds: Option<(Vec3, Vec3)>,
}

#[derive(Component)]
struct Shell;

#[derive(Resource, Default)]
struct FxTextures {
    task: Option<Task<Vec<(String, crate::ui_theme::TexData)>>>,
    ice: Option<Handle<Image>>,
    mask: Option<Handle<Image>>,
    burnt: Option<Handle<Image>>,
    started: bool,
}

/// Wwise events resolved from their package paths (bank, short id), cached.
#[derive(Resource, Default)]
pub(crate) struct EventCache(HashMap<String, Option<(&'static str, u32)>>);

#[derive(Resource, Default)]
struct Stats {
    states: u32,
    fx_played: u32,
    sfx_played: u32,
    shells: u32,
    patches: u32,
    colliders: u32,
    logged: f32,
}

/// Logs every replicated object state / ground mark this client receives (headless bots too:
/// how a test shows a second client and a late joiner see exactly what the first one did).
pub struct WorldFxNetLogPlugin;

impl Plugin for WorldFxNetLogPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, log_replicated);
    }
}

fn log_replicated(timeline: Res<lightyear::prelude::LocalTimeline>, states: Query<(&WorldObjectId, &WorldReact), (With<Remote>, Changed<WorldReact>)>, patches: Query<&WorldPatch, (With<Remote>, Added<WorldPatch>)>) {
    let now = timeline.tick().0;
    for (id, r) in &states {
        let age = |t: u32| if t == 0 { "-".to_owned() } else { format!("{:+.1}s", (t as f32 - now as f32) / TICK_HZ as f32) };
        info!(
            "worldfx: replicated {} rev {}: frozen {} (since {}, until {}), burning {} (since {}, charred {}), fuse {}, gone {} {:?} (since {}, respawn {})",
            id.0,
            r.revision,
            r.frozen(now),
            age(r.frozen_since),
            age(r.frozen_until),
            r.burning(now),
            age(r.burn_since),
            age(r.charred_at),
            age(r.fuse_until),
            r.gone(now),
            r.cause,
            age(r.gone_since),
            age(r.respawn_at)
        );
    }
    for p in &patches {
        info!("worldfx: replicated {:?} mark at ({:.1}, {:.1}, {:.1}), {:.1}s old", p.kind, p.pos.x, p.pos.y, p.pos.z, (now as f32 - p.since as f32) / TICK_HZ as f32);
    }
}

pub struct WorldFxPlugin;

impl Plugin for WorldFxPlugin {
    fn build(&self, app: &mut App) {
        if let Err(e) = app.world_mut().resource_mut::<Assets<Shader>>().insert(&SHADER, Shader::from_wgsl(include_str!("worldfx.wgsl"), "openhl/worldfx/worldfx.wgsl")) {
            error!("worldfx: could not register the shader: {e}");
        }
        // HL's break / burn effects load with the spell library (spellvfx's background task).
        let _ = crate::spellvfx::EXTRA_SYSTEMS.set(|p| {
            let mut v = hlassets::export::objects::react_fx_systems(p);
            v.extend(FIRE_CANDIDATES.iter().map(|s| (*s).to_owned()));
            v.extend(crate::utility::FX_SYSTEMS.iter().map(|s| (*s).to_owned()));
            // HL's attack indicators over attackers (`hlui::combat`, authenticity pass).
            v.extend(crate::hlui::combat::FX_SYSTEMS.iter().map(|s| (*s).to_owned()));
            // Enemy AI: apparate, goblin buff, acromantula summon, egg-sac hatch (`net::creature_fx`).
            v.extend(crate::net::creature_fx::FX_SYSTEMS.iter().map(|s| (*s).to_owned()));
            v.extend(crate::net::combat::SHIELD_FX.iter().map(|(_, s)| (*s).to_owned()));
            // G02: the coloured shields' activate / bounce / break bursts (deduped below).
            for (_, moments) in crate::net::combat::SHIELD_EVENT_FX {
                for s in moments {
                    if !v.iter().any(|x| x == s) {
                        v.push((*s).to_owned());
                    }
                }
            }
            v.push(crate::water::SWIM_SPLASH.to_owned());
            // World-event vignettes' Niagara (solved SceneRig timelines).
            v.extend(crate::net::vignette::fx_systems());
            v.extend([crate::dungeons::markers::BEACON_ENTRANCE, crate::dungeons::markers::BEACON_EXIT].map(str::to_owned));
            v.extend([crate::weather::HL_RAIN, crate::weather::HL_RAIN_MASTER, crate::weather::HL_SNOW, crate::weather::HL_SNOW_COVERAGE, crate::weather::HL_LIGHTNING].map(str::to_owned));
            // Ambient life's looping world effects (docs/design/ambient-life.md; minimal hook).
            v.extend(crate::objects::ambient_fx::AMBIENT_SYSTEMS.iter().map(|(_, p)| (*p).to_owned()));
            // rc93: HL's placed fires (objects layer: torches, braziers, fireplaces, Floo bowls).
            v.extend(crate::objects::ambient_fx::fire_systems().map(|(_, p)| p.to_owned()));
            // Flying Keys (HL COM_19): the key's sparkle trail / bursts and its splat (minimal hook).
            v.extend(crate::flykeys::FX_SYSTEMS.iter().map(|s| (*s).to_owned()));
            info!("worldfx: {} HL break/burn Niagara systems for the spell library", v.len());
            v
        });
        app.add_plugins((MaterialPlugin::<WorldFxMaterial>::default(), WorldFxNetLogPlugin, wobble::WobblePlugin))
            .init_resource::<FxTextures>()
            .init_resource::<EventCache>()
            .init_resource::<Stats>()
            .add_message::<PropSpellHit>()
            .add_message::<crate::spellvfx::SpellStatusFx>()
            .add_systems(Update, (load_textures, apply_server_state, drive_visuals, death_fx, measure_bounds, prop_statuses, sync_colliders, drive_patches, log_stats).chain().in_set(crate::net::NetSet))
            .add_systems(Update, fly_chunks.after(death_fx));
    }
}

fn load_textures(mut tex: ResMut<FxTextures>, mut images: ResMut<Assets<Image>>) {
    if !tex.started {
        tex.started = true;
        tex.task = Some(AsyncComputeTaskPool::get().spawn(async move {
            let Ok(p) = crate::world::direct::shared_provider() else { return vec![] };
            [ICE_TEX, ICE_MASK_TEX, BURNT_TEX]
                .iter()
                .filter_map(|path| match crate::ui_theme::load_tex(&p, path, 512) {
                    Ok(t) => Some((path.to_string(), t)),
                    Err(e) => {
                        warn!("worldfx: texture {path}: {e:#}");
                        None
                    }
                })
                .collect()
        }));
    }
    let Some(task) = tex.task.as_mut() else { return };
    let Some(done) = block_on(future::poll_once(task)) else { return };
    tex.task = None;
    for (path, t) in done {
        let mut img = t.into_image();
        img.sampler = bevy::image::ImageSampler::Descriptor(bevy::image::ImageSamplerDescriptor {
            address_mode_u: bevy::image::ImageAddressMode::Repeat,
            address_mode_v: bevy::image::ImageAddressMode::Repeat,
            mag_filter: bevy::image::ImageFilterMode::Linear,
            min_filter: bevy::image::ImageFilterMode::Linear,
            mipmap_filter: bevy::image::ImageFilterMode::Linear,
            ..default()
        });
        let h = images.add(img);
        match path.as_str() {
            ICE_TEX => tex.ice = Some(h),
            ICE_MASK_TEX => tex.mask = Some(h),
            _ => tex.burnt = Some(h),
        }
    }
    info!("worldfx: HL overlay textures ready (ice {}, mask {}, burnt {})", tex.ice.is_some(), tex.mask.is_some(), tex.burnt.is_some());
}

fn resolve_event(cache: &mut EventCache, path: &str) -> Option<(&'static str, u32)> {
    *cache.0.entry(path.to_owned()).or_insert_with(|| {
        let p = crate::world::direct::shared_provider().ok()?;
        let ev = hlassets::niagara::spells::resolve_event(&p, path)?;
        Some((Box::leak(ev.bank.into_boxed_str()) as &'static str, ev.id))
    })
}

/// One HL Wwise event (by package path) at `pos`, through the event cache (other modules'
/// world sounds: `crate::utility`).
pub(crate) fn play_hl_event(cache: &mut EventCache, sfx: &mut MessageWriter<SfxEvent>, path: &str, pos: Vec3) -> bool {
    match resolve_event(cache, path) {
        Some((bank, id)) => {
            sfx.write(SfxEvent::at(bank, SfxTarget::Id(id), pos));
            true
        }
        None => false,
    }
}

fn play_sounds(cache: &mut EventCache, stats: &mut Stats, sfx: &mut MessageWriter<SfxEvent>, paths: &[String], pos: Vec3) {
    for p in paths {
        if let Some((bank, id)) = resolve_event(cache, p) {
            sfx.write(SfxEvent::at(bank, SfxTarget::Id(id), pos));
            stats.sfx_played += 1;
            info!("worldfx: sound {} (bank {bank}, event {id})", p.rsplit('/').next().unwrap_or(p));
        }
    }
}

/// Server state → our objects, plus HL's effects / sounds on fresh edges.
fn apply_server_state(
    mut commands: Commands,
    render_tick: Res<RenderTick>,
    server: Query<(&WorldObjectId, &WorldReact), (With<Remote>, Changed<WorldReact>)>,
    all_server: Query<(&WorldObjectId, &WorldReact), With<Remote>>,
    new_objects: Query<(), Added<ReactObject>>,
    mut objects: Query<(Entity, &WorldObject, &ReactObject, &GlobalTransform, Option<&mut ReactView>)>,
    mut cache: ResMut<EventCache>,
    mut stats: ResMut<Stats>,
    mut sfx: MessageWriter<SfxEvent>,
    mut index: Local<HashMap<String, Entity>>,
    children: Query<&Children>,
    meshes: MeshQuery,
) {
    let t = render_tick.0;
    // Objects streaming in pick up any state the server already holds for them.
    let rebuild = !new_objects.is_empty();
    if rebuild || index.len() != objects.iter().len() {
        index.clear();
        for (e, o, ..) in &objects {
            index.insert(o.id.clone(), e);
        }
    }
    let changed: Vec<(String, WorldReact)> = if rebuild {
        all_server.iter().map(|(id, r)| (id.0.clone(), r.clone())).collect()
    } else {
        server.iter().map(|(id, r)| (id.0.clone(), r.clone())).collect()
    };
    let hz = TICK_HZ as f32;
    for (id, new) in changed {
        let Some(&e) = index.get(&id) else { continue };
        let Ok((e, obj, ro, gt, view)) = objects.get_mut(e) else { continue };
        let fresh = |tick: u32| tick != 0 && (t - tick as f32) < FX_WINDOW_SECS * hz;
        let (old, first) = match &view {
            Some(v) => (v.state.clone(), false),
            None => (WorldReact::default(), true),
        };
        if !first && old == new {
            continue;
        }
        stats.states += 1;
        info!(
            "worldfx: {} ({}) state rev {} — frozen {}, burning {}, gone {} ({:?}) at render tick {t:.0}",
            obj.id,
            obj.family,
            new.revision,
            new.frozen(t as u32),
            new.burning(t as u32),
            new.gone(t as u32),
            new.cause
        );
        // Ignited: the object's own fire + its fire sounds (the flames follow anchors at the
        // object's centre and top, so they move with it and live as long as it burns).
        if new.burn_since != old.burn_since && fresh(new.burn_since) {
            // The first state an object gets can be this ignition (no view yet): measure it now.
            let (lo, hi) = view
                .as_ref()
                .and_then(|v| v.bounds)
                .or_else(|| bounds_of(&mesh_entities_of(e, &children, &meshes), &meshes))
                .unwrap_or((gt.translation() - Vec3::splat(0.4), gt.translation() + Vec3::splat(0.4)));
            let inv = gt.affine().inverse();
            let points = fire_points(lo, hi, new.burn_from);
            let fire = points.into_iter().map(|(p, dist, scale)| FirePoint { local: inv.transform_point3(p), dist, scale }).collect();
            commands.entity(e).try_insert(PendingFire(fire));
            play_sounds(&mut cache, &mut stats, &mut sfx, &ro.def.fire_sfx, new.burn_from);
        }
        match view {
            Some(mut v) => v.state = new,
            None => {
                commands.entity(e).try_insert(ReactView { state: new, ..default() });
            }
        }
    }
}

type MeshQuery<'w, 's> = Query<'w, 's, (&'static Mesh3d, &'static GlobalTransform, Option<&'static Aabb>), (Without<Shell>, Without<crate::spellvfx::Effect>)>;

/// The object's drawn mesh entities (its parts' glb primitives).
fn mesh_entities_of(root: Entity, children: &Query<&Children>, meshes: &MeshQuery) -> Vec<Entity> {
    let mut out = vec![];
    let mut stack = vec![root];
    while let Some(e) = stack.pop() {
        if let Ok(c) = children.get(e) {
            stack.extend(c.iter());
        }
        if e != root && meshes.contains(e) {
            out.push(e);
        }
    }
    out
}

/// World bounds of those meshes (`None` until any is loaded).
fn bounds_of(mesh_entities: &[Entity], meshes: &MeshQuery) -> Option<(Vec3, Vec3)> {
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for &m in mesh_entities {
        let Ok((_, gt, aabb)) = meshes.get(m) else { continue };
        let (c, h) = aabb.map_or((Vec3::ZERO, Vec3::splat(0.3)), |a| (Vec3::from(a.center), Vec3::from(a.half_extents)));
        for i in 0..8 {
            let corner = c + Vec3::new(if i & 1 == 0 { -h.x } else { h.x }, if i & 2 == 0 { -h.y } else { h.y }, if i & 4 == 0 { -h.z } else { h.z });
            let w = gt.transform_point(corner);
            lo = lo.min(w);
            hi = hi.max(w);
        }
    }
    (lo.x <= hi.x).then_some((lo, hi))
}

/// Where flames go on a burning object (root-local), lit when the burn front reaches `dist` (m
/// from where it caught), at owner `scale`.
#[derive(Clone, Copy, Debug)]
struct FirePoint {
    local: Vec3,
    dist: f32,
    scale: f32,
}

/// Flame points just computed for an ignition (moved into its [`ReactView`] next frame).
#[derive(Component)]
struct PendingFire(Vec<FirePoint>);

/// Body points for HL's mesh-sampling fire emitters: a 3 × 3 × 3 lattice over the object's
/// world bounds, relative to the effect at `at` (Bevy metres).
fn body_points(lo: Vec3, hi: Vec3, at: Vec3) -> Vec<Vec3> {
    let mut out = Vec::with_capacity(27);
    for i in 0..3 {
        for j in 0..3 {
            for k in 0..3 {
                let f = Vec3::new(i as f32, j as f32, k as f32) * 0.5;
                out.push(lo + (hi - lo) * f - at);
            }
        }
    }
    out
}

/// Flame points over an object's world bounds: where the spell caught it, its top, and on larger
/// objects (vines, webs, fences, big barrels) a grid over its two widest axes, at most 4 × 4,
/// each one with its distance from the catch point (the burn front lights it on arrival) and a
/// scale so its flames cover its cell. A flame inside a closed mesh would be hidden by it, so the
/// grid sits on the object's mid-plane and the top point just under its top.
fn fire_points(lo: Vec3, hi: Vec3, caught: Vec3) -> Vec<(Vec3, f32, f32)> {
    const CELL_M: f32 = 1.1;
    let size = (hi - lo).max(Vec3::splat(0.01));
    let caught = caught.clamp(lo, hi);
    let mut out = vec![(caught, 0.0, (size.max_element() / 1.2).clamp(0.8, 1.6))];
    let top = Vec3::new((lo.x + hi.x) * 0.5, hi.y - 0.05, (lo.z + hi.z) * 0.5);
    if top.distance(caught) > 0.6 {
        out.push((top, top.distance(caught), (size.x.max(size.z) / 1.2).clamp(0.8, 1.6)));
    }
    if size.max_element() > 1.5 {
        // The two widest axes span the grid; the thinnest one is the mid-plane.
        let axes = [(0usize, size.x), (1, size.y), (2, size.z)];
        let mut sorted = axes;
        sorted.sort_by(|a, b| b.1.total_cmp(&a.1));
        let (a, b) = (sorted[0], sorted[1]);
        let n = |len: f32| ((len / CELL_M).ceil() as usize).clamp(1, 4);
        let (na, nb) = (n(a.1), n(b.1));
        let scale = ((a.1 / na as f32).min(b.1 / nb as f32) / 0.8).clamp(1.0, 2.5);
        let mid = (lo + hi) * 0.5;
        for i in 0..na {
            for j in 0..nb {
                let mut p = mid;
                p[a.0] = lo[a.0] + size[a.0] * (i as f32 + 0.5) / na as f32;
                p[b.0] = lo[b.0] + size[b.0] * (j as f32 + 0.5) / nb as f32;
                if out.iter().all(|(q, ..)| q.distance(p) > 0.5) {
                    out.push((p, p.distance(caught), scale));
                }
            }
        }
    }
    out
}

/// Overlay shells + visibility from the state at the render tick.
fn drive_visuals(
    mut commands: Commands,
    render_tick: Res<RenderTick>,
    tex: Res<FxTextures>,
    daynight: Option<Res<crate::daynight::DayNight>>,
    mut mats: ResMut<Assets<WorldFxMaterial>>,
    mut stats: ResMut<Stats>,
    mut objects: Query<(Entity, &ReactObject, &mut ReactView, &mut Visibility, &mut Transform, Option<&PendingFire>)>,
    children: Query<&Children>,
    meshes: MeshQuery,
    root_xf: Query<&GlobalTransform, With<ReactObject>>,
    lib: Res<crate::spellvfx::Library>,
    mut mesh_assets: ResMut<Assets<Mesh>>,
    mut quad: Local<Option<Handle<Mesh>>>,
    // HL ice (stream C): the SkinFX layer's DeepFreeze textures, the live emissive adaptation,
    // and where Glacius struck each prop.
    (mut skin_tex, mut images, adapt, last_hits): (ResMut<crate::spellvfx::skinfx::SkinFxTextures>, ResMut<Assets<Image>>, Option<Res<crate::spellvfx::render::SpellAdapt>>, Query<&LastSpellHit>),
) {
    let (deep, deep_ready) = if hl_ice_enabled() {
        skin_tex.collect(&mut images);
        let d = skin_tex.get(crate::spellvfx::skinfx::SFX_DEEPFREEZE);
        let ready = crate::spellvfx::skinfx::textures_ready(crate::spellvfx::skinfx::SFX_DEEPFREEZE, &d);
        (d, ready)
    } else {
        (Default::default(), false)
    };
    let ice_gain = crate::spellvfx::skinfx::display_gain() * if crate::spellvfx::skinfx::gain_adapt_enabled() { adapt.map_or(1.0, |a| a.0) } else { 1.0 };
    let meshes_q = &meshes;
    let meshes = &mut mesh_assets;
    let t = render_tick.0;
    let hz = TICK_HZ as f32;
    let light = daynight.map_or(1.0, |d| 0.25 + 0.75 * d.dayness);
    for (root, ro, mut v, mut vis, mut tf, pending) in &mut objects {
        let last_hit = last_hits.get(root).ok().copied();
        if let Some(PendingFire(list)) = pending {
            v.unlit = list.clone();
            commands.entity(root).try_remove::<PendingFire>();
        }
        let s = v.state.clone();
        let tick = t.max(0.0) as u32;
        // Spell-moved (Levioso / Accio / Depulso / Flipendo / Descendo): the root follows the
        // server's throw path / float, from where the level placed it.
        let home = *v.home.get_or_insert(*tf);
        let (off, rot) = displacement(&s, t);
        let want = Transform { translation: home.translation + off, rotation: home.rotation * rot, scale: home.scale };
        if *tf != want {
            *tf = want;
            // Bounds are measured again once the object has settled.
            if s.moving(tick) {
                v.bounds = None;
            }
        }
        // Mesh entities under the object (its parts' glb primitives).
        let mesh_entities = mesh_entities_of(root, &children, meshes_q);
        if v.bounds.is_none() {
            v.bounds = bounds_of(&mesh_entities, meshes_q);
            if let Some((lo, hi)) = v.bounds.filter(|_| ro.surface.is_none()) {
                commands.entity(root).try_insert(ReactBounds(lo, hi));
            }
        }
        // Visual inputs.
        let frost = frost_alpha(&s, t);
        let burning = s.burn_since != 0 && t >= s.burn_since as f32;
        let span_m = v.bounds.map_or(3.0, |(a, b)| (b - a).length());
        let burn_t = |at: f32| ((at - s.burn_since as f32) / hz).max(0.0);
        let front_at = |at: f32| (burn_t(at) * ro.def.burn_rate_cm_s * 0.01).min(span_m);
        let (front, ember, char_amt) = if burning {
            let stop = if s.charred_at != 0 { (s.charred_at as f32).min(t) } else { t };
            let front = front_at(stop);
            let cooling = if s.charred_at != 0 && t > s.charred_at as f32 { ((t - s.charred_at as f32) / hz / 2.0).clamp(0.0, 1.0) } else { 0.0 };
            (front, (1.0 - cooling) * if s.charred_at != 0 && t >= s.charred_at as f32 { 0.4 } else { 1.0 }, 1.0)
        } else {
            (-1.0, 0.0, 0.0)
        };
        let gone = s.gone(tick);
        let fade = if gone { ((t - s.gone_since as f32) / (GONE_FADE_SECS * hz)).clamp(0.0, 1.0) } else { 0.0 };
        // Fire loops end when the burning does.
        // (Not before it caught: the render tick trails the state that announces an ignition.)
        // HL keeps a charred object burning until it burns away (`bDestroyWhenCharred` + its
        // delay); one that only chars burns out a couple of seconds after the front stops.
        let flames_until = if ro.def.destroy_when_charred && s.gone_since != 0 { s.gone_since } else if s.charred_at != 0 { s.charred_at + shared::combat::ticks(2.0) } else { u32::MAX };
        let fire_over = s.burn_since == 0 || (tick >= s.burn_since && (tick >= flames_until || s.gone(tick))) || s.frozen(tick);
        if (!v.fire.is_empty() || !v.unlit.is_empty()) && fire_over {
            v.unlit.clear();
            for e in v.fire.drain(..) {
                commands.entity(e).try_despawn();
            }
        }
        // Flames start where the spell caught it and spread with HL's burn front (`BurnRate`);
        // they follow anchors under the object, so they move with it, and despawning an anchor
        // lets its flames die down the way HL's do.
        if !v.unlit.is_empty() && lib.ready() {
            let reached = front;
            let root_gt = root_xf.get(root).ok().copied().unwrap_or_default();
            let mut i = 0;
            while i < v.unlit.len() {
                let fp = v.unlit[i];
                if fp.dist > reached {
                    i += 1;
                    continue;
                }
                v.unlit.swap_remove(i);
                let p = root_gt.transform_point(fp.local);
                // With its world transform already set: a following effect reads it on its first
                // frame (an identity there would throw the flames to the origin at huge speed).
                let anchor = commands.spawn((Name::new("worldfx fire anchor"), Transform::from_translation(fp.local), GlobalTransform::from_translation(p), ChildOf(root), ObjectOwned)).id();
                // HL's mesh-sampling fire emitters (the vine's own `FireFX2`, Incendio's
                // TargetAttached) sample the burning object: its bounds, as points around `p`.
                let body = v.bounds.map(|(lo, hi)| body_points(lo, hi, p)).unwrap_or_default();
                let mut n = 0;
                if v.fire.is_empty() {
                    for path in &ro.def.fire_fx {
                        n += crate::spellvfx::play_system_with(&mut commands, &lib, path, p, Vec3::Y, Some(anchor), 1.0, &[], &body).effects.len();
                    }
                }
                // Upright, its burn ring centred on this point (`User.SphereLocation`, HL's
                // `RingWidth` ≈ the cell this point covers): the flames stay on this part of the
                // object, and the next points light as the burn front reaches them.
                let body_scaled: Vec<Vec3> = body.iter().map(|b| *b / fp.scale).collect();
                let played = crate::spellvfx::play_system_with(&mut commands, &lib, fire_system(), p, Vec3::Y, Some(anchor), fp.scale, &[], &body_scaled);
                // HL keeps these flames on the burning mesh (custom stencil): hand the effect the
                // object itself, in its anchor's frame ([`crate::spellvfx::ObjectSurface`]).
                if fire_surface_enabled()
                    && let Some((lo, hi)) = v.bounds
                {
                    let anchor_gt = root_gt.mul_transform(Transform::from_translation(fp.local));
                    let surface = crate::spellvfx::ObjectSurface::from_world_aabb(lo, hi, &anchor_gt);
                    for e in &played.effects {
                        commands.entity(*e).try_insert(surface);
                    }
                }
                n += played.effects.len();
                stats.fx_played += n as u32;
                v.fire.push(anchor);
            }
        }
        // Gone objects disappear once their fade is through; respawned ones come back.
        let hide = gone && fade >= 1.0;
        if hide != v.hidden {
            v.hidden = hide;
            *vis = if hide { Visibility::Hidden } else { Visibility::Inherited };
        }
        // Puddles: an ice sheet over the tier's water plane (HL freezes the water itself).
        if let Some(surface) = ro.surface {
            if frost > 0.0 {
                let params = WorldFxParams { a: Vec4::ZERO, b: Vec4::new(0.0, 0.0, 0.0, -1.0), c: Vec4::new(0.0, t / hz, 0.9, 1.0), d: Vec4::new(frost, 0.0, 1.0, 0.0), e: Vec4::new(0.0, 0.0, 0.0, -1.0), f: Vec4::ZERO };
                match &v.ice {
                    Some((_, h)) => {
                        if let Some(mut m) = mats.get_mut(h) {
                            m.extension.params = params;
                        }
                    }
                    None => {
                        let h = mats.add(ExtendedMaterial {
                            base: StandardMaterial { base_color: Color::WHITE, alpha_mode: AlphaMode::Blend, depth_bias: 128.0, cull_mode: None, ..default() },
                            extension: WorldFxExt::new(params, &tex, &deep),
                        });
                        let mut tf = surface;
                        tf.translation.y += 0.015;
                        let quad = quad.get_or_insert_with(|| meshes.add(Plane3d::new(Vec3::Y, Vec2::splat(0.5)).mesh().build())).clone();
                        let e = commands.spawn((Name::new("worldfx puddle ice"), Mesh3d(quad), MeshMaterial3d(h.clone()), tf, Visibility::default(), NotShadowCaster, ObjectOwned)).id();
                        v.ice = Some((e, h));
                        stats.shells += 1;
                    }
                }
            } else if let Some((e, _)) = v.ice.take() {
                commands.entity(e).try_despawn();
            }
            continue;
        }
        let need_shell = !hide && (frost > 0.0 || burning || (gone && fade < 1.0));
        // HL ice: a multiply shell for `TintMinIce` while frozen (and its textures are in).
        let hl_ice = hl_ice_enabled() && deep_ready;
        let need_tint = need_shell && hl_ice && frost > 0.0;
        if !need_tint && !v.tint_shells.is_empty() {
            for e in v.tint_shells.drain(..) {
                commands.entity(e).try_despawn();
            }
        }
        if !need_shell {
            if !v.shells.is_empty() {
                for e in v.shells.drain(..) {
                    commands.entity(e).try_despawn();
                }
            }
            continue;
        }
        let (ice_e, ice_f) = if hl_ice {
            let impact = last_hit.filter(|h| h.spell == shared::combat::Spell::Glacius).map(|h| h.pos);
            ice_params(frost, impact, ice_gain)
        } else {
            (Vec4::new(0.0, 0.0, 0.0, -1.0), Vec4::ZERO)
        };
        let params = WorldFxParams {
            a: Vec4::new(frost, char_amt, ember, fade),
            b: s.burn_from.extend(front),
            // Mode 3 (premultiplied, the caustics add) whenever HL ice is on: the material's
            // alpha mode is fixed when it is made.
            c: Vec4::new((ro.def.burn_ring_cm * 0.01).max(0.05), t / hz, 1.6, if hl_ice_enabled() { 3.0 } else { 0.0 }),
            d: Vec4::new(0.0, 0.0, 0.0, EMBER_NITS * light),
            e: ice_e,
            f: ice_f,
        };
        if need_tint {
            // The tint shell: same inputs, mode 2 (multiply), drawn before the ice shell (a lower
            // depth bias sorts it first in the transparent phase).
            let tparams = WorldFxParams { c: Vec4::new(params.c.x, params.c.y, params.c.z, 2.0), ..params };
            let th = match &v.tint {
                Some(h) => {
                    if let Some(mut m) = mats.get_mut(h) {
                        m.extension.params = tparams;
                        m.extension.set_deep(&deep);
                    }
                    h.clone()
                }
                None => {
                    let h = mats.add(ExtendedMaterial {
                        base: StandardMaterial { base_color: Color::WHITE, alpha_mode: AlphaMode::Multiply, depth_bias: 63.0, unlit: true, cull_mode: None, ..default() },
                        extension: WorldFxExt::new(tparams, &tex, &deep),
                    });
                    v.tint = Some(h.clone());
                    h
                }
            };
            if v.tint_shells.is_empty() {
                for &m in &mesh_entities {
                    let Ok((mesh, ..)) = meshes_q.get(m) else { continue };
                    let shell = commands
                        .spawn((Name::new("worldfx ice tint"), Shell, Mesh3d(mesh.0.clone()), MeshMaterial3d(th.clone()), Transform::IDENTITY, ChildOf(m), NotShadowCaster, ObjectOwned))
                        .id();
                    v.tint_shells.push(shell);
                    stats.shells += 1;
                }
            }
        }
        let handle = match &v.material {
            Some(h) => {
                if let Some(mut m) = mats.get_mut(h) {
                    m.extension.params = params;
                    m.extension.set_deep(&deep);
                }
                h.clone()
            }
            None => {
                let h = mats.add(ExtendedMaterial {
                    base: StandardMaterial { base_color: Color::WHITE, alpha_mode: if hl_ice_enabled() { AlphaMode::Premultiplied } else { AlphaMode::Blend }, depth_bias: 64.0, perceptual_roughness: 0.4, cull_mode: None, ..default() },
                    extension: WorldFxExt::new(params, &tex, &deep),
                });
                v.material = Some(h.clone());
                h
            }
        };
        if v.shells.is_empty() {
            for &m in &mesh_entities {
                let Ok((mesh, ..)) = meshes_q.get(m) else { continue };
                let shell = commands
                    .spawn((Name::new("worldfx shell"), Shell, Mesh3d(mesh.0.clone()), MeshMaterial3d(handle.clone()), Transform::IDENTITY, ChildOf(m), NotShadowCaster, ObjectOwned))
                    .id();
                v.shells.push(shell);
                stats.shells += 1;
            }
        }
    }
}

/// A flung destruction piece a `DestroyedPieceFX2` effect rides (HL's chunk; ours is invisible:
/// the object's own break art is HL's death FX).
#[derive(Component, Clone, Copy, Debug)]
struct ChunkCarrier {
    vel: Vec3,
    life: f32,
}

/// Pieces flung per break (HL's `DestroyedPieceFX2` `MaxCount` is 10).
const CHUNK_PIECES: usize = 6;
/// A piece flies this long (s), then is gone (its effect finishes its particles).
const CHUNK_LIFE_S: f32 = 1.3;

/// `OPENHL_WORLDFX_CHUNK_CARRIERS=0`: `DestroyedPieceFX2` plays once, still, at the object's centre
/// (before 2026-10-28; Stupefy's chunk sparks, which spawn by distance travelled, never showed).
fn chunk_carriers_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_WORLDFX_CHUNK_CARRIERS").is_ok_and(|v| v.trim() == "0"))
}

/// `n` piece velocities (m/s) for a break seeded by `seed`: outward and up, faster for a bigger object.
fn chunk_velocities(seed: u64, n: usize, size: f32) -> Vec<Vec3> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut r = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 11) as f32 / (1u64 << 53) as f32
    };
    let speed = 3.0 + size.clamp(0.3, 3.0) * 1.5;
    (0..n)
        .map(|k| {
            let a = (k as f32 + r() * 0.8) / n as f32 * std::f32::consts::TAU;
            let up = 0.5 + r() * 0.8;
            Vec3::new(a.cos(), up, a.sin()).normalize() * speed * (0.7 + r() * 0.6)
        })
        .collect()
}

/// Flies the [`ChunkCarrier`]s (gravity), then despawns them.
fn fly_chunks(mut commands: Commands, time: Res<Time>, mut q: Query<(Entity, &mut ChunkCarrier, &mut Transform)>) {
    let dt = time.delta_secs();
    for (e, mut c, mut tf) in &mut q {
        c.vel.y -= 9.81 * dt;
        tf.translation += c.vel * dt;
        c.life -= dt;
        if c.life <= 0.0 {
            commands.entity(e).try_despawn();
        }
    }
}

/// HL's break / burn-away bundle at the moment the object goes (a burning barrel's `gone_since`
/// is scheduled ahead of time, so this is driven by the render tick, not by the state change).
/// Moments already older than [`FX_WINDOW_SECS`] (late join, streaming in) only mark it done.
fn death_fx(
    mut commands: Commands,
    render_tick: Res<RenderTick>,
    lib: Res<crate::spellvfx::Library>,
    mut cache: ResMut<EventCache>,
    mut stats: ResMut<Stats>,
    mut sfx: MessageWriter<SfxEvent>,
    mut objects: Query<(&ReactObject, &mut ReactView, &GlobalTransform, Option<&LastSpellHit>)>,
) {
    let t = render_tick.0;
    let hz = TICK_HZ as f32;
    for (ro, mut v, gt, last_hit) in &mut objects {
        let g = v.state.gone_since;
        if g == 0 || t < g as f32 || v.death_done == g {
            continue;
        }
        v.death_done = g;
        if (t - g as f32) > FX_WINDOW_SECS * hz {
            continue;
        }
        let center = v.bounds.map_or(gt.translation(), |(a, b)| (a + b) * 0.5);
        let cause = v.state.cause;
        // Spell gameplay: an Evanesco'd object just goes (its vanish effect is the spell's own,
        // `client::utility`), with none of the break / burn-away effects.
        if cause == GoneCause::Vanished {
            info!("worldfx: vanished (Evanesco) at ({:.1}, {:.1}, {:.1})", center.x, center.y, center.z);
            continue;
        }
        if ro.def.death_fx.is_empty() || cause == GoneCause::Exploded {
            // Explosive barrels carry only a sound: HL's explosion visual is the blast's.
            stats.fx_played += crate::spellvfx::play(&mut commands, &lib, Some(shared::combat::Spell::Confringo), crate::spellvfx::Stage::HitTerrain, center, Vec3::Y, None, None, true).effects.len() as u32;
        }
        if cause == GoneCause::Shattered {
            stats.fx_played += crate::spellvfx::play(&mut commands, &lib, Some(shared::combat::Spell::Glacius), crate::spellvfx::Stage::HitTerrain, center, Vec3::Y, None, None, true).effects.len() as u32;
        }
        for path in &ro.def.death_fx {
            stats.fx_played += crate::spellvfx::play_system(&mut commands, &lib, path, center, Vec3::Y, None).effects.len() as u32;
        }
        // The breaking spell's own `DestroyedPieceFX2` (Stupefy's chunk debris, Confringo's
        // burning chunks) when a spell struck it just before.
        if let Some(h) = last_hit.filter(|h| prop_stages_enabled() && matches!(cause, GoneCause::Broken | GoneCause::Shattered | GoneCause::Exploded) && (g as f32 - h.at).abs() <= DESTROYED_BY_S * hz) {
            if chunk_carriers_enabled() {
                // HL plays `DestroyedPieceFX2` on each flung destruction piece (`RepeatMode`, up to
                // 10), and its sparks spawn by the distance the piece travels: ride invisible
                // pieces thrown out of the break, the same arcs on every client (seeded by the
                // object and the tick it broke).
                let size = v.bounds.map_or(0.8, |(a, b)| (b - a).length());
                let seed = crate::spellvfx::event_seed(gt.translation().to_array().iter().fold(0u64, |h, f| h.rotate_left(13) ^ f.to_bits() as u64), g, 0xC4A2);
                let _scope = crate::spellvfx::scope(Some(seed), 0.0, Some(t));
                for (k, vel) in chunk_velocities(seed, CHUNK_PIECES, size).into_iter().enumerate() {
                    let from = center + vel.normalize_or_zero() * (size * 0.25).min(0.6);
                    let carrier = commands.spawn((Name::new("worldfx chunk"), Transform::from_translation(from), ChunkCarrier { vel, life: CHUNK_LIFE_S }, ObjectOwned)).id();
                    let _piece = crate::spellvfx::scope(Some(seed ^ (k as u64 + 1).wrapping_mul(0x9E37_79B9)), 0.0, Some(t));
                    stats.fx_played += crate::spellvfx::play(&mut commands, &lib, Some(h.spell), crate::spellvfx::Stage::DestroyedPiece, from, vel.normalize_or(Vec3::Y), Some(carrier), None, true).effects.len() as u32;
                }
            } else {
                stats.fx_played += crate::spellvfx::play(&mut commands, &lib, Some(h.spell), crate::spellvfx::Stage::DestroyedPiece, center, Vec3::Y, None, None, true).effects.len() as u32;
            }
        }
        play_sounds(&mut cache, &mut stats, &mut sfx, &ro.def.death_sfx, center);
        info!("worldfx: gone ({cause:?}) at ({:.1}, {:.1}, {:.1}) — HL break/burn-away FX", center.x, center.y, center.z);
    }
}

/// Gone objects' kept tier colliders are disabled (the server does the same), including ones
/// that stream in later.
fn sync_colliders(
    mut commands: Commands,
    render_tick: Res<RenderTick>,
    mut stats: ResMut<Stats>,
    mut objects: Query<(&ReactObject, &mut ReactView)>,
    colliders: Query<(Entity, crate::world::ColliderPoseData, Has<ColliderDisabled>), With<LevelCollider>>,
    added: Query<(), Added<LevelCollider>>,
) {
    let tick = render_tick.0.max(0.0) as u32;
    let any_new = !added.is_empty();
    for (ro, mut v) in &mut objects {
        if ro.colliders.is_empty() {
            continue;
        }
        let off = v.state.gone(tick);
        if off == v.colliders_off && !(off && any_new) {
            continue;
        }
        v.colliders_off = off;
        for (e, (tf, pos, rot), disabled) in &colliders {
            // Tier colliders are transform-free (`world::collider_pose`).
            let Some((translation, rotation)) = crate::world::collider_pose(tf, pos, rot) else { continue };
            let same = ro.colliders.iter().any(|p| p.translation.distance_squared(translation) < 0.02 * 0.02 && p.rotation.dot(rotation).abs() > 0.9995);
            if !same {
                continue;
            }
            if off && !disabled {
                commands.entity(e).try_insert(ColliderDisabled);
                stats.colliders += 1;
            } else if !off && disabled {
                commands.entity(e).try_remove::<ColliderDisabled>();
            }
        }
    }
}

/// Ground marks: the replicated entity gets a quad facing its surface normal.
fn drive_patches(
    mut commands: Commands,
    render_tick: Res<RenderTick>,
    tex: Res<FxTextures>,
    daynight: Option<Res<crate::daynight::DayNight>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut mats: ResMut<Assets<WorldFxMaterial>>,
    mut stats: ResMut<Stats>,
    new: Query<(Entity, &WorldPatch), Added<WorldPatch>>,
    live: Query<(&WorldPatch, &MeshMaterial3d<WorldFxMaterial>)>,
    mut quad: Local<Option<Handle<Mesh>>>,
) {
    let t = render_tick.0;
    let light = daynight.map_or(1.0, |d| 0.25 + 0.75 * d.dayness);
    let quad = quad.get_or_insert_with(|| meshes.add(Plane3d::new(Vec3::Y, Vec2::splat(0.5)).mesh().build())).clone();
    for (e, p) in &new {
        let n = p.normal.normalize_or(Vec3::Y);
        let tf = Transform { translation: p.pos + n * 0.02, rotation: Quat::from_rotation_arc(Vec3::Y, n), scale: Vec3::new(p.radius * 2.0, 1.0, p.radius * 2.0) };
        let m = mats.add(ExtendedMaterial {
            base: StandardMaterial { base_color: Color::WHITE, alpha_mode: AlphaMode::Blend, depth_bias: 128.0, cull_mode: None, ..default() },
            extension: WorldFxExt::new(WorldFxParams::default(), &tex, &[None, None, None, None]),
        });
        commands.entity(e).try_insert((Mesh3d(quad.clone()), MeshMaterial3d(m), tf, Visibility::default(), NotShadowCaster));
        stats.patches += 1;
        info!("worldfx: {:?} mark at ({:.1}, {:.1}, {:.1}) r {:.1} m", p.kind, p.pos.x, p.pos.y, p.pos.z, p.radius);
    }
    for (p, h) in &live {
        let secs = (t - p.since as f32) / TICK_HZ as f32;
        let (a, glow) = patch_alpha(p.kind, secs);
        if let Some(mut m) = mats.get_mut(&h.0) {
            m.extension.params = WorldFxParams { a: Vec4::ZERO, b: Vec4::new(0.0, 0.0, 0.0, -1.0), c: Vec4::new(0.0, secs, 0.8, 1.0), d: Vec4::new(a, glow, p.kind as u8 as f32, EMBER_NITS * light), e: Vec4::new(0.0, 0.0, 0.0, -1.0), f: Vec4::ZERO };
        }
    }
}

fn log_stats(time: Res<Time<Real>>, mut stats: ResMut<Stats>, views: Query<&ReactView>, lib: Res<crate::spellvfx::Library>, mut fire_logged: Local<bool>) {
    if !*fire_logged && lib.ready() {
        *fire_logged = true;
        for c in FIRE_CANDIDATES {
            let n = crate::spellvfx::extra_emitters(&lib, c);
            info!("worldfx: fire candidate {} — runnable/total emitters {:?}{}", c.rsplit('/').next().unwrap_or(c), n, if c == fire_system() { " (in use)" } else { "" });
        }
    }
    let now = time.elapsed_secs();
    if now - stats.logged < 10.0 || stats.states == 0 && stats.patches == 0 {
        return;
    }
    stats.logged = now;
    info!(
        "worldfx client: {} object state(s) applied, {} tracked, {} HL effects / {} sounds played, {} overlay shells, {} ground marks, {} colliders disabled",
        stats.states,
        views.iter().len(),
        stats.fx_played,
        stats.sfx_played,
        stats.shells,
        stats.patches,
        stats.colliders
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Startup safety: the collider sync (now reading `world::ColliderPoseData`) has no access conflict.
    #[test]
    fn sync_colliders_has_no_access_conflict() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(sync_colliders);
        s.initialize(&mut w);
    }

    /// Stream C: the frost overlay system (now also reading the SkinFX layer's textures, the live
    /// adaptation and `LastSpellHit`) initialises in a world (B0001) and runs with nothing frozen.
    #[test]
    fn drive_visuals_initialises() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<RenderTick>()
            .init_resource::<FxTextures>()
            .init_resource::<Stats>()
            .init_resource::<Assets<WorldFxMaterial>>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<Image>>()
            .init_resource::<crate::spellvfx::Library>()
            .init_resource::<crate::spellvfx::skinfx::SkinFxTextures>()
            .add_systems(Update, drive_visuals);
        app.update();
        app.update();
    }

    /// HL ice on props: the graph defaults (erosion alpha 0.7214 x the envelope, sharpen, impact
    /// radius 100 cm), the Glacius hit as `ImpactPointAttached` (else far away), the caustics on
    /// the display gain.
    #[test]
    fn prop_ice_params_follow_the_graph() {
        let (e, f) = ice_params(1.0, Some(Vec3::new(1.0, 2.0, 3.0)), 0.25);
        assert_eq!(e.truncate(), Vec3::new(1.0, 2.0, 3.0));
        assert!((e.w - 0.721_428).abs() < 1e-6);
        assert!((f.x - 0.331_745).abs() < 1e-6 && f.z == 1.0 && f.w == 100.0);
        assert!((f.y - PROP_ICE_CAUSTICS * crate::spellvfx::skinfx::ice_caustic_scale() * 0.25).abs() < 1e-4);
        let (e0, f0) = ice_params(0.5, None, 0.25);
        assert!(e0.x > 1.0e5, "no hit point: nothing near it");
        assert!((e0.w - 0.360_714).abs() < 1e-5 && f0.z == 0.5);
        // The envelope is clamped; a night gain scales only the caustics.
        assert_eq!(ice_params(3.0, None, 0.25).1.z, 1.0);
        assert!((ice_params(1.0, None, 0.25 / 64.0).1.y - f.y / 64.0).abs() < 1e-4);
        assert!(ice_params(1.0, None, 0.25).0.w >= 0.0, "a non-negative erosion alpha selects the graph path");
    }

    /// The prop-stage systems initialise next to each other (shared `StageRun` / `ReactView` access).
    #[test]
    fn prop_stage_systems_initialise() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<RenderTick>()
            .init_resource::<crate::spellvfx::Library>()
            .add_message::<PropSpellHit>()
            .add_message::<crate::spellvfx::SpellStatusFx>()
            .add_message::<SfxEvent>()
            .add_systems(Update, (measure_bounds, prop_statuses).chain());
        let root = app.world_mut().spawn((GlobalTransform::default(), ReactObject { def: ReactDef { movable: true, ..ReactDef::from_json("barrel", None) }, colliders: vec![], surface: None })).id();
        app.world_mut().write_message(PropSpellHit { root, spell: shared::combat::Spell::Levioso, pos: Vec3::ZERO });
        app.update();
        app.update();
        assert!(app.world().get::<LastSpellHit>(root).is_some_and(|h| h.spell == shared::combat::Spell::Levioso));
    }

    /// HL's lasting prop stages: Levioso's status for the 60 s hold, the throws' attachments;
    /// nothing for spells that leave none.
    /// Destruction pieces: the same arcs for the same break on every client, outward and up, and
    /// they fly (a static anchor never spawned HL's travel-spawned chunk sparks).
    #[test]
    fn chunk_pieces_are_shared_and_flung() {
        let a = chunk_velocities(42, CHUNK_PIECES, 1.0);
        assert_eq!(a, chunk_velocities(42, CHUNK_PIECES, 1.0));
        assert_ne!(a, chunk_velocities(43, CHUNK_PIECES, 1.0));
        assert_eq!(a.len(), CHUNK_PIECES);
        for v in &a {
            assert!(v.y > 0.0 && v.length() > 2.0, "{v:?}");
        }
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_systems(Update, fly_chunks);
        let e = app.world_mut().spawn((Transform::default(), ChunkCarrier { vel: a[0], life: CHUNK_LIFE_S })).id();
        app.update();
        std::thread::sleep(std::time::Duration::from_millis(20));
        app.update();
        assert!(app.world().get::<Transform>(e).is_some_and(|t| t.translation.length() > 0.0), "it moved");
    }

    #[test]
    fn prop_stages_follow_hl() {
        use crate::spellvfx::Stage;
        use shared::combat::Spell;
        assert_eq!(prop_stage(Spell::Levioso), Some((Stage::Status, LIFT_SECS)));
        assert_eq!(prop_stage(Spell::Accio).map(|p| p.0), Some(Stage::AffectTarget));
        assert_eq!(prop_stage(Spell::Depulso).map(|p| p.0), Some(Stage::AffectTarget));
        assert_eq!(prop_stage(Spell::BasicCast), None);
        assert_eq!(prop_stage(Spell::Glacius), None, "HL freezes props through their material, no Niagara stage");
        let b = object_body(Vec3::ZERO, Vec3::new(1.0, 2.0, 1.0), Vec3::new(0.5, 1.0, 0.5));
        assert_eq!(b.points.len(), 27);
        assert!((b.half_height - 1.0).abs() < 1e-6 && (b.extent_cm[2] - 200.0).abs() < 1e-3, "UE Z is the height: {:?}", b.extent_cm);
    }

    #[test]
    fn flames_cover_large_objects_and_spread_from_the_catch() {
        // A 3 m × 2.5 m vine curtain, 0.3 m deep, caught low on the left.
        let (lo, hi) = (Vec3::new(0.0, 0.0, 0.0), Vec3::new(3.0, 2.5, 0.3));
        let pts = fire_points(lo, hi, Vec3::new(0.2, 0.3, 0.15));
        assert!(pts.len() >= 8 && pts.len() <= 18, "{}", pts.len());
        assert_eq!(pts[0].1, 0.0);
        assert!(pts.iter().all(|(p, d, s)| *p == p.clamp(lo, hi) && *d >= 0.0 && (0.8..=2.5).contains(s)));
        // A small pot: the catch point (and maybe its top) only.
        let small = fire_points(Vec3::ZERO, Vec3::splat(0.5), Vec3::splat(0.25));
        assert!(small.len() <= 2);
    }
}
