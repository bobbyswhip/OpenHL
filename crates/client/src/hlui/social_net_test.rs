//! Social pass (protocol 0037): every new request crosses a real lightyear link, as
//! `econ_net_test` does for the economy.
//!
//! A client app with the real [`super::groups::GroupsNetPlugin`] connects over UDP on loopback to a
//! minimal lightyear server (same `ProtocolPlugin`). The test asserts:
//! - `/group`, `/mentor` and `/duel` commands reach the server as `GroupsRequest`s and each
//!   `GroupsSync` answer lands in the client's `GroupsView`;
//! - a `/p` line (group chat, `ChatChannel::Group`) reaches the server and its Group `ChatLine` comes
//!   back;
//! - a player's replicated `Nameplate` (house, title, Dark, Combat Level, group) arrives on the
//!   client.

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
    appearance::House,
    groups::{GroupsRequest, GroupsSync, Mate, Nameplate},
    net::{DEV_PRIVATE_KEY, PROTOCOL_ID, ProtocolPlugin, ReliableChannel, tick_duration},
    plugin_ui::{ChatChannel, ChatLine, ChatSend},
};

use crate::net::NetClient;

#[derive(Resource, Default)]
struct Heard(Vec<String>);

/// Chat lines the client took.
#[derive(Resource, Default)]
struct Lines(Vec<ChatLine>);

fn free_port() -> u16 {
    UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|s| s.local_addr()).map(|a| a.port()).expect("a free loopback port")
}

fn answer(
    mut heard: ResMut<Heard>,
    mut groups_rx: Query<(Entity, &mut MessageReceiver<GroupsRequest>), With<ClientOf>>,
    mut chat_rx: Query<(Entity, &mut MessageReceiver<ChatSend>), With<ClientOf>>,
    mut tx: Query<(&mut MessageSender<GroupsSync>, &mut MessageSender<ChatLine>), With<ClientOf>>,
) {
    for (e, mut rx) in &mut groups_rx {
        for r in rx.receive() {
            heard.0.push(format!("groups {r:?}"));
            if let Ok(mut t) = tx.get_mut(e) {
                t.0.send::<ReliableChannel>(GroupsSync { ok: true, text: format!("heard {r:?}"), group: vec![Mate { name: "Ada".into(), pos: Some(Vec3::X), ..default() }], ..default() });
            }
        }
    }
    for (e, mut rx) in &mut chat_rx {
        for c in rx.receive() {
            heard.0.push(format!("chat {}", c.text));
            if let Some(t) = c.text.strip_prefix("/p ")
                && let Ok(mut s) = tx.get_mut(e)
            {
                s.1.send::<ReliableChannel>(ChatLine { channel: ChatChannel::Group, from: Some("Ada".into()), text: t.to_owned(), system: false });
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

fn take_lines(mut lines: ResMut<Lines>, mut rx: Query<&mut MessageReceiver<ChatLine>, With<NetClient>>) {
    for mut r in &mut rx {
        lines.0.extend(r.receive());
    }
}

fn client_app(server: SocketAddr) -> (App, Entity) {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, StatesPlugin))
        .add_plugins(ClientPlugins { tick_duration: tick_duration() })
        .add_plugins(ProtocolPlugin)
        .add_plugins(super::groups::GroupsNetPlugin)
        .init_resource::<Lines>()
        .add_systems(Update, take_lines);
    let auth = Authentication::Manual { server_addr: server, client_id: 0x50c1, private_key: DEV_PRIVATE_KEY, protocol_id: PROTOCOL_ID };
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
fn every_social_request_reaches_the_server_and_its_answer_comes_back() {
    let addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), free_port());
    let mut server = server_app(addr);
    let (mut client, link) = client_app(addr);
    {
        let e = client.world().entity(link);
        assert!(e.contains::<MessageSender<GroupsRequest>>(), "groups sender");
        assert!(e.contains::<MessageSender<ChatSend>>(), "chat sender");
    }
    client.world_mut().trigger(Connect { entity: link });
    assert!(pump(&mut server, &mut client, 15.0, |_, c| c.world().entity(link).contains::<Connected>()), "the client never connected to the loopback test server");

    // A player's plate, replicated to everyone.
    let plate = Nameplate { house: Some(House::Ravenclaw), title: "Mentor".into(), dark: true, cl: 14, group: 3 };
    server.world_mut().spawn((plate.clone(), Replicate::to_clients(NetworkTarget::All)));

    // One request of each kind, through the entry points chat and bot steps use.
    for line in ["/group invite Ada", "/group accept", "/mentor Ada", "/duel Ada 3 20g", "/duel ladder", "/duel club"] {
        assert!(super::groups::command(line), "{line}: not a group / mentor / duel command");
    }
    {
        let mut q = client.world_mut().query_filtered::<&mut MessageSender<ChatSend>, With<NetClient>>();
        for mut s in q.iter_mut(client.world_mut()) {
            s.send::<ReliableChannel>(ChatSend { channel: ChatChannel::Say, to: None, text: "/p meet at the Viaduct".into() });
        }
    }
    let expect = ["groups Group(Invite", "groups Group(Accept", "groups Mentor(Offer", "groups Duel(Challenge", "groups Duel(Ladder", "groups Duel(Club", "chat /p meet"];
    let all_heard = |s: &App| {
        let h = &s.world().resource::<Heard>().0;
        expect.iter().all(|want| h.iter().any(|got| got.starts_with(want)))
    };
    let answered = |c: &mut App| {
        let synced = c.world().resource::<super::groups::GroupsView>().sync.as_ref().is_some_and(|s| s.ok && s.text.contains("Club") && s.group.len() == 1);
        let chat = c.world().resource::<Lines>().0.iter().any(|l| l.channel == ChatChannel::Group && l.text == "meet at the Viaduct");
        let mut q = c.world_mut().query::<&Nameplate>();
        let plated = q.iter(c.world()).any(|p| *p == plate);
        synced && chat && plated
    };
    let ok = pump(&mut server, &mut client, 15.0, |s, c| all_heard(s) && answered(c));
    let heard = server.world().resource::<Heard>().0.clone();
    assert!(all_heard(&server), "the server heard only {heard:?}; expected {expect:?}");
    assert!(ok, "the server heard every request ({heard:?}) but the client did not take every answer / the replicated plate");
    pump(&mut server, &mut client, 2.0, |_, _| false);
    assert!(client.world().entity(link).contains::<Connected>(), "the link dropped after the round trips");
}
