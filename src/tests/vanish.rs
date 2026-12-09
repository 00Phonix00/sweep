//! End-to-end integration tests for integrated `/vanish`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::auth::offline_uuid;
use crate::codec::Conn;
use crate::config::{Config, Forwarding};
use crate::console::{self, Outcome};
use crate::perms::Node;
use crate::plugins::{Host, Plugins};
use crate::protocol::{Packet, Writer};
use crate::session::{self, Proxy};
use crate::vanish::{self, TrackedEntity, VanishConfig};
use crate::versions::ids;

use super::helpers::{
    PROTO, ProxyOpts, SECRET, command, contains, expect, fake_backend, join_as, read, read_until,
    start_proxy_with, test_perms, wat_escape,
};

type PlayerPacketBus = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<Packet>>>>;

/// Fake backend that runs normal Velocity handshake + configuration + Play welcome/commands,
/// then forwards any injected clientbound packets from a per-player channel to that client.
async fn scriptable_backend(name: &'static str) -> (String, PlayerPacketBus) {
    let bus: PlayerPacketBus = Arc::new(Mutex::new(HashMap::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let bus_accept = bus.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let bus = bus_accept.clone();
            tokio::spawn(async move {
                let _ = scriptable_backend_conn(name, stream, bus).await;
            });
        }
    });
    (addr, bus)
}

async fn scriptable_backend_conn(
    name: &str,
    stream: TcpStream,
    bus: PlayerPacketBus,
) -> anyhow::Result<()> {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    let mut c = Conn::new(stream);
    let _hs = c.read().await?;
    let _start = c.read().await?;

    let mut w = Writer::new();
    w.varint(16);
    c.send(&w.packet(0x03)).await?;
    c.set_compression(16);

    let mut w = Writer::new();
    w.varint(7).string("velocity:player_info").bytes(&[4]);
    c.send(&w.packet(0x04)).await?;
    let resp = c.read().await?;
    let mut r = resp.reader();
    let _tx = r.varint()?;
    let _ok = r.bytes(1)?;
    let signed = r.remaining();
    let (sig, payload) = signed.split_at(32);
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
    mac.update(payload);
    mac.verify_slice(sig).expect("velocity HMAC");
    let mut pr = crate::protocol::Reader::new(payload);
    let _ver = pr.varint()?;
    let _ip = pr.string(64)?;
    let _uuid = pr.bytes(16)?;
    let player_name = pr.string(16)?;

    c.send(&Packet::new(0x02, vec![])).await?;
    let _ack = c.read().await?;

    let mut w = Writer::new();
    w.string("sweep:server").bytes(name.as_bytes());
    c.send(&w.packet(0x01)).await?;
    c.send(&Packet::new(0x07, b"vanilla-registry".to_vec()))
        .await?;
    loop {
        let p = c.read().await?;
        if p.id == 0x00 {
            break;
        }
    }
    c.send(&Packet::new(0x03, vec![])).await?;
    loop {
        if c.read().await?.id == 0x03 {
            break;
        }
    }

    // Play: welcome + command tree
    let mut w = Writer::new();
    w.bytes(
        &crate::component::Text::new()
            .push(format!("welcome to {name}"), "white")
            .encode(PROTO),
    )
    .bytes(&[0]);
    c.send(&w.packet(0x6C)).await?;

    let mut w = Writer::new();
    w.varint(2)
        .bytes(&[0x00])
        .varint(1)
        .varint(1)
        .bytes(&[0x05])
        .varint(0)
        .string("spawn")
        .varint(0);
    c.send(&w.packet(0x11)).await?;

    let (tx, mut rx) = mpsc::unbounded_channel::<Packet>();
    bus.lock().unwrap().insert(player_name.clone(), tx);

    loop {
        tokio::select! {
            pkt = rx.recv() => match pkt {
                Some(p) => c.send(&p).await?,
                None => break,
            },
            incoming = c.reader.read() => match incoming? {
                Some(_) => {}
                None => break,
            }
        }
    }
    bus.lock().unwrap().remove(&player_name);
    Ok(())
}

async fn wait_bus(bus: &PlayerPacketBus, player: &str) -> mpsc::UnboundedSender<Packet> {
    for _ in 0..200 {
        if let Some(tx) = bus.lock().unwrap().get(player).cloned() {
            return tx;
        }
        tokio::task::yield_now().await;
    }
    panic!("timed out waiting for backend bus for {player}");
}

fn build_player_info_add(players: &[(Uuid, &str, i32, i32)]) -> Packet {
    let ids = ids(PROTO).unwrap();
    let mut w = Writer::new();
    w.0.push(0x01 | 0x04 | 0x08 | 0x10);
    w.varint(players.len() as i32);
    for (u, name, gm, ping) in players {
        w.uuid(u)
            .string(name)
            .varint(0)
            .varint(*gm)
            .bool(true)
            .varint(*ping);
    }
    w.packet(ids.play_cb_player_info_update)
}

fn build_spawn_player(eid: i32, uuid: Uuid, x: f64, y: f64, z: f64) -> Packet {
    let ids = ids(PROTO).unwrap();
    vanish::encode_spawn_entity(
        &TrackedEntity {
            entity_id: eid,
            uuid,
            entity_type: 128,
            x,
            y,
            z,
            pitch_b: 0,
            yaw_b: 0,
            head_yaw_b: 0,
            data: 0,
        },
        PROTO,
        &ids,
    )
}

async fn grant(proxy: &Proxy, name: &str, perm: &str) {
    let uuid = offline_uuid(name);
    proxy.perms.load_user(uuid, name).await.unwrap();
    proxy
        .perms
        .set_user_node(uuid, Node::new(perm))
        .await
        .unwrap();
    proxy.bump_perm_epoch();
}

async fn status_ping(proxy_addr: std::net::SocketAddr) -> serde_json::Value {
    let stream = TcpStream::connect(proxy_addr).await.unwrap();
    let mut c = Conn::new(stream);
    let mut hs = Writer::new();
    hs.varint(PROTO).string("localhost").u16(25565).varint(1);
    c.send(&hs.packet(0x00)).await.unwrap();
    c.send(&Packet::new(0x00, vec![])).await.unwrap();
    let resp = expect(&mut c, 0x00).await;
    let json_str = resp.reader().string(32767).unwrap();
    serde_json::from_str(&json_str).unwrap()
}

async fn start_proxy_in_dir(
    dir: &Path,
    servers: &[(&str, String)],
    vanish_cfg: VanishConfig,
) -> (std::net::SocketAddr, Arc<Proxy>) {
    let limits = crate::limits::LimitsConfig {
        exempt: vec!["127.0.0.0/8".into(), "::1".into()],
        ..Default::default()
    };
    let mut cfg = Config {
        bind: String::new(),
        motd: "test".into(),
        max_players: 10,
        online_mode: false,
        prevent_proxy_connections: false,
        kick_existing_player: false,
        compression_threshold: 64,
        forwarding: Forwarding::Modern,
        forwarding_secret: SECRET.into(),
        favicon: None,
        ping_passthrough: Default::default(),
        seamless_switch: false,
        try_servers: vec![servers[0].0.to_string()],
        servers: servers
            .iter()
            .map(|(n, a)| (n.to_string(), a.clone()))
            .collect(),
        forced_hosts: Default::default(),
        proxy_protocol: false,
        proxy_protocol_trusted: Vec::new(),
        proxy_protocol_trusted_cidrs: Vec::new(),
        favicon_data: None,
        permissions: Default::default(),
        plugins_dir: dir.join("plugins").to_string_lossy().into_owned(),
        plugins_auto_reload: false,
        plugins: Default::default(),
        control_socket: None,
        read_timeout_secs: 30,
        bungee_plugin_channel: true,
        accept_transfers: true,
        limits,
        timeouts: Default::default(),
        groups: Default::default(),
        metrics: Default::default(),
        limbo: Default::default(),
        floodgate: Default::default(),
        anticheat: Default::default(),
        vanish: vanish_cfg,
        diagnostics: Default::default(),
    };
    cfg.prepare(dir).unwrap();
    let perms = test_perms(dir).await;
    let proxy = Arc::new(Proxy::new(cfg, None, perms).unwrap());
    proxy.spawn_background();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let p_accept = proxy.clone();
    tokio::spawn(async move {
        loop {
            let Ok((s, a)) = listener.accept().await else {
                break;
            };
            let p = p_accept.clone();
            tokio::spawn(async move {
                let _ = session::handle(p, s, a).await;
            });
        }
    });
    (addr, proxy)
}

#[tokio::test]
async fn vanish_hides_tab_and_entities_and_unvanish_replays_spawn() {
    let ids = ids(PROTO).unwrap();
    let (backend_addr, bus) = scriptable_backend("lobby").await;
    let (proxy_addr, proxy, _dir) =
        start_proxy_with(ProxyOpts::default(), &[("lobby", backend_addr)]).await;

    grant(&proxy, "Ghost", vanish::PERM_COMMAND).await;

    let (mut ghost, _) = join_as(proxy_addr, "Ghost", "localhost", None).await;
    let (mut viewer, _) = join_as(proxy_addr, "Viewer", "localhost", None).await;
    let viewer_tx = wait_bus(&bus, "Viewer").await;

    let ghost_uuid = offline_uuid("Ghost");
    let friend_uuid = Uuid::from_u128(0xABCD);

    // Ghost vanishes via /vanish
    command(&mut ghost, "vanish").await;
    let msg = read_until(&mut ghost, ids.play_cb_system_chat).await;
    assert!(contains(&msg.data, "You are now ") && contains(&msg.data, "vanished"));
    let ab = read_until(&mut ghost, ids.play_cb_action_bar).await;
    assert!(contains(&ab.data, "You are vanished"));
    assert!(proxy.is_vanished(ghost_uuid));
    assert_eq!(proxy.vanish.online_count(), 1);

    // Backend sends Viewer a batch of packets referencing Ghost (eid 55) and visible players.
    viewer_tx
        .send(build_player_info_add(&[
            (ghost_uuid, "Ghost", 1, 30),
            (friend_uuid, "VisibleFriend", 0, 15),
        ]))
        .unwrap();
    viewer_tx
        .send(build_spawn_player(55, ghost_uuid, 10.0, 64.0, 20.0))
        .unwrap();

    // Relative move: +2.0, +1.0, -3.0 => (12.0, 65.0, 17.0)
    let mut mv = Writer::new();
    mv.varint(55)
        .bytes(&(8192i16).to_be_bytes())
        .bytes(&(4096i16).to_be_bytes())
        .bytes(&(-12288i16).to_be_bytes())
        .bool(true);
    viewer_tx
        .send(mv.packet(ids.play_cb_rel_entity_move))
        .unwrap();

    // Metadata + equipment + entity sound for Ghost (all must be dropped)
    let mut meta = Writer::new();
    meta.varint(55).bytes(&[17, 0, 0x7F, 0xFF]);
    viewer_tx
        .send(meta.packet(ids.play_cb_entity_metadata))
        .unwrap();

    let mut eq = Writer::new();
    eq.varint(55).bytes(&[0, 0]);
    viewer_tx
        .send(eq.packet(ids.play_cb_entity_equipment))
        .unwrap();

    let mut snd = Writer::new();
    snd.varint(5).varint(7).varint(55);
    viewer_tx
        .send(snd.packet(ids.play_cb_entity_sound))
        .unwrap();

    // set_passengers containing Ghost (55) and visible entity (88) -> must strip 55
    let mut pass = Writer::new();
    pass.varint(900).varint(2).varint(55).varint(88);
    viewer_tx
        .send(pass.packet(ids.play_cb_set_passengers))
        .unwrap();

    // Suggestions containing Ghost and VisibleFriend -> must strip Ghost
    let mut sug = Writer::new();
    sug.varint(9)
        .varint(5)
        .varint(0)
        .varint(2)
        .string("Ghost")
        .bool(false)
        .string("VisibleFriend")
        .bool(false);
    viewer_tx.send(sug.packet(ids.play_cb_suggestions)).unwrap();

    // Sentinel keepalive to mark end of batch
    let sentinel_id = 0x1122_3344_5566_7788i64;
    viewer_tx
        .send(Packet::new(
            ids.play_cb_keepalive,
            sentinel_id.to_be_bytes().to_vec(),
        ))
        .unwrap();

    let mut received = Vec::new();
    loop {
        let p = read(&mut viewer).await;
        if p.id == ids.play_cb_keepalive {
            break;
        }
        received.push(p);
    }

    // Viewer must receive ONLY: stripped player_info_update, stripped set_passengers, stripped suggestions.
    assert_eq!(
        received.len(),
        3,
        "unexpected packets leaked to viewer: {:?}",
        received.iter().map(|p| p.id).collect::<Vec<_>>()
    );
    assert_eq!(received[0].id, ids.play_cb_player_info_update);
    assert!(contains(&received[0].data, "VisibleFriend"));
    assert!(!contains(&received[0].data, "Ghost"));

    assert_eq!(received[1].id, ids.play_cb_set_passengers);
    let mut pr = received[1].reader();
    assert_eq!(pr.varint().unwrap(), 900);
    assert_eq!(pr.varint().unwrap(), 1);
    assert_eq!(pr.varint().unwrap(), 88);

    assert_eq!(received[2].id, ids.play_cb_suggestions);
    assert!(contains(&received[2].data, "VisibleFriend"));
    assert!(!contains(&received[2].data, "Ghost"));

    // Now Ghost unvanishes using /v alias
    command(&mut ghost, "v").await;
    let msg2 = read_until(&mut ghost, ids.play_cb_system_chat).await;
    assert!(contains(&msg2.data, "You are now ") && contains(&msg2.data, "visible"));
    assert!(!proxy.is_vanished(ghost_uuid));
    assert_eq!(proxy.vanish.online_count(), 0);

    // Viewer receives replayed tab add, then spawn at tracked pos (12, 65, 17), head_rot, metadata, equipment.
    let tab_add = expect(&mut viewer, ids.play_cb_player_info_update).await;
    assert!(contains(&tab_add.data, "Ghost"));

    let replayed_spawn = expect(&mut viewer, ids.play_cb_spawn_entity).await;
    let parsed = vanish::parse_spawn_entity(&replayed_spawn.data, PROTO).unwrap();
    assert_eq!(parsed.entity_id, 55);
    assert_eq!(parsed.uuid, ghost_uuid);
    assert!((parsed.x - 12.0).abs() < 1e-6);
    assert!((parsed.y - 65.0).abs() < 1e-6);
    assert!((parsed.z - 17.0).abs() < 1e-6);

    let replayed_head = expect(&mut viewer, ids.play_cb_head_rotation).await;
    assert_eq!(replayed_head.reader().varint().unwrap(), 55);

    let replayed_meta = expect(&mut viewer, ids.play_cb_entity_metadata).await;
    assert_eq!(replayed_meta.reader().varint().unwrap(), 55);

    let replayed_eq = expect(&mut viewer, ids.play_cb_entity_equipment).await;
    assert_eq!(replayed_eq.reader().varint().unwrap(), 55);
}

#[tokio::test]
async fn staff_viewer_with_see_permission_receives_vanished_packets_and_glist() {
    let ids = ids(PROTO).unwrap();
    let (backend_addr, bus) = scriptable_backend("lobby").await;
    let (proxy_addr, proxy, _dir) =
        start_proxy_with(ProxyOpts::default(), &[("lobby", backend_addr)]).await;

    grant(&proxy, "Ghost", vanish::PERM_COMMAND).await;
    grant(&proxy, "Staff", vanish::PERM_SEE).await;
    grant(&proxy, "Staff", "sweep.command.glist").await;
    grant(&proxy, "Normal", "sweep.command.glist").await;

    let (mut ghost, _) = join_as(proxy_addr, "Ghost", "localhost", None).await;
    let (mut staff, _) = join_as(proxy_addr, "Staff", "localhost", None).await;
    let (mut normal, _) = join_as(proxy_addr, "Normal", "localhost", None).await;
    let staff_tx = wait_bus(&bus, "Staff").await;

    let ghost_uuid = offline_uuid("Ghost");

    command(&mut ghost, "vanish").await;
    let _ = read_until(&mut ghost, ids.play_cb_system_chat).await;

    // Backend sends Ghost's tab entry + spawn + move to Staff
    staff_tx
        .send(build_player_info_add(&[(ghost_uuid, "Ghost", 0, 12)]))
        .unwrap();
    staff_tx
        .send(build_spawn_player(77, ghost_uuid, 1.0, 2.0, 3.0))
        .unwrap();
    let mut mv = Writer::new();
    mv.varint(77)
        .bytes(&(4096i16).to_be_bytes())
        .bytes(&0i16.to_be_bytes())
        .bytes(&0i16.to_be_bytes())
        .bool(true);
    staff_tx
        .send(mv.packet(ids.play_cb_rel_entity_move))
        .unwrap();

    // Staff receives all 3 packets unchanged!
    let p1 = expect(&mut staff, ids.play_cb_player_info_update).await;
    assert!(contains(&p1.data, "Ghost"));
    let p2 = expect(&mut staff, ids.play_cb_spawn_entity).await;
    assert_eq!(
        vanish::parse_spawn_entity(&p2.data, PROTO)
            .unwrap()
            .entity_id,
        77
    );
    let p3 = expect(&mut staff, ids.play_cb_rel_entity_move).await;
    assert_eq!(p3.reader().varint().unwrap(), 77);

    // /glist for Normal excludes Ghost; /glist for Staff includes Ghost
    command(&mut normal, "glist").await;
    let normal_glist = read_until(&mut normal, ids.play_cb_system_chat).await;
    assert!(contains(&normal_glist.data, "2 player(s) online"));
    assert!(!contains(&normal_glist.data, "Ghost"));

    command(&mut staff, "glist").await;
    let staff_glist = read_until(&mut staff, ids.play_cb_system_chat).await;
    assert!(contains(&staff_glist.data, "3 player(s) online"));
    assert!(contains(&staff_glist.data, "Ghost"));
}

#[tokio::test]
async fn vanish_while_online_despawns_and_removes_tab_for_viewer() {
    let ids = ids(PROTO).unwrap();
    let (backend_addr, bus) = scriptable_backend("lobby").await;
    let (proxy_addr, proxy, _dir) =
        start_proxy_with(ProxyOpts::default(), &[("lobby", backend_addr)]).await;

    grant(&proxy, "Ghost", vanish::PERM_COMMAND).await;

    let (mut ghost, _) = join_as(proxy_addr, "Ghost", "localhost", None).await;
    let (mut viewer, _) = join_as(proxy_addr, "Viewer", "localhost", None).await;
    let viewer_tx = wait_bus(&bus, "Viewer").await;

    let ghost_uuid = offline_uuid("Ghost");

    // While visible, Ghost's tab + spawn reach Viewer normally
    viewer_tx
        .send(build_player_info_add(&[(ghost_uuid, "Ghost", 0, 20)]))
        .unwrap();
    viewer_tx
        .send(build_spawn_player(99, ghost_uuid, 5.0, 70.0, 5.0))
        .unwrap();
    let _ = expect(&mut viewer, ids.play_cb_player_info_update).await;
    let _ = expect(&mut viewer, ids.play_cb_spawn_entity).await;

    // Ghost vanishes while standing right next to Viewer
    command(&mut ghost, "vanish").await;
    let _ = read_until(&mut ghost, ids.play_cb_system_chat).await;

    // Viewer immediately receives player_info_remove AND remove_entities
    let rem_tab = expect(&mut viewer, ids.play_cb_player_info_remove).await;
    let mut r = rem_tab.reader();
    assert_eq!(r.varint().unwrap(), 1);
    assert_eq!(r.uuid().unwrap(), ghost_uuid);

    let rem_ent = expect(&mut viewer, ids.play_cb_remove_entities).await;
    let mut r = rem_ent.reader();
    assert_eq!(r.varint().unwrap(), 1);
    assert_eq!(r.varint().unwrap(), 99);

    // Ghost unvanishes -> Viewer gets tab add and replayed spawn for eid 99
    command(&mut ghost, "vanish").await;
    let _ = read_until(&mut ghost, ids.play_cb_system_chat).await;
    let tab_back = expect(&mut viewer, ids.play_cb_player_info_update).await;
    assert!(contains(&tab_back.data, "Ghost"));
    let spawn_back = expect(&mut viewer, ids.play_cb_spawn_entity).await;
    assert_eq!(
        vanish::parse_spawn_entity(&spawn_back.data, PROTO)
            .unwrap()
            .entity_id,
        99
    );
}

#[tokio::test]
async fn vanish_persists_across_proxy_restart_and_auto_vanish_and_console() {
    let dir = tempfile::tempdir().unwrap();
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let backend_addr = fake_backend("lobby", ev_tx).await;
    let ghost_uuid = offline_uuid("Ghost");

    // Proxy #1: Ghost vanishes via /vanish
    {
        let (addr1, proxy1) = start_proxy_in_dir(
            dir.path(),
            &[("lobby", backend_addr.clone())],
            VanishConfig::default(),
        )
        .await;
        grant(&proxy1, "Ghost", vanish::PERM_COMMAND).await;
        let (mut ghost, _) = join_as(addr1, "Ghost", "localhost", None).await;
        command(&mut ghost, "vanish").await;
        let _ = read_until(&mut ghost, ids(PROTO).unwrap().play_cb_system_chat).await;
        assert!(proxy1.is_vanished(ghost_uuid));
        assert!(dir.path().join("vanish.json").exists());

        // Console `vanish list` reports Ghost online
        let Outcome::Lines(lines) = console::execute(&proxy1, "vanish list").await else {
            panic!("expected lines");
        };
        assert!(
            lines
                .iter()
                .any(|l| l.contains("Ghost") && l.contains("[online]"))
        );
    }

    // Proxy #2 (restarted in the same temp dir): loads vanish.json
    let (addr2, proxy2) = start_proxy_in_dir(
        dir.path(),
        &[("lobby", backend_addr)],
        VanishConfig::default(),
    )
    .await;
    assert!(proxy2.is_vanished(ghost_uuid));
    assert_eq!(proxy2.vanish.online_count(), 0);

    // Console `vanish list` shows Ghost as offline persisted UUID
    let Outcome::Lines(lines) = console::execute(&proxy2, "vanish list").await else {
        panic!("expected lines");
    };
    assert!(
        lines
            .iter()
            .any(|l| l.contains(&ghost_uuid.to_string()) && l.contains("[offline]"))
    );

    // Ghost reconnects and is immediately online-vanished (and receives action bar reminder)
    let (mut ghost2, _) = join_as(addr2, "Ghost", "localhost", None).await;
    assert!(proxy2.is_vanished(ghost_uuid));
    assert_eq!(proxy2.vanish.online_count(), 1);
    let ab = expect(&mut ghost2, ids(PROTO).unwrap().play_cb_action_bar).await;
    assert!(contains(&ab.data, "You are vanished"));

    // Auto-vanish permission: AutoGhost joins vanished automatically
    grant(&proxy2, "AutoGhost", vanish::DEFAULT_AUTO_PERM).await;
    let (mut auto, _) = join_as(addr2, "AutoGhost", "localhost", None).await;
    assert!(proxy2.is_vanished(offline_uuid("AutoGhost")));
    assert_eq!(proxy2.vanish.online_count(), 2);
    let auto_ab = expect(&mut auto, ids(PROTO).unwrap().play_cb_action_bar).await;
    assert!(contains(&auto_ab.data, "You are vanished"));

    // Console `vanish Ghost` toggles Ghost back to visible
    let Outcome::Lines(lines) = console::execute(&proxy2, "vanish Ghost").await else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["Ghost is now visible"]);
    assert!(!proxy2.is_vanished(ghost_uuid));
    assert_eq!(proxy2.vanish.online_count(), 1);
}

#[tokio::test]
async fn server_list_ping_and_actionbar_reminder() {
    let ids = ids(PROTO).unwrap();
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let backend_addr = fake_backend("lobby", ev_tx).await;
    let (proxy_addr, proxy, _dir) =
        start_proxy_with(ProxyOpts::default(), &[("lobby", backend_addr)]).await;

    grant(&proxy, "Ghost", vanish::PERM_COMMAND).await;

    let (mut ghost, _) = join_as(proxy_addr, "Ghost", "localhost", None).await;
    let (_viewer, _) = join_as(proxy_addr, "Viewer", "localhost", None).await;

    // Before vanish: ping shows 2 online
    let before = status_ping(proxy_addr).await;
    assert_eq!(before["players"]["online"], 2);

    // Ghost vanishes
    command(&mut ghost, "vanish").await;
    let _ = read_until(&mut ghost, ids.play_cb_system_chat).await;
    let _ = read_until(&mut ghost, ids.play_cb_action_bar).await;

    // After vanish: ping shows 1 online, sample only has Viewer
    let after = status_ping(proxy_addr).await;
    assert_eq!(after["players"]["online"], 1);
    let sample = after["players"]["sample"].as_array().unwrap();
    assert_eq!(sample.len(), 1);
    assert_eq!(sample[0]["name"], "Viewer");

    // Deterministic action bar reminder tick at explicit Instants
    let t0 = Instant::now() + Duration::from_secs(10);
    proxy.tick_vanish_actionbar(t0);
    let ab = read_until(&mut ghost, ids.play_cb_action_bar).await;
    assert!(contains(&ab.data, "You are vanished"));
}

#[tokio::test]
async fn plugin_api_1_10_vanish_ops_event_and_player_json() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let backend_addr = fake_backend("lobby", ev_tx).await;
    let (proxy_addr, proxy, _dir) =
        start_proxy_with(ProxyOpts::default(), &[("lobby", backend_addr)]).await;

    // Plugin that subscribes to `vanish` and stores the event payload into data_set("last_event").
    let manifest = r#"{"abi":1,"name":"vanish_test","version":"1.0","events":["vanish"]}"#;
    let prefix = r#"{"op":"data_set","key":"last_event","value":"#;
    let suffix = r#"}"#;
    let wat_src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 1)
            (global $heap (mut i32) (i32.const 8192))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 1024) "{pfx_esc}")
            (data (i32.const 2048) "{sfx_esc}")
            (func $pack (param $ptr i32) (param $len i32) (result i64)
                (i64.or
                    (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                    (i64.extend_i32_u (local.get $len))
                )
            )
            (func (export "sweep_alloc") (param $len i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $heap))
                (global.set $heap (i32.add (global.get $heap) (local.get $len)))
                (local.get $ptr)
            )
            (func (export "sweep_free") (param $ptr i32) (param $len i32))
            (func (export "sweep_init") (result i64)
                (call $pack (i32.const 16) (i32.const {m_len}))
            )
            (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                (local $out i32)
                (local $i i32)
                (local.set $out (i32.const 4096))
                ;; copy prefix
                (local.set $i (i32.const 0))
                (block $b1 (loop $l1
                    (br_if $b1 (i32.ge_u (local.get $i) (i32.const {pfx_len})))
                    (i32.store8 (i32.add (local.get $out) (local.get $i))
                        (i32.load8_u (i32.add (i32.const 1024) (local.get $i))))
                    (local.set $i (i32.add (local.get $i) (i32.const 1)))
                    (br $l1)
                ))
                ;; copy event JSON
                (local.set $i (i32.const 0))
                (block $b2 (loop $l2
                    (br_if $b2 (i32.ge_u (local.get $i) (local.get $len)))
                    (i32.store8 (i32.add (i32.add (local.get $out) (i32.const {pfx_len})) (local.get $i))
                        (i32.load8_u (i32.add (local.get $ptr) (local.get $i))))
                    (local.set $i (i32.add (local.get $i) (i32.const 1)))
                    (br $l2)
                ))
                ;; copy suffix
                (i32.store8 (i32.add (i32.add (local.get $out) (i32.const {pfx_len})) (local.get $len)) (i32.const 125))
                (drop (call $host_call (local.get $out) (i32.add (i32.const {pfx_plus_sfx}) (local.get $len))))
                (i64.const 0)
            )
        )
        "#,
        m_esc = wat_escape(manifest),
        m_len = manifest.len(),
        pfx_esc = wat_escape(prefix),
        pfx_len = prefix.len(),
        sfx_esc = wat_escape(suffix),
        pfx_plus_sfx = prefix.len() + suffix.len(),
    );
    let wasm = wat::parse_str(&wat_src).unwrap();
    let mut plugins = Plugins::none();
    plugins
        .load_bytes("vanish_test.wasm", &wasm, proxy.clone())
        .unwrap();
    proxy.set_plugins(plugins);

    let (_ghost, _) = join_as(proxy_addr, "Ghost", "localhost", None).await;
    let (_viewer, _) = join_as(proxy_addr, "Viewer", "localhost", None).await;

    // Initial state via Host ops
    assert_eq!(
        proxy.call(
            "vanish_test",
            &serde_json::json!({"op": "is_vanished", "player": "Ghost"})
        ),
        serde_json::json!(false)
    );
    assert_eq!(
        proxy.call("vanish_test", &serde_json::json!({"op": "proxy"}))["online"],
        2
    );

    // Vanish via plugin op
    assert_eq!(
        proxy.call(
            "vanish_test",
            &serde_json::json!({"op": "vanish", "player": "Ghost", "vanished": true})
        ),
        serde_json::json!({"ok": true})
    );
    assert_eq!(
        proxy.call(
            "vanish_test",
            &serde_json::json!({"op": "is_vanished", "player": "Ghost"})
        ),
        serde_json::json!(true)
    );
    assert_eq!(
        proxy.call("vanish_test", &serde_json::json!({"op": "proxy"}))["online"],
        1
    );

    // PLAYER_JSON includes "vanished": true; include_vanished: false filters them out
    let all = proxy.call("vanish_test", &serde_json::json!({"op": "players"}));
    let arr = all.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    let ghost_entry = arr.iter().find(|p| p["name"] == "Ghost").unwrap();
    assert_eq!(ghost_entry["vanished"], true);
    let viewer_entry = arr.iter().find(|p| p["name"] == "Viewer").unwrap();
    assert_eq!(viewer_entry["vanished"], false);

    let visible_only = proxy.call(
        "vanish_test",
        &serde_json::json!({"op": "players", "include_vanished": false}),
    );
    assert_eq!(visible_only.as_array().unwrap().len(), 1);
    assert_eq!(visible_only[0]["name"], "Viewer");

    // Offline player returns ok: false
    assert_eq!(
        proxy.call(
            "vanish_test",
            &serde_json::json!({"op": "vanish", "player": "OfflineGuy", "vanished": true})
        ),
        serde_json::json!({"ok": false})
    );

    // Async Event::Vanish dispatched by op: "vanish" was delivered to the plugin
    let mut got_event = serde_json::Value::Null;
    for _ in 0..200 {
        got_event = proxy.call(
            "vanish_test",
            &serde_json::json!({"op": "data_get", "key": "last_event"}),
        );
        if !got_event.is_null() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(got_event["event"], "vanish");
    assert_eq!(got_event["vanished"], true);
    assert_eq!(got_event["player"]["name"], "Ghost");
    assert_eq!(got_event["player"]["vanished"], true);
}
