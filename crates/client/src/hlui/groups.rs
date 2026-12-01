//! Social pass, client side (docs/design/social.md): study groups, mentoring and formal duels.
//!
//! - **Net** ([`GroupsNetPlugin`], also headless): sends the [`GroupsRequest`]s queued by chat lines
//!   and bot steps ([`command`]: `/group ...`, `/mentor ...`, `/duel ...`), keeps the server's last
//!   [`GroupsSync`] ([`GroupsView`]) and logs each one (the bot harness reads it). Group chat is
//!   `/p <text>`, an ordinary chat line the server routes.
//! - **HUD** (windowed, [`register`]): each line the server sends shows as HL's text toast; study
//!   group mates and your mentor are HL compass icons (`UI_BP_CompassIcon`, HL's other-player map
//!   icon) with their distance, and pins on HL's map; mates' minimap icons are tinted. The name plate
//!   over every player (house crest, title, the Dark marker) is `hlui::combat`'s.

use std::sync::Mutex;

use bevy::prelude::*;
use lightyear::prelude::*;
use shared::{
    groups::{GroupsRequest, GroupsSync},
    net::ReliableChannel,
};

use crate::net::NetClient;

/// Requests waiting for the link (chat lines, bot steps).
static OUT: Mutex<Vec<GroupsRequest>> = Mutex::new(Vec::new());

/// A chat line or bot step that is a group / mentor / duel command: queued, `true`.
pub fn command(line: &str) -> bool {
    match shared::groups::parse_command(line) {
        Some(r) => {
            OUT.lock().unwrap_or_else(|e| e.into_inner()).push(r);
            true
        }
        None => false,
    }
}

/// The social state as the server last described it.
#[derive(Resource, Default)]
pub struct GroupsView {
    pub sync: Option<GroupsSync>,
    /// Real seconds when `sync` arrived.
    pub at: f32,
    /// A line to show (taken by the toast system).
    pub line: Option<String>,
}

impl GroupsView {
    /// My study group's other members' names.
    pub fn mates<'a>(&'a self, me: Option<&'a str>) -> impl Iterator<Item = &'a shared::groups::Mate> + 'a {
        self.sync.iter().flat_map(|s| s.group.iter()).filter(move |m| Some(m.name.as_str()) != me)
    }
}

pub struct GroupsNetPlugin;

impl Plugin for GroupsNetPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<GroupsView>().add_systems(Update, net_io.in_set(crate::net::NetSet));
    }
}

// RC58 econ-netfix pattern: the sender and the receiver are separate queries; the receiver only
// exists once the server's first `GroupsSync` has arrived.
pub(crate) fn net_io(time: Res<Time<Real>>, mut view: ResMut<GroupsView>, mut client: Query<&mut MessageSender<GroupsRequest>, (With<NetClient>, With<Connected>)>, mut rx: Query<&mut MessageReceiver<GroupsSync>, With<NetClient>>) {
    for s in rx.iter_mut().flat_map(|mut rx| rx.receive().collect::<Vec<_>>()) {
        if !s.text.is_empty() {
            info!("groups: {}{}", if s.ok { "" } else { "refused: " }, s.text);
            view.line = Some(s.text.clone());
        }
        if s.group.len() != view.sync.as_ref().map_or(0, |v| v.group.len()) {
            info!("groups:   study group {:?}", s.group.iter().map(|m| m.name.as_str()).collect::<Vec<_>>());
        }
        if let Some(d) = &s.duel {
            info!("groups:   duel v {} {}-{} (first to {}, stake {}, rated {})", d.opponent, d.score.0, d.score.1, d.rounds, d.stake, d.rated);
        }
        for r in &s.ladder {
            info!("groups:   Crossed Wands {} {} ({}-{})", r.name, r.rating, r.wins, r.losses);
        }
        view.sync = Some(s);
        view.at = time.elapsed_secs();
    }
    // Not connected yet: requests stay queued in `OUT` until the link is up.
    let Ok(mut tx) = client.single_mut() else { return };
    for r in std::mem::take(&mut *OUT.lock().unwrap_or_else(|e| e.into_inner())) {
        info!("groups: sending {r:?}");
        tx.send::<ReliableChannel>(r);
    }
}

/// Mates on the map (name, Bevy position): `hlui::map` pins them with HL's other-player icon.
#[derive(Resource, Default, Debug, Clone, PartialEq)]
pub struct GroupPins(pub Vec<(String, Vec3)>);

pub fn register(app: &mut App) {
    app.init_resource::<GroupsView>().init_resource::<GroupPins>().add_systems(Update, (toasts, beacons).in_set(crate::net::NetSet));
}

fn toasts(mut view: ResMut<GroupsView>, mut out: MessageWriter<super::hudextra::HlTextToast>) {
    if let Some(l) = view.line.take() {
        out.write(super::hudextra::HlTextToast(l));
    }
}

/// The compass icons and map pins for my mates and my mentor.
pub fn beacon_points(view: &GroupsView, me: Option<&str>) -> Vec<(String, Vec3)> {
    let mut v: Vec<(String, Vec3)> = view.mates(me).filter_map(|m| m.pos.map(|p| (m.name.clone(), p))).collect();
    if let Some(s) = &view.sync
        && let (Some(name), Some(p)) = (&s.mentor.mentor, s.mentor.mentor_pos)
        && !v.iter().any(|(n, _)| n == name)
    {
        v.push((name.clone(), p));
    }
    v
}

fn beacons(view: Res<GroupsView>, status: Option<Res<crate::net::NetStatus>>, mut req: ResMut<super::hudextra::HudRequests>, mut pins: ResMut<GroupPins>) {
    let me = status.as_deref().and_then(|s| s.joined_as.as_deref());
    let pts = beacon_points(&view, me);
    // A little above the head, like HL's quest beacons over an NPC.
    let want: Vec<(Vec3, &'static str)> = pts.iter().map(|(_, p)| (*p + Vec3::Y * 2.0, super::map::ICON_OTHER)).collect();
    if req.group != want {
        req.group = want;
    }
    if pins.0 != pts {
        pins.0 = pts;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::groups::{Mate, MentorView};

    #[test]
    fn mates_and_mentor_become_beacons() {
        let mut v = GroupsView::default();
        assert!(beacon_points(&v, Some("Ada")).is_empty());
        v.sync = Some(GroupsSync {
            group: vec![
                Mate { name: "Ada".into(), pos: Some(Vec3::ZERO), ..default() },
                Mate { name: "Ben".into(), pos: Some(Vec3::X), ..default() },
                Mate { name: "Cora".into(), pos: None, ..default() },
            ],
            mentor: MentorView { mentor: Some("Dov".into()), mentor_pos: Some(Vec3::Z), ..default() },
            ..default()
        });
        let p = beacon_points(&v, Some("Ada"));
        assert_eq!(p, vec![("Ben".to_owned(), Vec3::X), ("Dov".to_owned(), Vec3::Z)], "me and a mate in another world are left out");
    }

    #[test]
    fn systems_initialise() {
        let mut w = World::new();
        let mut a = IntoSystem::into_system(net_io);
        a.initialize(&mut w);
        let mut b = IntoSystem::into_system(beacons);
        b.initialize(&mut w);
        let mut c = IntoSystem::into_system(toasts);
        c.initialize(&mut w);
    }
}
