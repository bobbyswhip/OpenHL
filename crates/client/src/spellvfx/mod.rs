//! HL's real spell VFX (docs/design/spell-vfx.md): the Niagara systems each HL spell tool plays
//! per stage (prep/muzzle/projectile/hit/blocked/terrain/fizzle, Protego, Ancient Magic), run on
//! the CPU by `hlassets::niagara` (HL's own compiled VectorVM scripts) and drawn with HL's
//! renderers (sprites, ribbons, mesh particles, lights) and HL's material parameters/textures.
//!
//! - [`Library`]: loaded once in the background at startup from the player's install: every
//!   spell chain (`hlassets::niagara::spells`), every referenced system decoded + compiled,
//!   every renderer material's parameters and textures, mesh-particle meshes. Until it is
//!   ready (or with `OPENHL_SPELLVFX=placeholder`) the old placeholder visuals play instead.
//! - [`play`]: spawns a stage's systems as [`Effect`] entities (optionally following an entity,
//!   e.g. a bolt); a followed entity's despawn deactivates the effect so trails finish as HL's do.
//! - [`render`]: per-frame CPU batches, one mesh per material, plus a small pool of point lights.
//! - Sounds: each stage's Wwise events (bank + short id) go to the SFX queue.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod bodysurf;
pub mod feel;
pub mod late;
pub mod lifetime;
pub mod present;
pub mod render;
pub mod revelio;
pub mod scorch;
pub mod skinfx;
pub mod transform;

#[allow(unused_imports)]
pub use lifetime::SpellStatusFx;

use std::collections::HashMap;
use std::sync::Arc;

use bevy::{
    prelude::*,
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
};
use avian3d::prelude::{RigidBody, Sensor, SpatialQuery, SpatialQueryFilter};
use hlassets::niagara::{asset, scalability, sim, spells};
use shared::combat::Spell;

pub use render::MatInfo;

/// `OPENHL_SPELLVFX=placeholder` (or `old`/`0`) keeps the pre-HL placeholder visuals (A/B).
pub fn real_enabled() -> bool {
    !std::env::var("OPENHL_SPELLVFX").is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "placeholder" | "old" | "0" | "off"))
}

/// The stages of a spell we play (HL's `*FX2` bundle names).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stage {
    PrepMuzzle,
    Muzzle,
    ProjectileFired,
    Projectile,
    HitActor,
    HitTerrain,
    HitBlocked,
    FizzleOut,
    /// Incendio's flame jet (`FlameFX2`).
    Flame,
    /// Ancient Magic finisher's blast (`HitFX2`).
    Hit,
    /// Protego (from its own tool): shield up, its blocks and its break (`FxKind::ShieldBroken`).
    ProtegoActivate,
    ProtegoNormal,
    /// Protego shattered by a shield-breaking spell (HL's `FailedFX2`).
    ProtegoFailed,
    /// Glacius: ice on the frozen body while the stun lasts, then its break-out.
    Frozen,
    BreakoutFrozen,
    /// HL `AffectTargetFX2`: the status a spell leaves on its target (Incendio's burning
    /// `TargetAttached`, Accio's `AccioTarget`, Depulso / Flipendo / Confringo attachments).
    AffectTarget,
    /// The spell's own status stage: `LeviosoFX2` (the levitation), `ArrestoMomentumFX2` (its
    /// bubble loop), `DisillusionmentFX2`, Crucio's `StateEffectFX2`.
    Status,
    /// Accio's hold (`ChargingMuzzleFX2`, `VFX_NS_Accio_Muzzle_Charging` on the wand while the
    /// target is reeled in): `net::combat` plays it on the caster's wand when Accio lands.
    ChargingMuzzle,
    /// Disillusionment's end (`EndMuzzleFX2`, the wand trail as the charm drops): `net::combat`
    /// plays it on the caster's wand when the stealth ends.
    EndMuzzle,
    /// An AOE munition's blast (`ExplosionFX2`). Only HL's AOE talents / Ancient Magic munitions
    /// carry it (Leviosa_AOE, Depulso_AOE_Ground, Incendo_Impact_AOE, GlaciusAOE,
    /// Descendo_AOE_AncMag, Protego AncMag AOE); none of our spells has those talents.
    #[allow(dead_code)]
    Explosion,
    /// A bolt turned back by a perfect Protego (`HitDeflectedFX2` / the deflected munition's
    /// bundle), falling back to its blocked / terrain stages.
    HitDeflected,
    /// Protego's perfect block (`PerfectFX2`: block flash, avatar impact, the attached reflect).
    ProtegoPerfect,
    /// Protego's wand glow while the shield is up (`MuzzleFX2`, Cascade `P_Protego_MuzzleReady`).
    ProtegoMuzzle,
    /// A spell destroying an object (`DestroyedPieceFX2`: Stupefy's chunk debris, Confringo's
    /// burning chunks), played by `worldfx` where the object broke.
    DestroyedPiece,
}

impl Stage {
    fn names(self) -> &'static [&'static str] {
        match self {
            Stage::PrepMuzzle => &["PrepMuzzle"],
            Stage::Muzzle => &["Muzzle"],
            Stage::ProjectileFired => &["ProjectileFired"],
            // Spells without a `MunitionActor` Niagara component fall back to their talent munition.
            Stage::Projectile => &["Projectile", "TalentProjectileMunition"],
            Stage::HitActor => &["HitActor", "m_hitActorNiagara"],
            Stage::HitTerrain => &["HitTerrain", "m_hitTerrainNiagara", "HitActor"],
            Stage::HitBlocked => &["HitBlocked", "HitDeflected", "HitTerrain"],
            Stage::FizzleOut => &["FizzleOut", "m_fizzleOutNiagara"],
            Stage::Flame => &["Flame"],
            Stage::Hit => &["Hit"],
            Stage::ProtegoActivate => &["ProtegoActivate"],
            Stage::ProtegoNormal => &["Normal"],
            Stage::ProtegoFailed => &["Failed"],
            Stage::Frozen => &["Frozen"],
            Stage::BreakoutFrozen => &["BreakoutFrozen", "EndFrozen"],
            Stage::AffectTarget => &["AffectTarget"],
            // Imperius' aura (`ImperiusFX2`: eye ribbons, head and spine glow on the victim's bones).
            Stage::Status => &["Levioso", "ArrestoMomentum", "Disillusionment", "StateEffect", "Imperius"],
            Stage::ChargingMuzzle => &["ChargingMuzzle"],
            Stage::EndMuzzle => &["EndMuzzle"],
            Stage::Explosion => &["Explosion"],
            Stage::HitDeflected => &["HitDeflected", "DeflectedMunition", "HitBlocked", "HitTerrain"],
            Stage::ProtegoPerfect => &["Perfect", "Normal"],
            Stage::ProtegoMuzzle => &["Muzzle"],
            Stage::DestroyedPiece => &["DestroyedPiece"],
        }
    }

    /// Stages of HL's Protego tool (keyed `Protego`, whatever spell is given).
    pub fn is_protego(self) -> bool {
        matches!(self, Stage::ProtegoActivate | Stage::ProtegoNormal | Stage::ProtegoFailed | Stage::ProtegoPerfect | Stage::ProtegoMuzzle)
    }
}

/// What a stage is played on, for HL's target filters (`FXFilter_IsValidClass`, `IsPlayer`,
/// `IsCharacter`, `IsValidSize`): a body with its [`crate::net::status::HitClass`], or a world
/// object (a prop). `None` where it is unknown (the old rules).
#[derive(Clone, Debug, PartialEq)]
pub enum TargetCtx {
    Body { class: shared::combat::VictimClass, kind: Option<String>, npc: bool },
    Object,
}

impl TargetCtx {
    pub fn of(h: &crate::net::status::HitClass) -> TargetCtx {
        TargetCtx::Body { class: h.class, kind: h.kind.clone(), npc: h.npc }
    }
}

/// `OPENHL_SPELLVFX_CLASS_FILTERS=0`: HL's target-class filters ignore what was hit (players are
/// assumed for every body, as before 2026-10-19).
pub fn class_filters_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_CLASS_FILTERS").is_ok_and(|v| v.trim() == "0"))
}

/// The HL enemy blueprint base class a creature art key belongs to (what HL's `ValidClasses`
/// lists name: `BP_GoblinBase`, `BP_DarkWizardBase`, ...). `None`: no HL enemy class (players,
/// NPCs, kinds HL's spell filters never list).
pub fn hl_class(kind: &str) -> Option<&'static str> {
    let k = kind.to_ascii_lowercase();
    Some(if k.starts_with("goblin") || k == "ranrok" {
        "BP_GoblinBase"
    } else if k.starts_with("darkwizard") || k.starts_with("dw_") || k == "rookwood" || k.starts_with("poacher") || k.starts_with("ashwinder") {
        "BP_DarkWizardBase"
    } else if k.starts_with("inferi") {
        "BP_InferiBase"
    } else if k.starts_with("tombprotector") {
        "BP_TombProtectorBase"
    } else if k.contains("troll") {
        "BP_TrollBase"
    } else if k == "spider" || k == "acromantula" {
        "BP_SpiderBase"
    } else if k == "wolf" {
        "BP_WolfBase"
    } else if k == "dugbog" {
        "BP_Dugbog"
    } else if k.contains("dummy") {
        "BP_TrainingDummy"
    } else {
        return None;
    })
}

/// HL's `EObjectSizeClass` name → our size class.
fn size_class(name: &str) -> Option<shared::combat::SizeClass> {
    use shared::combat::SizeClass as S;
    Some(match name.rsplit("::").next()? {
        "XXS" => S::XXS,
        "XS" => S::XS,
        "S" => S::S,
        "M" => S::M,
        "L" => S::L,
        "XL" => S::XL,
        "XXL" => S::XXL,
        _ => return None,
    })
}

/// Extra Niagara systems another module wants loaded with the spell library, by package path
/// (spell ↔ world interactions: objects' break / burn effects, docs/design/spell-world-interactions.md).
/// Called once on the library's background task with the install's provider; each system is then
/// playable with [`play_system`].
pub static EXTRA_SYSTEMS: std::sync::OnceLock<fn(&hlassets::provider::Provider) -> Vec<String>> = std::sync::OnceLock::new();

/// Chain key of an [`EXTRA_SYSTEMS`] system (one stage, `"World"`).
const EXTRA_PREFIX: &str = "sys:";

fn extra_key(path: &str) -> String {
    format!("{EXTRA_PREFIX}{path}")
}

/// A system ready to instance: compiled scripts + per-emitter renderer plans.
pub struct LoadedSystem {
    pub path: String,
    pub compiled: Arc<sim::CompiledSystem>,
    /// Per emitter, per renderer: the material key into [`Library::materials`] (if drawable).
    pub materials: Vec<Vec<Option<String>>>,
    /// HL's scalability (its effect type + overrides) per UE quality level 0..=3.
    pub tiers: [(scalability::SystemScalability, Vec<scalability::EmitterScalability>); 4],
    /// Some emitter collides with the scene (HL's depth-buffer collisions / CPU traces): its
    /// effects look for the floor under them ([`ground_effects`]).
    pub collides: bool,
}

/// One system of a stage: the loaded system and its `MultiFX2` bundle as HL plays it.
#[derive(Clone)]
pub struct StageSystem {
    pub sys: Arc<LoadedSystem>,
    /// The component's user-parameter overrides (munition components).
    pub overrides: Vec<(String, asset::VarType, Vec<u8>)>,
    /// HL's `FXFilter_*` conditions on the bundle.
    pub filters: Vec<spells::FxFilter>,
    /// `bAttached`: the component rides the caster's wand / the target ([`play_anchored`]).
    pub attached: bool,
    /// `bIgnoreDeactivate`: plays out when the stage is deactivated ([`lifetime`]).
    pub ignore_deactivate: bool,
    /// `MultiFX2End_Fadeout.FadeOutTime` (s).
    pub fade_out: Option<f32>,
    /// `MultiFX2End_NiagraVfx`: played where it ends.
    pub end_system: Option<Arc<LoadedSystem>>,
    /// `FXAdjustments_Location` (`ObjectBottomLoc`, `ObjectCenterLoc`, ...).
    pub location: Option<String>,
    /// `MultiFX2_VfxBones`: the target bones it rides (Imperius' eyes, head, spine) and how many
    /// (0 = not a bone bundle). See [`present::BoneBind`].
    pub bones: Vec<String>,
    pub max_bones: usize,
}

impl StageSystem {
    /// A plain world system (no bundle rules).
    pub fn world(sys: Arc<LoadedSystem>) -> Self {
        StageSystem { sys, overrides: vec![], filters: vec![], attached: false, ignore_deactivate: false, fade_out: None, end_system: None, location: None, bones: vec![], max_bones: 0 }
    }
}

/// A stage's bundles that are not particles or sounds: camera shakes, the wand glow
/// (`MultiFX2_MaterialParameter*`) and SkinFX ([`present`]).
#[derive(Default, Clone)]
pub struct StageExtras {
    pub shakes: Vec<spells::CameraShake>,
    pub wand_params: Vec<spells::MatParam>,
    pub skin_fx: Vec<spells::SkinFxRef>,
}

impl StageExtras {
    pub fn is_empty(&self) -> bool {
        self.shakes.is_empty() && self.wand_params.is_empty() && self.skin_fx.is_empty()
    }
}

/// `OPENHL_SPELLVFX_CASCADE=0`: spell chains leave out their Cascade (`MultiFX2_Vfx`) layers.
pub fn cascade_layers_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_CASCADE").is_ok_and(|v| v.trim() == "0"))
}

/// Whether HL would play a bundle with these filters for one of our casts: no spell is
/// empowered by Ancient Magic or a talent (`FXFilter_Spell` false), no spell upgrades are owned
/// (`FXFilter_SpellUpgrade` false), targets are players, not one of HL's enemy classes
/// (`FXFilter_IsValidClass` false), targets stand on the ground (`FXFilter_IsOnGround` true),
/// and `FXFilter_ScalabilityAndPlatforms` follows our effects quality. Unknown filters pass.
pub fn filters_pass(filters: &[spells::FxFilter], quality: u32) -> bool {
    filters_pass_ctx(filters, quality, None)
}

/// [`filters_pass`] knowing what the stage plays on ([`TargetCtx`], `net::status::HitClass`):
/// `FXFilter_IsValidClass` passes for a body whose HL enemy class ([`hl_class`]) is listed (so a
/// goblin gets `Glacius_OnSkeleton_Goblin`, a troll its own break-out, a dark wizard the human ice),
/// `FXFilter_IsPlayer` is true for player bodies only (Incendio's actor blast is `!IsPlayer`),
/// `FXFilter_IsCharacter` for any body and never for a prop (Flipendo's `TargetAttached`), and
/// `FXFilter_IsValidSize` against the body's HL size class. Without a context these keep the old
/// answers (`IsValidClass` false, the rest pass).
pub fn filters_pass_ctx(filters: &[spells::FxFilter], quality: u32, ctx: Option<&TargetCtx>) -> bool {
    let ctx = ctx.filter(|_| class_filters_enabled());
    filters.iter().all(|f| {
        let v = match (f.class.as_str(), ctx) {
            ("FXFilter_Spell" | "FXFilter_SpellUpgrade", _) => false,
            ("FXFilter_IsValidClass", Some(TargetCtx::Body { kind: Some(k), .. })) => hl_class(k).is_some_and(|c| {
                let tag = format!("/{c}.");
                f.props.array("ValidClasses").unwrap_or(&[]).iter().filter_map(|v| v.as_soft()).any(|p| p.contains(&tag))
            }),
            ("FXFilter_IsValidClass", _) => false,
            ("FXFilter_IsPlayer", Some(TargetCtx::Body { class, npc, .. })) => *class == shared::combat::VictimClass::Player && !npc,
            ("FXFilter_IsPlayer" | "FXFilter_IsCharacter", Some(TargetCtx::Object)) => false,
            ("FXFilter_IsCharacter", Some(TargetCtx::Body { .. })) => true,
            ("FXFilter_IsValidSize", Some(TargetCtx::Body { kind, .. })) => {
                let size = shared::combat::size_of_kind(kind.as_deref(), false);
                f.props.name("LargestValidSize").and_then(size_class).is_none_or(|max| size <= max) && f.props.name("SmallestValidSize").and_then(size_class).is_none_or(|min| size >= min)
            }
            ("FXFilter_IsOnGround", _) => true,
            ("FXFilter_ScalabilityAndPlatforms", _) => f.props.i32("ScalabilityLevels").is_none_or(|m| (m as u32) & (1 << quality) != 0),
            _ => true,
        };
        v != f.not
    })
}

/// One spell's chain, resolved to loaded systems.
#[derive(Default)]
pub struct Chain {
    pub stages: HashMap<String, (Vec<StageSystem>, Vec<spells::Event>)>,
    /// Per HL stage name: its shakes, wand glow and SkinFX ([`StageExtras`]).
    pub extras: HashMap<String, StageExtras>,
}

#[derive(Default)]
enum LoadState {
    #[default]
    NotStarted,
    Loading(Task<LoadResult>),
    Ready,
    Failed,
}

/// What the background load produces (CPU only; GPU resources are made on the main thread).
pub struct LoadResult {
    chains: HashMap<String, Chain>,
    materials: HashMap<String, MatInfo>,
    textures: HashMap<String, crate::ui_theme::TexData>,
    meshes: HashMap<String, render::MeshData>,
    report: Vec<String>,
}

#[derive(Resource, Default)]
pub struct Library {
    state: LoadState,
    /// UE effects quality level (0 Low .. 3 Epic) new effects use: our render quality
    /// (Low/Medium/High/Ultra), or `OPENHL_SPELLVFX_QUALITY=low|medium|high|epic`.
    pub quality: u32,
    pub chains: HashMap<String, Chain>,
    pub materials: HashMap<String, MatInfo>,
    pub stats: LibraryStats,
}

#[derive(Default, Debug, Clone)]
pub struct LibraryStats {
    pub materials: usize,
    pub textures: usize,
}

impl Library {
    pub fn ready(&self) -> bool {
        matches!(self.state, LoadState::Ready)
    }
}

/// A live HL effect (one Niagara system instance).
///
/// Simulation never runs on the frame: each step goes to the dedicated simulation threads
/// ([`sim::pool`]) and comes back as a [`sim::Snapshot`]. The renderer always draws the last
/// finished snapshot (`view`) while the next step runs (double buffering); a step that is not
/// back yet simply leaves the previous one on screen and its time is folded into the next.
#[derive(Component)]
pub struct Effect {
    sim: SimSlot,
    /// The last finished step: what the renderer draws.
    pub view: Arc<sim::Snapshot>,
    pub sys: Arc<LoadedSystem>,
    /// Follow this entity's transform (bolts, bodies); its despawn deactivates the effect.
    pub follow: Option<Entity>,
    /// HL `bAttached` ([`play_anchored`]): ride `follow` keeping the offset the effect spawned
    /// at, in `follow`'s local frame (Bevy m). `Pending` until the first frame reads the
    /// anchor's transform; `None` sits on the anchor itself (bolts, bodies).
    attach: Attach,
    /// UE-space owner rotation (the aim), applied on top of the followed position.
    pub rot_ue: [f32; 4],
    pub age: f32,
    pub max_age: f32,
    /// Deactivated (owner gone / stop requested): no new spawns, finish what's alive.
    pub stopping: bool,
    /// Culled by HL's scalability (distance / instance count, `DeactivateResume`): not
    /// simulated or drawn until back in range.
    pub culled: bool,
    /// The owner as of this frame (UE space), handed to the next step.
    owner: sim::Owner,
    /// Simulation time not yet stepped.
    pending_dt: f32,
    /// Quality level index into [`LoadedSystem::tiers`].
    tier: usize,
    /// This frame's body points (owner space, UE cm) from the [`OnBody`] character's skeleton.
    body_pts: Option<Arc<Vec<[f32; 3]>>>,
    /// Stream C: the normals + triangles over `body_pts` when they are the character's real
    /// surface (`bodysurf`), for the skeletal-mesh DI.
    body_topo: Option<Arc<hlassets::niagara::gpu::BodyTopo>>,
    /// The floor under the effect ([`ground_effects`]), handed to every step.
    ground: Option<sim::Ground>,
    /// The colliders around the effect (walls, props, bodies: [`ColliderScene`]), for HL's
    /// collision modules (runtime `sim::SceneQuery`, spellpass 2026-10-28).
    world: Option<Arc<dyn sim::SceneQuery>>,
    /// The floor was looked for (still effects look once; following ones every frame).
    ground_looked: bool,
    /// User parameters to set before the next step (HL's per-frame component updates: a beam's
    /// `User.TargetLOC`, a fade's `User.Alpha` / `User.FadeOut`).
    pub(crate) user_set: Vec<(String, Vec<u8>)>,
    /// The age it was deactivated at (it finishes its particles from there).
    stop_age: Option<f32>,
    /// Seconds of its stage it still has to fast-forward through ([`PlayScope::elapsed`]).
    catchup: f32,
}

/// HL's `FXAdjustments_Location` for an effect on a body.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
enum Place {
    /// Where it was played (the hit point).
    #[default]
    Spawn,
    /// `ObjectBottomLoc`: the body's feet.
    Bottom,
    /// `ObjectCenterLoc`: the body's centre.
    Center,
    /// A world point worked out by the caller (a prop's bottom / centre from its bounds).
    World(Vec3),
    /// The tip of the wand it rides ([`WAND_TIP_LOCAL`]; HL's wand stages are attached to the
    /// wand's tip socket). On an anchor that is not a wand: where it was played.
    WandTip,
}

impl Place {
    fn of(location: Option<&str>) -> Place {
        match location {
            Some("ObjectBottomLoc" | "GroundBelowLoc") => Place::Bottom,
            Some("ObjectCenterLoc") => Place::Center,
            Some("WandtipLoc") => Place::WandTip,
            _ => Place::Spawn,
        }
    }
}

/// The stages HL attaches to the caster's wand tip: prep, muzzle, beam, hold, end, Protego's wand
/// glow, Incendio's flame.
pub fn wand_stage(stage: Stage) -> bool {
    matches!(stage, Stage::PrepMuzzle | Stage::Muzzle | Stage::ProjectileFired | Stage::ChargingMuzzle | Stage::EndMuzzle | Stage::ProtegoMuzzle | Stage::Flame)
}

/// `OPENHL_SPELLVFX_WAND_TIP=0`: wand stages sit where the cast formula put them (`cast_origin`, a
/// fixed offset from the body) in the wand's frame, as before 2026-10-28, instead of on the drawn
/// wand's tip.
pub fn wand_tip_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_WAND_TIP").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_SPELLVFX_BODY_EXTENT=0`: every body gives HL's `User.TargetSizeWS` a human's extents
/// ([`lifetime::BODY_EXTENT_CM`]), as before 2026-10-28, instead of a creature's own hit volume.
pub fn body_extent_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_BODY_EXTENT").is_ok_and(|v| v.trim() == "0"))
}

/// A deactivated effect is despawned this long after it was deactivated if it has not finished.
const STOP_GRACE_S: f32 = 5.0;
/// Attached (wand / body) effects never outlive this (s), whatever they loop.
const ATTACHED_MAX_AGE: f32 = 40.0;
/// Effects on a world object (Levioso's float aura holds a prop for HL's 60 s) never outlive this.
pub const OBJECT_MAX_AGE: f32 = 65.0;

/// How an effect rides its `follow` entity (see [`Effect::attach`]).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Attach {
    /// On the followed entity's position (a bolt, a body).
    None,
    /// Attached at spawn; the local offset is taken from the anchor's first read transform.
    Pending,
    /// Attached: owner = anchor.transform_point(offset), turned by anchor rotation × the second
    /// (the effect's rotation in the anchor's frame at spawn, HL's attached relative rotation).
    Offset(Vec3, Quat),
}

/// `OPENHL_SPELLVFX_SOCKET_ROT=0`: attached effects keep the aim's rotation instead of turning
/// with the wand socket / body they ride (before 2026-10-19).
pub fn socket_rotation_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_SOCKET_ROT").is_ok_and(|v| v.trim() == "0"))
}

/// A Bevy rotation as the UE quaternion of the same turn (the Y/Z swap of [`to_ue`] is a
/// reflection, so the axis swaps and the angle flips); its own inverse.
pub fn quat_to_ue(q: Quat) -> [f32; 4] {
    [-q.x, -q.z, -q.y, q.w]
}
pub fn quat_from_ue(q: [f32; 4]) -> Quat {
    Quat::from_xyzw(-q[0], -q[2], -q[1], q[3]).normalize()
}

/// How a stage is played beyond its anchor ([`play_impl`]).
#[derive(Default, Clone)]
pub struct PlayOpts {
    /// What it plays on, for HL's class filters ([`filters_pass_ctx`]).
    pub ctx: Option<TargetCtx>,
    /// A world object: what its mesh-sampling emitters see and how big it is.
    pub object: Option<ObjectBody>,
}

/// A world object a stage plays on: points over its mesh (relative to the play position, Bevy
/// m), its HL owner scale, and its half height (for `ObjectBottomLoc`).
#[derive(Clone, Debug)]
pub struct ObjectBody {
    pub points: Vec<Vec3>,
    pub scale: f32,
    pub half_height: f32,
    /// Its full extents (UE cm): HL's `User.TargetSizeWS` (actor extents) for attached systems.
    pub extent_cm: [f32; 3],
}

/// Where an effect spawned at `world` sits in `anchor`'s local frame (Bevy m), so it can ride the
/// anchor as HL's `bAttached` components ride the caster's wand.
fn anchor_offset(anchor: &GlobalTransform, world: Vec3) -> Vec3 {
    anchor.affine().inverse().transform_point3(world)
}

/// The world position of an [`anchor_offset`] on the anchor as it is now.
fn anchored(anchor: &GlobalTransform, offset: Vec3) -> Vec3 {
    anchor.transform_point(offset)
}

/// The wand tip in the wand's own frame (m): `SK_Wands_Wand01`'s mesh runs along its local +Y
/// from -0.052 to +0.294 m (its glTF bounds; the skeleton is one `root` bone, no tip socket).
pub const WAND_TIP_LOCAL: Vec3 = Vec3::new(0.0, 0.294, 0.0);

/// The world point of `body`'s wand tip, when its wand ([`wand_anchor`]) is found.
pub fn wand_tip(body: Entity, children: &Query<&Children>, names: &Query<&Name>, gts: &Query<&GlobalTransform>) -> Option<(Entity, Vec3)> {
    let wand = wand_anchor(body, children, names);
    let gt = gts.get(wand).ok()?;
    let is_wand = names.get(wand).is_ok_and(|n| n.as_str() == "Wand");
    Some((wand, if is_wand { gt.transform_point(WAND_TIP_LOCAL) } else { gt.translation() }))
}

/// The entity HL's attached spell effects ride on `body` (a character or its visual): its wand
/// (`net::wand`, a child of the rig's `SKT_RightHand`), else that socket, else `body` itself.
pub fn wand_anchor(body: Entity, children: &Query<&Children>, names: &Query<&Name>) -> Entity {
    let find = |want: &str| children.iter_descendants(body).find(|&d| names.get(d).is_ok_and(|n| n.as_str() == want));
    find("Wand").or_else(|| find("SKT_RightHand")).unwrap_or(body)
}

/// The effect samples this character's skeleton: its systems that read a skeletal mesh follow
/// the character and get its joint positions every frame (HL attaches them to the mesh
/// component: Glacius' ice on the frozen body, Incendio's burning target).
#[derive(Component)]
pub struct OnBody(pub Entity);

enum SimSlot {
    /// Here, ready for the next step.
    Idle(Box<sim::Instance>),
    /// Out on a simulation thread.
    Busy,
    /// Lost (a step panicked): finish with what is on screen.
    Gone,
}

/// An effect showing `0`'s Protego shield (stopped when the shield drops).
#[derive(Component)]
pub struct ProtegoOf(pub Entity);

/// Ask a following effect to stop (e.g. Protego lowered).
#[derive(Component)]
pub struct StopEffect;

/// Hold an effect at its age `at` (s) for as long as this is on it: its simulation pauses there
/// (the materials keep animating), local-space emitters keep following the owner, and
/// world-space emitters (sparks thrown off on the way) are not drawn while held. Removing it
/// (or [`StopEffect`]) lets the effect play out from there. A held Protego: HL's
/// `VFX_NS_Protego_Avatar_Activate_V3` is a ~1 s burst whose shield meshes are fully formed at
/// ~0.3 s; held there, it is one shield for the whole hold.
#[derive(Component)]
pub struct Sustain {
    pub at: f32,
}

/// Simulation time an effect of age `age` may advance by this frame (`dt`), held at `at`.
pub fn sustained_step(age: f32, dt: f32, at: Option<f32>) -> f32 {
    match at {
        Some(at) => dt.min((at - age).max(0.0)),
        None => dt,
    }
}

/// A [`Stage::Frozen`] effect: after `secs` (the stun) it stops and the body breaks out
/// ([`Stage::BreakoutFrozen`]).
#[derive(Component)]
pub struct FreezeFor {
    pub spell: Spell,
    pub secs: f32,
}

/// Ends freezes: stops the ice and plays the break-out on the same body.
fn end_freezes(mut commands: Commands, lib: Option<Res<Library>>, q: Query<(Entity, &Effect, &FreezeFor, &OnBody)>, gts: Query<&GlobalTransform>) {
    let Some(lib) = lib.filter(|l| l.ready()) else { return };
    let mut done: Vec<Entity> = vec![];
    for (e, fx, f, b) in &q {
        if fx.age < f.secs {
            continue;
        }
        commands.entity(e).try_remove::<FreezeFor>().try_insert(StopEffect);
        // One break-out per body, however many ice systems it wore.
        if done.contains(&b.0) {
            continue;
        }
        done.push(b.0);
        if let Ok(t) = gts.get(b.0) {
            play_on_body(&mut commands, &lib, Some(f.spell), Stage::BreakoutFrozen, t.translation(), Vec3::NEG_Z, b.0, None, true);
        }
    }
}

pub struct SpellVfxPlugin;

impl Plugin for SpellVfxPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Library>().add_plugins(scorch::ScorchPlugin);
        render::build(app);
        // Systems loaded on demand (level-placed VFX, `world::levelfx`).
        late::build(app);
        lifetime::build(app);
        // Bone bundles, camera shakes, wand glow, SkinFX, Arresto's time dilation; Transformation.
        present::build(app);
        // Spell feel G5 / G6: impact shakes, hit-stop, perfect block / dodge.
        feel::build(app);
        skinfx::build(app);
        // Revelio's stencil outline material (stream C).
        revelio::build(app);
        transform::build(app);
        app.init_resource::<SimStats>()
            .add_systems(Update, (load_library, demo_world_fx, end_freezes, trace_effects, log_lazy_gpu))
            .add_systems(PostUpdate, (lifetime::stage_runs, ground_effects, step_effects).chain().after(TransformSystems::Propagate).before(render::draw_effects));
    }
}

/// How far above an effect the floor ray starts, and how far down it looks (m).
const GROUND_RAY_LIFT: f32 = 0.25;
const GROUND_RAY_REACH: f32 = 8.0;

/// The floor under each colliding spell effect ([`LoadedSystem::collides`]): one physics ray
/// straight down against the static world (not characters, not trigger volumes). HL's sparks
/// collide with the depth buffer (GPU) or physics traces (CPU); the hit becomes the effect's
/// [`sim::Ground`], the plane both see. Still effects (impacts) look once at spawn; effects that
/// follow something (bolts) look every frame. `OPENHL_SPELLVFX_GROUND=0` turns it off (A/B).
#[allow(clippy::type_complexity)]
fn ground_effects(
    spatial: SpatialQuery,
    mut effects: Query<&mut Effect>,
    bodies: Query<&RigidBody>,
    sensors: Query<(), With<Sensor>>,
    colliders: Query<(&avian3d::prelude::Collider, Option<&avian3d::prelude::Position>, Option<&avian3d::prelude::Rotation>, Option<&GlobalTransform>, Option<&avian3d::prelude::CollisionLayers>)>,
) {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *OFF.get_or_init(|| std::env::var("OPENHL_SPELLVFX_GROUND").is_ok_and(|v| v == "0")) {
        return;
    }
    let solid = |e: Entity| !sensors.contains(e) && bodies.get(e).is_ok_and(|b| *b == RigidBody::Static);
    let world_on = hlassets::niagara::sim::world_collision_enabled();
    for mut fx in &mut effects {
        if !fx.sys.collides || (fx.ground_looked && fx.follow.is_none()) {
            continue;
        }
        fx.ground_looked = true;
        let at = from_ue(fx.owner.position) + Vec3::Y * GROUND_RAY_LIFT;
        fx.ground = spatial.cast_ray_predicate(at, Dir3::NEG_Y, GROUND_RAY_REACH, true, &SpatialQueryFilter::from_mask(crate::world::colliders::WITHOUT_BLOCKERS), &solid).map(|h| {
            let n = h.normal.normalize_or(Vec3::Y);
            sim::Ground { point: to_ue(at - Vec3::Y * h.distance), normal: [n.x, n.z, n.y] }
        });
        // HL collides its sparks / debris with the scene (depth buffer, physics traces): hand the
        // simulation the colliders around the effect, bodies included (not the invisible blockers
        // characters walk into, not trigger volumes).
        if world_on {
            let c = from_ue(fx.owner.position);
            let aabb = avian3d::prelude::ColliderAabb::new(c, Vec3::splat(WORLD_HALF_M));
            let shapes: Vec<(avian3d::prelude::Collider, Vec3, Quat)> = spatial
                .aabb_intersections_with_aabb(aabb)
                .into_iter()
                .filter(|e| !sensors.contains(*e))
                .filter_map(|e| colliders.get(e).ok())
                .filter(|(_, _, _, _, l)| l.is_none_or(|l| (l.memberships & crate::world::colliders::WITHOUT_BLOCKERS) != avian3d::prelude::LayerMask::NONE))
                .filter_map(|(col, p, r, gt, _)| {
                    let (pos, rot) = match (p, r) {
                        (Some(p), Some(r)) => (p.0, r.0),
                        _ => gt.map(|g| (g.translation(), g.rotation()))?,
                    };
                    Some((col.clone(), pos, rot))
                })
                .take(WORLD_MAX_SHAPES)
                .collect();
            fx.world = (!shapes.is_empty()).then(|| Arc::new(ColliderScene { shapes }) as Arc<dyn sim::SceneQuery>);
        }
    }
}

/// Colliders around an effect are gathered this far out (m; the simulation's 600 cm view region).
const WORLD_HALF_M: f32 = 6.0;
/// At most this many colliders per effect.
const WORLD_MAX_SHAPES: usize = 48;

/// A snapshot of the colliders around an effect, traced on the simulation threads
/// (`OPENHL_NIAGARA_WORLD_COLLISION=0`: the floor plane only).
struct ColliderScene {
    shapes: Vec<(avian3d::prelude::Collider, Vec3, Quat)>,
}

impl sim::SceneQuery for ColliderScene {
    fn trace(&self, a: [f32; 3], b: [f32; 3]) -> Option<sim::SceneHit> {
        let (a, b) = (from_ue(a), from_ue(b));
        let d = b - a;
        let len = d.length();
        if len < 1e-5 {
            return None;
        }
        let dir = d / len;
        let mut best: Option<(f32, Vec3)> = None;
        for (col, p, r) in &self.shapes {
            // Entering a surface, never leaving one from inside (a ray starting in a body).
            if col.contains_point(*p, *r, a) {
                continue;
            }
            if let Some((t, n)) = col.cast_ray(*p, *r, a, dir, len, false)
                && n.dot(dir) < 0.0
                && best.is_none_or(|(bt, _)| t < bt)
            {
                best = Some((t, n));
            }
        }
        best.map(|(t, n)| {
            let n = n.normalize_or(Vec3::Y);
            sim::SceneHit::new(to_ue(a + dir * t), [n.x, n.z, n.y])
        })
    }
}

/// UE (cm, Z-up) ↔ Bevy (m, Y-up): swap Y/Z, scale.
pub fn to_ue(v: Vec3) -> [f32; 3] {
    [v.x * 100.0, v.z * 100.0, v.y * 100.0]
}
pub fn from_ue(v: [f32; 3]) -> Vec3 {
    Vec3::new(v[0], v[2], v[1]) * 0.01
}

/// UE quaternion turning +X to the (Bevy) direction `dir`, no roll.
pub fn aim_rotation_ue(dir: Vec3) -> [f32; 4] {
    let d = dir.normalize_or(Vec3::NEG_Z);
    let (x, y, z) = (d.x, d.z, d.y);
    let yaw = y.atan2(x).to_degrees() as f64;
    let pitch = z.clamp(-1.0, 1.0).asin().to_degrees() as f64;
    let q = hlassets::decode::math::DQ::from_rotator(pitch, yaw, 0.0);
    [q.x as f32, q.y as f32, q.z as f32, q.w as f32]
}

/// UE effects quality level for our render quality (`OPENHL_SPELLVFX_QUALITY` overrides).
fn quality_level(settings: Option<&crate::render::RenderSettings>) -> u32 {
    if let Ok(v) = std::env::var("OPENHL_SPELLVFX_QUALITY") {
        match v.trim().to_ascii_lowercase().as_str() {
            "low" | "0" => return scalability::LOW,
            "medium" | "1" => return scalability::MEDIUM,
            "high" | "2" => return scalability::HIGH,
            "epic" | "ultra" | "3" => return scalability::EPIC,
            _ => {}
        }
    }
    spell_quality(settings.map(|s| s.quality))
}

/// Our render quality → the UE effects quality level the spell systems run at. HL's own
/// scalability halves spell projectile / impact spawn counts below Epic
/// (`Engine.<Emitter>.SpawnCountScale` 0.5 at High, 1 at Epic), and the sim runs off-frame, so
/// our High plays HL's full Epic counts like Ultra does (docs/design/spell-vfx-audit.md §4);
/// Medium and Low keep HL's own Medium / Low. `OPENHL_SPELLVFX_QUALITY` overrides (above).
fn spell_quality(q: Option<crate::render::Quality>) -> u32 {
    match q {
        Some(crate::render::Quality::VeryLow | crate::render::Quality::Low) => scalability::LOW,
        Some(crate::render::Quality::Medium) => scalability::MEDIUM,
        Some(crate::render::Quality::High | crate::render::Quality::Ultra) => scalability::EPIC,
        None => scalability::HIGH,
    }
}

fn load_library(
    mut lib: ResMut<Library>,
    settings: Option<Res<crate::render::RenderSettings>>,
    mut images: ResMut<Assets<Image>>,
    mut mats: ResMut<Assets<render::SpellVfxMaterial>>,
    mut gpu: ResMut<render::GpuLibrary>,
    mut meshes: ResMut<Assets<Mesh>>,
) {
    let q = quality_level(settings.as_deref());
    if lib.quality != q {
        lib.quality = q;
    }
    match &mut lib.state {
        LoadState::NotStarted => {
            if !real_enabled() {
                lib.state = LoadState::Failed;
                info!("spellvfx: OPENHL_SPELLVFX=placeholder — HL spell VFX off (placeholder visuals)");
                return;
            }
            let task = AsyncComputeTaskPool::get().spawn(async move { load_all() });
            lib.state = LoadState::Loading(task);
        }
        LoadState::Loading(task) => {
            let Some(res) = block_on(future::poll_once(task)) else { return };
            let LoadResult { chains, materials, textures, meshes: mesh_data, report } = res;
            for r in &report {
                info!("spellvfx: {r}");
            }
            let mut tex_handles = HashMap::new();
            for (path, t) in textures {
                let mut img = t.into_image();
                img.sampler = bevy::image::ImageSampler::Descriptor(bevy::image::ImageSamplerDescriptor {
                    address_mode_u: bevy::image::ImageAddressMode::Repeat,
                    address_mode_v: bevy::image::ImageAddressMode::Repeat,
                    mag_filter: bevy::image::ImageFilterMode::Linear,
                    min_filter: bevy::image::ImageFilterMode::Linear,
                    mipmap_filter: bevy::image::ImageFilterMode::Linear,
                    ..default()
                });
                tex_handles.insert(path, images.add(img));
            }
            gpu.build(&materials, &tex_handles, &mut images, &mut mats);
            for (k, m) in mesh_data {
                gpu.meshes.insert(k, Arc::new(m));
            }
            let _ = &mut meshes;
            lib.stats.materials = materials.len();
            lib.stats.textures = tex_handles.len();
            lib.chains = chains;
            lib.materials = materials;
            lib.state = LoadState::Ready;
        }
        LoadState::Ready | LoadState::Failed => {}
    }
}

/// `OPENHL_SPELLMAT_PARAM_BINDINGS=0`: renderers draw with their material instance's own scalars,
/// ignoring HL's `MaterialParameterBindings` (as before RC49-fix).
fn param_bindings_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPELLMAT_PARAM_BINDINGS").as_deref() != Ok("0"))
}

/// Niagara sprite / ribbon renderers' `MaterialParameterBindings` to emitter or system values:
/// UE sets that scalar on the renderer's material instance every frame. HL's lens-flare v03 core
/// (`VFX_MI_GlowSharp_Tight`) binds `FadeDistance` (its depth fade, 3 cm on the instance) to the
/// emitter's `FadeDistance` (100 cm): at an impact the 3.84 m, colour-100 core fades out against
/// the struck body instead of blowing it out white (RC49 WATCH a2, Glacius' `ImpactA`). The values
/// are read off the system data set after one simulated tick (they are set by the emitter spawn
/// scripts) and baked into a material variant keyed "<material>#<param>=<value>".
fn bind_material_params(cs: &Arc<sim::CompiledSystem>, materials: &mut [Vec<Option<String>>]) -> usize {
    let mut wants: Vec<(usize, usize, String, String)> = vec![];
    for (ei, e) in cs.emitters.iter().enumerate() {
        for (ri, r) in e.emitter.renderers.iter().enumerate() {
            if r.material.is_none() {
                continue;
            }
            for b in r.props.array("MaterialParameterBindings").unwrap_or(&[]).iter().filter_map(|v| v.as_struct()) {
                let (Some(param), Some(var)) = (b.name("MaterialParameterName"), b.strukt("ResolvedNiagaraVariable").and_then(|v| v.name("Name"))) else { continue };
                // Per-particle values can't be a material constant; UE 4.27 binds emitter / system ones.
                if var.starts_with("Particles.") || param.is_empty() || param == "None" {
                    continue;
                }
                wants.push((ei, ri, param.to_owned(), var.to_owned()));
            }
        }
    }
    if wants.is_empty() {
        return 0;
    }
    let mut inst = sim::Instance::new(cs.clone(), 1);
    inst.tick(1.0 / 60.0);
    let snap = inst.snapshot();
    let mut n = 0;
    for (ei, ri, param, var) in wants {
        let Some(v) = snap.system_float(cs, &var).and_then(|c| c.first().and_then(|s| s.first().copied())).filter(|v| v.is_finite()) else { continue };
        let Some(slot) = materials.get_mut(ei).and_then(|m| m.get_mut(ri)) else { continue };
        let Some(base) = slot.clone() else { continue };
        *slot = Some(format!("{base}#{param}={v}"));
        n += 1;
    }
    n
}

/// "<material>#<param>=<value>#..." → (material, bindings); `None` for a plain key.
fn split_bound_key(key: &str) -> Option<(&str, Vec<(String, f32)>)> {
    let mut parts = key.split('#');
    let path = parts.next()?;
    let binds: Vec<(String, f32)> = parts.filter_map(|kv| kv.split_once('=')).filter_map(|(k, v)| Some((k.to_owned(), v.parse().ok()?))).collect();
    (!binds.is_empty()).then_some((path, binds))
}

/// `OPENHL_SPELLVFX_GPU_EAGER=1`: every GPU emitter's compute shader is parsed at load, as before
/// 1.0.4 (A/B). Default: parsed when its effect first plays (`hlassets::niagara::gpu::LazyProgram`):
/// the library's 783 parsed programs were ~200 MiB of heap, most of them for effects a session
/// never shows. The parse runs on the simulation thread that ticks the effect, never in a frame.
fn gpu_eager() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_SPELLVFX_GPU_EAGER").is_ok_and(|v| v.trim() == "1"))
}

/// A GPU emitter's program as [`build_gpu`] made it.
enum BuiltGpu {
    Parsed(Arc<hlassets::niagara::gpu::GpuProgram>),
    Lazy(Arc<hlassets::niagara::gpu::LazyProgram>),
}

impl BuiltGpu {
    fn attach(self, cs: &mut sim::CompiledSystem, emitter: usize) {
        match self {
            BuiltGpu::Parsed(p) => cs.attach_gpu([(emitter, p)]),
            BuiltGpu::Lazy(p) => cs.attach_gpu_lazy([(emitter, p)]),
        }
    }
}

/// HL's compute shaders for `scripts` (found in the shader archives or the cache), parsed now or
/// on first use ([`gpu_eager`]).
fn build_gpu(p: &hlassets::provider::Provider, scripts: &[asset::Script], cache: Option<&std::path::Path>) -> Vec<anyhow::Result<BuiltGpu>> {
    use hlassets::niagara::gpu;
    if gpu_eager() {
        gpu::build_programs(p, scripts, cache).into_iter().map(|r| r.map(BuiltGpu::Parsed)).collect()
    } else {
        gpu::build_programs_lazy(p, scripts, cache).into_iter().map(|r| r.map(BuiltGpu::Lazy)).collect()
    }
}

/// Every 30 s while it changes: how many GPU emitter programs were compiled on first use.
fn log_lazy_gpu(time: Res<Time<Real>>, mut last: Local<(f32, u64)>) {
    let now = time.elapsed_secs();
    if now - last.0 < 30.0 {
        return;
    }
    last.0 = now;
    let (n, total_ms, max_ms) = hlassets::niagara::gpu::lazy_stats();
    if n != last.1 {
        last.1 = n;
        info!("spellvfx: {n} GPU emitter program(s) compiled on first use so far ({total_ms:.0} ms on simulation threads, longest {max_ms:.1} ms)");
    }
}

/// Background load of everything our spells' HL tools use.
fn load_all() -> LoadResult {
    let t0 = std::time::Instant::now();
    let mut out = LoadResult { chains: HashMap::new(), materials: HashMap::new(), textures: HashMap::new(), meshes: HashMap::new(), report: vec![] };
    let p = match crate::world::direct::shared_provider() {
        Ok(p) => p,
        Err(e) => {
            out.report.push(format!("no install ({e:#}); placeholder visuals"));
            return out;
        }
    };
    // Pass 1: every system the chains use, decoded and compiled (not yet shared).
    let mut chains = vec![];
    let mut pending: HashMap<String, Option<(sim::CompiledSystem, Vec<Vec<Option<String>>>)>> = HashMap::new();
    for (ours, tool) in spells::TOOLS {
        match spells::read_spell(&p, tool) {
            Ok(c) => {
                for s in &c.stages {
                    for fx in &s.systems {
                        if fx.cascade && !cascade_layers_enabled() {
                            continue;
                        }
                        // The bundle's system and its end system (`MultiFX2End_NiagraVfx`).
                        for path in std::iter::once(&fx.system).chain(fx.end_system.iter()) {
                            pending.entry(path.clone()).or_insert_with(|| {
                                let r = asset::load_system(&p, path).and_then(|sys| {
                                    let materials: Vec<Vec<Option<String>>> = sys.emitters.iter().map(|e| e.renderers.iter().map(|r| r.material.clone().or_else(|| r.meshes.first().map(|m| format!("mesh:{m}")))).collect()).collect();
                                    sim::CompiledSystem::new(sys).map(|cs| (cs, materials))
                                });
                                r.map_err(|e| out.report.push(format!("{path}: {e:#}"))).ok()
                            });
                        }
                    }
                }
                chains.push((ours, c));
            }
            Err(e) => out.report.push(format!("{ours}: {tool}: {e:#}")),
        }
    }
    // Extra systems (other modules' world effects), each its own one-stage chain.
    let mut extras: Vec<String> = EXTRA_SYSTEMS.get().map(|f| f(&p)).unwrap_or_default();
    extras.sort();
    extras.dedup();
    for path in &extras {
        pending.entry(path.clone()).or_insert_with(|| {
            let r = asset::load_system(&p, path).and_then(|sys| {
                let materials: Vec<Vec<Option<String>>> = sys.emitters.iter().map(|e| e.renderers.iter().map(|r| r.material.clone().or_else(|| r.meshes.first().map(|m| format!("mesh:{m}")))).collect()).collect();
                sim::CompiledSystem::new(sys).map(|cs| (cs, materials))
            });
            r.map_err(|e| out.report.push(format!("{path}: {e:#}"))).ok()
        });
    }
    // Pass 2: GPU emitters — HL's compute shaders from the shader archives (one streaming pass
    // per archive, cached per game build), run by the DXBC interpreter.
    let t_gpu = std::time::Instant::now();
    let mut gpu_jobs: Vec<(String, usize, asset::Script)> = vec![];
    for (path, v) in &pending {
        if let Some((cs, _)) = v {
            for (i, s) in cs.gpu_scripts() {
                gpu_jobs.push((path.clone(), i, s));
            }
        }
    }
    let cache = hlassets::locate::find_install().ok().and_then(|i| hlassets::locate::cache_dir(&i.build_id).ok()).map(|d| d.join("spellvfx_gpu_v1"));
    let built = build_gpu(&p, &gpu_jobs.iter().map(|j| j.2.clone()).collect::<Vec<_>>(), cache.as_deref());
    let (mut gpu_ok, mut gpu_err) = (0usize, 0usize);
    for ((path, i, _), b) in gpu_jobs.iter().zip(built) {
        match b {
            Ok(prog) => {
                if let Some(Some((cs, _))) = pending.get_mut(path) {
                    prog.attach(cs, *i);
                    gpu_ok += 1;
                }
            }
            Err(e) => {
                gpu_err += 1;
                if gpu_err <= 5 {
                    out.report.push(format!("GPU emitter {path}#{i}: {e:#}"));
                }
            }
        }
    }
    out.report.push(format!(
        "GPU emitters: {gpu_ok} running on HL's compute shaders{}, {gpu_err} without ({:.0} ms)",
        if gpu_eager() { "" } else { " (each compiled when its effect first plays)" },
        t_gpu.elapsed().as_secs_f32() * 1000.0
    ));
    let (mut n_cpu, mut n_gpu, mut n_sys) = (0usize, 0usize, 0usize);
    let mut systems: HashMap<String, Option<Arc<LoadedSystem>>> = HashMap::new();
    // HL's scalability: each system's effect type (shared, loaded once) + its overrides.
    let mut effect_types: HashMap<String, Option<hlassets::props::Properties>> = HashMap::new();
    for (path, v) in pending {
        let ls = v.map(|(cs, materials)| {
            let et = cs.system.effect_type.as_ref().and_then(|t| effect_types.entry(t.clone()).or_insert_with(|| scalability::load_effect_type(&p, t)).clone());
            let tiers = [0, 1, 2, 3].map(|q| scalability::resolve(&cs.system, et.as_ref(), q));
            n_sys += 1;
            for e in cs.emitters.iter().filter(|e| e.emitter.enabled) {
                match (e.runnable(), e.emitter.gpu) {
                    (true, false) => n_cpu += 1,
                    (true, true) => n_gpu += 1,
                    _ => {}
                }
            }
            let collides = cs.emitters.iter().any(|e| e.runnable() && e.uses_collision());
            let compiled = Arc::new(cs);
            let mut materials = materials;
            if param_bindings_enabled() {
                bind_material_params(&compiled, &mut materials);
            }
            Arc::new(LoadedSystem { path: path.clone(), compiled, materials, tiers, collides })
        });
        systems.insert(path, ls);
    }
    for (ours, chain) in chains {
        let mut c = Chain::default();
        for s in &chain.stages {
            let mut list = vec![];
            for fx in &s.systems {
                if let Some(Some(ls)) = systems.get(&fx.system) {
                    list.push(StageSystem {
                        sys: ls.clone(),
                        overrides: fx.user_overrides.clone(),
                        filters: fx.filters.clone(),
                        attached: fx.attached,
                        ignore_deactivate: fx.ignore_deactivate,
                        fade_out: fx.fade_out,
                        end_system: fx.end_system.as_ref().and_then(|e| systems.get(e).cloned().flatten()),
                        location: fx.location.clone(),
                        bones: fx.bones.clone(),
                        max_bones: fx.max_bones,
                    });
                }
            }
            // A plain cast never plays a talent / Ancient Magic SkinFX twin (HL's `FXFilter_SpellUpgrade`).
            let skin_fx = skinfx::plain_cast(&s.skin_fx);
            let extras = StageExtras { shakes: s.shakes.clone(), wand_params: s.wand_params.clone(), skin_fx };
            if !extras.is_empty() {
                c.extras.insert(s.name.clone(), extras);
            }
            let events = s.events.iter().filter(|e| !e.path.to_ascii_lowercase().contains("motion")).cloned().collect();
            if !s.name.ends_with("Motion") {
                c.stages.insert(s.name.clone(), (list, events));
            }
        }
        out.chains.insert(ours.to_owned(), c);
    }
    let mut n_extra = 0;
    for path in &extras {
        if let Some(Some(ls)) = systems.get(path) {
            let mut c = Chain::default();
            c.stages.insert("World".to_owned(), (vec![StageSystem::world(ls.clone())], vec![]));
            out.chains.insert(extra_key(path), c);
            n_extra += 1;
        }
    }
    if !extras.is_empty() {
        out.report.push(format!("{n_extra} of {} extra world systems loaded", extras.len()));
    }
    // A material a Niagara emitter draws with keeps the Niagara (front-flip) lit normal even when a
    // spell's Cascade layer shares it: the result no longer depends on load order (lit spell smoke
    // turned near-black under view-facing normals, spelllit A/B 2026-10-15).
    let niagara_mats: std::collections::HashSet<&String> = systems.values().flatten().flat_map(|ls| ls.compiled.emitters.iter().filter(|e| !e.cascade)).flat_map(|e| e.emitter.renderers.iter()).flat_map(|r| r.material.iter().chain(r.override_materials.iter().flatten())).collect();
    // Materials, textures and meshes of every renderer.
    for ls in systems.values().flatten() {
        for (ei, e) in ls.compiled.emitters.iter().enumerate() {
            for (ri, r) in e.emitter.renderers.iter().enumerate() {
                for path in r.material.iter().chain(r.override_materials.iter().flatten()) {
                    let first = !out.materials.contains_key(path);
                    let mi = out.materials.entry(path.clone()).or_insert_with(|| render::mat_info(&p, path, &r.kind));
                    let niagara = niagara_mats.contains(path);
                    render::view_face_for(mi, e.cascade && !niagara, first || niagara);
                }
                for m in &r.meshes {
                    let key = format!("mesh:{m}");
                    if !out.meshes.contains_key(&key)
                        && let Some(md) = render::load_mesh(&p, m)
                    {
                        // The mesh's own material(s) when the renderer has no override.
                        for mp in md.materials.iter().flatten() {
                            let first = !out.materials.contains_key(mp);
                            let mi = out.materials.entry(mp.clone()).or_insert_with(|| render::mat_info(&p, mp, "mesh"));
                            render::view_face_for(mi, e.cascade, first);
                        }
                        out.meshes.insert(key, md);
                    }
                }
                let _ = (ei, ri);
            }
        }
    }
    // Renderer-bound variants (`bind_material_params`): "<material>#<param>=<value>...".
    for ls in systems.values().flatten() {
        for (ei, e) in ls.compiled.emitters.iter().enumerate() {
            for (ri, r) in e.emitter.renderers.iter().enumerate() {
                let Some(Some(key)) = ls.materials.get(ei).and_then(|v| v.get(ri)) else { continue };
                if out.materials.contains_key(key) {
                    continue;
                }
                let Some((path, binds)) = split_bound_key(key) else { continue };
                let mut mi = render::mat_info_bound(&p, path, &r.kind, &binds);
                render::view_face_for(&mut mi, e.cascade && !niagara_mats.contains(&path.to_owned()), true);
                out.materials.insert(key.clone(), mi);
            }
        }
    }
    let tex_paths: std::collections::BTreeSet<String> = out.materials.values().flat_map(|m| m.textures.iter().flatten().cloned()).collect();
    for path in tex_paths {
        match crate::ui_theme::load_tex_vfx(&p, &path, 1024) {
            Ok(t) => {
                out.textures.insert(path, t);
            }
            Err(e) => out.report.push(format!("texture {path}: {e:#}")),
        }
    }
    let ms = t0.elapsed().as_secs_f32() * 1000.0;
    out.report.push(format!(
        "loaded {} spell chains, {n_sys} Niagara systems ({n_cpu} CPU emitters on the VectorVM, {n_gpu} GPU emitters on their compute shaders), {} materials, {} textures, {} meshes in {ms:.0} ms",
        out.chains.len(),
        out.materials.len(),
        out.textures.len(),
        out.meshes.len()
    ));
    out
}

/// What [`play`] produced, so callers fall back to the placeholder for whatever is missing.
#[derive(Default, Debug)]
pub struct Played {
    /// Effect entities spawned (empty = no HL visual for this stage).
    pub effects: Vec<Entity>,
    /// HL's own Wwise events for the stage were queued.
    pub sound: bool,
}

impl Played {
    pub fn visual(&self) -> bool {
        !self.effects.is_empty()
    }
}

/// Plays `stage` of `spell` (Protego stages ignore `spell`) at `pos` aiming along `dir`:
/// its systems as [`Effect`]s when `visual` (following `follow` if given), and its Wwise events
/// when `sfx` is given. Nothing happens before the [`Library`] is ready.
pub fn play(commands: &mut Commands, lib: &Library, spell: Option<Spell>, stage: Stage, pos: Vec3, dir: Vec3, follow: Option<Entity>, sfx: Option<&mut MessageWriter<crate::sfx::SfxEvent>>, visual: bool) -> Played {
    play_impl(commands, lib, spell, stage, pos, dir, follow, None, sfx, visual, &PlayOpts::default())
}

/// [`play`] for a stage HL plays on a character: the bundles HL marks `bAttached` (every
/// prep / muzzle wand effect, Incendio's flame, Levioso's and Glacius' actor impacts) ride
/// `anchor` (the caster's wand from [`wand_anchor`], or the victim) keeping the offset they
/// spawned at, as the attached Niagara component moves with the hand through the cast
/// animation and with the body when it strafes; world bundles (impacts, fizzles) stay put.
/// Before this every stage was played in the world at the fire origin, so a wand glow stayed
/// behind a moving caster and Incendio's blast burned where the spin started
/// (docs/design/spell-vfx-audit.md §3).
#[allow(clippy::too_many_arguments)]
pub fn play_anchored(commands: &mut Commands, lib: &Library, spell: Option<Spell>, stage: Stage, pos: Vec3, dir: Vec3, anchor: Option<Entity>, sfx: Option<&mut MessageWriter<crate::sfx::SfxEvent>>, visual: bool) -> Played {
    play_impl(commands, lib, spell, stage, pos, dir, None, anchor, sfx, visual, &PlayOpts::default())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn play_impl(commands: &mut Commands, lib: &Library, spell: Option<Spell>, stage: Stage, pos: Vec3, dir: Vec3, follow: Option<Entity>, anchor: Option<Entity>, sfx: Option<&mut MessageWriter<crate::sfx::SfxEvent>>, visual: bool, opts: &PlayOpts) -> Played {
    let mut out = Played::default();
    if !lib.ready() {
        // Loud: whatever plays now is the placeholder, not HL's effect.
        let why = match lib.state {
            LoadState::Failed => "unavailable (OPENHL_SPELLVFX=placeholder or no install)",
            _ => "still loading",
        };
        warn!("spellvfx: {spell:?} {stage:?}: HL library {why}: PLACEHOLDER visuals");
        return out;
    }
    let key = match spell {
        _ if stage.is_protego() => "Protego".to_owned(),
        Some(s) => spell_key(s).to_owned(),
        None => return out,
    };
    let Some(chain) = lib.chains.get(&key) else { return out };
    let lifetimes = lifetime::enabled();
    // HL's stage transitions: the caster firing ends its prep; a bolt claims the caster's muzzle
    // and beam (`lifetime::StageCmd`). A body hit is remembered for beams that hold on it.
    if lifetimes {
        // Only a drawn fire ends the prep: our own cast's sound-only echo from the server arrives
        // before our predicted `FireWand` and must not cut the prep it predicted.
        if let Some(a) = anchor
            && visual
            && matches!(stage, Stage::Muzzle | Stage::ProjectileFired | Stage::Flame | Stage::Hit)
        {
            commands.spawn(lifetime::StageCmd::EndPrep { key: key.clone(), anchor: a });
        }
        if let (Stage::Projectile, Some(bolt)) = (stage, follow) {
            commands.spawn(lifetime::StageCmd::LinkBolt { key: key.clone(), bolt, origin: pos, waited: 0.0 });
        }
        if matches!(stage, Stage::HitActor | Stage::HitBlocked | Stage::HitDeflected) {
            commands.spawn(lifetime::HitMark { key: key.clone(), pos, body: anchor, age: 0.0 });
        }
    }
    // The Wwise game object the stage's sounds play on: the caster's wand for its wand stages,
    // the target for a status, else the shared world object (impacts and the flight loop share
    // it, so an impact's `Stop_E_O` reaches the loop as it reaches HL's munition).
    let obj = match stage {
        Stage::PrepMuzzle | Stage::Muzzle | Stage::Flame | Stage::Hit | Stage::ChargingMuzzle | Stage::EndMuzzle | Stage::AffectTarget | Stage::Status | Stage::Frozen | Stage::BreakoutFrozen | Stage::ProtegoMuzzle => anchor.map_or(0, Entity::to_bits),
        _ => 0,
    };
    let mut run_events: Vec<u32> = vec![];
    // Sound and visual may live in different fallback stages (e.g. a silent `HitBlocked`).
    if let Some(sfx) = sfx
        && let Some((_, events)) = stage.names().iter().find_map(|n| chain.stages.get(*n).filter(|(_, e)| !e.is_empty()))
    {
        for ev in events {
            let bank: &'static str = intern(&ev.bank);
            sfx.write(crate::sfx::SfxEvent::at(bank, crate::sfx::SfxTarget::Id(ev.id), pos).on_object(obj));
            run_events.push(ev.id);
        }
        out.sound = true;
    }
    // One HL stage activation for an anchored stage (`lifetime::StageRun`): its attached effects
    // and looping sounds end together.
    let run = (lifetimes && anchor.is_some() && follow.is_none()).then(|| commands.spawn((Name::new(format!("HL stage {key} {stage:?}")), lifetime::StageRun::new(&key, spell, stage, anchor, obj, run_events))).id());
    if !visual {
        return out;
    }
    // The stage's camera shakes, wand glow and SkinFX (`present`).
    if let Some(ex) = stage.names().iter().find_map(|n| chain.extras.get(*n)) {
        commands.spawn(present::ExtrasCmd { extras: ex.clone(), stage, anchor, pos, run });
    }
    let pass = |s: &&StageSystem| filters_pass_ctx(&s.filters, lib.quality, opts.ctx.as_ref());
    let Some((systems, _)) = stage.names().iter().find_map(|n| chain.stages.get(*n).filter(|(s, _)| s.iter().any(|x| pass(&x)))) else {
        info!("spellvfx: {key} {stage:?}: HL has no Niagara system for this stage (target {:?})", opts.ctx);
        return out;
    };
    info!(
        "spellvfx: {key} {stage:?}: HL systems {:?} (quality {})",
        systems.iter().filter(pass).map(|s| s.sys.path.rsplit('/').next().unwrap_or("")).collect::<Vec<_>>(),
        lib.quality
    );
    let scope = current_scope();
    // HL's actor extents (`User.TargetSizeWS`) of the body it plays on: a creature's own hit
    // volume (`shared::enemy::hit_body_for`), else a human's.
    let body_extent = opts.ctx.as_ref().and_then(|c| match c {
        TargetCtx::Body { kind: Some(k), .. } if body_extent_enabled() => {
            let hb = shared::enemy::hit_body_for(k, false);
            Some([hb.radius * 200.0, hb.radius * 200.0, hb.height * 100.0])
        }
        _ => None,
    });
    if stage_log_enabled() {
        info!("stagelog: {key} {stage:?} tick={} unix_ms={} seed={:?} elapsed={:.3} systems={}", scope.tick.map_or(-1.0, |t| t), now_ms(), scope.seed, scope.elapsed, systems.iter().filter(pass).count());
    }
    for (idx, st) in systems.iter().enumerate().filter(|(_, s)| pass(s)) {
        // `MultiFX2_VfxBones`: one effect per bone HL names, riding that bone of the body
        // (`present::bind_bones` finds it; none found = not played, as HL).
        if st.max_bones > 0 {
            let Some(body) = anchor.filter(|_| present::bones_enabled()) else { continue };
            for slot in 0..st.max_bones {
                let seed = stage_seed(&scope, stage as u64, &st.sys.path, ((idx as u64) << 16) | slot as u64, pos);
                let e = spawn_stage_system(commands, lib, &st.sys, &st.overrides, pos, dir, Some(body), false, None, seed, body_extent);
                commands.entity(e).insert(present::BoneBind { body, bones: st.bones.clone(), slot });
                if let Some(run) = run {
                    commands.entity(e).insert(lifetime::InRun { run, ignore_deactivate: st.ignore_deactivate, fade_out: st.fade_out, end_system: st.end_system.clone() });
                }
                out.effects.push(e);
            }
            continue;
        }
        // Followed for every system when the caller follows (a bolt); else HL's attached
        // bundles ride the anchor and the world ones stay where they were played.
        let (f, attach) = match (follow, anchor) {
            (Some(f), _) => (Some(f), false),
            (None, Some(a)) if st.attached => (Some(a), true),
            _ => (None, false),
        };
        let seed = stage_seed(&scope, stage as u64, &st.sys.path, (idx as u64) << 16, pos);
        let e = spawn_stage_system(commands, lib, &st.sys, &st.overrides, pos, dir, f, attach, opts.object.as_ref(), seed, body_extent);
        if let Some(run) = run {
            // World bundles of an anchored stage (Levioso's ground beam) end with it too.
            commands.entity(e).insert(lifetime::InRun { run, ignore_deactivate: st.ignore_deactivate, fade_out: st.fade_out, end_system: st.end_system.clone() });
            if attach && lifetimes {
                let place = match (Place::of(st.location.as_deref()), &opts.object) {
                    // A prop's bottom / centre from the bounds the caller measured (`pos` = its centre).
                    (Place::Bottom, Some(o)) => Place::World(pos - Vec3::Y * o.half_height),
                    (Place::Center, Some(_)) => Place::World(pos),
                    (Place::Spawn, None) if wand_stage(stage) && wand_tip_enabled() => Place::WandTip,
                    (Place::WandTip, _) if !wand_tip_enabled() => Place::Spawn,
                    (p, _) => p,
                };
                commands.entity(e).insert(PlaceAt(place));
            }
        }
        out.effects.push(e);
    }
    out
}

/// The world object a prop fire burns on ([`sim::SurfaceObject`], spellpass fixes 2026-10-28): its
/// bounds as a box in the frame of the anchor the effect follows (Bevy metres), so it moves and
/// turns with the object. `worldfx` puts it on HL's `VFX_NS_FireProp_Flames`, whose flames HL keeps
/// on the burning mesh's own pixels (custom stencil); without it they filled a flat sheet.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct ObjectSurface {
    pub center: Vec3,
    pub axes: [Vec3; 3],
    pub half: Vec3,
}

impl ObjectSurface {
    /// A world AABB (`lo`..`hi`) as seen from `anchor` (the follow entity's transform now).
    pub fn from_world_aabb(lo: Vec3, hi: Vec3, anchor: &GlobalTransform) -> Self {
        let inv = anchor.rotation().inverse();
        let center = anchor.affine().inverse().transform_point3((lo + hi) * 0.5);
        ObjectSurface { center, axes: [inv * Vec3::X, inv * Vec3::Y, inv * Vec3::Z], half: ((hi - lo) * 0.5).abs().max(Vec3::splat(0.01)) }
    }

    /// The box in UE world space from the anchor's transform `t`.
    pub fn world(&self, t: GlobalTransform) -> sim::SurfaceObject {
        let c = t.transform_point(self.center);
        let r = t.rotation();
        let axes = self.axes.map(|a| {
            let w = (r * a).normalize_or(a);
            [w.x, w.z, w.y]
        });
        let half = (self.half * 100.0).to_array();
        let center = to_ue(c);
        let radius = Vec3::from(half).length() + 50.0;
        sim::SurfaceObject { shape: Arc::new(sim::SceneShapes { boxes: vec![sim::SceneBox { center, axes, half }], ..Default::default() }), center, radius }
    }
}

/// Where on its anchor an effect is placed on its first frame ([`Place`]).
#[derive(Component, Clone, Copy)]
struct PlaceAt(Place);

/// A spell's status stage on a body ([`lifetime::SpellStatusFx`]): its run is a status (ended by
/// `on: false`), after `secs` when given.
#[allow(clippy::too_many_arguments)]
pub(crate) fn play_status(commands: &mut Commands, lib: &Library, spell: Spell, stage: Stage, pos: Vec3, dir: Vec3, body: Entity, secs: Option<f32>, ctx: Option<TargetCtx>, sfx: &mut MessageWriter<crate::sfx::SfxEvent>) -> Played {
    let out = play_on_body_ctx(commands, lib, Some(spell), stage, pos, dir, body, ctx, Some(sfx), true);
    // Mark the run (the newest status run of this spell on the body) as a status.
    mark_status(commands, spell, stage, body, secs.unwrap_or(lifetime::STATUS_CAP_S).min(lifetime::STATUS_CAP_S));
    out
}

/// One loaded system played once in the world at `pos` (an end system, `MultiFX2End_NiagraVfx`).
pub(crate) fn spawn_world_system(commands: &mut Commands, lib: &Library, ls: &Arc<LoadedSystem>, pos: Vec3, dir: Vec3) -> Entity {
    spawn_stage_system(commands, lib, ls, &[], pos, dir, None, false, None, fastrand_seed(pos), None)
}

/// Systems whose warmup is at least this many ticks are warmed ahead of their bolt ([`prewarm`]).
const PREWARM_MIN_TICKS: i32 = 8;
/// A pre-warmed instance nobody claimed within this long is dropped (s).
const PREWARM_KEEP_S: f32 = 5.0;

/// `OPENHL_SPELLVFX_PREWARM=0`: long-warmup projectile systems (Petrificus' 1.93 s) warm up in their
/// first simulation step, off-frame after the bolt starts (before 2026-10-28; at ~70 ms that is
/// longer than a short bolt flies, so the beam first drew after the hit, already deactivating). On:
/// they warm on the simulation threads from the bolt's spawn (the caster's press, an observer's
/// replicated projectile) and the projectile stage starts from that warmed instance, as HL's
/// component starts with its warmup done.
pub fn prewarm_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_PREWARM").is_ok_and(|v| v.trim() == "0"))
}

/// Warmed instances by (bolt, system path, seed), with when they were queued.
type Prewarmed = Vec<(Entity, String, u64, std::time::Instant, Option<Box<sim::Instance>>)>;
static PREWARMED: std::sync::LazyLock<std::sync::Mutex<Prewarmed>> = std::sync::LazyLock::new(Default::default);

/// The warmed instance of `path` for bolt `key` with `seed`, if its warmup has finished.
fn take_prewarmed(key: Entity, path: &str, seed: u64) -> Option<Box<sim::Instance>> {
    if !prewarm_enabled() {
        return None;
    }
    let mut v = PREWARMED.lock().ok()?;
    v.retain(|e| e.3.elapsed().as_secs_f32() < PREWARM_KEEP_S);
    let i = v.iter().position(|e| e.0 == key && e.1 == path && e.2 == seed && e.4.is_some())?;
    v.swap_remove(i).4
}

/// Starts warming `stage`'s long-warmup systems (warmup >= [`PREWARM_MIN_TICKS`] ticks) for the bolt
/// `key` that will play it at `pos` aiming `dir`, under the current [`scope`] (the seed it will be
/// played with). [`spawn_stage_system`] takes the result when the stage plays on that bolt.
pub fn prewarm(lib: &Library, spell: Spell, stage: Stage, pos: Vec3, dir: Vec3, key: Entity) {
    if !prewarm_enabled() || !lib.ready() {
        return;
    }
    let Some(chain) = lib.chains.get(spell_key(spell)) else { return };
    let pass = |s: &&StageSystem| filters_pass_ctx(&s.filters, lib.quality, None);
    let Some((systems, _)) = stage.names().iter().find_map(|n| chain.stages.get(*n).filter(|(s, _)| s.iter().any(|x| pass(&x)))) else { return };
    let scope = current_scope();
    for (idx, st) in systems.iter().enumerate().filter(|(_, s)| pass(s)) {
        if st.max_bones > 0 {
            continue;
        }
        let seed = stage_seed(&scope, stage as u64, &st.sys.path, (idx as u64) << 16, pos);
        let (mut inst, _, _) = stage_instance(lib, &st.sys, &st.overrides, pos, dir, false, None, seed, None);
        if inst.warmup_ticks() < PREWARM_MIN_TICKS {
            continue;
        }
        let path = st.sys.path.clone();
        if let Ok(mut v) = PREWARMED.lock() {
            v.push((key, path.clone(), seed, std::time::Instant::now(), None));
        }
        sim::pool().spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                inst.warm_up();
                inst
            }));
            if let (Ok(inst), Ok(mut v)) = (r, PREWARMED.lock())
                && let Some(e) = v.iter_mut().find(|e| e.0 == key && e.1 == path && e.2 == seed && e.4.is_none())
            {
                e.4 = Some(Box::new(inst));
            }
        });
    }
}

/// A stage system's simulation instance as [`spawn_stage_system`] starts it: HL's user
/// parameters, scalability tier and owner (`pos`, aiming `dir`). Returns it with its UE rotation
/// and tier.
#[allow(clippy::too_many_arguments)]
fn stage_instance(lib: &Library, ls: &Arc<LoadedSystem>, overrides: &[(String, asset::VarType, Vec<u8>)], pos: Vec3, dir: Vec3, attach: bool, object: Option<&ObjectBody>, seed: u64, body_extent: Option<[f32; 3]>) -> (sim::Instance, [f32; 4], usize) {
    // On a world object effects stand upright (UE Z up) like HL's components on a prop's root.
    let rot_ue = if object.is_some() { [0.0, 0.0, 0.0, 1.0] } else { aim_rotation_ue(dir) };
    let tier = (lib.quality as usize).min(3);
    let mut inst = sim::Instance::new(ls.compiled.clone(), seed);
    for (name, _, data) in overrides {
        inst.set_user(name, data);
    }
    // What HL's component sets per cast before the first tick (lifetime on): a beam's end starts
    // at the wand (`User.TargetLOC`, then follows the bolt), an impact's `User.HitLOC`, and an
    // effect on a body gets the body's extents (`User.TargetSizeWS`). Unset, a beam drew from the
    // wand to the world origin.
    if lifetime::enabled() {
        let has = |n: &str| ls.compiled.system.user.offset(n).is_some();
        let bytes = |v: &[f32]| v.iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<u8>>();
        for n in ["User.TargetLOC", "User.TargetLoc", "User.HitLOC"] {
            if has(n) {
                inst.set_user(n, &bytes(&to_ue(pos)));
            }
        }
        if attach && has("User.TargetSizeWS") {
            let ext = object.map_or(body_extent.unwrap_or(lifetime::BODY_EXTENT_CM), |o| o.extent_cm.map(f32::abs));
            inst.set_user("User.TargetSizeWS", &bytes(&ext));
        }
    }
    inst.set_scalability(&ls.tiers[tier].1);
    inst.owner.position = to_ue(pos);
    inst.owner.rotation = rot_ue;
    if let Some(o) = object {
        // HL's spawn-on-mesh modules sample the object (its bounds lattice) at its scale; depth-
        // sampling modules land on it.
        let s = o.scale.max(1e-3);
        inst.owner.scale = [s; 3];
        inst.surface_at_owner = true;
        inst.body = Arc::new(o.points.iter().map(|p| to_ue(*p / s)).collect());
    }
    (inst, rot_ue, tier)
}

/// One of a stage's systems as an [`Effect`] at `pos` aiming along `dir` (following `follow`;
/// `attach`: keeping its offset from `follow` as HL's attached components do).
#[allow(clippy::too_many_arguments)]
fn spawn_stage_system(
    commands: &mut Commands,
    lib: &Library,
    ls: &Arc<LoadedSystem>,
    overrides: &[(String, asset::VarType, Vec<u8>)],
    pos: Vec3,
    dir: Vec3,
    follow: Option<Entity>,
    attach: bool,
    object: Option<&ObjectBody>,
    seed: u64,
    body_extent: Option<[f32; 3]>,
) -> Entity {
    let scope = current_scope();
    // A long-warmup system pre-warmed for this bolt ([`prewarm`]), else built now.
    let (inst, rot_ue, tier) = match follow.and_then(|f| take_prewarmed(f, &ls.path, seed)) {
        Some(mut w) => {
            let rot_ue = aim_rotation_ue(dir);
            w.owner.position = to_ue(pos);
            w.owner.rotation = rot_ue;
            (*w, rot_ue, (lib.quality as usize).min(3))
        }
        None => stage_instance(lib, ls, overrides, pos, dir, attach, object, seed, body_extent),
    };
    let owner = inst.owner;
    // Looping systems (projectiles, shields) live as long as what they follow; attached stage
    // effects end with their stage (`lifetime`), this is only the safety net.
    let max_age = match (follow.is_some(), attach && lifetime::enabled()) {
        (true, true) if object.is_some() => OBJECT_MAX_AGE,
        (true, true) => ATTACHED_MAX_AGE,
        (true, false) => 30.0,
        (false, _) => 8.0,
    };
    let fx = Effect {
        view: Arc::new(sim::Snapshot { owner, ..Default::default() }),
        sim: SimSlot::Idle(Box::new(inst)),
        sys: ls.clone(),
        follow,
        attach: if attach && follow.is_some() { Attach::Pending } else { Attach::None },
        rot_ue,
        age: 0.0,
        max_age,
        stopping: false,
        culled: false,
        owner,
        pending_dt: 0.0,
        tier,
        body_pts: None,
        body_topo: None,
        ground: None,
        world: None,
        ground_looked: object.is_some(),
        user_set: vec![],
        stop_age: None,
        catchup: if catchup_enabled() { scope.elapsed.min(CATCHUP_MAX_S) } else { 0.0 },
    };
    commands.spawn((Name::new(format!("HL fx {}", ls.path.rsplit('/').next().unwrap_or(""))), fx)).id()
}

/// A Protego stage reacting to a hit on `body`'s shield (`body` = the shield's owner and the
/// point its shield is centred on): HL attaches its `*_Avatar_*` systems (the shield sphere's own
/// flash / ripple, e.g. `VFX_NS_Protego_Avatar_Impact_V3`, a 2.2 m sphere) to the character, and
/// only the contact effects (`VFX_NS_Protego_Parry_BlockFlash`) play where the bolt struck.
/// Played whole at the hit point, the avatar sphere drew a second shield centred a metre off the
/// body (trailer v4's doubled Protego). Without a body everything plays at `pos` like [`play`].
#[allow(clippy::too_many_arguments)]
pub fn play_shield_reaction(commands: &mut Commands, lib: &Library, stage: Stage, pos: Vec3, dir: Vec3, body: Option<(Entity, Vec3)>, sfx: Option<&mut MessageWriter<crate::sfx::SfxEvent>>) -> Played {
    let Some((owner, centre)) = body else { return play(commands, lib, None, stage, pos, dir, None, sfx, true) };
    // Sound (and the readiness / stage lookup) as `play` does; visuals placed per system below.
    let mut out = play(commands, lib, None, stage, pos, dir, None, sfx, false);
    if !lib.ready() {
        return out;
    }
    let Some(chain) = lib.chains.get("Protego") else { return out };
    let pass = |s: &&StageSystem| filters_pass(&s.filters, lib.quality);
    let Some((systems, _)) = stage.names().iter().find_map(|n| chain.stages.get(*n).filter(|(s, _)| s.iter().any(|x| pass(&x)))) else { return out };
    for st in systems.iter().filter(pass) {
        let (ls, overrides) = (&st.sys, &st.overrides);
        let on_avatar = ls.path.rsplit('/').next().is_some_and(|n| n.contains("_Avatar_"));
        let seed = stage_seed(&current_scope(), stage as u64, &ls.path, 0, pos);
        let e = if on_avatar { spawn_stage_system(commands, lib, ls, overrides, centre, dir, Some(owner), false, None, seed, None) } else { spawn_stage_system(commands, lib, ls, overrides, pos, dir, None, false, None, seed, None) };
        out.effects.push(e);
    }
    out
}

/// [`play`] on a character (a spell hitting `body`): systems that sample a skeletal mesh run on
/// its animated skeleton ([`OnBody`]); the rest play at `pos` as usual.
#[allow(clippy::too_many_arguments)]
pub fn play_on_body(commands: &mut Commands, lib: &Library, spell: Option<Spell>, stage: Stage, pos: Vec3, dir: Vec3, body: Entity, sfx: Option<&mut MessageWriter<crate::sfx::SfxEvent>>, visual: bool) -> Played {
    // HL's attached actor-impact bundles (Levioso's impact, Glacius' ImpactA, Expelliarmus'
    // arm / hand attachments) ride the body from the hit point.
    play_on_body_ctx(commands, lib, spell, stage, pos, dir, body, None, sfx, visual)
}

/// [`play_on_body`] knowing what kind of body it is (its `HitClass`): HL's class filters pick the
/// per-class systems (Glacius' ice per enemy kind, Incendio's actor blast on non-players).
#[allow(clippy::too_many_arguments)]
pub fn play_on_body_ctx(commands: &mut Commands, lib: &Library, spell: Option<Spell>, stage: Stage, pos: Vec3, dir: Vec3, body: Entity, ctx: Option<TargetCtx>, sfx: Option<&mut MessageWriter<crate::sfx::SfxEvent>>, visual: bool) -> Played {
    let out = play_impl(commands, lib, spell, stage, pos, dir, None, Some(body), sfx, visual, &PlayOpts { ctx, object: None });
    for e in &out.effects {
        commands.entity(*e).insert(OnBody(body));
    }
    out
}

/// A stage of `spell` on a world object (`object` = its root, `pos` its centre): HL's attached
/// bundles ride it (Levioso's float aura, Accio's `AccioTarget`, Depulso's attachment), sampling
/// its mesh through `body`; its filters see a prop (`FXFilter_IsCharacter` false). With `secs`
/// the run is a status that ends then (or on `SpellStatusFx { on: false }`), up to
/// [`OBJECT_MAX_AGE`].
#[allow(clippy::too_many_arguments)]
pub fn play_on_object(commands: &mut Commands, lib: &Library, spell: Spell, stage: Stage, pos: Vec3, dir: Vec3, object: Entity, body: ObjectBody, secs: Option<f32>, sfx: Option<&mut MessageWriter<crate::sfx::SfxEvent>>) -> Played {
    let out = play_impl(commands, lib, Some(spell), stage, pos, dir, None, Some(object), sfx, true, &PlayOpts { ctx: Some(TargetCtx::Object), object: Some(body) });
    if let Some(secs) = secs {
        mark_status(commands, spell, stage, object, secs.clamp(0.1, OBJECT_MAX_AGE - 1.0));
    }
    out
}

/// Marks the newest run of `spell`'s `stage` on `body` as a status ending after `secs`.
fn mark_status(commands: &mut Commands, spell: Spell, stage: Stage, body: Entity, secs: f32) {
    let key = spell_key(spell).to_owned();
    commands.queue(move |world: &mut World| {
        let mut q = world.query::<&mut lifetime::StageRun>();
        for mut r in q.iter_mut(world) {
            if r.anchor == Some(body) && r.key == key && r.stage == stage && r.age == 0.0 {
                r.status = true;
                r.deactivate_at = Some(secs);
            }
        }
    });
}

/// Up to this many joints (at least [`BODY_JOINT_GAP_CM`] apart) stand for a skeleton.
const BODY_JOINTS: usize = 96;
const BODY_JOINT_GAP_CM: f32 = 8.0;

/// UE quaternion `[x, y, z, w]` applied to `v`.
fn quat_rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let (u, w) = (Vec3::new(q[0], q[1], q[2]), q[3]);
    let v = Vec3::from(v);
    let t = 2.0 * u.cross(v);
    (v + w * t + u.cross(t)).into()
}

/// `root`'s skeleton (the skinned mesh under it with the most joints) as points in `owner`'s
/// space (UE cm), thinned to [`BODY_JOINTS`]. `None` without a skinned mesh.
fn body_points(root: Entity, owner: &sim::Owner, children: &Query<&Children>, skins: &Query<&bevy::mesh::skinning::SkinnedMesh>, gts: &Query<&GlobalTransform>) -> Option<Vec<[f32; 3]>> {
    let mut best: Option<&bevy::mesh::skinning::SkinnedMesh> = None;
    let mut stack = vec![(root, 0u32)];
    while let Some((e, depth)) = stack.pop() {
        if let Ok(s) = skins.get(e)
            && best.is_none_or(|b| s.joints.len() > b.joints.len())
        {
            best = Some(s);
        }
        if depth < 8
            && let Ok(c) = children.get(e)
        {
            stack.extend(c.iter().map(|x| (x, depth + 1)));
        }
    }
    let inv = [-owner.rotation[0], -owner.rotation[1], -owner.rotation[2], owner.rotation[3]];
    let gap2 = BODY_JOINT_GAP_CM * BODY_JOINT_GAP_CM;
    let mut out: Vec<[f32; 3]> = vec![];
    for j in &best?.joints {
        let Ok(t) = gts.get(*j) else { continue };
        let w = to_ue(t.translation());
        let local = quat_rotate(inv, [w[0] - owner.position[0], w[1] - owner.position[1], w[2] - owner.position[2]]);
        if out.iter().all(|p| (0..3).map(|k| (p[k] - local[k]).powi(2)).sum::<f32>() > gap2) {
            out.push(local);
            if out.len() >= BODY_JOINTS {
                break;
            }
        }
    }
    (out.len() >= 3).then_some(out)
}

/// Plays one [`EXTRA_SYSTEMS`] system (by package path) at `pos`, optionally following `follow`.
/// Nothing plays (and the result says so) when the library isn't ready or the system failed to load.
pub fn play_system(commands: &mut Commands, lib: &Library, path: &str, pos: Vec3, dir: Vec3, follow: Option<Entity>) -> Played {
    play_system_scaled(commands, lib, path, pos, dir, follow, 1.0)
}

/// (runnable, total) emitters of a loaded [`EXTRA_SYSTEMS`] system (`None`: not loaded).
pub fn extra_emitters(lib: &Library, path: &str) -> Option<(usize, usize)> {
    let (systems, _) = lib.chains.get(&extra_key(path)).and_then(|c| c.stages.get("World"))?;
    Some(systems.iter().fold((0, 0), |(r, t), st| (r + st.sys.compiled.emitters.iter().filter(|e| e.runnable()).count(), t + st.sys.compiled.emitters.len())))
}

/// [`play_system`] with a uniform owner scale (HL's `Engine.Owner.Scale`: what an attached
/// component's world scale gives the system, e.g. Incendio's target fire on a large object).
pub fn play_system_scaled(commands: &mut Commands, lib: &Library, path: &str, pos: Vec3, dir: Vec3, follow: Option<Entity>, scale: f32) -> Played {
    play_system_with(commands, lib, path, pos, dir, follow, scale, &[], &[])
}

/// [`play_system_scaled`] with user parameters (`User.X` → floats; ints as their bits), what
/// HL's owning component sets on the effect. HL's prop fire (`VFX_NS_FireProp_Flames`) only
/// keeps flames inside a burn ring (`User.SphereLocation` world cm, `User.SphereRadius`,
/// `User.RingWidth`, set by HL's burn component as fire spreads); unless the caller sets them,
/// the ring covers the whole object: centred on it, radius 0, width 100 cm × `scale`.
///
/// `body`: what HL's spawn-on-body modules (skeletal-mesh bone / socket queries, e.g. Incendio's
/// `TargetAttached` fire) sample — points relative to `pos` in the owner's frame (Bevy metres,
/// before `scale`): a burning object's mesh vertices, a creature's bones. Empty: a human-sized
/// capsule standing at `pos`.
#[allow(clippy::too_many_arguments)]
pub fn play_system_with(commands: &mut Commands, lib: &Library, path: &str, pos: Vec3, dir: Vec3, follow: Option<Entity>, scale: f32, user: &[(&str, &[f32])], body: &[Vec3]) -> Played {
    play_system_impl(commands, lib, path, pos, dir, follow, scale, user, body, false)
}

/// One [`EXTRA_SYSTEMS`] system attached to `anchor` as HL attaches a component (a utility spell's
/// wand effect to the wand socket, Wingardium's carry aura to the held object): it keeps the
/// offset and relative rotation it was played at (`pos`, aiming `dir`) and moves and turns with
/// the anchor; the anchor's despawn deactivates it.
pub fn play_system_attached(commands: &mut Commands, lib: &Library, path: &str, pos: Vec3, dir: Vec3, anchor: Entity) -> Played {
    play_system_impl(commands, lib, path, pos, dir, Some(anchor), 1.0, &[], &[], true)
}

#[allow(clippy::too_many_arguments)]
fn play_system_impl(commands: &mut Commands, lib: &Library, path: &str, pos: Vec3, dir: Vec3, follow: Option<Entity>, scale: f32, user: &[(&str, &[f32])], body: &[Vec3], attach: bool) -> Played {
    let body_ue: Arc<Vec<[f32; 3]>> = Arc::new(body.iter().map(|p| to_ue(*p)).collect());
    let mut out = Played::default();
    if !lib.ready() {
        return out;
    }
    let Some((systems, _)) = lib.chains.get(&extra_key(path)).and_then(|c| c.stages.get("World")) else { return out };
    // An upward "direction" means "upright" for world effects (fires, smoke): keep UE's Z up
    // rather than turning the effect's +X skywards.
    let rot_ue = if dir.normalize_or_zero().y.abs() > 0.9 { [0.0, 0.0, 0.0, 1.0] } else { aim_rotation_ue(dir) };
    let tier = (lib.quality as usize).min(3);
    let scope = current_scope();
    for (idx, st) in systems.iter().enumerate() {
        let ls = &st.sys;
        let mut inst = sim::Instance::new(ls.compiled.clone(), stage_seed(&scope, 0xE7, &ls.path, idx as u64, pos));
        inst.set_scalability(&ls.tiers[tier].1);
        inst.owner.position = to_ue(pos);
        inst.owner.rotation = rot_ue;
        inst.owner.scale = [scale; 3];
        // World-object effects (fires on props): HL's depth-sampling modules land on the object.
        inst.surface_at_owner = true;
        inst.body = body_ue.clone();
        let has = |n: &str| ls.compiled.system.user.offset(n).is_some();
        let set = |inst: &mut sim::Instance, n: &str, v: &[f32]| inst.set_user(n, &v.iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<u8>>());
        if has("User.RingWidth") && has("User.SphereLocation") {
            let p = to_ue(pos);
            set(&mut inst, "User.SphereLocation", &p);
            set(&mut inst, "User.SphereRadius", &[0.0]);
            set(&mut inst, "User.RingWidth", &[100.0 * scale]);
        }
        for (n, v) in user {
            set(&mut inst, n, v);
        }
        let owner = inst.owner;
        let fx = Effect {
            view: Arc::new(sim::Snapshot { owner, ..Default::default() }),
            sim: SimSlot::Idle(Box::new(inst)),
            sys: ls.clone(),
            follow,
            rot_ue,
            age: 0.0,
            max_age: if follow.is_some() { 60.0 } else { 8.0 },
            attach: if attach && follow.is_some() { Attach::Pending } else { Attach::None },
            stopping: false,
            culled: false,
            owner,
            pending_dt: 0.0,
            tier,
            body_pts: None,
            body_topo: None,
            // World-object effects keep their surface through the owner (`surface_at_owner`).
            ground: None,
            world: None,
            ground_looked: true,
            user_set: vec![],
            stop_age: None,
            catchup: if catchup_enabled() { scope.elapsed.min(CATCHUP_MAX_S) } else { 0.0 },
        };
        out.effects.push(commands.spawn((Name::new(format!("HL world fx {}", ls.path.rsplit('/').next().unwrap_or(""))), fx)).id());
    }
    out
}

/// Our spell → the key in [`spells::TOOLS`].
pub fn spell_key(s: Spell) -> &'static str {
    match s {
        Spell::BasicCast => "BasicCast",
        Spell::Stupefy => "Stupefy",
        Spell::Expelliarmus => "Expelliarmus",
        Spell::Levioso => "Levioso",
        Spell::Accio => "Accio",
        Spell::Depulso => "Depulso",
        Spell::Incendio => "Incendio",
        Spell::Confringo => "Confringo",
        Spell::ArrestoMomentum => "ArrestoMomentum",
        Spell::Glacius => "Glacius",
        Spell::Descendo => "Descendo",
        Spell::Diffindo => "Diffindo",
        Spell::Bombarda => "Bombarda",
        Spell::Flipendo => "Flipendo",
        Spell::Petrificus => "Petrificus",
        Spell::Disillusionment => "Disillusionment",
        Spell::AncientFinisher | Spell::AncientThrow => "AncientFinisher",
        Spell::Transformation => "Transformation",
        Spell::Crucio => "Crucio",
        Spell::Imperio => "Imperio",
        Spell::AvadaKedavra => "AvadaKedavra",
        // Utility spells: their effects are `utility.rs`'s own systems (no chain loaded).
        Spell::Lumos => "Lumos",
        Spell::Reparo => "Reparo",
        Spell::WingardiumLeviosa => "Wingardium",
        Spell::Evanesco => "Vanishment",
        Spell::Conjuration => "Conjuration",
    }
}

/// The cast overlay HL plays for `s` (its tool's ability → AnimationArchitect animation, see
/// `hlassets::niagara::castanim` and assets/animsets/biped.ron), falling back to the generic
/// cast overlays when a set lacks it.
pub fn cast_overlay(s: Spell) -> &'static str {
    match s {
        Spell::BasicCast => "cast",
        Spell::Expelliarmus => "cast_expelli|cast_heavy",
        Spell::Depulso => "cast_depulso|cast_heavy",
        Spell::Glacius | Spell::Petrificus => "cast_expulso|cast_heavy",
        Spell::Diffindo => "cast_diffindo|cast_heavy",
        Spell::Flipendo => "cast_flipendo|cast_heavy",
        Spell::Disillusionment => "cast_disillusion|cast",
        Spell::AncientFinisher => "cast_am_finisher|cast_heavy",
        // Tools without an ability of their own play HL's generic ABL_WandCast.
        _ => "cast_hvy_spin|cast_heavy",
    }
}

/// The reaction overlay HL plays on a target hit by `s` (`castanim::reaction_tag`).
pub fn hit_overlay(s: Spell) -> &'static str {
    match s {
        Spell::Levioso => "hit_levioso|hit",
        Spell::Petrificus => "hit_petrificus|hit",
        // G03: HL's own Accio / Descendo / Glacius reactions (`Hu_Rct_Accio_Start`,
        // `Hu_Rct_Descendo_Grnd_Start`, `Hu_Rct_Stumble_Fwd_Frozen_01`), then the generic ones.
        Spell::Accio => "hit_accio|hit_stumble|hit",
        Spell::Descendo => "hit_descendo|hit_knockdown|hit",
        Spell::Glacius => "hit_frozen|hit_stumble|hit",
        Spell::Stupefy | Spell::Bombarda | Spell::Confringo | Spell::Depulso | Spell::AncientFinisher => "hit_knockdown|hit",
        Spell::Flipendo => "hit_splat|hit",
        Spell::Expelliarmus | Spell::Diffindo | Spell::Incendio => "hit_stumble|hit",
        _ => "hit",
    }
}


/// [`hit_overlay`] with the side the hit came from (`0` front, `1` back, `2` left, `3` right, in the
/// victim's frame; `None` = unknown): HL's creatures and enemies each ship `*_Rct_Hit_Fnt/Bck/Lft/Rht`
/// (and heavier stumbles) — the animation sets name them `hit_front|back|left|right` and
/// `hit_heavy_*`; a set without them falls back to its plain `hit`.
pub fn hit_overlay_dir(s: Spell, side: Option<u8>) -> &'static str {
    const HEAVY: [&str; 4] = ["hit_knockdown|hit_heavy_front|hit_front|hit", "hit_knockdown_back|hit_knockdown|hit_heavy_back|hit_back|hit", "hit_knockdown|hit_heavy_left|hit_left|hit", "hit_knockdown|hit_heavy_right|hit_right|hit"];
    const SPLAT: [&str; 4] = ["hit_splat|hit_heavy_front|hit_front|hit", "hit_splat|hit_heavy_back|hit_back|hit", "hit_splat|hit_heavy_left|hit_left|hit", "hit_splat|hit_heavy_right|hit_right|hit"];
    const STUMBLE: [&str; 4] = ["hit_stumble|hit_front|hit", "hit_stumble_back|hit_stumble|hit_back|hit_front|hit", "hit_stumble_left|hit_stumble|hit_left|hit", "hit_stumble_right|hit_stumble|hit_right|hit"];
    const PLAIN: [&str; 4] = ["hit_front|hit", "hit_back|hit", "hit_left|hit", "hit_right|hit"];
    const ACCIO: [&str; 4] = ["hit_accio|hit_stumble|hit_front|hit", "hit_accio|hit_stumble|hit_back|hit_front|hit", "hit_accio|hit_stumble|hit_left|hit", "hit_accio|hit_stumble|hit_right|hit"];
    const DESCENDO: [&str; 4] = ["hit_descendo|hit_knockdown|hit_heavy_front|hit_front|hit", "hit_descendo|hit_knockdown|hit_heavy_back|hit_back|hit", "hit_descendo|hit_knockdown|hit_heavy_left|hit_left|hit", "hit_descendo|hit_knockdown|hit_heavy_right|hit_right|hit"];
    const FROZEN: [&str; 4] = ["hit_frozen|hit_stumble|hit_front|hit", "hit_frozen|hit_stumble|hit_back|hit_front|hit", "hit_frozen|hit_stumble|hit_left|hit", "hit_frozen|hit_stumble|hit_right|hit"];
    let Some(i) = side else { return hit_overlay(s) };
    let i = (i as usize).min(3);
    match s {
        // Spell-specific reactions win over the side (a body that has them is a biped).
        Spell::Levioso | Spell::Petrificus => hit_overlay(s),
        Spell::Accio => ACCIO[i],
        Spell::Descendo => DESCENDO[i],
        Spell::Glacius => FROZEN[i],
        Spell::Stupefy | Spell::Bombarda | Spell::Confringo | Spell::Depulso | Spell::AncientFinisher => HEAVY[i],
        Spell::Flipendo => SPLAT[i],
        Spell::Expelliarmus | Spell::Diffindo | Spell::Incendio => STUMBLE[i],
        _ => PLAIN[i],
    }
}

/// HL's pain cry for a hit creature kind: (bank, event-search keyword, event) — Wwise events
/// `Spider/spider_hurt`, `AmbientCreatures/Wolf/wolf_small_hurt`, `Crate_Troll/Crate_Troll_Pain_short`,
/// `Dugbog/Dugbog_react`. Kinds HL has no pain event for (goblins, dark wizards, inferi: their
/// voices are dialogue banks) stay silent here.
pub fn creature_pain(kind: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match kind {
        "spider" | "acromantula" => ("enemies_spider_akb", "spider", "spider_hurt"),
        "wolf" => ("ambientcreatures_wolf_akb", "wolf", "wolf_small_hurt"),
        "troll" => ("enemies_crate_troll_akb", "crate_troll", "Crate_Troll_Pain_short"),
        "dugbog" => ("enemies_dugbog_akb", "dugbog", "Dugbog_react"),
        _ => return None,
    })
}

/// HL's humanoid pain voice: the speaker's emote bank (`dialogue_emote_<speaker>`, whose lines HL's
/// dialogue events `emote_react_pain_grunt_*` pick) for a creature kind, or for a player by voice
/// (`kind` `None`; `female_voice`). Spiders, wolves, trolls, dugbogs use [`creature_pain`] instead.
pub fn pain_voice(kind: Option<&str>, female_voice: bool) -> Option<&'static str> {
    let Some(k) = kind else {
        return Some(if female_voice { "dialogue_emote_playerfemale" } else { "dialogue_emote_playermale" });
    };
    Some(match k {
        "rookwood" | "dw_victorrookwood" => "dialogue_emote_victorrookwood",
        "ranrok" | "goblin_ranrok" => return None,
        _ if k.starts_with("goblin") => "dialogue_emote_goblin",
        _ if k.starts_with("inferi") => "dialogue_emote_inferius",
        "dw_wolf" => return None,
        _ if k.starts_with("dw_") || k.starts_with("darkwizard") || k.starts_with("poacher") || k.starts_with("ashwinder") => "dialogue_emote_darkwizard",
        _ => return None,
    })
}

/// HL's pain grunt size for a hit of `damage` (spell damage runs 5-15, finishers x2):
/// `emote_react_pain_grunt_{tiny,short,big}` (HL has no `_medium` dialogue event).
/// AU01: the HL reaction line (`emote_react_*` DialogueEvents, played in the speaker's emote
/// bank; `a|b` = first one the speaker voices) for a landed hit, by what it does to the body:
/// flung (`knocked_airborne`), hoisted (Levioso: `suspended_afraid`), frozen (Glacius: `freeze`),
/// else [`pain_grunt`] by damage.
pub fn react_line(spell: Spell, damage: f32) -> &'static str {
    use shared::combat::Effect;
    match (spell, spell.def().effect) {
        (Spell::Glacius, _) => "emote_react_freeze|emote_react_pain_grunt_short",
        (_, Effect::Lift { .. }) => "emote_react_suspended_afraid|emote_react_knocked_airborne|emote_react_pain_grunt_short",
        (_, Effect::Push { .. } | Effect::Pull { .. }) => "emote_react_knocked_airborne|emote_react_pain_grunt_big",
        _ => pain_grunt(damage),
    }
}

/// AU01: HL's dodge yelp (perfect dodge) and spell-cast effort, in the speaker's emote bank.
pub const DODGE_LINE: &str = "emote_react_dodge";
pub const CAST_EFFORT_LINE: &str = "emote_effort_spell_generic";
/// AU01: the cry as a body is knocked out (falls back to the big grunt).
pub const KO_LINE: &str = "emote_react_dying_short|emote_react_pain_grunt_big";

pub fn pain_grunt(damage: f32) -> &'static str {
    if damage < 6.0 {
        "emote_react_pain_grunt_tiny"
    } else if damage < 15.0 {
        "emote_react_pain_grunt_short"
    } else {
        "emote_react_pain_grunt_big"
    }
}

/// Bank names live for the process (SfxEvent takes `&'static str`); a few dozen at most.
fn intern(s: &str) -> &'static str {
    static NAMES: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut v = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(x) = v.iter().find(|x| **x == s) {
        return x;
    }
    let leaked: &'static str = Box::leak(s.to_owned().into_boxed_str());
    v.push(leaked);
    leaked
}

fn fastrand_seed(pos: Vec3) -> u64 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
    t ^ (pos.x.to_bits() as u64) << 21 ^ (pos.z.to_bits() as u64) << 7
}

// ---------------------------------------------------------------------------
// Multiplayer parity (spellpass stages, 2026-10-28)
// ---------------------------------------------------------------------------

/// What every client agrees on about the stage being played: the seed its systems' random streams
/// start from (so the caster and every observer see the same sparks, the same bolt wisps, the same
/// burst pattern) and how far into the stage this client already is (a status seen by a late
/// joiner, an event that arrived after its tick). Set with [`scope`] around the `play*` calls;
/// read by every system spawned meanwhile.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlayScope {
    /// The event's identity ([`event_seed`]); `None`: a fresh random seed per play (the old rule).
    pub seed: Option<u64>,
    /// Seconds of the stage already gone by: its effects fast-forward that far ([`CATCHUP_RATE`]).
    pub elapsed: f32,
    /// `OPENHL_SPELLVFX_STAGE_LOG=1`: the timeline tick the caller plays it at (logged).
    pub tick: Option<f32>,
}

thread_local! {
    static SCOPE: std::cell::Cell<PlayScope> = const { std::cell::Cell::new(PlayScope { seed: None, elapsed: 0.0, tick: None }) };
}

/// Restores the previous [`PlayScope`] when dropped.
pub struct ScopeGuard(PlayScope);

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        SCOPE.with(|s| s.set(self.0));
    }
}

/// Plays inside this guard's lifetime use `seed` / `elapsed` / `tick` (see [`PlayScope`]).
#[must_use = "the scope ends when the guard is dropped"]
pub fn scope(seed: Option<u64>, elapsed: f32, tick: Option<f32>) -> ScopeGuard {
    ScopeGuard(SCOPE.with(|s| s.replace(PlayScope { seed, elapsed: elapsed.max(0.0), tick })))
}

fn current_scope() -> PlayScope {
    SCOPE.with(|s| s.get())
}

/// `OPENHL_SPELLVFX_SHARED_SEED=0`: every play draws a fresh random seed (before 2026-10-28: the
/// caster and an observer saw different sparks, wisps and bursts for the same cast).
pub fn shared_seed_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_SHARED_SEED").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_SPELLVFX_CATCHUP=0`: a stage that started before this client saw it (a late joiner's
/// view of a levitated body, a shield already up) starts from its beginning, as before.
pub fn catchup_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_CATCHUP").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_SPELLVFX_STAGE_LOG=1`: one `stagelog:` line per stage played (spell, stage, timeline
/// tick, wall clock ms, seed), for caster / observer timing comparisons.
pub fn stage_log_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_SPELLVFX_STAGE_LOG").is_ok_and(|v| v.trim() == "1"))
}

/// At most this much of a stage is fast-forwarded (s): a status seen long after it began starts
/// from its loop, not from a minute of simulation.
pub const CATCHUP_MAX_S: f32 = 3.0;
/// A catching-up effect runs this many extra seconds per real second until it is caught up (each
/// frame's step is at most `1 + CATCHUP_RATE` frames long, so spawn bursts and forces stay close
/// to HL's own simulation).
pub const CATCHUP_RATE: f32 = 3.0;

fn fnv64(bytes: impl IntoIterator<Item = u8>) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in bytes {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// Mixes `v` into `h` (splitmix64 finaliser: every bit of both reaches every bit of the result).
fn mix(h: u64, v: u64) -> u64 {
    let mut z = h ^ v.wrapping_add(0x9e37_79b9_7f4a_7c15).wrapping_add(h << 6).wrapping_add(h >> 2);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// The seed of one spell event as every client names it: the caster's `PlayerId`, its cast id and
/// what happened (`what`: 0 for the cast's own wand stages and bolt, else the event kind and its
/// target). The caster's prediction and the server's echo of the same cast agree on it.
pub fn event_seed(caster: u64, cast_id: u32, what: u64) -> u64 {
    mix(mix(mix(0x4f48_4c5f_5350_4c4c, caster), cast_id as u64), what)
}

/// The seed of a status on a body: its `PlayerId`, the spell and the tick it began.
pub fn status_seed(body_id: u64, spell: Spell, since: u32) -> u64 {
    mix(mix(mix(0x4f48_4c5f_5354_4154, body_id), spell as u64), since as u64)
}

/// The seed of system `slot` of a stage played under `scope` (`None`: a fresh random one).
fn stage_seed(scope: &PlayScope, stage_tag: u64, path: &str, slot: u64, pos: Vec3) -> u64 {
    match scope.seed.filter(|_| shared_seed_enabled()) {
        Some(s) => mix(mix(mix(s, stage_tag), fnv64(path.bytes())), slot),
        None => fastrand_seed(pos),
    }
}

fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis())
}

/// A finished step coming back from a simulation thread (`None`: the step panicked).
type StepResult = (Entity, Option<(Box<sim::Instance>, Arc<sim::Snapshot>)>);

/// Simulation bookkeeping: the result channel and the `OPENHL_FRAME_LOG=1` numbers.
#[derive(Resource)]
pub struct SimStats {
    tx: std::sync::mpsc::Sender<StepResult>,
    rx: std::sync::Mutex<std::sync::mpsc::Receiver<StepResult>>,
    /// Steps in flight.
    pub busy: usize,
    log: bool,
    since: f32,
    main_ms: Vec<f32>,
    step_ms: Arc<std::sync::Mutex<Vec<f32>>>,
    peak_effects: usize,
    peak_particles: usize,
    culled: usize,
}

impl Default for SimStats {
    fn default() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        SimStats {
            tx,
            rx: std::sync::Mutex::new(rx),
            busy: 0,
            log: std::env::var("OPENHL_FRAME_LOG").is_ok_and(|v| v == "1"),
            since: 0.0,
            main_ms: vec![],
            step_ms: Default::default(),
            peak_effects: 0,
            peak_particles: 0,
            culled: 0,
        }
    }
}

/// Collects finished steps, applies HL's scalability culls, and sends every effect's next step
/// to the simulation threads. Never waits for one.
fn step_effects(
    mut commands: Commands,
    time: Res<Time>,
    mut stats: ResMut<SimStats>,
    mut effects: Query<(Entity, &mut Effect, Has<StopEffect>)>,
    targets: Query<&GlobalTransform>,
    cams: Query<(&GlobalTransform, &Camera, Option<&Projection>), With<Camera3d>>,
    (on_body, children, skins): (Query<&OnBody>, Query<&Children>, Query<&bevy::mesh::skinning::SkinnedMesh>),
    (sustains, places, names, surfaces): (Query<&Sustain>, Query<&PlaceAt>, Query<&Name>, Query<&ObjectSurface>),
    // Stream C: the bodies' real skinned surface for the skeletal-mesh DI (`bodysurf`).
    (surf_skins, surf_meshes, surf_binds): (Query<(&bevy::mesh::skinning::SkinnedMesh, &Mesh3d)>, Option<Res<Assets<Mesh>>>, Option<Res<Assets<bevy::mesh::skinning::SkinnedMeshInverseBindposes>>>),
) {
    let started = std::time::Instant::now();
    let dt = time.delta_secs();
    // 1. Finished steps (from any earlier frame) become what is drawn.
    let results: Vec<StepResult> = stats.rx.lock().map(|rx| rx.try_iter().collect()).unwrap_or_default();
    for (e, r) in results {
        stats.busy = stats.busy.saturating_sub(1);
        let Ok((_, mut fx, _)) = effects.get_mut(e) else { continue };
        match r {
            Some((inst, snap)) => {
                // Stage timing: when an effect's first simulated view (its warmup included) lands.
                if stage_log_enabled() && fx.view.particles.is_empty() {
                    let live: usize = snap.particles.iter().map(|p| p.count).sum();
                    info!("stagelog: first view {} at age {:.3} s: {live} particles in {} emitters", fx.sys.path.rsplit('/').next().unwrap_or(""), fx.age, snap.particles.iter().filter(|p| p.count > 0).count());
                }
                fx.view = snap;
                fx.sim = SimSlot::Idle(inst);
            }
            None => {
                warn!("spellvfx: {} simulation step failed (panic); effect dropped", fx.sys.path.rsplit('/').next().unwrap_or(""));
                fx.sim = SimSlot::Gone;
            }
        }
    }
    if dt <= 0.0 {
        return;
    }
    let camera = cams.iter().find(|(_, c, _)| c.is_active).map(|(t, c, proj)| {
        let (fov_y, aspect) = match proj {
            Some(Projection::Perspective(pp)) => (pp.fov, pp.aspect_ratio),
            _ => (1.0, 16.0 / 9.0),
        };
        let size = c.logical_viewport_size().unwrap_or(Vec2::new(1920.0, 1080.0));
        // The Y/Z swap maps Bevy's right-handed basis onto UE's left-handed one (forward,
        // right, up all stay what they are).
        let (f, u, r) = (t.forward(), t.up(), t.right());
        sim::Camera {
            position: to_ue(t.translation()),
            forward: [f.x, f.z, f.y],
            up: [u.x, u.z, u.y],
            right: [r.x, r.z, r.y],
            fov_y,
            aspect,
            size: [size.x, size.y],
        }
    });
    // 2. Owner transforms, stop requests, LOD distance (HL's `Engine.Owner.LODDistance`, cm).
    type BodyPts = (Option<Arc<Vec<[f32; 3]>>>, Option<Arc<hlassets::niagara::gpu::BodyTopo>>);
    let mut skeletons: HashMap<(Entity, [u32; 4]), BodyPts> = HashMap::new();
    for (e, mut fx, stop) in &mut effects {
        let fx = &mut *fx;
        // Spawn-on-body systems ride the character they hit (from their first step on).
        let body = on_body.get(e).ok().map(|b| b.0).filter(|_| fx.sys.compiled.emitters.iter().any(|em| em.runnable() && em.needs_skeletal_mesh()));
        if let Some(b) = body
            && fx.follow.is_none()
            && fx.age == 0.0
        {
            fx.follow = Some(b);
        }
        if let Some(f) = fx.follow {
            match targets.get(f) {
                Ok(t) => {
                    let np = match fx.attach {
                        Attach::None => to_ue(t.translation()),
                        // First read of the anchor: remember where the effect spawned in its frame.
                        Attach::Pending => {
                            // HL `FXAdjustments_Location` on a body: its feet / centre.
                            let at = match places.get(e).map_or(Place::Spawn, |p| p.0) {
                                Place::Bottom => t.translation() - Vec3::Y * shared::movement::FLOAT_HEIGHT,
                                Place::Center => t.translation(),
                                Place::World(p) => p,
                                Place::WandTip if names.get(f).is_ok_and(|n| n.as_str() == "Wand") => t.transform_point(WAND_TIP_LOCAL),
                                Place::WandTip | Place::Spawn => from_ue(fx.owner.position),
                            };
                            // HL's attached component keeps its rotation relative to the socket.
                            let rel = t.rotation().inverse() * quat_from_ue(fx.rot_ue);
                            fx.attach = Attach::Offset(anchor_offset(t, at), rel);
                            to_ue(at)
                        }
                        Attach::Offset(off, rel) => {
                            if socket_rotation_enabled() {
                                fx.rot_ue = quat_to_ue((t.rotation() * rel).normalize());
                            }
                            to_ue(anchored(t, off))
                        }
                    };
                    let op = fx.owner.position;
                    fx.owner.velocity = [(np[0] - op[0]) / dt, (np[1] - op[1]) / dt, (np[2] - op[2]) / dt];
                    fx.owner.position = np;
                }
                Err(_) => {
                    fx.follow = None;
                    fx.stopping = true;
                }
            }
        }
        if stop {
            fx.stopping = true;
            commands.entity(e).try_remove::<StopEffect>();
        }
        fx.owner.rotation = fx.rot_ue;
        if let Some(b) = body.filter(|b| fx.follow == Some(*b)) {
            // Joints relative to this effect's owner (cached per character and owner pose).
            let owner = fx.owner;
            let (pts, topo) = skeletons
                .entry((b, owner.rotation.map(f32::to_bits)))
                .or_insert_with(|| {
                    // The body's own skin (stream C), else its joints.
                    if bodysurf::enabled()
                        && let (Some(sm), Some(sb)) = (surf_meshes.as_deref(), surf_binds.as_deref())
                        && let Some(s) = bodysurf::body_surface(b, owner.position, owner.rotation, &children, &surf_skins, &targets, sm, sb)
                    {
                        return (Some(Arc::new(s.points)), Some(Arc::new(hlassets::niagara::gpu::BodyTopo { normals: s.normals, tris: s.tris })));
                    }
                    (body_points(b, &owner, &children, &skins, &targets).map(Arc::new), None)
                })
                .clone();
            fx.body_pts = pts;
            fx.body_topo = topo;
        }
        if fx.stopping {
            fx.owner.exec_state = sim::exec_state::INACTIVE;
            fx.owner.velocity = [0.0; 3];
            if fx.stop_age.is_none() {
                fx.stop_age = Some(fx.age);
            }
        }
        if let Some(c) = &camera {
            let d = Vec3::from(fx.owner.position) - Vec3::from(c.position);
            fx.owner.lod_distance = d.length();
        }
        // A held effect (`Sustain`) stops its clock at the hold; the view keeps following the
        // owner and leaves out world-space emitters until it is let go.
        let hold = sustains.get(e).ok().filter(|_| !fx.stopping).map(|s| s.at);
        // A stage that began before we saw it fast-forwards (`PlayScope::elapsed`), a frame's worth
        // of extra time at most per sub-step.
        let extra = fx.catchup.min(dt * CATCHUP_RATE).max(0.0);
        fx.catchup -= extra;
        let step = sustained_step(fx.age, dt + extra, hold);
        if hold.is_some() && step <= 0.0 && fx.pending_dt <= 0.0 && matches!(fx.sim, SimSlot::Idle(_)) {
            let owner = fx.owner;
            let sys = fx.sys.clone();
            let view = Arc::make_mut(&mut fx.view);
            view.owner = owner;
            for (i, ce) in sys.compiled.emitters.iter().enumerate() {
                if !ce.emitter.local_space
                    && let Some(p) = view.particles.get_mut(i)
                {
                    p.count = 0;
                }
            }
        }
        fx.age += step;
        fx.pending_dt += step;
    }
    // 3. HL's scalability culls: distance, then instances per effect type (nearest kept).
    let mut by_type: HashMap<String, (u32, Vec<(f32, Entity)>)> = HashMap::new();
    let mut far: Vec<(Entity, bool)> = vec![];
    for (e, fx, _) in &effects {
        let sc = &fx.sys.tiers[fx.tier].0;
        let out = sc.max_distance.is_some_and(|m| fx.owner.lod_distance > m);
        far.push((e, out));
        if !out && let (Some(t), Some(max)) = (sc.effect_type.as_ref(), sc.max_instances) {
            by_type.entry(t.clone()).or_insert((max, vec![])).1.push((fx.owner.lod_distance, e));
        }
    }
    let mut over: std::collections::HashSet<Entity> = Default::default();
    for (_, (max, mut v)) in by_type {
        if v.len() > max as usize {
            v.sort_by(|a, b| a.0.total_cmp(&b.0));
            over.extend(v[max as usize..].iter().map(|x| x.1));
        }
    }
    let mut n_culled = 0;
    for (e, out) in far {
        let Ok((_, mut fx, _)) = effects.get_mut(e) else { continue };
        let culled = out || over.contains(&e);
        let reaction = fx.sys.tiers[fx.tier].0.cull_reaction;
        if culled {
            n_culled += 1;
            if fx.sys.path.contains("AttackInd") && fx.age < 0.5 {
                info!("spellvfx: attack indicator culled at spawn (out of range {out}, over its type's instance cap {}) reaction {reaction:?}", over.contains(&e));
            }
            match reaction {
                scalability::CullReaction::Resume => {}
                scalability::CullReaction::Deactivate => fx.stopping = true,
                // Retired in step 4 (one despawn per entity).
                scalability::CullReaction::DeactivateImmediate => fx.age = f32::INFINITY,
            }
        }
        // `Deactivate` effects keep simulating (they finish what is alive); `Resume` pauses.
        fx.culled = culled && reaction == scalability::CullReaction::Resume;
    }
    // 4. Retire finished effects; send the rest's next step.
    let (mut n, mut particles) = (0usize, 0usize);
    let log = stats.log;
    for (e, mut fx, _) in &mut effects {
        n += 1;
        particles += fx.view.particles.iter().map(|p| p.count).sum::<usize>();
        let lost = matches!(fx.sim, SimSlot::Gone);
        // A deactivated effect finishes its particles: from where it was deactivated (lifetime
        // on), else by the old 8 s rule.
        let stop_done = match (fx.stopping, fx.stop_age.filter(|_| lifetime::enabled())) {
            (true, Some(at)) => fx.age > at + STOP_GRACE_S,
            (true, None) => fx.age > fx.max_age.min(8.0),
            _ => false,
        };
        if fx.view.complete || lost || fx.age > fx.max_age || stop_done {
            commands.entity(e).try_despawn();
            continue;
        }
        if fx.culled {
            // Paused while culled: its clock stops too.
            fx.pending_dt = 0.0;
            continue;
        }
        if fx.pending_dt <= 0.0 || !matches!(fx.sim, SimSlot::Idle(_)) {
            continue;
        }
        // Ambient effects (kept alive forever by `objects::ambient_fx`) tick at a reduced rate with
        // distance (HL's significance / LOD tick): 20 Hz past 12 m, 10 Hz past 25 m. The time
        // is not lost: it accumulates in `pending_dt` and is stepped at once.
        if fx.max_age.is_infinite() {
            let interval = if fx.owner.lod_distance > 2500.0 {
                0.1
            } else if fx.owner.lod_distance > 1200.0 {
                0.05
            } else {
                0.0
            };
            if fx.pending_dt < interval {
                continue;
            }
        }
        let SimSlot::Idle(mut inst) = std::mem::replace(&mut fx.sim, SimSlot::Busy) else { continue };
        inst.owner = fx.owner;
        for (n, d) in fx.user_set.drain(..) {
            inst.set_user(&n, &d);
        }
        if let Some(b) = &fx.body_pts {
            inst.body = b.clone();
            inst.body_topo = fx.body_topo.clone();
        }
        if let Some(c) = camera {
            inst.camera = c;
        }
        inst.ground = fx.ground;
        inst.world = fx.world.clone();
        // A prop fire's burning object, where it is now (it rides the anchor it was placed on).
        if let Ok(s) = surfaces.get(e) {
            inst.surface = Some(s.world(fx.follow.and_then(|f| targets.get(f).ok()).copied().unwrap_or_default()));
        }
        let step = std::mem::take(&mut fx.pending_dt);
        let tx = stats.tx.clone();
        let step_ms = stats.step_ms.clone();
        stats.busy += 1;
        sim::pool().spawn(move || {
            let t0 = std::time::Instant::now();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                inst.tick(step);
                let snap = Arc::new(inst.snapshot());
                (inst, snap)
            }));
            if log && let Ok(mut v) = step_ms.lock() {
                v.push(t0.elapsed().as_secs_f32() * 1000.0);
            }
            let _ = tx.send((e, r.ok()));
        });
    }
    if !stats.log {
        return;
    }
    stats.main_ms.push(started.elapsed().as_secs_f32() * 1000.0);
    stats.peak_effects = stats.peak_effects.max(n);
    stats.peak_particles = stats.peak_particles.max(particles);
    stats.culled = stats.culled.max(n_culled);
    let now = time.elapsed_secs();
    if now - stats.since < 5.0 {
        return;
    }
    stats.since = now;
    let mut m = std::mem::take(&mut stats.main_ms);
    let mut w = stats.step_ms.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default();
    m.sort_by(f32::total_cmp);
    w.sort_by(f32::total_cmp);
    let q = |v: &[f32], p: f32| v.get(((v.len().saturating_sub(1)) as f32 * p).round() as usize).copied().unwrap_or(0.0);
    let (draw_mean, draw_max, light_max) = render::take_draw_ms();
    let (pull_ms, pull_kib) = render::take_pull_ms();
    info!(
        "spellvfx log: main thread step {:.2} ms mean / {:.2} max, draw {draw_mean:.2} / {draw_max:.2} ms, buffer writes {pull_ms:.2} ms ({pull_kib:.0} KiB) per frame; sim steps off-frame {} ({:.2} ms p50, {:.2} max) on {} threads; peak {} effects, {} particles, {} culled; brightest light colour {light_max:.1}",
        m.iter().sum::<f32>() / m.len().max(1) as f32,
        m.last().copied().unwrap_or(0.0),
        w.len(),
        q(&w, 0.5),
        w.last().copied().unwrap_or(0.0),
        sim::pool().current_num_threads(),
        stats.peak_effects,
        stats.peak_particles,
        stats.culled,
    );
    stats.peak_effects = 0;
    stats.peak_particles = 0;
    stats.culled = 0;
}

/// Dev: `OPENHL_SPELLVFX_DEMO=<name>,<name>,...` plays those [`EXTRA_SYSTEMS`] (matched by
/// package-name substring) in a row 3 m in front of the local player, replayed every 12 s, for
/// screenshot checks of world effects. A name prefixed `body:` plays on a 1 m crate's corner and
/// edge points (spawn-on-body systems such as Incendio's `TargetAttached` on an object).
/// `OPENHL_SPELLVFX_TRACE=<substring of a system path>`: once a second per matching effect, one
/// line per emitter: runnable, live particles, renderers (kind, material). Render lead v16
/// (polish-35: HL's purple Protego shield draws nothing alone in the dark).
fn trace_effects(time: Res<Time<Real>>, effects: Query<&Effect>, gpu: Option<Res<render::GpuLibrary>>, mut last: Local<f32>) {
    static PAT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let Some(pat) = PAT.get_or_init(|| std::env::var("OPENHL_SPELLVFX_TRACE").ok().filter(|v| !v.is_empty())) else { return };
    let now = time.elapsed_secs();
    if now - *last < 1.0 {
        return;
    }
    *last = now;
    for fx in effects.iter().filter(|f| f.sys.path.contains(pat.as_str())) {
        let sys = &fx.sys.compiled;
        let ems: Vec<String> = sys
            .emitters
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let short = |p: &str| p.rsplit('/').next().unwrap_or(p).to_owned();
                let r: Vec<String> = e
                    .emitter
                    .renderers
                    .iter()
                    .enumerate()
                    .map(|(ri, r)| {
                        let key = fx.sys.materials.get(i).and_then(|v| v.get(ri)).cloned().flatten();
                        let mut out = format!("{}:{} key {}", r.kind, r.material.as_deref().map_or("-".into(), short), key.as_deref().map_or("NONE".into(), short));
                        if r.kind == "mesh" {
                            let gl = gpu.as_deref();
                            let md = r.meshes.first().and_then(|m| gl.and_then(|g| g.meshes.get(&format!("mesh:{m}"))));
                            out += &format!(" meshes [{}] loaded {}", r.meshes.iter().map(|m| short(m)).collect::<Vec<_>>().join(","), md.is_some());
                            // First particle's bound attributes (what the draw reads).
                            for slot in ["Position", "Scale", "Color"] {
                                let name = r.binding(slot);
                                let v = fx.view.float(sys, i, name).map(|cols| cols.iter().map(|c| c.first().map_or("?".into(), |x| format!("{x:.2}"))).collect::<Vec<_>>().join(","));
                                out += &format!(" {slot}<{name}>=({})", v.unwrap_or_else(|| "MISSING".into()));
                            }
                            if let Some(md) = md {
                                for (slot, _, count) in &md.sections {
                                    let mk = r.override_materials.get(*slot).cloned().flatten().or_else(|| r.material.clone()).or_else(|| md.materials.get(*slot).cloned().flatten());
                                    let st = mk.as_ref().map_or("no material".to_string(), |k| match gl.and_then(|g| g.materials.get(k)) {
                                        None => format!("{} NOT IN LIBRARY", short(k)),
                                        Some(m) => format!("{} hidden {}", short(k), m.1),
                                    });
                                    out += &format!(" sec{slot}({count} idx): {st};");
                                }
                            }
                        }
                        out
                    })
                    .collect();
                format!("{} run {} gpu {} n {} [{}]", e.emitter.name, e.runnable(), e.emitter.gpu, fx.view.count(i), r.join(", "))
            })
            .collect();
        info!("spellvfx trace: {} age {:.1} culled {} stopping {} view complete {} | {}", fx.sys.path.rsplit('/').next().unwrap_or(""), fx.age, fx.culled, fx.stopping, fx.view.complete, ems.join(" | "));
    }
}

fn demo_world_fx(
    mut commands: Commands,
    lib: Res<Library>,
    time: Res<Time>,
    player: Query<&GlobalTransform, With<crate::camera::LocalPlayer>>,
    cam: Query<&GlobalTransform, With<crate::camera::OrbitCam>>,
    mut next: Local<f32>,
    mut round: Local<usize>,
) {
    let Ok(list) = std::env::var("OPENHL_SPELLVFX_DEMO") else { return };
    if !lib.ready() || time.elapsed_secs() < *next {
        return;
    }
    let Ok(p) = player.single() else { return };
    // World effects live 8 s unless their caller extends them: re-spawn before that.
    *next = time.elapsed_secs() + 7.0;
    // In front of the camera (what the screenshot sees), on the player's ground level.
    let look = cam.iter().next().map_or(p.forward().as_vec3(), |c| c.forward().as_vec3());
    let fwd = Vec3::new(look.x, 0.0, look.z).normalize_or(Vec3::NEG_Z);
    let right = Vec3::new(-fwd.z, 0.0, fwd.x);
    let names: Vec<&str> = list.split(',').map(str::trim).filter(|x| !x.is_empty()).collect();
    let crate_pts: Vec<Vec3> = (0..64)
        .map(|i| {
            let k = i as f32;
            let (a, b) = ((k * 0.618_034).fract(), (k * 0.414_214).fract());
            match i % 3 {
                0 => Vec3::new(a - 0.5, 1.0, b - 0.5),
                1 => Vec3::new(if i % 2 == 0 { -0.5 } else { 0.5 }, a, b - 0.5),
                _ => Vec3::new(a - 0.5, b, if i % 2 == 0 { -0.5 } else { 0.5 }),
            }
        })
        .collect();
    // `OPENHL_SPELLVFX_DEMO_ONE=1`: one system per round, centred (one per screenshot).
    let one = std::env::var_os("OPENHL_SPELLVFX_DEMO_ONE").is_some() && !names.is_empty();
    let pick = *round % names.len().max(1);
    *round += 1;
    for (k, name) in names.iter().enumerate() {
        if one && k != pick {
            continue;
        }
        let (body, name) = match name.strip_prefix("body:") {
            Some(n) => (crate_pts.as_slice(), n),
            None => (&[][..], *name),
        };
        let lname = name.to_ascii_lowercase();
        let extras = || lib.chains.keys().filter_map(|k| k.strip_prefix(EXTRA_PREFIX));
        // An exact asset name wins over a substring ("CampFire" vs "CampFire_Burst").
        let exact = extras().find(|k| k.rsplit('/').next().is_some_and(|n| n.to_ascii_lowercase().ends_with(&lname)));
        let Some(path) = exact.or_else(|| extras().find(|k| k.to_ascii_lowercase().contains(&lname))).map(str::to_owned) else {
            warn!("spellvfx demo: no loaded world system matches {name:?}");
            continue;
        };
        let side = if one { 0.0 } else { (k as f32 - (names.len() as f32 - 1.0) * 0.5) * 2.0 };
        let feet = p.translation() - Vec3::Y * shared::movement::FLOAT_HEIGHT;
        let mut at = feet + fwd * 4.0 + right * side;
        // Shields attach to a character, whose UE actor location is the capsule centre (as
        // combat.rs plays them on the body origin), not the ground: at the feet the 2 m dome
        // showed as a 1 m half-dome (polish-36).
        if lname.contains("protego") || lname.contains("shield") {
            at.y += shared::movement::FLOAT_HEIGHT;
        }
        let played = play_system_with(&mut commands, &lib, &path, at, Vec3::Y, None, 1.0, &[], body);
        info!("spellvfx demo: {path} at {at:.1}: {} effects", played.effects.len());
    }
}

#[cfg(test)]
mod trace_tests {
    use super::*;

    #[test]
    fn trace_effects_initialises_in_a_world() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_systems(Update, trace_effects);
        app.update();
    }

    /// `ground_effects` next to `step_effects` (both write `Effect`) with physics' spatial query.
    #[test]
    fn ground_effects_initialises_in_a_world() {
        use bevy::{asset::AssetPlugin, transform::TransformPlugin};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, avian3d::prelude::PhysicsPlugins::default()));
        app.init_asset::<Mesh>();
        app.init_resource::<SimStats>().add_systems(PostUpdate, (ground_effects, step_effects).chain());
        app.finish();
        app.cleanup();
        app.world_mut().spawn((RigidBody::Static, avian3d::prelude::Collider::half_space(Vec3::Y)));
        app.update();
        app.update();
    }
}

#[cfg(test)]
mod attach_tests {
    use super::*;

    /// An attached effect keeps where it spawned relative to its anchor: when the anchor (a wand
    /// in a hand) moves and turns, the effect moves and turns with it; a plain follow sits on
    /// the anchor.
    #[test]
    fn attached_effects_ride_their_anchor_from_where_they_spawned() {
        let anchor0 = GlobalTransform::from(Transform::from_xyz(1.0, 1.5, -2.0).with_rotation(Quat::from_rotation_y(0.3)));
        let spawned = Vec3::new(1.2, 1.6, -2.4);
        let off = anchor_offset(&anchor0, spawned);
        assert!(anchored(&anchor0, off).abs_diff_eq(spawned, 1e-5), "round trip {off:?}");
        // The hand moves 1 m right and turns a quarter: the wand-tip effect goes with it.
        let anchor1 = GlobalTransform::from(Transform::from_xyz(2.0, 1.5, -2.0).with_rotation(Quat::from_rotation_y(0.3 + std::f32::consts::FRAC_PI_2)));
        let moved = anchored(&anchor1, off);
        let rel0 = spawned - anchor0.translation();
        let rel1 = moved - anchor1.translation();
        assert!((rel0.length() - rel1.length()).abs() < 1e-5, "offset length kept: {rel0:?} vs {rel1:?}");
        assert!(rel1.abs_diff_eq(Quat::from_rotation_y(std::f32::consts::FRAC_PI_2) * rel0, 1e-5), "offset turned with the anchor: {rel1:?}");
        // A scaled rig (cm → m visuals) round-trips too.
        let scaled = GlobalTransform::from(Transform::from_xyz(0.0, 1.0, 0.0).with_scale(Vec3::splat(0.01)));
        assert!(anchored(&scaled, anchor_offset(&scaled, spawned)).abs_diff_eq(spawned, 1e-4));
    }

    /// Multiplayer parity: the caster and an observer name a cast's stages the same way, so their
    /// systems start from the same seeds; stages, systems and copies of a system differ; another
    /// cast differs; a scope nests and restores; with no scope the seed is random.
    #[test]
    fn shared_seeds_are_the_same_on_every_client() {
        let caster = 0x0000_0042_0000_0007u64;
        let a = event_seed(caster, 12, 0);
        assert_eq!(a, event_seed(caster, 12, 0), "deterministic");
        assert_ne!(a, event_seed(caster, 13, 0));
        assert_ne!(a, event_seed(caster + 1, 12, 0));
        assert_ne!(a, event_seed(caster, 12, 3), "the hit is not the cast");
        let sc = PlayScope { seed: Some(a), elapsed: 0.0, tick: None };
        if shared_seed_enabled() {
            let p = "/Game/VFX/X/VFX_NS_Stupify_WandTip";
            let s1 = stage_seed(&sc, Stage::PrepMuzzle as u64, p, 0, Vec3::ZERO);
            // Played at a different spot (the caster's wand vs the server's origin): same seed.
            assert_eq!(s1, stage_seed(&sc, Stage::PrepMuzzle as u64, p, 0, Vec3::new(0.3, 1.4, -2.0)));
            assert_ne!(s1, stage_seed(&sc, Stage::Muzzle as u64, p, 0, Vec3::ZERO));
            assert_ne!(s1, stage_seed(&sc, Stage::PrepMuzzle as u64, "/Game/VFX/X/Other", 0, Vec3::ZERO));
            assert_ne!(s1, stage_seed(&sc, Stage::PrepMuzzle as u64, p, 1, Vec3::ZERO));
        }
        assert_eq!(current_scope(), PlayScope::default());
        {
            let _g = scope(Some(a), 1.5, Some(100.0));
            assert_eq!(current_scope().seed, Some(a));
            {
                let _h = scope(None, -2.0, None);
                assert_eq!(current_scope(), PlayScope::default(), "negative elapsed clamps to 0");
            }
            assert_eq!(current_scope().elapsed, 1.5, "the outer scope is restored");
        }
        assert_eq!(current_scope(), PlayScope::default());
        assert_ne!(status_seed(caster, Spell::Levioso, 500), status_seed(caster, Spell::Levioso, 501));
    }

    /// HL's collision modules see the colliders around an effect: a ray into a wall stops at its
    /// face with the face's normal (UE axes); a ray starting inside a body doesn't hit its inside.
    #[test]
    fn collider_scene_traces_walls() {
        use hlassets::niagara::sim::SceneQuery;
        let wall = avian3d::prelude::Collider::cuboid(0.2, 4.0, 4.0);
        let scene = ColliderScene { shapes: vec![(wall, Vec3::new(2.1, 0.0, 0.0), Quat::IDENTITY)] };
        let hit = scene.trace(to_ue(Vec3::ZERO), to_ue(Vec3::new(5.0, 0.0, 0.0))).expect("hits the wall");
        assert!((hit.position[0] - 200.0).abs() < 0.5, "{:?}", hit.position);
        assert!((hit.normal[0] + 1.0).abs() < 1e-3, "faces back: {:?}", hit.normal);
        assert!(scene.trace(to_ue(Vec3::ZERO), to_ue(Vec3::new(1.0, 0.0, 0.0))).is_none(), "short of it");
        assert!(scene.trace(to_ue(Vec3::new(2.1, 0.0, 0.0)), to_ue(Vec3::new(5.0, 0.0, 0.0))).is_none(), "leaving from inside");
    }

    /// Wand stages sit on the wand's tip (HL's tip socket); HL's `WandtipLoc` too; bottom / centre
    /// keep their meaning.
    /// Spellpass fixes: a pre-warm still running (no instance yet) or for another bolt / seed is
    /// never claimed; the stage then builds its own instance as before.
    #[test]
    fn prewarmed_claims_match_bolt_path_and_seed() {
        let mut w = World::new();
        let (a, b) = (w.spawn_empty().id(), w.spawn_empty().id());
        PREWARMED.lock().unwrap().push((a, "/Game/X".into(), 7, std::time::Instant::now(), None));
        assert!(take_prewarmed(a, "/Game/X", 7).is_none(), "still warming");
        assert!(take_prewarmed(b, "/Game/X", 7).is_none(), "another bolt");
        assert!(take_prewarmed(a, "/Game/X", 8).is_none(), "another seed");
        PREWARMED.lock().unwrap().retain(|e| e.0 != a);
    }

    /// Spellpass fixes: a prop fire's object box, taken in its rotated anchor's frame, comes back
    /// as the same world box (UE cm) and follows the anchor when the object moves.
    #[test]
    fn object_surface_rides_its_anchor() {
        let anchor = GlobalTransform::from(Transform::from_xyz(2.0, 1.0, -3.0).with_rotation(Quat::from_rotation_y(0.7)));
        let (lo, hi) = (Vec3::new(1.5, 0.5, -3.5), Vec3::new(2.5, 1.5, -2.5));
        let s = ObjectSurface::from_world_aabb(lo, hi, &anchor);
        let w = s.world(anchor);
        let c = to_ue((lo + hi) * 0.5);
        assert!((0..3).all(|k| (w.center[k] - c[k]).abs() < 1e-3), "{:?} vs {c:?}", w.center);
        let bx = &w.shape;
        // The box's +X face (world) is hit from outside along -X.
        let from = to_ue(Vec3::new(4.0, 1.0, -3.0));
        let to = to_ue(Vec3::new(0.0, 1.0, -3.0));
        let h = sim::SceneQuery::trace(bx.as_ref(), from, to).expect("hits the box");
        assert!((h.position[0] - 250.0).abs() < 0.5, "{h:?}");
        // Moved 1 m up with its anchor.
        let moved = GlobalTransform::from(Transform::from_xyz(2.0, 2.0, -3.0).with_rotation(Quat::from_rotation_y(0.7)));
        assert!((s.world(moved).center[2] - (c[2] + 100.0)).abs() < 1e-3);
    }

    #[test]
    fn wand_stages_place_on_the_tip() {
        assert!(wand_stage(Stage::PrepMuzzle) && wand_stage(Stage::Muzzle) && wand_stage(Stage::ChargingMuzzle) && wand_stage(Stage::EndMuzzle) && wand_stage(Stage::Flame));
        assert!(!wand_stage(Stage::HitActor) && !wand_stage(Stage::Projectile) && !wand_stage(Stage::Status));
        assert_eq!(Place::of(Some("WandtipLoc")), Place::WandTip);
        assert_eq!(Place::of(Some("ObjectBottomLoc")), Place::Bottom);
        assert_eq!(Place::of(None), Place::Spawn);
        // The tip in the wand's frame, wherever the hand holds it.
        let wand = GlobalTransform::from(Transform::from_xyz(0.4, 1.2, -0.3).with_rotation(Quat::from_rotation_x(-1.2)));
        let tip = wand.transform_point(WAND_TIP_LOCAL);
        assert!(((tip - wand.translation()).length() - WAND_TIP_LOCAL.length()).abs() < 1e-5);
    }

    /// A catching-up effect runs at most `1 + CATCHUP_RATE` frames of time per frame until it is
    /// caught up, and never past a `Sustain` hold (a late view of a raised shield starts formed).
    #[test]
    fn catch_up_fast_forwards_then_runs_in_real_time() {
        let dt = 1.0 / 60.0;
        let (mut age, mut catchup, mut frames) = (0.0f32, 1.2f32, 0);
        while catchup > 0.0 {
            let extra = catchup.min(dt * CATCHUP_RATE);
            catchup -= extra;
            age += sustained_step(age, dt + extra, None);
            frames += 1;
        }
        assert!((age - (1.2 + frames as f32 * dt)).abs() < 1e-4, "caught up: {age} after {frames} frames");
        assert!(frames as f32 <= (1.2 / (dt * CATCHUP_RATE)).ceil() + 1.0);
        let held = sustained_step(0.0, dt + 1.0, Some(0.28));
        assert!((held - 0.28).abs() < 1e-6, "a held shield catches up to its formed moment only");
    }

    /// `play` keeps following for every system; `play_anchored` follows only HL's `bAttached`
    /// bundles, keeping the spawn offset (`Attach::Pending` until the first frame reads the anchor).
    #[test]
    fn attach_state_follows_the_bundle_flag() {
        let pick = |follow: Option<Entity>, anchor: Option<Entity>, attached: bool| match (follow, anchor) {
            (Some(f), _) => (Some(f), false),
            (None, Some(a)) if attached => (Some(a), true),
            _ => (None, false),
        };
        let (bolt, wand) = (Entity::from_bits(1 << 32 | 7), Entity::from_bits(1 << 32 | 9));
        assert_eq!(pick(Some(bolt), None, false), (Some(bolt), false), "bolts follow whatever the flag says");
        assert_eq!(pick(Some(bolt), Some(wand), true), (Some(bolt), false));
        assert_eq!(pick(None, Some(wand), true), (Some(wand), true), "an attached muzzle rides the wand");
        assert_eq!(pick(None, Some(wand), false), (None, false), "a world impact stays put");
        assert_eq!(pick(None, None, true), (None, false), "no anchor known: play in the world");
    }

    /// Our render quality → HL's effects quality: High and Ultra run HL's full (Epic) spell spawn
    /// counts; Medium and Low keep HL's own halvings. No settings = High.
    #[test]
    fn high_render_quality_runs_full_spell_counts() {
        use crate::render::Quality;
        assert_eq!(spell_quality(Some(Quality::Ultra)), scalability::EPIC);
        assert_eq!(spell_quality(Some(Quality::High)), scalability::EPIC);
        assert_eq!(spell_quality(Some(Quality::Medium)), scalability::MEDIUM);
        assert_eq!(spell_quality(Some(Quality::Low)), scalability::LOW);
        assert_eq!(spell_quality(Some(Quality::VeryLow)), scalability::LOW);
        assert_eq!(spell_quality(None), scalability::HIGH);
    }

    /// A linear (`SRGB=false`) HL texture the decode fallback expands to RGBA keeps a linear GPU
    /// format; a colour one is sRGB.
    #[test]
    fn linear_spell_textures_keep_a_linear_format() {
        use crate::ui_theme::{Pixels, TexData};
        let flat_normal = vec![128u8, 128, 255, 255];
        let lin = TexData { w: 1, h: 1, px: Pixels::RgbaLinear(flat_normal.clone()) }.into_image();
        assert_eq!(lin.texture_descriptor.format, bevy::render::render_resource::TextureFormat::Rgba8Unorm);
        let srgb = TexData { w: 1, h: 1, px: Pixels::Rgba(flat_normal) }.into_image();
        assert_eq!(srgb.texture_descriptor.format, bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb);
    }

    fn filter(class: &str, not: bool, props: Vec<(&str, hlassets::props::Value)>) -> spells::FxFilter {
        let props = hlassets::props::Properties(props.into_iter().map(|(n, v)| hlassets::props::Property { name: n.to_owned(), array_index: 0, value: v }).collect());
        spells::FxFilter { class: class.to_owned(), not, props }
    }

    /// HL's target filters with the victim's class: `IsValidClass` matches the enemy's HL base
    /// class, `IsPlayer` only players, `IsCharacter` any body and no prop, `IsValidSize` the body's
    /// size class; without a context the old answers hold.
    #[test]
    fn class_filters_follow_the_target() {
        use hlassets::props::Value;
        use shared::combat::VictimClass;
        let soft = |p: &str| Value::SoftObject { path: p.to_owned(), sub: String::new() };
        let goblin_only = filter("FXFilter_IsValidClass", false, vec![("ValidClasses", Value::Array(vec![soft("/Game/Pawn/NPC/Enemy/Character/Goblin/BP_GoblinBase.BP_GoblinBase_C")]))]);
        let goblin = TargetCtx::Body { class: VictimClass::Character, kind: Some("goblin_mage".into()), npc: false };
        let wizard = TargetCtx::Body { class: VictimClass::Character, kind: Some("darkwizard".into()), npc: false };
        let player = TargetCtx::Body { class: VictimClass::Player, kind: None, npc: false };
        let troll = TargetCtx::Body { class: VictimClass::Creature, kind: Some("troll".into()), npc: false };
        if class_filters_enabled() {
            assert!(filters_pass_ctx(std::slice::from_ref(&goblin_only), 3, Some(&goblin)));
            assert!(!filters_pass_ctx(std::slice::from_ref(&goblin_only), 3, Some(&wizard)));
            let not_player = filter("FXFilter_IsPlayer", true, vec![]);
            assert!(filters_pass_ctx(std::slice::from_ref(&not_player), 3, Some(&wizard)), "Incendio's actor blast on an enemy");
            assert!(!filters_pass_ctx(std::slice::from_ref(&not_player), 3, Some(&player)));
            let character = filter("FXFilter_IsCharacter", false, vec![]);
            assert!(!filters_pass_ctx(std::slice::from_ref(&character), 3, Some(&TargetCtx::Object)), "Flipendo's attachment is not drawn on a prop");
            assert!(filters_pass_ctx(std::slice::from_ref(&character), 3, Some(&player)));
            let up_to_l = filter("FXFilter_IsValidSize", false, vec![("LargestValidSize", Value::Name("EObjectSizeClass::L".into()))]);
            assert!(filters_pass_ctx(std::slice::from_ref(&up_to_l), 3, Some(&player)));
            assert!(!filters_pass_ctx(std::slice::from_ref(&up_to_l), 3, Some(&troll)), "a troll (XL) is too big");
        }
        assert!(!filters_pass(std::slice::from_ref(&goblin_only), 3), "no context: IsValidClass false as before");
        let high_only = filter("FXFilter_ScalabilityAndPlatforms", false, vec![("ScalabilityLevels", Value::Int(28))]);
        assert!(filters_pass(std::slice::from_ref(&high_only), scalability::HIGH) && !filters_pass(std::slice::from_ref(&high_only), scalability::MEDIUM));
        assert_eq!(hl_class("tombprotector_grunt"), Some("BP_TombProtectorBase"));
        assert_eq!(hl_class("acromantula"), Some("BP_SpiderBase"));
        assert_eq!(hl_class("graphorn"), None);
    }

    /// The Bevy ↔ UE quaternion map agrees with the aim rotation (+X to the aim), and riding a
    /// socket keeps an attached effect's rotation relative to it.
    #[test]
    fn socket_rotation_round_trips() {
        for dir in [Vec3::NEG_Z, Vec3::X, Vec3::new(0.3, 0.4, -0.8).normalize(), Vec3::new(-0.7, -0.2, 0.1).normalize()] {
            let q = quat_from_ue(aim_rotation_ue(dir));
            // UE +X is the aim; in Bevy that is `from_ue([100, 0, 0])` = +X as well.
            let fwd = q * Vec3::X;
            assert!(fwd.abs_diff_eq(dir, 1e-4), "{dir:?} -> {fwd:?}");
            let back = quat_to_ue(q);
            let a = aim_rotation_ue(dir);
            let same = (0..4).all(|i| (back[i] - a[i]).abs() < 1e-4) || (0..4).all(|i| (back[i] + a[i]).abs() < 1e-4);
            assert!(same, "{back:?} vs {a:?}");
        }
        // The wand turns a quarter about Y: the effect's world rotation turns with it.
        let socket0 = Quat::from_rotation_y(0.2);
        let effect0 = quat_from_ue(aim_rotation_ue(Vec3::NEG_Z));
        let rel = socket0.inverse() * effect0;
        let socket1 = Quat::from_rotation_y(0.2 + std::f32::consts::FRAC_PI_2);
        let fwd1 = (socket1 * rel) * Vec3::X;
        assert!(fwd1.abs_diff_eq(Quat::from_rotation_y(std::f32::consts::FRAC_PI_2) * Vec3::NEG_Z, 1e-4), "{fwd1:?}");
    }

    /// The new stage triggers resolve to HL's stage names and Protego's chain.
    #[test]
    fn stage_names_cover_the_new_triggers() {
        assert_eq!(Stage::HitDeflected.names()[0], "HitDeflected");
        assert_eq!(Stage::ProtegoPerfect.names()[0], "Perfect");
        assert!(Stage::ProtegoMuzzle.is_protego() && Stage::ProtegoPerfect.is_protego() && !Stage::Muzzle.is_protego());
        assert_eq!(Stage::DestroyedPiece.names(), &["DestroyedPiece"]);
        assert_eq!(Stage::ChargingMuzzle.names(), &["ChargingMuzzle"]);
        assert_eq!(Stage::EndMuzzle.names(), &["EndMuzzle"]);
    }

    /// The HL placeholder / homemade paths are off unless asked for.
    #[test]
    fn placeholders_are_off_by_default() {
        if std::env::var_os("OPENHL_SPELL_PLACEHOLDER").is_none() {
            assert!(!crate::net::spellfx::placeholders_enabled());
        }
        if std::env::var_os("OPENHL_SPELLVFX").is_none() {
            assert!(real_enabled());
        }
    }

    /// From the install (skipped without one): HL's per-class Frozen ice picks the goblin's own
    /// system for a goblin and the generic skeletal one for a player; Depulso's attachment is
    /// High+ only; Flipendo's attachment is for characters, never a prop; Incendio's actor blast
    /// is for enemies.
    #[test]
    fn hl_class_filters_pick_hl_systems() {
        let Ok(install) = hlassets::locate::find_install() else { return };
        let Ok(p) = hlassets::provider::Provider::for_install(&install) else { return };
        if !class_filters_enabled() {
            return;
        }
        use shared::combat::VictimClass;
        let names = |tool: &str, stage: &str, q: u32, ctx: Option<&TargetCtx>| -> Vec<String> {
            let c = spells::read_spell(&p, tool).expect(tool);
            c.stage(stage).map(|s| s.systems.iter().filter(|x| filters_pass_ctx(&x.filters, q, ctx)).map(|x| x.system.rsplit('/').next().unwrap_or("").to_owned()).collect()).unwrap_or_default()
        };
        let goblin = TargetCtx::Body { class: VictimClass::Character, kind: Some("goblin".into()), npc: false };
        let player = TargetCtx::Body { class: VictimClass::Player, kind: None, npc: false };
        let glacius = "/Game/Gameplay/ToolSet/Spells/Glacius/BP_GlaciusSpell";
        assert_eq!(names(glacius, "Frozen", 3, Some(&goblin)), vec!["VFX_NS_Glacius_OnSkeleton_Goblin".to_owned()]);
        assert_eq!(names(glacius, "Frozen", 3, Some(&player)), vec!["VFX_NS_Glacius_OnSkelMesh".to_owned()]);
        let depulso = "/Game/Gameplay/ToolSet/Spells/Depulso/BP_DepulsoSpell";
        assert_eq!(names(depulso, "AffectTarget", scalability::HIGH, Some(&player)).len(), 1);
        assert!(names(depulso, "AffectTarget", scalability::MEDIUM, Some(&player)).is_empty());
        let flipendo = "/Game/Gameplay/ToolSet/Spells/Flipendo/BP_FlipendoSpell";
        assert_eq!(names(flipendo, "AffectTarget", 3, Some(&player)).len(), 1);
        assert!(names(flipendo, "AffectTarget", 3, Some(&TargetCtx::Object)).is_empty());
        let incendio = "/Game/Gameplay/ToolSet/Spells/Incendio/BP_IncendioSpell";
        assert!(names(incendio, "HitActor", 3, Some(&player)).is_empty());
        assert_eq!(names(incendio, "HitActor", 3, Some(&goblin)), vec!["VFX_NS_Incendo_Impact_Actor_Blast".to_owned()]);
    }

    /// HL's `FXAdjustments_Location` names → where on the body an attached effect sits.
    #[test]
    fn location_adjustment_places_on_the_body() {
        assert_eq!(Place::of(Some("ObjectBottomLoc")), Place::Bottom);
        assert_eq!(Place::of(Some("GroundBelowLoc")), Place::Bottom);
        assert_eq!(Place::of(Some("ObjectCenterLoc")), Place::Center);
        assert_eq!(Place::of(Some("ImpactPoint")), Place::Spawn);
        assert_eq!(Place::of(None), Place::Spawn);
    }

    /// The bundle flags this pass relies on, decoded from the install (skipped without one):
    /// Levioso's looping prep ribbon is deactivated with its stage (no `bIgnoreDeactivate`) while
    /// Stupefy's wand tip plays out; Levioso's muzzle fades over 0.5 s; its actor impact sits at
    /// the target's feet; its terrain impact and Accio's are Cascade layers; the levitation ends
    /// with `AttachTarget_Poof`; Accio's reel-in beam and Levioso's spell beam are attached.
    #[test]
    fn hl_bundle_flags_decode_from_the_install() {
        let Ok(install) = hlassets::locate::find_install() else { return };
        let Ok(p) = hlassets::provider::Provider::for_install(&install) else { return };
        let lev = spells::read_spell(&p, "/Game/Gameplay/ToolSet/Spells/Levioso/BP_LeviosoSpell").expect("levioso");
        let sys = |c: &spells::SpellChain, stage: &str, name: &str| c.stage(stage).and_then(|s| s.systems.iter().find(|x| x.system.ends_with(name)).cloned()).unwrap_or_else(|| panic!("{stage} {name}"));
        let ribbon = sys(&lev, "PrepMuzzle", "VFX_NS_Leviosa_PrepRibbon_V3");
        assert!(ribbon.attached && !ribbon.ignore_deactivate);
        let muzzle = sys(&lev, "Muzzle", "VFX_NS_Leviosa_MuzzleFlash");
        assert!(muzzle.ignore_deactivate && muzzle.fade_out == Some(0.5));
        assert_eq!(sys(&lev, "HitActor", "VFX_NS_Levioso_Impact").location.as_deref(), Some("ObjectBottomLoc"));
        assert!(sys(&lev, "HitTerrain", "P_Levioso_Impact").cascade);
        assert!(sys(&lev, "Levioso", "VFX_NS_Levioso_AttachToTarget").end_system.as_deref().is_some_and(|e| e.ends_with("VFX_NS_Levioso_AttachTarget_Poof")));
        assert!(sys(&lev, "ProjectileFired", "VFX_NS_Levioso_SpellBeamV2").attached);
        let stup = spells::read_spell(&p, "/Game/Gameplay/ToolSet/Spells/Stupefy/BP_StupefySpell").expect("stupefy");
        assert!(sys(&stup, "PrepMuzzle", "VFX_NS_Stupify_WandTip").ignore_deactivate);
        let accio = spells::read_spell(&p, "/Game/Gameplay/ToolSet/Spells/Accio/BP_AccioSpell").expect("accio");
        assert!(sys(&accio, "ProjectileFired", "VFX_NS_Accio_ReelInBeam").attached);
        assert!(sys(&accio, "HitTerrain", "P_Accio_Impact_Terrain").cascade);
        // Sounds carry their bundle flags (the Stupefy cast keeps its tail).
        assert!(stup.stage("Muzzle").is_some_and(|s| s.events.iter().any(|e| e.id == 4045744023 && e.ignore_deactivate)));
    }

    /// The HL spell bundles' `bAttached` as decoded from the install: every prep / muzzle bundle and
    /// Incendio's flame are attached, impacts on terrain are not. Skipped without an HL install.
    #[test]
    fn hl_marks_wand_bundles_attached_and_terrain_impacts_world() {
        let Ok(install) = hlassets::locate::find_install() else { return };
        let Ok(p) = hlassets::provider::Provider::for_install(&install) else { return };
        for (ours, tool) in [("Stupefy", "/Game/Gameplay/ToolSet/Spells/Stupefy/BP_StupefySpell"), ("Incendio", "/Game/Gameplay/ToolSet/Spells/Incendio/BP_IncendioSpell")] {
            let c = spells::read_spell(&p, tool).expect(ours);
            let flag = |stage: &str| c.stage(stage).and_then(|s| s.systems.first()).map(|x| x.attached);
            assert_eq!(flag("PrepMuzzle"), Some(true), "{ours} PrepMuzzle");
            if ours == "Stupefy" {
                assert_eq!(flag("Muzzle"), Some(true), "{ours} Muzzle");
                assert_eq!(flag("HitTerrain"), Some(false), "{ours} HitTerrain");
                assert_eq!(flag("HitActor"), Some(false), "{ours} HitActor");
            } else {
                assert_eq!(flag("Flame"), Some(true), "{ours} Flame");
                // Its actor blast comes through the AOE munition's own bundle, which HL attaches.
                assert_eq!(flag("HitActor"), Some(true), "{ours} HitActor");
            }
        }
    }
}

#[cfg(test)]
mod binding_tests {
    use super::*;

    #[test]
    fn bound_material_keys_split() {
        assert_eq!(split_bound_key("/Game/A/M_X#FadeDistance=100"), Some(("/Game/A/M_X", vec![("FadeDistance".to_owned(), 100.0)])));
        assert_eq!(split_bound_key("/Game/A/M_X"), None);
    }
}
