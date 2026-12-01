//! Player social actions, server side (`shared::social`): emotes, sitting on HL's seat stations,
//! and relaying the interaction clips a client played (chest, pick-up, lever, door push).
//!
//! - **Emotes / interactions**: validated (on foot, grounded, not seated for an emote, not
//!   knocked out, at most one per [`shared::social::MIN_GAP_S`]) and written into the player's
//!   replicated [`Social`], whose counters make every client play the clip once. A granted
//!   harvest is relayed the same way ([`relay_gather`]).
//! - **Sitting**: the nearest free place of a seated-task station (`crate::stations`: HL's
//!   `StationComponent` benches, chairs, stools, table benches, desks) within reach. Places are
//!   claimed through the same table the NPCs use (`Holder::Player`), so a place is never given to
//!   two bodies: the second of two players racing for it gets the next free place, or a refusal.
//!   The body is put on the place facing the station's way and `Seated` is set, which the
//!   existing `NetState` seated bit carries to everyone (`SitEnter` / `SitLoop` / `SitExit`).
//!   Any movement intent (move, jump, dodge, aim, Protego, broom / mount press), leaving the
//!   ground mode or being knocked out stands the player up and frees the place.
//!
//! Env escapes (docs/properties/env-escapes.md): `OPENHL_EMOTES=0`, `OPENHL_PLAYER_SIT=0`,
//! `OPENHL_INTERACT_CLIPS=0` refuse that kind of request.

use std::collections::HashMap;

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use shared::{
    Locomotion, PlayerInput, Seated,
    combat::CombatState,
    flight::{Flight, MoveMode},
    movement::FLOAT_HEIGHT,
    net::{PlayerName, ReliableChannel, ServerNotice},
    social::{MIN_GAP_S, SIT_REACH_DY, SIT_REACH_M, Social, SocialRequest, emote, env_on},
};

use crate::{
    ClientInfo, ServerPlayer,
    stations::{Holder, Stations},
};

/// Which kinds of request the server honours (read once at start).
#[derive(Resource, Clone, Copy, Debug)]
pub struct SocialSwitches {
    pub emotes: bool,
    pub sit: bool,
    pub interact: bool,
}

impl SocialSwitches {
    pub fn from_env() -> Self {
        Self { emotes: env_on("OPENHL_EMOTES"), sit: env_on("OPENHL_PLAYER_SIT"), interact: env_on("OPENHL_INTERACT_CLIPS") }
    }
}

/// A player's held seat place (server only).
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct PlayerSeat {
    pub place: (usize, u32),
    /// The seat's yaw (the body faces it while seated).
    pub yaw: f32,
}

/// Places held by players, so a player who disconnects while seated frees theirs.
#[derive(Resource, Default)]
struct HeldByPlayers(HashMap<Entity, (usize, u32)>);

pub struct SocialPlugin;

impl Plugin for SocialPlugin {
    fn build(&self, app: &mut App) {
        let sw = SocialSwitches::from_env();
        info!("social: emotes {}, sitting {}, interaction clips {}", sw.emotes, sw.sit, sw.interact);
        // Sitting needs the station table even with no NPC population (`--npcs 0`).
        if sw.sit && !app.world().contains_resource::<Stations>() {
            app.add_plugins(crate::stations::StationsPlugin);
        }
        app.insert_resource(sw)
            .init_resource::<HeldByPlayers>()
            .add_observer(on_player_spawned)
            .add_systems(Update, (handle_requests, stand_on_intent, free_departed).chain());
    }
}

fn on_player_spawned(add: On<Add, ServerPlayer>, mut commands: Commands) {
    commands.entity(add.entity).try_insert(Social::default());
}

/// Does this input mean "I want to go" (stands a sitter up; refuses a sit)?
pub fn wants_to_move(i: &PlayerInput) -> bool {
    i.move_dir.length_squared() > 0.04 || i.jump || i.dodge || i.aim || i.protego || i.descend
}

/// The nearest free seated-task place within reach of `feet`: (place, its feet point, yaw).
/// `None` with `any_in_reach` true = every place in reach is held.
pub fn pick_place(st: &Stations, feet: Vec3) -> (Option<((usize, u32), Vec3, f32)>, bool) {
    let mut places: Vec<(f32, (usize, u32), Vec3, f32)> = vec![];
    for i in st.near(feet, SIT_REACH_M + 2.5, SIT_REACH_DY, "station") {
        let s = &st.all[i];
        if !s.task.seated() {
            continue;
        }
        for slot in 0..s.slots {
            let (p, yaw) = st.slot_pose(i, slot);
            let d = p.with_y(0.0).distance(feet.with_y(0.0));
            if d <= SIT_REACH_M && (p.y - feet.y).abs() <= SIT_REACH_DY {
                places.push((d, (i, slot), p, yaw));
            }
        }
    }
    places.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let any = !places.is_empty();
    (places.into_iter().find(|p| st.holder(p.1).is_none()).map(|p| (p.1, p.2, p.3)), any)
}

type PlayerQ<'a> = (
    &'a mut Social,
    &'a mut Seated,
    &'a mut Position,
    &'a mut Rotation,
    &'a mut LinearVelocity,
    &'a Locomotion,
    &'a PlayerInput,
    Option<&'a Flight>,
    Option<&'a CombatState>,
    Option<&'a PlayerSeat>,
    &'a PlayerName,
);

fn handle_requests(
    mut commands: Commands,
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    sw: Res<SocialSwitches>,
    mut stations: Option<ResMut<Stations>>,
    mut held: ResMut<HeldByPlayers>,
    mut links: Query<(&mut MessageReceiver<SocialRequest>, &ClientInfo, &mut MessageSender<ServerNotice>), With<ClientOf>>,
    mut players: Query<PlayerQ, With<ServerPlayer>>,
    mut last: Local<HashMap<Entity, f32>>,
) {
    let now = time.elapsed_secs();
    let tick = timeline.tick().0;
    for (mut rx, info, mut notice) in &mut links {
        let reqs: Vec<SocialRequest> = rx.receive().take(4).collect();
        if reqs.is_empty() {
            continue;
        }
        let Some(me) = info.player else { continue };
        let Ok((mut social, mut seated, mut pos, mut rot, mut vel, loco, input, flight, combat, seat, name)) = players.get_mut(me) else { continue };
        let on_foot = flight.is_none_or(|f| f.mode == MoveMode::Ground) && loco.mode == MoveMode::Ground;
        let down = combat.is_some_and(|c| c.knocked_out(tick) || c.incapacitated(tick));
        let mut say = |t: &str| notice.send::<ReliableChannel>(ServerNotice { text: t.to_owned(), kicked: false });
        for req in reqs {
            match req {
                SocialRequest::Emote(id) => {
                    let Some(def) = emote(id) else { continue };
                    if !sw.emotes {
                        continue;
                    }
                    if seated.0 || !on_foot || !loco.grounded || down {
                        say("You can't do that right now.");
                        continue;
                    }
                    if last.get(&me).is_some_and(|t| now - *t < MIN_GAP_S) {
                        continue;
                    }
                    last.insert(me, now);
                    social.emote = id;
                    social.emote_seq = social.emote_seq.wrapping_add(1);
                    info!("social: {} emotes {}", name.0, def.name);
                }
                SocialRequest::Act(act) => {
                    if !sw.interact || seated.0 || !on_foot || down {
                        continue;
                    }
                    if last.get(&me).is_some_and(|t| now - *t < MIN_GAP_S) {
                        continue;
                    }
                    last.insert(me, now);
                    social.act = act as u8;
                    social.act_seq = social.act_seq.wrapping_add(1);
                    debug!("social: {} {:?}", name.0, act);
                }
                SocialRequest::Sit => {
                    if !sw.sit || seated.0 {
                        continue;
                    }
                    if !on_foot || !loco.grounded || down || wants_to_move(input) {
                        say("You can't sit down right now.");
                        continue;
                    }
                    let Some(st) = stations.as_deref_mut() else {
                        say("There is nowhere to sit here.");
                        continue;
                    };
                    let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
                    match pick_place(st, feet) {
                        (Some((place, p, yaw)), _) => {
                            if !st.claim_place(place, Holder::Player(me)) {
                                say("That seat is taken.");
                                continue;
                            }
                            held.0.insert(me, place);
                            pos.0 = p + Vec3::Y * FLOAT_HEIGHT;
                            rot.0 = Quat::from_rotation_y(yaw);
                            vel.0 = Vec3::ZERO;
                            seated.0 = true;
                            social.seated = true;
                            commands.entity(me).try_insert(PlayerSeat { place, yaw });
                            info!("social: {} sits at station {} slot {} ({}) ({:.1}, {:.1}, {:.1})", name.0, place.0, place.1, st.all[place.0].class, p.x, p.y, p.z);
                        }
                        (None, true) => say("That seat is taken."),
                        (None, false) => say("There is nowhere to sit here."),
                    }
                }
                SocialRequest::Stand => {
                    if seat.is_some() || seated.0 {
                        stand(&mut commands, me, &mut seated, &mut social, seat.map(|s| s.place).or_else(|| held.0.get(&me).copied()), stations.as_deref_mut(), &mut held);
                        info!("social: {} stands", name.0);
                    }
                }
            }
        }
    }
}

/// A successful harvest of a resource node plays HL's loot pick-up on the gatherer for everyone else
/// (`Interact::Pickup`, `Hu_BM_Loot_PickUp`: the clip of HL's own `ABL_Loot_Pickup`, which picks up
/// collectibles and plants alike); the gatherer's own client plays it from its `GatherResult`. Only on
/// foot and standing: a pick from a broom or a seat keeps that pose. Returns whether it was relayed.
pub fn relay_gather(sw: Option<&SocialSwitches>, social: &mut Social, loco: &Locomotion, seated: bool) -> bool {
    if !sw.is_none_or(|s| s.interact) || seated || loco.mode != MoveMode::Ground {
        return false;
    }
    social.act = shared::social::Interact::Pickup as u8;
    social.act_seq = social.act_seq.wrapping_add(1);
    true
}

fn stand(commands: &mut Commands, me: Entity, seated: &mut Seated, social: &mut Social, place: Option<(usize, u32)>, stations: Option<&mut Stations>, held: &mut HeldByPlayers) {
    seated.0 = false;
    social.seated = false;
    if let (Some(place), Some(st)) = (place, stations)
        && st.holder(place) == Some(Holder::Player(me))
    {
        st.release(place);
    }
    held.0.remove(&me);
    commands.entity(me).remove::<PlayerSeat>();
}

/// Stands a sitter up on any movement intent, mode change or knock-out.
fn stand_on_intent(
    mut commands: Commands,
    timeline: Res<LocalTimeline>,
    mut stations: Option<ResMut<Stations>>,
    mut held: ResMut<HeldByPlayers>,
    mut q: Query<(Entity, &PlayerSeat, &mut Seated, &mut Social, &mut Rotation, &Locomotion, &PlayerInput, Option<&Flight>, Option<&CombatState>, &PlayerName), With<ServerPlayer>>,
    mut presses: Local<HashMap<Entity, (u8, u8)>>,
) {
    let tick = timeline.tick().0;
    for (e, seat, mut seated, mut social, mut rot, loco, input, flight, combat, name) in &mut q {
        let p = (input.broom_presses, input.mount_presses);
        let pressed = presses.insert(e, p).is_some_and(|old| old != p);
        let off_foot = flight.is_some_and(|f| f.mode != MoveMode::Ground) || loco.mode != MoveMode::Ground;
        let down = combat.is_some_and(|c| c.knocked_out(tick) || c.incapacitated(tick));
        if wants_to_move(input) || pressed || off_foot || down || !seated.0 {
            stand(&mut commands, e, &mut seated, &mut social, Some(seat.place), stations.as_deref_mut(), &mut held);
            info!("social: {} stands up (moved)", name.0);
            continue;
        }
        // Keep facing the seat's way (the camera turning doesn't turn a sitter).
        let want = Quat::from_rotation_y(seat.yaw);
        if rot.0.angle_between(want) > 0.05 {
            rot.0 = want;
        }
    }
}

/// Frees the places of players who left while seated.
fn free_departed(mut stations: Option<ResMut<Stations>>, mut held: ResMut<HeldByPlayers>, alive: Query<(), With<ServerPlayer>>) {
    if held.0.is_empty() {
        return;
    }
    let gone: Vec<(Entity, (usize, u32))> = held.0.iter().filter(|(e, _)| !alive.contains(**e)).map(|(e, p)| (*e, *p)).collect();
    for (e, place) in gone {
        held.0.remove(&e);
        if let Some(st) = stations.as_deref_mut()
            && st.holder(place) == Some(Holder::Player(e))
        {
            st.release(place);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stations::Station;
    use shared::ambient::NpcTask;

    fn bench(st: &mut Stations, pos: Vec3, slots: u32) -> usize {
        st.push_for_test(Station { id: "b".into(), class: "BP_Station_Bench_2p_C".into(), kind: "station".into(), pos, yaw: 0.0, task: NpcTask::Sit, slots })
    }

    #[test]
    fn nearest_free_place_and_race() {
        let mut st = Stations::default();
        let i = bench(&mut st, Vec3::new(0.0, 0.0, 0.0), 2);
        // A talk spot nearby is not a seat.
        st.push_for_test(Station { id: "t".into(), class: "BP_Station_Convo_2p_C".into(), kind: "station".into(), pos: Vec3::new(0.5, 0.0, 0.0), yaw: 0.0, task: NpcTask::Talk, slots: 2 });
        let a = Entity::from_bits(1 << 32 | 1);
        let b = Entity::from_bits(1 << 32 | 2);
        let c = Entity::from_bits(1 << 32 | 3);
        // Two players on the same spot: the first takes the nearer place, the second the other one.
        let (p1, _) = pick_place(&st, Vec3::new(0.3, 0.0, 0.5));
        let p1 = p1.unwrap();
        assert_eq!(p1.0.0, i);
        assert!(st.claim_place(p1.0, Holder::Player(a)));
        assert!(!st.claim_place(p1.0, Holder::Player(b)), "a held place is never given twice");
        let (p2, _) = pick_place(&st, Vec3::new(0.3, 0.0, 0.5));
        let p2 = p2.unwrap();
        assert_ne!(p1.0, p2.0);
        assert!(st.claim_place(p2.0, Holder::Player(b)));
        // A third: every place in reach is held.
        let (p3, any) = pick_place(&st, Vec3::new(0.3, 0.0, 0.5));
        assert!(p3.is_none() && any);
        let _ = c;
        // Far away: nothing in reach.
        let (p4, any) = pick_place(&st, Vec3::new(30.0, 0.0, 0.0));
        assert!(p4.is_none() && !any);
        // Released: free again.
        st.release(p1.0);
        assert_eq!(pick_place(&st, Vec3::new(0.3, 0.0, 0.5)).0.map(|p| p.0), Some(p1.0));
    }

    #[test]
    fn movement_intent() {
        let mut i = PlayerInput::default();
        assert!(!wants_to_move(&i));
        i.move_dir = Vec2::new(0.0, 1.0);
        assert!(wants_to_move(&i));
        let j = PlayerInput { jump: true, ..default() };
        assert!(wants_to_move(&j));
    }

    /// Trailer shoot: gathering played no clip for anyone. A harvest now bumps the gatherer's
    /// replicated interaction (HL's pick-up), so every other client plays it once; not from a broom
    /// or a seat, and not with interaction clips off.
    #[test]
    fn a_harvest_is_relayed_as_a_pick_up() {
        let mut s = Social::default();
        let on_foot = Locomotion::default();
        assert_eq!(on_foot.mode, MoveMode::Ground);
        assert!(relay_gather(None, &mut s, &on_foot, false));
        assert_eq!((s.act, s.act_seq), (shared::social::Interact::Pickup as u8, 1));
        assert!(relay_gather(Some(&SocialSwitches { emotes: true, sit: true, interact: true }), &mut s, &on_foot, false));
        assert_eq!(s.act_seq, 2, "each harvest plays it again");
        let riding = Locomotion { mode: MoveMode::Broom, ..default() };
        assert!(!relay_gather(None, &mut s, &riding, false));
        assert!(!relay_gather(None, &mut s, &on_foot, true));
        assert!(!relay_gather(Some(&SocialSwitches { emotes: true, sit: true, interact: false }), &mut s, &on_foot, false));
        assert_eq!(s.act_seq, 2);
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems((handle_requests, stand_on_intent, free_departed).chain());
        schedule.initialize(&mut world).expect("social systems initialise without access conflicts");
    }
}
