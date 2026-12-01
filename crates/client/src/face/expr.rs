//! Which of HL's facial state/emotion clips a character's face shows, derived on each client from
//! state that is already replicated (no new network data): `CombatState` (KO, statuses, the last
//! hit, the Basic Cast chain, Protego), `Vitals` (how hard the hit was), `Social` (emotes) and the
//! body's `Locomotion` mode (broom / mount flight, swimming). HL picks these clips in `ABP_CC_Facial`
//! from the same kinds of state; the clip choice and timings below are ours.

use shared::combat::{CombatState, Status, Vitals};

use super::clips::ClipId;

/// A hit's pain face lasts this long (s).
pub const PAIN_S: f32 = 0.9;
/// A cast's effort face (s).
pub const CAST_S: f32 = 0.6;
/// An emote's emotion (s).
pub const EMOTE_S: f32 = 3.0;
/// Combat face for this long after the last hit taken or cast (s).
pub const COMBAT_S: f32 = 8.0;
/// A hit costing at least this much health is a heavy one (`Pain_High`).
pub const HEAVY_HIT_HP: f32 = 15.0;
/// Cross-fade in / out (s).
pub const FADE_IN_S: f32 = 0.15;
pub const FADE_OUT_S: f32 = 0.3;

/// The emotion an emote shows (`shared::social::EMOTES` by name).
pub fn emote_clip(id: u8) -> Option<ClipId> {
    Some(match shared::social::emote(id)?.name {
        "wave" | "greet" | "clap" | "dance" => ClipId::Happy,
        "cheer" | "celebrate" => ClipId::Delight,
        "laugh" => ClipId::Amusement,
        "bow" => ClipId::Trust,
        "salute" => ClipId::Valor,
        "taunt" => ClipId::Angry,
        _ => return None,
    })
}

/// What one character is doing, as the face needs it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Signals {
    pub ko: bool,
    /// Crucio / burning.
    pub writhing: bool,
    /// Knocked back, slammed, pulled, lifted, frozen or petrified.
    pub shocked: bool,
    pub stunned: bool,
    /// Seconds since the last hit taken (`f32::INFINITY`: none seen), its sequence number and weight.
    pub since_hit: f32,
    pub hit_seq: u32,
    pub heavy_hit: bool,
    pub since_cast: f32,
    pub protego: bool,
    pub flying: bool,
    pub swimming: bool,
    /// The emote playing: its clip, seconds since it started and its sequence number.
    pub emote: Option<(ClipId, f32, u8)>,
}

impl Signals {
    pub fn idle() -> Self {
        Self { since_hit: f32::INFINITY, since_cast: f32::INFINITY, ..Default::default() }
    }
}

/// The clip the face wants now and a key that restarts it when it changes (a new hit, a new emote).
pub fn desire(s: &Signals) -> Option<(ClipId, u32)> {
    if s.ko {
        return Some((ClipId::Death, 0));
    }
    if s.writhing {
        return Some((ClipId::PainHigh, 0));
    }
    if s.since_hit < PAIN_S {
        return Some((if s.heavy_hit { ClipId::PainHigh } else { ClipId::PainLow }, s.hit_seq));
    }
    if s.shocked {
        return Some((ClipId::Shock, 0));
    }
    if s.stunned {
        return Some((ClipId::PainLow, 0));
    }
    if let Some((clip, t, seq)) = s.emote
        && t < EMOTE_S
    {
        return Some((clip, 1000 + seq as u32));
    }
    if s.since_cast < CAST_S {
        return Some((ClipId::Exertion, 0));
    }
    if s.protego {
        return Some((ClipId::Determination, 0));
    }
    if s.flying {
        return Some((ClipId::Flight, 0));
    }
    if s.swimming {
        return Some((ClipId::Swim, 0));
    }
    if s.since_hit.min(s.since_cast) < COMBAT_S {
        return Some((ClipId::Cmbt, 0));
    }
    None
}

/// One clip playing in the expression slot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Track {
    pub clip: ClipId,
    pub key: u32,
    /// Local time it started (s).
    pub start: f32,
    /// Blend weight 0..1.
    pub w: f32,
}

/// The expression layer: the wanted clip fades in over the last one, which fades out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Slot {
    pub cur: Option<Track>,
    pub prev: Option<Track>,
}

impl Slot {
    pub fn update(&mut self, want: Option<(ClipId, u32)>, now: f32, dt: f32) {
        if want != self.cur.map(|t| (t.clip, t.key)) {
            if let Some(c) = self.cur.take()
                && self.prev.is_none_or(|p| c.w >= p.w)
            {
                self.prev = Some(c);
            }
            self.cur = want.map(|(clip, key)| Track { clip, key, start: now, w: 0.0 });
        }
        if let Some(c) = &mut self.cur {
            c.w = (c.w + dt / FADE_IN_S).min(1.0);
        }
        if let Some(p) = &mut self.prev {
            p.w -= dt / FADE_OUT_S;
            if p.w <= 0.0 {
                self.prev = None;
            }
        }
    }

    #[cfg(test)]
    pub fn idle(&self) -> bool {
        self.cur.is_none() && self.prev.is_none()
    }
}

/// What a character's replicated state looked like last frame, to see changes (a hit, a cast,
/// an emote) the moment they arrive.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OwnerTrack {
    seen: bool,
    last_hit: u32,
    hit_at: f32,
    hit_seq: u32,
    hp_before: f32,
    heavy: bool,
    combo_until: u32,
    cast_at: Option<f32>,
    emote_seq: u8,
    emote: Option<(ClipId, f32, u8)>,
    hp: f32,
}

/// Updates `tr` from this frame's state and returns the signals. `tick` is the server tick the
/// state is read at (statuses), `now` local seconds.
pub fn observe(tr: &mut OwnerTrack, now: f32, tick: u32, cs: Option<&CombatState>, vitals: Option<&Vitals>, social: Option<&shared::social::Social>, mode: Option<shared::flight::MoveMode>) -> Signals {
    use shared::flight::MoveMode;
    let mut s = Signals::idle();
    let hp = vitals.map_or(tr.hp, |v| v.hp);
    if let Some(cs) = cs {
        if !tr.seen {
            tr.last_hit = cs.last_hit;
            tr.combo_until = cs.combo_until;
            tr.hp = hp;
        }
        if cs.last_hit != tr.last_hit {
            tr.last_hit = cs.last_hit;
            tr.hit_at = now;
            tr.hit_seq = tr.hit_seq.wrapping_add(1);
            tr.hp_before = tr.hp.max(hp);
            tr.heavy = false;
        }
        // The health drop may arrive a frame after the hit itself: upgrade while the pain shows.
        if tr.hit_seq > 0 && now - tr.hit_at < PAIN_S && tr.hp_before - hp >= HEAVY_HIT_HP {
            tr.heavy = true;
        }
        if cs.combo_until != tr.combo_until {
            if cs.combo_until > tr.combo_until {
                tr.cast_at = Some(now);
            }
            tr.combo_until = cs.combo_until;
        }
        let st = cs.statuses(tick);
        s.ko = st.contains(Status::KnockedOut);
        s.writhing = st.contains(Status::Tortured) || st.contains(Status::Burning);
        s.shocked = [Status::KnockedBack, Status::Slammed, Status::Pulled, Status::Levitated, Status::Frozen, Status::Petrified].into_iter().any(|x| st.contains(x));
        s.stunned = st.contains(Status::Stunned);
        s.protego = cs.protego;
        if tr.hit_seq > 0 {
            s.since_hit = now - tr.hit_at;
            s.hit_seq = tr.hit_seq;
            s.heavy_hit = tr.heavy;
        }
        if let Some(c) = tr.cast_at {
            s.since_cast = now - c;
        }
    }
    tr.hp = hp;
    if let Some(so) = social {
        if !tr.seen {
            tr.emote_seq = so.emote_seq;
        } else if so.emote_seq != tr.emote_seq {
            tr.emote_seq = so.emote_seq;
            tr.emote = emote_clip(so.emote).map(|c| (c, now, so.emote_seq));
        }
        if let Some((c, at, seq)) = tr.emote {
            s.emote = Some((c, now - at, seq));
        }
    }
    s.flying = matches!(mode, Some(MoveMode::Broom | MoveMode::MountFly));
    s.swimming = matches!(mode, Some(MoveMode::Swim));
    tr.seen = true;
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priorities() {
        let mut s = Signals::idle();
        assert_eq!(desire(&s), None);
        s.flying = true;
        assert_eq!(desire(&s), Some((ClipId::Flight, 0)));
        s.since_hit = 0.2;
        s.hit_seq = 3;
        assert_eq!(desire(&s), Some((ClipId::PainLow, 3)));
        s.heavy_hit = true;
        assert_eq!(desire(&s), Some((ClipId::PainHigh, 3)));
        s.ko = true;
        assert_eq!(desire(&s), Some((ClipId::Death, 0)));
        let mut s = Signals::idle();
        s.since_hit = 5.0;
        assert_eq!(desire(&s), Some((ClipId::Cmbt, 0)), "still in combat after the pain");
        s.since_cast = 0.1;
        assert_eq!(desire(&s), Some((ClipId::Exertion, 0)));
        let mut s = Signals::idle();
        s.emote = Some((ClipId::Happy, 1.0, 2));
        assert_eq!(desire(&s), Some((ClipId::Happy, 1002)));
        s.emote = Some((ClipId::Happy, EMOTE_S + 0.1, 2));
        assert_eq!(desire(&s), None);
    }

    #[test]
    fn emotes_map_to_hl_emotions() {
        assert_eq!(emote_clip(shared::social::emote_id("wave").unwrap()), Some(ClipId::Happy));
        assert_eq!(emote_clip(shared::social::emote_id("laugh").unwrap()), Some(ClipId::Amusement));
        assert_eq!(emote_clip(shared::social::emote_id("taunt").unwrap()), Some(ClipId::Angry));
        for i in 1..=shared::social::EMOTES.len() as u8 {
            assert!(emote_clip(i).is_some(), "emote {i} has a face");
        }
        assert_eq!(emote_clip(0), None);
    }

    #[test]
    fn slot_cross_fades_and_restarts_on_a_new_key() {
        let mut s = Slot::default();
        s.update(Some((ClipId::PainLow, 1)), 0.0, 0.05);
        assert!((s.cur.unwrap().w - 0.05 / FADE_IN_S).abs() < 1e-5);
        for i in 1..10 {
            s.update(Some((ClipId::PainLow, 1)), i as f32 * 0.05, 0.05);
        }
        assert_eq!(s.cur.unwrap().w, 1.0);
        assert_eq!(s.cur.unwrap().start, 0.0);
        s.update(Some((ClipId::PainLow, 2)), 1.0, 0.05);
        assert_eq!(s.cur.unwrap().start, 1.0, "a new hit restarts the pain");
        assert!(s.prev.is_some());
        s.update(None, 1.05, 0.05);
        for _ in 0..20 {
            s.update(None, 2.0, 0.05);
        }
        assert!(s.idle(), "fades out to the base face");
    }

    #[test]
    fn observe_sees_hits_casts_and_emotes() {
        let mut tr = OwnerTrack::default();
        let mut cs = CombatState::default();
        let mut v = Vitals { hp: 100.0, ..Default::default() };
        let mut so = shared::social::Social::default();
        let s = observe(&mut tr, 0.0, 10, Some(&cs), Some(&v), Some(&so), None);
        assert_eq!(desire(&s), None, "the first look is not an event");
        cs.last_hit = 50;
        v.hp = 95.0;
        let s = observe(&mut tr, 1.0, 50, Some(&cs), Some(&v), Some(&so), None);
        assert_eq!(desire(&s), Some((ClipId::PainLow, 1)));
        v.hp = 70.0;
        let s = observe(&mut tr, 1.1, 51, Some(&cs), Some(&v), Some(&so), None);
        assert_eq!(desire(&s), Some((ClipId::PainHigh, 1)), "the health drop upgrades it");
        cs.combo_until = 400;
        let s = observe(&mut tr, 3.0, 300, Some(&cs), Some(&v), Some(&so), None);
        assert_eq!(desire(&s), Some((ClipId::Exertion, 0)));
        so.emote = shared::social::emote_id("cheer").unwrap();
        so.emote_seq = 1;
        let s = observe(&mut tr, 5.0, 500, Some(&cs), Some(&v), Some(&so), None);
        assert_eq!(desire(&s), Some((ClipId::Delight, 1001)));
        cs.ko_until = 10_000;
        let s = observe(&mut tr, 5.1, 501, Some(&cs), Some(&v), Some(&so), Some(shared::flight::MoveMode::Broom));
        assert_eq!(desire(&s), Some((ClipId::Death, 0)));
    }
}
