//! M09 bandwidth: what a client receives each send for bodies it doesn't own.
//!
//! Before, every client got each body's avian `Position` / `Rotation` / `LinearVelocity` /
//! `AngularVelocity`, `NetLoco`, and (players) `Flight`, `Cooldowns` and `Stuck` at the 30 Hz
//! send rate (~150 B per player per send; 176 KB/s per client with 16 players and their NPCs
//! in one area, cap1 run). Only the owner predicts with those components. Now:
//!
//! - **Owner only** ([`BodyOwner`], a replicon visibility filter): the avian body, `Flight`,
//!   `Cooldowns`, `Stuck`. NPCs and creatures have no owner, so nobody gets them.
//! - **Everyone**: [`NetState`] (~25 B: tick, 2 mm position, 2-byte yaw, cm/s velocity, the
//!   animation fields of `NetLoco`), rebuilt from the body after the fixed loop.
//! - Scheduled NPCs publish at most every `npc_every_ticks` (15 Hz); their walk is slow and
//!   the remote Hermite interpolation covers the gap.
//! - **Relevance by distance** ([`relevance`], 4 Hz, on top of the region rooms): a client
//!   doesn't get bodies beyond 150 m (players) / 90 m (NPCs, creatures), with hysteresis; and
//!   bodies past 25 m / 50 m send at 1/2 / 1/3 rate (all in [`NetStateTuning`])
//!   (replicon's per-client `PriorityMap`; full effect at low RTT, since replicon resends an
//!   unacknowledged change every send).
//!
//! The client rebuilds `NetLoco`, and `Position` / `Rotation` / `LinearVelocity` on the bodies
//! it doesn't predict (`client::net::apply_net_state`).

use avian3d::prelude::*;
use bevy::prelude::*;
use bevy_replicon::{
    prelude::{AppVisibilityExt, ScopeLifetime, VisibilityFilter},
    server::{
        PriorityMap,
        visibility::{client_visibility::ClientVisibility, filters_mask::FilterBit, registry::FilterRegistry},
    },
    shared::replication::registry::ReplicationRegistry,
};
use lightyear::prelude::{ControlledBy, LocalTimeline, RemoteId};
use shared::{
    combat::Cooldowns,
    flight::Flight,
    movement::Stuck,
    net::{NetLoco, NetState, Npc},
};

/// Every tunable of this module, as one resource. The values are the `netstate.*` properties
/// ([`tuning`]; docs/properties/netstate.md): override them in `server.toml`, from a plugin or with
/// `/prop set`, and this resource follows.
#[derive(Resource, Clone, Debug, PartialEq)]
pub struct NetStateTuning {
    /// Scheduled NPCs publish their state at most every this many ticks (4 = 15 Hz at 60 Hz).
    pub npc_every_ticks: u32,
    /// Players further than this (m) from a viewer are not replicated to it: about WoW's
    /// ~100 yd, past every spell's reach.
    pub player_hide_m: f32,
    /// ...and shown again under this (m) (hysteresis).
    pub player_show_m: f32,
    /// NPCs and creatures: hidden beyond this (m)...
    pub ai_hide_m: f32,
    /// ...and shown again under this (m).
    pub ai_show_m: f32,
    /// Send-rate tiers: full rate within this (m)...
    pub tier_mid_m: f32,
    /// ...[`Self::tier_mid_rate`] up to this (m), [`Self::tier_far_rate`] beyond. Keep the gaps at
    /// or under the remote interpolation delay (100 ms at 30 Hz sends).
    pub tier_far_m: f32,
    /// Replicon priority (fraction of sends) between `tier_mid_m` and `tier_far_m`.
    pub tier_mid_rate: f32,
    /// Replicon priority beyond `tier_far_m`.
    pub tier_far_rate: f32,
    /// How often (s) distances are re-evaluated.
    pub relevance_every_s: f32,
}

/// The documented, overridable values (docs/properties/netstate.md; docs/design/plugins.md §12).
/// [`NetStateTuning`] is rebuilt from them whenever a property changes.
pub mod tuning {
    shared::tunables! {
        prefix = "netstate";
        /// Scheduled NPCs publish their state at most every this many ticks (4 = 15 Hz at 60 Hz).
        #[prop(unit = "ticks", min = 1.0, max = 60.0)]
        pub static NPC_EVERY_TICKS: u32 = 4;
        /// Players further than this from a viewer are not replicated to it: about WoW's ~100 yd,
        /// past every spell's reach.
        #[prop(unit = "m", min = 10.0, max = 2000.0)]
        pub static PLAYER_HIDE_M: f32 = 150.0;
        /// ...and shown again under this (hysteresis; keep it below `player_hide_m`).
        #[prop(unit = "m", min = 5.0, max = 2000.0)]
        pub static PLAYER_SHOW_M: f32 = 130.0;
        /// NPCs and creatures: hidden beyond this...
        #[prop(unit = "m", min = 10.0, max = 2000.0)]
        pub static AI_HIDE_M: f32 = 90.0;
        /// ...and shown again under this.
        #[prop(unit = "m", min = 5.0, max = 2000.0)]
        pub static AI_SHOW_M: f32 = 75.0;
        /// Send-rate tiers: full rate within this...
        #[prop(unit = "m", min = 0.0, max = 2000.0)]
        pub static TIER_MID_M: f32 = 25.0;
        /// ...`tier_mid_rate` up to this, `tier_far_rate` beyond. Keep the gaps at or under the
        /// remote interpolation delay (100 ms at 30 Hz sends).
        #[prop(unit = "m", min = 0.0, max = 2000.0)]
        pub static TIER_FAR_M: f32 = 50.0;
        /// Replicon priority (fraction of sends) between `tier_mid_m` and `tier_far_m`.
        #[prop(min = 0.05, max = 1.0)]
        pub static TIER_MID_RATE: f32 = 0.5;
        /// Replicon priority beyond `tier_far_m`.
        #[prop(min = 0.05, max = 1.0)]
        pub static TIER_FAR_RATE: f32 = 1.0 / 3.0;
        /// How often distances are re-evaluated.
        #[prop(unit = "s", min = 0.05, max = 5.0)]
        pub static RELEVANCE_EVERY_S: f32 = 0.25;
    }
}

impl Default for NetStateTuning {
    /// The effective property values (code defaults unless overridden).
    fn default() -> Self {
        use tuning::*;
        Self {
            npc_every_ticks: NPC_EVERY_TICKS.get(),
            player_hide_m: PLAYER_HIDE_M.get(),
            player_show_m: PLAYER_SHOW_M.get(),
            ai_hide_m: AI_HIDE_M.get(),
            ai_show_m: AI_SHOW_M.get(),
            tier_mid_m: TIER_MID_M.get(),
            tier_far_m: TIER_FAR_M.get(),
            tier_mid_rate: TIER_MID_RATE.get(),
            tier_far_rate: TIER_FAR_RATE.get(),
            relevance_every_s: RELEVANCE_EVERY_S.get(),
        }
    }
}

/// Rebuilds [`NetStateTuning`] from the properties when any property changed (cheap poll).
fn follow_properties(mut seen: Local<u64>, mut t: ResMut<NetStateTuning>) {
    let rev = shared::props::revision();
    if rev != *seen {
        *seen = rev;
        let new = NetStateTuning::default();
        if *t != new {
            *t = new;
        }
    }
}

/// The client link that owns (predicts) this body; `Entity::PLACEHOLDER` for server AI.
/// The predicted components reach that link only.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
#[component(immutable)]
pub struct BodyOwner(pub Entity);

impl VisibilityFilter for BodyOwner {
    type ClientComponent = RemoteId;
    type Scope = (Position, Rotation, LinearVelocity, AngularVelocity, Stuck, Flight, Cooldowns);
    const LIFETIME: ScopeLifetime = ScopeLifetime::WhileVisible;

    fn is_visible(&self, client: Entity, remote: Option<&RemoteId>) -> bool {
        remote.is_some() && client == self.0
    }
}

/// Publish bookkeeping (server only).
#[derive(Component, Default, Debug)]
pub struct NetPub {
    pending: bool,
    last: Option<u32>,
}

pub struct NetStatePlugin;

impl Plugin for NetStatePlugin {
    fn build(&self, app: &mut App) {
        // After `ProtocolPlugin` registered the scope's components.
        app.add_visibility_filter::<BodyOwner>();
        // The distance cut's own visibility bit (whole entity), managed by `relevance`.
        let bit = app.world_mut().resource_scope(|world, mut filters: Mut<FilterRegistry>| {
            world.resource_scope(|world, mut registry: Mut<ReplicationRegistry>| filters.register_scope::<Entity>(world, &mut registry, ScopeLifetime::WhileVisible))
        });
        app.insert_resource(FarBit(bit));
        add_systems(app);
    }
}

/// [`relevance`]'s visibility bit.
#[derive(Resource, Clone, Copy)]
pub struct FarBit(pub FilterBit);

/// When [`relevance`] runs next (s of `Time`).
#[derive(Resource, Default)]
struct RelevanceNext(f32);

fn tier(t: &NetStateTuning, d: f32) -> f32 {
    if d <= t.tier_mid_m {
        1.0
    } else if d <= t.tier_far_m {
        t.tier_mid_rate
    } else {
        t.tier_far_rate
    }
}

/// Distance relevance and send-rate tiers per viewer (see the module docs).
fn relevance(
    time: Res<Time>,
    tuning: Res<NetStateTuning>,
    bit: Option<Res<FarBit>>,
    mut next: ResMut<RelevanceNext>,
    viewers: Query<(&crate::ServerPlayer, &Position)>,
    bodies: Query<(Entity, &Position, &BodyOwner)>,
    mut links: Query<(&mut ClientVisibility, &mut PriorityMap)>,
) {
    let Some(bit) = bit.map(|b| b.0) else { return };
    let now = time.elapsed_secs();
    if now < next.0 {
        return;
    }
    next.0 = now + tuning.relevance_every_s;
    for (sp, at) in &viewers {
        let Ok((mut vis, mut prio)) = links.get_mut(sp.link) else { continue };
        for (e, pos, owner) in &bodies {
            if owner.0 == sp.link {
                continue;
            }
            let d = at.0.distance(pos.0);
            let (hide, show) = if owner.0 == Entity::PLACEHOLDER { (tuning.ai_hide_m, tuning.ai_show_m) } else { (tuning.player_hide_m, tuning.player_show_m) };
            let hidden = vis.get(e).contains(bit);
            let hide_now = if hidden { d > show } else { d > hide };
            if hide_now != hidden {
                vis.set(e, bit, !hide_now);
            }
            let p = tier(&tuning, d);
            if hide_now || p >= 1.0 {
                if prio.contains_key(&e) {
                    prio.remove(&e);
                }
            } else if prio.get(&e) != Some(&p) {
                prio.insert(e, p);
            }
        }
    }
}

/// The observers and the publish system (without the filter: the tests have no replicon server).
fn add_systems(app: &mut App) {
    app.init_resource::<RelevanceNext>()
        .init_resource::<NetStateTuning>()
        .add_observer(on_body)
        .add_observer(on_owner)
        .add_systems(PostUpdate, (follow_properties, relevance, publish).chain().before(bevy_replicon::server::ServerSystems::Send));
}

/// Every body (it has `NetLoco`) gets its owner filter and wire state in the spawn's own flush,
/// so its first replication already carries the right ones.
fn on_body(add: On<Add, NetLoco>, mut commands: Commands, q: Query<(Option<&ControlledBy>, &NetLoco, Option<&Position>, Option<&Rotation>)>) {
    let Ok((ctl, loco, pos, rot)) = q.get(add.entity) else { return };
    let owner = ctl.map_or(Entity::PLACEHOLDER, |c| c.owner);
    let st = NetState::encode(loco, pos.map_or(Vec3::ZERO, |p| p.0), rot.map_or(Quat::IDENTITY, |r| r.0), Vec3::ZERO);
    commands.entity(add.entity).try_insert((BodyOwner(owner), st, NetPub { pending: true, last: None }));
}

/// A body given an owner after its spawn.
fn on_owner(add: On<Insert, ControlledBy>, mut commands: Commands, q: Query<(&ControlledBy, &BodyOwner)>) {
    if let Ok((c, b)) = q.get(add.entity)
        && b.0 != c.owner
    {
        commands.entity(add.entity).try_insert(BodyOwner(c.owner));
    }
}

type Body<'a> = (Ref<'a, NetLoco>, Ref<'a, Position>, Ref<'a, Rotation>, Option<Ref<'a, LinearVelocity>>, &'a mut NetState, &'a mut NetPub, Has<Npc>);

fn publish(timeline: Option<Res<LocalTimeline>>, tuning: Res<NetStateTuning>, mut q: Query<Body>) {
    let tick = timeline.map_or(0, |t| t.tick().0);
    for (loco, pos, rot, vel, mut st, mut pubd, npc) in &mut q {
        if loco.is_changed() || pos.is_changed() || rot.is_changed() || vel.as_ref().is_some_and(|v| v.is_changed()) {
            pubd.pending = true;
        }
        if !pubd.pending || (npc && pubd.last.is_some_and(|l| tick.wrapping_sub(l) < tuning.npc_every_ticks)) {
            continue;
        }
        pubd.pending = false;
        pubd.last = Some(tick);
        st.set_if_neq(NetState::encode(&loco, pos.0, rot.0, vel.map_or(Vec3::ZERO, |v| v.0)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<LocalTimeline>();
        add_systems(&mut app);
        app
    }

    fn advance(app: &mut App, ticks: i32) {
        app.world_mut().resource_mut::<LocalTimeline>().apply_delta(ticks);
        app.update();
    }

    /// Initialise-in-World: a body gets its filter and an up-to-date wire state in its first frame.
    #[test]
    fn body_gets_owner_filter_and_state() {
        let mut app = app();
        let rot = Quat::from_rotation_y(1.25);
        let loco = NetLoco { tick: 9, grounded: true, wading: 40, ..default() };
        let e = app.world_mut().spawn((loco, Position(Vec3::new(12.3, 4.5, -67.8)), Rotation(rot), LinearVelocity(Vec3::new(3.0, 0.0, -1.5)))).id();
        app.update();
        let w = app.world();
        assert_eq!(w.get::<BodyOwner>(e), Some(&BodyOwner(Entity::PLACEHOLDER)));
        let st = *w.get::<NetState>(e).expect("NetState");
        assert!(st.position().distance(Vec3::new(12.3, 4.5, -67.8)) < 0.002);
        assert!(st.velocity().distance(Vec3::new(3.0, 0.0, -1.5)) < 0.01);
        assert!(st.rotation().angle_between(rot) < 1e-3);
        assert_eq!(st.loco(), NetLoco { tick: 9, grounded: true, wading: 40, ..default() });
    }

    /// NPCs publish at most every `npc_every_ticks`, and a stamp between slots isn't lost.
    #[test]
    fn npc_publish_is_rate_limited() {
        let mut app = app();
        let npc = Npc { character: "x".into(), activity: String::new(), kind: default(), task: default(), look: None };
        let e = app.world_mut().spawn((npc, NetLoco { tick: 1, ..default() }, Position(Vec3::ZERO), Rotation::default(), LinearVelocity::ZERO)).id();
        app.update();
        let mut published = vec![];
        for t in 2..=12u32 {
            app.world_mut().get_mut::<NetLoco>(e).unwrap().tick = t;
            advance(&mut app, 1);
            published.push(app.world().get::<NetState>(e).unwrap().tick);
        }
        // Slots every 4 ticks: the state lags by at most 3 ticks and reaches 12 after the last slot.
        assert!(published.iter().zip(2..=12u32).all(|(&p, t)| t - p <= NetStateTuning::default().npc_every_ticks - 1), "{published:?}");
        let distinct: std::collections::BTreeSet<u32> = published.iter().copied().collect();
        assert!(distinct.len() <= 4, "{published:?}");
        // A last stamp off-slot still goes out at the next slot.
        app.world_mut().get_mut::<NetLoco>(e).unwrap().tick = 13;
        for _ in 0..NetStateTuning::default().npc_every_ticks {
            advance(&mut app, 1);
        }
        assert_eq!(app.world().get::<NetState>(e).unwrap().tick, 13);
    }

    /// Far bodies are cut per viewer with hysteresis; mid-range ones get a lower send rate.
    #[test]
    fn far_bodies_are_cut_and_tiered() {
        let mut app = app();
        app.insert_resource(FarBit(FilterBit::new(7)));
        let link = app.world_mut().spawn((ClientVisibility::default(), PriorityMap::default())).id();
        let me = app.world_mut().spawn((crate::ServerPlayer { link, peer: lightyear::prelude::PeerId::Netcode(1), placed: true, spawned_at: 0.0, cell: None }, Position(Vec3::ZERO))).id();
        let body = |app: &mut App, x: f32| app.world_mut().spawn((NetLoco::default(), Position(Vec3::new(x, 0.0, 0.0)), Rotation::default())).id();
        let near_npc = body(&mut app, 10.0);
        let mid_npc = body(&mut app, 40.0);
        let far_npc = body(&mut app, 100.0);
        let other_link = app.world_mut().spawn_empty().id();
        let far_player = app
            .world_mut()
            .spawn((ControlledBy { owner: other_link, lifetime: Default::default() }, NetLoco::default(), Position(Vec3::new(120.0, 0.0, 0.0)), Rotation::default()))
            .id();
        let _ = me;
        app.update();
        assert_eq!(app.world().get::<BodyOwner>(far_player), Some(&BodyOwner(other_link)));
        let hidden = |app: &App, e: Entity| app.world().get::<ClientVisibility>(link).unwrap().get(e).contains(FilterBit::new(7));
        let prio = |app: &App, e: Entity| app.world().get::<PriorityMap>(link).unwrap().get(&e).copied();
        assert!(!hidden(&app, near_npc) && !hidden(&app, mid_npc) && !hidden(&app, far_player));
        assert!(hidden(&app, far_npc), "an NPC 100 m away is cut");
        assert_eq!((prio(&app, near_npc), prio(&app, mid_npc)), (None, Some(0.5)));
        // Hysteresis: at 80 m the hidden NPC stays hidden; at 70 m it is back.
        app.world_mut().get_mut::<Position>(far_npc).unwrap().0.x = 80.0;
        app.world_mut().resource_mut::<RelevanceNext>().0 = 0.0;
        app.update();
        assert!(hidden(&app, far_npc));
        app.world_mut().get_mut::<Position>(far_npc).unwrap().0.x = 70.0;
        app.world_mut().resource_mut::<RelevanceNext>().0 = 0.0;
        app.update();
        assert!(!hidden(&app, far_npc));
        assert_eq!(prio(&app, far_npc), Some(1.0 / 3.0));
    }
}
