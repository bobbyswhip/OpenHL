//! ror-decor pass (protocol 0038): every decorating and Room-visit request crosses a real lightyear
//! link, as `hlui::econ_net_test` / `social_net_test` do.
//!
//! A client app with the real [`super::RorNetPlugin`] connects over UDP on loopback to a minimal
//! lightyear server (same `ProtocolPlugin`). The test asserts every `/decor` and `/room visit|invite|...`
//! command reaches the server as a `RorRequest`, and each `RorSync` answer (with its decor) lands in the
//! client's `RorView`. The client's `RorSync` receiver only exists after the first message, so the
//! sender and receiver are separate queries (`super::net_io`).

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use bevy::prelude::*;
use bevy::state::app::StatesPlugin;
use lightyear::prelude::{
    client::{ClientPlugins, NetcodeClient, NetcodeConfig as ClientNetcodeConfig},
    server::{ClientOf, NetcodeConfig, NetcodeServer, ServerPlugins, ServerUdpIo, Start},
    *,
};
use shared::{
    net::{DEV_PRIVATE_KEY, PROTOCOL_ID, ProtocolPlugin, ReliableChannel, tick_duration},
    ror::{DecorItem, RorRequest, RorSync},
};

use crate::net::NetClient;

#[derive(Resource, Default)]
struct Heard(Vec<String>);


fn free_port() -> u16 {
    UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|s| s.local_addr()).map(|a| a.port()).expect("a free loopback port")
}

fn answer(mut heard: ResMut<Heard>, mut rx: Query<(Entity, &mut MessageReceiver<RorRequest>), With<ClientOf>>, mut tx: Query<&mut MessageSender<RorSync>, With<ClientOf>>) {
    for (e, mut r) in &mut rx {
        for q in r.receive() {
            heard.0.push(format!("{q:?}"));
            if let Ok(mut t) = tx.get_mut(e) {
                let item = DecorItem { uid: 1, kind: "Sanc_Chair".into(), variant: 1, colour: 2, pos: Vec3::new(1.0, 0.0, 2.0), yaw: 0.5, spot: Some(0) };
                t.send::<ReliableChannel>(RorSync { ok: true, text: format!("heard {q:?}"), host: "Ada".into(), mine: true, inside: true, items: vec![item], ..default() });
            }
        }
    }
}

fn server_app(addr: SocketAddr) -> App {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, StatesPlugin))
        .add_plugins(ServerPlugins { tick_duration: tick_duration() })
        .add_plugins(ProtocolPlugin)
        .init_resource::<Heard>()
        .add_observer(|trigger: On<Add, LinkOf>, mut commands: Commands| {
            commands.entity(trigger.entity).insert(ReplicationSender);
        })
        .add_systems(Update, answer);
    let server = app
        .world_mut()
        .spawn((
            NetcodeServer::new(NetcodeConfig { protocol_id: PROTOCOL_ID, private_key: DEV_PRIVATE_KEY, ..default() }),
            LocalAddr(addr),
            ServerUdpIo::default(),
            Server::new(None),
        ))
        .id();
    app.finish();
    app.cleanup();
    app.world_mut().trigger(Start { entity: server });
    app
}

fn client_app(server: SocketAddr) -> (App, Entity) {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, StatesPlugin)).add_plugins(ClientPlugins { tick_duration: tick_duration() }).add_plugins(ProtocolPlugin).add_plugins(super::RorNetPlugin);
    let auth = Authentication::Manual { server_addr: server, client_id: 0x50c2, private_key: DEV_PRIVATE_KEY, protocol_id: PROTOCOL_ID };
    let netcode = NetcodeClient::new(auth, ClientNetcodeConfig { token_expire_secs: -1, ..default() }).expect("netcode client");
    let link = app
        .world_mut()
        .spawn((NetClient, Client, ReplicationReceiver, Link::default(), LocalAddr(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0)), PeerAddr(server), netcode, UdpIo::default()))
        .id();
    app.finish();
    app.cleanup();
    (app, link)
}

fn pump(server: &mut App, client: &mut App, secs: f32, mut done: impl FnMut(&mut App, &mut App) -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs_f32(secs);
    while Instant::now() < end {
        server.update();
        client.update();
        if done(server, client) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    false
}

#[test]
fn every_decor_request_reaches_the_server_and_its_answer_comes_back() {
    let addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), free_port());
    let mut server = server_app(addr);
    let (mut client, link) = client_app(addr);
    assert!(client.world().entity(link).contains::<MessageSender<RorRequest>>(), "ror sender");
    client.world_mut().trigger(Connect { entity: link });
    assert!(pump(&mut server, &mut client, 15.0, |_, c| c.world().entity(link).contains::<Connected>()), "the client never connected to the loopback test server");
    for line in [
        "/decor conjure Sanc_Chair style 1 colour blue spot 0",
        "/decor move 1 here",
        "/decor style 1 0 red",
        "/decor vanish 1",
        "/room visit Ada",
        "/room invite group",
        "/room uninvite Ben",
        "/room guests group",
        "/decor",
    ] {
        assert!(super::command(line), "{line}: not a decor / Room command");
    }
    let expect = ["Conjure", "Move", "Restyle", "Vanish", "Visit", "Invite", "Uninvite", "Guests", "Sync"];
    let all_heard = |s: &App| {
        let h = &s.world().resource::<Heard>().0;
        expect.iter().all(|want| h.iter().any(|got| got.starts_with(want)))
    };
    let answered = |c: &mut App| c.world().resource::<super::RorView>().sync.as_ref().is_some_and(|s| s.ok && s.text.contains("Sync") && s.items.len() == 1 && s.items[0].spot == Some(0));
    let ok = pump(&mut server, &mut client, 15.0, |s, c| all_heard(s) && answered(c));
    let heard = server.world().resource::<Heard>().0.clone();
    assert!(all_heard(&server), "the server heard only {heard:?}; expected {expect:?}");
    assert!(ok, "the server heard every request ({heard:?}) but the client did not take the answers");
    pump(&mut server, &mut client, 2.0, |_, _| false);
    assert!(client.world().entity(link).contains::<Connected>(), "the link dropped after the round trips");
}
