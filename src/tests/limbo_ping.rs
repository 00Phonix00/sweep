#![allow(unused_imports)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use hmac::{Hmac, Mac};
use sha2::Sha256;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use crate::codec::Conn;
use crate::config::{Config, Forwarding};
use crate::console::{self, Outcome};
use crate::perms::{Permissions, PermissionsConfig};
use crate::ping::{self, Status};
use crate::plugins::{Host, Plugins};
use crate::protocol::{Packet, Writer};
use crate::session::{self, Proxy};

use super::helpers::*;

#[tokio::test]
async fn ping_reports_online_and_offline() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        let mut c = Conn::new(s);
        let hs = c.read().await.unwrap();
        assert_eq!(hs.id, 0x00);
        let req = c.read().await.unwrap();
        assert_eq!(req.id, 0x00);
        let mut w = Writer::new();
        w.string(r#"{"players":{"online":3,"max":20}}"#);
        c.send(&w.packet(0x00)).await.unwrap();
    });

    let status = ping::ping(&addr).await.unwrap();
    assert!(
        matches!(
            status,
            Status::Online {
                players: 3,
                max: 20,
                ..
            }
        ),
        "unexpected status: {status:?}"
    );
    assert!(ping::ping("127.0.0.1:1").await.is_err());
}

async fn fake_status_backend(payload: serde_json::Value) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let payload_str = payload.to_string();
    tokio::spawn(async move {
        loop {
            let Ok((s, _)) = listener.accept().await else {
                break;
            };
            let body = payload_str.clone();
            tokio::spawn(async move {
                let mut c = Conn::new(s);
                let Ok(hs) = c.read().await else {
                    return;
                };
                if hs.id != 0x00 {
                    return;
                }
                let Ok(req) = c.read().await else {
                    return;
                };
                if req.id != 0x00 {
                    return;
                }
                let mut w = Writer::new();
                w.string(&body);
                let _ = c.send(&w.packet(0x00)).await;
            });
        }
    });
    addr
}

#[tokio::test]
async fn ping_retains_full_status_metadata() {
    let icon = "data:image/png;base64,iVBORw0KGgo=";
    let addr = fake_status_backend(serde_json::json!({
        "version": { "name": "Paper 1.21.4", "protocol": 769 },
        "players": {
            "online": 7,
            "max": 50,
            "sample": [{ "name": "Alice", "id": "00000000-0000-0000-0000-000000000001" }]
        },
        "description": { "text": "Welcome!", "color": "gold" },
        "favicon": icon
    }))
    .await;

    let status = ping::ping(&addr).await.unwrap();
    match status {
        Status::Online {
            players,
            max,
            description,
            favicon,
            version_name,
            version_protocol,
            sample,
            ..
        } => {
            assert_eq!(players, 7);
            assert_eq!(max, 50);
            assert_eq!(
                description,
                Some(serde_json::json!({ "text": "Welcome!", "color": "gold" }))
            );
            assert_eq!(favicon.as_deref(), Some(icon));
            assert_eq!(version_name.as_deref(), Some("Paper 1.21.4"));
            assert_eq!(version_protocol, Some(769));
            assert_eq!(sample.len(), 1);
            assert_eq!(sample[0]["name"], "Alice");
        }
        other => panic!("expected online status, got {other:?}"),
    }

    // Invalid favicon prefix is ignored.
    let bad_icon_addr = fake_status_backend(serde_json::json!({
        "players": { "online": 1, "max": 10 },
        "favicon": "not-a-data-url"
    }))
    .await;
    match ping::ping(&bad_icon_addr).await.unwrap() {
        Status::Online { favicon, .. } => assert_eq!(favicon, None),
        other => panic!("expected online status, got {other:?}"),
    }
}

#[tokio::test]
async fn ping_passthrough_modes_forced_hosts_and_fallback() {
    let lobby_icon = "data:image/png;base64,AAAA";
    let survival_icon = "data:image/png;base64,BBBB";
    let lobby = fake_status_backend(serde_json::json!({
        "version": { "name": "Lobby 1.21.1", "protocol": PROTO },
        "players": {
            "online": 5,
            "max": 40,
            "sample": [{ "name": "LobbyPlayer", "id": "00000000-0000-0000-0000-000000000001" }]
        },
        "description": { "text": "Lobby MOTD", "color": "aqua" },
        "favicon": lobby_icon
    }))
    .await;
    let survival = fake_status_backend(serde_json::json!({
        "version": { "name": "Survival 1.21.4", "protocol": 769 },
        "players": {
            "online": 12,
            "max": 100,
            "sample": [{ "name": "SurvPlayer", "id": "00000000-0000-0000-0000-000000000002" }]
        },
        "description": { "text": "Survival MOTD", "color": "green" },
        "favicon": survival_icon
    }))
    .await;
    let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead = dead_listener.local_addr().unwrap().to_string();
    drop(dead_listener);

    let forced_hosts = BTreeMap::from([
        ("survival.example.com".into(), vec!["survival".into()]),
        ("dead.example.com".into(), vec!["dead".into()]),
    ]);

    // 1. Disabled (default): always returns Sweep's static config.
    let (addr_dis, proxy_dis, _d1) = start_proxy_with(
        ProxyOpts {
            ping_passthrough: crate::config::PingPassthrough::Disabled,
            forced_hosts: forced_hosts.clone(),
            try_servers: Some(vec!["lobby".into()]),
            ..Default::default()
        },
        &[
            ("lobby", lobby.clone()),
            ("survival", survival.clone()),
            ("dead", dead.clone()),
        ],
    )
    .await;
    ping::ping_all(&proxy_dis).await;
    let resp = status_ping(addr_dis, PROTO, "survival.example.com").await;
    assert_eq!(resp["description"]["text"], "test");
    assert_eq!(resp["players"]["max"], 10);
    assert_eq!(resp["players"]["online"], 0);
    assert!(resp.get("favicon").is_none());

    // 2. Description mode: passes through target description, keeps Sweep's players/version/favicon.
    let (addr_desc, proxy_desc, _d2) = start_proxy_with(
        ProxyOpts {
            ping_passthrough: crate::config::PingPassthrough::Description,
            forced_hosts: forced_hosts.clone(),
            try_servers: Some(vec!["lobby".into()]),
            ..Default::default()
        },
        &[
            ("lobby", lobby.clone()),
            ("survival", survival.clone()),
            ("dead", dead.clone()),
        ],
    )
    .await;
    ping::ping_all(&proxy_desc).await;

    let r_default = status_ping(addr_desc, PROTO, "localhost").await;
    assert_eq!(
        r_default["description"],
        serde_json::json!({ "text": "Lobby MOTD", "color": "aqua" })
    );
    assert_eq!(r_default["players"]["max"], 10);
    assert_eq!(r_default["players"]["online"], 0);
    assert!(r_default.get("favicon").is_none());

    let r_forced = status_ping(addr_desc, PROTO, "survival.example.com").await;
    assert_eq!(
        r_forced["description"],
        serde_json::json!({ "text": "Survival MOTD", "color": "green" })
    );

    // Offline forced host falls back to online `try` server.
    let r_dead_host = status_ping(addr_desc, PROTO, "dead.example.com").await;
    assert_eq!(
        r_dead_host["description"],
        serde_json::json!({ "text": "Lobby MOTD", "color": "aqua" })
    );

    // 3. All mode: passes through description, favicon, players/sample, and version.
    let (addr_all, proxy_all, _d3) = start_proxy_with(
        ProxyOpts {
            ping_passthrough: crate::config::PingPassthrough::All,
            forced_hosts,
            try_servers: Some(vec!["lobby".into()]),
            ..Default::default()
        },
        &[
            ("lobby", lobby),
            ("survival", survival),
            ("dead", dead.clone()),
        ],
    )
    .await;
    ping::ping_all(&proxy_all).await;

    let r_all_lobby = status_ping(addr_all, PROTO, "localhost").await;
    assert_eq!(
        r_all_lobby["description"],
        serde_json::json!({ "text": "Lobby MOTD", "color": "aqua" })
    );
    assert_eq!(r_all_lobby["favicon"], lobby_icon);
    assert_eq!(r_all_lobby["players"]["online"], 5);
    assert_eq!(r_all_lobby["players"]["max"], 40);
    assert_eq!(r_all_lobby["players"]["sample"][0]["name"], "LobbyPlayer");
    assert_eq!(r_all_lobby["version"]["name"], "Lobby 1.21.1");
    assert_eq!(r_all_lobby["version"]["protocol"], PROTO);

    let r_all_surv = status_ping(addr_all, PROTO, "survival.example.com").await;
    assert_eq!(
        r_all_surv["description"],
        serde_json::json!({ "text": "Survival MOTD", "color": "green" })
    );
    assert_eq!(r_all_surv["favicon"], survival_icon);
    assert_eq!(r_all_surv["players"]["online"], 12);
    assert_eq!(r_all_surv["players"]["max"], 100);
    assert_eq!(r_all_surv["players"]["sample"][0]["name"], "SurvPlayer");
    assert_eq!(r_all_surv["version"]["name"], "Survival 1.21.4");
    assert_eq!(r_all_surv["version"]["protocol"], 769);

    // 4. All backends offline: falls back gracefully to Sweep's static config.
    let (addr_off, proxy_off, _d4) = start_proxy_with(
        ProxyOpts {
            ping_passthrough: crate::config::PingPassthrough::All,
            try_servers: Some(vec!["dead".into()]),
            ..Default::default()
        },
        &[("dead", dead)],
    )
    .await;
    ping::ping_all(&proxy_off).await;
    let r_off = status_ping(addr_off, PROTO, "localhost").await;
    assert_eq!(r_off["description"]["text"], "test");
    assert_eq!(r_off["players"]["max"], 10);
    assert_eq!(r_off["players"]["online"], 0);
    assert!(r_off.get("favicon").is_none());
}

#[tokio::test]
async fn ping_passthrough_respects_plugin_override() {
    let icon = "data:image/png;base64,CCCC";
    let lobby = fake_status_backend(serde_json::json!({
        "version": { "name": "Backend 1.21.1", "protocol": PROTO },
        "players": { "online": 9, "max": 99, "sample": [] },
        "description": { "text": "Backend MOTD" },
        "favicon": icon
    }))
    .await;

    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            ping_passthrough: crate::config::PingPassthrough::All,
            ..Default::default()
        },
        &[("lobby", lobby)],
    )
    .await;
    let wasm = wat_event_recorder_with_response(
        "motd_override",
        &["server_list"],
        Some(r#"{"motd":"&ePlugin MOTD"}"#),
    );
    let mut plugins = Plugins::none();
    plugins
        .load_bytes("motd_override.wasm", &wasm, proxy.clone())
        .unwrap();
    proxy.set_plugins(plugins);
    ping::ping_all(&proxy).await;

    let resp = status_ping(addr, PROTO, "localhost").await;
    // Plugin MOTD overrides backend description, while non-overridden fields pass through.
    assert_eq!(resp["description"]["extra"][0]["text"], "Plugin MOTD");
    assert_eq!(resp["description"]["extra"][0]["color"], "yellow");
    assert_eq!(resp["favicon"], icon);
    assert_eq!(resp["players"]["online"], 9);
    assert_eq!(resp["players"]["max"], 99);
}

fn test_login_payload(entity_id: i32, hardcore: bool, game_mode: u8) -> Vec<u8> {
    let mut w = Writer::new();
    w.bytes(&entity_id.to_be_bytes())
        .bool(hardcore)
        .varint(1)
        .string("minecraft:overworld")
        .varint(20)
        .varint(10)
        .varint(8)
        .bool(false)
        .bool(true)
        .bool(false)
        .varint(0) // dimension type id
        .string("minecraft:overworld")
        .bytes(&42i64.to_be_bytes())
        .bytes(&[game_mode, 255u8]) // game_mode + previous_game_mode
        .bool(false) // is_debug
        .bool(false) // is_flat
        .bool(false) // has_death_location
        .varint(0) // portal_cooldown
        .bool(false); // enforces_secure_chat
    w.0
}

fn test_registry_data_packet(ids: &crate::versions::Ids) -> Packet {
    let mut w = Writer::new();
    w.string("minecraft:dimension_type")
        .varint(1)
        .string("minecraft:overworld")
        .bool(true)
        .bytes(&[0x0A, 0x03]) // compound -> TAG_Int
        .u16(6)
        .bytes(b"height")
        .bytes(&384i32.to_be_bytes())
        .bytes(&[0x00]); // end compound
    w.packet(ids.cfg_cb_registry)
}

async fn fake_limbo_backend(name: &'static str, events: mpsc::UnboundedSender<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let Ok((s, _)) = listener.accept().await else {
                break;
            };
            let events = events.clone();
            tokio::spawn(async move {
                let _ = limbo_backend_conn(name, s, events).await;
            });
        }
    });
    addr
}

async fn limbo_backend_conn(
    name: &str,
    s: TcpStream,
    ev: mpsc::UnboundedSender<String>,
) -> anyhow::Result<()> {
    let mut c = Conn::new(s);
    let hs = c.read().await?;
    let mut r = hs.reader();
    let _proto = r.varint()?;
    let _host = r.string(255)?;
    let _port = r.u16()?;
    let next_state = r.varint()?;
    if next_state == 1 {
        let req = c.read().await?;
        assert_eq!(req.id, 0x00);
        let status = serde_json::json!({
            "version": { "name": "1.21.1", "protocol": PROTO },
            "players": { "max": 20, "online": 0 },
            "description": { "text": "test" }
        });
        let mut w = Writer::new();
        w.string(&status.to_string());
        c.send(&w.packet(0x00)).await?;
        return Ok(());
    }

    let start = c.read().await?;
    let player_name = start.reader().string(16)?;

    let mut w = Writer::new();
    w.varint(16);
    c.send(&w.packet(0x03)).await?;
    c.set_compression(16);

    let mut w = Writer::new();
    w.varint(7).string("velocity:player_info").bytes(&[4]);
    c.send(&w.packet(0x04)).await?;
    let resp = c.read().await?;
    assert_eq!(resp.id, 0x02);
    let mut r = resp.reader();
    assert_eq!(r.varint()?, 7);
    assert_eq!(r.bytes(1)?[0], 1);
    let (_sig, payload) = r.remaining().split_at(32);
    let mut r = crate::protocol::Reader::new(payload);
    let _ver = r.varint()?;
    let _ip = r.string(64)?;
    r.bytes(16)?;
    let fwd_player = r.string(16)?;
    ev.send(format!("{name}:login:{fwd_player}"))?;

    c.send(&Packet::new(0x02, vec![])).await?; // login success
    assert_eq!(c.read().await?.id, 0x03); // login acknowledged

    let ids = crate::versions::ids(PROTO).unwrap();
    // Configuration: feature_flags -> known_packs -> registry_data -> tags -> finish
    let mut ff = Writer::new();
    ff.varint(1).string("minecraft:vanilla");
    c.send(&ff.packet(ids.cfg_cb_feature_flags)).await?;

    let mut kp = Writer::new();
    kp.varint(1)
        .string("minecraft")
        .string("core")
        .string("1.21.1");
    c.send(&kp.packet(ids.cfg_cb_known_packs.unwrap())).await?;

    c.send(&test_registry_data_packet(&ids)).await?;

    let mut tags = Writer::new();
    tags.varint(0);
    c.send(&tags.packet(ids.cfg_cb_tags)).await?;

    let mut saw_info = false;
    let mut saw_known_packs = false;
    while !(saw_info && saw_known_packs) {
        let p = c.read().await?;
        if p.id == ids.cfg_sb_client_info {
            saw_info = true;
        } else if Some(p.id) == ids.cfg_sb_known_packs {
            saw_known_packs = true;
        }
    }
    c.send(&Packet::new(ids.cfg_cb_finish, vec![])).await?;
    loop {
        let p = c.read().await?;
        if p.id == ids.cfg_sb_finish_ack {
            break;
        }
    }

    // Play: Login -> chunk (2, 3) -> spawn entity 99 -> welcome -> commands
    let entity_id = if name == "a" { 42 } else { 77 };
    c.send(&Packet::new(
        ids.play_cb_login,
        test_login_payload(entity_id, false, 0),
    ))
    .await?;
    c.send(&crate::limbo::empty_chunk_packet(&ids, PROTO, 2, 3, 24))
        .await?;
    let mut spawn = Writer::new();
    spawn
        .varint(99)
        .uuid(&uuid::Uuid::from_u128(99))
        .varint(1)
        .bytes(&0.0f64.to_be_bytes())
        .bytes(&64.0f64.to_be_bytes())
        .bytes(&0.0f64.to_be_bytes())
        .bytes(&[0u8; 3])
        .varint(0)
        .bytes(&[0u8; 6]);
    c.send(&spawn.packet(ids.play_cb_spawn_entity)).await?;

    let mut w = Writer::new();
    w.bytes(
        &crate::component::Text::new()
            .push(format!("welcome to {name}"), "white")
            .encode(PROTO),
    )
    .bytes(&[0]);
    c.send(&w.packet(ids.play_cb_system_chat)).await?;

    let mut w = Writer::new();
    w.varint(2)
        .bytes(&[0x00])
        .varint(1)
        .varint(1)
        .bytes(&[0x05])
        .varint(0)
        .string("spawn")
        .varint(0);
    c.send(&w.packet(ids.play_cb_commands)).await?;

    let _ = player_name;
    loop {
        let Some(p) = c.reader.read().await? else {
            ev.send(format!("{name}:closed:{fwd_player}"))?;
            return Ok(());
        };
        if Some(p.id) == ids.play_sb_unsigned_command {
            let cmd = p.reader().string(256)?;
            ev.send(format!("{name}:command:{cmd}"))?;
            if cmd == "kickme" {
                let reason = crate::component::Text::new()
                    .push("bye from server", "white")
                    .encode(PROTO);
                c.send(&Packet::new(ids.play_cb_disconnect, reason)).await?;
                return Ok(());
            }
        } else if p.id == ids.play_sb_chat {
            let msg = p.reader().string(256)?;
            ev.send(format!("{name}:chat:{msg}"))?;
        }
    }
}

async fn limbo_client_configure(c: &mut Conn, ids: &crate::versions::Ids) {
    expect(c, ids.cfg_cb_feature_flags).await;
    expect(c, ids.cfg_cb_known_packs.unwrap()).await;
    let mut kp = Writer::new();
    kp.varint(0);
    c.send(&kp.packet(ids.cfg_sb_known_packs.unwrap()))
        .await
        .unwrap();
    expect(c, ids.cfg_cb_registry).await;
    expect(c, ids.cfg_cb_tags).await;
    expect(c, ids.cfg_cb_finish).await;
    c.send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
        .await
        .unwrap();
}

async fn limbo_client_join(proxy: std::net::SocketAddr, name: &str) -> Conn {
    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = Conn::new(TcpStream::connect(proxy).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string(name).uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c, 0x03).await;
    c.set_compression(64);
    expect(&mut c, 0x02).await;
    c.send(&Packet::new(0x03, vec![])).await.unwrap();
    c.send(&Packet::new(0x00, vec![1, 2, 3])).await.unwrap();
    limbo_client_configure(&mut c, &ids).await;
    expect(&mut c, ids.play_cb_login).await;
    expect(&mut c, ids.play_cb_map_chunk).await;
    expect(&mut c, ids.play_cb_spawn_entity).await;
    expect(&mut c, ids.play_cb_system_chat).await;
    expect(&mut c, ids.play_cb_commands).await;
    c
}

#[tokio::test]
async fn limbo_send_and_back() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_limbo_backend("a", ev_tx.clone()).await;
    let b = fake_limbo_backend("b", ev_tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: true,
            limbo: crate::limbo::LimboConfig {
                enabled: true,
                probe: false,
                listed: true,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a), ("b", b)],
    )
    .await;

    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = limbo_client_join(addr, "Tester").await;
    assert_eq!(next_event(&mut ev).await, "a:login:Tester");

    // Send player to limbo via /server limbo
    command(&mut c, "server limbo").await;
    let conn_msg = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&conn_msg.data, "Connecting to "));
    expect(&mut c, ids.play_cb_title_clear).await;

    // World clear: entity 99 destroyed + chunk (2, 3) unloaded + rain/thunder stopped
    let destroy = expect(&mut c, ids.play_cb_remove_entities).await;
    let mut r = destroy.reader();
    assert_eq!(r.varint().unwrap(), 1);
    assert_eq!(r.varint().unwrap(), 99);

    let unload = expect(&mut c, ids.play_cb_unload_chunk).await;
    let mut r = unload.reader();
    assert_eq!((r.i32().unwrap(), r.i32().unwrap()), (3, 2));

    for _ in 0..3 {
        expect(&mut c, ids.play_cb_game_state_change).await; // rain/thunder stop
    }
    let gm = expect(&mut c, ids.play_cb_game_state_change).await;
    assert_eq!(gm.data[0], 3);
    assert_eq!(f32::from_be_bytes(gm.data[1..5].try_into().unwrap()), 3.0); // spectator

    expect(&mut c, ids.play_cb_update_view_position).await;
    let chunk = expect(&mut c, ids.play_cb_map_chunk).await;
    let mut r = chunk.reader();
    assert_eq!((r.i32().unwrap(), r.i32().unwrap()), (0, 0));

    let wait_chunks = expect(&mut c, ids.play_cb_game_state_change).await;
    assert_eq!(wait_chunks.data[0], 13);

    let pos = expect(&mut c, ids.play_cb_position).await;
    let mut r = pos.reader();
    let x = f64::from_be_bytes(r.bytes(8).unwrap().try_into().unwrap());
    let y = f64::from_be_bytes(r.bytes(8).unwrap().try_into().unwrap());
    let z = f64::from_be_bytes(r.bytes(8).unwrap().try_into().unwrap());
    assert_eq!((x, y, z), (0.5, 100.0, 0.5));

    let ab = expect(&mut c, ids.play_cb_abilities).await;
    assert_eq!(ab.data[0], 0x07); // spectator flying + allow flying + invulnerable

    let cmds = expect(&mut c, ids.play_cb_commands).await;
    assert!(contains(&cmds.data, "server"));

    assert_eq!(next_event(&mut ev).await, "a:closed:Tester");
    let servers = proxy.call("test", &serde_json::json!({"op": "servers"}));
    let limbo_entry = servers
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "limbo")
        .unwrap();
    assert_eq!(limbo_entry["limbo"], true);
    assert_eq!(limbo_entry["online"], true);
    assert_eq!(limbo_entry["players"], 1);

    // Send player back to backend b (seamless switch unloads limbo chunk (0, 0) then delivers b's packets)
    let Outcome::Lines(lines) = console::execute(&proxy, "send Tester b").await else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["sent Tester to b"]);
    expect(&mut c, ids.play_cb_system_chat).await; // Connecting to b...
    expect(&mut c, ids.play_cb_title_clear).await;

    let limbo_unload = expect(&mut c, ids.play_cb_unload_chunk).await;
    let mut r = limbo_unload.reader();
    assert_eq!((r.i32().unwrap(), r.i32().unwrap()), (0, 0));

    // Skip swap_packets game events/status/distances until b's welcome chat arrives.
    let welcome = read_until(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&welcome.data, "welcome to b"));
    let b_cmds = expect(&mut c, ids.play_cb_commands).await;
    assert!(contains(&b_cmds.data, "spawn"));
    assert_eq!(next_event(&mut ev).await, "b:login:Tester");
}

#[tokio::test]
async fn limbo_fallback_on_kick() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_limbo_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            limbo: crate::limbo::LimboConfig {
                enabled: true,
                fallback: true,
                probe: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;

    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = limbo_client_join(addr, "Tester").await;
    assert_eq!(next_event(&mut ev).await, "a:login:Tester");

    command(&mut c, "kickme").await;
    assert_eq!(next_event(&mut ev).await, "a:command:kickme");

    let kicked_msg = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&kicked_msg.data, "Kicked from "));
    assert!(contains(&kicked_msg.data, "You were moved to "));
    expect(&mut c, ids.play_cb_title_clear).await;
    expect(&mut c, ids.play_cb_remove_entities).await;
    expect(&mut c, ids.play_cb_unload_chunk).await;
    let _pos = read_until(&mut c, ids.play_cb_position).await;
    expect(&mut c, ids.play_cb_abilities).await;
    expect(&mut c, ids.play_cb_commands).await;

    let player = proxy.call(
        "test",
        &serde_json::json!({"op": "player", "name": "Tester"}),
    );
    assert_eq!(player["server"], "limbo");
}

#[tokio::test]
async fn limbo_join_when_down_with_and_without_capture() {
    // Bind and drop a listener so the backend port is guaranteed closed.
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead.local_addr().unwrap().to_string();
    drop(dead);

    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            limbo: crate::limbo::LimboConfig {
                enabled: true,
                join_when_down: true,
                probe: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", dead_addr)],
    )
    .await;

    let ids = crate::versions::ids(PROTO).unwrap();

    // 1. Without capture: disconnected with "No server is available right now. Please try again later."
    let mut c1 = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c1.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("NoCap").uuid(&uuid::Uuid::nil());
    c1.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c1, 0x03).await;
    c1.set_compression(64);
    expect(&mut c1, 0x02).await;
    c1.send(&Packet::new(0x03, vec![])).await.unwrap();
    let disc = expect(&mut c1, ids.cfg_cb_disconnect).await;
    assert!(contains(
        &disc.data,
        "No server is available right now. Please try again later."
    ));

    // 2. With capture: enters limbo via configuration replay + rewritten Login
    let mut ff = Writer::new();
    ff.varint(1).string("minecraft:vanilla");
    let mut kp = Writer::new();
    kp.varint(1)
        .string("minecraft")
        .string("core")
        .string("1.21.1");
    let mut tags = Writer::new();
    tags.varint(0);
    proxy.limbo.insert(crate::limbo::Capture::new(
        PROTO,
        vec![
            ff.packet(ids.cfg_cb_feature_flags),
            kp.packet(ids.cfg_cb_known_packs.unwrap()),
            test_registry_data_packet(&ids),
            tags.packet(ids.cfg_cb_tags),
        ],
        test_login_payload(999, true, 0),
    ));

    let mut c2 = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c2.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("WithCap").uuid(&uuid::Uuid::nil());
    c2.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c2, 0x03).await;
    c2.set_compression(64);
    expect(&mut c2, 0x02).await;
    c2.send(&Packet::new(0x03, vec![])).await.unwrap();

    limbo_client_configure(&mut c2, &ids).await;
    let login = expect(&mut c2, ids.play_cb_login).await;
    let parsed = crate::seamless::parse_login(&login.data, PROTO).unwrap();
    assert_eq!(parsed.entity_id, crate::limbo::PROXY_ENTITY_ID);
    assert_eq!(parsed.game_mode, 3); // spectator
    assert_eq!(login.data[4], 0); // hardcore cleared

    expect(&mut c2, ids.play_cb_game_state_change).await; // gamemode
    expect(&mut c2, ids.play_cb_update_view_position).await;
    expect(&mut c2, ids.play_cb_map_chunk).await;
    expect(&mut c2, ids.play_cb_game_state_change).await; // wait for chunks
    expect(&mut c2, ids.play_cb_position).await;
    expect(&mut c2, ids.play_cb_abilities).await;
    expect(&mut c2, ids.play_cb_commands).await;
}

#[tokio::test]
async fn limbo_capture_persisted_and_reloaded() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_limbo_backend("a", ev_tx).await;
    let (_addr1, proxy1, dir) = start_proxy_with(
        ProxyOpts {
            limbo: crate::limbo::LimboConfig {
                enabled: true,
                probe: true,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;

    // Startup probe connects as SweepLimbo, captures protocol-767.bin, and disconnects politely.
    assert_eq!(next_event(&mut ev).await, "a:login:SweepLimbo");
    assert_eq!(next_event(&mut ev).await, "a:closed:SweepLimbo");

    let cap_file = dir
        .path()
        .join("limbo")
        .join(format!("protocol-{PROTO}.bin"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !cap_file.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "capture file not written"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    drop(proxy1);

    // Start a fresh Proxy pointing at the same directory with backend down: capture reloads from disk.
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead.local_addr().unwrap().to_string();
    drop(dead);

    let mut cfg2 = Config {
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
        try_servers: vec!["a".into()],
        servers: BTreeMap::from([("a".into(), dead_addr)]),
        forced_hosts: BTreeMap::new(),
        proxy_protocol: false,
        proxy_protocol_trusted: Vec::new(),
        proxy_protocol_trusted_cidrs: Vec::new(),
        favicon_data: None,
        permissions: Default::default(),
        plugins_dir: dir.path().join("plugins").to_string_lossy().into_owned(),
        plugins_auto_reload: false,
        plugins: Default::default(),
        control_socket: None,
        read_timeout_secs: 30,
        bungee_plugin_channel: true,
        accept_transfers: true,
        limits: crate::limits::LimitsConfig {
            exempt: vec!["127.0.0.0/8".into(), "::1".into()],
            ..Default::default()
        },
        timeouts: Default::default(),
        groups: Default::default(),
        metrics: Default::default(),
        floodgate: Default::default(),
        anticheat: Default::default(),
        vanish: Default::default(),
        diagnostics: Default::default(),
        limbo: crate::limbo::LimboConfig {
            enabled: true,
            join_when_down: true,
            probe: false,
            ..Default::default()
        },
    };
    cfg2.prepare(Path::new(".")).unwrap();
    let perms2 = test_perms(dir.path()).await;
    let proxy2 = Arc::new(Proxy::new(cfg2, None, perms2).unwrap());
    assert!(proxy2.limbo.has(PROTO));
    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let p_accept = proxy2.clone();
    tokio::spawn(async move {
        loop {
            let Ok((s, a)) = listener2.accept().await else {
                break;
            };
            let p = p_accept.clone();
            tokio::spawn(async move {
                let _ = session::handle(p, s, a).await;
            });
        }
    });

    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = Conn::new(TcpStream::connect(addr2).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("Reloaded").uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c, 0x03).await;
    c.set_compression(64);
    expect(&mut c, 0x02).await;
    c.send(&Packet::new(0x03, vec![])).await.unwrap();
    limbo_client_configure(&mut c, &ids).await;
    expect(&mut c, ids.play_cb_login).await;
    let _pos = read_until(&mut c, ids.play_cb_position).await;
}

#[tokio::test]
async fn limbo_keepalive_timeout() {
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead.local_addr().unwrap().to_string();
    drop(dead);

    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            limbo: crate::limbo::LimboConfig {
                enabled: true,
                join_when_down: true,
                probe: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", dead_addr)],
    )
    .await;
    proxy.set_limbo_keepalive(Duration::from_millis(40), Duration::from_millis(130));

    let ids = crate::versions::ids(PROTO).unwrap();
    let mut tags = Writer::new();
    tags.varint(0);
    proxy.limbo.insert(crate::limbo::Capture::new(
        PROTO,
        vec![tags.packet(ids.cfg_cb_tags)],
        test_login_payload(1, false, 0),
    ));

    let mut c = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("KeepUser").uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c, 0x03).await;
    c.set_compression(64);
    expect(&mut c, 0x02).await;
    c.send(&Packet::new(0x03, vec![])).await.unwrap();
    expect(&mut c, ids.cfg_cb_tags).await;
    expect(&mut c, ids.cfg_cb_finish).await;
    c.send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
        .await
        .unwrap();
    expect(&mut c, ids.play_cb_login).await;
    let _ = read_until(&mut c, ids.play_cb_commands).await;

    // Answer the first keep-alive -> stays connected.
    let ka = expect(&mut c, ids.play_cb_keepalive).await;
    c.send(&Packet::new(ids.play_sb_keepalive, ka.data))
        .await
        .unwrap();
    assert_eq!(proxy.online(), 1);

    // Stop answering -> proxy drops client after timeout.
    let disc = read_until(&mut c, ids.play_cb_disconnect).await;
    assert!(contains(&disc.data, "Timed out"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while proxy.online() > 0 {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn limbo_chat_and_commands_reach_plugins() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_limbo_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            limbo: crate::limbo::LimboConfig {
                enabled: false,
                probe: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;

    // Manifest "limbo": true activates limbo even though config enabled = false.
    let plugin_wasm = wat_static_plugin(
        r#"{"abi":1,"name":"limboplug","version":"1.0","limbo":true,"events":["chat","command"],"commands":[{"name":"hello"}]}"#,
        Some(r#"{"cancel":"&cChat muted in limbo","reply":"&aHello from limbo plugin"}"#),
        None,
    );
    let mut plugins = Plugins::none();
    plugins
        .load_bytes("limboplug.wasm", &plugin_wasm, proxy.clone())
        .unwrap();
    proxy.set_plugins(plugins);
    assert!(proxy.limbo_active());

    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = limbo_client_join(addr, "Tester").await;
    assert_eq!(next_event(&mut ev).await, "a:login:Tester");

    command(&mut c, "server limbo").await;
    let _ = read_until(&mut c, ids.play_cb_commands).await;

    // Chat reaches plugin and is not forwarded to any backend.
    let mut chat = Writer::new();
    chat.string("hi everyone")
        .bytes(&0i64.to_be_bytes())
        .bytes(&0i64.to_be_bytes())
        .bool(false)
        .varint(0)
        .bytes(&[0u8; 3]);
    c.send(&chat.packet(ids.play_sb_chat)).await.unwrap();
    let cancel_msg = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&cancel_msg.data, "Chat muted in limbo"));

    // Plugin command works in limbo.
    command(&mut c, "hello").await;
    let reply = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&reply.data, "Hello from limbo plugin"));

    // Unknown command returns "&cUnknown command."
    command(&mut c, "doesnotexist").await;
    let unk = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&unk.data, "Unknown command."));

    // Movement updates tracked position for player_position op.
    let mut mv = Writer::new();
    mv.bytes(&12.5f64.to_be_bytes())
        .bytes(&101.0f64.to_be_bytes())
        .bytes(&(-3.25f64).to_be_bytes())
        .bool(true);
    c.send(&mv.packet(ids.play_sb_move_pos)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let pos = proxy.call(
        "limboplug",
        &serde_json::json!({"op": "player_position", "player": "Tester"}),
    );
    assert_eq!(pos["server"], "limbo");
    assert_eq!(pos["x"], 12.5);
    assert_eq!(pos["y"], 101.0);
    assert_eq!(pos["z"], -3.25);
}

#[tokio::test]
async fn limbo_unknown_when_not_active() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_limbo_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            limbo: crate::limbo::LimboConfig {
                enabled: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;

    // choose_server returning "limbo" is ignored when inactive.
    let choose_wasm = wat_event_recorder_with_response(
        "chooser",
        &["choose_server"],
        Some(r#"{"server":"limbo"}"#),
    );
    let mut plugins = Plugins::none();
    plugins
        .load_bytes("chooser.wasm", &choose_wasm, proxy.clone())
        .unwrap();
    proxy.set_plugins(plugins);

    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = limbo_client_join(addr, "Tester").await;
    assert_eq!(next_event(&mut ev).await, "a:login:Tester");

    command(&mut c, "server limbo").await;
    let unk = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&unk.data, "There's no server called "));

    let Outcome::Lines(lines) = console::execute(&proxy, "send Tester limbo").await else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["unknown server limbo"]);

    assert_eq!(
        proxy.call(
            "chooser",
            &serde_json::json!({"op": "send", "player": "Tester", "server": "limbo"}),
        ),
        serde_json::json!({"ok": false})
    );
    let servers = proxy.call("chooser", &serde_json::json!({"op": "servers"}));
    assert_eq!(servers.as_array().unwrap().len(), 1);

    // Loading a plugin with "limbo": true activates it; unloading deactivates it again.
    std::fs::create_dir_all(proxy.plugins_dir()).unwrap();
    let limbo_wasm = wat_static_plugin(
        r#"{"abi":1,"name":"needlimbo","version":"1.0","limbo":true}"#,
        None,
        None,
    );
    std::fs::write(proxy.plugins_dir().join("needlimbo.wasm"), &limbo_wasm).unwrap();
    let _ = console::execute(&proxy, "plugin load needlimbo.wasm").await;
    assert!(proxy.limbo_active());
    let servers_active = proxy.call("chooser", &serde_json::json!({"op": "servers"}));
    assert_eq!(servers_active.as_array().unwrap().len(), 2);

    let _ = console::execute(&proxy, "plugin unload needlimbo").await;
    assert!(!proxy.limbo_active());
    let servers_inactive = proxy.call("chooser", &serde_json::json!({"op": "servers"}));
    assert_eq!(servers_inactive.as_array().unwrap().len(), 1);
}

pub(super) async fn controllable_limbo_backend(
    name: &'static str,
    events: mpsc::UnboundedSender<String>,
) -> (String, tokio::sync::watch::Sender<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let (online_tx, online_rx) = tokio::sync::watch::channel(true);
    tokio::spawn(async move {
        loop {
            let Ok((s, _)) = listener.accept().await else {
                break;
            };
            let mut rx = online_rx.clone();
            if !*rx.borrow() {
                drop(s);
                continue;
            }
            let events = events.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = limbo_backend_conn(name, s, events) => {}
                    _ = rx.wait_for(|&up| !up) => {}
                }
            });
        }
    });
    (addr, online_tx)
}

async fn drain_client_to_reconnected_backend(c: &mut Conn, ids: &crate::versions::Ids) {
    // Switching back from limbo may be seamless (respawn/login) or via reconfiguration.
    loop {
        let p = tokio::time::timeout(Duration::from_secs(3), c.read())
            .await
            .expect("timed out waiting for reconnect packets")
            .unwrap();
        if p.id == ids.play_cb_start_config {
            c.send(&Packet::new(ids.play_sb_config_ack, vec![]))
                .await
                .unwrap();
            limbo_client_configure(c, ids).await;
            expect(c, ids.play_cb_login).await;
            break;
        }
        if p.id == ids.play_cb_commands {
            // Reached end of seamless switch packets from fake_limbo_backend.
            break;
        }
    }
}

#[tokio::test]
async fn limbo_auto_reconnect_on_backend_recovery() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let (a_addr, a_online) = controllable_limbo_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: true,
            limbo: crate::limbo::LimboConfig {
                enabled: true,
                fallback: true,
                probe: false,
                reconnect: true,
                reconnect_delay_ms: 0,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a_addr)],
    )
    .await;
    proxy.bind_self();
    ping::ping_all(&proxy).await;

    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = limbo_client_join(addr, "RecoverMe").await;
    assert_eq!(next_event(&mut ev).await, "a:login:RecoverMe");

    // Crash backend `a` -> player falls back to limbo.
    a_online.send(false).unwrap();
    let _pos = read_until(&mut c, ids.play_cb_position).await;
    expect(&mut c, ids.play_cb_abilities).await;
    expect(&mut c, ids.play_cb_commands).await;
    let p = proxy.call(
        "test",
        &serde_json::json!({"op": "player", "name": "RecoverMe"}),
    );
    assert_eq!(p["server"], "limbo");

    // Ping sees `a` is offline.
    ping::ping_all(&proxy).await;
    assert!(proxy.status("a").unwrap().is_offline());

    // Bring `a` back online and run ping -> player automatically reconnects to `a`.
    a_online.send(true).unwrap();
    ping::ping_all(&proxy).await;
    assert!(!proxy.status("a").unwrap().is_offline());

    let client_task = tokio::spawn(async move {
        drain_client_to_reconnected_backend(&mut c, &ids).await;
        c
    });
    assert_eq!(next_event(&mut ev).await, "a:login:RecoverMe");
    let _c = client_task.await.unwrap();

    let p = proxy.call(
        "test",
        &serde_json::json!({"op": "player", "name": "RecoverMe"}),
    );
    assert_eq!(p["server"], "a");
}

#[tokio::test]
async fn limbo_auto_reconnect_stagger_and_manual_limbo_respected() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let (a_addr, a_online) = controllable_limbo_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: true,
            limbo: crate::limbo::LimboConfig {
                enabled: true,
                fallback: true,
                probe: false,
                listed: true,
                reconnect: true,
                reconnect_delay_ms: 120,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a_addr)],
    )
    .await;
    proxy.bind_self();
    ping::ping_all(&proxy).await;

    let ids = crate::versions::ids(PROTO).unwrap();

    // ManualPlayer intentionally switches to limbo.
    let mut c_manual = limbo_client_join(addr, "ManualPlayer").await;
    assert_eq!(next_event(&mut ev).await, "a:login:ManualPlayer");
    command(&mut c_manual, "server limbo").await;
    let _pos = read_until(&mut c_manual, ids.play_cb_position).await;
    expect(&mut c_manual, ids.play_cb_abilities).await;
    expect(&mut c_manual, ids.play_cb_commands).await;
    assert_eq!(next_event(&mut ev).await, "a:closed:ManualPlayer");

    // Two fallback players join `a`.
    let mut c1 = limbo_client_join(addr, "FallbackOne").await;
    assert_eq!(next_event(&mut ev).await, "a:login:FallbackOne");
    let mut c2 = limbo_client_join(addr, "FallbackTwo").await;
    assert_eq!(next_event(&mut ev).await, "a:login:FallbackTwo");

    // Crash `a` -> FallbackOne and FallbackTwo enter fallback limbo.
    a_online.send(false).unwrap();
    for c in [&mut c1, &mut c2] {
        let _pos = read_until(c, ids.play_cb_position).await;
        expect(c, ids.play_cb_abilities).await;
        expect(c, ids.play_cb_commands).await;
    }

    ping::ping_all(&proxy).await;
    assert!(proxy.status("a").unwrap().is_offline());

    // Recover `a` and trigger ping.
    a_online.send(true).unwrap();
    ping::ping_all(&proxy).await;

    let t1 = tokio::spawn(async move {
        drain_client_to_reconnected_backend(&mut c1, &ids).await;
        c1
    });
    let t2 = tokio::spawn(async move {
        drain_client_to_reconnected_backend(&mut c2, &ids).await;
        c2
    });

    let first_ev = next_event(&mut ev).await;
    let t_first = std::time::Instant::now();
    let second_ev = next_event(&mut ev).await;
    let gap = t_first.elapsed();

    assert_eq!(first_ev, "a:login:FallbackOne");
    assert_eq!(second_ev, "a:login:FallbackTwo");
    assert!(
        gap >= Duration::from_millis(80),
        "expected stagger between reconnects, got {gap:?}"
    );

    let (_c1, _c2) = (t1.await.unwrap(), t2.await.unwrap());

    // ManualPlayer must remain in limbo and not be reconnected.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        ev.try_recv().is_err(),
        "manual limbo player was reconnected"
    );
    let p_manual = proxy.call(
        "test",
        &serde_json::json!({"op": "player", "name": "ManualPlayer"}),
    );
    assert_eq!(p_manual["server"], "limbo");
}

#[tokio::test]
async fn limbo_auto_reconnect_disabled_by_config() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let (a_addr, a_online) = controllable_limbo_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: true,
            limbo: crate::limbo::LimboConfig {
                enabled: true,
                fallback: true,
                probe: false,
                reconnect: false,
                reconnect_delay_ms: 0,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a_addr)],
    )
    .await;
    proxy.bind_self();
    ping::ping_all(&proxy).await;

    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = limbo_client_join(addr, "StayInLimbo").await;
    assert_eq!(next_event(&mut ev).await, "a:login:StayInLimbo");

    a_online.send(false).unwrap();
    let _pos = read_until(&mut c, ids.play_cb_position).await;
    expect(&mut c, ids.play_cb_abilities).await;
    expect(&mut c, ids.play_cb_commands).await;

    ping::ping_all(&proxy).await;
    a_online.send(true).unwrap();
    ping::ping_all(&proxy).await;

    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(ev.try_recv().is_err());
    let p = proxy.call(
        "test",
        &serde_json::json!({"op": "player", "name": "StayInLimbo"}),
    );
    assert_eq!(p["server"], "limbo");
}
