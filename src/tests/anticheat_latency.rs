//! End-to-end integration tests for transaction-based latency compensation,
//! elytra checks, and vehicle checks.

use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use super::helpers::*;
use crate::anticheat::{self, AntiCheatConfig};
use crate::codec::Conn;
use crate::protocol::{Packet, Writer};
use crate::versions;

fn entity_velocity_packet(
    ids: &versions::Ids,
    entity_id: i32,
    vx: i16,
    vy: i16,
    vz: i16,
) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id)
        .bytes(&vx.to_be_bytes())
        .bytes(&vy.to_be_bytes())
        .bytes(&vz.to_be_bytes());
    w.packet(ids.play_cb_entity_velocity)
}

fn spawn_entity_packet(
    ids: &versions::Ids,
    entity_id: i32,
    entity_type: i32,
    x: f64,
    y: f64,
    z: f64,
) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id)
        .bytes(&[0u8; 16])
        .varint(entity_type)
        .bytes(&x.to_be_bytes())
        .bytes(&y.to_be_bytes())
        .bytes(&z.to_be_bytes())
        .bytes(&[0u8, 0u8, 0u8])
        .varint(0)
        .bytes(&0i16.to_be_bytes())
        .bytes(&0i16.to_be_bytes())
        .bytes(&0i16.to_be_bytes());
    w.packet(ids.play_cb_spawn_entity)
}

fn set_passengers_packet(ids: &versions::Ids, vehicle_id: i32, passengers: &[i32]) -> Packet {
    let mut w = Writer::new();
    w.varint(vehicle_id).varint(passengers.len() as i32);
    for &p in passengers {
        w.varint(p);
    }
    w.packet(ids.play_cb_set_passengers)
}

fn entity_metadata_flags_packet(ids: &versions::Ids, entity_id: i32, shared_flags: u8) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id)
        .bytes(&[0u8])
        .varint(0)
        .bytes(&[shared_flags])
        .bytes(&[0xFFu8]);
    w.packet(ids.play_cb_entity_metadata)
}

fn move_pos_rot_packet(
    ids: &versions::Ids,
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
    on_ground: bool,
) -> Packet {
    let mut w = Writer::new();
    w.bytes(&x.to_be_bytes())
        .bytes(&y.to_be_bytes())
        .bytes(&z.to_be_bytes())
        .bytes(&yaw.to_be_bytes())
        .bytes(&pitch.to_be_bytes())
        .bytes(&[u8::from(on_ground)]);
    w.packet(ids.play_sb_move_pos_rot)
}

fn sb_vehicle_move_packet(
    ids: &versions::Ids,
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
) -> Packet {
    let mut w = Writer::new();
    w.bytes(&x.to_be_bytes())
        .bytes(&y.to_be_bytes())
        .bytes(&z.to_be_bytes())
        .bytes(&yaw.to_be_bytes())
        .bytes(&pitch.to_be_bytes());
    w.packet(ids.play_sb_vehicle_move)
}

async fn latency_backend(tx: mpsc::UnboundedSender<Packet>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let tx = tx.clone();
            tokio::spawn(async move {
                let _ = latency_backend_conn(s, tx).await;
            });
        }
    });
    addr
}

async fn latency_backend_conn(
    s: TcpStream,
    tx: mpsc::UnboundedSender<Packet>,
) -> anyhow::Result<()> {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    let mut c = Conn::new(s);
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
    let _ = r.varint()?;
    let _ = r.bytes(1)?;
    let (sig, payload) = r.remaining().split_at(32);
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
    mac.update(payload);
    mac.verify_slice(sig).unwrap();

    c.send(&Packet::new(0x02, vec![])).await?;
    assert_eq!(c.read().await?.id, 0x03);

    // Config phase
    let mut w = Writer::new();
    w.string("sweep:server").bytes(b"lobby");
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

    let ids = versions::ids(PROTO).unwrap();
    let mut w = Writer::new();
    w.bytes(
        &crate::component::Text::new()
            .push("welcome to lobby", "white")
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

    // Login: entity_id = 42, survival gamemode = 0.
    let mut w = Writer::new();
    w.bytes(&42i32.to_be_bytes())
        .bool(false)
        .varint(1)
        .string("minecraft:overworld")
        .varint(20)
        .varint(10)
        .varint(10)
        .bool(false)
        .bool(true)
        .bool(false)
        .varint(0)
        .string("minecraft:overworld")
        .bytes(&0i64.to_be_bytes())
        .bytes(&[0u8]);
    c.send(&w.packet(ids.play_cb_login)).await?;

    loop {
        let p = c.read().await?;
        let _ = tx.send(p.clone());
        if p.id == ids.play_sb_chat {
            let mut r = p.reader();
            let msg = r.string(256).unwrap_or_default();
            match msg.as_str() {
                "own-vel" => {
                    c.send(&entity_velocity_packet(&ids, 42, 0, 3200, 0))
                        .await?;
                }
                "backend-ping" => {
                    c.send(&anticheat::encode_cb_ping(ids.play_cb_ping, 12345))
                        .await?;
                }
                "mount-boat" => {
                    // PROTO is 767 (1.21.1): boat entity type ID = 10.
                    c.send(&spawn_entity_packet(&ids, 700, 10, 0.0, 64.0, 0.0))
                        .await?;
                    c.send(&set_passengers_packet(&ids, 700, &[42])).await?;
                }
                "dismount-boat" => {
                    c.send(&set_passengers_packet(&ids, 700, &[])).await?;
                }
                "elytra-on" => {
                    c.send(&entity_metadata_flags_packet(&ids, 42, 0x80))
                        .await?;
                }
                _ => {}
            }
            let mut w = Writer::new();
            w.string(&format!("ack:{msg}")).bool(false);
            c.send(&w.packet(ids.play_cb_system_chat)).await?;
        }
    }
}

#[tokio::test]
async fn anticheat_e2e_transaction_ping_pong_swallow_and_backend_ping_passthrough() {
    let (pkt_tx, mut pkt_rx) = mpsc::unbounded_channel();
    let lobby = latency_backend(pkt_tx).await;
    let ac_cfg = AntiCheatConfig {
        enabled: true,
        action: "alert".into(),
        setback: true,
        ..Default::default()
    };
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            anticheat: ac_cfg,
            ..Default::default()
        },
        &[("lobby", lobby)],
    )
    .await;

    let ids = versions::ids(PROTO).unwrap();
    let (mut player, _) = join_as(addr, "TxTester", "localhost", None).await;
    tokio::time::sleep(Duration::from_millis(3200)).await;

    // 1. Trigger own entity_velocity -> proxy MUST inject a proxy-reserved play ping immediately after it.
    let mut w = Writer::new();
    w.string("own-vel");
    player.send(&w.packet(ids.play_sb_chat)).await.unwrap();

    let mut saw_vel = false;
    let mut proxy_ping_id = None;
    loop {
        let p = player.read().await.unwrap();
        if p.id == ids.play_cb_entity_velocity {
            saw_vel = true;
        } else if p.id == ids.play_cb_ping && !saw_vel && proxy_ping_id.is_none() {
            // A periodic timer clock-sync ping before the velocity: answer it like a client.
            let pid = anticheat::parse_sb_pong(&p.data).expect("valid ping id");
            assert!(anticheat::latency::is_proxy_transaction_id(pid));
            player
                .send(&Packet::new(ids.play_sb_pong, p.data.clone()))
                .await
                .unwrap();
        } else if p.id == ids.play_cb_ping && proxy_ping_id.is_none() {
            let pid = anticheat::parse_sb_pong(&p.data).expect("valid ping id");
            assert!(
                anticheat::latency::is_proxy_transaction_id(pid),
                "expected proxy-reserved negative ping id, got {pid}"
            );
            proxy_ping_id = Some(pid);
            // Answer the proxy ping with matching pong.
            player
                .send(&Packet::new(ids.play_sb_pong, p.data.clone()))
                .await
                .unwrap();
        } else if p.id == ids.play_cb_system_chat && contains(&p.data, "ack:own-vel") {
            break;
        }
    }
    let proxy_ping_id = proxy_ping_id.expect("proxy must inject play ping after own velocity");

    // 2. Trigger backend's own ping (id = 12345) -> client receives it and replies pong(12345),
    //    which MUST be forwarded to the backend unchanged while proxy_ping_id is swallowed!
    let mut w = Writer::new();
    w.string("backend-ping");
    player.send(&w.packet(ids.play_sb_chat)).await.unwrap();
    let mut saw_backend_ping = false;
    loop {
        let p = player.read().await.unwrap();
        if p.id == ids.play_cb_ping {
            let pid = anticheat::parse_sb_pong(&p.data).expect("valid ping id");
            if anticheat::latency::is_proxy_transaction_id(pid) {
                // Periodic timer clock-sync ping: answer it like a vanilla client.
                player
                    .send(&Packet::new(ids.play_sb_pong, p.data.clone()))
                    .await
                    .unwrap();
                continue;
            }
            assert_eq!(pid, 12345);
            saw_backend_ping = true;
            player
                .send(&Packet::new(ids.play_sb_pong, p.data.clone()))
                .await
                .unwrap();
        } else if p.id == ids.play_cb_system_chat && contains(&p.data, "ack:backend-ping") {
            break;
        }
    }
    assert!(saw_backend_ping);

    // Sync roundtrip so all serverbound packets have reached the backend channel.
    let mut w = Writer::new();
    w.string("sync-pong");
    player.send(&w.packet(ids.play_sb_chat)).await.unwrap();
    let ack = read_until(&mut player, ids.play_cb_system_chat).await;
    assert!(contains(&ack.data, "ack:sync-pong"));

    let mut backend_saw_12345 = false;
    while let Ok(p) = pkt_rx.try_recv() {
        if p.id == ids.play_sb_pong {
            let pid = anticheat::parse_sb_pong(&p.data).unwrap();
            assert_ne!(
                pid, proxy_ping_id,
                "proxy transaction pong must be swallowed and never forwarded to backend"
            );
            if pid == 12345 {
                backend_saw_12345 = true;
            }
        }
    }
    assert!(
        backend_saw_12345,
        "backend ping/pong id 12345 must still be forwarded to backend"
    );

    // 3. Vehicle check E2E: mount boat, confirm proxy ping, send impossible boat speed (6.0 b/tick)
    //    -> client receives clientbound vehicle_move setback, backend never receives cheated move.
    let mut w = Writer::new();
    w.string("mount-boat");
    player.send(&w.packet(ids.play_sb_chat)).await.unwrap();
    loop {
        let p = player.read().await.unwrap();
        if p.id == ids.play_cb_ping {
            player
                .send(&Packet::new(ids.play_sb_pong, p.data.clone()))
                .await
                .unwrap();
        } else if p.id == ids.play_cb_system_chat && contains(&p.data, "ack:mount-boat") {
            break;
        }
    }
    player
        .send(&sb_vehicle_move_packet(&ids, 0.0, 64.0, 0.0, 0.0, 0.0))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(55)).await;
    player
        .send(&sb_vehicle_move_packet(&ids, 6.0, 64.0, 0.0, 0.0, 0.0))
        .await
        .unwrap();
    let vsb = read_until(&mut player, ids.play_cb_vehicle_move).await;
    let (sx, sy, sz) = anticheat::parse_cb_vehicle_move(&vsb.data).expect("vehicle setback coords");
    assert!((sx - 0.0).abs() < 1e-6 && (sy - 64.0).abs() < 1e-6 && (sz - 0.0).abs() < 1e-6);

    // Dismount boat and verify cheated vehicle_move was dropped.
    let mut w = Writer::new();
    w.string("dismount-boat");
    player.send(&w.packet(ids.play_sb_chat)).await.unwrap();
    loop {
        let p = player.read().await.unwrap();
        if p.id == ids.play_cb_ping {
            player
                .send(&Packet::new(ids.play_sb_pong, p.data.clone()))
                .await
                .unwrap();
        } else if p.id == ids.play_cb_system_chat && contains(&p.data, "ack:dismount-boat") {
            break;
        }
    }
    while let Ok(p) = pkt_rx.try_recv() {
        if p.id == ids.play_sb_vehicle_move
            && let Some(vm) = anticheat::parse_sb_vehicle_move(&p.data, PROTO)
        {
            assert!(
                vm.x < 5.0,
                "cheated serverbound vehicle_move at x={} must be dropped",
                vm.x
            );
        }
    }

    // 4. Elytra check E2E: enable elytra, confirm ping, climb straight up without firework -> flags elytra + setback!
    player
        .send(&move_pos_rot_packet(&ids, 0.0, 100.0, 0.0, 0.0, 0.0, false))
        .await
        .unwrap();
    let mut w = Writer::new();
    w.string("elytra-on");
    player.send(&w.packet(ids.play_sb_chat)).await.unwrap();
    loop {
        let p = player.read().await.unwrap();
        if p.id == ids.play_cb_ping {
            player
                .send(&Packet::new(ids.play_sb_pong, p.data.clone()))
                .await
                .unwrap();
        } else if p.id == ids.play_cb_system_chat && contains(&p.data, "ack:elytra-on") {
            break;
        }
    }
    let mut ey = 100.0;
    for _ in 0..8 {
        tokio::time::sleep(Duration::from_millis(55)).await;
        ey += 0.6;
        player
            .send(&move_pos_rot_packet(&ids, 0.0, ey, 0.0, 0.0, -80.0, false))
            .await
            .unwrap();
    }
    let sb = read_until(&mut player, ids.play_cb_position).await;
    assert!(
        anticheat::parse_cb_position_teleport_id(&sb.data, PROTO)
            .is_some_and(|tid| tid >= anticheat::SETBACK_TELEPORT_ID_BASE),
        "elytra cheat should trigger movement setback"
    );

    let metrics = proxy.metrics.render(proxy.as_ref());
    assert!(
        metrics.contains(r#"sweep_anticheat_flags_total{check="vehicle"} 1"#),
        "expected vehicle flag in metrics: {metrics}"
    );
    assert!(
        metrics.contains(r#"sweep_anticheat_flags_total{check="elytra"}"#),
        "expected elytra flag in metrics: {metrics}"
    );
}
