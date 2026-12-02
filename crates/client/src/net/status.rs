//! Spell gameplay, client side (docs/design/spell-gameplay.md): what a spell is doing to a body,
//! shown with HL's own reaction animations, from the replicated `CombatState` alone (so late
//! joiners and every client see the same thing).
//!
//! - [`status_hold`]: the held reaction overlay for a body now (HL's `ABL_Levitated_Start` →
//!   `_Loop`, `ABL_HitAccio`, `ABL_HitFreeze`, `ABL_HitPetrificus` → `_Loop`, Crucio's writhe,
//!   Descendo's ground slam, Depulso's send), used by `net::combat::body_state`.
//! - [`StatusEdges`]: the one-shot that ends a hold (Levitate land, frozen shake-off, Petrificus
//!   end, Crucio end, Accio splat, send splat + get-up) and the edge-only reactions (disarmed,
//!   Flipendo's flip), plus [`StatusEdge`] messages for the presentation agent's status VFX.
//!
//! `OPENHL_STATUS_ANIMS=0` turns the held reactions off (the pre-2026-10-15 one-shot hit
//! reactions only).

use std::collections::HashMap;

use bevy::prelude::*;
use shared::combat::{CombatState, Spell, Status, StatusSet};

/// A status started (`on`) or ended on a body: for status VFX (levitate glow, Glacius ice,
/// Petrificus bind, Crucio, Imperius aura, burning, transformation). Written once per change by
/// `net::combat::body_state`.
#[derive(Message, Clone, Copy, Debug, PartialEq)]
pub struct StatusEdge {
    /// The body's visual root (the local player, a remote avatar or an enemy's avatar).
    pub body: Entity,
    /// The body's `PlayerId`.
    pub id: u64,
    pub status: Status,
    pub on: bool,
    /// The spell behind it, when the state names one (`CombatState::react_spell` / `control_spell`).
    pub spell: Option<Spell>,
    pub pos: Vec3,
}

/// On every body visual (the local player, remote players' and enemies' avatars, NPCs): what kind
/// of target it is, for HL's per-class hit effects (Incendio's actor blast, Glacius' ice per class).
/// Read it on the `body` entity a hit / impact effect is played on. `kind` is the creature art key
/// (`None` for players and NPCs). Kept by [`tag_hit_class`].
#[derive(Component, Clone, Debug, PartialEq)]
pub struct HitClass {
    pub class: shared::combat::VictimClass,
    pub kind: Option<String>,
    pub npc: bool,
}

/// Puts [`HitClass`] on body visuals that lack it.
pub fn tag_hit_class(
    mut commands: Commands,
    me: Query<Entity, (With<crate::camera::LocalPlayer>, Without<HitClass>)>,
    avatars: Query<(Entity, &super::avatar::RemoteAvatar), Without<HitClass>>,
    data: Query<(Option<&shared::enemy::Creature>, Has<shared::net::Npc>)>,
) {
    use shared::combat::VictimClass;
    for e in &me {
        commands.entity(e).try_insert(HitClass { class: VictimClass::Player, kind: None, npc: false });
    }
    for (av, a) in &avatars {
        let Ok((creature, npc)) = data.get(a.data) else { continue };
        let c = match (creature, npc) {
            (Some(c), _) => HitClass { class: shared::combat::victim_class_of_kind(&c.kind), kind: Some(c.kind.clone()), npc: false },
            (None, true) => HitClass { class: VictimClass::Character, kind: None, npc: true },
            (None, false) => HitClass { class: VictimClass::Player, kind: None, npc: false },
        };
        commands.entity(av).try_insert(c);
    }
}

/// The spell whose HL status effect (`spellvfx::SpellStatusFx`) shows a status, if any: Levioso's
/// float, Glacius' ice, Petrificus' bind, Crucio's curse, Imperius, Transformation, Arresto, burning
/// (Incendio's), Accio's pull, Descendo's slam, Expelliarmus' disarm. (Crucio's writhe, stuns, slows
/// and knock-backs show through the reaction clips.)
pub fn status_fx_spell(s: Status) -> Option<Spell> {
    Some(match s {
        Status::Levitated => Spell::Levioso,
        Status::Frozen => Spell::Glacius,
        Status::Petrified => Spell::Petrificus,
        Status::Cursed => Spell::Crucio,
        Status::Imperiused => Spell::Imperio,
        Status::Transformed => Spell::Transformation,
        Status::Arrested => Spell::ArrestoMomentum,
        Status::Burning => Spell::Incendio,
        Status::Pulled => Spell::Accio,
        Status::Slammed => Spell::Descendo,
        Status::Disarmed => Spell::Expelliarmus,
        // Disillusionment's self-cast `Status` stage (`DisillusionmentFX2`, its SkinFX: the
        // desaturated, refracting body). Missing before 2026-10-15, so the caster's body never got
        // its skin layer. `OPENHL_DISILLUSION_STATUS_FX=0`: not shown (the RC look).
        Status::Stealthed if disillusion_status_fx() => Spell::Disillusionment,
        _ => return None,
    })
}

/// [`status_fx_spell`] for this body's state: burning set by Confringo (HL's Confringo sets
/// humanoids and creatures alight) shows Confringo's own `TargetAttached` fire, not Incendio's
/// (`OPENHL_SPELLVFX_AFFECT_TARGET=0`: always Incendio's, as before).
pub fn status_fx_spell_in(st: &CombatState, s: Status) -> Option<Spell> {
    match s {
        Status::Burning if affect_target_enabled() && st.react_spell == Spell::Confringo as u8 => Some(Spell::Confringo),
        _ => status_fx_spell(s),
    }
}

/// Spells whose HL `AffectTargetFX2` (the effect left on the target) no replicated status shows,
/// so a landed hit plays it on the victim for the spell's effect time: Depulso's
/// `Depulso_AttachToTarget`, Flipendo's `Flip_TargetAttached`, Confringo's `Confringo_TargetAttached`,
/// Incendio's `TargetAttached` (a player never burns, so no `Burning` status plays it), the Ancient
/// Magic finisher's Cascade body blast. Spells with a status (Levioso, Accio, Glacius, ...) play
/// theirs from [`status_fx_spell`]. `OPENHL_SPELLVFX_AFFECT_TARGET=0`: none on hit (the RC45 look).
pub fn affect_on_hit(spell: Spell) -> bool {
    affect_target_enabled() && matches!(spell, Spell::Depulso | Spell::Flipendo | Spell::Confringo | Spell::Incendio | Spell::AncientFinisher)
}

pub fn affect_target_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SPELLVFX_AFFECT_TARGET").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_DISILLUSION_STATUS_FX=0`: the stealth status plays no Disillusionment status effect.
pub fn disillusion_status_fx() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_DISILLUSION_STATUS_FX").is_ok_and(|v| v.trim() == "0"))
}

/// How long `s` has left on this body (s), when the state says.
pub fn status_secs_left(st: &CombatState, s: Status, tick: u32) -> Option<f32> {
    let until = match s {
        Status::Levitated | Status::Frozen | Status::Arrested => st.control_until,
        Status::Petrified | Status::Pulled | Status::Slammed | Status::Tortured => st.react_until.max(st.stun_until),
        Status::Cursed => st.curse_until,
        Status::Imperiused => st.imperio_until,
        Status::Transformed => st.transformed_until,
        Status::Burning => st.burn_until,
        Status::Disarmed => st.disarm_until,
        Status::Stealthed => st.stealth_until,
        _ => return None,
    };
    (until > tick).then(|| (until - tick) as f32 / shared::movement::TICK_HZ as f32)
}

/// `OPENHL_STATUS_ON_TIMELINE=0`: a remote body's statuses and shield show as soon as its state
/// arrives (before 2026-10-28), not when the render timeline reaches the tick they began.
pub fn status_timeline_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_STATUS_ON_TIMELINE").is_ok_and(|v| v.trim() == "0"))
}

/// A remote body's state as it was at render tick `tick` (multiplayer parity): replicated state
/// reaches a client about one interpolation delay before that client draws the body at that
/// moment, so a Levioso hit used to lift (aura, reaction clip) a body ~100 ms, ~10 m of bolt,
/// before the bolt reached it on every observer's screen. A spell reaction or control hold that
/// began after `tick` is left out until the timeline reaches it, and the shield follows
/// `CombatState::protego_at`.
pub fn as_of(st: &CombatState, tick: u32) -> CombatState {
    if !status_timeline_enabled() {
        return *st;
    }
    let mut v = *st;
    if v.react_since > tick {
        v.react_spell = 0;
        v.react_until = 0;
    }
    if v.control_since > tick {
        v.control_until = 0;
        v.control_spell = 0;
    }
    v.protego = st.protego_at(tick);
    v
}

/// The tick status `s` began on this body, when the state says (for a late view's phase and the
/// status's shared seed).
pub fn status_since(st: &CombatState, s: Status) -> Option<u32> {
    let t = match s {
        Status::Levitated | Status::Frozen | Status::Arrested => st.control_since,
        Status::Petrified | Status::Pulled | Status::Slammed | Status::Tortured => st.react_since,
        Status::Disarmed if st.react_spell == Spell::Expelliarmus as u8 => st.react_since,
        Status::Burning if matches!(Spell::from_u8(st.react_spell), Some(Spell::Incendio | Spell::Confringo)) => st.react_since,
        _ => return None,
    };
    (t != 0).then_some(t)
}

/// Seconds status `s` has been on at `tick` (0 when the state doesn't say).
pub fn status_elapsed(st: &CombatState, s: Status, tick: u32) -> f32 {
    status_since(st, s).map_or(0.0, |t| tick.saturating_sub(t) as f32 / shared::movement::TICK_HZ as f32)
}

/// Held reactions on (the default) unless `OPENHL_STATUS_ANIMS=0`.
pub fn status_anims_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("OPENHL_STATUS_ANIMS").map_or(true, |v| v != "0");
        if !on {
            warn!("combat: OPENHL_STATUS_ANIMS=0: spell status reactions are not held (one-shot hit reactions only)");
        }
        on
    })
}

/// The held reaction overlay for a body at `tick` (`a|b` fallbacks for sets without HL's clip).
/// Knocked out wins (Avada Kedavra's death, else the knockdown hold), then the spell holds.
pub fn status_hold(st: &CombatState, tick: u32) -> Option<&'static str> {
    if st.knocked_out(tick) {
        return Some(if st.react_spell == Spell::AvadaKedavra as u8 { "status_dead|ko" } else { "ko" });
    }
    if !status_anims_on() {
        return None;
    }
    let react = st.reacting_to(tick);
    Some(if st.has(Status::Levitated, tick) {
        "status_levitated|hit_levioso"
    } else if st.has(Status::Frozen, tick) {
        "status_frozen|hit_frozen"
    } else if st.has(Status::Petrified, tick) {
        "status_petrified|hit_petrificus"
    } else if st.has(Status::Tortured, tick) {
        "status_tortured|hit_knockdown"
    } else if st.has(Status::Pulled, tick) {
        "status_pulled|hit_accio"
    } else if st.has(Status::Slammed, tick) {
        "status_slammed|hit_descendo"
    } else if st.has(Status::KnockedBack, tick) && matches!(react, Some(Spell::Depulso | Spell::AncientThrow)) {
        "status_sent|hit_knockdown"
    } else if react == Some(Spell::Levioso) && st.stunned(tick) {
        // A Levioso that could not lift its target (a troll, server `combat::LIFT_SIZE_LIMIT`):
        // dazed on its feet (HL `Trl_Rct_Dazed_*`).
        "status_dazed"
    } else {
        return None;
    })
}

/// The one-shot that ends a hold (`from` = the hold that just ended).
pub fn hold_end(from: &str) -> Option<&'static str> {
    Some(match from.split('|').next()? {
        "status_levitated" => "status_levitate_land|land",
        "status_frozen" => "status_frozen_end",
        "status_petrified" => "status_petrified_end",
        "status_tortured" => "status_tortured_end",
        "status_pulled" => "status_pulled_land",
        "status_slammed" => "status_slammed_end",
        "status_sent" => "status_sent_land|hit_splat",
        "status_dazed" => "status_dazed_end",
        _ => return None,
    })
}

/// Spells whose hit reaction is a held status (the one-shot `hit_*` overlay is skipped for them:
/// a one-shot started over a hold would end it).
pub fn held_reaction(spell: Spell) -> bool {
    status_anims_on() && matches!(spell, Spell::Levioso | Spell::Glacius | Spell::Petrificus | Spell::Crucio | Spell::Accio | Spell::Descendo | Spell::Depulso | Spell::AncientThrow)
}

/// The hold [`status_hold`] will show once a hit by `spell` reaches this client's timeline: a
/// predicted hit (`net::combat::predict_hits`) holds it from the frame the bolt is drawn reaching
/// the body, so the reaction starts on impact instead of an input lead + interpolation delay later.
pub fn predicted_hold(spell: Spell) -> Option<&'static str> {
    if !held_reaction(spell) {
        return None;
    }
    Some(match spell {
        Spell::Levioso => "status_levitated|hit_levioso",
        Spell::Glacius => "status_frozen|hit_frozen",
        Spell::Petrificus => "status_petrified|hit_petrificus",
        Spell::Crucio => "status_tortured|hit_knockdown",
        Spell::Accio => "status_pulled|hit_accio",
        Spell::Descendo => "status_slammed|hit_descendo",
        Spell::Depulso | Spell::AncientThrow => "status_sent|hit_knockdown",
        _ => return None,
    })
}

/// Per-body memory for the edges.
#[derive(Default)]
pub struct StatusEdges {
    last: HashMap<Entity, Last>,
}

#[derive(Default, Clone, Copy)]
struct Last {
    hold: Option<&'static str>,
    react_since: u32,
    statuses: StatusSet,
}

impl StatusEdges {
    /// This frame's edges for `body`: (a one-shot to play, statuses that changed).
    pub fn update(&mut self, body: Entity, st: &CombatState, tick: u32, hold: Option<&'static str>) -> (Option<&'static str>, Vec<(Status, bool)>) {
        let prev = self.last.get(&body).copied().unwrap_or_default();
        let now = st.statuses(tick);
        let mut play = None;
        if prev.hold != hold
            && let Some(was) = prev.hold
            && hold.is_none()
            && !st.knocked_out(tick)
        {
            play = hold_end(was);
        }
        // Edge-only reactions: a fresh Expelliarmus disarm, a fresh Flipendo flip.
        if st.react_since != prev.react_since && st.react_since != 0 && status_anims_on() && hold.is_none() {
            match Spell::from_u8(st.react_spell) {
                Some(Spell::Expelliarmus) => play = Some("status_disarmed|hit_stumble"),
                Some(Spell::Flipendo) => play = Some("status_flipped|hit_splat"),
                _ => {}
            }
        }
        let changed = Status::ALL.into_iter().filter(|s| now.contains(*s) != prev.statuses.contains(*s)).map(|s| (s, now.contains(s))).collect();
        self.last.insert(body, Last { hold, react_since: st.react_since, statuses: now });
        (play, changed)
    }

    /// Forget bodies that are gone.
    pub fn retain(&mut self, alive: impl Fn(Entity) -> bool) {
        self.last.retain(|e, _| alive(*e));
    }
}

/// The spell behind a status, for [`StatusEdge::spell`].
pub fn status_spell(st: &CombatState, s: Status) -> Option<Spell> {
    match s {
        Status::Levitated | Status::Frozen | Status::Arrested => Spell::from_u8(st.control_spell),
        Status::Cursed => Some(Spell::Crucio),
        Status::Imperiused => Some(Spell::Imperio),
        Status::Transformed => Some(Spell::Transformation),
        Status::Burning => None,
        _ => Spell::from_u8(st.react_spell),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::combat::ticks;

    #[test]
    fn holds_follow_the_state() {
        let t = 1000;
        let lifted = CombatState { control_spell: Spell::Levioso as u8, control_since: t, control_until: t + 180, stun_until: t + 180, ..default() };
        assert_eq!(status_hold(&lifted, t + 1), Some("status_levitated|hit_levioso"));
        assert_eq!(status_hold(&lifted, t + 181), None);
        let frozen = CombatState { control_spell: Spell::Glacius as u8, control_until: t + 180, stun_until: t + 180, react_spell: Spell::Glacius as u8, react_until: t + 180, ..default() };
        assert_eq!(status_hold(&frozen, t + 1), Some("status_frozen|hit_frozen"));
        let sent = CombatState { knock_until: t + 48, stun_until: t + 48, react_spell: Spell::Depulso as u8, react_until: t + 48, ..default() };
        assert_eq!(status_hold(&sent, t + 1), Some("status_sent|hit_knockdown"));
        let flipped = CombatState { react_spell: Spell::Flipendo as u8, ..sent };
        assert_eq!(status_hold(&flipped, t + 1), None, "Flipendo plays its flip once");
        let dead = CombatState { ko_until: t + 300, react_spell: Spell::AvadaKedavra as u8, react_until: t + 300, ..default() };
        assert_eq!(status_hold(&dead, t + 1), Some("status_dead|ko"));
        assert_eq!(status_hold(&CombatState { ko_until: t + 300, ..default() }, t + 1), Some("ko"));
        assert_eq!(status_hold(&CombatState::default(), t), None);
        // A troll hit by Levioso (too big to lift): dazed on its feet, then HL's dazed end.
        let dazed = CombatState { stun_until: t + 210, react_spell: Spell::Levioso as u8, react_since: t, react_until: t + 210, ..default() };
        assert_eq!(status_hold(&dazed, t + 1), Some("status_dazed"));
        assert_eq!(status_hold(&dazed, t + 211), None);
        assert_eq!(hold_end("status_dazed"), Some("status_dazed_end"));
    }

    #[test]
    fn edges_end_holds_and_report_statuses() {
        let mut e = StatusEdges::default();
        let body = Entity::PLACEHOLDER;
        let t = 1000;
        let lifted = CombatState { control_spell: Spell::Levioso as u8, control_since: t, control_until: t + 180, stun_until: t + 180, react_spell: Spell::Levioso as u8, react_since: t, react_until: t + 180, ..default() };
        let (play, changed) = e.update(body, &lifted, t + 1, status_hold(&lifted, t + 1));
        assert_eq!(play, None);
        assert!(changed.contains(&(Status::Levitated, true)) && changed.contains(&(Status::Stunned, true)));
        let (play, _) = e.update(body, &lifted, t + 2, status_hold(&lifted, t + 2));
        assert_eq!(play, None, "nothing while it holds");
        let (play, changed) = e.update(body, &lifted, t + ticks(3.0) + 1, status_hold(&lifted, t + ticks(3.0) + 1));
        assert_eq!(play, Some("status_levitate_land|land"));
        assert!(changed.contains(&(Status::Levitated, false)));
        // A fresh disarm plays HL's disarmed stumble once.
        let disarmed = CombatState { disarm_until: t + 500, react_spell: Spell::Expelliarmus as u8, react_since: t + 400, react_until: t + 460, ..default() };
        assert_eq!(e.update(body, &disarmed, t + 401, None).0, Some("status_disarmed|hit_stumble"));
        assert_eq!(e.update(body, &disarmed, t + 402, None).0, None);
        assert_eq!(status_spell(&disarmed, Status::Disarmed), Some(Spell::Expelliarmus));
    }

    #[test]
    fn held_reactions_skip_one_shots() {
        assert!(held_reaction(Spell::Levioso) && held_reaction(Spell::Accio) && !held_reaction(Spell::BasicCast) && !held_reaction(Spell::Flipendo));
        for h in ["status_levitated|hit_levioso", "status_frozen|hit_frozen", "status_petrified|hit_petrificus", "status_pulled|hit_accio", "status_slammed|hit_descendo", "status_sent|hit_knockdown", "status_tortured|hit_knockdown"] {
            assert!(hold_end(h).is_some(), "{h}");
        }
    }

    /// A predicted hold is the hold the server's state shows for the same spell (so the real one
    /// takes over without restarting the clip), for every held-reaction spell and no other.
    #[test]
    fn predicted_holds_match_the_state_holds() {
        let t = 1000;
        for s in Spell::ALL {
            assert_eq!(predicted_hold(s).is_some(), held_reaction(s), "{s:?}");
        }
        if !status_anims_on() {
            return;
        }
        let lifted = CombatState { control_spell: Spell::Levioso as u8, control_since: t, control_until: t + 180, stun_until: t + 180, react_spell: Spell::Levioso as u8, react_since: t, react_until: t + 180, ..default() };
        assert_eq!(predicted_hold(Spell::Levioso), status_hold(&lifted, t + 1));
        let frozen = CombatState { control_spell: Spell::Glacius as u8, control_until: t + 180, stun_until: t + 180, react_spell: Spell::Glacius as u8, react_until: t + 180, ..default() };
        assert_eq!(predicted_hold(Spell::Glacius), status_hold(&frozen, t + 1));
        let sent = CombatState { knock_until: t + 48, stun_until: t + 48, react_spell: Spell::Depulso as u8, react_until: t + 48, ..default() };
        assert_eq!(predicted_hold(Spell::Depulso), status_hold(&sent, t + 1));
        let pulled = CombatState { knock_until: t + 40, stun_until: t + 40, react_spell: Spell::Accio as u8, react_until: t + 40, ..default() };
        assert_eq!(predicted_hold(Spell::Accio), status_hold(&pulled, t + 1));
        let petrified = CombatState { stun_until: t + 120, react_spell: Spell::Petrificus as u8, react_until: t + 120, ..default() };
        assert_eq!(predicted_hold(Spell::Petrificus), status_hold(&petrified, t + 1));
        let slammed = CombatState { knock_until: t + 40, stun_until: t + 120, react_spell: Spell::Descendo as u8, react_until: t + 120, ..default() };
        assert_eq!(predicted_hold(Spell::Descendo), status_hold(&slammed, t + 1));
    }

    #[test]
    fn status_fx_mapping_and_time_left() {
        assert_eq!(status_fx_spell(Status::Burning), Some(Spell::Incendio));
        assert_eq!(status_fx_spell(Status::Stunned), None);
        let st = CombatState { curse_until: 1000 + 120, ..default() };
        assert_eq!(status_secs_left(&st, Status::Cursed, 1000), Some(2.0));
        assert_eq!(status_secs_left(&st, Status::Cursed, 1200), None);
        // Disillusionment's stealth plays its status effect (its SkinFX) for the time left.
        if disillusion_status_fx() {
            assert_eq!(status_fx_spell(Status::Stealthed), Some(Spell::Disillusionment));
        }
        let hidden = CombatState { stealth_until: 1000 + 60, ..default() };
        assert_eq!(status_secs_left(&hidden, Status::Stealthed, 1000), Some(60.0 / shared::movement::TICK_HZ as f32));
        assert_eq!(shared::combat::victim_class_of_kind("darkwizard"), shared::combat::VictimClass::Character);
        assert_eq!(shared::combat::victim_class_of_kind("troll"), shared::combat::VictimClass::Creature);
    }

    /// Confringo's burning shows Confringo's attachment; the on-hit AffectTarget list covers the
    /// spells no status shows and none that has one.
    #[test]
    fn affect_target_triggers() {
        let confringo = CombatState { burn_until: 2000, react_spell: Spell::Confringo as u8, ..default() };
        let incendio = CombatState { burn_until: 2000, react_spell: Spell::Incendio as u8, ..default() };
        if affect_target_enabled() {
            assert_eq!(status_fx_spell_in(&confringo, Status::Burning), Some(Spell::Confringo));
            assert!(affect_on_hit(Spell::Depulso) && affect_on_hit(Spell::Flipendo) && affect_on_hit(Spell::Confringo));
        }
        assert_eq!(status_fx_spell_in(&incendio, Status::Burning), Some(Spell::Incendio));
        assert_eq!(status_fx_spell_in(&incendio, Status::Levitated), Some(Spell::Levioso));
        for s in [Spell::Levioso, Spell::Accio, Spell::Glacius, Spell::Descendo, Spell::BasicCast] {
            assert!(!affect_on_hit(s), "{s:?} has a status or no AffectTarget");
        }
    }

    /// Multiplayer parity: a remote body's reaction / hold / shield that began after the render
    /// tick waits for it; one that began before shows (with its phase).
    #[test]
    fn remote_state_follows_the_render_timeline() {
        let t = 1000;
        let lifted = CombatState { control_spell: Spell::Levioso as u8, control_since: t + 6, control_until: t + 186, stun_until: t + 186, react_spell: Spell::Levioso as u8, react_since: t + 6, react_until: t + 186, ..default() };
        if status_timeline_enabled() {
            assert!(!as_of(&lifted, t).has(Status::Levitated, t), "the bolt has not landed on this client's timeline yet");
            assert_eq!(status_hold(&as_of(&lifted, t), t), None);
            let shield = CombatState { protego: true, protego_tick: t + 4, ..default() };
            assert!(!as_of(&shield, t).protego && as_of(&shield, t + 4).protego);
            let lowered = CombatState { protego: false, protego_tick: t + 4, ..default() };
            assert!(as_of(&lowered, t).protego && !as_of(&lowered, t + 5).protego);
        }
        assert!(as_of(&lifted, t + 6).has(Status::Levitated, t + 6));
        assert_eq!(status_since(&lifted, Status::Levitated), Some(t + 6));
        assert!((status_elapsed(&lifted, Status::Levitated, t + 66) - 1.0).abs() < 1e-5);
        assert_eq!(status_elapsed(&CombatState { stealth_until: t + 60, ..default() }, Status::Stealthed, t), 0.0);
        assert!(CombatState { protego: true, ..default() }.protego_at(0), "never stamped: as replicated");
    }

    #[test]
    fn tag_hit_class_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(tag_hit_class);
        s.initialize(&mut w);
    }
}
