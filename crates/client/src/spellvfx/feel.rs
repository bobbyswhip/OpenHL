//! Spell feel G5 / G6 (2026-10-18, docs/design/combat-feel.md): what a landed, blocked or
//! perfectly timed spell feels like for the people in it, client-side only (no simulation time
//! changes: a shared world can't slow down).
//!
//! - **Impact shakes (G5).** HL's own Matinee shakes from `/Game/Data/CameraShakes/` (decoded from
//!   the install, [`hlassets::niagara::spells::camera_shake`]) on the local camera: a hit on us
//!   plays `BP_Impact_CamShake_Light` / `_Med` / `_Hard` by its weight (`_Splat` for Descendo's
//!   slam, `BP_Explosion_CamShake` for a blast), a block on our Protego `BP_Protego_CamShake`
//!   (`BP_Protego_Heavy_CamShake` when it breaks the shield), and our own bolt landing the light
//!   `BP_SpellImpact_Hitch_CamShake`. `OPENHL_SPELL_HIT_SHAKE=0` turns these off.
//! - **Hit-stop (G5).** The attacker's and the victim's animation clocks all but stop for a few
//!   frames ([`HitStop`] on [`crate::anim::AnimTimeScale`], the clock Arresto already uses), longer
//!   for a heavy hit. `OPENHL_SPELL_HIT_STOP=0` turns it off. The lengths are ours (HL's hit pause
//!   is native code; not in the cooked data).
//! - **Perfect block / dodge (G6).** Our own perfect Protego plays HL's parry shake
//!   (`BP_CamShake_Protego_Parry`) and briefly slows our own animation clock; a perfect dodge slows
//!   it too. Only our rig: everyone else's game runs on. `OPENHL_SPELL_PERFECT_FEEL=0` off.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;
use std::sync::OnceLock;

use bevy::{
    prelude::*,
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
};
use hlassets::niagara::spells::CameraShake;
use shared::combat::{Delivery, Effect, Spell};

use super::present::{ArrestoClock, CamShakes, shakes_enabled};

pub const SHAKE_LIGHT: &str = "/Game/Data/CameraShakes/BP_Impact_CamShake_Light";
pub const SHAKE_MED: &str = "/Game/Data/CameraShakes/BP_Impact_CamShake_Med";
pub const SHAKE_HARD: &str = "/Game/Data/CameraShakes/BP_Impact_CamShake_Hard";
pub const SHAKE_SPLAT: &str = "/Game/Data/CameraShakes/BP_Impact_CamShake_Splat";
pub const SHAKE_EXPLOSION: &str = "/Game/Data/CameraShakes/BP_Explosion_CamShake";
pub const SHAKE_PROTEGO: &str = "/Game/Data/CameraShakes/BP_Protego_CamShake";
pub const SHAKE_PROTEGO_HEAVY: &str = "/Game/Data/CameraShakes/BP_Protego_Heavy_CamShake";
pub const SHAKE_PARRY: &str = "/Game/Data/CameraShakes/BP_CamShake_Protego_Parry";
pub const SHAKE_HITCH: &str = "/Game/Data/CameraShakes/BP_SpellImpact_Hitch_CamShake";
pub const SHAKES: [&str; 9] = [SHAKE_LIGHT, SHAKE_MED, SHAKE_HARD, SHAKE_SPLAT, SHAKE_EXPLOSION, SHAKE_PROTEGO, SHAKE_PROTEGO_HEAVY, SHAKE_PARRY, SHAKE_HITCH];

/// Hit-stop lengths (s; ours) and the clock's speed during one.
pub const HIT_STOP_LIGHT_S: f32 = 0.04;
pub const HIT_STOP_HEAVY_S: f32 = 0.07;
pub const HIT_STOP_SCALE: f32 = 0.05;
/// A perfect block / dodge slows our own clock this much for this long (ours).
pub const PERFECT_SLOW_S: f32 = 0.12;
pub const PERFECT_SLOW_SCALE: f32 = 0.3;

fn env_on(key: &str) -> bool {
    !std::env::var(key).is_ok_and(|v| v.trim() == "0")
}

/// `OPENHL_SPELL_HIT_SHAKE=0`: no impact / block shakes for the local player.
pub fn hit_shake_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| env_on("OPENHL_SPELL_HIT_SHAKE"))
}

/// `OPENHL_SPELL_HIT_STOP=0`: no hit-stop.
pub fn hit_stop_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| env_on("OPENHL_SPELL_HIT_STOP"))
}

/// `OPENHL_SPELL_PERFECT_FEEL=0`: perfect blocks / dodges are only events again.
pub fn perfect_feel_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| env_on("OPENHL_SPELL_PERFECT_FEEL"))
}

/// What happened, for [`HitFeel`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeelKind {
    Hit,
    Blocked,
    PerfectBlock,
    PerfectDodge,
}

/// One combat moment for feel (written by `net::combat::play_fx` as it plays the event).
#[derive(Message, Clone, Copy, Debug, PartialEq)]
pub struct HitFeel {
    pub kind: FeelKind,
    pub spell: Spell,
    /// Damage dealt (a hit).
    pub amount: f32,
    /// The bodies (their render roots) involved, where drawn.
    pub victim: Option<Entity>,
    pub attacker: Option<Entity>,
    /// The local player is the victim / the attacker.
    pub local_victim: bool,
    pub local_attacker: bool,
}

/// A hit is "heavy" (the hard shake, the long hit-stop): a knockdown / blast / pull, or 20+ damage.
pub fn heavy(spell: Spell, amount: f32) -> bool {
    amount >= 20.0 || matches!(spell.def().effect, Effect::Push { .. } | Effect::Pull { .. } | Effect::Explode { .. } | Effect::Kill)
}

/// HL's shake for a hit of `spell` dealing `amount` on the local player.
pub fn impact_shake(spell: Spell, amount: f32) -> &'static str {
    match spell.def().effect {
        Effect::Explode { .. } => SHAKE_EXPLOSION,
        _ if spell == Spell::Descendo => SHAKE_SPLAT,
        _ if heavy(spell, amount) => SHAKE_HARD,
        _ if amount >= 10.0 => SHAKE_MED,
        _ => SHAKE_LIGHT,
    }
}

/// The hit-stop for a hit (s).
pub fn hit_stop_secs(spell: Spell, amount: f32) -> f32 {
    if heavy(spell, amount) { HIT_STOP_HEAVY_S } else { HIT_STOP_LIGHT_S }
}

/// HL's decoded shakes (loaded once in the background).
#[derive(Resource, Default)]
pub struct FeelShakes {
    task: Option<Task<HashMap<&'static str, CameraShake>>>,
    started: bool,
    pub shakes: HashMap<&'static str, CameraShake>,
}

/// An animation clock held slow on a body's rig for `left` s.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct HitStop {
    pub left: f32,
    pub scale: f32,
}

pub(super) fn build(app: &mut App) {
    app.add_message::<HitFeel>().init_resource::<FeelShakes>().add_systems(Update, (load_shakes, apply_feel, run_hit_stops).chain());
}

fn load_shakes(mut s: ResMut<FeelShakes>) {
    if !s.started {
        s.started = true;
        if !(hit_shake_enabled() || perfect_feel_enabled()) {
            return;
        }
        s.task = Some(AsyncComputeTaskPool::get().spawn(async move {
            let mut out = HashMap::new();
            if let Ok(p) = crate::world::direct::shared_provider() {
                for path in SHAKES {
                    match hlassets::niagara::spells::camera_shake(&p, path) {
                        Some(sh) => {
                            out.insert(path, sh);
                        }
                        None => warn!("spellvfx: feel: no camera shake {path}"),
                    }
                }
            }
            out
        }));
        return;
    }
    if let Some(t) = s.task.as_mut()
        && let Some(shakes) = block_on(future::poll_once(t))
    {
        info!("spellvfx: feel: {} of HL's impact / Protego shakes loaded", shakes.len());
        s.shakes = shakes;
        s.task = None;
    }
}

/// Starts `body`'s hit-stop (the longer of a running one and this one).
fn stop(commands: &mut Commands, stops: &mut Query<&mut HitStop>, body: Entity, secs: f32, scale: f32) {
    match stops.get_mut(body) {
        Ok(mut h) => {
            h.left = h.left.max(secs);
            h.scale = h.scale.min(scale);
        }
        Err(_) => {
            commands.entity(body).try_insert(HitStop { left: secs, scale });
        }
    }
}

fn apply_feel(mut commands: Commands, mut events: MessageReader<HitFeel>, lib: Res<FeelShakes>, mut cam: ResMut<CamShakes>, mut stops: Query<&mut HitStop>) {
    for ev in events.read() {
        let mut shake = |path: &str, scale: f32| {
            if shakes_enabled()
                && let Some(s) = lib.shakes.get(path)
            {
                cam.start(s, scale);
                // Verification trail (rare: only moments that involve us).
                info!("spellvfx: feel: {:?} {} ({:.0} hp): {} ({:.2} s, pitch {:.2}°)", ev.kind, ev.spell.name(), ev.amount, path.rsplit('/').next().unwrap_or(path), s.duration, s.rot[0].0);
            }
        };
        match ev.kind {
            FeelKind::Hit => {
                if hit_shake_enabled() {
                    if ev.local_victim {
                        shake(impact_shake(ev.spell, ev.amount), 1.0);
                    } else if ev.local_attacker && matches!(ev.spell.def().delivery, Delivery::Projectile { .. } | Delivery::Cone { .. }) {
                        shake(SHAKE_HITCH, 1.0);
                    }
                }
                if hit_stop_enabled() && (ev.local_victim || ev.local_attacker || ev.victim.is_some()) {
                    let secs = hit_stop_secs(ev.spell, ev.amount);
                    for b in [ev.victim, ev.attacker].into_iter().flatten() {
                        stop(&mut commands, &mut stops, b, secs, HIT_STOP_SCALE);
                    }
                }
            }
            FeelKind::Blocked if ev.local_victim && hit_shake_enabled() => {
                shake(if ev.spell.def().breaks_protego { SHAKE_PROTEGO_HEAVY } else { SHAKE_PROTEGO }, 1.0);
            }
            FeelKind::PerfectBlock | FeelKind::PerfectDodge if ev.local_victim && perfect_feel_enabled() => {
                if ev.kind == FeelKind::PerfectBlock {
                    shake(SHAKE_PARRY, 1.0);
                }
                if let Some(b) = ev.victim {
                    stop(&mut commands, &mut stops, b, PERFECT_SLOW_S, PERFECT_SLOW_SCALE);
                }
            }
            _ => {}
        }
    }
}

/// Holds each stopped body's rig clock(s) slow, then gives them back (Arresto's own clock, when it
/// runs on the same body, keeps its say).
fn run_hit_stops(
    mut commands: Commands,
    time: Res<Time>,
    mut q: Query<(Entity, &mut HitStop)>,
    children: Query<&Children>,
    sms: Query<(), With<crate::anim::AnimSm>>,
    arrested: Query<(), With<ArrestoClock>>,
) {
    let dt = time.delta_secs();
    for (body, mut h) in &mut q {
        h.left -= dt;
        let done = h.left <= 0.0;
        if !arrested.contains(body) {
            for e in std::iter::once(body).chain(children.iter_descendants(body)).filter(|e| sms.contains(*e)) {
                if done {
                    commands.entity(e).try_remove::<crate::anim::AnimTimeScale>();
                } else {
                    commands.entity(e).try_insert(crate::anim::AnimTimeScale(h.scale));
                }
            }
        }
        if done {
            commands.entity(body).try_remove::<HitStop>();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HL's shake classes by the weight of the hit.
    #[test]
    fn shakes_follow_the_hit() {
        assert_eq!(impact_shake(Spell::BasicCast, 5.0), SHAKE_LIGHT);
        assert_eq!(impact_shake(Spell::BasicCast, 10.0), SHAKE_MED);
        assert_eq!(impact_shake(Spell::Depulso, 10.0), SHAKE_HARD, "a knockback");
        assert_eq!(impact_shake(Spell::Confringo, 30.0), SHAKE_EXPLOSION);
        assert_eq!(impact_shake(Spell::Descendo, 6.0), SHAKE_SPLAT);
        assert!(hit_stop_secs(Spell::Depulso, 10.0) > hit_stop_secs(Spell::BasicCast, 5.0));
        assert!(SHAKES.iter().all(|p| p.starts_with("/Game/Data/CameraShakes/")));
    }

    /// The feel systems (hit-stop next to Arresto's clock) initialise.
    #[test]
    fn feel_systems_initialise() {
        let mut w = World::new();
        let mut a = IntoSystem::into_system(apply_feel);
        a.initialize(&mut w);
        let mut b = IntoSystem::into_system(run_hit_stops);
        b.initialize(&mut w);
        let mut c = IntoSystem::into_system(load_shakes);
        c.initialize(&mut w);
    }

    /// A hit-stop holds the rig clock, then hands it back.
    #[test]
    fn hit_stop_runs_out() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_systems(Update, run_hit_stops);
        let body = app.world_mut().spawn(HitStop { left: 0.05, scale: HIT_STOP_SCALE }).id();
        app.update();
        assert!(app.world().get::<HitStop>(body).is_some());
        std::thread::sleep(std::time::Duration::from_millis(80));
        app.update();
        app.update();
        assert!(app.world().get::<HitStop>(body).is_none(), "ended");
    }
}
