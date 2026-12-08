use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use super::helpers::*;
use crate::anticheat::{self, AntiCheatConfig};
use crate::auth;
use crate::codec::Conn;
use crate::perms::Node;
use crate::protocol::{Packet, Writer};
use crate::versions;

fn move_pos_packet(ids: &versions::Ids, x: f64, y: f64, z: f64, on_ground: bool) -> Packet {
    let mut w = Writer::new();
    w.bytes(&x.to_be_bytes())
        .bytes(&y.to_be_bytes())
        .bytes(&z.to_be_bytes())
        .bytes(&[u8::from(on_ground)]);
    w.packet(ids.play_sb_move_pos)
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

/// Fake backend that optionally sends `play_cb_abilities` with `allow_flying` after Login.
async fn abilities_backend(allow_flying: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let _ = abilities_backend_conn(s, allow_flying).await;
            });
        }
    });
    addr
}

async fn abilities_backend_conn(s: TcpStream, allow_flying: bool) -> anyhow::Result<()> {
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

    // Play phase: Welcome + Commands (expected by client_configure), then Login + optional Abilities.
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
        .bytes(&[0u8]); // survival
    c.send(&w.packet(ids.play_cb_login)).await?;

    if allow_flying {
        let mut w = Writer::new();
        w.bytes(&[0x04u8]) // allow_flying
            .bytes(&0.05f32.to_be_bytes())
            .bytes(&0.1f32.to_be_bytes());
        c.send(&w.packet(ids.play_cb_abilities)).await?;
    }

    // Echo chat back as system chat so the test can verify the connection is still alive.
    loop {
        let p = c.read().await?;
        if p.id == ids.play_sb_chat {
            let mut r = p.reader();
            let msg = r.string(256).unwrap_or_default();
            let mut w = Writer::new();
            w.string(&format!("echo:{msg}")).bool(false);
            c.send(&w.packet(ids.play_cb_system_chat)).await?;
        }
    }
}

#[tokio::test]
async fn anticheat_bad_packets_flags_alerts_staff_and_kicks() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let lobby = fake_backend("lobby", ev_tx).await;
    let ac_cfg = AntiCheatConfig {
        enabled: true,
        action: "kick".into(),
        vl_kick: 5,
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

    let (mut staff, _) = join_as(addr, "Staff", "localhost", None).await;
    let staff_uuid = auth::offline_uuid("Staff");
    proxy
        .perms
        .set_user_node(staff_uuid, Node::new("sweep.anticheat.alerts"))
        .await
        .unwrap();
    proxy
        .perms
        .set_user_node(staff_uuid, Node::new("sweep.anticheat.bypass"))
        .await
        .unwrap();

    let (mut cheater, _) = join_as(addr, "Cheater", "localhost", None).await;

    let ids = versions::ids(PROTO).unwrap();
    // Impossible pitch > 90 triggers bad_packets (VL += 5 >= vl_kick=5) immediately.
    cheater
        .send(&move_pos_rot_packet(&ids, 0.0, 64.0, 0.0, 0.0, 95.0, true))
        .await
        .unwrap();

    let kick = read_until(&mut cheater, ids.play_cb_disconnect).await;
    assert!(
        contains(&kick.data, "bad_packets"),
        "expected disconnect reason to contain check name"
    );

    let alert = read_until(&mut staff, ids.play_cb_system_chat).await;
    assert!(
        contains(&alert.data, "Cheater") && contains(&alert.data, "bad_packets"),
        "expected staff alert mentioning Cheater and bad_packets"
    );

    let rendered = proxy.metrics.render(proxy.as_ref());
    assert!(
        rendered.contains(r#"sweep_anticheat_flags_total{check="bad_packets"} 1"#),
        "metrics should record bad_packets flag: {rendered}"
    );
}

#[tokio::test]
async fn anticheat_bypass_permission_skips_checks() {
    let lobby = abilities_backend(false).await;
    let ac_cfg = AntiCheatConfig {
        enabled: true,
        action: "kick".into(),
        vl_kick: 1,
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

    let (mut trusted, _) = join_as(addr, "Trusted", "localhost", None).await;
    let trusted_uuid = auth::offline_uuid("Trusted");
    proxy
        .perms
        .set_user_node(trusted_uuid, Node::new("sweep.anticheat.bypass"))
        .await
        .unwrap();

    let ids = versions::ids(PROTO).unwrap();

    // Send impossible pitch that would immediately kick a non-bypassed player.
    trusted
        .send(&move_pos_rot_packet(&ids, 0.0, 64.0, 0.0, 0.0, 120.0, true))
        .await
        .unwrap();

    // Send chat and verify backend still echoes back (player not kicked).
    let mut w = Writer::new();
    w.string("still-here");
    trusted.send(&w.packet(ids.play_sb_chat)).await.unwrap();
    let echo = read_until(&mut trusted, ids.play_cb_system_chat).await;
    assert!(contains(&echo.data, "echo:still-here"));

    let rendered = proxy.metrics.render(proxy.as_ref());
    assert!(
        !rendered.contains("sweep_anticheat_flags_total{check="),
        "bypassed player should not trigger flags"
    );
}

#[tokio::test]
async fn anticheat_fly_nofall_kicked_and_allow_flying_exempt() {
    let survival_backend = abilities_backend(false).await;
    let fly_backend = abilities_backend(true).await;

    let ac_cfg = AntiCheatConfig {
        enabled: true,
        action: "kick".into(),
        vl_kick: 2,
        ..Default::default()
    };
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            anticheat: ac_cfg,
            try_servers: Some(vec!["survival".into()]),
            ..Default::default()
        },
        &[("survival", survival_backend), ("creative", fly_backend)],
    )
    .await;

    let ids = versions::ids(PROTO).unwrap();
    let (mut flyer, _) = join_as(addr, "Flyer", "localhost", None).await;
    let (mut nofaller, _) = join_as(addr, "NoFaller", "localhost", None).await;

    // Also connect a player to the allow_flying backend via forced-host-less separate proxy?
    // Simpler: test allow_flying on a second tiny proxy in parallel or same test.
    let (addr2, _proxy2, _dir2) = start_proxy_with(
        ProxyOpts {
            anticheat: AntiCheatConfig {
                enabled: true,
                action: "kick".into(),
                vl_kick: 2,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("creative", abilities_backend(true).await)],
    )
    .await;
    let (mut allowed, _) = join_as(addr2, "AllowedFlyer", "localhost", None).await;

    // Wait past the 3-second join grace period.
    tokio::time::sleep(Duration::from_millis(3200)).await;

    // 1. Flyer hovers in mid-air after a normal takeoff -> kicked for fly.
    flyer
        .send(&move_pos_packet(&ids, 0.0, 64.0, 0.0, true))
        .await
        .unwrap();
    for i in 1..=22 {
        tokio::time::sleep(Duration::from_millis(55)).await;
        if flyer
            .send(&move_pos_packet(&ids, i as f64 * 0.1, 64.42, 0.0, false))
            .await
            .is_err()
        {
            break;
        }
    }
    let kick = read_until(&mut flyer, ids.play_cb_disconnect).await;
    assert!(
        contains(&kick.data, "fly"),
        "expected fly kick, got {:?}",
        kick.data
    );

    // 2. NoFaller falls steeply while claiming on_ground=true -> kicked for nofall.
    nofaller
        .send(&move_pos_packet(&ids, 0.0, 80.0, 0.0, true))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(55)).await;
    nofaller
        .send(&move_pos_packet(&ids, 0.0, 79.0, 0.0, true))
        .await
        .unwrap();
    let kick = read_until(&mut nofaller, ids.play_cb_disconnect).await;
    assert!(
        contains(&kick.data, "nofall"),
        "expected nofall kick, got {:?}",
        kick.data
    );

    // 3. Player with allow_flying hovers in mid-air -> NOT kicked.
    allowed
        .send(&move_pos_packet(&ids, 0.0, 64.0, 0.0, true))
        .await
        .unwrap();
    for i in 1..=22 {
        tokio::time::sleep(Duration::from_millis(55)).await;
        allowed
            .send(&move_pos_packet(&ids, i as f64 * 0.1, 65.0, 0.0, false))
            .await
            .unwrap();
    }
    let mut w = Writer::new();
    w.string("flying-ok");
    allowed.send(&w.packet(ids.play_sb_chat)).await.unwrap();
    let echo = read_until(&mut allowed, ids.play_cb_system_chat).await;
    assert!(contains(&echo.data, "echo:flying-ok"));

    let rendered = proxy.metrics.render(proxy.as_ref());
    assert!(rendered.contains(r#"sweep_anticheat_flags_total{check="fly"}"#));
    assert!(rendered.contains(r#"sweep_anticheat_flags_total{check="nofall"}"#));
}

/// Fake backend that records every Play packet received from the proxy and echoes chat.
async fn recording_backend(tx: mpsc::UnboundedSender<Packet>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let tx = tx.clone();
            tokio::spawn(async move {
                let _ = recording_backend_conn(s, tx).await;
            });
        }
    });
    addr
}

async fn recording_backend_conn(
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

    // Play phase: Welcome + Commands + Login (survival).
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
            let mut w = Writer::new();
            w.string(&format!("echo:{msg}")).bool(false);
            c.send(&w.packet(ids.play_cb_system_chat)).await?;
        }
    }
}

#[tokio::test]
async fn anticheat_setback_drops_cheated_move_and_absorbs_teleport_confirm() {
    let (pkt_tx, mut pkt_rx) = mpsc::unbounded_channel();
    let lobby = recording_backend(pkt_tx).await;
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
    let (mut cheater, _) = join_as(addr, "ClickTPUser", "localhost", None).await;

    // Wait past the 3-second join grace period.
    tokio::time::sleep(Duration::from_millis(3200)).await;

    // 1. Send a valid initial position (forwarded to backend).
    cheater
        .send(&move_pos_rot_packet(&ids, 1.0, 64.0, 2.0, 30.0, 5.0, true))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(55)).await;

    // 2. Send a cheated 24-block ClickTP move (must be dropped and rubberbanded).
    cheater
        .send(&move_pos_packet(&ids, 25.0, 64.0, 2.0, true))
        .await
        .unwrap();

    // 3. Client receives synthesized play_cb_position snapping back to (1.0, 64.0, 2.0).
    let setback_pkt = read_until(&mut cheater, ids.play_cb_position).await;
    let sp = anticheat::parse_cb_position(&setback_pkt.data, PROTO)
        .expect("setback play_cb_position should parse");
    assert_eq!((sp.x, sp.y, sp.z), (1.0, 64.0, 2.0));
    let tid = anticheat::parse_cb_position_teleport_id(&setback_pkt.data, PROTO)
        .expect("setback teleport_id should parse");
    assert!(
        tid >= anticheat::SETBACK_TELEPORT_ID_BASE,
        "expected setback teleport ID >= {:#x}, got {tid:#x}",
        anticheat::SETBACK_TELEPORT_ID_BASE
    );

    // 4. Client confirms the setback teleport ID (proxy must absorb it, NOT forward to backend).
    let mut w = Writer::new();
    w.varint(tid);
    cheater
        .send(&w.packet(ids.play_sb_teleport_confirm))
        .await
        .unwrap();

    // 5. Synchronization barrier: send chat and await echo from backend.
    let mut w = Writer::new();
    w.string("sync-after-setback");
    cheater.send(&w.packet(ids.play_sb_chat)).await.unwrap();
    let echo = read_until(&mut cheater, ids.play_cb_system_chat).await;
    assert!(contains(&echo.data, "echo:sync-after-setback"));

    // 6. Verify backend received the valid move, did NOT receive the ClickTP move,
    //    and did NOT receive the absorbed setback teleport_confirm.
    let mut saw_valid_move = false;
    while let Ok(p) = pkt_rx.try_recv() {
        if p.id == ids.play_sb_move_pos || p.id == ids.play_sb_move_pos_rot {
            let mv = if p.id == ids.play_sb_move_pos {
                anticheat::parse_move_pos(&p.data, PROTO).unwrap()
            } else {
                anticheat::parse_move_pos_rot(&p.data, PROTO).unwrap()
            };
            if mv.pos == Some((1.0, 64.0, 2.0)) {
                saw_valid_move = true;
            }
            assert_ne!(
                mv.pos,
                Some((25.0, 64.0, 2.0)),
                "cheated ClickTP move must be dropped and not forwarded to backend"
            );
        }
        if p.id == ids.play_sb_teleport_confirm {
            let confirmed = anticheat::parse_sb_teleport_confirm(&p.data);
            assert_ne!(
                confirmed,
                Some(tid),
                "setback teleport_confirm must be absorbed by the proxy"
            );
        }
    }
    assert!(
        saw_valid_move,
        "valid move before ClickTP should have reached backend"
    );

    let rendered = proxy.metrics.render(proxy.as_ref());
    assert!(rendered.contains(r#"sweep_anticheat_flags_total{check="clicktp"} 1"#));
}

fn spawn_entity_packet(ids: &versions::Ids, entity_id: i32, x: f64, y: f64, z: f64) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id)
        .bytes(&[0u8; 16])
        .varint(128)
        .bytes(&x.to_be_bytes())
        .bytes(&y.to_be_bytes())
        .bytes(&z.to_be_bytes())
        .bytes(&[0u8; 3])
        .varint(0)
        .bytes(&[0u8; 6]);
    w.packet(ids.play_cb_spawn_entity)
}

fn rel_entity_move_packet(
    ids: &versions::Ids,
    entity_id: i32,
    dx: i16,
    dy: i16,
    dz: i16,
) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id)
        .bytes(&dx.to_be_bytes())
        .bytes(&dy.to_be_bytes())
        .bytes(&dz.to_be_bytes())
        .bool(true);
    w.packet(ids.play_cb_rel_entity_move)
}

fn interact_attack_packet(ids: &versions::Ids, entity_id: i32) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id).varint(1).bool(false);
    w.packet(ids.play_sb_interact)
}

/// Fake backend that spawns an entity, moves it on chat command `"move-far"`, and records received Play packets.
async fn combat_backend(tx: mpsc::UnboundedSender<Packet>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let tx = tx.clone();
            tokio::spawn(async move {
                let _ = combat_backend_conn(s, tx).await;
            });
        }
    });
    addr
}

async fn combat_backend_conn(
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

    // Spawn entity 100 at (0.0, 64.0, 2.3), then move it +0.5 on Z -> (0.0, 64.0, 2.8).
    // Minimum eye-to-AABB distance is 1.7 (> 1.5 for back-attack, <= 3.4 for reach).
    c.send(&spawn_entity_packet(&ids, 100, 0.0, 64.0, 2.3))
        .await?;
    c.send(&rel_entity_move_packet(&ids, 100, 0, 0, 2048))
        .await?;

    // Spawn entity 200 far away at (0.0, 64.0, 6.0) for reach check.
    c.send(&spawn_entity_packet(&ids, 200, 0.0, 64.0, 6.0))
        .await?;

    loop {
        let p = c.read().await?;
        let _ = tx.send(p.clone());
        if p.id == ids.play_sb_chat {
            let mut r = p.reader();
            let msg = r.string(256).unwrap_or_default();
            let mut w = Writer::new();
            w.string(&format!("echo:{msg}")).bool(false);
            c.send(&w.packet(ids.play_cb_system_chat)).await?;
        }
    }
}

#[tokio::test]
async fn anticheat_combat_reach_killaura_hitboxes_drops_attacks_and_flags() {
    let (pkt_tx, mut pkt_rx) = mpsc::unbounded_channel();
    let lobby = combat_backend(pkt_tx).await;
    let ac_cfg = AntiCheatConfig {
        enabled: true,
        action: "alert".into(),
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
    let (mut player, _) = join_as(addr, "CombatCheater", "localhost", None).await;

    // Drain initial entity spawns from backend so we know proxy has observed them.
    let _ = read_until(&mut player, ids.play_cb_spawn_entity).await;
    let _ = read_until(&mut player, ids.play_cb_rel_entity_move).await;
    let _ = read_until(&mut player, ids.play_cb_spawn_entity).await;

    // 1. Valid position facing +Z (yaw = 0, pitch = 0) -> valid attack on entity 100 reaches backend.
    player
        .send(&move_pos_rot_packet(&ids, 0.0, 64.0, 0.0, 0.0, 0.0, true))
        .await
        .unwrap();
    player
        .send(&interact_attack_packet(&ids, 100))
        .await
        .unwrap();

    // 2. Reach attack on entity 200 (at z = 6.0) -> must be dropped and flag "reach".
    player
        .send(&interact_attack_packet(&ids, 200))
        .await
        .unwrap();

    // 3. Turn 45 deg off-axis (2 rotation packets so both last/prev rotations miss entity 100) -> flag "hitboxes" & drop.
    player
        .send(&move_pos_rot_packet(&ids, 0.0, 64.0, 0.0, 45.0, 0.0, true))
        .await
        .unwrap();
    player
        .send(&move_pos_rot_packet(&ids, 0.0, 64.0, 0.0, 45.0, 0.0, true))
        .await
        .unwrap();
    player
        .send(&interact_attack_packet(&ids, 100))
        .await
        .unwrap();

    // 4. Turn 180 deg (2 rotation packets so both last/prev rotations face away) -> flag "killaura" & drop.
    player
        .send(&move_pos_rot_packet(&ids, 0.0, 64.0, 0.0, 180.0, 0.0, true))
        .await
        .unwrap();
    player
        .send(&move_pos_rot_packet(&ids, 0.0, 64.0, 0.0, 180.0, 0.0, true))
        .await
        .unwrap();
    player
        .send(&interact_attack_packet(&ids, 100))
        .await
        .unwrap();

    // Synchronization barrier: chat echo confirms all prior packets were processed.
    let mut w = Writer::new();
    w.string("combat-sync");
    player.send(&w.packet(ids.play_sb_chat)).await.unwrap();
    let echo = read_until(&mut player, ids.play_cb_system_chat).await;
    assert!(contains(&echo.data, "echo:combat-sync"));

    // Verify backend received ONLY the 1 valid attack on entity 100 (none of the 3 cheated attacks).
    let mut received_attacks = Vec::new();
    while let Ok(p) = pkt_rx.try_recv() {
        if p.id == ids.play_sb_interact
            && let Some(eid) = anticheat::parse_sb_interact_attack(&p.data, PROTO)
        {
            received_attacks.push(eid);
        }
    }
    assert_eq!(
        received_attacks,
        vec![100],
        "only the 1 legitimate attack should reach the backend; cheated reach/hitboxes/killaura attacks must be dropped"
    );

    let rendered = proxy.metrics.render(proxy.as_ref());
    assert!(
        rendered.contains(r#"sweep_anticheat_flags_total{check="reach"} 1"#),
        "expected reach flag in metrics: {rendered}"
    );
    assert!(
        rendered.contains(r#"sweep_anticheat_flags_total{check="hitboxes"} 1"#),
        "expected hitboxes flag in metrics: {rendered}"
    );
    assert!(
        rendered.contains(r#"sweep_anticheat_flags_total{check="killaura"} 1"#),
        "expected killaura flag in metrics: {rendered}"
    );
}

fn spawn_typed_entity_packet(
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
        .bytes(&[0u8; 3])
        .varint(0)
        .bytes(&[0u8; 6]);
    w.packet(ids.play_cb_spawn_entity)
}

fn slime_size_metadata_packet(ids: &versions::Ids, entity_id: i32, size: i32) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id)
        .bytes(&[16])
        .varint(1)
        .varint(size)
        .bytes(&[0xFF]);
    w.packet(ids.play_cb_entity_metadata)
}

fn open_screen_packet(ids: &versions::Ids, window_id: i32) -> Packet {
    let mut w = Writer::new();
    w.varint(window_id).varint(2).bytes(
        &crate::component::Text::new()
            .push("Chest", "white")
            .encode(PROTO),
    );
    w.packet(ids.play_cb_open_screen)
}

fn swing_packet(ids: &versions::Ids) -> Packet {
    let mut w = Writer::new();
    w.varint(0);
    w.packet(ids.play_sb_swing.expect("PROTO 767 has play_sb_swing"))
}

/// Fake backend that spawns a ghast (45) and a slime (93), and triggers metadata/container
/// packets in response to chat cues.
async fn extended_combat_backend(tx: mpsc::UnboundedSender<Packet>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let tx = tx.clone();
            tokio::spawn(async move {
                let _ = extended_combat_backend_conn(s, tx).await;
            });
        }
    });
    addr
}

async fn extended_combat_backend_conn(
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

    let mut w = Writer::new();
    w.string("sweep:server").bytes(b"lobby");
    c.send(&w.packet(0x01)).await?;
    c.send(&Packet::new(0x07, b"vanilla-registry".to_vec()))
        .await?;
    loop {
        if c.read().await?.id == 0x00 {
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

    // Entity 300: Ghast (type 45 in 1.21.1, 4x4) at z = 5.0 (edge 2.9 -> valid!).
    c.send(&spawn_typed_entity_packet(&ids, 300, 45, 0.0, 64.0, 5.0))
        .await?;
    // Entity 301: Slime (type 93 in 1.21.1) at z = 4.2 (default size 4 -> edge 3.06 -> valid).
    c.send(&spawn_typed_entity_packet(&ids, 301, 93, 0.0, 64.0, 4.2))
        .await?;
    // Entity 302: Player (type 128 in 1.21.1) at z = 2.0 (in range).
    c.send(&spawn_typed_entity_packet(&ids, 302, 128, 0.0, 64.0, 2.0))
        .await?;

    loop {
        let p = c.read().await?;
        let _ = tx.send(p.clone());
        if p.id == ids.play_sb_chat {
            let mut r = p.reader();
            let msg = r.string(256).unwrap_or_default();
            if msg == "shrink-slime" {
                c.send(&slime_size_metadata_packet(&ids, 301, 1)).await?;
            } else if msg == "open-chest" {
                c.send(&open_screen_packet(&ids, 1)).await?;
            }
            let mut w = Writer::new();
            w.string(&format!("echo:{msg}")).bool(false);
            c.send(&w.packet(ids.play_cb_system_chat)).await?;
        }
    }
}

#[tokio::test]
async fn anticheat_combat_entity_sizes_multi_interact_and_noswing() {
    let (pkt_tx, mut pkt_rx) = mpsc::unbounded_channel();
    let lobby = extended_combat_backend(pkt_tx).await;
    let ac_cfg = AntiCheatConfig {
        enabled: true,
        action: "alert".into(),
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
    let (mut player, _) = join_as(addr, "CombatNew", "localhost", None).await;

    // Drain the 3 entity spawns so proxy has observed them.
    for _ in 0..3 {
        let _ = read_until(&mut player, ids.play_cb_spawn_entity).await;
    }

    // Position facing +Z.
    player
        .send(&move_pos_rot_packet(&ids, 0.0, 64.0, 0.0, 0.0, 0.0, true))
        .await
        .unwrap();

    // 1. Attack Ghast (300) at z=5.0 + swing -> must PASS (real 4x4 size).
    player
        .send(&interact_attack_packet(&ids, 300))
        .await
        .unwrap();
    player.send(&swing_packet(&ids)).await.unwrap();

    // 2. Attack Slime (301) at z=4.2 before size metadata -> assumed size 4 -> must PASS.
    player
        .send(&interact_attack_packet(&ids, 301))
        .await
        .unwrap();
    player.send(&swing_packet(&ids)).await.unwrap();

    // 3. Ask backend to send metadata shrinking Slime 301 to size 1, wait until observed.
    let mut w = Writer::new();
    w.string("shrink-slime");
    player.send(&w.packet(ids.play_sb_chat)).await.unwrap();
    let _ = read_until(&mut player, ids.play_cb_entity_metadata).await;
    let _ = read_until(&mut player, ids.play_cb_system_chat).await;

    // Now attacking Slime 301 at z=4.2 must flag reach & drop!
    player
        .send(&interact_attack_packet(&ids, 301))
        .await
        .unwrap();
    player.send(&swing_packet(&ids)).await.unwrap();

    // 4. Open chest (window 1), attack entity 302 -> flags multi_interact once & drops!
    let mut w = Writer::new();
    w.string("open-chest");
    player.send(&w.packet(ids.play_sb_chat)).await.unwrap();
    let _ = read_until(&mut player, ids.play_cb_open_screen).await;
    let _ = read_until(&mut player, ids.play_cb_system_chat).await;

    player
        .send(&interact_attack_packet(&ids, 302))
        .await
        .unwrap();
    player.send(&swing_packet(&ids)).await.unwrap();

    // Close chest (window 1), attack entity 302 -> passes!
    let mut w = Writer::new();
    w.bytes(&[1u8]); // u8 window_id for PROTO 767 (< 1.21.2)
    player
        .send(&w.packet(ids.play_sb_container_close))
        .await
        .unwrap();
    player
        .send(&interact_attack_packet(&ids, 302))
        .await
        .unwrap();
    player.send(&swing_packet(&ids)).await.unwrap();

    // 5. NoSwing: 6 attacks spaced 65ms apart with NO swings -> flags noswing!
    for _ in 0..6 {
        tokio::time::sleep(Duration::from_millis(65)).await;
        player
            .send(&interact_attack_packet(&ids, 302))
            .await
            .unwrap();
    }

    // Sync barrier.
    let mut w = Writer::new();
    w.string("done");
    player.send(&w.packet(ids.play_sb_chat)).await.unwrap();
    let echo = read_until(&mut player, ids.play_cb_system_chat).await;
    assert!(contains(&echo.data, "echo:done"));

    let mut received = Vec::new();
    while let Ok(p) = pkt_rx.try_recv() {
        if p.id == ids.play_sb_interact
            && let Some(eid) = anticheat::parse_sb_interact_attack(&p.data, PROTO)
        {
            received.push(eid);
        }
    }
    assert!(received.contains(&300), "ghast hit at z=5.0 must pass");
    assert_eq!(
        received.iter().filter(|&&id| id == 301).count(),
        1,
        "only pre-shrink slime hit should reach backend; size-1 reach hit must drop"
    );

    let rendered = proxy.metrics.render(proxy.as_ref());
    assert!(
        rendered.contains(r#"sweep_anticheat_flags_total{check="reach"} 1"#),
        "expected 1 reach flag (size-1 slime): {rendered}"
    );
    assert!(
        rendered.contains(r#"sweep_anticheat_flags_total{check="multi_interact"} 1"#),
        "expected 1 multi_interact flag: {rendered}"
    );
    assert!(
        rendered.contains(r#"sweep_anticheat_flags_total{check="noswing"} 1"#),
        "expected 1 noswing flag: {rendered}"
    );
}
