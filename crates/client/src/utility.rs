//! Utility spells, client side (rules and HL numbers in `shared::utility`, authority in
//! `server::utility`; docs/design/spell-world-interactions.md "Lumos" / "Revelio").
//!
//! - **Input**: Shift+7 toggles Lumos, Shift+8 casts Revelio, Shift+9 Reparo at the crosshair
//!   (the combat bar stops at Shift+6).
//!   Bots use `lumos on|off` / `revelio` script steps ([`PendingUtilityBot`]).
//! - **Lumos**: every player whose replicated `LumosLit` is on carries a wand light (HL's 20 m
//!   radius, its intensity through `light_units`) with HL's lens-flare muzzle effect; on / off
//!   play `lumos_cast` / `wand_off`.
//! - **Followers**: the server's moths / glowbugs (`Follower`) move our copies of those objects;
//!   a dissolved moth frame plays `VFX_NS_Lumos_FrameVanish` and hides, a lit Merlin crystal plays
//!   HL's crystal embers and solve sound.
//! - **Revelio**: everyone near sees HL's ground bloom (`VFX_NS_Revelio_GroundBloom`) and hears
//!   `revelio_cast`; the caster's view highlights what the pulse reaches as the ring passes it —
//!   interactables gold, secrets (Field Guide pages, Demiguise statues, unlooted chests) pale
//!   blue — held for HL's 10 s, then blended out over HL's 1.35 s.

// Bevy systems take their queries as parameters.
#![allow(clippy::type_complexity)]

use std::collections::HashMap;

use bevy::prelude::*;
use lightyear::prelude::{Connected, MessageReceiver, MessageSender, client::Remote};
use shared::{
    combat::PlayerId,
    net::{InteractState as NetState, ReliableChannel, WorldObjectId},
    utility::{Follower, LUMOS_INTENSITY_UE, LUMOS_RADIUS_M, LumosLit, REVELIO_RANGE_HOGWARTS_M, REVELIO_RANGE_OVERLAND_M, REVELIO_SECS, UtilityCast, UtilityFx, UtilitySpell},
};

use crate::{
    camera::{InputBlocked, InputSource, LocalPlayer},
    net::NetClient,
    objects::{InteractState, WorldObject},
};

const LUMOS_FLARE: &str = "/Game/VFX/Particles/Magic/Lumos/VFX_NS_Lumos_LensFlare_Muzzle";
const FRAME_VANISH: &str = "/Game/VFX/Niagara/Interactables/VFX_NS_Lumos_FrameVanish";
const MOTH_SPARKLE: &str = "/Game/VFX/Niagara/Interactables/VFX_NS_Lumos_MothSparkle_Burst";
const CRYSTAL_EMBERS: &str = "/Game/VFX/Particles/Mechanics/MerlinPuzzles/VFX_NS_Merlin_Lumos_AmbientEmbers";
const REVELIO_BLOOM: &str = "/Game/VFX/Particles/Magic/Revelio/VFX_NS_Revelio_GroundBloom";
const REVELIO_MUZZLE: &str = "/Game/VFX/Particles/Magic/Revelio/VFX_NS_Revelio_Muzzle";

const REPARO_BURST: &str = "/Game/VFX/Particles/Magic/Reparo/VFX_NS_Reparo_StartBurst";
const REPARO_DONE: &str = "/Game/VFX/Particles/Magic/Reparo/VFX_NS_Reparo_Complete_Small";
const REPARO_WAND: &str = "/Game/VFX/Particles/Magic/Reparo/VFX_NS_Reparo_WandTip";

/// HL systems these effects need in the spell library (added to `spellvfx::EXTRA_SYSTEMS` by
/// `worldfx`).
pub const FX_SYSTEMS: [&str; 13] = [LUMOS_FLARE, FRAME_VANISH, MOTH_SPARKLE, CRYSTAL_EMBERS, REVELIO_BLOOM, REVELIO_MUZZLE, REPARO_BURST, REPARO_DONE, REPARO_WAND, WINGARDIUM_MUZZLE, WINGARDIUM_TARGET, VANISH_SWIRL, CONJURE_SWIRL];

// Spell gameplay (2026-10-15): HL's Wingardium Leviosa, Evanesco (Transfiguration `Vanishment`) and
// Conjuration effects and sounds (`openhl assets find` in the install).
const WINGARDIUM_MUZZLE: &str = "/Game/VFX/Particles/Magic/WingardiumLeviosa/VFX_NS_Wingardium_Muzzle";
const WINGARDIUM_TARGET: &str = "/Game/VFX/Particles/Magic/WingardiumLeviosa/VFX_NS_WingardiumTarget";
const VANISH_SWIRL: &str = "/Game/VFX/Niagara/MechanicsFX/Transfiguration/VFX_NS_Swirl_Collapse";
const CONJURE_SWIRL: &str = "/Game/VFX/Niagara/MechanicsFX/Transfiguration/VFX_NS_Swirl_Expand";
const SFX_WINGARDIUM_ON: &str = "/Game/WWise/Events/Spells/Wingardium/wingardium_levitate";
const SFX_WINGARDIUM_OFF: &str = "/Game/WWise/Events/Spells/Wingardium/wingardium_levitate_Stop";
const SFX_VANISH: &str = "/Game/WWise/Events/Transfiguration/Vanishment/Transfiguration_Vanishment_VanishObject_Play";
const SFX_CONJURE: &str = "/Game/WWise/Events/Transfiguration/Conjuration/Transfiguration_Conjuration_InitialCast_Play";

/// The Lumos / Wingardium banks (`lumos_cast`, `wingardium_levitate[_Stop]` confirmed there).
const LUMOS_BANK: &str = "spells_lumos_akb";
const WINGARDIUM_BANK: &str = "spells_wingardium_akb";

/// `OPENHL_SFX_SPELL_LOOPS=0`: Lumos / Wingardium sounds as plain one-shots (no loop, nothing to
/// stop), the pre-2026-10-15 behaviour.
fn spell_loops() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_SFX_SPELL_LOOPS").is_ok_and(|v| v.trim() == "0"))
}

/// The Wwise game object a caster's utility spell loop plays on (one per caster and spell).
fn loop_obj(caster: u64, spell: UtilitySpell) -> u64 {
    (caster ^ 0x5554_494C_0000_0000).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ spell as u64
}

const SFX_LUMOS_ON: &str = "/Game/WWise/Events/Spells/Lumos/lumos_cast";
const SFX_LUMOS_OFF: &str = "/Game/WWise/Events/Spells/Wand/wand_off";
const SFX_REVELIO: &str = "/Game/WWise/Events/Spells/Revelio/revelio_cast";
const SFX_REVELIO_PING: &str = "/Game/WWise/Events/Spells/Revelio/revelio_ping";
const SFX_CRYSTAL: &str = "/Game/WWise/Events/Puzzles/Puzzle_A_Lumos_Crystals/Puzzle_Lumos_Crystals_Solve1";
const SFX_REPARO_START: &str = "/Game/WWise/Events/Spells/Reparo/jt_reparo/jt_reparo_start";
const SFX_REPARO_END: &str = "/Game/WWise/Events/Spells/Reparo/jt_reparo/jt_reparo_end";

/// HL `BP_RevelioSpell`'s post-process blend-out (s).
const REVELIO_BLEND_OUT: f32 = 1.35;
/// How fast the Revelio ring travels outward (m/s; HL drives it by `DA_RevelioCurve`).
const REVELIO_RING_M_S: f32 = 45.0;
/// Highlight colours: interactables, secrets.
const GOLD: Color = Color::srgb(1.0, 0.72, 0.28);
const BLUE: Color = Color::srgb(0.55, 0.8, 1.0);
/// At most this many objects are highlighted per pulse (nearest first).
const REVELIO_MAX: usize = 160;

/// HL's Revelio highlight is `BP_SkinFX_RevelioHidden` on each revealed object (read from the
/// install 2026-10-19): `Glow Color` (linear) 0.5 / 0.31 / 0.113, an ASR envelope of 0.3 s attack,
/// a held sustain (12 s, ended by the spell) and 1.0 s release, and on reveal its
/// `VFX_C_RevelioHidden_Ping` curve on `Opacity_Ping` (cubic keys below: up to 0.9 at 0.85 s,
/// 0.15 at 2.2 s, gone at 3 s). Its stencil / custom-depth outline is a render pass we don't have;
/// the glow shell carries HL's colour, envelope and ping instead.
const REVELIO_HL_GLOW: [f32; 3] = [0.5, 0.309696, 0.113221];
const REVELIO_HL_ATTACK_S: f32 = 0.3;
const REVELIO_HL_RELEASE_S: f32 = 1.0;
/// `VFX_C_RevelioHidden_Ping` keys: (time, value, tangent).
const REVELIO_HL_PING: [(f32, f32, f32); 4] = [(0.0, 0.0, 1.752_088_3), (0.853_968, 0.9, 0.0), (2.2, 0.15, -0.320_977_7), (3.0, 0.0, 0.0)];
/// The held glow between pings (the ping curve's own tail level).
const REVELIO_HL_HOLD: f32 = 0.15;
/// Emissive scale of the glow shell (unlit additive; tuned like the old shell's 6x).
const REVELIO_GLOW_NITS: f32 = 10.0;

/// `OPENHL_REVELIO_HL_SKINFX=0`: the old highlight (gold / pale-blue shells breathing on a sine,
/// 1.35 s blend-out) instead of HL's `RevelioHidden` colour, envelope and ping.
fn revelio_hl() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_REVELIO_HL_SKINFX").is_ok_and(|v| v.trim() == "0"))
}

/// UE `RCIM_Cubic` between keys (Hermite with each key's tangent), held at both ends.
fn hl_cubic(keys: &[(f32, f32, f32)], t: f32) -> f32 {
    let (Some(first), Some(last)) = (keys.first(), keys.last()) else { return 0.0 };
    if t <= first.0 {
        return first.1;
    }
    if t >= last.0 {
        return last.1;
    }
    let i = keys.windows(2).position(|w| t < w[1].0).unwrap_or(0);
    let ((t0, v0, m0), (t1, v1, m1)) = (keys[i], keys[i + 1]);
    let dt = t1 - t0;
    let s = (t - t0) / dt;
    let (s2, s3) = (s * s, s * s * s);
    (2.0 * s3 - 3.0 * s2 + 1.0) * v0 + (s3 - 2.0 * s2 + s) * m0 * dt + (-2.0 * s3 + 3.0 * s2) * v1 + (s3 - s2) * m1 * dt
}

/// HL's highlight strength on an object revealed `t` s ago, `el` s into the pulse: the ASR
/// envelope times the held glow plus the reveal ping.
fn revelio_glow(t: f32, el: f32) -> f32 {
    if t < 0.0 {
        return 0.0;
    }
    let attack = (t / REVELIO_HL_ATTACK_S).clamp(0.0, 1.0);
    let release = if el <= REVELIO_SECS { 1.0 } else { (1.0 - (el - REVELIO_SECS) / REVELIO_HL_RELEASE_S).clamp(0.0, 1.0) };
    attack * release * (REVELIO_HL_HOLD + hl_cubic(&REVELIO_HL_PING, t))
}

/// Stream C: HL's stencil outline strength (`VFX_MP_Revelio.FXMaterialStrength`) on an object the
/// ring reached `t` s ago, `el` s into the pulse: `RevelioHidden`'s 0.3 s attack / held / 1 s
/// release envelope (the BP's own timeline is not decoded), without the hidden-object ping.
fn revelio_outline_strength(t: f32, el: f32) -> f32 {
    if t < 0.0 {
        return 0.0;
    }
    let attack = (t / REVELIO_HL_ATTACK_S).clamp(0.0, 1.0);
    let release = if el <= REVELIO_SECS { 1.0 } else { (1.0 - (el - REVELIO_SECS) / REVELIO_HL_RELEASE_S).clamp(0.0, 1.0) };
    attack * release
}

/// On an object root whose `params.lumos.role` is set (moth / frame / glowbugs / crystal).
#[derive(Component, Clone, Debug)]
pub struct LumosRole(pub String);

/// Bot script steps (`lumos`, `revelio`, `reparo`): (spell, on, aim).
#[derive(Resource, Default)]
pub struct PendingUtilityBot(pub Vec<(UtilitySpell, bool, Vec3)>);

/// Received `UtilityFx`, for the windowed effects (headless clients only log them).
#[derive(Resource, Default)]
struct FxQueue(Vec<UtilityFx>);

/// The local Lumos toggle (what we last asked for).
#[derive(Resource, Default)]
struct LocalLumos(bool);

/// Networking + logging, windowed and headless (bots).
pub struct UtilityNetPlugin;

impl Plugin for UtilityNetPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<PendingUtilityBot>().init_resource::<FxQueue>().init_resource::<LocalLumos>().add_systems(Update, (send_bot_casts, receive_fx, log_state).chain().in_set(crate::net::NetSet));
    }
}

/// The effects (windowed).
pub struct UtilityPlugin;

impl Plugin for UtilityPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(UtilityNetPlugin)
            .add_message::<crate::net::combat::CasterOverlay>()
            .init_resource::<Revelio>()
            .add_systems(Update, (input, lumos_lights, play_fx, move_followers, target_states, drive_revelio).chain().after(receive_fx).in_set(crate::net::NetSet));
    }
}

/// rc164-first: utility spells asked for (cast, or a light lit) since `hlui::hints` last looked: its "not learned yet"
/// banner reads them (a key or a bot step alike). At most a few are kept.
pub static ASKED: std::sync::Mutex<Vec<UtilitySpell>> = std::sync::Mutex::new(Vec::new());

fn send(tx: &mut Query<&mut MessageSender<UtilityCast>, (With<NetClient>, With<Connected>)>, c: UtilityCast) -> bool {
    if c.on
        && let Ok(mut a) = ASKED.lock()
        && a.len() < 8
    {
        a.push(c.spell);
    }
    match tx.single_mut() {
        Ok(mut tx) => {
            tx.send::<ReliableChannel>(c);
            true
        }
        Err(_) => false,
    }
}

fn send_bot_casts(mut pending: ResMut<PendingUtilityBot>, mut local: ResMut<LocalLumos>, mut tx: Query<&mut MessageSender<UtilityCast>, (With<NetClient>, With<Connected>)>) {
    for (spell, on, aim) in pending.0.drain(..) {
        if spell == UtilitySpell::Lumos {
            local.0 = on;
        }
        if send(&mut tx, UtilityCast { spell, on, aim }) {
            info!("utility: bot cast {}{}", spell.name(), if spell == UtilitySpell::Lumos { if on { " on" } else { " off" } } else { "" });
        }
    }
}

fn receive_fx(mut rx: Query<&mut MessageReceiver<UtilityFx>, With<NetClient>>, mut queue: ResMut<FxQueue>, windowed: Option<Res<Revelio>>) {
    if windowed.is_none() {
        queue.0.clear();
    }
    let Ok(mut rx) = rx.single_mut() else { return };
    for f in rx.receive() {
        info!("utility: {} from player {} at ({:.1}, {:.1}, {:.1}){}", f.spell.name(), f.caster, f.pos.x, f.pos.y, f.pos.z, if f.spell == UtilitySpell::Lumos { if f.on { " — on" } else { " — off" } } else { "" });
        queue.0.push(f);
    }
}

/// Logs the server's Lumos followers and targets (bot verification).
fn log_state(followers: Query<(&WorldObjectId, &Follower), (With<Remote>, Changed<Follower>)>, targets: Query<(&WorldObjectId, &NetState), (With<Remote>, Changed<NetState>)>, lit: Query<(&PlayerId, &LumosLit), Changed<LumosLit>>, mut last_mode: Local<HashMap<String, u8>>) {
    for (id, f) in &followers {
        if last_mode.insert(id.0.clone(), f.mode as u8) != Some(f.mode as u8) {
            info!("utility: follower {} {:?} at ({:.1}, {:.1}, {:.1}) leader {}", id.0, f.mode, f.pos.x, f.pos.y, f.pos.z, f.leader);
        }
    }
    for (id, st) in &targets {
        if id.0.contains("Moth") || id.0.contains("Crystal") || id.0.contains("Sphinx") {
            info!("utility: {} {}", id.0, if st.open { "done (dissolved / lit / solved)" } else { "reset" });
        }
    }
    for (p, l) in &lit {
        info!("utility: player {} Lumos {}", p.0, if l.0 { "lit" } else { "out" });
    }
}

/// Shift+7 Lumos, Shift+8 Revelio, Shift+9 Reparo (the old keys), and (spell gameplay 2026-10-15)
/// HL's own controls: Revelio on its key (R, `bindings::Act::Revelio`; on a broom R is Turbo), and
/// the utility spells slotted in the spell sets (Lumos, Reparo, Wingardium Leviosa, Evanesco,
/// Conjuration) on keys 1-4 like any spell. Wingardium is held: the press picks up, the aim streams
/// while the key is down (10 Hz), the release lets go.
fn input(
    keys: Res<ButtonInput<KeyCode>>,
    source: Option<Res<InputSource>>,
    blocked: Option<Res<InputBlocked>>,
    mut local: ResMut<LocalLumos>,
    cam: Query<&GlobalTransform, With<Camera3d>>,
    mut tx: Query<&mut MessageSender<UtilityCast>, (With<NetClient>, With<Connected>)>,
    spatial: avian3d::prelude::SpatialQuery,
    (loadout, me, school_keys, mut carry): (Option<Res<crate::net::combat::ClientLoadout>>, Query<Option<&shared::flight::Flight>, With<LocalPlayer>>, Option<Res<crate::school::SchoolKeys>>, Local<Option<(KeyCode, f32)>>),
    time: Res<Time<Real>>,
) {
    if source.as_deref() != Some(&InputSource::Live) || blocked.is_some_and(|b| b.0) {
        return;
    }
    let aim = cam.iter().next().map_or(Vec3::ZERO, |c| c.translation() + *c.forward() * 20.0);
    // What the crosshair rests on (Reparo / Evanesco / Wingardium / Conjuration target it).
    let at = |reach: f32| cam.iter().next().and_then(|c| spatial.cast_ray(c.translation(), c.forward(), reach + 10.0, true, &avian3d::prelude::SpatialQueryFilter::from_mask(crate::world::colliders::WITHOUT_BLOCKERS)).map(|h| c.translation() + *c.forward() * h.distance)).unwrap_or(aim);
    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    let on_foot = me.single().ok().flatten().is_none_or(|f| f.mode == shared::flight::MoveMode::Ground);
    // Wingardium held: stream the aim, let go on release.
    if let Some((k, next)) = *carry {
        let now = time.elapsed_secs();
        if !keys.pressed(k) {
            send(&mut tx, UtilityCast { spell: UtilitySpell::Wingardium, on: false, aim: at(shared::utility::WINGARDIUM_RANGE_M) });
            *carry = None;
        } else if now >= next {
            let c = cam.iter().next();
            let point = c.map_or(aim, |c| c.translation() + *c.forward() * 6.0);
            send(&mut tx, UtilityCast { spell: UtilitySpell::Wingardium, on: true, aim: point });
            *carry = Some((k, now + 0.1));
        }
    }
    if !shift {
        if on_foot && keys.just_pressed(crate::bindings::key(crate::bindings::Act::Revelio)) {
            send(&mut tx, UtilityCast { spell: UtilitySpell::Revelio, on: true, aim });
            return;
        }
        // A utility spell in the active set's slot (keys 1-4); combat spells are `net::combat`'s.
        let school = school_keys.is_some_and(|k| k.0);
        if let Some(lo) = loadout.as_deref().filter(|_| on_foot && !school) {
            use crate::bindings::{Act, key};
            for (i, k) in [key(Act::Spell1), key(Act::Spell2), key(Act::Spell3), key(Act::Spell4)].into_iter().enumerate() {
                if !keys.just_pressed(k) {
                    continue;
                }
                let Some(u) = lo.active_set()[i].and_then(|s| s.utility()) else { continue };
                match u {
                    UtilitySpell::Lumos => {
                        local.0 = !local.0;
                        send(&mut tx, UtilityCast { spell: u, on: local.0, aim });
                    }
                    UtilitySpell::Wingardium => {
                        send(&mut tx, UtilityCast { spell: u, on: true, aim: at(shared::utility::WINGARDIUM_RANGE_M) });
                        *carry = Some((k, time.elapsed_secs() + 0.25));
                    }
                    UtilitySpell::Reparo => {
                        send(&mut tx, UtilityCast { spell: u, on: true, aim: at(shared::utility::REPARO_RANGE_M) });
                    }
                    UtilitySpell::Evanesco => {
                        send(&mut tx, UtilityCast { spell: u, on: true, aim: at(shared::utility::EVANESCO_RANGE_M) });
                    }
                    UtilitySpell::Conjuration => {
                        send(&mut tx, UtilityCast { spell: u, on: true, aim: at(shared::utility::CONJURATION_RANGE_M) });
                        // ror-decor pass: in your Room of Requirement it opens HL's conjuration HUD.
                        crate::ror::conjuration_cast();
                    }
                    UtilitySpell::Revelio => {
                        send(&mut tx, UtilityCast { spell: u, on: true, aim });
                    }
                }
                info!("utility: slot {} casts {}", i + 1, u.name());
                return;
            }
        }
        return;
    }
    if keys.just_pressed(KeyCode::Digit7) {
        local.0 = !local.0;
        send(&mut tx, UtilityCast { spell: UtilitySpell::Lumos, on: local.0, aim });
    } else if keys.just_pressed(KeyCode::Digit8) {
        send(&mut tx, UtilityCast { spell: UtilitySpell::Revelio, on: true, aim });
    } else if keys.just_pressed(KeyCode::Digit9) {
        // Reparo mends what the crosshair rests on (the world point under it).
        send(&mut tx, UtilityCast { spell: UtilitySpell::Reparo, on: true, aim: at(shared::utility::REPARO_RANGE_M) });
    }
}

/// The wand light of a lit player: `0` is the player entity carrying `LumosLit`.
#[derive(Component)]
struct LumosLight(Entity);

/// `OPENHL_UTILITY_WAND_ANCHOR=0`: utility spells' effects play in the world where they were cast
/// and Lumos' light sits at a fixed offset from the body (before 2026-10-19), not on the wand tip.
fn wand_anchor_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_UTILITY_WAND_ANCHOR").is_ok_and(|v| v.trim() == "0"))
}

/// The drawn body of a player entity: itself when it is ours, else its avatar.
fn body_of_player(e: Entity, mine: &Query<(), With<LocalPlayer>>, avatars: &Query<(Entity, &crate::net::avatar::RemoteAvatar)>) -> Entity {
    if mine.contains(e) {
        return e;
    }
    avatars.iter().find(|(_, a)| a.data == e).map_or(e, |(av, _)| av)
}

/// HL's Lumos (`BP_LumosSpell`): the wand light and its lens-flare muzzle on the wand tip
/// ([`crate::spellvfx::WAND_TIP_LOCAL`]), moving with the hand. A rebuilt rig (new wand) gets the
/// light back on its new wand.
fn lumos_lights(
    mut commands: Commands,
    lib: Res<crate::spellvfx::Library>,
    players: Query<(Entity, &LumosLit)>,
    lights: Query<(Entity, &LumosLight)>,
    (mine, avatars, children, names): (Query<(), With<LocalPlayer>>, Query<(Entity, &crate::net::avatar::RemoteAvatar)>, Query<&Children>, Query<&Name>),
) {
    for (e, lit) in &players {
        let existing: Vec<Entity> = lights.iter().filter(|(_, l)| l.0 == e).map(|(k, _)| k).collect();
        if lit.0 && existing.is_empty() {
            let (parent, local) = if wand_anchor_enabled() {
                let body = body_of_player(e, &mine, &avatars);
                let wand = crate::spellvfx::wand_anchor(body, &children, &names);
                // No wand on the rig yet: wait for it (the light comes on the frame it appears).
                if names.get(wand).map_or(true, |n| n.as_str() != "Wand") {
                    continue;
                }
                (wand, crate::spellvfx::WAND_TIP_LOCAL)
            } else {
                // Raised and ahead of the body, where the wand tip is held while lit.
                (e, Vec3::new(0.25, 0.55, -0.45))
            };
            let light = commands
                .spawn((
                    Name::new("Lumos"),
                    LumosLight(e),
                    PointLight {
                        intensity: crate::world::light_units::local_lumens(LUMOS_INTENSITY_UE, "unitless", None),
                        range: LUMOS_RADIUS_M,
                        color: Color::srgb(0.86, 0.92, 1.0),
                        shadow_maps_enabled: false,
                        ..default()
                    },
                    Transform::from_translation(local),
                    ChildOf(parent),
                ))
                .id();
            crate::spellvfx::play_system(&mut commands, &lib, LUMOS_FLARE, Vec3::ZERO, Vec3::Y, Some(light));
        } else if !lit.0 {
            for k in existing {
                commands.entity(k).try_despawn();
            }
        }
    }
}

/// Spell feel G14: the caster's HL cast for a utility spell (`assets/animsets/biped.ron`):
/// Lumos' start (on only), Reparo's `ABL_Reparo_AOE`, Evanesco's / Conjuration's Conjuring
/// abilities, Revelio's `Hu_BM_Spell_Revelio`; Wingardium (HL's generic channelling loop) keeps the
/// generic cast. `OPENHL_SPELL_CASTER_CLIPS=0`: none (before 2026-10-18).
pub fn utility_cast_overlay(spell: UtilitySpell, on: bool) -> Option<&'static str> {
    if !crate::net::combat::caster_clips_enabled() {
        return None;
    }
    Some(match spell {
        UtilitySpell::Lumos if on => "cast_lumos|cast",
        UtilitySpell::Lumos => return None,
        UtilitySpell::Reparo => "cast_reparo|cast_heavy",
        UtilitySpell::Evanesco => "cast_vanish|cast",
        UtilitySpell::Conjuration => "cast_conjure|cast",
        UtilitySpell::Revelio => "cast_revelio|cast",
        UtilitySpell::Wingardium if on => "cast_hvy_spin|cast_heavy",
        UtilitySpell::Wingardium => return None,
    })
}

fn play_fx(
    mut commands: Commands,
    mut queue: ResMut<FxQueue>,
    lib: Res<crate::spellvfx::Library>,
    mut cache: ResMut<crate::worldfx::EventCache>,
    mut sfx: MessageWriter<crate::sfx::SfxEvent>,
    mut stops: MessageWriter<crate::sfx::SfxStop>,
    mut stingers: MessageWriter<crate::audio::MusicStinger>,
    me: Query<&PlayerId, With<LocalPlayer>>,
    mut revelio: ResMut<Revelio>,
    mut caster_anim: MessageWriter<crate::net::combat::CasterOverlay>,
    (players, mine, avatars, children, names, gts, objects, mut carries): (
        Query<(Entity, &PlayerId)>,
        Query<(), With<LocalPlayer>>,
        Query<(Entity, &crate::net::avatar::RemoteAvatar)>,
        Query<&Children>,
        Query<&Name>,
        Query<&GlobalTransform>,
        Query<(Entity, &WorldObject)>,
        Local<HashMap<u64, Vec<Entity>>>,
    ),
    render_tick: Res<crate::net::RenderTick>,
) {
    let my_id = me.iter().next().map(|p| p.0);
    // Multiplayer parity (spellpass 2026-10-28): another player's utility cast plays when the render
    // timeline reaches its tick, with the caster's body drawn casting it (it used to play on
    // arrival, about one interpolation delay early). `OPENHL_UTILITY_FX_TIMELINE=0`: on arrival.
    static TIMELINE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on_timeline = *TIMELINE.get_or_init(|| !std::env::var("OPENHL_UTILITY_FX_TIMELINE").is_ok_and(|v| v.trim() == "0"));
    let rt = render_tick.0;
    let (due, later): (Vec<UtilityFx>, Vec<UtilityFx>) = queue.0.drain(..).partition(|f| !on_timeline || Some(f.caster) == my_id || f.tick as f32 <= rt);
    queue.0 = later;
    // HL attaches a utility spell's wand effects to the wand (`bAttached`): the caster's wand and
    // its tip, when the caster is drawn here.
    let wand_of = |caster: u64| -> Option<(Entity, Vec3)> {
        if !wand_anchor_enabled() {
            return None;
        }
        let e = players.iter().find(|(_, p)| p.0 == caster)?.0;
        let body = body_of_player(e, &mine, &avatars);
        crate::spellvfx::wand_tip(body, &children, &names, &gts).filter(|(w, _)| *w != body)
    };
    // The object a spell targets, by its id (`UtilityFx::target`).
    let object_of = |id: &Option<String>| -> Option<Entity> {
        let id = id.as_deref().filter(|_| wand_anchor_enabled())?;
        objects.iter().find(|(_, o)| o.id == id).map(|(e, _)| e)
    };
    // A wand effect: on the caster's wand tip, else (no drawn caster) where it was cast as before.
    let wand_fx = |commands: &mut Commands, path: &str, caster: u64, fallback: Vec3, dir: Vec3| -> Vec<Entity> {
        match wand_of(caster) {
            Some((wand, tip)) => crate::spellvfx::play_system_attached(commands, &lib, path, tip, dir, wand).effects,
            None => crate::spellvfx::play_system(commands, &lib, path, fallback, dir, None).effects,
        }
    };
    for f in due {
        // Spell feel G14: the caster's own HL cast for the utility spell.
        if let Some(overlay) = utility_cast_overlay(f.spell, f.on) {
            caster_anim.write(crate::net::combat::CasterOverlay { caster: f.caster, overlay });
        }
        match f.spell {
            UtilitySpell::Lumos => {
                // On the caster's Lumos game object, so a loop the cast starts runs until the
                // light goes out (`OPENHL_SFX_SPELL_LOOPS=0`: plain one-shots as before).
                if !f.on && spell_loops() {
                    stops.write(crate::sfx::SfxStop { obj: loop_obj(f.caster, UtilitySpell::Lumos), events: vec![], loops_only: true, fade_ms: 300 });
                }
                if f.on && spell_loops() {
                    sfx.write(crate::sfx::SfxEvent::at(LUMOS_BANK, crate::sfx::SfxTarget::Id(crate::sfx::rules::fnv("lumos_cast")), f.pos).on_object(loop_obj(f.caster, UtilitySpell::Lumos)));
                } else {
                    crate::worldfx::play_hl_event(&mut cache, &mut sfx, if f.on { SFX_LUMOS_ON } else { SFX_LUMOS_OFF }, f.pos);
                }
            }
            UtilitySpell::Revelio => {
                let feet = f.pos - Vec3::Y * 1.0;
                crate::spellvfx::play_system(&mut commands, &lib, REVELIO_BLOOM, feet, Vec3::Y, None);
                wand_fx(&mut commands, REVELIO_MUZZLE, f.caster, f.pos + Vec3::Y * 0.4, f.dir);
                crate::worldfx::play_hl_event(&mut cache, &mut sfx, SFX_REVELIO, f.pos);
                if Some(f.caster) == my_id {
                    crate::worldfx::play_hl_event(&mut cache, &mut sfx, SFX_REVELIO_PING, f.pos);
                    // HL's Revelio music stinger, for the caster: the state-driven `_PeterM` one (the
                    // trigger-based `Music_Stinger_Revelio` has no stinger on the exploration branch).
                    stingers.write(crate::audio::MusicStinger("Music_Stinger_Revelio_PeterM"));
                    revelio.start = Some((f.pos, 0.0));
                }
            }
            UtilitySpell::Reparo => {
                wand_fx(&mut commands, REPARO_WAND, f.caster, f.pos + Vec3::Y * 0.4, f.dir);
                // On the mended object (it rides it as it reassembles), else where it was cast.
                let target = object_of(&f.target);
                for path in [REPARO_BURST, REPARO_DONE] {
                    match target {
                        Some(o) => crate::spellvfx::play_system_attached(&mut commands, &lib, path, f.at, Vec3::Y, o),
                        None => crate::spellvfx::play_system(&mut commands, &lib, path, f.at, Vec3::Y, None),
                    };
                }
                crate::worldfx::play_hl_event(&mut cache, &mut sfx, SFX_REPARO_START, f.pos);
                crate::worldfx::play_hl_event(&mut cache, &mut sfx, SFX_REPARO_END, f.at);
            }
            UtilitySpell::Wingardium => {
                // HL's carry is channelled: the wand muzzle and the carry aura (`WingardiumTarget`,
                // on the held object, moving with it) last the whole hold and end on the release.
                for e in carries.remove(&f.caster).unwrap_or_default() {
                    commands.entity(e).try_insert(crate::spellvfx::StopEffect);
                }
                if f.on {
                    let mut held = wand_fx(&mut commands, WINGARDIUM_MUZZLE, f.caster, f.pos + Vec3::Y * 0.4, f.dir);
                    match object_of(&f.target) {
                        Some(o) => held.extend(crate::spellvfx::play_system_attached(&mut commands, &lib, WINGARDIUM_TARGET, f.at, Vec3::Y, o).effects),
                        None => held.extend(crate::spellvfx::play_system(&mut commands, &lib, WINGARDIUM_TARGET, f.at, Vec3::Y, None).effects),
                    }
                    if wand_anchor_enabled() {
                        carries.insert(f.caster, held);
                    }
                }
                if spell_loops() {
                    // HL's levitation loop (`wingardium_levitate`, a looping Wwise sound) on the
                    // caster's Wingardium game object; `wingardium_levitate_Stop` on the same
                    // object stops it as the object is let go (and a stage stop backs it up).
                    let obj = loop_obj(f.caster, UtilitySpell::Wingardium);
                    let name = if f.on { "wingardium_levitate" } else { "wingardium_levitate_Stop" };
                    sfx.write(crate::sfx::SfxEvent::at(WINGARDIUM_BANK, crate::sfx::SfxTarget::Id(crate::sfx::rules::fnv(name)), f.at).on_object(obj));
                    if !f.on {
                        stops.write(crate::sfx::SfxStop { obj, events: vec![], loops_only: true, fade_ms: 400 });
                    }
                } else {
                    crate::worldfx::play_hl_event(&mut cache, &mut sfx, if f.on { SFX_WINGARDIUM_ON } else { SFX_WINGARDIUM_OFF }, f.at);
                }
            }
            UtilitySpell::Evanesco => {
                crate::spellvfx::play_system(&mut commands, &lib, VANISH_SWIRL, f.at, Vec3::Y, None);
                crate::worldfx::play_hl_event(&mut cache, &mut sfx, SFX_VANISH, f.at);
            }
            UtilitySpell::Conjuration => {
                crate::spellvfx::play_system(&mut commands, &lib, CONJURE_SWIRL, f.at, Vec3::Y, None);
                crate::worldfx::play_hl_event(&mut cache, &mut sfx, SFX_CONJURE, f.at);
            }
        }
    }
}

/// The server's followers move our copies of the moths / glowbugs (eased, facing their way).
fn move_followers(time: Res<Time>, server: Query<(&WorldObjectId, &Follower), With<Remote>>, mut objects: Query<(Entity, &WorldObject, &mut Transform), With<LumosRole>>, mut index: Local<HashMap<String, Entity>>) {
    if index.len() != objects.iter().len() {
        index.clear();
        for (e, o, _) in &objects {
            index.insert(o.id.clone(), e);
        }
    }
    let k = 1.0 - (-time.delta_secs() * 8.0).exp();
    for (id, f) in &server {
        let Some(&e) = index.get(&id.0) else { continue };
        let Ok((_, _, mut tf)) = objects.get_mut(e) else { continue };
        let to = f.pos - tf.translation;
        if to.length_squared() < 1e-6 {
            continue;
        }
        let step = to * k;
        tf.translation += step;
        let flat = step.with_y(0.0);
        if flat.length_squared() > 1e-6 {
            let want = Transform::IDENTITY.looking_to(flat.normalize(), Vec3::Y).rotation;
            tf.rotation = tf.rotation.slerp(want, k);
        }
    }
}

/// A frame dissolved (or back), a crystal lit: HL's effect and sound on a fresh change; the
/// state alone on first sight (late join / streamed in).
fn target_states(
    mut commands: Commands,
    lib: Res<crate::spellvfx::Library>,
    mut cache: ResMut<crate::worldfx::EventCache>,
    mut sfx: MessageWriter<crate::sfx::SfxEvent>,
    server: Query<(&WorldObjectId, &NetState), With<Remote>>,
    mut objects: Query<(Entity, &WorldObject, &LumosRole, &GlobalTransform, &mut Visibility)>,
    mut seen: Local<HashMap<String, bool>>,
) {
    for (id, st) in &server {
        let first = !seen.contains_key(&id.0);
        if seen.get(&id.0) == Some(&st.open) {
            continue;
        }
        let Some((e, _, role, gt, mut vis)) = objects.iter_mut().find(|(_, o, ..)| o.id == id.0) else { continue };
        seen.insert(id.0.clone(), st.open);
        let pos = gt.translation();
        match role.0.as_str() {
            "frame" => {
                *vis = if st.open { Visibility::Hidden } else { Visibility::Inherited };
                if st.open && !first {
                    crate::spellvfx::play_system(&mut commands, &lib, FRAME_VANISH, pos, Vec3::Y, None);
                    crate::spellvfx::play_system(&mut commands, &lib, MOTH_SPARKLE, pos, Vec3::Y, None);
                }
            }
            "crystal" if st.open => {
                crate::spellvfx::play_system(&mut commands, &lib, CRYSTAL_EMBERS, pos + Vec3::Y * 1.5, Vec3::Y, Some(e));
                if !first {
                    crate::worldfx::play_hl_event(&mut cache, &mut sfx, SFX_CRYSTAL, pos);
                }
            }
            _ => {}
        }
    }
}

/// The caster's Revelio: start point and elapsed time; the highlighted objects.
#[derive(Resource, Default)]
struct Revelio {
    start: Option<(Vec3, f32)>,
    /// (object, distance, shell entities, important).
    marked: Vec<(Entity, f32, Vec<Entity>, bool)>,
    mats: Option<(Handle<StandardMaterial>, Handle<StandardMaterial>)>,
    /// HL's SkinFX highlight: one material per marked object (its own reveal ping), by index.
    own: Vec<Handle<StandardMaterial>>,
    /// Stream C, HL's stencil outline (`spellvfx::revelio`): (inside, outside) materials per
    /// marked object, by index.
    outline: Vec<(Handle<crate::spellvfx::revelio::RevelioMaterial>, Handle<crate::spellvfx::revelio::RevelioMaterial>)>,
}

/// The stencil outline's inputs, bundled (system parameter count).
type RevelioOutlineParams<'w, 's> = (
    ResMut<'w, Assets<crate::spellvfx::revelio::RevelioMaterial>>,
    ResMut<'w, crate::spellvfx::skinfx::SkinFxTextures>,
    ResMut<'w, Assets<Image>>,
    Option<Res<'w, crate::spellvfx::render::SpellAdapt>>,
    Query<'w, 's, (&'static Camera, &'static GlobalTransform), With<Camera3d>>,
);

#[derive(Component)]
struct RevelioShell;

/// HL's reach: 40 m inside Hogwarts, 82 m elsewhere (the castle's rough footprint around the
/// world origin).
fn revelio_range(p: Vec3) -> f32 {
    if p.x.abs() < 350.0 && (-450.0..150.0).contains(&p.z) { REVELIO_RANGE_HOGWARTS_M } else { REVELIO_RANGE_OVERLAND_M }
}

fn is_secret(o: &WorldObject, st: Option<&InteractState>) -> bool {
    matches!(o.family.as_str(), "collectible" | "demiguise") || (o.family == "chest" && st.is_some_and(|s| !s.looted))
}

#[allow(clippy::too_many_arguments)]
fn drive_revelio(
    mut commands: Commands,
    time: Res<Time>,
    mut rv: ResMut<Revelio>,
    mut mats: ResMut<Assets<StandardMaterial>>,
    objects: Query<(Entity, &WorldObject, &GlobalTransform, Option<&InteractState>, Has<crate::worldfx::ReactObject>, Has<LumosRole>)>,
    children: Query<&Children>,
    meshes: Query<(&Mesh3d, &GlobalTransform, Option<&bevy::mesh::skinning::SkinnedMesh>), Without<RevelioShell>>,
    mut vis: Query<&mut Visibility, With<RevelioShell>>,
    (mut omats, mut otex, mut images, adapt, cams): RevelioOutlineParams,
) {
    let Some((origin, el)) = rv.start else { return };
    let outline_on = crate::spellvfx::revelio::outline_enabled();
    let (gold, blue) = rv
        .mats
        .get_or_insert_with(|| {
            let m = |c: Color| StandardMaterial { base_color: c.with_alpha(0.0), emissive: LinearRgba::from(c) * 6.0, unlit: true, alpha_mode: AlphaMode::Add, depth_bias: 24.0, cull_mode: None, ..default() };
            (mats.add(m(GOLD)), mats.add(m(BLUE)))
        })
        .clone();
    if el == 0.0 {
        // A new pulse: drop the last one's shells, mark what is in reach (nearest first).
        for (_, _, shells, _) in rv.marked.drain(..) {
            for s in shells {
                commands.entity(s).try_despawn();
            }
        }
        for h in rv.own.drain(..) {
            mats.remove(&h);
        }
        for (a, b) in rv.outline.drain(..) {
            omats.remove(&a);
            omats.remove(&b);
        }
        let range = revelio_range(origin);
        let mut hits: Vec<(Entity, f32, bool)> = objects
            .iter()
            .filter(|(_, o, _, st, react, lumos)| st.is_some() || *react || *lumos || matches!(o.family.as_str(), "brazier" | "collectible" | "demiguise" | "trial_lumos" | "trial_pulley"))
            .map(|(e, o, gt, st, ..)| (e, gt.translation().distance(origin), is_secret(o, st)))
            .filter(|h| h.1 <= range)
            .collect();
        hits.sort_by(|a, b| a.1.total_cmp(&b.1));
        hits.truncate(REVELIO_MAX);
        let otx = if outline_on {
            otex.collect(&mut images);
            otex.get(crate::spellvfx::skinfx::REVELIO_TEX)
        } else {
            Default::default()
        };
        for (e, d, secret) in hits {
            let mut shells = vec![];
            // Stream C: HL's stencil outline, two passes per mesh (no glow shell).
            if outline_on {
                use crate::spellvfx::revelio as ro;
                let p = ro::params(Vec3::ZERO, 0.0, 0.0, secret, 0.0, 0.0, 1080.0);
                let inside = omats.add(ro::material(false, p, otx[0].clone(), otx[1].clone()));
                let outside = omats.add(ro::material(true, p, otx[0].clone(), otx[1].clone()));
                let mut stack = vec![e];
                while let Some(x) = stack.pop() {
                    if let Ok(c) = children.get(x) {
                        stack.extend(c.iter());
                    }
                    if let Ok((mesh, _, skin)) = meshes.get(x) {
                        for (name, m) in [("revelio outline inside", &inside), ("revelio outline outside", &outside)] {
                            let s = commands.spawn((Name::new(name), RevelioShell, Mesh3d(mesh.0.clone()), MeshMaterial3d(m.clone()), Transform::default(), Visibility::Hidden, ChildOf(x), bevy::light::NotShadowCaster)).id();
                            // Skinned meshes are drawn skinned (see the glow shell below).
                            if let Some(skin) = skin {
                                commands.entity(s).insert(skin.clone());
                            }
                            shells.push(s);
                        }
                    }
                }
                rv.marked.push((e, d, shells, secret));
                rv.outline.push((inside, outside));
                continue;
            }
            // HL: every revealed object wears `RevelioHidden` with its own clock (its ping starts
            // as the ring reaches it).
            let own = revelio_hl().then(|| {
                let c = Color::linear_rgb(REVELIO_HL_GLOW[0], REVELIO_HL_GLOW[1], REVELIO_HL_GLOW[2]);
                mats.add(StandardMaterial { base_color: c.with_alpha(0.0), emissive: LinearRgba::BLACK, unlit: true, alpha_mode: AlphaMode::Add, depth_bias: 24.0, cull_mode: None, ..default() })
            });
            let mat = own.clone().unwrap_or_else(|| if secret { blue.clone() } else { gold.clone() });
            let mut stack = vec![e];
            while let Some(x) = stack.pop() {
                if let Ok(c) = children.get(x) {
                    stack.extend(c.iter());
                }
                if let Ok((mesh, _, skin)) = meshes.get(x) {
                    let s = commands.spawn((Name::new("revelio shell"), RevelioShell, Mesh3d(mesh.0.clone()), MeshMaterial3d(mat.clone()), Transform::default(), Visibility::Hidden, ChildOf(x))).id();
                    // A skinned mesh (moths, frames, animated props) must be drawn skinned: without
                    // its skin the renderer pairs a skinned pipeline with an unskinned bind group
                    // (a wgpu validation error that quits the app).
                    if let Some(skin) = skin {
                        commands.entity(s).insert(skin.clone());
                    }
                    shells.push(s);
                }
            }
            rv.marked.push((e, d, shells, secret));
            rv.own.extend(own);
        }
        info!("revelio: {} object(s) within {:.0} m highlighted ({} secrets)", rv.marked.len(), range, rv.marked.iter().filter(|m| m.3).count());
    }
    let el = el + time.delta_secs();
    rv.start = Some((origin, el));
    let ring = el * REVELIO_RING_M_S;
    for (_, d, shells, _) in &rv.marked {
        if *d <= ring {
            for s in shells {
                if let Ok(mut v) = vis.get_mut(*s)
                    && *v != Visibility::Inherited
                {
                    *v = Visibility::Inherited;
                }
            }
        }
    }
    if outline_on && !rv.outline.is_empty() {
        // HL's outline: per object its strength (from when the ring reached it), its distance fade
        // from the camera, the display gain x the live adaptation, the panning time.
        use crate::spellvfx::revelio as ro;
        let cam = cams.iter().filter(|(c, _)| c.is_active).max_by_key(|(c, _)| c.order);
        let (eye, lines) = cam.map_or((origin, 1080.0), |(c, g)| (g.translation(), c.physical_viewport_size().map_or(1080.0, |v| v.y as f32)));
        let gain = crate::spellvfx::revelio::stencil_gain() * if crate::spellvfx::skinfx::gain_adapt_enabled() { adapt.map_or(1.0, |a| a.0) } else { 1.0 };
        let otx = {
            otex.collect(&mut images);
            otex.get(crate::spellvfx::skinfx::REVELIO_TEX)
        };
        let now = time.elapsed_secs_wrapped();
        for (i, (e, d, _, secret)) in rv.marked.iter().enumerate() {
            let centre = objects.get(*e).map_or(origin, |o| o.2.translation());
            let strength = revelio_outline_strength(el - d / REVELIO_RING_M_S, el);
            let p = ro::params(centre, eye.distance(centre), strength, *secret, gain, now, lines);
            if let Some((a, b)) = rv.outline.get(i) {
                for (h, outside) in [(a, false), (b, true)] {
                    if let Some(mut m) = omats.get_mut(h) {
                        m.extension.p = ro::material(outside, p, None, None).extension.p;
                        if m.extension.noise != otx[0] || m.extension.color != otx[1] {
                            m.extension.noise = otx[0].clone();
                            m.extension.color = otx[1].clone();
                        }
                    }
                }
            }
        }
    }
    if revelio_hl() {
        let c = LinearRgba::rgb(REVELIO_HL_GLOW[0], REVELIO_HL_GLOW[1], REVELIO_HL_GLOW[2]);
        for (i, (_, d, ..)) in rv.marked.iter().enumerate() {
            let g = revelio_glow(el - d / REVELIO_RING_M_S, el);
            if let Some(mut m) = rv.own.get(i).and_then(|h| mats.get_mut(h)) {
                m.base_color = Color::LinearRgba(c.with_alpha(0.35 * g.min(1.0)));
                m.emissive = c * (REVELIO_GLOW_NITS * g);
            }
        }
    }
    // Pulse while held (HL's highlight breathes), then blend out.
    let fade = if el < REVELIO_SECS { 0.75 + 0.25 * (el * 4.0).sin() } else { (1.0 - (el - REVELIO_SECS) / REVELIO_BLEND_OUT).max(0.0) };
    for (h, c) in [(&gold, GOLD), (&blue, BLUE)] {
        if let Some(mut m) = mats.get_mut(h) {
            m.base_color = c.with_alpha(0.35 * fade);
            m.emissive = LinearRgba::from(c) * (6.0 * fade);
        }
    }
    let out = if revelio_hl() { REVELIO_HL_RELEASE_S } else { REVELIO_BLEND_OUT };
    if el >= REVELIO_SECS + out {
        for (_, _, shells, _) in rv.marked.drain(..) {
            for s in shells {
                commands.entity(s).try_despawn();
            }
        }
        for h in rv.own.drain(..) {
            mats.remove(&h);
        }
        for (a, b) in rv.outline.drain(..) {
            omats.remove(&a);
            omats.remove(&b);
        }
        rv.start = None;
        rv.mats = None;
    }
}

#[cfg(test)]
mod spell_gameplay_tests {
    use super::*;

    /// Spell gameplay: the input system (slot utility spells, Revelio's key, Wingardium's hold)
    /// initialises (its queries don't conflict).
    #[test]
    fn input_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(input);
        s.initialize(&mut w);
        let mut p = IntoSystem::into_system(play_fx);
        p.initialize(&mut w);
    }

    /// The wand-anchored Lumos and the HL Revelio highlight systems initialise.
    #[test]
    fn lumos_and_revelio_initialise() {
        let mut w = World::new();
        let mut l = IntoSystem::into_system(lumos_lights);
        l.initialize(&mut w);
        let mut r = IntoSystem::into_system(drive_revelio);
        r.initialize(&mut w);
    }

    /// Stream C: the outline's strength rises over 0.3 s from the ring's arrival, holds, and
    /// releases over 1 s after the pulse (no ping); the system with its outline inputs initialises
    /// in an app (B0001) and does nothing without a pulse.
    #[test]
    fn revelio_outline_strength_and_system() {
        assert_eq!(revelio_outline_strength(-0.1, 1.0), 0.0);
        assert!((revelio_outline_strength(0.15, 1.0) - 0.5).abs() < 1e-5);
        assert_eq!(revelio_outline_strength(5.0, 5.0), 1.0);
        assert!((revelio_outline_strength(5.0, REVELIO_SECS + 0.5) - 0.5).abs() < 1e-4);
        assert_eq!(revelio_outline_strength(5.0, REVELIO_SECS + REVELIO_HL_RELEASE_S), 0.0);
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<Revelio>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<crate::spellvfx::revelio::RevelioMaterial>>()
            .init_resource::<crate::spellvfx::skinfx::SkinFxTextures>()
            .init_resource::<Assets<Image>>()
            .add_systems(Update, drive_revelio);
        app.update();
        app.update();
    }

    /// HL's `RevelioHidden` ping curve through its keys, and the glow's envelope: nothing before
    /// the ring arrives, a 0.3 s attack, the ping's peak at 0.85 s, the hold, the 1 s release.
    #[test]
    fn revelio_glow_follows_hl_curves() {
        for (t, v, _) in REVELIO_HL_PING {
            assert!((hl_cubic(&REVELIO_HL_PING, t) - v).abs() < 1e-4, "key at {t}");
        }
        assert!(hl_cubic(&REVELIO_HL_PING, 0.4) > 0.3 && hl_cubic(&REVELIO_HL_PING, 0.4) < 0.9);
        assert_eq!(revelio_glow(-0.1, 1.0), 0.0);
        assert!(revelio_glow(0.1, 1.0) < revelio_glow(0.3, 1.0));
        let peak = revelio_glow(0.853_968, 2.0);
        assert!((peak - (0.9 + REVELIO_HL_HOLD)).abs() < 1e-3, "{peak}");
        assert!((revelio_glow(5.0, 5.0) - REVELIO_HL_HOLD).abs() < 1e-4, "held between pings");
        assert!(revelio_glow(5.0, REVELIO_SECS + 0.5) < REVELIO_HL_HOLD && revelio_glow(5.0, REVELIO_SECS + REVELIO_HL_RELEASE_S) == 0.0);
    }
}
