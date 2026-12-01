//! Combat feel (docs/design/combat-feel.md): HL's spell loadouts, four sets of four slots.
//!
//! - Every player carries a [`SpellLoadout`]. A persisted character's comes from the store
//!   (`spell_loadouts`, migration 5); anyone else starts empty.
//! - Learned spells that aren't slotted yet fill the first empty slots (HL's default first set
//!   leads: Levioso, Accio, Depulso, Incendio), and spells no longer castable (a lesson's
//!   practice spell after the bell, a revoked grant) leave. "Castable" is
//!   `school::SpellGate::allows`, so with `--progression off` every spell fits (15 spells, 16
//!   slots) and bot scripts keep working.
//! - Clients send [`SetLoadout`] (the whole loadout + active set); the server sanitises it
//!   (only learned, slottable spells, no duplicate in a set), saves it, and answers with a
//!   [`LoadoutSync`]. `combat::receive_casts` refuses a slottable spell that is in no set.
//! - The active set is the client's choice (HL switches instantly); the server only stores it
//!   so a rejoin comes back on the same set.

#![allow(clippy::type_complexity)]

use std::sync::{Mutex, mpsc};

use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use shared::{
    combat::{LOADOUT_SETS, LOADOUT_SLOTS, LoadoutSets, LoadoutSync, SetLoadout, Spell, fill_loadout, may_slot, sanitize_loadout},
    net::CombatChannel,
    school::spell_key,
};

use crate::{
    ClientInfo, ServerPlayer,
    persist::{Persisted, Restore},
    store::Store,
};

/// A player's spell sets (server truth).
#[derive(Component)]
pub struct SpellLoadout {
    pub sets: LoadoutSets,
    pub active: u8,
    state: Load,
    /// Seconds (real) of the next learned-spell sweep.
    next_sweep: f32,
    /// Changed since the last save / sync.
    dirty_save: bool,
    dirty_sync: Option<String>,
    /// Bit per `Spell` index: what the gate allowed at the last sweep (`None` before the first).
    /// Only spells learned since then are auto-slotted, so a slot the player emptied stays empty.
    known: Option<u32>,
    /// Loaded from the store: the first sweep only records what's known (no refill of slots the
    /// player emptied before logging out).
    restored: bool,
}

enum Load {
    New,
    Loading(Mutex<mpsc::Receiver<Result<Option<(u8, String)>, String>>>),
    Ready,
}

impl SpellLoadout {
    pub fn ready(&self) -> bool {
        matches!(self.state, Load::Ready)
    }
}

/// `sets` → the store's comma list (16 keys, set-major; empty = no spell).
pub fn encode(sets: &LoadoutSets) -> String {
    // An unlocked Unforgivable (`combat.unforgivables_unlocked`) stays in the session's sets but is
    // never stored (the store refuses restricted keys).
    sets.iter().flatten().map(|&v| Spell::from_u8(v).filter(|s| !s.unforgivable()).map_or("", spell_key)).collect::<Vec<_>>().join(",")
}

/// The store's comma list → sets (unknown keys become empty slots).
pub fn decode(s: &str) -> LoadoutSets {
    let mut out = [[0u8; LOADOUT_SLOTS]; LOADOUT_SETS];
    for (i, k) in s.split(',').take(LOADOUT_SETS * LOADOUT_SLOTS).enumerate() {
        // The Unforgivables are never stored (`shared::school::is_restricted`): a forged row drops them.
        if let Some(sp) = Spell::ALL.into_iter().find(|sp| !k.is_empty() && spell_key(*sp) == k && shared::combat::slottable(*sp) && !sp.unforgivable()) {
            out[i / LOADOUT_SLOTS][i % LOADOUT_SLOTS] = sp as u8;
        }
    }
    out
}

pub struct LoadoutPlugin;

impl Plugin for LoadoutPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(on_player_spawned).add_systems(Update, (load, receive, sweep, flush).chain());
    }
}

fn on_player_spawned(add: On<Add, ServerPlayer>, mut commands: Commands) {
    commands.entity(add.entity).insert(SpellLoadout {
        sets: [[0; LOADOUT_SLOTS]; LOADOUT_SETS],
        active: 0,
        state: Load::New,
        next_sweep: 0.0,
        dirty_save: false,
        dirty_sync: None,
        known: None,
        restored: false,
    });
}

fn load(time: Res<Time<Real>>, store: Option<Res<Store>>, mut q: Query<(&mut SpellLoadout, Option<&Persisted>, Has<Restore>)>) {
    for (mut lo, p, restoring) in &mut q {
        match &lo.state {
            Load::Ready => {}
            Load::New => {
                if restoring {
                    continue;
                }
                match (store.as_deref(), p) {
                    (Some(s), Some(p)) => {
                        let id = p.character_id;
                        lo.state = Load::Loading(Mutex::new(s.call(move |r| r.load_loadout(id).map_err(|e| format!("{e:#}")))));
                    }
                    _ => {
                        lo.state = Load::Ready;
                        // Give the school a moment to mirror the student's spells first.
                        lo.next_sweep = time.elapsed_secs() + 2.0;
                        lo.dirty_sync = Some(String::new());
                    }
                }
            }
            Load::Loading(rx) => {
                let got = rx.lock().unwrap_or_else(|e| e.into_inner()).try_recv();
                match got {
                    Ok(Ok(row)) => {
                        if let Some((active, slots)) = row {
                            lo.sets = decode(&slots);
                            lo.active = active.min(LOADOUT_SETS as u8 - 1);
                            lo.restored = true;
                            info!("loadout: restored ({}, set {})", slots, active + 1);
                        }
                        lo.state = Load::Ready;
                        lo.next_sweep = time.elapsed_secs() + 2.0;
                        lo.dirty_sync = Some(String::new());
                    }
                    Ok(Err(e)) => {
                        warn!("loadout: load failed ({e}); starting empty");
                        lo.state = Load::Ready;
                        lo.dirty_sync = Some(String::new());
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => lo.state = Load::Ready,
                }
            }
        }
    }
}

/// `SetLoadout` from clients.
fn receive(
    mut links: Query<(&mut MessageReceiver<SetLoadout>, &ClientInfo), With<ClientOf>>,
    mut players: Query<&mut SpellLoadout>,
    gate: Option<Res<crate::school::SpellGate>>,
) {
    for (mut rx, info) in &mut links {
        for msg in rx.receive().take(4) { // M07: bounded per frame
            let Some(mut lo) = info.player.and_then(|p| players.get_mut(p).ok()) else { continue };
            let p = info.player.unwrap_or(Entity::PLACEHOLDER);
            let (sets, dropped) = sanitize_loadout(&msg.sets, |s| may_slot(s, |s| gate.as_deref().is_none_or(|g| g.allows(p, spell_key(s)))));
            lo.sets = sets;
            lo.active = msg.active.min(LOADOUT_SETS as u8 - 1);
            lo.dirty_save = true;
            let note = if dropped > 0 { format!("{dropped} spell(s) not learned or not slottable were left out") } else { String::new() };
            info!("loadout: set {} [{}]{}", lo.active + 1, encode(&lo.sets), if note.is_empty() { String::new() } else { format!(" ({note})") });
            lo.dirty_sync = Some(note);
        }
    }
}

/// Learned spells fill empty slots; spells that can't be cast any more leave.
fn sweep(time: Res<Time<Real>>, gate: Option<Res<crate::school::SpellGate>>, mut q: Query<(Entity, &mut SpellLoadout)>) {
    let now = time.elapsed_secs();
    for (e, mut lo) in &mut q {
        if !lo.ready() || now < lo.next_sweep {
            continue;
        }
        lo.next_sweep = now + 1.0;
        let allowed = |s: Spell| may_slot(s, |s| gate.as_deref().is_none_or(|g| g.allows(e, spell_key(s))));
        let (sets, added, dropped, now_known) = autoslot(&lo.sets, lo.known, lo.restored, allowed);
        lo.known = Some(now_known);
        if added > 0 || dropped > 0 {
            lo.sets = sets;
            lo.dirty_save = true;
            if lo.dirty_sync.is_none() {
                lo.dirty_sync = Some(if added > 0 { format!("{added} newly learned spell(s) slotted") } else { String::new() });
            }
            debug!("loadout: sweep +{added} -{dropped} -> [{}]", encode(&lo.sets));
        }
    }
}

/// One sweep of `sets`: spells no longer `allowed` leave, and spells learned since `known` (a bit per
/// `Spell` index; `None` before the first sweep) take empty slots only. With every slot full a newly
/// learned spell stays out (the spell menu lists it) and is not offered again later, so a slot the
/// player fills or empties is never changed for it. First sweep: a fresh character's sets are filled;
/// a restored one's are kept as saved. Returns (sets, added, dropped, now known).
fn autoslot(sets: &LoadoutSets, known: Option<u32>, restored: bool, allowed: impl Fn(Spell) -> bool) -> (LoadoutSets, u32, u32, u32) {
    let (mut sets, dropped) = sanitize_loadout(sets, &allowed);
    let now_known = Spell::ALL.into_iter().filter(|s| allowed(*s)).fold(0u32, |m, s| m | 1 << s.index());
    let before = match known {
        Some(k) => k,
        None if restored => now_known,
        None => 0,
    };
    let added = fill_loadout(&mut sets, |s| allowed(s) && before & (1 << s.index()) == 0);
    (sets, added, dropped, now_known)
}

/// Saves changed loadouts and syncs owners.
fn flush(store: Option<Res<Store>>, mut q: Query<(Entity, &mut SpellLoadout, Option<&Persisted>, &ServerPlayer)>, mut links: Query<(&ClientInfo, &mut MessageSender<LoadoutSync>), With<ClientOf>>) {
    for (e, mut lo, p, _) in &mut q {
        if lo.dirty_save {
            lo.dirty_save = false;
            if let (Some(store), Some(p)) = (store.as_deref(), p)
                && !p.frozen
            {
                let (id, active, slots) = (p.character_id, lo.active, encode(&lo.sets));
                store.save("loadout", move |r| r.save_loadout(id, active, &slots, crate::store::now()));
            }
        }
        if let Some(note) = lo.dirty_sync.take() {
            let msg = LoadoutSync { sets: lo.sets, active: lo.active, note };
            if let Some((_, mut tx)) = links.iter_mut().find(|(i, _)| i.player == Some(e)) {
                tx.send::<CombatChannel>(msg);
            } else {
                // Not linked yet: try again next frame.
                lo.dirty_sync = Some(msg.note);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_round_trip() {
        let mut sets = [[0u8; LOADOUT_SLOTS]; LOADOUT_SETS];
        sets[0] = [Spell::Levioso as u8, Spell::Accio as u8, 0, Spell::Incendio as u8];
        sets[3][2] = Spell::Petrificus as u8;
        let s = encode(&sets);
        assert_eq!(s.split(',').count(), 16);
        assert_eq!(decode(&s), sets);
        assert_eq!(decode("Nonsense,BasicCast,Levioso")[0], [0, 0, Spell::Levioso as u8, 0]);
    }

    /// A slot the player empties stays empty: the sweep auto-slots only spells learned since the
    /// last sweep (ui-9: an emptied slot was refilled ~0.1 s later). (No gate = everything known.)
    #[test]
    fn emptied_slot_stays_empty() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_systems(Update, sweep);
        let e = app
            .world_mut()
            .spawn(SpellLoadout { sets: [[0; LOADOUT_SLOTS]; LOADOUT_SETS], active: 0, state: Load::Ready, next_sweep: 0.0, dirty_save: false, dirty_sync: None, known: None, restored: false })
            .id();
        app.update();
        let first = app.world().get::<SpellLoadout>(e).unwrap().sets[0][0];
        assert_ne!(first, 0, "a fresh character is auto-filled");
        {
            let mut lo = app.world_mut().get_mut::<SpellLoadout>(e).unwrap();
            lo.sets[0][0] = 0;
            lo.next_sweep = 0.0;
        }
        app.update();
        assert_eq!(app.world().get::<SpellLoadout>(e).unwrap().sets[0][0], 0, "the emptied slot stays empty");
        // A restored loadout isn't refilled on its first sweep either.
        let r = app
            .world_mut()
            .spawn(SpellLoadout { sets: [[0; LOADOUT_SLOTS]; LOADOUT_SETS], active: 0, state: Load::Ready, next_sweep: 0.0, dirty_save: false, dirty_sync: None, known: None, restored: true })
            .id();
        app.update();
        assert_eq!(app.world().get::<SpellLoadout>(r).unwrap().sets, [[0; LOADOUT_SLOTS]; LOADOUT_SETS]);
    }

    /// rc148: learning a spell at 0, 15 and 16 filled slots, and learning one twice. It takes the
    /// first empty slot; with all 16 full it stays out (no slot the player filled is overwritten, no
    /// sync is due) and is not slotted later into a slot the player empties.
    #[test]
    fn a_learned_spell_takes_only_an_empty_slot() {
        // The first `n` spells of HL's order are learned (and `extra`).
        fn knows2(n: usize, extra: Spell) -> impl Fn(Spell) -> bool {
            move |s| shared::combat::DEFAULT_ORDER[..n].contains(&s) || s == extra
        }
        let knows = |n: usize| knows2(n, Spell::BasicCast);
        let bits = |n: usize| shared::combat::DEFAULT_ORDER[..n].iter().fold(0u32, |m, s| m | 1 << s.index());
        let filled = |sets: &LoadoutSets| sets.iter().flatten().filter(|v| **v != 0).count();
        let new = shared::combat::DEFAULT_ORDER[16];
        // 0 filled: a fresh character's first sweep slots what it knows; later learning slots one more.
        let empty = [[0u8; LOADOUT_SLOTS]; LOADOUT_SETS];
        let (sets, added, dropped, k) = autoslot(&empty, None, false, knows(3));
        assert_eq!((added, dropped, filled(&sets), sets[0][..3].to_vec()), (3, 0, 3, order_u8(&shared::combat::DEFAULT_ORDER[..3])));
        let (sets, added, ..) = autoslot(&empty, Some(k), false, knows2(3, new));
        assert_eq!((added, sets[0][0]), (1, new as u8), "the first empty slot");
        // 15 filled (the player emptied set 2's second slot): the new spell goes there.
        let mut sets15 = [[0u8; LOADOUT_SLOTS]; LOADOUT_SETS];
        for (i, s) in shared::combat::DEFAULT_ORDER[..16].iter().enumerate() {
            sets15[i / 4][i % 4] = *s as u8;
        }
        let gap = sets15[1][1];
        sets15[1][1] = 0;
        let known15 = bits(16);
        let (sets, added, dropped, _) = autoslot(&sets15, Some(known15), false, knows2(16, new));
        assert_eq!((added, dropped, sets[1][1]), (1, 0, new as u8));
        assert_ne!(gap, new as u8);
        // 16 filled: nothing moves, nothing is added, nothing is due to send.
        let mut sets16 = sets15;
        sets16[1][1] = gap;
        let (sets, added, dropped, k) = autoslot(&sets16, Some(known15), false, knows2(16, new));
        assert_eq!((sets, added, dropped), (sets16, 0, 0), "a full loadout is left as the player set it");
        assert!(k & (1 << new.index()) != 0, "known: the spell menu offers it");
        // The player then empties a slot: it stays empty (the spell is already known).
        let mut freed = sets16;
        freed[3][3] = 0;
        let (sets, added, ..) = autoslot(&freed, Some(k), false, knows2(16, new));
        assert_eq!((sets, added), (freed, 0));
        // Learned twice (a lesson, then an exam award): one copy, in one slot.
        let (sets, added, ..) = autoslot(&sets15, Some(known15), false, knows2(16, new));
        let (again, added2, ..) = autoslot(&sets, Some(known15 | 1 << new.index()), false, knows2(16, new));
        assert_eq!((added, added2, again), (1, 0, sets));
        assert_eq!(again.iter().flatten().filter(|v| **v == new as u8).count(), 1);
        // Even if it were offered again (a lost `known`), a spell already in a set is not doubled.
        let (again, added3, ..) = autoslot(&sets, Some(known15), false, knows2(16, new));
        assert_eq!((added3, again), (0, sets));
    }

    fn order_u8(s: &[Spell]) -> Vec<u8> {
        s.iter().map(|s| *s as u8).collect()
    }
}
