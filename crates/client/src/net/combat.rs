//! M6 client combat (docs/design/M6-spells-pvp.md): asking the server to cast,
//! predicting our own casts, and showing everyone's spells on the right timeline.
//!
//! - **Our casts**: a [`CastIntent`] (keyboard/mouse or a bot) is checked against
//!   our replicated mana / cooldowns / status, sent as `CastSpell` (with the
//!   server tick we're drawing others at, for lag compensation), and shown at
//!   once: cast animation + a predicted bolt from our wand. The server's own
//!   projectile for it is never drawn for us; `CastResult { ok: false }` or the
//!   hit/impact event ends our bolt.
//! - **Other players' spells** live on the remote-render timeline ([`RenderTick`],
//!   ~100 ms behind): their replicated `Projectile` is drawn at `pos_at(rt)`, and
//!   `SpellFx` events play when `rt` reaches their tick — so a bolt reaches a
//!   remote player exactly when that player is drawn being hit.
//! - **State on bodies**: Protego bubble + held Protego pose, knocked-out pose,
//!   hit / dodge reactions (anim overlays), from replicated `CombatState`.
//! - **Combat feel** (docs/design/combat-feel.md): HL's four spell sets ([`ClientLoadout`],
//!   keys 1-4, Shift+1-4 / d-pad to switch), the Basic Cast chain's animations, the Protego
//!   counter (Basic Cast while shielding = Stupefy), (Ancient Magic is cut for release: no X / T),
//!   targeting in `net::lockon`, and [`CombatFeelEvent`] for whoever draws feedback.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::*;
use shared::{
    Character, PlayerInput,
    combat::*,
    movement::TICK_HZ,
    net::CombatChannel,
};

use super::{NetClient, RemoteView, RenderTick, spellfx};
use crate::{
    anim::{AnimOverlay, AnimSet},
    camera::{InputSource, LocalPlayer, OrbitCam},
    play::PlayerVisual,
};

/// Ask to cast `spell` toward `aim` (a world point; `None` = straight ahead).
#[derive(Message, Clone, Copy, Debug)]
pub struct CastIntent {
    pub spell: Spell,
    pub aim: Option<Vec3>,
    /// Spell feel G7: the [`PlayerId`] of the lock / soft lock / auto-target the bolt homes on.
    pub target: Option<u64>,
}

pub struct CombatClientPlugin {
    pub headless: bool,
}

impl Plugin for CombatClientPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<CastIntent>()
            // `send_casts` predicts our own stage sounds (also on a headless bot, which drops them;
            // the windowed sfx plugin registers it too, a no-op twice).
            .add_message::<crate::sfx::SfxEvent>()
            .add_message::<LoadoutIntent>()
            .add_message::<DuelIntent>()
            .add_message::<CombatFeelEvent>()
            .init_resource::<CombatClient>()
            .init_resource::<ClientLoadout>()
            .init_resource::<ClientCombo>()
            .init_resource::<LocalFires>()
            .init_resource::<crate::camera::AimHold>()
            .add_systems(Update, (receive_loadout, send_loadout, send_casts, receive_results).chain().in_set(super::NetSet))
            .add_systems(Update, send_duel.in_set(super::NetSet));
        if self.headless {
            // Nothing to draw: drop the events so the receive buffer never grows.
            app.add_systems(Update, drain_fx.in_set(super::NetSet));
        } else {
            app.init_resource::<FxQueue>()
                .init_resource::<RemoteCones>()
                .init_resource::<PredictedHits>()
                .add_message::<CasterOverlay>()
                .add_systems(Update, caster_overlays.after(play_fx).in_set(super::NetSet))
                .add_message::<super::status::StatusEdge>()
                // Also `worldfx`'s (registering twice is a no-op): `play_fx` writes it.
                .add_message::<crate::worldfx::PropSpellHit>()
                .add_systems(Update, super::status::tag_hit_class.in_set(super::NetSet))
                .add_plugins(crate::spellvfx::SpellVfxPlugin)
                .add_plugins(super::lockon::LockOnPlugin)
                .add_systems(Startup, spellfx::setup_spell_assets)
                .add_systems(Update, cast_input.before(send_casts).in_set(super::NetSet))
                // PvP consent: the Duelling key and its notification (HL's notification strip; a
                // second registration of `HlNotify` is a no-op).
                .add_message::<crate::hlui::notify::HlNotify>()
                .add_systems(Update, (duel_input.before(send_duel), duel_notice).in_set(super::NetSet))
                .add_systems(
                    Update,
                    (
                        fire_local,
                        track_projectiles,
                        receive_fx,
                        play_fx,
                        move_bolts,
                        predict_hits,
                        body_state,
                        spellfx::tick_fx,
                    )
                        .chain()
                        .after(receive_results)
                        .in_set(super::NetSet),
                );
        }
    }
}

/// Seconds the body keeps facing the aim after a cast.
const AIM_HOLD_SECS: f32 = 0.6;

/// Our spell sets as the server last confirmed them (plus our own set switches).
#[derive(Resource, Debug, Clone, Default)]
pub struct ClientLoadout {
    pub sets: LoadoutSets,
    pub active: u8,
    /// A `LoadoutSync` arrived (before that, casts aren't checked against the sets).
    pub synced: bool,
    /// The server's note on the last sync (spells left out, newly slotted).
    pub note: String,
}

impl ClientLoadout {
    /// The active set's four slots.
    pub fn active_set(&self) -> [Option<Spell>; LOADOUT_SLOTS] {
        self.sets[(self.active as usize).min(LOADOUT_SETS - 1)].map(Spell::from_u8)
    }
    pub fn allows(&self, s: Spell) -> bool {
        !self.synced || !slottable(s) || in_loadout(&self.sets, s)
    }
}

/// Change the loadout / active set (keys, bots, a future spell menu). Applied locally at once
/// and sent to the server, which answers with the accepted `LoadoutSync`.
#[derive(Message, Clone, Copy, Debug)]
pub struct LoadoutIntent(pub SetLoadout);

/// Our casts' `FireWand` moments still to come (muzzle flash, cone effects), real-time seconds.
#[derive(Resource, Default)]
pub struct LocalFires(Vec<LocalFire>);

struct LocalFire {
    at: f32,
    /// G03: an interrupted cast's `Fizzle` (by cast id) cancels its pending muzzle / cone.
    cast_id: u32,
    spell: Spell,
    origin: Vec3,
    dir: Vec3,
    cone: bool,
    /// Our wand (`spellvfx::wand_anchor`): HL's attached muzzle / flame bundles ride it.
    anchor: Option<Entity>,
    /// The cast's shared seed (`spellvfx::event_seed`: our `PlayerId`, the cast id), so our
    /// muzzle is the one every observer draws.
    seed: Option<u64>,
}

/// Others' casts waiting for their `FireWand` on the remote timeline (HL plays the muzzle, the
/// fired beam and a cone's blast there, not at the press). The caster / cast id let an
/// interrupt's `Fizzle` cancel one (G03).
#[derive(Resource, Default)]
struct RemoteCones(Vec<RemoteFire>);

#[derive(Clone, Copy, Debug)]
struct RemoteFire {
    /// Render tick of its `FireWand`.
    at: f32,
    spell: Spell,
    origin: Vec3,
    dir: Vec3,
    caster: u64,
    cast_id: u32,
    /// The caster's wand anchor.
    anchor: Option<Entity>,
    /// A cone (its blast plays too), else a bolt's muzzle / fired beam only.
    cone: bool,
}

/// `OPENHL_SPELLVFX_REMOTE_FIREWAND=0`: another player's muzzle flash and fired beam play with its
/// prep at the press (before 2026-10-28: a FireWand delay, 0.3-0.4 s, before the bolt left; the
/// caster's own screen shows them at the FireWand).
pub fn remote_firewand_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_REMOTE_FIREWAND").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_SPELL_PREDICT_SFX=0`: our own casts' stage sounds come from the server's echo of the cast
/// (before 2026-10-28: prep, muzzle and fired sounds all at once, a round trip after the press);
/// on, each plays with its predicted stage (prep at the press, muzzle at our FireWand).
pub fn predict_sfx_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELL_PREDICT_SFX").is_ok_and(|v| v.trim() == "0"))
}

/// Plays our casts' muzzle flash and cone effects at their `FireWand`, and others' cone effects
/// when the remote timeline reaches theirs.
fn fire_local(
    mut commands: Commands,
    time: Res<Time<Real>>,
    render_tick: Res<RenderTick>,
    mut fires: ResMut<LocalFires>,
    mut remote: ResMut<RemoteCones>,
    (timeline, me): (Res<LocalTimeline>, Query<&CombatState, With<LocalPlayer>>),
    lib: Option<Res<crate::spellvfx::Library>>,
    mut fx: ResMut<spellfx::SpellAssets>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut sfx: MessageWriter<crate::sfx::SfxEvent>,
) {
    let now = time.elapsed_secs();
    let hl = lib.as_deref().filter(|l| l.ready());
    // (spell, origin, aim, cone, wand, seed, ours, timeline tick)
    let mut due: Vec<(Spell, Vec3, Vec3, bool, Option<Entity>, Option<u64>, bool, f32)> = vec![];
    // G03: stunned / disarmed / KO'd before our own `FireWand`: the server interrupts the cast,
    // so don't draw its muzzle or cone (its `Fizzle` also cancels anything still pending).
    let tick = timeline.tick().0;
    let interrupted = me.single().is_ok_and(|st| !st.can_cast(tick));
    fires.0.retain(|f| {
        if f.at > now {
            return true;
        }
        if !interrupted {
            due.push((f.spell, f.origin, f.dir, f.cone, f.anchor, f.seed, true, tick as f32));
        }
        false
    });
    let rt = render_tick.0;
    remote.0.retain(|r| {
        if r.at > rt {
            return true;
        }
        let seed = Some(crate::spellvfx::event_seed(r.caster, r.cast_id, 0));
        due.push((r.spell, r.origin, r.dir, r.cone, r.anchor, seed, false, rt));
        false
    });
    for (spell, origin, dir, cone, anchor, seed, ours, at_tick) in due {
        use crate::spellvfx::{Stage, play_anchored};
        let def = spell.def();
        let _scope = crate::spellvfx::scope(seed, 0.0, Some(at_tick));
        // Our stage sounds are predicted here (else the server's echo plays them); others' are
        // played here at their FireWand (`remote_firewand_enabled`).
        let sound = !ours || predict_sfx_enabled();
        // HL plays the cast's `MuzzleFX2` / `ProjectileFiredFX2` at `FireWand` for every spell (a
        // cone's too: Ancient Magic's muzzle), attached to the wand (`bAttached`: it rides the hand).
        if crate::spellvfx::stage_log_enabled() {
            info!("stagelog: firewand spell={} ours={ours} cone={cone} tick={at_tick:.1}", def.name);
        }
        // (A cone cast queues two entries: this muzzle one, and its blast below.)
        if let Some(lib) = hl
            && !cone
        {
            for st in [Stage::Muzzle, Stage::ProjectileFired] {
                play_anchored(&mut commands, lib, Some(spell), st, origin, dir, anchor, if sound { Some(&mut sfx) } else { None }, true);
            }
        }
        match (hl, cone) {
            (Some(_), false) => {}
            (Some(lib), true) => {
                // Incendio's `Flame` (VFX_NS_Incendo_Pro_Blast_5M) is attached to the wand in HL:
                // the blast sweeps with the thrust and moves with a strafing caster.
                let st = if spell == Spell::Incendio { Stage::Flame } else { Stage::Hit };
                let at = if st == Stage::Hit { origin + dir * def.range * 0.5 } else { origin };
                play_anchored(&mut commands, lib, Some(spell), st, at, dir, anchor, if sound { Some(&mut sfx) } else { None }, true);
            }
            (None, true) if spell == Spell::Incendio => {
                spellfx::spawn_flames(&mut commands, &mut fx, &mut materials, origin, dir, def.range);
            }
            // The Ancient Magic finisher: `spawn_flames` is Incendio-specific fire.
            (None, true) => {
                spellfx::spawn_burst(&mut commands, &mut fx, &mut materials, spell, FxKind::Cast, origin);
            }
            (None, false) => {}
        }
    }
}

/// Our predicted Basic Cast chain (animation only; the server decides the finisher).
#[derive(Resource, Default, Debug, Clone, Copy)]
pub struct ClientCombo {
    pub step: u8,
    pub until: u32,
}

/// Combat-feel moments for feedback UI / audio (the authenticity pass draws them): perfect
/// blocks, combos, perfect dodges, takedowns, counters and finishers, ours or anyone's.
#[derive(Message, Clone, Copy, Debug, PartialEq)]
pub struct CombatFeelEvent {
    pub kind: FxKind,
    pub spell: Spell,
    pub pos: Vec3,
    pub amount: f32,
    /// We cast it or it involved us.
    pub ours: bool,
}

/// `OPENHL_SPELLVFX_STAGE_FIXES=0`: none of the 2026-10-19 stage triggers (perfect-block
/// `PerfectFX2` / `HitDeflectedFX2`, Accio's `ChargingMuzzleFX2`, Disillusionment's
/// `EndMuzzleFX2`, Protego's wand `MuzzleFX2`).
pub fn hl_stage_fixes() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_STAGE_FIXES").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_WORLDFX_PROP_HITS=0`: a bolt landing on a reactive prop plays the spell's terrain
/// impact (and scorch) as before, instead of HL's `HitActorFX2` on the prop.
pub fn prop_hits_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_WORLDFX_PROP_HITS").is_ok_and(|v| v.trim() == "0"))
}

/// How far past a prop's bounding sphere an impact still reaches it (m): the server's
/// `worldfx.impact_slack_m` (0.6), so the prop the client plays `HitActorFX2` on is the one the
/// server reacts (a bolt aimed at a barrel's foot lands on the ground beside it and still lifts it).
pub const PROP_HIT_SLACK_M: f32 = 0.6;

/// The reactive prop (root, bounds) an impact at `p` reached, by the server's rule (`reached`:
/// centre within half the bounds' diagonal, 0.2..8 m, plus [`PROP_HIT_SLACK_M`]); the nearest
/// surface wins.
pub fn prop_at(props: &Query<(Entity, &crate::worldfx::ReactBounds)>, p: Vec3) -> Option<(Entity, Vec3, Vec3)> {
    pick_prop(props.iter().map(|(e, b)| (e, b.0, b.1)), p)
}

fn pick_prop(props: impl Iterator<Item = (Entity, Vec3, Vec3)>, p: Vec3) -> Option<(Entity, Vec3, Vec3)> {
    let gap = |lo: Vec3, hi: Vec3| ((lo + hi) * 0.5).distance(p) - ((hi - lo).length() * 0.5).clamp(0.2, 8.0);
    props.filter(|(_, lo, hi)| gap(*lo, *hi) <= PROP_HIT_SLACK_M).min_by(|a, b| gap(a.1, a.2).total_cmp(&gap(b.1, b.2)))
}

/// The direction an impact effect faces (HL: the hit surface's normal, `MakeRotFromX(Normal)`).
/// The server's hit normal when the event carries one (`fx_normal`), else back along the bolt.
/// `OPENHL_SPELLVFX_IMPACT_NORMAL=0`: always back along the bolt.
pub fn impact_facing(dir: Vec3, normal: Option<Vec3>) -> Vec3 {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_IMPACT_NORMAL").is_ok_and(|v| v.trim() == "0"));
    match normal.filter(|n| on && n.is_finite() && n.length_squared() > 1e-6) {
        Some(n) => n.normalize(),
        None => -dir.normalize_or(Vec3::NEG_Z),
    }
}

/// The hit normal a `SpellFx` carries (protocol 002c: the server sweep's wall / body capsule / prop
/// surface normal, `SpellFx::normal`); every impact in [`play_fx`] faces it.
pub fn fx_normal(ev: &SpellFx) -> Option<Vec3> {
    ev.normal()
}

/// Spell feel G4: the caster's overlay when its `spell` lands (HL's `ABL_SpellImpact_*` caster
/// abilities). `OPENHL_SPELL_CASTER_CLIPS=0`: none (before 2026-10-18).
pub fn caster_impact_overlay(spell: Spell) -> Option<&'static str> {
    if !caster_clips_enabled() {
        return None;
    }
    match spell {
        Spell::Accio => Some("caster_accio_pull|cast_heavy"),
        Spell::Descendo => Some("caster_descendo_slam|cast_heavy"),
        _ => None,
    }
}

/// `OPENHL_SPELL_CASTER_CLIPS=0`: no caster impact clips (G4) and no utility casts (G14).
pub fn caster_clips_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELL_CASTER_CLIPS").is_ok_and(|v| v.trim() == "0"))
}

/// Play `overlay` on the body of player `caster` (a [`PlayerId`]): other modules' casts (the
/// utility spells' HL flourishes, `crate::utility`).
#[derive(Message, Clone, Copy, Debug, PartialEq)]
pub struct CasterOverlay {
    pub caster: u64,
    pub overlay: &'static str,
}

fn caster_overlays(
    mut commands: Commands,
    mut events: MessageReader<CasterOverlay>,
    me: Query<(Entity, &PlayerId), With<LocalPlayer>>,
    remotes: Query<(Entity, &PlayerId), With<RemoteView>>,
    avatars: Query<(Entity, &super::avatar::RemoteAvatar)>,
    children: Query<&Children>,
    sets: Query<(), With<AnimSet>>,
    mut overlays: Query<&mut AnimOverlay>,
) {
    for ev in events.read() {
        let body = me.iter().find(|(_, p)| p.0 == ev.caster).map(|(e, _)| e).or_else(|| {
            let data = remotes.iter().find(|(_, p)| p.0 == ev.caster)?.0;
            avatars.iter().find(|(_, a)| a.data == data).map(|(e, _)| e)
        });
        let Some(t) = body.and_then(|b| anim_target(b, &children, &sets)) else { continue };
        match overlays.get_mut(t) {
            Ok(mut o) => o.play = Some(ev.overlay.to_owned()),
            Err(_) => {
                commands.entity(t).try_insert(AnimOverlay { play: Some(ev.overlay.to_owned()), hold: None });
            }
        }
    }
}

/// The cast overlay for Basic Cast chain step `step` (HL `CmbtWandAtkLight_Fwd_01..03`, then
/// the light finisher), falling back to the generic cast when a clip isn't converted.
pub fn combo_overlay(step: u8) -> &'static str {
    match step {
        0 => "cast",
        1 => "cast_l2|cast",
        2 => "cast_l3|cast",
        _ => "cast_finisher|cast_heavy",
    }
}

fn receive_loadout(mut lo: ResMut<ClientLoadout>, mut client: Query<&mut MessageReceiver<LoadoutSync>, With<NetClient>>) {
    let Ok(mut rx) = client.single_mut() else { return };
    for m in rx.receive() {
        info!("combat: spell sets {:?}, set {}{}", m.sets, m.active + 1, if m.note.is_empty() { String::new() } else { format!(" ({})", m.note) });
        *lo = ClientLoadout { sets: m.sets, active: m.active, synced: true, note: m.note };
    }
}

fn send_loadout(mut intents: MessageReader<LoadoutIntent>, mut lo: ResMut<ClientLoadout>, mut client: Query<&mut MessageSender<SetLoadout>, (With<NetClient>, With<Connected>)>) {
    for LoadoutIntent(m) in intents.read() {
        lo.sets = m.sets;
        lo.active = m.active.min(LOADOUT_SETS as u8 - 1);
        if let Ok(mut tx) = client.single_mut() {
            tx.send::<CombatChannel>(*m);
        }
    }
}

/// PvP consent (protocol 0032): ask the server to open (`true`) or close (`false`) duelling. The
/// answer is our replicated `CombatState::duel` (closing waits `combat.pvp_flag_off_secs` after our
/// last PvP hit).
#[derive(Message, Clone, Copy, Debug, PartialEq, Eq)]
pub struct DuelIntent(pub bool);

fn send_duel(mut intents: MessageReader<DuelIntent>, mut client: Query<&mut MessageSender<SetDuelFlag>, (With<NetClient>, With<Connected>)>) {
    for DuelIntent(open) in intents.read() {
        if let Ok(mut tx) = client.single_mut() {
            info!("combat: asking to {} duelling", if *open { "open" } else { "close" });
            tx.send::<CombatChannel>(SetDuelFlag { open: *open });
        }
    }
}

/// The Duelling key (`bindings::Act::Duel`) toggles our flag, while the game has the mouse (consent mode only).
fn duel_input(
    source: Res<InputSource>,
    keys: Res<ButtonInput<KeyCode>>,
    cursor: Single<&bevy::window::CursorOptions, With<bevy::window::PrimaryWindow>>,
    me: Query<&CombatState, With<LocalPlayer>>,
    mut out: MessageWriter<DuelIntent>,
) {
    // Unrestricted PvP (the default, `combat.pvp_consent` off): the key does nothing.
    if !PVP_CONSENT.get() || *source != InputSource::Live || cursor.grab_mode == bevy::window::CursorGrabMode::None || !keys.just_pressed(crate::bindings::key(crate::bindings::Act::Duel)) {
        return;
    }
    if let Ok(st) = me.single() {
        out.write(DuelIntent(!st.duel));
    }
}

/// Posts HL's notification strip when our duelling flag changes (only with `combat.pvp_consent` on,
/// where it matters).
fn duel_notice(me: Query<&CombatState, With<LocalPlayer>>, mut was: Local<Option<bool>>, mut out: MessageWriter<crate::hlui::notify::HlNotify>) {
    let Ok(st) = me.single() else {
        *was = None;
        return;
    };
    let prev = was.replace(st.duel);
    if prev.is_some_and(|p| p != st.duel) && PVP_CONSENT.get() {
        out.write(crate::hlui::notify::HlNotify { item: None, header: if st.duel { "Duelling open".into() } else { "Duelling closed".into() }, count: 0 });
    }
}

/// Our cast bookkeeping.
#[derive(Resource, Default)]
pub struct CombatClient {
    next_cast_id: u32,
    /// Predicted bolts by cast id (windowed).
    bolts: HashMap<u32, Entity>,
    /// Last denial, for the HUD.
    pub last_denied: Option<(Spell, String, f32)>,
    /// Casts sent / denied (logs).
    pub sent: u32,
    pub denied: u32,
}

/// A bolt we draw: ours (predicted from our press) or someone else's (on the remote timeline).
#[derive(Component)]
struct Bolt {
    proj: Projectile,
    /// Ours: real time we released it.
    local_start: Option<f32>,
    /// Spell feel G1/G7: a homing bolt's flight, integrated here as the server does
    /// (`shared::combat::BoltPath`) toward its target as we draw it.
    path: Option<BoltPath>,
}

impl Bolt {
    fn new(proj: Projectile, local_start: Option<f32>) -> Self {
        Bolt { path: BoltPath::for_projectile(&proj), proj, local_start }
    }
}

/// Replicated projectile already handled.
#[derive(Component)]
struct Seen;

fn local_player_id(q: &Query<&PlayerId, With<LocalPlayer>>) -> Option<u64> {
    q.single().ok().map(|p| p.0)
}

/// The entity driving a character's animation: the body's visual / avatar subtree
/// entity carrying `AnimSet` (M4 moves it onto an avatar rig child).
fn anim_target(root: Entity, children: &Query<&Children>, sets: &Query<(), With<AnimSet>>) -> Option<Entity> {
    std::iter::once(root).chain(children.iter_descendants(root)).find(|e| sets.contains(*e))
}

// ---------------------------------------------------------------------------
// Casting
// ---------------------------------------------------------------------------

/// Windowed controls while the cursor is grabbed: left click = Basic Cast, 1–9 = the M6 set
/// plus Arresto Momentum / Glacius, Shift+1–6 = roadmap item 7's rest (Descendo, Diffindo,
/// Bombarda, Flipendo, Petrificus Totalus, Disillusionment). (Ancient Magic is cut for release.)
/// (Q = Protego and Left Alt = dodge are input bits, see camera.rs.)
fn cast_input(
    source: Res<InputSource>,
    mouse: Res<ButtonInput<MouseButton>>,
    keys: Res<ButtonInput<KeyCode>>,
    cursor: Single<&bevy::window::CursorOptions, With<bevy::window::PrimaryWindow>>,
    cam: Query<&GlobalTransform, With<OrbitCam>>,
    player: Query<Entity, With<LocalPlayer>>,
    render_tick: Res<RenderTick>,
    spatial: SpatialQuery,
    remotes: Query<(&RemoteView, &CombatState, Option<&shared::enemy::Creature>, Option<&shared::enemy::CreatureState>), Without<shared::net::Npc>>,
    mut out: MessageWriter<CastIntent>,
    mut was_grabbed: Local<bool>,
    school_keys: Option<Res<crate::school::SchoolKeys>>,
    (time, targets, mut lock, loadout, mut set_out, me_state, gamepads, duel): (
        Res<Time<Real>>,
        super::lockon::TargetQuery,
        ResMut<super::lockon::LockOn>,
        Res<ClientLoadout>,
        MessageWriter<LoadoutIntent>,
        Query<&CombatState, With<LocalPlayer>>,
        Query<&bevy::input::gamepad::Gamepad>,
        Res<super::lockon::DuelView>,
    ),
) {
    let grabbed = cursor.grab_mode != bevy::window::CursorGrabMode::None;
    // The click that grabs the cursor is not a cast.
    let fresh = grabbed && !*was_grabbed;
    *was_grabbed = grabbed;
    if *source != InputSource::Live || !grabbed || fresh {
        return;
    }
    // HL PC: the four slots on 1-4; spell sets on F1-F4 in HL, here Shift+1-4 (F1 is the voice
    // panel) and the d-pad as on a controller.
    // F02: the slot keys are remappable (`crate::bindings`).
    let slot_keys: [KeyCode; LOADOUT_SLOTS] = {
        use crate::bindings::{Act, key};
        [key(Act::Spell1), key(Act::Spell2), key(Act::Spell3), key(Act::Spell4)]
    };
    const DPAD: [bevy::input::gamepad::GamepadButton; LOADOUT_SETS] = {
        use bevy::input::gamepad::GamepadButton::*;
        [DPadUp, DPadRight, DPadDown, DPadLeft]
    };
    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    let switch = if shift { slot_keys.iter().position(|k| keys.just_pressed(*k)) } else { None }
        .or_else(|| gamepads.iter().find_map(|g| DPAD.iter().position(|b| g.just_pressed(*b))));
    if let Some(set) = switch
        && set as u8 != loadout.active
    {
        info!("combat: spell set {}", set + 1);
        set_out.write(LoadoutIntent(SetLoadout { sets: loadout.sets, active: set as u8 }));
        return;
    }
    // School life: keys 1-4 answer the lesson's quiz / brew while its panel has them.
    let school = school_keys.is_some_and(|k| k.0) && !shift;
    let tick = render_tick.0.max(0.0) as u32;
    // Basic Cast while Protego is up (or just after a block) is HL's Stupefy counter.
    let counter = me_state.single().is_ok_and(|st| st.counter_open(tick)) && keys.pressed(crate::bindings::key(crate::bindings::Act::Protego));
    // HL: disillusioned, the Protego key casts Petrificus Totalus (the stealth takedown); the
    // server decides whether it is a takedown (an unaware enemy in reach) or a plain bind.
    // `OPENHL_TAKEDOWN_ON_PROTEGO=0` keeps Protego on that key.
    let takedown_key = std::env::var("OPENHL_TAKEDOWN_ON_PROTEGO").map_or(true, |v| v != "0")
        && keys.just_pressed(crate::bindings::key(crate::bindings::Act::Protego))
        && me_state.single().is_ok_and(|st| st.stealthed(tick));
    let spell = if takedown_key {
        Some(Spell::Petrificus)
    } else if mouse.just_pressed(MouseButton::Left) {
        Some(if counter { Spell::Stupefy } else { Spell::BasicCast })
    } else if shift || school {
        None
    } else {
        // A slotted utility spell (Lumos, Reparo, Wingardium Leviosa, Evanesco, Conjuration) is cast
        // by `crate::utility` through `UtilityCast`, not here.
        slot_keys.iter().position(|k| keys.just_pressed(*k)).and_then(|i| loadout.active_set()[i]).filter(|s| s.utility().is_none())
    };
    let Some(spell) = spell else { return };
    let (Ok(cam), Ok(me)) = (cam.single(), player.single()) else { return };
    let now = time.elapsed_secs();
    // Aim: the lock (hard or soft) first, then what's under the crosshair, then HL's
    // auto-target (which becomes the soft lock).
    let cands = super::lockon::candidates(&targets, tick, &duel);
    let locked = lock.point.filter(|_| lock.active(now));
    // Spell feel G7: whoever the aim went to is the bolt's homing target.
    let mut target = None;
    let aim = match locked {
        Some(p) => {
            lock.soft_until = now + super::lockon::SOFT_LOCK_SECS;
            target = lock.id;
            p
        }
        None => {
            let (cross, on_body) = crosshair_target(cam, me, tick, &spatial, &remotes);
            if on_body {
                if let Some(c) = cands.iter().find(|c| c.2.distance(cross) < 0.05) {
                    super::lockon::soft_lock(&mut lock, *c, now);
                    target = Some(c.1);
                }
                cross
            } else if let Some(c) = super::lockon::auto_target(cam, me, &cands, &spatial) {
                super::lockon::soft_lock(&mut lock, c, now);
                target = Some(c.1);
                c.2
            } else {
                cross
            }
        }
    };
    out.write(CastIntent { spell, aim: Some(aim), target });
}

/// What the screen centre points at: a remote player or (M4b) an enemy near the ray
/// (chest), the world, or a point 40 m out. Wildlife and NPCs are never aimed at, and
/// (roadmap item 7) neither is a player currently under Disillusionment / the Invisibility
/// potion — [`CombatState::stealthed`] — so soft-aim can't snap to someone stealthed.
fn crosshair_target(
    cam: &GlobalTransform,
    me: Entity,
    tick: u32,
    spatial: &SpatialQuery,
    remotes: &Query<(&RemoteView, &CombatState, Option<&shared::enemy::Creature>, Option<&shared::enemy::CreatureState>), Without<shared::net::Npc>>,
) -> (Vec3, bool) {
    let (origin, dir) = (cam.translation(), cam.forward());
    let world = spatial
        .cast_ray(origin, dir, 60.0, true, &SpatialQueryFilter::from_excluded_entities([me]).with_mask(avian3d::prelude::LayerMask(!crate::net::creature_proxy::PROXY_LAYER) & crate::world::colliders::WITHOUT_BLOCKERS))
        .map_or(60.0, |h| h.distance);
    let mut best = (world, origin + *dir * world.min(40.0));
    let mut on_body = false;
    for (v, st, c, cs) in remotes {
        // Lying in wait (a buried inferius / hidden dugbog): no soft aim onto it until revealed.
        if c.is_some_and(|c| !c.hostile) || st.stealthed(tick) || shared::enemy::lurking(cs) {
            continue;
        }
        let chest = v.pos + Vec3::Y * c.map_or(0.35, |c| shared::enemy::aim_height(&c.kind));
        let t = (chest - origin).dot(*dir);
        if t <= 0.5 || t > best.0 {
            continue;
        }
        // Generous: within 0.9 m of the ray counts as aiming at them.
        if (origin + *dir * t).distance(chest) < 0.9 {
            best = (t, chest);
            on_body = true;
        }
    }
    (best.1, on_body)
}

/// Why the live movement mode forbids casting (the server's gate in `server::combat`, worded the
/// same): only a current broom / mount / swim mode blocks, `Ground` (incl. the dismount clip) never.
fn mode_cast_block(mode: shared::flight::MoveMode) -> Option<&'static str> {
    use shared::flight::MoveMode::*;
    match mode {
        Ground => None,
        Swim => Some("not while swimming"),
        Mantle => Some("not while climbing"),
        Broom | MountGround | MountFly => Some("not while riding"),
    }
}

/// The cast direction: from where the bolt leaves the wand (`fire_origin`: the body kept moving
/// through the `FireWand` wind-up) to the aim point. The press-time wand line (RC57) is parallel
/// to it, offset by the caster's own motion: a caster strafing at a jog put every bolt ~1 m
/// beside what the crosshair was on (pvpbots pass). `OPENHL_AIM_FROM_FIRE_ORIGIN=0`: the press
/// line. An aim point at or behind the moved wand keeps the press line.
pub(crate) fn aim_from_fire_origin(aim: Vec3, press_dir: Vec3, pos: Vec3, vel: Vec3, delay: f32) -> Vec3 {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| shared::social::env_on("OPENHL_AIM_FROM_FIRE_ORIGIN")) {
        return press_dir;
    }
    let to = aim - fire_origin(pos, vel, press_dir, delay);
    if to.dot(press_dir) < 0.5 {
        return press_dir;
    }
    to.normalize_or(press_dir)
}

/// Intent → checks → `CastSpell` + our prediction (animation, bolt).
fn send_casts(
    mut commands: Commands,
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    render_tick: Res<RenderTick>,
    mut intents: MessageReader<CastIntent>,
    mut cc: ResMut<CombatClient>,
    mut client: Query<&mut MessageSender<CastSpell>, (With<NetClient>, With<Connected>)>,
    player: Query<(Entity, &Position, &Rotation, &Vitals, &CombatState, &Cooldowns, Option<&shared::flight::Flight>, &LinearVelocity), (With<LocalPlayer>, With<Character>)>,
    visuals: Query<Entity, With<PlayerVisual>>,
    children: Query<&Children>,
    sets: Query<(), With<AnimSet>>,
    mut overlays: Query<&mut AnimOverlay>,
    mut fx: Option<ResMut<spellfx::SpellAssets>>,
    mut materials: Option<ResMut<Assets<StandardMaterial>>>,
    mut aim_hold: ResMut<crate::camera::AimHold>,
    (lib, loadout, mut combo, mut feel, mut local_fires, names, my_id, mut sfx): (
        Option<Res<crate::spellvfx::Library>>,
        Res<ClientLoadout>,
        ResMut<ClientCombo>,
        MessageWriter<CombatFeelEvent>,
        ResMut<LocalFires>,
        Query<&Name>,
        Query<&PlayerId, With<LocalPlayer>>,
        MessageWriter<crate::sfx::SfxEvent>,
    ),
) {
    let tick = timeline.tick().0;
    let hl = lib.as_deref().filter(|l| l.ready());
    for intent in intents.read() {
        let (Ok(mut tx), Ok((me, pos, rot, vit, st, cd, flight, vel))) = (client.single_mut(), player.single()) else { continue };
        let def = intent.spell.def();
        let counter = intent.spell == Spell::Stupefy && st.counter_open(tick);
        // A stealth Petrificus (HL's takedown on the Protego key) needs no slot; the server decides
        // whether it is a takedown.
        let stealth_petrificus = intent.spell == Spell::Petrificus && st.stealthed(tick);
        // HL's Disillusionment toggle: cast while it is on, it drops (the server's rule): free, no
        // cooldown, no cast stages (its end trail plays on the stealth's end, `body_state`).
        let toggle_off = intent.spell == Spell::Disillusionment && shared::combat::disillusion_toggle() && st.stealthed(tick);
        let price = ancient_cost(intent.spell);
        let why = if let Some(r) = flight.and_then(|f| mode_cast_block(f.mode)) {
            Some(r)
        } else if !st.can_cast(tick) {
            Some("can't cast now")
        } else if !counter && !stealth_petrificus && !loadout.allows(intent.spell) {
            Some("not in your spell sets")
        } else if !toggle_off && if counter { cd.global_ready > tick } else { !cd.ready(intent.spell, tick) } {
            Some("not ready")
        } else if price > 0.0 && vit.ancient < price && !std::env::var("OPENHL_DEV_ANCIENT_FULL").is_ok_and(|v| v == "1") {
            Some("ancient magic not ready")
        } else if price <= 0.0 && !counter && !toggle_off && vit.mana < mana_cost(intent.spell) {
            Some("not enough mana")
        } else {
            None
        };
        if let Some(why) = why {
            cc.last_denied = Some((intent.spell, why.into(), time.elapsed_secs()));
            // Verification trail (`OPENHL_SPELL_TRACE=1`, bots / capture runs).
            static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            if *TRACE.get_or_init(|| std::env::var("OPENHL_SPELL_TRACE").is_ok_and(|v| v == "1")) {
                info!("spelltrace: {} not cast: {why} (mana {:.0}, cost {:.0}, ready in {:.1} s)", def.name, vit.mana, mana_cost(intent.spell), cd.spell_ready[intent.spell.index()].saturating_sub(tick) as f32 / TICK_HZ as f32);
            }
            continue;
        }
        // Turn to the aim point (the body follows via `PlayerInput::aim`), then
        // leave from that wand tip exactly as the server will (`cast_origin`).
        let aim = intent.aim.unwrap_or(pos.0 + rot.0 * Vec3::NEG_Z * 30.0);
        let first = cast_origin(pos.0, aim - pos.0);
        let press_dir = (aim - first).normalize_or(rot.0 * Vec3::NEG_Z);
        // HL's `FireWand`: the server fires this long after the press; our animation starts
        // now and our predicted bolt / cone at the same moment the server's does.
        let step_now = if intent.spell == Spell::BasicCast { advance_combo(combo.step, combo.until, tick).0 } else { 0 };
        let delay = fire_delay(intent.spell, step_now);
        let dir = aim_from_fire_origin(aim, press_dir, pos.0, vel.0, delay);
        let fire_at = time.elapsed_secs() + delay;
        let origin = fire_origin(pos.0, vel.0, dir, delay);
        aim_hold.0 = time.elapsed_secs() + AIM_HOLD_SECS.max(delay + 0.3);
        cc.next_cast_id = cc.next_cast_id.wrapping_add(1);
        let cast_id = cc.next_cast_id;
        let target = intent.target.unwrap_or(0);
        tx.send::<CombatChannel>(CastSpell { spell: intent.spell, cast_id, aim_dir: dir, view_tick: render_tick.0.max(0.0) as u32, target });
        cc.sent += 1;
        debug!("combat: cast {} #{cast_id}", def.name);
        if toggle_off {
            info!("combat: Disillusionment off");
            continue;
        }
        // Multiplayer parity: this cast's seed as every client names it (our id, the cast id).
        let seed = my_id.single().ok().map(|p| crate::spellvfx::event_seed(p.0, cast_id, 0));
        let _scope = crate::spellvfx::scope(seed, 0.0, Some(tick as f32));
        if crate::spellvfx::stage_log_enabled() {
            info!("stagelog: event Cast(own) spell={} cast={cast_id} tick={tick} fire_s={delay:.3} unix_ms={}", def.name, std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis()));
        }
        // Prediction: the cast animation now, the bolt from our wand now.
        // HL's own cast animation for this spell (spellvfx::cast_overlay).
        let body = visuals.iter().find(|v| children.iter_descendants(me).any(|d| d == *v));
        let overlay = if intent.spell == Spell::BasicCast {
            let (step, next, until) = advance_combo(combo.step, combo.until, tick);
            *combo = ClientCombo { step: next, until };
            if step >= COMBO_FINISHER_STEP {
                feel.write(CombatFeelEvent { kind: FxKind::Cast, spell: Spell::BasicCast, pos: origin, amount: FINISHER_DAMAGE_MUL.get(), ours: true });
            }
            combo_overlay(step)
        } else if counter {
            feel.write(CombatFeelEvent { kind: FxKind::Cast, spell: Spell::Stupefy, pos: origin, amount: 0.0, ours: true });
            // HL `ABL_WandCast_ProtegoRetaliation`.
            "cast_counter|cast_heavy"
        } else {
            crate::spellvfx::cast_overlay(intent.spell)
        };
        if let Some(t) = body.and_then(|v| anim_target(v, &children, &sets)) {
            let play = Some(overlay.to_owned());
            match overlays.get_mut(t) {
                Ok(mut o) => o.play = play,
                Err(_) => {
                    commands.entity(t).insert(AnimOverlay { play, hold: None });
                }
            }
        }
        // HL attaches its wand-tip / muzzle / flame bundles to the caster (`bAttached`): ours
        // ride our wand (`net::wand`, under the rig's SKT_RightHand).
        let anchor = Some(crate::spellvfx::wand_anchor(me, &children, &names));
        if let Some(lib) = hl {
            // HL's own effects (docs/design/spell-vfx.md): wand prep now, the muzzle flash at
            // `FireWand` (`fire_local`), the projectile system riding an invisible bolt that
            // `move_bolts` shows and flies from then.
            use crate::spellvfx::{Stage, play_anchored};
            play_anchored(&mut commands, lib, Some(intent.spell), Stage::PrepMuzzle, origin, dir, anchor, predict_sfx_enabled().then_some(&mut sfx), true);
            local_fires.0.push(LocalFire { at: fire_at, cast_id, spell: intent.spell, origin, dir, cone: false, anchor, seed });
            match def.delivery {
                Delivery::Projectile { .. } => {
                    let proj = Projectile { spell: intent.spell, caster: 0, cast_id, origin, dir, spawn_tick: 0, rewind: 0, flags: 0, target };
                    let rot = Quat::from_rotation_arc(Vec3::NEG_Z, dir.normalize_or(Vec3::NEG_Z));
                    // HL spawns the munition (and its Niagara component) at `FireWand`, not at the
                    // press: the projectile system starts when the bolt does (`move_bolts`, as for
                    // remote bolts). Started at the press, it sat at the wand for the 0.3-0.4 s wind-up
                    // and its ribbons piled up there, then left as a thin bar opening into a wedge
                    // (render-127 Expelliarmus).
                    let e = commands.spawn((Name::new(format!("{} bolt", intent.spell.name())), Transform::from_translation(origin).with_rotation(rot), Visibility::Hidden, Bolt::new(proj, Some(fire_at)), PendingHlProjectile)).id();
                    cc.bolts.insert(cast_id, e);
                    // A long-warmup projectile system (Petrificus) warms through the wind-up.
                    let _scope = crate::spellvfx::scope(seed, 0.0, None);
                    crate::spellvfx::prewarm(lib, intent.spell, Stage::Projectile, origin, dir, e);
                }
                // (The cone's FireWand entry above already plays its muzzle; this one its blast.)
                Delivery::Cone { .. } => local_fires.0.push(LocalFire { at: fire_at, cast_id, spell: intent.spell, origin, dir, cone: true, anchor, seed }),
                Delivery::SelfBuff => {}
            }
        } else if let (Some(fx), Some(materials)) = (fx.as_deref_mut(), materials.as_deref_mut()) {
            match def.delivery {
                Delivery::Projectile { .. } => {
                    let e = spellfx::spawn_projectile_visual(&mut commands, fx, materials, intent.spell, origin, dir);
                    let proj = Projectile { spell: intent.spell, caster: 0, cast_id, origin, dir, spawn_tick: 0, rewind: 0, flags: 0, target };
                    commands.entity(e).insert((Bolt::new(proj, Some(fire_at)), Visibility::Hidden));
                    cc.bolts.insert(cast_id, e);
                }
                Delivery::Cone { .. } => local_fires.0.push(LocalFire { at: fire_at, cast_id, spell: intent.spell, origin, dir, cone: true, anchor, seed }),
                // Disillusionment: no visible trace besides the cast animation already played.
                Delivery::SelfBuff => {}
            }
        }
    }
}

fn receive_results(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut cc: ResMut<CombatClient>,
    mut client: Query<&mut MessageReceiver<CastResult>, With<NetClient>>,
) {
    let Ok(mut rx) = client.single_mut() else { return };
    for r in rx.receive() {
        if r.ok {
            continue;
        }
        cc.denied += 1;
        info!("combat: server refused cast #{}: {}", r.cast_id, r.reason);
        cc.last_denied = Some((Spell::BasicCast, r.reason.clone(), time.elapsed_secs()));
        if let Some(e) = cc.bolts.remove(&r.cast_id) {
            commands.entity(e).try_despawn();
        }
    }
}

// ---------------------------------------------------------------------------
// Other players' spells
// ---------------------------------------------------------------------------

/// Replicated projectiles: ours are already drawn (predicted); others' get a bolt
/// on the remote timeline, and their caster the cast animation.
fn track_projectiles(
    mut commands: Commands,
    me: Query<&PlayerId, With<LocalPlayer>>,
    new: Query<(Entity, &Projectile), Without<Seen>>,
    mut fx: ResMut<spellfx::SpellAssets>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    lib: Option<Res<crate::spellvfx::Library>>,
) {
    let mine = local_player_id(&me);
    let hl = lib.as_deref().is_some_and(|l| l.ready());
    for (e, p) in &new {
        commands.entity(e).insert(Seen);
        if Some(p.caster) == mine {
            continue;
        }
        if hl {
            // HL's projectile system starts with the bolt on the remote timeline (move_bolts).
            let rot = Quat::from_rotation_arc(Vec3::NEG_Z, p.dir.normalize_or(Vec3::NEG_Z));
            let b = commands.spawn((Name::new(format!("{} bolt", p.spell.name())), Transform::from_translation(p.origin).with_rotation(rot), Visibility::Hidden, Bolt::new(*p, None), PendingHlProjectile)).id();
            // Warmed while the bolt waits for the render timeline (Petrificus' long warmup).
            if let Some(l) = lib.as_deref() {
                let _scope = crate::spellvfx::scope(Some(crate::spellvfx::event_seed(p.caster, p.cast_id, 0)), 0.0, None);
                crate::spellvfx::prewarm(l, p.spell, crate::spellvfx::Stage::Projectile, p.origin, p.dir, b);
            }
            continue;
        }
        let v = spellfx::spawn_projectile_visual(&mut commands, &mut fx, &mut materials, p.spell, p.origin, p.dir);
        commands.entity(v).insert((Bolt::new(*p, None), Visibility::Hidden));
    }
}

/// A remote bolt whose HL projectile system starts when the bolt does.
#[derive(Component)]
struct PendingHlProjectile;

/// Server events waiting for the render timeline (also read by `gathering::turrets` for the
/// thrown plants' bites).
#[derive(Resource, Default)]
pub(crate) struct FxQueue(pub(crate) Vec<SpellFx>);

fn receive_fx(mut queue: ResMut<FxQueue>, mut client: Query<&mut MessageReceiver<SpellFx>, With<NetClient>>) {
    let Ok(mut rx) = client.single_mut() else { return };
    queue.0.extend(rx.receive());
}

fn drain_fx(mut client: Query<&mut MessageReceiver<SpellFx>, With<NetClient>>) {
    for mut rx in &mut client {
        rx.receive().for_each(drop);
    }
}

/// AU01: what a queued voice cue is, for its rate limit: a hurt line (0.8 s guard), an
/// effort / yelp (2 s, apart from hurt), or the knock-out cry (always plays).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cue {
    Hurt,
    Other,
    Down,
}

/// Plays queued events: ours (we cast it or it hit us) at once, others' when the
/// remote timeline reaches them.
fn play_fx(
    mut commands: Commands,
    render_tick: Res<RenderTick>,
    mut queue: ResMut<FxQueue>,
    mut cc: ResMut<CombatClient>,
    me: Query<(Entity, &PlayerId), With<LocalPlayer>>,
    remotes: Query<(Entity, &PlayerId), With<RemoteView>>,
    avatars: Query<(Entity, &super::avatar::RemoteAvatar)>,
    bolts: Query<(Entity, &Bolt)>,
    children: Query<&Children>,
    sets: Query<(), With<AnimSet>>,
    mut overlays: Query<&mut AnimOverlay>,
    mut fx: ResMut<spellfx::SpellAssets>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut sfx: MessageWriter<crate::sfx::SfxEvent>,
    (lib, protego_fx, mut impacts, mut local_fires, mut feel_out, classes, props, mut status_fx, mut prop_hits): (
        Option<Res<crate::spellvfx::Library>>,
        Query<(Entity, &crate::spellvfx::ProtegoOf)>,
        MessageWriter<crate::worldfx::wobble::WorldImpact>,
        ResMut<LocalFires>,
        MessageWriter<crate::spellvfx::feel::HitFeel>,
        // HL's per-class stage filters (the victim's kind), props a bolt struck, on-hit AffectTarget.
        Query<&super::status::HitClass>,
        Query<(Entity, &crate::worldfx::ReactBounds)>,
        MessageWriter<crate::spellvfx::SpellStatusFx>,
        MessageWriter<crate::worldfx::PropSpellHit>,
    ),
    (mut feel, mut remote_cones, creatures, xforms, mut pain_at, looks, local_look, shields, names, npc_q, mut predicted): (
        MessageWriter<CombatFeelEvent>,
        ResMut<RemoteCones>,
        Query<&shared::enemy::Creature>,
        Query<&GlobalTransform>,
        Local<std::collections::HashMap<u64, f32>>,
        Query<(&shared::appearance::Appearance, Has<shared::net::Npc>)>,
        Option<Res<crate::appearance::LocalAppearance>>,
        Query<(&PlayerId, &CombatState), With<RemoteView>>,
        Query<&Name>,
        // Spell gameplay: friendly NPCs a bolt struck (`shared::combat::npc_fx_id`).
        Query<&shared::net::Npc>,
        // Hits this client already showed landing (`predict_hits`).
        ResMut<PredictedHits>,
    ),
) {
    let hl = lib.as_deref().filter(|l| l.ready());
    let mine = me.single().ok();
    let rt = render_tick.0;
    let mut keep = vec![];
    for ev in queue.0.drain(..) {
        let ours = mine.is_some_and(|(_, id)| ev.caster == id.0 || ev.target == Some(id.0));
        if !ours && (ev.tick as f32) > rt {
            keep.push(ev);
            continue;
        }
        // Whose body is it? Ours (the local body) or a remote avatar.
        let body_of = |id: u64| -> Option<Entity> {
            if let Some((e, pid)) = mine
                && pid.0 == id
            {
                return Some(e);
            }
            if shared::combat::is_npc_fx_id(id) {
                return avatars.iter().find(|(_, a)| npc_q.get(a.data).is_ok_and(|n| shared::combat::npc_fx_id(&n.character) == id)).map(|(e, _)| e);
            }
            let data = remotes.iter().find(|(_, p)| p.0 == id)?.0;
            avatars.iter().find(|(_, a)| a.data == data).map(|(e, _)| e)
        };
        // G02: the coloured shield (HL `DefenseLevel`) of whoever this event targets; 0 = none.
        let shield_of = |id: u64| -> u8 { shields.iter().find(|(p, _)| p.0 == id).map_or(0, |(_, st)| st.shield) };
        // Who gets a voice cue after the match (AU01): (body id, dialogue line, hurt: a beast's
        // own pain event may stand in, and the 0.8 s pain guard applies).
        let mut pain: Option<(u64, &'static str, Cue)> = None;
        // Overlay requests (body id, overlay), applied after the match.
        let mut want: Vec<(u64, &'static str)> = Vec::new();
        let is_mine = mine.is_some_and(|(_, id)| ev.caster == id.0);
        // Multiplayer parity: every client plays this event's stages from the same seed (the
        // caster, the cast id, what happened), and an event that reached the render timeline late
        // starts as far in as it is late.
        let what = if ev.kind == FxKind::Cast { 0 } else { (ev.kind as u64 + 1) ^ ev.target.unwrap_or(0).rotate_left(8) };
        let late = if ours { 0.0 } else { (rt - ev.tick as f32).max(0.0) / TICK_HZ as f32 };
        let _scope = crate::spellvfx::scope(Some(crate::spellvfx::event_seed(ev.caster, ev.cast_id, what)), late, Some(if ours { ev.tick as f32 } else { rt }));
        if crate::spellvfx::stage_log_enabled() && matches!(ev.kind, FxKind::Cast | FxKind::Hit | FxKind::Impact | FxKind::Blocked | FxKind::PerfectBlock | FxKind::Fizzle) {
            info!("stagelog: event {:?} spell={} caster={} cast={} ev_tick={} rt={rt:.1} mine={is_mine} ours={ours} amount={:.3} unix_ms={}", ev.kind, ev.spell.name(), ev.caster, ev.cast_id, ev.tick, ev.amount, std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis()));
        }
        // Spell-reactive clutter near the hit wobbles (HL `PhysicalResponseComponent`): at the
        // impact, a blast's radius around it, or along a cone spell's reach.
        match ev.kind {
            FxKind::Hit | FxKind::Impact | FxKind::Fizzle => {
                let radius = shared::worldfx::element(ev.spell).radius;
                impacts.write(crate::worldfx::wobble::WorldImpact { pos: ev.pos, dir: ev.dir, radius, tick: ev.tick });
            }
            FxKind::Cast if matches!(ev.spell.def().delivery, Delivery::Cone { .. }) => {
                let reach = ev.spell.def().range.min(6.0);
                for k in [0.35, 0.7] {
                    impacts.write(crate::worldfx::wobble::WorldImpact { pos: ev.pos + ev.dir * reach * k, dir: ev.dir, radius: reach * 0.3, tick: ev.tick });
                }
            }
            _ => {}
        }
        match ev.kind {
            FxKind::Cast => {
                if !is_mine {
                    want.push((ev.caster, crate::spellvfx::cast_overlay(ev.spell)));
                }
                // HL's spell-cast effort in the caster's voice (not on every Basic Cast).
                if ev.spell != Spell::BasicCast {
                    pain = Some((ev.caster, crate::spellvfx::CAST_EFFORT_LINE, Cue::Other));
                }
                // The caster's wand: HL's attached wand-tip / muzzle / flame bundles ride it.
                let anchor = body_of(ev.caster).map(|b| crate::spellvfx::wand_anchor(b, &children, &names));
                let cone = matches!(ev.spell.def().delivery, Delivery::Cone { .. });
                // At its `FireWand` on the remote timeline (`SpellFx::amount` = the fire delay on a Cast).
                let fire = |cone: bool| RemoteFire { at: ev.tick as f32 + ev.amount * TICK_HZ as f32, spell: ev.spell, origin: ev.pos, dir: ev.dir, caster: ev.caster, cast_id: ev.cast_id, anchor, cone };
                if let Some(lib) = hl {
                    use crate::spellvfx::{Stage, play_anchored};
                    if is_mine && predict_sfx_enabled() {
                        // Ours: every stage, sound included, was predicted at its moment
                        // (`send_casts` / `fire_local`).
                    } else if is_mine || !remote_firewand_enabled() {
                        // The old rule: the three cast stages at the press (ours: sound only).
                        let mut sound = false;
                        for st in [Stage::PrepMuzzle, Stage::Muzzle, Stage::ProjectileFired] {
                            sound |= play_anchored(&mut commands, lib, Some(ev.spell), st, ev.pos, ev.dir, anchor, Some(&mut sfx), !is_mine).sound;
                        }
                        if !sound {
                            sfx.write(crate::sfx::SfxEvent::at(crate::sfx::rules::spell_bank(ev.spell), crate::sfx::SfxTarget::FirstEvent, ev.pos).with_gain(-6.0));
                        }
                    } else {
                        // Another player's: HL's prep at the press (with the caster's cast clip), the
                        // muzzle and fired beam at its `FireWand` (`fire_local`), as the caster sees them.
                        let played = play_anchored(&mut commands, lib, Some(ev.spell), Stage::PrepMuzzle, ev.pos, ev.dir, anchor, Some(&mut sfx), true);
                        if !played.sound && matches!(ev.spell.def().delivery, Delivery::SelfBuff) {
                            sfx.write(crate::sfx::SfxEvent::at(crate::sfx::rules::spell_bank(ev.spell), crate::sfx::SfxTarget::FirstEvent, ev.pos).with_gain(-6.0));
                        }
                        remote_cones.0.push(fire(false));
                    }
                    if !is_mine && cone {
                        remote_cones.0.push(fire(true));
                    }
                } else {
                    sfx.write(crate::sfx::SfxEvent::at(crate::sfx::rules::spell_bank(ev.spell), crate::sfx::SfxTarget::FirstEvent, ev.pos).with_gain(-6.0));
                    if !is_mine && cone {
                        remote_cones.0.push(fire(true));
                    }
                }
            }
            FxKind::Hit | FxKind::Blocked | FxKind::PerfectBlock | FxKind::Impact | FxKind::Fizzle => {
                // G03: an interrupted cast (a Fizzle at the wand, before `FireWand`) cancels its
                // pending cone / muzzle: ours by cast id, others' by (caster, cast id).
                if ev.kind == FxKind::Fizzle {
                    if is_mine {
                        local_fires.0.retain(|f| f.cast_id != ev.cast_id);
                    } else {
                        remote_cones.0.retain(|c| (c.caster, c.cast_id) != (ev.caster, ev.cast_id));
                    }
                }
                use crate::spellvfx::{Stage, play};
                // The verdict on a hit this client drew landing already (`predict_hits`): a hit on
                // that body skips the impact and one-shot reaction shown then; anything else ends it.
                let shown = predicted.verdict(ev.caster, ev.cast_id, (ev.kind == FxKind::Hit).then_some(ev.target).flatten());
                if ev.kind == FxKind::PerfectBlock {
                    feel.write(CombatFeelEvent { kind: ev.kind, spell: ev.spell, pos: ev.pos, amount: 0.0, ours });
                    if let Some(t) = ev.target {
                        // HL's parry (`ABL_ProtegoParry_Heavy` → `Hu_Cmbt_Protego_Parry_Fwd_Heavy`).
                        want.push((t, "protego_parry|hit"));
                    }
                }
                // A bolt a perfect Protego turned back plays its deflected stage (HL `HitDeflectedFX2`).
                let stage = match ev.kind {
                    FxKind::Hit => Stage::HitActor,
                    FxKind::PerfectBlock if hl_stage_fixes() => Stage::HitDeflected,
                    FxKind::Blocked | FxKind::PerfectBlock => Stage::HitBlocked,
                    FxKind::Impact => Stage::HitTerrain,
                    _ => Stage::FizzleOut,
                };
                // A bolt that struck a reactive prop hit an actor in HL (`HitActorFX2` on the object:
                // Accio's `AccioTarget`, Levioso's impact at its bottom, Descendo's `OnActor`), not terrain.
                let prop = (ev.kind == FxKind::Impact && prop_hits_enabled()).then(|| prop_at(&props, ev.pos)).flatten();
                // The scorch HL's spell tool leaves where a bolt hits terrain (`spellvfx::scorch`).
                if ev.kind == FxKind::Impact && hl.is_some() && prop.is_none() {
                    // Projected into the surface along its normal (HL's decal: `Hit.Normal`), not
                    // along the bolt: an oblique hit skewed and stretched the scorch along the wall
                    // (coordinator check 2026-10-20). Without a normal: along the bolt, as before.
                    let into = -impact_facing(ev.dir, fx_normal(&ev));
                    commands.spawn(crate::spellvfx::scorch::ScorchRequest { spell: ev.spell, pos: ev.pos, dir: into, waited: 0.0 });
                }
                // Impact effects face the hit normal (HL): the server's (protocol 002c), else the
                // reverse bolt direction ([`impact_facing`]).
                // On a character, spawn-on-body systems run on its skeleton (Glacius' ice, …), and
                // HL's class filters pick the victim's own variant.
                let facing = impact_facing(ev.dir, fx_normal(&ev));
                let victim = (ev.kind == FxKind::Hit).then(|| ev.target.and_then(body_of)).flatten();
                let ctx = victim.and_then(|v| classes.get(v).ok()).map(crate::spellvfx::TargetCtx::of);
                let played = hl
                    .filter(|_| !shown)
                    .map(|lib| match (victim, prop) {
                        (Some(v), _) => crate::spellvfx::play_on_body_ctx(&mut commands, lib, Some(ev.spell), stage, ev.pos, facing, v, ctx.clone(), Some(&mut sfx), true),
                        (None, Some((root, lo, hi))) => {
                            let centre = (lo + hi) * 0.5;
                            crate::spellvfx::play_on_object(&mut commands, lib, ev.spell, Stage::HitActor, centre, facing, root, crate::worldfx::object_body(lo, hi, centre), None, Some(&mut sfx))
                        }
                        (None, None) => play(&mut commands, lib, Some(ev.spell), stage, ev.pos, facing, None, Some(&mut sfx), true),
                    })
                    .unwrap_or_default();
                // The prop's lasting stage (Levioso's float aura, Accio's pull) and break blame.
                if let Some((root, ..)) = prop {
                    prop_hits.write(crate::worldfx::PropSpellHit { root, spell: ev.spell, pos: ev.pos });
                }
                // HL's `AffectTargetFX2` for spells no status shows (Depulso, Flipendo, Confringo,
                // Incendio on players): on the victim for the spell's effect time.
                if let Some(v) = victim.filter(|_| super::status::affect_on_hit(ev.spell)) {
                    status_fx.write(crate::spellvfx::SpellStatusFx { seed: Some(crate::spellvfx::event_seed(ev.caster, ev.cast_id, what ^ 0xAF)), elapsed: late, ..crate::spellvfx::SpellStatusFx::start(v, ev.spell, Some(crate::spellvfx::lifetime::status_secs(ev.spell))) });
                }
                // Accio's hold: HL's `ChargingMuzzleFX2` on the caster's wand while the target is reeled in.
                if (ev.kind == FxKind::Hit || prop.is_some())
                    && ev.spell == Spell::Accio
                    && hl_stage_fixes()
                    && let (Some(lib), Some(c)) = (hl, body_of(ev.caster))
                    && let Ok(ct) = xforms.get(c)
                {
                    let wand = crate::spellvfx::wand_anchor(c, &children, &names);
                    let tip = shared::combat::cast_origin(ct.translation(), ev.pos - ct.translation());
                    crate::spellvfx::play_anchored(&mut commands, lib, Some(Spell::Accio), Stage::ChargingMuzzle, tip, (ev.pos - tip).normalize_or(Vec3::NEG_Z), Some(wand), Some(&mut sfx), true);
                }
                // A stunning spell's freeze (Glacius): HL's `Frozen` ice on the body for the stun,
                // then `BreakoutFrozen` (spellvfx::end_freezes).
                // Now driven by the replicated Frozen status (`body_state` -> `SpellStatusFx`, HL's
                // per-victim length); `OPENHL_STATUS_ANIMS=0` keeps this start on the hit.
                if !super::status::status_anims_on()
                    && let (Some(lib), Some(v), shared::combat::Effect::Stun { secs }) = (hl, victim, ev.spell.def().effect)
                {
                    for e in crate::spellvfx::play_on_body_ctx(&mut commands, lib, Some(ev.spell), Stage::Frozen, ev.pos, facing, v, ctx.clone(), None, true).effects {
                        commands.entity(e).insert(crate::spellvfx::FreezeFor { spell: ev.spell, secs });
                    }
                }
                if matches!(ev.kind, FxKind::Blocked | FxKind::PerfectBlock) {
                    // The shield's own reaction: a coloured enemy shield's HL `_Impact` (G02),
                    // else HL Protego `NormalFX2`.
                    let coloured = ev.target.map_or(0, shield_of);
                    // The shield's sphere reactions belong on its owner, centred where its
                    // shield is (`body_state` plays the shield on the body origin); only the
                    // contact flash stays at the hit point (`spellvfx::play_shield_reaction`).
                    let owner = ev.target.and_then(body_of).and_then(|b| xforms.get(b).ok().map(|t| (b, t.translation())));
                    let (at, follow) = owner.map_or((ev.pos, None), |(b, c)| (c, Some(b)));
                    // A perfect block plays HL's Protego `PerfectFX2` (flash, avatar impact, reflect).
                    let reaction = if ev.kind == FxKind::PerfectBlock && hl_stage_fixes() { Stage::ProtegoPerfect } else { Stage::ProtegoNormal };
                    let shield = hl
                        .and_then(|lib| play_shield_moment(&mut commands, lib, coloured, ShieldMoment::Impact, at, facing, follow, reaction, &mut sfx))
                        .or_else(|| hl.map(|lib| crate::spellvfx::play_shield_reaction(&mut commands, lib, reaction, ev.pos, facing, owner, Some(&mut sfx))))
                        .unwrap_or_default();
                    if !shield.sound {
                        sfx.write(crate::sfx::SfxEvent::at(
                            crate::sfx::rules::PROTEGO_BANK,
                            crate::sfx::SfxTarget::Named { keyword: "protego", name: crate::sfx::rules::PROTEGO_DEFLECT },
                            ev.pos,
                        ));
                    }
                } else if !played.sound && !shown {
                    sfx.write(crate::sfx::SfxEvent::at(crate::sfx::rules::spell_bank(ev.spell), crate::sfx::SfxTarget::FirstEvent, ev.pos));
                }
                // Placeholder only without HL's library: where HL plays nothing (e.g. Incendio's
                // HitActor), nothing is drawn — the placeholder burst's 150 klm light was what
                // floodlit walls at night.
                if hl.is_none() {
                    spellfx::spawn_burst(&mut commands, &mut fx, &mut materials, ev.spell, ev.kind, ev.pos);
                }
                // End the bolt: ours by cast id, others' by (caster, cast id).
                if is_mine {
                    if let Some(e) = cc.bolts.remove(&ev.cast_id) {
                        commands.entity(e).try_despawn();
                    }
                } else if let Some((e, _)) = bolts.iter().find(|(_, b)| b.local_start.is_none() && b.proj.caster == ev.caster && b.proj.cast_id == ev.cast_id) {
                    commands.entity(e).try_despawn();
                }
                if ev.kind == FxKind::Hit
                    && let Some(t) = ev.target
                {
                    // Which side the bolt came from, in the victim's own frame (HL's directional
                    // `*_Rct_Hit_Fwd/Bwd/Lft/Rht` clips), and a creature's pain cry.
                    let side = body_of(t).and_then(|b| xforms.get(b).ok()).map(|gt| hit_side(gt.forward().as_vec3(), ev.dir));
                    // Spell gameplay: a friendly NPC flinches (HL `Hu_Rct_SpellFlinch_Stand_*`,
                    // `assets/animsets/npc.ron`), whatever the spell; no pain line.
                    if shared::combat::is_npc_fx_id(t) {
                        // Only an NPC with no station clip held (a one-shot over a held task clip,
                        // seated or eating, would end it).
                        let idle = npc_q.iter().find(|n| shared::combat::npc_fx_id(&n.character) == t).is_some_and(|n| n.task == shared::ambient::NpcTask::Idle);
                        const FLINCH: [&str; 4] = ["spell_flinch_fwd", "spell_flinch_bck", "spell_flinch_lft", "spell_flinch_rht"];
                        if idle {
                            want.push((t, FLINCH[side.unwrap_or(0).min(3) as usize]));
                        }
                    } else {
                        // Spell gameplay: a spell with a held reaction shows it from the state
                        // (`net::status`); and a hit on a floating / held body leaves its hold be (a
                        // one-shot over a hold would end it: juggling keeps the levitate loop).
                        let held_now = shields.iter().find(|(p, _)| p.0 == t).is_some_and(|(_, st)| super::status::status_hold(st, rt.max(0.0) as u32).is_some_and(|h| h.starts_with("status_")));
                        if !super::status::held_reaction(ev.spell) && !held_now && !shown {
                            want.push((t, crate::spellvfx::hit_overlay_dir(ev.spell, side)));
                        }
                        pain = Some((t, crate::spellvfx::react_line(ev.spell, ev.amount), Cue::Hurt));
                        // Spell feel G4: the caster's side of a landed Force spell (HL
                        // `ABL_SpellImpact_Accio` reels the target in, `ABL_SpellImpact_Descendo` slams).
                        if let Some(o) = caster_impact_overlay(ev.spell) {
                            want.push((ev.caster, o));
                        }
                    }
                }
                // Spell feel G5 / G6: shakes and hit-stop for whoever is in it.
                let feel_kind = match ev.kind {
                    FxKind::Hit => Some(crate::spellvfx::feel::FeelKind::Hit),
                    FxKind::Blocked => Some(crate::spellvfx::feel::FeelKind::Blocked),
                    FxKind::PerfectBlock => Some(crate::spellvfx::feel::FeelKind::PerfectBlock),
                    _ => None,
                };
                if let (Some(kind), Some(t)) = (feel_kind, ev.target.filter(|t| !shared::combat::is_npc_fx_id(*t))) {
                    let local_victim = mine.is_some_and(|(_, id)| id.0 == t);
                    feel_out.write(crate::spellvfx::feel::HitFeel { kind, spell: ev.spell, amount: ev.amount, victim: body_of(t), attacker: body_of(ev.caster), local_victim, local_attacker: is_mine });
                }
            }
            // M4b: a creature's melee strike landed (or was dodged / blocked: those come as
            // Blocked / nothing).
            // AU06: no homemade burst over HL's own contact (the strike's own anim/sound notifies);
            // the placeholder is only for a client without HL's library.
            FxKind::Melee => {
                if hl.is_none() {
                    spellfx::spawn_burst(&mut commands, &mut fx, &mut materials, Spell::Depulso, FxKind::Impact, ev.pos + Vec3::Y * 0.3);
                }
                if let Some(t) = ev.target {
                    want.push((t, "hit"));
                    pain = Some((t, crate::spellvfx::pain_grunt(ev.amount), Cue::Hurt));
                }
            }
            // Where the shield broke: a coloured enemy shield's HL `_Fail` in its colour (G02),
            // else HL's Protego `FailedFX2`; the shield effect itself ends.
            FxKind::ShieldBroken => {
                if let Some(lib) = hl {
                    let coloured = ev.target.map_or(0, shield_of);
                    let body = ev.target.and_then(body_of);
                    if play_shield_moment(&mut commands, lib, coloured, ShieldMoment::Fail, ev.pos, -ev.dir, body, crate::spellvfx::Stage::ProtegoFailed, &mut sfx).is_none() {
                        crate::spellvfx::play(&mut commands, lib, None, crate::spellvfx::Stage::ProtegoFailed, ev.pos, -ev.dir, None, Some(&mut sfx), true);
                    }
                }
                if let Some(body) = ev.target.and_then(body_of) {
                    for (e, of) in &protego_fx {
                        if of.0 == body {
                            commands.entity(e).try_insert(crate::spellvfx::StopEffect);
                        }
                    }
                }
            }
            // Combat feel: data for feedback (the authenticity pass draws it).
            FxKind::Combo | FxKind::PerfectDodge => {
                feel.write(CombatFeelEvent { kind: ev.kind, spell: ev.spell, pos: ev.pos, amount: ev.amount, ours });
                if ev.kind == FxKind::PerfectDodge
                    && let Some(t) = ev.target
                {
                    pain = Some((t, crate::spellvfx::DODGE_LINE, Cue::Other));
                    // Spell feel G6: our own perfect dodge slows our rig a moment.
                    let local_victim = mine.is_some_and(|(_, id)| id.0 == t);
                    feel_out.write(crate::spellvfx::feel::HitFeel { kind: crate::spellvfx::feel::FeelKind::PerfectDodge, spell: ev.spell, amount: 0.0, victim: body_of(t), attacker: body_of(ev.caster), local_victim, local_attacker: is_mine });
                }
            }
            FxKind::Takedown => {
                feel.write(CombatFeelEvent { kind: ev.kind, spell: ev.spell, pos: ev.pos, amount: ev.amount, ours });
                if !is_mine {
                    want.push((ev.caster, "cast_takedown|cast_heavy"));
                }
            }
            // AU01: HL's dying cry as a body goes down (the killing hit's grunt may still ring).
            FxKind::KnockedOut => {
                if let Some(t) = ev.target {
                    pain = Some((t, crate::spellvfx::KO_LINE, Cue::Down));
                }
            }
            FxKind::Respawned | FxKind::Defeated => {}
        }
        // AU01: a creature's pain cry / a humanoid's reaction line for a landed bolt or melee
        // strike, a perfect dodge's yelp, a spell's cast effort.
        if let Some((t, line, cue_kind)) = pain {
            let hurt = cue_kind != Cue::Other;
            let data = remotes.iter().find(|(_, p)| p.0 == t).map(|(d, _)| d);
            let creature = data.and_then(|d| creatures.get(d).ok());
            let is_me = mine.is_some_and(|(_, id)| id.0 == t);
            // Hurt lines and the rest (efforts, yelps) are rate-limited apart, so a cast never
            // mutes the grunt of a hit that follows it.
            let (key, guard) = match cue_kind {
                Cue::Hurt => (t, 0.8),
                Cue::Other => (t ^ (1 << 63), 2.0),
                Cue::Down => (t ^ (1 << 62), 0.0),
            };
            if rt as f32 - pain_at.get(&key).copied().unwrap_or(-1e9) > guard * TICK_HZ as f32 {
                // Beasts: their own pain events (and nothing else). Goblins, dark wizards, inferi
                // and players: HL's dialogue line in the speaker's emote bank.
                let beast = creature.and_then(|c| crate::spellvfx::creature_pain(&c.kind));
                let cue = if let Some((bank, kw, name)) = beast.filter(|_| hurt) {
                    Some((bank, crate::sfx::SfxTarget::Named { keyword: kw, name }))
                } else {
                    let voice = if let Some(c) = creature {
                        // The spell-cast effort is a player line: HL's enemy emote banks (dark
                        // wizards) don't carry it (polish-28: 11 `no line of dialogue event`).
                        crate::spellvfx::pain_voice(Some(&c.kind), false).filter(|_| line != crate::spellvfx::CAST_EFFORT_LINE)
                    } else if is_me {
                        // The creator's look, else our replicated one, else HL's default (male) voice:
                        // a player with no saved character has no `LocalAppearance` (polish-20 A2).
                        let female = local_look.as_ref().map(|l| l.0.voice).or_else(|| mine.and_then(|(e, _)| looks.get(e).ok()).map(|(a, _)| a.voice)) == Some(shared::appearance::VoiceGender::Female);
                        crate::spellvfx::pain_voice(None, female)
                    } else {
                        data.and_then(|d| looks.get(d).ok()).filter(|(_, npc)| !npc).and_then(|(a, _)| crate::spellvfx::pain_voice(None, a.voice == shared::appearance::VoiceGender::Female))
                    };
                    voice.filter(|_| beast.is_none()).map(|bank| (bank, crate::sfx::SfxTarget::Dialogue(line)))
                };
                if let Some((bank, target)) = cue {
                    if cue_kind == Cue::Down {
                        info!("combat: knocked-out cry {line} in {bank}");
                    }
                    pain_at.insert(key, rt as f32);
                    sfx.write(crate::sfx::SfxEvent::at(bank, target, ev.pos));
                }
            }
        }
        for (id, name) in want {
            if let Some(t) = body_of(id).and_then(|b| anim_target(b, &children, &sets)) {
                match overlays.get_mut(t) {
                    Ok(mut o) => o.play = Some(name.to_owned()),
                    Err(_) => {
                        commands.entity(t).try_insert(AnimOverlay { play: Some(name.to_owned()), hold: None });
                    }
                }
            }
        }
    }
    queue.0 = keep;
}

/// Bolts fly: ours from our release time, others' on the remote timeline.
/// PvP feel under lag: someone else's bolt that will pass within [`THREAT_RADIUS`] of us is drawn
/// on *our* (predicted) timeline instead of the remote one. It leaves the wand on the remote
/// timeline, in sync with the caster's animation, then catches up over [`CATCHUP_TICKS`].
/// Without this, at 140 ms RTT a bolt aimed at us was drawn ~(100 ms interpolation + RTT) behind
/// where the server had it: 10–15 m at 60 m/s. It vanished mid-air when its hit arrived, and a
/// dodge timed on it came a quarter-second late. Now it reaches our body on screen as the server's
/// hit lands. Bolts aimed elsewhere stay on the remote timeline with the bodies they can hit.
/// Our predicted tick runs ~RTT ahead of when the server's verdict reaches us. So a threatening bolt
/// that reaches our body waits there for up to [`THREAT_HOLD_SECS`]. Its Hit / Blocked FX ends it
/// there. If none comes, it was dodged or missed and flies on.
pub const THREAT_RADIUS: f32 = 3.0;
pub const CATCHUP_TICKS: f32 = 9.0;
pub const THREAT_HOLD_SECS: f32 = 0.35;

/// How far along its line a threatening bolt is drawn: its distance at the draw tick, held at
/// our body (`along_me`) for [`THREAT_HOLD_SECS`] of flight past it.
pub fn threat_draw_dist(dist: f32, along_me: f32, speed: f32) -> f32 {
    if dist > along_me && dist - along_me < speed * THREAT_HOLD_SECS { along_me } else { dist }
}

/// Does `p`'s line pass within [`THREAT_RADIUS`] of `me` (ahead of its origin, within range)?
pub fn bolt_threatens(p: &Projectile, me: Vec3) -> bool {
    let d = p.dir.normalize_or_zero();
    let along = (me - p.origin).dot(d);
    along > 0.0 && along <= p.spell.def().range + THREAT_RADIUS && (p.origin + d * along).distance(me) <= THREAT_RADIUS
}

/// The tick a remote bolt is drawn at: the remote timeline (`render`) at launch, our predicted
/// tick (`predicted`) after [`CATCHUP_TICKS`] of flight, blended in between.
pub fn threat_draw_tick(render: f32, predicted: f32, spawn_tick: u32) -> f32 {
    let w = ((render - spawn_tick as f32) / CATCHUP_TICKS).clamp(0.0, 1.0);
    render + (predicted - render).max(0.0) * w
}

fn move_bolts(
    mut commands: Commands,
    time: Res<Time<Real>>,
    render_tick: Res<RenderTick>,
    (timeline, me): (Res<LocalTimeline>, Query<(&Position, Option<&PlayerId>, Option<&CombatState>), With<LocalPlayer>>),
    mut cc: ResMut<CombatClient>,
    mut bolts: Query<(Entity, &mut Bolt, &mut Transform, &mut Visibility, Has<PendingHlProjectile>)>,
    lib: Option<Res<crate::spellvfx::Library>>,
    mut fx: ResMut<spellfx::SpellAssets>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    // Spell feel G7: homing bolts' targets as we draw them.
    bodies: Query<(&PlayerId, &RemoteView, &CombatState, Option<&shared::enemy::Creature>), Without<LocalPlayer>>,
) {
    let now = time.elapsed_secs();
    let mine = me.single().ok();
    let my_pos = mine.map(|m| m.0.0);
    let my_id = mine.and_then(|m| m.1).map(|p| p.0);
    let predicted = timeline.tick().0 as f32;
    let rt = render_tick.0;
    for (e, mut b, mut tf, mut vis, pending) in &mut bolts {
        let p = b.proj;
        // A homing bolt aimed at us is a threat whatever its line.
        let homing_at_me = b.path.is_some() && b.local_start.is_none() && my_id == Some(p.target);
        let threatening = homing_at_me || my_pos.is_some_and(|m| bolt_threatens(&p, m));
        let (t, started) = match b.local_start {
            Some(t0) => ((now - t0) * TICK_HZ as f32 + p.spawn_tick as f32, now >= t0),
            None if threatening && b.local_start.is_none() && rt >= p.spawn_tick as f32 => (threat_draw_tick(rt, predicted, p.spawn_tick), true),
            None => (rt, rt >= p.spawn_tick as f32),
        };
        let threat_along = (b.local_start.is_none() && b.path.is_none()).then_some(my_pos).flatten().filter(|m| bolt_threatens(&p, *m)).map(|m| (m - p.origin).dot(p.dir.normalize_or_zero()));
        if !started {
            continue;
        }
        if pending {
            commands.entity(e).remove::<PendingHlProjectile>();
            // The cast's shared seed (ours: our id; a predicted bolt's `caster` is 0).
            let caster = if b.local_start.is_some() { my_id.unwrap_or(p.caster) } else { p.caster };
            let _scope = crate::spellvfx::scope(Some(crate::spellvfx::event_seed(caster, p.cast_id, 0)), 0.0, Some(t));
            let played = lib.as_deref().map(|l| crate::spellvfx::play(&mut commands, l, Some(p.spell), crate::spellvfx::Stage::Projectile, p.origin, p.dir, Some(e), None, true)).unwrap_or_default();
            if !played.visual() {
                let v = spellfx::spawn_projectile_visual(&mut commands, &mut fx, &mut materials, p.spell, p.origin, p.dir);
                commands.entity(v).insert(ChildOf(e)).insert(Transform::IDENTITY);
            }
        }
        if *vis == Visibility::Hidden {
            *vis = Visibility::Inherited;
        }
        tf.translation = if let Some(path) = b.path.as_mut() {
            // Steer toward the target where we draw it: us (predicted), or a remote body on the
            // render timeline (where the caster saw it, as the server's lag compensation does).
            let target = if my_id == Some(p.target) {
                mine.map(|m| (m.0.0 + Vec3::Y * 0.35, m.2.is_some_and(|st| st.iframes_until as f32 > predicted)))
            } else {
                bodies.iter().find(|b| b.0.0 == p.target).filter(|b| !b.2.knocked_out(rt.max(0.0) as u32)).map(|(_, v, st, c)| (aim_point(v.pos, c.map(|c| c.kind.as_str())), st.iframes_until as f32 > rt))
            };
            path.advance_to(&p, t.max(0.0).floor() as u32, |_| target.map_or((None, false), |(at, ev)| (Some(at), ev)));
            let dir = path.dir_at(&p, t);
            tf.rotation = Quat::from_rotation_arc(Vec3::NEG_Z, dir);
            // Ours to dodge: having reached us it waits there for the server's verdict (as below).
            match path.passed(&p).filter(|_| homing_at_me) {
                Some((at_tick, at)) if t - (at_tick as f32) < THREAT_HOLD_SECS * TICK_HZ as f32 => at,
                _ => path.pos_at(&p, t),
            }
        } else {
            match threat_along {
                Some(along) => p.origin + p.dir.normalize_or_zero() * threat_draw_dist(p.dist_at(t), along, p.speed()),
                None => p.pos_at(t),
            }
        };
        if p.expired(t.ceil() as u32 + 1) {
            if b.local_start.is_some() {
                cc.bolts.retain(|_, v| *v != e);
            }
            commands.entity(e).try_despawn();
        }
    }
}

// ---------------------------------------------------------------------------
// Predicted hit reactions
// ---------------------------------------------------------------------------

/// Hits this client drew landing before the server's verdict reached it, by (caster, cast id).
///
/// Our own bolt flies on our predicted timeline and a bolt aimed at us is drawn catching up to it
/// (`move_bolts`), so both reach the body they hit one input lead (2-16 ticks, more after a slow
/// frame) plus, for a remote body's held status, its interpolation delay (up to 0.4 s) before the
/// server's `Hit` or that body's `CombatState` says so. The victim stood unmoved for that long, then
/// flinched (owner, trailer2: "someone gets hit and it takes a second then they react"). Now the
/// reaction (HL's hit / CC clip and the `HitActor` impact) starts on the frame the bolt is drawn
/// reaching the body; the server's `Hit` then skips what was already shown, and its `Blocked` /
/// `Impact`, a hit on someone else, or no verdict within [`PREDICTED_HOLD_SECS`] lets a predicted
/// hold go. Gameplay (damage, CC, knock-back) stays the server's; this is presentation only.
#[derive(Resource, Default)]
pub struct PredictedHits(HashMap<(u64, u32), PredictedHit>);

#[derive(Clone, Copy, Debug)]
pub struct PredictedHit {
    /// The struck body's `PlayerId` and its visual root.
    target: u64,
    body: Entity,
    /// Real time it was predicted.
    at: f32,
    /// The held reaction shown until the server's state takes over ([`super::status::predicted_hold`]).
    hold: Option<&'static str>,
}

impl PredictedHits {
    /// The server's verdict on (caster, cast id): `Some(target)` = a hit on `target`. Returns whether
    /// the hit was predicted on that body (its one-shot reaction and impact already shown). A
    /// predicted held reaction stays until the state shows it ([`PredictedHits::hold_for`]); any
    /// other verdict drops the prediction.
    pub fn verdict(&mut self, caster: u64, cast_id: u32, hit: Option<u64>) -> bool {
        let key = (caster, cast_id);
        let Some(p) = self.0.get(&key).copied() else { return false };
        let same = hit == Some(p.target);
        if !same || p.hold.is_none() {
            self.0.remove(&key);
        }
        same
    }

    /// The predicted hold on `body` at real time `now`, if any (none once it is older than
    /// [`PREDICTED_HOLD_SECS`]). `shown`: the body's state shows a hold of its own now, which
    /// takes over (the prediction is dropped).
    pub fn hold_for(&mut self, body: Entity, now: f32, shown: bool) -> Option<&'static str> {
        let key = self.0.iter().find(|(_, p)| p.body == body && p.hold.is_some()).map(|(k, _)| *k)?;
        let p = self.0[&key];
        if shown || now - p.at > PREDICTED_HOLD_SECS {
            self.0.remove(&key);
            return None;
        }
        p.hold
    }
}

/// How long a predicted held reaction waits for the server's state before it is let go: past the
/// largest input lead (16 ticks) plus interpolation delay (0.4 s) and a round trip.
pub const PREDICTED_HOLD_SECS: f32 = 1.2;

/// Which side a hit came from in the victim's frame (HL's `*_Rct_Hit_Fwd/Bwd/Lft/Rht`): `0` front,
/// `1` back, `2` left, `3` right. `fwd` = the victim's facing, `dir` = the bolt's flight.
pub fn hit_side(fwd: Vec3, dir: Vec3) -> u8 {
    let from = -dir;
    // The body's right (+X for a body facing -Z). Before 2026-12-01 this was its left, so a hit from
    // the left played the right-side reaction (unseen while bipeds had only the front clip).
    let (f, r) = (Vec2::new(fwd.x, fwd.z).normalize_or_zero(), Vec2::new(-fwd.z, fwd.x).normalize_or_zero());
    let v = Vec2::new(from.x, from.z).normalize_or_zero();
    if v.dot(f) > 0.6 {
        0
    } else if v.dot(f) < -0.6 {
        1
    } else if v.dot(r) > 0.0 {
        3
    } else {
        2
    }
}

/// The first body (index into `bodies`: body centres) a bolt drawn moving from `a` to `b` this frame
/// touches, as the server's sweep would (`shared::combat::sweep_hits_character`, the bolt's radius).
pub fn bolt_contact(a: Vec3, b: Vec3, radius: f32, bodies: &[Vec3]) -> Option<usize> {
    bodies.iter().enumerate().filter_map(|(i, p)| shared::combat::sweep_hits_character(a, b, radius, *p).map(|s| (s, i))).min_by(|x, y| x.0.total_cmp(&y.0)).map(|(_, i)| i)
}

/// `OPENHL_PREDICT_HITS=0`: hit reactions wait for the server (before 2026-12-01).
pub fn predict_hits_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_PREDICT_HITS").is_ok_and(|v| v.trim() == "0"))
}

/// Our bolt reaching a remote body, or another's reaching us, on the frame it is drawn there: HL's
/// reaction clip (a held CC reaction through [`PredictedHits::hold_for`] in `body_state`) and the
/// `HitActor` impact at once, the bolt hidden as it would be on the hit (see [`PredictedHits`]).
/// Only where the server would hit it: no shield or roll i-frames up, PvP only between two players
/// open to duelling, creatures of human size (the server's bigger capsules aren't replicated).
fn predict_hits(
    mut commands: Commands,
    time: Res<Time<Real>>,
    render_tick: Res<RenderTick>,
    timeline: Res<LocalTimeline>,
    mut pred: ResMut<PredictedHits>,
    me: Query<(Entity, &PlayerId, &Position, &CombatState, &PlayerInput), With<LocalPlayer>>,
    remotes: Query<(Entity, &PlayerId, &RemoteView, &CombatState, Option<&shared::enemy::Creature>, Has<shared::net::Npc>), Without<LocalPlayer>>,
    avatars: Query<(Entity, &super::avatar::RemoteAvatar)>,
    mut bolts: Query<(Entity, &Bolt, &Transform, &mut Visibility, Has<StruckBolt>)>,
    mut last: Local<HashMap<Entity, Vec3>>,
    (children, sets, mut overlays, xforms, classes): (Query<&Children>, Query<(), With<AnimSet>>, Query<&mut AnimOverlay>, Query<&GlobalTransform>, Query<&super::status::HitClass>),
    (lib, mut sfx): (Option<Res<crate::spellvfx::Library>>, MessageWriter<crate::sfx::SfxEvent>),
) {
    let now = time.elapsed_secs();
    pred.0.retain(|_, p| now - p.at < PREDICTED_HOLD_SECS * 2.0);
    last.retain(|e, _| bolts.contains(*e));
    if !predict_hits_enabled() {
        return;
    }
    let Ok((my_body, my_id, my_pos, my_st, input)) = me.single() else { return };
    let (rt, tick) = (render_tick.0.max(0.0) as u32, timeline.tick().0);
    let hl = lib.as_deref().filter(|l| l.ready());
    for (e, b, tf, mut vis, struck) in &mut bolts {
        if struck {
            // A predicted hit: the bolt ended on the body (the server's verdict despawns it).
            if *vis != Visibility::Hidden {
                *vis = Visibility::Hidden;
            }
            continue;
        }
        let at = tf.translation;
        let Some(prev) = last.insert(e, at) else { continue };
        let p = b.proj;
        let Delivery::Projectile { radius, .. } = p.spell.def().delivery else { continue };
        let ours = b.local_start.is_some();
        // A predicted bolt carries no caster id (ours is our own).
        let caster = if ours { my_id.0 } else { p.caster };
        if pred.0.contains_key(&(caster, p.cast_id)) || prev == at {
            continue;
        }
        // (victim id, its visual root, its state as drawn now, at which tick)
        let victim: Option<(u64, Entity, CombatState, u32)> = if ours {
            let cands: Vec<(u64, Entity, CombatState, Vec3)> = remotes
                .iter()
                .filter(|(.., npc)| !npc)
                .filter(|(_, _, _, st, c, _)| match c {
                    Some(c) => shared::combat::victim_class_of_kind(&c.kind) == shared::combat::VictimClass::Character,
                    None => shared::combat::pvp_allowed(my_st, st, false),
                })
                .filter_map(|(data, pid, view, st, ..)| {
                    let st = super::status::as_of(st, rt);
                    let av = avatars.iter().find(|(_, a)| a.data == data)?.0;
                    (!st.invulnerable(rt) && !st.protego).then_some((pid.0, av, st, view.pos))
                })
                .collect();
            bolt_contact(prev, at, radius, &cands.iter().map(|c| c.3).collect::<Vec<_>>()).map(|i| (cands[i].0, cands[i].1, cands[i].2, rt))
        } else {
            // Another's bolt at us: not through our shield or a roll, and a player's only in a duel.
            let caster_ok = remotes.iter().find(|r| r.1.0 == p.caster).is_some_and(|(_, _, _, st, c, npc)| c.is_some() || npc || shared::combat::pvp_allowed(st, my_st, false));
            let open = caster_ok && !input.protego && !my_st.protego && !my_st.invulnerable(tick);
            (open && bolt_contact(prev, at, radius, &[my_pos.0]).is_some()).then_some((my_id.0, my_body, *my_st, tick))
        };
        let Some((target, body, st, st_tick)) = victim else { continue };
        let dir = (at - prev).normalize_or(p.dir);
        let side = xforms.get(body).ok().map(|gt| hit_side(gt.forward().as_vec3(), dir));
        let hold = super::status::predicted_hold(p.spell);
        // A body already in a held reaction keeps it (juggling: a one-shot over it would end it).
        let held_now = super::status::status_hold(&st, st_tick).is_some_and(|h| h.starts_with("status_"));
        if hold.is_none()
            && !held_now
            && let Some(t) = anim_target(body, &children, &sets)
        {
            let name = crate::spellvfx::hit_overlay_dir(p.spell, side).to_owned();
            match overlays.get_mut(t) {
                Ok(mut o) => o.play = Some(name),
                Err(_) => {
                    commands.entity(t).try_insert(AnimOverlay { play: Some(name), hold: None });
                }
            }
        }
        // HL's impact on the body, from the seed every client uses for this hit (`play_fx`).
        if let Some(lib) = hl {
            let what = (FxKind::Hit as u64 + 1) ^ target.rotate_left(8);
            let _scope = crate::spellvfx::scope(Some(crate::spellvfx::event_seed(caster, p.cast_id, what)), 0.0, Some(st_tick as f32));
            let ctx = classes.get(body).ok().map(crate::spellvfx::TargetCtx::of);
            crate::spellvfx::play_on_body_ctx(&mut commands, lib, Some(p.spell), crate::spellvfx::Stage::HitActor, at, impact_facing(dir, None), body, ctx, Some(&mut sfx), true);
        }
        commands.entity(e).try_insert(StruckBolt);
        *vis = Visibility::Hidden;
        pred.0.insert((caster, p.cast_id), PredictedHit { target, body, at: now, hold });
        if crate::spellvfx::stage_log_enabled() {
            info!("stagelog: predicted hit spell={} caster={caster} cast={} target={target} hold={hold:?} tick={st_tick}", p.spell.name(), p.cast_id);
        }
    }
}

/// On a bolt drawn reaching a body ([`predict_hits`]): it stays hidden until the server ends it.
#[derive(Component)]
struct StruckBolt;

// ---------------------------------------------------------------------------
// Status on bodies
// ---------------------------------------------------------------------------

/// Our own shield while the Protego button is held. It shows the moment the button goes down
/// (prediction), but once the server has confirmed it up it follows the server: a shield the
/// server dropped mid-hold (mana spent, broken, not learned) comes down here too instead of
/// staying drawn for as long as the button is held. Before any confirmation it waits up to a
/// round trip (+ margin) for one.
#[derive(Default)]
struct ProtegoHold {
    held: bool,
    pressed_tick: u32,
    confirmed: bool,
}

impl ProtegoHold {
    fn update(&mut self, button: bool, server_up: bool, tick: u32, rtt_ms: f32) -> bool {
        if button && !self.held {
            self.pressed_tick = tick;
            self.confirmed = false;
        }
        self.held = button;
        if !button {
            return false;
        }
        if server_up {
            self.confirmed = true;
            return true;
        }
        let grace = ((rtt_ms.max(0.0) / 1000.0 * 1.5 + 0.25) * TICK_HZ as f32).ceil() as u32;
        !self.confirmed && tick.saturating_sub(self.pressed_tick) <= grace
    }
}

/// Where HL's Protego activate burst (`VFX_NS_Protego_Avatar_Activate_V3`) is held while the
/// button is: its fresnel spheres are at full size and opacity from ~0.25 s (they die at ~1 s, the
/// sparks it throws off at ~2.3 s), and its `Plasma` specks only burst at ~0.3 s. Played whole
/// and re-triggered when done, the shield was up ~1 s of every ~2.4 s, each a new activation.
pub const PROTEGO_HOLD_AGE: f32 = 0.28;

/// Shield effects (`(effect, owner body)`) whose owner is not among this frame's combatant
/// bodies: they end like a lowered shield (render-149 orphaned dome).
fn orphaned_shields(alive: &std::collections::HashSet<Entity>, shields: impl Iterator<Item = (Entity, Entity)>) -> Vec<Entity> {
    shields.filter(|(_, body)| !alive.contains(body)).map(|(e, _)| e).collect()
}

/// The ordinary Protego shield on `body`: HL's `ProtegoActivate` stage (to be held by the caller).
fn play_held_protego(commands: &mut Commands, lib: &crate::spellvfx::Library, pos: Vec3, fwd: Vec3, body: Entity) -> crate::spellvfx::Played {
    crate::spellvfx::play(commands, lib, None, crate::spellvfx::Stage::ProtegoActivate, pos, fwd, Some(body), None, true)
}

/// An effect of `0`'s Protego wand glow (HL Protego `MuzzleFX2`), stopped when the shield drops.
#[derive(Component)]
pub struct ProtegoMuzzleOf(pub Entity);

/// Protego bubbles and the held poses (Protego / knocked out), plus dodge
/// reactions, for us (predicted from our input) and every remote player.
fn body_state(
    mut commands: Commands,
    timeline: Res<LocalTimeline>,
    render_tick: Res<RenderTick>,
    me: Query<(Entity, &PlayerInput, &CombatState, &Cooldowns, &PlayerId), With<LocalPlayer>>,
    remotes: Query<(Entity, &CombatState, &PlayerId), With<RemoteView>>,
    avatars: Query<(Entity, &super::avatar::RemoteAvatar)>,
    bubbles: Query<(Entity, &ChildOf), With<spellfx::ProtegoBubble>>,
    children: Query<&Children>,
    sets: Query<(), With<AnimSet>>,
    mut overlays: Query<&mut AnimOverlay>,
    mut last_iframes: Local<HashMap<Entity, u32>>,
    mut dodge_held: Local<bool>,
    (transforms, mut sfx, real, mut predicted): (Query<&GlobalTransform>, MessageWriter<crate::sfx::SfxEvent>, Res<Time<Real>>, ResMut<PredictedHits>),
    (lib, protego_fx, status, mut hold): (Option<Res<crate::spellvfx::Library>>, Query<(Entity, &crate::spellvfx::ProtegoOf)>, Res<super::NetStatus>, Local<ProtegoHold>),
    // Spell gameplay: held status reactions and their edges (`net::status`).
    (mut edges, mut status_out, mut status_fx, names, muzzles): (
        Local<super::status::StatusEdges>,
        MessageWriter<super::status::StatusEdge>,
        MessageWriter<crate::spellvfx::SpellStatusFx>,
        Query<&Name>,
        Query<(Entity, &ProtegoMuzzleOf)>,
    ),
) {
    let hl = lib.as_deref().filter(|l| l.ready());
    // (body, protego up, knocked out, dodge started (+1 left / -1 right / 0 none), shield,
    // (combat state, its tick, id))
    let mut bodies: Vec<(Entity, bool, bool, i8, u8, (CombatState, u32, u64))> = vec![];
    if let Ok((e, input, st, cd, pid)) = me.single() {
        let tick = timeline.tick().0;
        let up = hold.update(input.protego, st.protego, tick, status.rtt_ms) && !st.stunned(tick);
        let started = input.dodge && !*dodge_held && cd.dodge_ready <= tick && !st.stunned(tick);
        *dodge_held = input.dodge;
        let side = if started { if input.move_dir.x > 0.2 { -1 } else if input.move_dir.x < -0.2 { 1 } else { 2 } } else { 0 };
        bodies.push((e, up, st.knocked_out(tick), side, 0, (*st, tick, pid.0)));
    }
    let rt = render_tick.0.max(0.0) as u32;
    let my_body = me.single().ok().map(|m| m.0);
    for (data, st, pid) in &remotes {
        let Some((av, _)) = avatars.iter().find(|(_, a)| a.data == data) else { continue };
        // Multiplayer parity: the state as of the tick this body is drawn at (a hit's status and a
        // raised shield show when the timeline reaches them, with the bolt and the body's clip).
        let st = &super::status::as_of(st, rt);
        let prev = last_iframes.insert(av, st.iframes_until).unwrap_or(st.iframes_until);
        let side = if st.iframes_until > prev { 2 } else { 0 };
        bodies.push((av, st.protego, st.knocked_out(rt), side, st.shield, (*st, rt, pid.0)));
    }
    let alive: std::collections::HashSet<Entity> = bodies.iter().map(|b| b.0).collect();
    edges.retain(|e| alive.contains(&e));
    // render-149: a shield whose owner is no longer a combatant here (despawned, left interest
    // range, removed by `/killenemies`) is let go like a lowered shield, so its dome never outlives
    // the body (`OPENHL_SPELLVFX_OWNER_END=0`: old behaviour).
    if crate::spellvfx::lifetime::owner_end_enabled() {
        for e in orphaned_shields(&alive, protego_fx.iter().map(|(e, of)| (e, of.0))) {
            commands.entity(e).try_remove::<(crate::spellvfx::ProtegoOf, crate::spellvfx::Sustain)>().try_insert(crate::spellvfx::StopEffect);
        }
    }
    for (body, protego, ko, dodge, shield_type, (st, st_tick, pid)) in bodies {
        let bubble = bubbles.iter().find(|(_, c)| c.parent() == body).map(|(b, _)| b);
        // A remote shield: the same seed on every client (its owner, the tick it went up), and a late
        // view of one already up starts formed.
        let remote_body = my_body != Some(body);
        let (shield_seed, shield_elapsed) = if remote_body && protego && st.protego_tick != 0 {
            (Some(crate::spellvfx::event_seed(pid, st.protego_tick, 0x5052_4f54)), st_tick.saturating_sub(st.protego_tick) as f32 / TICK_HZ as f32)
        } else {
            (None, 0.0)
        };
        let _shield_scope = crate::spellvfx::scope(shield_seed, shield_elapsed, Some(st_tick as f32));
        let pos = transforms.get(body).map(GlobalTransform::translation).unwrap_or(Vec3::ZERO);
        let fwd = transforms.get(body).map(|t| t.forward().as_vec3()).unwrap_or(Vec3::NEG_Z);
        match (protego && !ko, bubble) {
            (true, None) => {
                // G02: a coloured shield forms with HL's `_Activate` burst, then loops.
                if let Some(lib) = hl
                    && let Some(path) = shield_event_system(shield_type, ShieldMoment::Activate)
                {
                    let a = crate::spellvfx::play_system(&mut commands, lib, path, pos, fwd, Some(body));
                    info!("spellvfx: shield Activate: {} (drawn {})", path.rsplit('/').next().unwrap_or(path), a.visual());
                }
                let coloured = shield_system(shield_type).zip(hl);
                let (shield, sustain) = match coloured.map(|(path, lib)| crate::spellvfx::play_system(&mut commands, lib, path, pos, fwd, Some(body))).filter(|p| p.visual()) {
                    Some(p) => (p, false),
                    None => (hl.map(|lib| play_held_protego(&mut commands, lib, pos, fwd, body)).unwrap_or_default(), true),
                };
                // HL's shield: an invisible marker tracks the state; the effects follow the body.
                // No homemade sphere (authenticity-audit.md row 10): while HL's library is still
                // loading nothing shows, and the held branch below starts HL's shield once it is.
                commands.spawn((Name::new("Protego"), spellfx::ProtegoBubble, Transform::default(), Visibility::Hidden, ChildOf(body)));
                // HL's Protego `MuzzleFX2` (Cascade `P_Protego_MuzzleReady`): the wand tip glows
                // while the shield is held; it ends with the shield.
                if let Some(lib) = hl.filter(|_| hl_stage_fixes()) {
                    let wand = crate::spellvfx::wand_anchor(body, &children, &names);
                    let tip = shared::combat::cast_origin(pos, fwd);
                    for e in crate::spellvfx::play_anchored(&mut commands, lib, None, crate::spellvfx::Stage::ProtegoMuzzle, tip, fwd, Some(wand), None, true).effects {
                        commands.entity(e).insert(ProtegoMuzzleOf(body));
                    }
                }
                for e in shield.effects {
                    commands.entity(e).insert(crate::spellvfx::ProtegoOf(body));
                    if sustain {
                        commands.entity(e).insert(crate::spellvfx::Sustain { at: PROTEGO_HOLD_AGE });
                    }
                }
                sfx.write(crate::sfx::SfxEvent::at(
                    crate::sfx::rules::PROTEGO_BANK,
                    crate::sfx::SfxTarget::Named { keyword: "protego", name: crate::sfx::rules::PROTEGO_ON },
                    pos,
                ));
            }
            (true, Some(_)) => {
                // Held: the ordinary shield is HL's activate burst held at its formed moment
                // (`Sustain`), so it stays up by itself for the whole hold. Only a shield that is
                // missing (HL's library finished loading mid-hold, a culled effect, a coloured
                // enemy loop that ended) is started here.
                if let Some(lib) = hl
                    && !protego_fx.iter().any(|(_, of)| of.0 == body)
                {
                    let (played, sustain) = match shield_system(shield_type) {
                        Some(path) => (crate::spellvfx::play_system(&mut commands, lib, path, pos, fwd, Some(body)), false),
                        None => (play_held_protego(&mut commands, lib, pos, fwd, body), true),
                    };
                    for e in played.effects {
                        commands.entity(e).insert(crate::spellvfx::ProtegoOf(body));
                        if sustain {
                            commands.entity(e).insert(crate::spellvfx::Sustain { at: PROTEGO_HOLD_AGE });
                        }
                    }
                }
            }
            (false, Some(b)) => {
                commands.entity(b).try_despawn();
                for (e, of) in &muzzles {
                    if of.0 == body {
                        commands.entity(e).try_remove::<ProtegoMuzzleOf>().try_insert(crate::spellvfx::StopEffect);
                    }
                }
                for (e, of) in &protego_fx {
                    if of.0 == body {
                        // Let go of the hold: the shield fades out as HL's burst ends.
                        commands.entity(e).try_remove::<crate::spellvfx::Sustain>().try_insert(crate::spellvfx::StopEffect);
                    }
                }
                sfx.write(crate::sfx::SfxEvent::at(
                    crate::sfx::rules::PROTEGO_BANK,
                    crate::sfx::SfxTarget::Named { keyword: "protego", name: crate::sfx::rules::PROTEGO_OFF },
                    pos,
                ));
            }
            _ => {}
        }
        // Spell gameplay: a spell's held reaction (levitating, frozen, petrified, writhing, pulled,
        // slammed, sent flying) or the knock-out wins over a raised shield.
        let status_hold = super::status::status_hold(&st, st_tick);
        let (edge_play, changed) = edges.update(body, &st, st_tick, status_hold);
        for (s, on) in changed {
            status_out.write(super::status::StatusEdge { body, id: pid, status: s, on, spell: super::status::status_spell(&st, s), pos });
            // The presentation side's status effect (HL `AffectTargetFX2` / `Status` stages, Glacius'
            // ice): started with the time the state gives it, ended on the edge.
            if let Some(spell) = super::status::status_fx_spell_in(&st, s) {
                status_fx.write(if on {
                    // Every client: the same seed (body, spell, the tick it began) and, for a late
                    // view (a joiner, a body streaming in), the status's phase.
                    let seed = super::status::status_since(&st, s).map(|t| crate::spellvfx::status_seed(pid, spell, t));
                    crate::spellvfx::SpellStatusFx { seed, elapsed: super::status::status_elapsed(&st, s, st_tick), ..crate::spellvfx::SpellStatusFx::start(body, spell, super::status::status_secs_left(&st, s, st_tick)) }
                } else {
                    crate::spellvfx::SpellStatusFx::stop(body, spell)
                });
            }
            // The fire goes out whichever spell lit it (the state may name a later spell by now).
            if s == Status::Burning && !on {
                for spell in [Spell::Incendio, Spell::Confringo] {
                    status_fx.write(crate::spellvfx::SpellStatusFx::stop(body, spell));
                }
            }
            // Disillusionment dropping: HL's `EndMuzzleFX2` (the wand trail) on the caster's wand.
            if s == Status::Stealthed
                && !on
                && let Some(lib) = hl.filter(|_| hl_stage_fixes())
            {
                let wand = crate::spellvfx::wand_anchor(body, &children, &names);
                crate::spellvfx::play_anchored(&mut commands, lib, Some(Spell::Disillusionment), crate::spellvfx::Stage::EndMuzzle, shared::combat::cast_origin(pos, fwd), fwd, Some(wand), Some(&mut sfx), true);
            }
        }
        // A held reaction this client drew landing (`predict_hits`) shows until the state's own.
        let predicted_hold = predicted.hold_for(body, real.elapsed_secs(), status_hold.is_some());
        let Some(t) = anim_target(body, &children, &sets) else { continue };
        let hold = if let Some(h) = status_hold.or(predicted_hold) {
            Some(h.to_owned())
        } else if ko {
            Some("ko".to_owned())
        } else if protego {
            Some("protego".to_owned())
        } else {
            None
        };
        let play = match dodge {
            1 => Some("roll_l|dodge_l".to_owned()),
            2 => Some("roll_f|dodge_l".to_owned()),
            -1 => Some("roll_r|dodge_r".to_owned()),
            _ => edge_play.map(str::to_owned),
        };
        match overlays.get_mut(t) {
            Ok(mut o) => {
                if o.hold != hold {
                    o.hold = hold;
                }
                if play.is_some() {
                    o.play = play;
                }
            }
            Err(_) if hold.is_some() || play.is_some() => {
                commands.entity(t).try_insert(AnimOverlay { play, hold });
            }
            Err(_) => {}
        }
    }
}

/// For the HUD: our cooldown fraction left for a spell (0 = ready).
pub fn cooldown_left(cd: &Cooldowns, spell: Spell, tick: u32) -> f32 {
    let ready = cd.spell_ready[spell.index()];
    if ready <= tick {
        return 0.0;
    }
    ((ready - tick) as f32 / (spell.def().cooldown * TICK_HZ as f32).max(1.0)).clamp(0.0, 1.0)
}


/// HL's coloured enemy shields (`BP_ProtegoSpell_DW.DWShieldEffectData`: Types A -> Orange,
/// B -> Purple, C / D -> Red, boss types -> White): the looping full-shield Niagara system per
/// `CombatState::shield`.
pub const SHIELD_FX: &[(u8, &str)] = &[
    (shared::combat::SHIELD_A, "/Game/VFX/Enemies/Dark_Wizards/DW_Protego_Orange/VFX_NS_DW_Protego_FullShield_Orange_Loop_V3"),
    (shared::combat::SHIELD_B, "/Game/VFX/Enemies/Dark_Wizards/DW_Protego_Purple/VFX_NS_DW_Protego_FullShield_Purple_Loop_V3"),
    (shared::combat::SHIELD_C, "/Game/VFX/Enemies/Dark_Wizards/VFX_NS_DW_Protego_FullShield_Red_Loop_V3"),
    (shared::combat::SHIELD_D, "/Game/VFX/Enemies/Dark_Wizards/VFX_NS_DW_Protego_FullShield_Red_Loop_V3"),
    (shared::combat::SHIELD_BOSS, "/Game/VFX/Enemies/Dark_Wizards/DW_Protego_White/VFX_NS_DW_Protego_FullShield_White_Loop_V3"),
];

pub fn shield_system(shield: u8) -> Option<&'static str> {
    SHIELD_FX.iter().find(|(t, _)| *t == shield).map(|(_, p)| *p)
}

/// One moment of a coloured shield's life (G02), each HL's own `_V3` system for the colour.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShieldMoment {
    /// The shield forms (`_Activate`).
    Activate = 0,
    /// A non-matching spell bounces off it (`_Impact`).
    Impact = 1,
    /// The matching category shatters it (`_Fail`).
    Fail = 2,
}

/// HL's coloured-shield event systems per `CombatState::shield` ([`ShieldMoment`] order:
/// activate, impact, fail). Red's break is HL's un-suffixed `..._Red_Fail`.
pub const SHIELD_EVENT_FX: &[(u8, [&str; 3])] = &[
    (shared::combat::SHIELD_A, [
        "/Game/VFX/Enemies/Dark_Wizards/DW_Protego_Orange/VFX_NS_DW_Protego_FullShield_Orange_Activate_V3",
        "/Game/VFX/Enemies/Dark_Wizards/DW_Protego_Orange/VFX_NS_DW_Protego_FullShield_Orange_Impact_V3",
        "/Game/VFX/Enemies/Dark_Wizards/DW_Protego_Orange/VFX_NS_DW_Protego_FullShield_Orange_Fail_V3",
    ]),
    (shared::combat::SHIELD_B, [
        "/Game/VFX/Enemies/Dark_Wizards/DW_Protego_Purple/VFX_NS_DW_Protego_FullShield_Purple_Activate_V3",
        "/Game/VFX/Enemies/Dark_Wizards/DW_Protego_Purple/VFX_NS_DW_Protego_FullShield_Purple_Impact_V3",
        "/Game/VFX/Enemies/Dark_Wizards/DW_Protego_Purple/VFX_NS_DW_Protego_FullShield_Purple_Fail_V3",
    ]),
    (shared::combat::SHIELD_C, [
        "/Game/VFX/Enemies/Dark_Wizards/VFX_NS_DW_Protego_FullShield_Red_Activate_V3",
        "/Game/VFX/Enemies/Dark_Wizards/VFX_NS_DW_Protego_FullShield_Red_Impact_V3",
        "/Game/VFX/Enemies/Dark_Wizards/VFX_NS_DW_Protego_FullShield_Red_Fail",
    ]),
    (shared::combat::SHIELD_D, [
        "/Game/VFX/Enemies/Dark_Wizards/VFX_NS_DW_Protego_FullShield_Red_Activate_V3",
        "/Game/VFX/Enemies/Dark_Wizards/VFX_NS_DW_Protego_FullShield_Red_Impact_V3",
        "/Game/VFX/Enemies/Dark_Wizards/VFX_NS_DW_Protego_FullShield_Red_Fail",
    ]),
    (shared::combat::SHIELD_BOSS, [
        "/Game/VFX/Enemies/Dark_Wizards/DW_Protego_White/VFX_NS_DW_Protego_FullShield_White_Activate_V3",
        "/Game/VFX/Enemies/Dark_Wizards/DW_Protego_White/VFX_NS_DW_Protego_FullShield_White_Impact_V3",
        "/Game/VFX/Enemies/Dark_Wizards/DW_Protego_White/VFX_NS_DW_Protego_FullShield_White_Fail_V3",
    ]),
];

/// HL's system for `moment` of a `shield`-type coloured shield (`None`: an ordinary Protego).
pub fn shield_event_system(shield: u8, moment: ShieldMoment) -> Option<&'static str> {
    SHIELD_EVENT_FX.iter().find(|(t, _)| *t == shield).map(|(_, p)| p[moment as usize])
}

/// Plays a coloured shield's `moment` at `pos` and returns whether HL's system drew anything.
/// Sound comes from HL's Protego stage `sound_of` (sound only), so a coloured bounce / break
/// is heard exactly like the ordinary Protego's.
#[allow(clippy::too_many_arguments)]
fn play_shield_moment(
    commands: &mut Commands,
    lib: &crate::spellvfx::Library,
    shield: u8,
    moment: ShieldMoment,
    pos: Vec3,
    dir: Vec3,
    follow: Option<Entity>,
    sound_of: crate::spellvfx::Stage,
    sfx: &mut MessageWriter<crate::sfx::SfxEvent>,
) -> Option<crate::spellvfx::Played> {
    let path = shield_event_system(shield, moment)?;
    let drawn = crate::spellvfx::play_system(commands, lib, path, pos, dir, follow);
    info!("spellvfx: shield {moment:?}: {} (drawn {})", path.rsplit('/').next().unwrap_or(path), drawn.visual());
    if !drawn.visual() {
        return None;
    }
    let heard = crate::spellvfx::play(commands, lib, None, sound_of, pos, dir, None, Some(sfx), false);
    Some(crate::spellvfx::Played { sound: heard.sound, ..drawn })
}

/// HUD tint for an enemy's shield (the colour of the spells that break it).
pub fn shield_colour(shield: u8) -> Option<Color> {
    match shield {
        shared::combat::SHIELD_A => Some(Color::srgb(1.0, 0.72, 0.15)),
        shared::combat::SHIELD_B => Some(Color::srgb(0.7, 0.35, 1.0)),
        shared::combat::SHIELD_C | shared::combat::SHIELD_D => Some(Color::srgb(1.0, 0.2, 0.15)),
        shared::combat::SHIELD_BOSS => Some(Color::srgb(0.95, 0.95, 1.0)),
        _ => None,
    }
}

#[cfg(test)]
mod pain_tests {
    use super::*;

    /// render-149: a shield whose body left (despawned by `/killenemies`) is orphaned and ends;
    /// shields of bodies still in the fight are kept.
    #[test]
    fn shields_of_gone_bodies_are_orphaned() {
        let mut w = World::new();
        let (kept_body, gone_body) = (w.spawn_empty().id(), w.spawn_empty().id());
        let (a, b, c) = (w.spawn_empty().id(), w.spawn_empty().id(), w.spawn_empty().id());
        let alive: std::collections::HashSet<Entity> = [kept_body].into_iter().collect();
        let out = orphaned_shields(&alive, [(a, kept_body), (b, gone_body), (c, gone_body)].into_iter());
        assert_eq!(out, vec![b, c]);
        assert!(orphaned_shields(&alive, [(a, kept_body)].into_iter()).is_empty());
    }

    /// Our shield: up at the press, then the server's word once it has confirmed it; an
    /// unconfirmed press gives up after a round trip and a margin.
    #[test]
    fn protego_hold_follows_the_server() {
        let mut h = ProtegoHold::default();
        assert!(!h.update(false, false, 0, 50.0));
        assert!(h.update(true, false, 10, 50.0)); // predicted at the press
        assert!(h.update(true, true, 14, 50.0)); // confirmed
        assert!(h.update(true, true, 200, 50.0)); // a long hold stays up
        assert!(!h.update(true, false, 201, 50.0)); // the server dropped it (mana / broken): down
        assert!(!h.update(true, false, 260, 50.0));
        assert!(!h.update(false, false, 261, 50.0));
        assert!(h.update(true, false, 300, 50.0)); // a new press predicts again
        assert!(!h.update(true, false, 300 + 60, 50.0)); // never confirmed: gives up
    }

    /// RC18 (render-126 part 4): a held Protego is one shield. Its effect's clock runs up to the
    /// formed moment and stays there however long the hold (so the effect never completes and is
    /// never re-triggered: one `ProtegoActivate` per hold); let go, it plays out from there.
    #[test]
    fn held_protego_stays_formed_for_the_whole_hold() {
        use crate::spellvfx::sustained_step;
        let dt = 1.0 / 60.0;
        let mut age = 0.0;
        for _ in 0..(6.5 / dt) as usize {
            age += sustained_step(age, dt, Some(PROTEGO_HOLD_AGE));
        }
        assert!((age - PROTEGO_HOLD_AGE).abs() < 1e-5, "held at the formed moment, not {age}");
        // The fresnel spheres are fully formed (scale 2.0-2.2, opacity plateau) from ~0.25 s; the
        // Plasma specks burst at ~0.3 s, and the spheres die at ~0.8-1.2 s.
        assert!((0.25..0.3).contains(&PROTEGO_HOLD_AGE));
        // Never past the hold, even in one long frame.
        assert_eq!(sustained_step(0.2, 0.5, Some(PROTEGO_HOLD_AGE)), PROTEGO_HOLD_AGE - 0.2);
        assert_eq!(sustained_step(PROTEGO_HOLD_AGE, 0.5, Some(PROTEGO_HOLD_AGE)), 0.0);
        // Released: the clock runs again and the burst ends by itself.
        assert_eq!(sustained_step(age, dt, None), dt);
    }

    /// B0001: play_fx (with the appearance query for players' pain voice) initialises.
    #[test]
    fn play_fx_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(play_fx);
        s.initialize(&mut w);
    }

    /// PvP consent (protocol 0032): the Duelling systems initialise (B0001).
    #[test]
    fn duel_systems_initialise() {
        let mut w = World::new();
        let mut a = IntoSystem::into_system(duel_input);
        a.initialize(&mut w);
        let mut b = IntoSystem::into_system(duel_notice);
        b.initialize(&mut w);
        let mut c = IntoSystem::into_system(send_duel);
        c.initialize(&mut w);
    }

    /// An impact reaches a prop by the server's rule (bounding sphere + 0.6 m), the nearest wins;
    /// a ground hit away from props stays terrain. Impacts face back along the bolt until the
    /// server sends a normal, then the normal.
    #[test]
    fn impacts_pick_the_reached_prop_and_face_the_normal() {
        let (barrel, crate_) = (Entity::from_bits(1 << 32 | 3), Entity::from_bits(1 << 32 | 4));
        let props = || [(barrel, Vec3::new(-0.4, 0.0, -0.4), Vec3::new(0.4, 1.0, 0.4)), (crate_, Vec3::new(2.6, 0.0, -0.4), Vec3::new(3.4, 0.8, 0.4))].into_iter();
        // A bolt aimed at the barrel's foot lands on the ground 0.7 m in front of it.
        assert_eq!(pick_prop(props(), Vec3::new(0.0, 0.0, 0.9)).map(|p| p.0), Some(barrel));
        assert_eq!(pick_prop(props(), Vec3::new(2.9, 0.5, 0.3)).map(|p| p.0), Some(crate_));
        assert_eq!(pick_prop(props(), Vec3::new(1.5, 0.0, 3.0)), None, "open ground");
        if std::env::var_os("OPENHL_SPELLVFX_IMPACT_NORMAL").is_none() {
            assert!(impact_facing(Vec3::NEG_Z, None).abs_diff_eq(Vec3::Z, 1e-6));
            assert!(impact_facing(Vec3::NEG_Z, Some(Vec3::new(0.0, 2.0, 0.0))).abs_diff_eq(Vec3::Y, 1e-6));
        }
    }

    /// Protocol 002c (stream C): the server's normal reaches the impact's facing.
    #[test]
    fn server_normal_reaches_the_impact_facing() {
        let fx = SpellFx { kind: FxKind::Impact, spell: Spell::Stupefy, caster: 1, cast_id: 2, target: None, pos: Vec3::ZERO, dir: Vec3::NEG_Z, tick: 5, amount: 0.0, normal: SpellFx::NO_NORMAL };
        assert_eq!(fx_normal(&fx), None);
        // A wall struck at an angle: its normal is +X, not back along the bolt (+Z).
        let wall = fx.with_normal(Some(Vec3::X));
        assert_eq!(fx_normal(&wall), Some(Vec3::X));
        if std::env::var_os("OPENHL_SPELLVFX_IMPACT_NORMAL").is_none() {
            assert!(impact_facing(wall.dir, fx_normal(&wall)).abs_diff_eq(Vec3::X, 1e-6));
            assert!(impact_facing(fx.dir, fx_normal(&fx)).abs_diff_eq(Vec3::Z, 1e-6));
        }
    }

    #[test]
    fn threatening_bolts_catch_up_to_our_timeline() {
        let p = Projectile { spell: Spell::BasicCast, caster: 2, cast_id: 1, origin: Vec3::ZERO, dir: Vec3::NEG_Z, spawn_tick: 1000, rewind: 0, flags: 0, target: 0 };
        assert!(bolt_threatens(&p, Vec3::new(1.0, 0.5, -10.0)));
        assert!(!bolt_threatens(&p, Vec3::new(6.0, 0.0, -10.0)), "aimed well wide");
        assert!(!bolt_threatens(&p, Vec3::new(0.0, 0.0, 5.0)), "behind the caster");
        // At launch: the remote timeline (in step with the cast animation); caught up after CATCHUP_TICKS.
        assert_eq!(threat_draw_tick(1000.0, 1015.0, 1000), 1000.0);
        assert!((threat_draw_tick(1000.0 + CATCHUP_TICKS, 1015.0 + CATCHUP_TICKS, 1000) - (1015.0 + CATCHUP_TICKS)).abs() < 1e-4);
        // Held at our body (10 m out) for the verdict, then on (a dodge / miss).
        assert_eq!(threat_draw_dist(9.0, 10.0, 60.0), 9.0);
        assert_eq!(threat_draw_dist(15.0, 10.0, 60.0), 10.0);
        assert_eq!(threat_draw_dist(40.0, 10.0, 60.0), 40.0);
        // Never runs behind the remote timeline (predicted < render can't pull it back).
        assert_eq!(threat_draw_tick(1005.0, 1001.0, 1000), 1005.0);
        // Monotonic while catching up.
        let mut last = 0.0;
        for k in 0..20 {
            let t = threat_draw_tick(1000.0 + k as f32, 1015.0 + k as f32, 1000);
            assert!(t >= last);
            last = t;
        }
    }

    /// G02: body_state (coloured shield `_Activate` on raise) initialises.
    #[test]
    fn body_state_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(body_state);
        s.initialize(&mut w);
    }

    /// G02: every coloured shield has HL's activate / bounce / break in its own colour.
    #[test]
    fn coloured_shields_have_their_own_moments() {
        use shared::combat::*;
        for t in [SHIELD_A, SHIELD_B, SHIELD_C, SHIELD_D, SHIELD_BOSS] {
            let colour = shield_system(t).unwrap().rsplit("FullShield_").next().unwrap().split('_').next().unwrap();
            for m in [ShieldMoment::Activate, ShieldMoment::Impact, ShieldMoment::Fail] {
                let p = shield_event_system(t, m).unwrap();
                assert!(p.contains(&format!("FullShield_{colour}_")), "{p} is not {colour}");
            }
        }
        assert_eq!(shield_event_system(0, ShieldMoment::Fail), None);
        assert!(shield_event_system(SHIELD_B, ShieldMoment::Impact).unwrap().ends_with("Purple_Impact_V3"));
    }

    /// Spell feel G4 / G14: the caster-overlay system initialises; Accio / Descendo have caster clips.
    #[test]
    fn caster_overlays_initialise() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(caster_overlays);
        s.initialize(&mut w);
        if caster_clips_enabled() {
            assert!(caster_impact_overlay(Spell::Accio).unwrap().starts_with("caster_accio_pull"));
            assert!(caster_impact_overlay(Spell::Descendo).unwrap().starts_with("caster_descendo_slam"));
        }
        assert_eq!(caster_impact_overlay(Spell::Levioso), None);
    }

    #[test]
    fn move_bolts_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(move_bolts);
        s.initialize(&mut w);
    }

    #[test]
    fn predict_hits_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(predict_hits);
        s.initialize(&mut w);
    }

    /// trailer2: a bolt drawn passing through a body this frame is a contact, the nearest body
    /// first; one passing beside it (or short of it) is not, as the server's sweep decides.
    #[test]
    fn bolt_contact_follows_the_server_sweep() {
        let near = Vec3::new(0.0, 1.0, -4.0);
        let far = Vec3::new(0.0, 1.0, -8.0);
        let beside = Vec3::new(2.0, 1.0, -4.0);
        let (a, b) = (Vec3::new(0.0, 1.3, 0.0), Vec3::new(0.0, 1.3, -10.0));
        assert_eq!(bolt_contact(a, b, 0.15, &[far, near]), Some(1));
        assert_eq!(bolt_contact(a, b, 0.15, &[beside]), None);
        assert_eq!(bolt_contact(a, Vec3::new(0.0, 1.3, -2.0), 0.15, &[near]), None, "not there yet");
    }

    /// A bolt from in front, behind, the left and the right of a body facing -Z.
    #[test]
    fn hit_side_in_the_victims_frame() {
        let fwd = Vec3::NEG_Z;
        assert_eq!(hit_side(fwd, Vec3::Z), 0, "flying +Z: it came from the front");
        assert_eq!(hit_side(fwd, Vec3::NEG_Z), 1);
        assert_eq!(hit_side(fwd, Vec3::X), 2, "from -X: the left");
        assert_eq!(hit_side(fwd, Vec3::NEG_X), 3);
    }

    /// A predicted one-shot ends with the server's hit (already shown); a predicted hold lasts until
    /// the state shows its own or [`PREDICTED_HOLD_SECS`]; a block, a miss or a hit on someone else
    /// drops it.
    #[test]
    fn predicted_hits_meet_the_verdict() {
        let body = Entity::PLACEHOLDER;
        let mut p = PredictedHits::default();
        p.0.insert((7, 1), PredictedHit { target: 9, body, at: 0.0, hold: None });
        assert!(p.verdict(7, 1, Some(9)), "the hit we showed");
        assert!(!p.verdict(7, 1, Some(9)), "only once");
        p.0.insert((7, 2), PredictedHit { target: 9, body, at: 0.0, hold: None });
        assert!(!p.verdict(7, 2, None), "blocked: not a shown hit");
        assert!(p.0.is_empty());
        p.0.insert((7, 3), PredictedHit { target: 9, body, at: 0.0, hold: Some("status_levitated|hit_levioso") });
        assert!(p.verdict(7, 3, Some(9)));
        assert_eq!(p.hold_for(body, 0.5, false), Some("status_levitated|hit_levioso"), "held until the state shows it");
        assert_eq!(p.hold_for(body, 0.6, true), None, "the state's own hold takes over");
        assert!(p.0.is_empty());
        p.0.insert((7, 4), PredictedHit { target: 9, body, at: 0.0, hold: Some("status_frozen|hit_frozen") });
        assert!(!p.verdict(7, 4, Some(5)), "it hit someone else");
        assert_eq!(p.hold_for(body, 0.1, false), None);
        p.0.insert((7, 5), PredictedHit { target: 9, body, at: 0.0, hold: Some("status_frozen|hit_frozen") });
        assert_eq!(p.hold_for(body, PREDICTED_HOLD_SECS + 0.1, false), None, "no verdict in time: let go");
    }

    /// The biped set carries an overlay for every side `hit_overlay_dir` names first (HL's
    /// `Hu_Rct_Hit_Fwd/Bwd/Lft/Rht`, the stumbles, the knockdown from behind).
    #[test]
    fn biped_has_the_directional_reactions() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/animsets/biped.ron");
        let def: crate::anim::def::AnimSetDef = ron::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        // What the runtime plays: the first name of the `a|b|c` chain the set has.
        let resolve = |s: Spell, side: u8| crate::spellvfx::hit_overlay_dir(s, Some(side)).split('|').find(|n| def.overlays.iter().any(|o| o.name == *n));
        for s in [Spell::BasicCast, Spell::Diffindo, Spell::Stupefy] {
            let front = resolve(s, 0).unwrap_or_else(|| panic!("{s:?}: no front reaction"));
            for side in 1..4u8 {
                let r = resolve(s, side).unwrap_or_else(|| panic!("{s:?} side {side}: no reaction"));
                // Stupefy from the sides keeps HL's forward knockdown (no cut times for Lft/Rht yet).
                if !(s == Spell::Stupefy && side >= 2) {
                    assert_ne!(r, front, "{s:?} side {side} plays the front reaction");
                }
            }
        }
    }

    /// B0001 / G03: fire_local (now reading our CombatState for the wind-up interrupt) initialises.
    #[test]
    fn fire_local_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(fire_local);
        s.initialize(&mut w);
    }

    /// AU01: HL's reaction lines by what the spell does to the body, grunts by damage otherwise.
    #[test]
    fn reaction_lines_follow_the_effect() {
        use crate::spellvfx::react_line;
        assert!(react_line(Spell::Depulso, 20.0).starts_with("emote_react_knocked_airborne|"));
        assert!(react_line(Spell::Accio, 20.0).starts_with("emote_react_knocked_airborne|"));
        assert!(react_line(Spell::Levioso, 5.0).starts_with("emote_react_suspended_afraid|"));
        assert!(react_line(Spell::Glacius, 5.0).starts_with("emote_react_freeze|"));
        assert_eq!(react_line(Spell::BasicCast, 5.0), "emote_react_pain_grunt_tiny");
        assert_eq!(react_line(Spell::Confringo, 30.0), "emote_react_pain_grunt_big");
        // Every alternative chain ends on a grunt every humanoid bank voices.
        for s in [Spell::Depulso, Spell::Levioso, Spell::Glacius, Spell::Descendo, Spell::Flipendo] {
            assert!(react_line(s, 10.0).rsplit('|').next().unwrap().starts_with("emote_react_pain_grunt_"), "{s:?}");
        }
    }

    #[test]
    fn pain_voices_follow_hl_speakers() {
        use crate::spellvfx::{pain_grunt, pain_voice};
        assert_eq!(pain_voice(Some("goblin_assassin"), false), Some("dialogue_emote_goblin"));
        assert_eq!(pain_voice(Some("inferi"), false), Some("dialogue_emote_inferius"));
        assert_eq!(pain_voice(Some("dw_aoe"), false), Some("dialogue_emote_darkwizard"));
        assert_eq!(pain_voice(Some("rookwood"), false), Some("dialogue_emote_victorrookwood"));
        assert_eq!(pain_voice(Some("dw_wolf"), false), None);
        assert_eq!(pain_voice(None, true), Some("dialogue_emote_playerfemale"));
        assert_eq!(pain_grunt(5.0), "emote_react_pain_grunt_tiny");
        assert_eq!(pain_grunt(10.0), "emote_react_pain_grunt_short");
        assert_eq!(pain_grunt(30.0), "emote_react_pain_grunt_big");
    }
}

#[cfg(test)]
mod cast_gate_tests {
    use super::mode_cast_block;
    use shared::flight::MoveMode::*;

    #[test]
    fn on_foot_is_never_blocked_and_swimming_is_not_riding() {
        assert_eq!(mode_cast_block(Ground), None);
        assert_eq!(mode_cast_block(Swim), Some("not while swimming"));
        for m in [Broom, MountGround, MountFly] {
            assert_eq!(mode_cast_block(m), Some("not while riding"));
        }
    }
}

#[cfg(test)]
mod aim_origin_tests {
    use super::*;
    use shared::combat::{cast_origin, fire_origin};

    /// A caster strafing at a jog casts at a standing target 15 m ahead: the bolt from where it
    /// leaves the wand passes through the aim point; the press-time line misses it by about the
    /// caster's own wind-up travel. A still caster aims as before; an aim point behind the moved
    /// wand keeps the press line.
    #[test]
    fn strafing_cast_flies_through_the_aim_point() {
        let (pos, vel, delay) = (Vec3::new(0.0, 1.0, 0.0), Vec3::new(4.5, 0.0, 0.0), 0.333);
        let aim = Vec3::new(0.0, 1.35, -15.0);
        let press = (aim - cast_origin(pos, aim - pos)).normalize();
        let off = |dir: Vec3| {
            let o = fire_origin(pos, vel, dir, delay);
            let along = (aim - o).dot(dir);
            (aim - (o + dir * along)).length()
        };
        let dir = aim_from_fire_origin(aim, press, pos, vel, delay);
        assert!(off(press) > 1.3, "press line {:.2} m off", off(press));
        assert!(off(dir) < 0.05, "fire-origin line {:.2} m off", off(dir));
        // A still caster: the same line to within the wand tip's yaw (a few mm at the target).
        let still = aim_from_fire_origin(aim, press, pos, Vec3::ZERO, delay);
        assert!(still.angle_between(press) < 0.005, "still caster turned {:.4} rad", still.angle_between(press));
        // 3 m ahead, the caster running at it 12 m/s: the wand passes the point in the wind-up.
        let behind = Vec3::new(0.0, 1.35, -3.0);
        let p2 = (behind - cast_origin(pos, behind - pos)).normalize();
        assert_eq!(aim_from_fire_origin(behind, p2, pos, Vec3::new(0.0, 0.0, -12.0), delay), p2);
    }
}
