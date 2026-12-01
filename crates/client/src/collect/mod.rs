//! World interactivity (backlog item 6, docs/design/collectibles.md): collectibles & puzzles.
//! Networked play only (`openhl play --connect`) — same posture as `floo`/`dungeons`: the data,
//! the per-player progress and the shared (brazier/trial) truth are all server-authoritative
//! (`server::collectibles`).
//!
//! - **Local optimism**: the objects module's own `apply_requests` (single-player authority,
//!   `crates/client/src/objects/behave.rs`) still flips `InteractState` the instant you press E —
//!   that's cosmetic (the glow/hide), not the record of what you've found. [`send_use_requests`]
//!   additionally forwards the same E-press to the server as an `ObjectUseRequest` whenever
//!   online; the server's answer ([`shared::net::CollectibleFound`] / [`shared::net::ChestLooted`]
//!   for the per-player kinds, replicated `InteractState` for the shared ones via
//!   [`apply_shared_state`]) is the actual truth, persisted locally ([`progress`]).
//! - **Collection log** ([`log_ui`]): `L` toggles a small HL-themed panel of totals per kind, plus
//!   a toast banner on new finds.
//! - **Bot verification** (docs/design/collectibles.md "Verification"): bots have no E key;
//!   `use` script steps bump [`PendingUse`] instead (no OS input injection, the same posture as
//!   `floo::PendingBotUi`); [`apply_bot_use`] turns that into the same `InteractRequest` a real
//!   keypress would.

pub mod data;
pub mod log_ui;
pub mod progress;

use bevy::prelude::*;
use lightyear::prelude::{Connected, MessageSender, client::Remote};
use shared::net::{InteractState as NetState, ObjectUseRequest, ReliableChannel, WorldObjectId};

use crate::{
    net::NetClient,
    objects::{self, InteractAction, InteractKind, InteractRequest, InteractState, WorldObject},
};

/// Bot scripts have no E key; `use` steps push here instead (no OS input injection, the same
/// posture as `floo::PendingBotUi` / `net::bot`'s `shot` -> `PendingShots`).
#[derive(Resource, Default)]
pub struct PendingUse(pub u32);

pub struct CollectPlugin;

impl Plugin for CollectPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<progress::Announce>()
            .init_resource::<progress::Progress>()
            .init_resource::<log_ui::LogState>()
            .init_resource::<log_ui::ToastTimer>()
            .init_resource::<PendingUse>()
            .add_systems(Startup, (progress::load, log_ui::build_root, log_ui::build_toast))
            .add_systems(
                Update,
                (apply_bot_use, send_use_requests, apply_shared_state, progress::apply_sync, progress::apply, log_ui::toggle, log_ui::rebuild, log_ui::toast)
                    .chain()
                    .in_set(super::net::NetSet),
            );
    }
}

/// Turns a `PendingUse` bump into the same `InteractRequest` a real E press would (nearest
/// interactable in reach, `objects::behave::interact_input`'s own logic).
fn apply_bot_use(
    mut pending: ResMut<PendingUse>,
    settings: Res<objects::ObjectSettings>,
    players: Query<&GlobalTransform, With<crate::camera::LocalPlayer>>,
    objs: Query<(Entity, &GlobalTransform), With<InteractState>>,
    mut req: MessageWriter<InteractRequest>,
) {
    if pending.0 == 0 {
        return;
    }
    pending.0 -= 1;
    let Some(p) = players.iter().next().map(GlobalTransform::translation) else { return };
    let best = objs.iter().map(|(e, t)| (e, t.translation().distance(p))).filter(|(_, d)| *d <= settings.interact_radius).min_by(|a, b| a.1.total_cmp(&b.1));
    if let Some((e, _)) = best {
        req.write(InteractRequest { object: e, action: InteractAction::Use });
    }
}

/// Forwards an E-press (`InteractRequest { action: Use }`) on a server-owned kind (collectibles,
/// chests, Merlin Trial pieces — not doors/gates, which stay purely proximity-driven) to the
/// server, whenever online.
fn send_use_requests(mut reqs: MessageReader<InteractRequest>, objs: Query<(&WorldObject, &InteractState)>, mut client: Query<&mut MessageSender<ObjectUseRequest>, (With<NetClient>, With<Connected>)>) {
    let Ok(mut tx) = client.single_mut() else { return };
    for r in reqs.read() {
        if !matches!(r.action, InteractAction::Use) {
            continue;
        }
        let Ok((obj, st)) = objs.get(r.object) else { continue };
        // (A padlocked chest is picked first: `crate::alohomora` sends the use once unlocked.)
        if matches!(st.kind, InteractKind::Collectible | InteractKind::Trial | InteractKind::Chest) && !st.locked {
            tx.send::<ReliableChannel>(ObjectUseRequest(obj.id.clone()));
        }
    }
}

/// Applies the server's shared (world-wide) brazier/trial state onto this client's own objects,
/// matched by the stable object id (mirrors `net::doors::apply_server_doors`, simpler: no
/// close-behind-you latch, lit/solved never goes back to unlit/unsolved). A brute match (not an
/// id index) — fine at this milestone's object counts; see the design doc's "Known gaps".
fn apply_shared_state(server: Query<(&WorldObjectId, &NetState), With<Remote>>, mut local: Query<(&WorldObject, &mut InteractState)>) {
    for (id, net_st) in &server {
        for (obj, mut st) in &mut local {
            if obj.id == id.0 && matches!(obj.family.as_str(), "brazier" | "trial_lumos" | "trial_pulley") && st.open != net_st.open {
                st.open = net_st.open;
            }
        }
    }
}
