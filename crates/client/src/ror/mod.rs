//! Room of Requirement decorating, client side (ror-decor pass, 2026-11-01; protocol 0038;
//! `shared::ror`, `server::ror`).
//!
//! - **Net** ([`RorNetPlugin`], also headless): sends the [`RorRequest`]s queued by chat lines, bot steps
//!   and the HUD ([`command`], [`push`]), keeps the server's last [`RorSync`] ([`RorView`]) and logs each
//!   one (the bot harness reads it).
//! - **Catalog** ([`RorCatalogView`]): HL's decor data from the player's own game DB, the same rules
//!   the server uses (`data`, compiled into `openhl-server` too).
//! - **Decor** ([`render`], windowed): every object of the Room you are in, as HL's own meshes
//!   (`DT_DbAssetMap_TransfigurationObjectDefinition` → the object's Blueprint → its static meshes),
//!   in HL's style variant, tinted with HL's Colovaria swatch.
//! - **Shell** ([`shell`], windowed): HL's conjured Room structure in the Room's style (ror-shell).
//! - **HUD** ([`hud`], windowed): HL's own conjuration HUD (`UI_BP_ConjurationHUD`), opened by casting
//!   Conjuration in your Room (or `/decor` in chat).
//!
//! Escapes: `OPENHL_ROR_HUD=0` (no HUD: chat commands only), `OPENHL_ROR_DECOR_MESHES=0` (decor isn't
//! drawn), `OPENHL_ROR_TINT=0` (no Colovaria tint).

pub mod data;
pub mod hud;
pub mod render;
pub mod shell;
#[cfg(test)]
mod net_test;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bevy::prelude::*;
use bevy::tasks::{AsyncComputeTaskPool, Task, block_on};
use lightyear::prelude::*;
use shared::{
    net::ReliableChannel,
    ror::{RorRequest, RorSync},
};

use self::data::DecorCatalog;
use crate::net::NetClient;

/// Requests waiting for the link (chat lines, bot steps, the HUD).
static OUT: Mutex<Vec<RorRequest>> = Mutex::new(Vec::new());

/// Set when Conjuration is cast (`crate::utility`): the HUD opens if you are in your Room.
static CONJURE_CAST: AtomicBool = AtomicBool::new(false);

/// `crate::utility`'s Conjuration cast.
pub fn conjuration_cast() {
    CONJURE_CAST.store(true, Ordering::Relaxed);
}

/// Takes the Conjuration cast flag.
pub fn take_conjuration_cast() -> bool {
    CONJURE_CAST.swap(false, Ordering::Relaxed)
}

/// Queues a request.
pub fn push(r: RorRequest) {
    OUT.lock().unwrap_or_else(|e| e.into_inner()).push(r);
}

/// A chat line or bot step that is a decorating or Room-visit command: queued, `true`.
pub fn command(line: &str) -> bool {
    match shared::ror::parse_command(line) {
        Some(r) => {
            // `/decor` opens the HUD too (windowed).
            if line.trim().eq_ignore_ascii_case("/decor") {
                hud::open();
            }
            push(r);
            true
        }
        None => false,
    }
}

/// The Room as the server last described it.
#[derive(Resource, Default)]
pub struct RorView {
    pub sync: Option<RorSync>,
    /// Real seconds when `sync` arrived.
    pub at: f32,
    /// A line to show (taken by the toast system).
    pub line: Option<String>,
}

/// HL's decor catalog, once loaded from the game DB.
#[derive(Resource, Default, Clone)]
pub struct RorCatalogView(pub Option<Arc<DecorCatalog>>);

#[derive(Resource)]
struct CatalogTask(Task<anyhow::Result<DecorCatalog>>);

pub struct RorNetPlugin;

impl Plugin for RorNetPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<RorView>().add_systems(Update, net_io.in_set(crate::net::NetSet));
    }
}

// RC58 econ-netfix pattern: the sender and the receiver are separate queries; the receiver only
// exists once the server's first `RorSync` has arrived.
pub(crate) fn net_io(time: Res<Time<Real>>, mut view: ResMut<RorView>, mut client: Query<&mut MessageSender<RorRequest>, (With<NetClient>, With<Connected>)>, mut rx: Query<&mut MessageReceiver<RorSync>, With<NetClient>>) {
    for s in rx.iter_mut().flat_map(|mut rx| rx.receive().collect::<Vec<_>>()) {
        if !s.text.is_empty() {
            info!("ror: {}{}", if s.ok { "" } else { "refused: " }, s.text);
            view.line = Some(s.text.clone());
        }
        info!(
            "ror:   room {} ({}){}: {} object(s), budget {}/{}, {} known, visitors {:?}, invites {:?}",
            if s.host.is_empty() { "?" } else { &s.host },
            if s.mine { "mine" } else { "visiting" },
            if s.inside { " inside" } else { "" },
            s.items.len(),
            s.budget.0,
            s.budget.1,
            s.known.len(),
            s.visitors,
            s.invites
        );
        view.sync = Some(s);
        view.at = time.elapsed_secs();
    }
    // Not connected yet: requests stay queued in `OUT` until the link is up.
    let Ok(mut tx) = client.single_mut() else { return };
    for r in std::mem::take(&mut *OUT.lock().unwrap_or_else(|e| e.into_inner())) {
        info!("ror: sending {r:?}");
        tx.send::<ReliableChannel>(r);
    }
}

/// The windowed parts: the catalog, the decor and the HUD.
pub fn register(app: &mut App) {
    app.init_resource::<RorView>().init_resource::<RorCatalogView>().add_systems(Startup, start_catalog).add_systems(Update, (poll_catalog, toasts).in_set(crate::net::NetSet));
    render::register(app);
    shell::register(app);
    hud::register(app);
}

fn start_catalog(mut commands: Commands) {
    let task = AsyncComputeTaskPool::get().spawn(async move {
        let install = hlassets::locate::find_install()?;
        let db = hlassets::gamedb::GameDb::open(&install)?;
        Ok(DecorCatalog::from_rows(&db.conjuration_rows()?))
    });
    commands.insert_resource(CatalogTask(task));
}

fn poll_catalog(mut commands: Commands, task: Option<ResMut<CatalogTask>>, mut cat: ResMut<RorCatalogView>) {
    let Some(mut t) = task else { return };
    if !t.0.is_finished() {
        return;
    }
    match block_on(&mut t.0) {
        Ok(c) => {
            info!("ror: HL decor catalog: {} kinds, {} placement spots, budget {}", c.kinds.len(), c.spots.len(), c.budget_cap);
            cat.0 = Some(Arc::new(c));
        }
        Err(e) => warn!("ror: no decor catalog ({e:#})"),
    }
    commands.remove_resource::<CatalogTask>();
}

fn toasts(mut view: ResMut<RorView>, mut out: MessageWriter<crate::hlui::hudextra::HlTextToast>) {
    if let Some(l) = view.line.take() {
        out.write(crate::hlui::hudextra::HlTextToast(l));
    }
}

/// The display name of a kind or recipe (`Sanc_FreeStandingClock` → "Free Standing Clock"), as the
/// server words it.
pub fn label(id: &str) -> String {
    let s = id.strip_prefix("Recipe_Transfiguration_").unwrap_or(id);
    let s = s.strip_prefix("Sanc_").unwrap_or(s);
    let mut out = String::new();
    for (i, c) in s.replace('_', " ").chars().enumerate() {
        if i > 0 && c.is_uppercase() && !out.ends_with(' ') && !out.chars().last().is_some_and(|p| p.is_uppercase()) {
            out.push(' ');
        }
        out.push(c);
    }
    out.trim().to_owned()
}

/// Am I inside the Room of Requirement (my local player's replicated world)?
pub fn in_room(world: Option<&shared::net::PlayerWorld>) -> bool {
    matches!(world, Some(shared::net::PlayerWorld::Dungeon(k)) if k.eq_ignore_ascii_case(shared::ror::ROOM_KEY))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_the_room() {
        // `command` itself is exercised by `ror_net_test` (it shares the queue with the link).
        assert!(shared::ror::parse_command("/decor conjure Sanc_Chair spot 2").is_some());
        assert!(shared::ror::parse_command("/room pay").is_none(), "the plot's rent stays `client::gathering`'s");
        assert_eq!(label("Sanc_ThreeSeaterSofa"), "Three Seater Sofa");
        assert_eq!(label("Recipe_Transfiguration_Sanc_HouseBanner_Wall"), "House Banner Wall");
        assert!(in_room(Some(&shared::net::PlayerWorld::Dungeon("Sanctuary".into()))));
        assert!(!in_room(Some(&shared::net::PlayerWorld::Overland)));
        assert!(!in_room(None));
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((net_io, poll_catalog, toasts));
        s.initialize(&mut world).unwrap();
    }
}
