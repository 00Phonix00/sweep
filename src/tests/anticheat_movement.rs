use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use super::helpers::*;
use crate::anticheat::{self, AntiCheatConfig, effect_id};
use crate::codec::Conn;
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

fn entity_effect_packet(
    ids: &versions::Ids,
    entity_id: i32,
    effect: i32,
    amplifier: i32,
    duration: i32,
) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id)
        .varint(effect)
        .varint(amplifier)
        .varint(duration)
        .bytes(&[0x07u8]);
    w.packet(ids.play_cb_entity_effect)
}

fn remove_effect_packet(ids: &versions::Ids, entity_id: i32, effect: i32) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id).varint(effect);
    w.packet(ids.play_cb_remove_entity_effect)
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

/// Fake backend controlled by chat triggers so the test can deterministically send
/// potion effects, elytra metadata, and entity velocity packets from the backend.
async fn movement_exemptions_backend(tx: mpsc::UnboundedSender<Packet>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let tx = tx.clone();
            tokio::spawn(async move {
                let _ = movement_exemptions_backend_conn(s, tx).await;
            });
        }
    });
    addr
}

async fn movement_exemptions_backend_conn(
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
                "give-speed2" => {
                    c.send(&entity_effect_packet(&ids, 42, effect_id::SPEED, 1, -1))
                        .await?;
                }
                "clear-speed" => {
                    c.send(&remove_effect_packet(&ids, 42, effect_id::SPEED))
                        .await?;
                }
                "elytra-on" => {
                    c.send(&entity_metadata_flags_packet(&ids, 42, 0x80))
                        .await?;
                }
                "elytra-off" => {
                    c.send(&entity_metadata_flags_packet(&ids, 42, 0x00))
                        .await?;
                }
                "kb" => {
                    // vy = 3200 / 8000 = 0.4 blocks/tick
                    c.send(&entity_velocity_packet(&ids, 42, 0, 3200, 0))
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

async fn trigger(client: &mut Conn, ids: &versions::Ids, cmd: &str) {
    let mut w = Writer::new();
    w.string(cmd);
    client.send(&w.packet(ids.play_sb_chat)).await.unwrap();
    loop {
        let p = client.read().await.unwrap();
        if p.id == ids.play_cb_ping {
            // Vanilla clients immediately reply to Play pings with a matching Play pong.
            client
                .send(&Packet::new(ids.play_sb_pong, p.data.clone()))
                .await
                .unwrap();
            continue;
        }
        if p.id == ids.play_cb_system_chat {
            assert!(contains(&p.data, &format!("ack:{cmd}")));
            break;
        }
    }
}

#[tokio::test]
async fn anticheat_e2e_speed_effect_elytra_forged_confirm_and_velocity() {
    let (pkt_tx, mut pkt_rx) = mpsc::unbounded_channel();
    let lobby = movement_exemptions_backend(pkt_tx).await;
    let ac_cfg = AntiCheatConfig {
        enabled: true,
        action: "alert".into(),
        setback: false,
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
    let (mut player, _) = join_as(addr, "MoveTester", "localhost", None).await;

    // Wait past 3-second join grace.
    tokio::time::sleep(Duration::from_millis(3200)).await;

    // 1. Grant Speed II -> 1.15 b/tick passes with zero speed flags.
    trigger(&mut player, &ids, "give-speed2").await;
    player
        .send(&move_pos_packet(&ids, 0.0, 64.0, 0.0, true))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(55)).await;
    player
        .send(&move_pos_packet(&ids, 1.15, 64.0, 0.0, true))
        .await
        .unwrap();
    trigger(&mut player, &ids, "sync1").await;
    let m1 = proxy.metrics.render(proxy.as_ref());
    assert!(
        !m1.contains(r#"sweep_anticheat_flags_total{check="speed"}"#),
        "Speed II player should not flag speed at 1.15 b/tick: {m1}"
    );

    // 2. Remove Speed II -> same 1.15 b/tick now flags speed!
    trigger(&mut player, &ids, "clear-speed").await;
    tokio::time::sleep(Duration::from_millis(55)).await;
    player
        .send(&move_pos_packet(&ids, 2.30, 64.0, 0.0, true))
        .await
        .unwrap();
    trigger(&mut player, &ids, "sync2").await;
    let m2 = proxy.metrics.render(proxy.as_ref());
    assert!(
        m2.contains(r#"sweep_anticheat_flags_total{check="speed"} 1"#),
        "1.15 b/tick without Speed II should flag speed: {m2}"
    );

    // 3. Elytra gliding (metadata 0x80) exempts high-speed mid-air glide.
    trigger(&mut player, &ids, "elytra-on").await;
    let mut ex = 2.30;
    let mut ey = 64.0;
    for _ in 0..8 {
        tokio::time::sleep(Duration::from_millis(55)).await;
        ex += 1.4;
        ey += 0.25;
        player
            .send(&move_pos_packet(&ids, ex, ey, 0.0, false))
            .await
            .unwrap();
    }
    trigger(&mut player, &ids, "sync3").await;
    let m3 = proxy.metrics.render(proxy.as_ref());
    assert!(
        !m3.contains(r#"sweep_anticheat_flags_total{check="fly"}"#),
        "elytra gliding must not flag fly: {m3}"
    );
    assert!(
        m3.contains(r#"sweep_anticheat_flags_total{check="speed"} 1"#),
        "elytra gliding must not add speed flags: {m3}"
    );
    trigger(&mut player, &ids, "elytra-off").await;

    // Wait past 2s post-elytra grace.
    tokio::time::sleep(Duration::from_millis(2150)).await;

    // 4. Forged teleport-confirm (id 999) is dropped (never reaches backend) and flags bad_packets.
    let mut w = Writer::new();
    w.varint(999);
    player
        .send(&w.packet(ids.play_sb_teleport_confirm))
        .await
        .unwrap();
    trigger(&mut player, &ids, "sync4").await;
    let m4 = proxy.metrics.render(proxy.as_ref());
    assert!(
        m4.contains(r#"sweep_anticheat_flags_total{check="bad_packets"} 1"#),
        "forged teleport_confirm should flag bad_packets: {m4}"
    );
    while let Ok(p) = pkt_rx.try_recv() {
        if p.id == ids.play_sb_teleport_confirm {
            assert_ne!(
                anticheat::parse_sb_teleport_confirm(&p.data),
                Some(999),
                "forged teleport_confirm must be dropped by proxy"
            );
        }
    }

    // 5. Anti-knockback: ignore 3 vertical velocity packets -> flags velocity!
    for _ in 0..3 {
        trigger(&mut player, &ids, "kb").await;
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_millis(55)).await;
            player
                .send(&move_pos_packet(&ids, ex, ey, 0.0, true))
                .await
                .unwrap();
        }
    }
    trigger(&mut player, &ids, "sync5").await;
    let m5 = proxy.metrics.render(proxy.as_ref());
    assert!(
        m5.contains(r#"sweep_anticheat_flags_total{check="velocity"} 1"#),
        "ignoring 3 vertical knockbacks should flag velocity: {m5}"
    );
}
