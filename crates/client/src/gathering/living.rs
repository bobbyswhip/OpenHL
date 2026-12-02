//! Living forageables (docs/design/polish-ledger.md, "gatherables"): HL draws its Overland
//! ingredient spots with static *proxy* meshes (foliage instances of `BP_*_Population_C`) and, near
//! the player, swaps in the real actor: a skinned Horklump that idles, cowers as you approach and
//! shrinks away when picked; a nest of Ashwinder eggs that shifts; toadstools that leap; a leech
//! that wriggles. Here every replicated [`HarvestNode`] of those kinds within [`SPAWN_M`] of the
//! local player gets HL's own skeletal mesh and `*_anm` clips (`assets/animsets/forage_*.ron`,
//! decoded natively from the install), capped at [`MAX_VISUALS`].
//!
//! - **Base loop** (the set's initial state) + **random idle layers** every few seconds.
//! - **Proximity** (Horklump, toadstools): HL's Proximity start -> loop while a player's within
//!   [`NEAR_M`], end when they leave; the Wwise `horklump_cower_Play` as it starts.
//! - **Collect**: when a node starts regrowing for us the visual plays HL's Collect clip as the
//!   picker's hand reaches it ([`COLLECT_DELAY_S`]), then goes.
//! - **Proxy swap**: for the kinds whose proxy is a copy of the animated mesh (leech, toadstools) the
//!   tier instance is hidden while the living one stands there ([`ProxyHide`], read by `ui::hide_regrowing`).
//!
//! Cost: <= 14 skinned meshes, two cheap scans per second over the nodes streamed near the player.

use std::collections::{HashMap, HashSet};

use avian3d::prelude::Position;
use bevy::prelude::*;
use shared::gathering::HarvestNode;

use super::CraftView;
use crate::{
    anim::{AnimOverlay, AnimSet},
    camera::LocalPlayer,
    sfx::{SfxEvent, SfxTarget},
};

/// Visuals are made for nodes this close to the player (m) and dropped past [`DROP_M`].
const SPAWN_M: f32 = 30.0;
const DROP_M: f32 = 38.0;
/// A player this close makes proximity kinds react; they relax again past [`FAR_M`].
const NEAR_M: f32 = 3.5;
const FAR_M: f32 = 5.5;
const MAX_VISUALS: usize = 14;
/// Scans per second (and new visuals per scan).
const SCAN_S: f32 = 0.25;
const SPAWNS_PER_SCAN: usize = 2;
/// A picked node's Collect clip waits this long (s), so it leaves as the picker's hand reaches it
/// (the bend-down `interact_harvest` touches the ground ~0.8 s in); started at once it was gone
/// before the hand got there (trailer8).
const COLLECT_DELAY_S: f32 = 0.7;
/// How long the Collect clip plays before the visual is dropped (s).
const COLLECT_S: f32 = 1.6;

/// One kind of living forageable.
struct Art {
    /// Lower-case fragment of the node's HL class.
    class: &'static str,
    /// HL skeletal mesh package name (`skel_native::prop_named`).
    mesh: &'static str,
    /// `assets/animsets/<set>.ron`.
    set: &'static str,
    /// Where the skeletal mesh sits relative to the node (m, Bevy space) and its yaw offset.
    offset: Vec3,
    yaw: f32,
    /// Overlays to layer now and then, `(first, every)` seconds between them.
    idles: &'static [&'static str],
    idle_every: (f32, f32),
    /// Overlay started when a player comes near / leaves (empty = no proximity behaviour).
    near_in: &'static str,
    near_out: &'static str,
    /// Played at random while a player is near (leaps), `idle_every`-ish.
    near_idles: &'static [&'static str],
    /// The tier proxy at a population node is the same mesh as ours: hide it while we stand there.
    hide_proxy: bool,
    /// Wwise event on `near_in`.
    near_sfx: Option<(&'static str, &'static str, &'static str)>,
}

const ARTS: &[Art] = &[
    Art {
        class: "horklump",
        mesh: "SK_Forageable_Horklump",
        set: "forage_horklump",
        // BP_Horklump_C: SkeletalMesh at (-1.8, 3.5, 25) cm, yaw -118 deg (UE) on the mound.
        offset: Vec3::new(0.0, 0.25, 0.0),
        yaw: 2.06,
        idles: &["idle_b", "idle_c", "idle_d", "idle_e", "idle_f"],
        idle_every: (4.0, 11.0),
        near_in: "prox_start",
        near_out: "prox_end",
        near_idles: &[],
        hide_proxy: false,
        near_sfx: Some(("bp_horklump_akb", "horklump", "horklump_cower_Play")),
    },
    Art {
        class: "ashwinder",
        mesh: "SK_Potion_AshwinderEggs_Master",
        set: "forage_ashwinder",
        // BP_AshwinderEgg_Nest_C: SkeletalMesh at (1, 0, 3) cm over HL's nest.
        offset: Vec3::new(0.0, 0.03, 0.0),
        yaw: 0.0,
        idles: &["idle_b", "idle_c", "idle_d", "idle_e"],
        idle_every: (5.0, 14.0),
        near_in: "",
        near_out: "",
        near_idles: &[],
        hide_proxy: false,
        near_sfx: None,
    },
    Art {
        class: "toadstool",
        mesh: "SK_Foragable_Leaping_Toadstools",
        set: "forage_toadstool",
        // BP_LeapingToadstool_C: SkeletalMesh at (0, 0, 16) cm.
        offset: Vec3::new(0.0, 0.16, 0.0),
        yaw: 0.0,
        idles: &[],
        idle_every: (3.0, 8.0),
        near_in: "prox_start",
        near_out: "prox_end",
        near_idles: &["leap_a", "leap_b", "leap_c", "leap_d", "leap_e", "leap_f"],
        hide_proxy: true,
        near_sfx: None,
    },
    Art {
        class: "tentacula",
        mesh: "SK_VenomousTentacula_Stage4",
        set: "forage_tentacula",
        // BP_Plant_VenomousTentacula_C: SkeletalBody at the actor origin (the 3 flower meshes on its sockets aren't drawn).
        offset: Vec3::ZERO,
        yaw: 0.0,
        idles: &["bite_a", "bite_b", "shake"],
        idle_every: (6.0, 16.0),
        near_in: "",
        near_out: "",
        near_idles: &[],
        hide_proxy: false,
        near_sfx: None,
    },
    Art {
        class: "leech",
        mesh: "SK_Leech",
        set: "forage_leech",
        offset: Vec3::ZERO,
        yaw: 0.0,
        idles: &["idle_c", "idle_d", "idle_e", "idle_f", "idle_g"],
        idle_every: (3.0, 9.0),
        near_in: "",
        near_out: "",
        near_idles: &[],
        hide_proxy: true,
        near_sfx: None,
    },
];

fn art_for(class: &str) -> Option<usize> {
    let c = class.to_ascii_lowercase();
    ARTS.iter().position(|a| c.contains(a.class))
}

/// Nodes whose tier proxy mesh should be hidden because a living visual stands in for it
/// (read by `ui::hide_regrowing`).
#[derive(Resource, Default)]
pub struct ProxyHide(pub HashSet<u64>);

/// Resolved mesh asset paths, one per [`ARTS`] entry (`None`: not in this install).
#[derive(Resource)]
struct ArtMeshes(Vec<Option<String>>);

#[derive(Component)]
struct ForageVisual {
    node: u64,
    art: usize,
    seed: u32,
    next_idle: f32,
    near: bool,
    /// Picked: despawn at this time.
    leaving_at: Option<f32>,
    /// Picked: HL's Collect clip starts at this time ([`COLLECT_DELAY_S`]).
    collect_at: Option<f32>,
}

/// When a node picked at `now` starts its Collect clip and when its visual goes.
fn collect_times(now: f32) -> (f32, f32) {
    (now + COLLECT_DELAY_S, now + COLLECT_DELAY_S + COLLECT_S)
}

pub struct LivingForagePlugin;

impl Plugin for LivingForagePlugin {
    fn build(&self, app: &mut App) {
        let meshes = ARTS.iter().map(|a| crate::skel_native::prop_named(a.mesh)).collect::<Vec<_>>();
        for (a, m) in ARTS.iter().zip(&meshes) {
            if m.is_none() {
                warn!("forage: {} not found in the install; {} nodes stay as HL's proxy mesh", a.mesh, a.class);
            }
        }
        app.init_resource::<ProxyHide>().insert_resource(ArtMeshes(meshes)).add_systems(Update, (scan, animate, lacewing_hosts).chain().in_set(crate::net::NetSet));
    }
}

/// The anim sets this module needs (for `play.rs` to register).
pub fn animsets() -> Vec<String> {
    ARTS.iter().map(|a| a.set.to_owned()).collect()
}

fn hash(n: u64) -> u32 {
    let mut x = n.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 29;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    (x >> 32) as u32
}

fn unit(seed: u32, k: u32) -> f32 {
    (hash(seed as u64 * 31 + k as u64) & 0xFFFF) as f32 / 65535.0
}

/// Spawns visuals for nearby nodes, drops far / gone / regrowing ones.
fn scan(
    mut commands: Commands,
    time: Res<Time<Real>>,
    assets: Res<AssetServer>,
    meshes: Res<ArtMeshes>,
    view: Res<CraftView>,
    mut proxy: ResMut<ProxyHide>,
    mut next: Local<f32>,
    mut logged: Local<u32>,
    mut last_scan_log: Local<f32>,
    me: Query<&Position, With<LocalPlayer>>,
    nodes: Query<&HarvestNode>,
    mut visuals: Query<(Entity, &mut ForageVisual, &mut AnimOverlay)>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + SCAN_S;
    let Some(at) = me.iter().next().map(|p| p.0) else { return };
    if now - *last_scan_log > 15.0 {
        *last_scan_log = now;
        info!("forage: scan — {} node(s) streamed ({} within {:.0} m of art kinds), {} living", nodes.iter().count(), nodes.iter().filter(|n| art_for(&n.class).is_some() && n.pos.distance_squared(at) < SPAWN_M * SPAWN_M).count(), SPAWN_M, visuals.iter().count());
    }
    let by_id: HashMap<u64, &HarvestNode> = nodes.iter().filter(|n| n.pos.distance_squared(at) < DROP_M * DROP_M * 4.0).map(|n| (n.id, n)).collect();
    // Existing visuals: drop or finish.
    let mut have: HashSet<u64> = HashSet::new();
    let mut count = 0usize;
    for (e, mut v, mut o) in &mut visuals {
        let gone = by_id.get(&v.node).is_none_or(|n| n.pos.distance_squared(at) > DROP_M * DROP_M);
        if let Some(t) = v.leaving_at {
            if now >= t || gone {
                commands.entity(e).despawn();
                proxy.0.remove(&v.node);
            } else {
                have.insert(v.node);
            }
            continue;
        }
        if gone {
            commands.entity(e).despawn();
            proxy.0.remove(&v.node);
            continue;
        }
        if by_id.get(&v.node).is_some_and(|n| !view.node_ready(n, now)) {
            // Picked (by us, or picked clean for everyone): HL's Collect clip as the hand reaches it
            // (`animate`), then it's gone.
            let (start, leave) = collect_times(now);
            v.collect_at = Some(start);
            v.leaving_at = Some(leave);
            have.insert(v.node);
            continue;
        }
        have.insert(v.node);
        count += 1;
    }
    // New ones, nearest first.
    if count >= MAX_VISUALS {
        return;
    }
    let mut want: Vec<(&HarvestNode, usize, f32)> = by_id
        .values()
        .filter(|n| !have.contains(&n.id))
        .filter_map(|n| {
            let d = n.pos.distance_squared(at);
            let a = art_for(&n.class)?;
            (d < SPAWN_M * SPAWN_M).then_some((*n, a, d))
        })
        .filter(|(n, a, _)| meshes.0[*a].is_some() && view.node_ready(n, now) && !n.item.is_empty())
        .collect();
    want.sort_by(|a, b| a.2.total_cmp(&b.2));
    for (n, ai, _) in want.into_iter().take(SPAWNS_PER_SCAN.min(MAX_VISUALS - count)) {
        let art = &ARTS[ai];
        let Some(path) = meshes.0[ai].clone() else { continue };
        let seed = hash(n.id);
        let yaw = unit(seed, 1) * std::f32::consts::TAU + art.yaw;
        let (every_lo, every_hi) = art.idle_every;
        commands.spawn((
            Name::new(format!("ForageVisual {}", art.class)),
            ForageVisual { node: n.id, art: ai, seed, next_idle: now + every_lo + unit(seed, 2) * (every_hi - every_lo), near: false, leaving_at: None, collect_at: None },
            AnimSet::new(art.set),
            shared::Locomotion::IDLE,
            AnimOverlay::default(),
            WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(path))),
            Transform::from_translation(n.pos + art.offset).with_rotation(Quat::from_rotation_y(yaw)),
            Visibility::default(),
        ));
        *logged += 1;
        if *logged <= 12 {
            info!("forage: {} at ({:.1}, {:.1}, {:.1}), {:.0} m away (node {:#x}, {} living)", art.class, n.pos.x, n.pos.y, n.pos.z, n.pos.distance(at), n.id, count + 1);
        }
        if art.hide_proxy {
            proxy.0.insert(n.id);
        }
    }
}

/// Idle layers, proximity reactions and leaps.
fn animate(
    time: Res<Time<Real>>,
    me: Query<&Position, With<LocalPlayer>>,
    mut visuals: Query<(&GlobalTransform, &mut ForageVisual, &mut AnimOverlay)>,
    sfx: Option<ResMut<Messages<SfxEvent>>>,
    mut tick: Local<u32>,
) {
    let Some(at) = me.iter().next().map(|p| p.0) else { return };
    let now = time.elapsed_secs();
    let mut sfx = sfx;
    for (gt, mut v, mut o) in &mut visuals {
        if v.leaving_at.is_some() {
            if v.collect_at.is_some_and(|t| now >= t) {
                v.collect_at = None;
                o.play = Some("collect".into());
            }
            continue;
        }
        let art = &ARTS[v.art];
        let d = gt.translation().distance(at);
        if !art.near_in.is_empty() {
            if !v.near && d < NEAR_M {
                v.near = true;
                o.play = Some(art.near_in.into());
                if let (Some((bank, kw, name)), Some(s)) = (art.near_sfx, sfx.as_mut()) {
                    s.write(SfxEvent::at(bank, SfxTarget::Named { keyword: kw, name }, gt.translation()));
                }
            } else if v.near && d > FAR_M {
                v.near = false;
                o.play = Some(art.near_out.into());
            }
        }
        if now < v.next_idle {
            continue;
        }
        *tick = tick.wrapping_add(1);
        let (lo, hi) = art.idle_every;
        let r = unit(v.seed, *tick);
        v.next_idle = now + lo + r * (hi - lo);
        let pool = if v.near { art.near_idles } else if art.near_in.is_empty() || !v.near { art.idles } else { &[] };
        // A cowering horklump keeps cowering; a resting toadstool only leaps when someone is near.
        if (v.near && art.near_idles.is_empty()) || pool.is_empty() {
            continue;
        }
        let pick = pool[(unit(v.seed, *tick + 77) * pool.len() as f32) as usize % pool.len()];
        o.play = Some(pick.into());
    }
}

/// Hosts HL's `VFX_NS_Lacewing_Fireflies_Forage` swarm over every Lacewing Flies node near the
/// player (HL's `BP_LacewingFly_C` Idle Niagara at +64 cm); the ambient-fx driver
/// (`objects::ambient_fx`) plays and stops it by distance.
#[derive(Component)]
struct LacewingHost(u64);

fn lacewing_hosts(
    mut commands: Commands,
    time: Res<Time<Real>>,
    view: Res<CraftView>,
    mut next: Local<f32>,
    me: Query<&Position, With<LocalPlayer>>,
    nodes: Query<&HarvestNode>,
    hosts: Query<(Entity, &LacewingHost)>,
    lib: Res<crate::spellvfx::Library>,
    mut sfx: MessageWriter<SfxEvent>,
    mut caught: Local<HashSet<u64>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let Some(at) = me.iter().next().map(|p| p.0) else { return };
    // Flies caught by us (a node in range that went from live to regrowing): HL's `Collect` swarm + its Wwise
    // event, once (BP_LacewingFly_C: `Collect` NiagaraComponent at +64 cm, `foragables_lace_wing_fly_collect_Play`).
    for n in nodes.iter().filter(|n| n.class.contains("Lacewing") && n.pos.distance_squared(at) < 45.0 * 45.0) {
        if view.node_ready(n, now) {
            caught.remove(&n.id);
        } else if caught.insert(n.id) && hosts.iter().any(|(_, h)| h.0 == n.id) {
            if let Some(path) = crate::objects::ambient_fx::ambient_path("VFX_NS_Lacewing_Fireflies_Collect") {
                crate::spellvfx::play_system(&mut commands, &lib, path, n.pos + Vec3::Y * 0.64, Vec3::Y, None);
            }
            sfx.write(SfxEvent::at("bp_lacewingfly_akb", SfxTarget::Named { keyword: "lacewingfly", name: "foragables_lace_wing_fly_collect_Play" }, n.pos));
        }
    }
    let live: HashMap<u64, Vec3> = nodes.iter().filter(|n| n.class.contains("Lacewing") && n.pos.distance_squared(at) < 45.0 * 45.0 && view.node_ready(n, now)).map(|n| (n.id, n.pos)).collect();
    let mut have = HashSet::new();
    for (e, h) in &hosts {
        if live.contains_key(&h.0) {
            have.insert(h.0);
        } else {
            commands.entity(e).despawn();
        }
    }
    let Some(path) = crate::objects::ambient_fx::ambient_path("VFX_NS_Lacewing_Fireflies_Forage") else { return };
    for (id, pos) in live {
        if !have.contains(&id) {
            info!("forage: lacewing swarm at ({:.1}, {:.1}, {:.1})", pos.x, pos.y, pos.z);
            commands.spawn((Name::new("LacewingSwarm"), LacewingHost(id), crate::objects::ambient_fx::AmbientNiagara::new(path), Transform::from_translation(pos + Vec3::Y * 0.64), Visibility::default()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::system::IntoSystem;

    /// The systems' queries must not conflict (Bevy panics on first run otherwise).
    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        IntoSystem::into_system(scan).initialize(&mut world);
        IntoSystem::into_system(animate).initialize(&mut world);
        IntoSystem::into_system(lacewing_hosts).initialize(&mut world);
    }

    /// trailer8: a picked toadstool leapt away the moment the pick was granted, before the bend-down
    /// hand reached it. Its Collect clip now starts as the hand gets there and plays out before it goes.
    #[test]
    fn collect_waits_for_the_hand() {
        let (start, leave) = collect_times(10.0);
        assert!((start - 10.0 - COLLECT_DELAY_S).abs() < 1e-5 && (0.5..1.0).contains(&COLLECT_DELAY_S));
        assert!((leave - start - COLLECT_S).abs() < 1e-5);
    }

    #[test]
    fn classes_map_to_art() {
        for (class, set) in [("BP_Horklump_Population_C", "forage_horklump"), ("BP_Horklump_C", "forage_horklump"), ("BP_AshwinderEgg_Population_C", "forage_ashwinder"), ("BP_LeapingToadstools_Population_C", "forage_toadstool"), ("BP_LeechJuice_Population_C", "forage_leech"), ("BP_LeechForagable_C", "forage_leech")] {
            assert_eq!(art_for(class).map(|i| ARTS[i].set), Some(set), "{class}");
        }
        assert!(art_for("BP_StoneResourceA_Population_C").is_none());
        assert!(art_for("BP_Plant_VenomousTentacula_C").is_some());
    }
}
