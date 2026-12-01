//! RC58 econ-netfix: every economy request crosses a real lightyear link.
//!
//! A client app with the real net plugins (trade + Owl Post, Exchange + commission delivery, Loom /
//! crafts / house projects, the banker's vault, gathering / plots / Vivarium) connects over UDP on
//! loopback to a minimal lightyear server (same `ProtocolPlugin`) that answers each request with
//! its sync. The test asserts the server heard every request and the client took every answer.
//!
//! RC58 shipped with these requests never leaving the client: lightyear 0.30 inserts a
//! `MessageSender<M>` on the link entity up front but a `MessageReceiver<M>` only when the first
//! `M` arrives, so `net_io` systems that took one tuple query over both never ran.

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
    bank::{BANKER_ID, BankRequest, BankSync},
    crafts::{CraftsRequest, CraftsSync},
    exchange::{ExchangeRequest, ExchangeSync},
    gathering::{GatherAction, GatherRequest, GatherResult, ROR_PLOT_STATION},
    net::{DEV_PRIVATE_KEY, PROTOCOL_ID, ProtocolPlugin, ReliableChannel, tick_duration},
    quests::QuestAction,
    trade::{MailArrived, MailList, MailRequest, TradePhase, TradeRequest, TradeSync},
};

use crate::net::NetClient;

/// What the test server heard (one line per request).
#[derive(Resource, Default)]
struct Heard(Vec<String>);

fn free_port() -> u16 {
    UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|s| s.local_addr()).map(|a| a.port()).expect("a free loopback port")
}

#[allow(clippy::type_complexity, clippy::too_many_arguments)]
fn answer(
    mut heard: ResMut<Heard>,
    mut trade_rx: Query<(Entity, &mut MessageReceiver<TradeRequest>), With<ClientOf>>,
    mut mail_rx: Query<(Entity, &mut MessageReceiver<MailRequest>), With<ClientOf>>,
    mut ex_rx: Query<(Entity, &mut MessageReceiver<ExchangeRequest>), With<ClientOf>>,
    mut quest_rx: Query<(Entity, &mut MessageReceiver<QuestAction>), With<ClientOf>>,
    mut crafts_rx: Query<(Entity, &mut MessageReceiver<CraftsRequest>), With<ClientOf>>,
    mut bank_rx: Query<(Entity, &mut MessageReceiver<BankRequest>), With<ClientOf>>,
    mut gather_rx: Query<(Entity, &mut MessageReceiver<GatherRequest>), With<ClientOf>>,
    mut tx: Query<
        (
            &mut MessageSender<TradeSync>,
            &mut MessageSender<MailList>,
            &mut MessageSender<MailArrived>,
            &mut MessageSender<ExchangeSync>,
            &mut MessageSender<CraftsSync>,
            &mut MessageSender<BankSync>,
            &mut MessageSender<GatherResult>,
        ),
        With<ClientOf>,
    >,
) {
    for (e, mut rx) in &mut trade_rx {
        for r in rx.receive() {
            heard.0.push(format!("trade {r:?}"));
            if let Ok(mut t) = tx.get_mut(e) {
                t.0.send::<ReliableChannel>(TradeSync { phase: TradePhase::Open, partner: "Bob".into(), ..default() });
            }
        }
    }
    for (e, mut rx) in &mut mail_rx {
        for r in rx.receive() {
            heard.0.push(format!("mail {r:?}"));
            let first = !heard.0.iter().rev().skip(1).any(|h| h.starts_with("mail "));
            if let Ok(mut t) = tx.get_mut(e) {
                t.1.send::<ReliableChannel>(MailList { at_post: true, ..default() });
                // One unsolicited push (the client has no MailArrived receiver until it lands; the
                // client answers it with another `List`, so only the first request gets one).
                if first {
                    t.2.send::<ReliableChannel>(MailArrived { from: "Bob".into() });
                }
            }
        }
    }
    for (e, mut rx) in &mut ex_rx {
        for r in rx.receive() {
            heard.0.push(format!("exchange {r:?}"));
            if let Ok(mut t) = tx.get_mut(e) {
                t.3.send::<ReliableChannel>(ExchangeSync { tax_permille: 20, ..default() });
            }
        }
    }
    for (_, mut rx) in &mut quest_rx {
        for r in rx.receive() {
            heard.0.push(format!("quest {r:?}"));
        }
    }
    for (e, mut rx) in &mut crafts_rx {
        for r in rx.receive() {
            heard.0.push(format!("crafts {r:?}"));
            if let Ok(mut t) = tx.get_mut(e) {
                t.4.send::<ReliableChannel>(CraftsSync { ok: true, text: "ok".into(), ..default() });
            }
        }
    }
    for (e, mut rx) in &mut bank_rx {
        for r in rx.receive() {
            heard.0.push(format!("bank {r:?}"));
            if let Ok(mut t) = tx.get_mut(e) {
                t.5.send::<ReliableChannel>(BankSync { ok: true, gold: 7, ..default() });
            }
        }
    }
    for (e, mut rx) in &mut gather_rx {
        for GatherRequest(a) in rx.receive() {
            heard.0.push(format!("gather {a:?}"));
            if let Ok(mut t) = tx.get_mut(e) {
                t.6.send::<ReliableChannel>(GatherResult { ok: true, action: "plant".into(), ..default() });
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
        // As the real server's `on_new_link`.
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
    app.add_plugins((MinimalPlugins, StatesPlugin))
        .add_plugins(ClientPlugins { tick_duration: tick_duration() })
        .add_plugins(ProtocolPlugin)
        .add_plugins(super::trade::TradeNetPlugin)
        .add_plugins(super::exchange::ExchangeNetPlugin)
        .add_plugins(super::loom::LoomNetPlugin)
        .add_plugins(crate::gathering::GatheringNetPlugin)
        // The banker's vault (windowed `vendor::register` runs it with the screen systems).
        .init_resource::<super::vendor::HlVendorUi>()
        .init_resource::<super::vendor::BankView>()
        .init_resource::<crate::inventory::PlayerInventory>()
        .init_resource::<crate::inventory::LastFeedback>()
        .init_resource::<ButtonInput<KeyCode>>()
        .add_systems(Update, super::vendor::bank_net);
    let auth = Authentication::Manual { server_addr: server, client_id: 0x5eed, private_key: DEV_PRIVATE_KEY, protocol_id: PROTOCOL_ID };
    let netcode = NetcodeClient::new(auth, ClientNetcodeConfig { token_expire_secs: -1, ..default() }).expect("netcode client");
    let link = app
        .world_mut()
        .spawn((NetClient, Client, ReplicationReceiver, Link::default(), LocalAddr(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0)), PeerAddr(server), netcode, UdpIo::default()))
        .id();
    app.finish();
    app.cleanup();
    (app, link)
}

/// Steps both apps until `done` or the deadline.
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
fn every_economy_request_reaches_the_server_and_its_answer_comes_back() {
    let addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), free_port());
    let mut server = server_app(addr);
    let (mut client, link) = client_app(addr);

    // App level: the link carries every economy sender before anything has been received (the
    // receivers arrive lazily, which is why no system may require one to send).
    {
        let e = client.world().entity(link);
        assert!(e.contains::<MessageSender<TradeRequest>>(), "trade sender");
        assert!(e.contains::<MessageSender<MailRequest>>(), "Owl Post sender");
        assert!(e.contains::<MessageSender<ExchangeRequest>>(), "Exchange sender");
        assert!(e.contains::<MessageSender<QuestAction>>(), "commission delivery sender");
        assert!(e.contains::<MessageSender<CraftsRequest>>(), "Loom / crafts / project sender");
        assert!(e.contains::<MessageSender<BankRequest>>(), "vault sender");
        assert!(e.contains::<MessageSender<GatherRequest>>(), "gathering / plot / Vivarium sender");
        assert!(!e.contains::<MessageReceiver<TradeSync>>(), "lightyear changed: receivers now inserted up front");
    }

    client.world_mut().trigger(Connect { entity: link });
    assert!(
        pump(&mut server, &mut client, 15.0, |_, c| c.world().entity(link).contains::<Connected>()),
        "the client never connected to the loopback test server"
    );

    // One request of each kind, through the same entry points chat, bot steps and screens use.
    for line in ["/trade Bob", "/owl list", "/ex open", "/deliver", "/loom open", "/project donate Leaping_Toadstool_Caps 2"] {
        let queued = super::trade::command(line) || super::exchange::command(line) || super::loom::command(line);
        assert!(queued, "{line}: not an economy command");
    }
    client.world_mut().write_message(crate::gathering::GatherInput(GatherAction::Plant { station: ROR_PLOT_STATION, seed: "Mandrake".into() }));
    {
        let mut v = client.world_mut().resource_mut::<super::vendor::HlVendorUi>();
        v.open = true;
        v.vendor = Some(BANKER_ID.to_owned());
    }

    let expect = ["trade Invite", "mail List", "exchange Open", "quest Deliver", "crafts OpenLoom", "crafts Donate", "bank Open", "gather Plant"];
    let all_heard = |s: &App| {
        let h = &s.world().resource::<Heard>().0;
        expect.iter().all(|want| h.iter().any(|got| got.starts_with(want)))
    };
    let answered = |c: &App| {
        let w = c.world();
        w.resource::<super::trade::TradeView>().sync.phase == TradePhase::Open
            && w.resource::<super::owlpost::MailView>().list.as_ref().is_some_and(|l| l.at_post)
            && w.resource::<super::owlpost::MailView>().arrived.iter().any(|f| f == "Bob")
            && w.resource::<super::exchange::ExchangeView>().sync.as_ref().is_some_and(|s| s.tax_permille == 20)
            && w.resource::<super::loom::CraftsView>().sync.as_ref().is_some_and(|s| s.ok)
            && w.resource::<super::vendor::BankView>().sync.as_ref().is_some_and(|s| s.gold == 7)
            && w.resource::<crate::gathering::CraftView>().last.as_ref().is_some_and(|(r, _)| r.ok && r.action == "plant")
    };
    let ok = pump(&mut server, &mut client, 15.0, |s, c| all_heard(s) && answered(c));
    let heard = server.world().resource::<Heard>().0.clone();
    assert!(all_heard(&server), "the server heard only {heard:?}; expected one of each {expect:?}");
    assert!(ok, "the server heard every request ({heard:?}) but the client did not take every answer");
    // A few more seconds of traffic (replication metadata, pings, timeline sync) stay healthy.
    pump(&mut server, &mut client, 3.0, |_, _| false);
    assert!(client.world().entity(link).contains::<Connected>(), "the link dropped after the round trips");
}
