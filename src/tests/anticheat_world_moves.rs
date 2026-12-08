use std::time::Duration;

use hmac::{Hmac, Mac};
use sha2::Sha256;
use tokio::net::{TcpListener, TcpStream};

use super::helpers::*;
use crate::anticheat::AntiCheatConfig;
use crate::codec::Conn;
use crate::protocol::{Packet, Writer};
use crate::versions;

const PROTO_774: i32 = 774; // 1.21.11
const STATE_AIR: i32 = 0;
const STATE_STONE: i32 = 1;
const STATE_WATER: i32 = 86;

fn move_pos_packet_774(ids: &versions::Ids, x: f64, y: f64, z: f64, on_ground: bool) -> Packet {
    let mut w = Writer::new();
    w.bytes(&x.to_be_bytes())
        .bytes(&y.to_be_bytes())
        .bytes(&z.to_be_bytes())
        .bytes(&[u8::from(on_ground)]);
    w.packet(ids.play_sb_move_pos)
}

fn write_single_section_774(buf: &mut Writer, state_id: i32) {
    buf.bytes(&0i16.to_be_bytes());
    buf.bytes(&[0u8]).varint(state_id);
    buf.bytes(&[0u8]).varint(0);
}

fn write_indirect_section_774(buf: &mut Writer, palette: &[i32], blocks: &[u8; 4096]) {
    let bpe = 4usize;
    buf.bytes(&16i16.to_be_bytes());
    buf.bytes(&[bpe as u8]).varint(palette.len() as i32);
    for &sid in palette {
        buf.varint(sid);
    }
    let entries_per_long = 64 / bpe;
    let long_count = 4096usize.div_ceil(entries_per_long);
    let mut idx = 0usize;
    for _ in 0..long_count {
        let mut word = 0u64;
        for slot in 0..entries_per_long {
            if idx >= 4096 {
                break;
            }
            word |= u64::from(blocks[idx]) << (slot * bpe);
            idx += 1;
        }
        buf.bytes(&word.to_be_bytes());
    }
    buf.bytes(&[0u8]).varint(0);
}

/// Chunk (0, 0): stone for y = -64..=63, vertical water column at (2, 64..=79, 3), air elsewhere.
fn build_water_column_chunk_774(ids: &versions::Ids) -> Packet {
    let mut sec = Writer::new();
    for _ in 0..8 {
        write_single_section_774(&mut sec, STATE_STONE);
    }
    let mut sec8_blocks = [0u8; 4096];
    for ly in 0..16usize {
        sec8_blocks[(ly << 8) | (3 << 4) | 2] = 1; // water at (2, 64 + ly, 3)
    }
    write_indirect_section_774(&mut sec, &[STATE_AIR, STATE_WATER], &sec8_blocks);
    for _ in 9..24 {
        write_single_section_774(&mut sec, STATE_AIR);
    }

    let mut w = Writer::new();
    w.bytes(&0i32.to_be_bytes())
        .bytes(&0i32.to_be_bytes())
        .varint(0)
        .byte_array(&sec.0)
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0);
    w.packet(ids.play_cb_map_chunk)
}

async fn water_world_backend_774() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let _ = water_world_backend_conn(s).await;
            });
        }
    });
    addr
}

async fn water_world_backend_conn(s: TcpStream) -> anyhow::Result<()> {
    let ids = versions::ids(PROTO_774).unwrap();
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

    // Config phase: overworld dimension_type (-64..320).
    let mut reg = Writer::new();
    reg.string("minecraft:dimension_type")
        .varint(1)
        .string("minecraft:overworld")
        .bool(true);
    reg.bytes(&[0x0A]);
    reg.bytes(&[0x03])
        .u16(5)
        .bytes(b"min_y")
        .bytes(&(-64i32).to_be_bytes());
    reg.bytes(&[0x03])
        .u16(6)
        .bytes(b"height")
        .bytes(&384i32.to_be_bytes());
    reg.bytes(&[0x00]);
    c.send(&reg.packet(ids.cfg_cb_registry)).await?;

    loop {
        if c.read().await?.id == ids.cfg_sb_client_info {
            break;
        }
    }
    c.send(&Packet::new(ids.cfg_cb_finish, vec![])).await?;
    loop {
        if c.read().await?.id == ids.cfg_sb_finish_ack {
            break;
        }
    }

    // Play phase: survival login + chunk (0, 0) with water column.
    let mut login = Writer::new();
    login
        .bytes(&1i32.to_be_bytes())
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
    c.send(&login.packet(ids.play_cb_login)).await?;
    c.send(&build_water_column_chunk_774(&ids)).await?;

    loop {
        let p = c.read().await?;
        if p.id == ids.play_sb_chat {
            let msg = p.reader().string(256).unwrap_or_default();
            let mut ack = Writer::new();
            ack.bytes(
                &crate::component::Text::new()
                    .push(format!("ack:{msg}"), "white")
                    .encode(PROTO_774),
            )
            .bytes(&[0]);
            c.send(&ack.packet(ids.play_cb_system_chat)).await?;
        }
    }
}

async fn join_774(addr: std::net::SocketAddr, name: &str) -> Conn {
    let ids = versions::ids(PROTO_774).unwrap();
    let stream = TcpStream::connect(addr).await.unwrap();
    let mut c = Conn::new(stream);
    let mut hs = Writer::new();
    hs.varint(PROTO_774)
        .string("localhost")
        .u16(25565)
        .varint(2);
    c.send(&hs.packet(0x00)).await.unwrap();

    let mut start = Writer::new();
    start.string(name).uuid(&uuid::Uuid::nil());
    c.send(&start.packet(0x00)).await.unwrap();

    expect(&mut c, 0x03).await;
    c.set_compression(64);
    expect(&mut c, 0x02).await;
    c.send(&Packet::new(0x03, vec![])).await.unwrap();
    c.send(&Packet::new(ids.cfg_sb_client_info, vec![1, 2, 3]))
        .await
        .unwrap();

    read_until(&mut c, ids.cfg_cb_finish).await;
    c.send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
        .await
        .unwrap();
    read_until(&mut c, ids.play_cb_login).await;
    read_until(&mut c, ids.play_cb_map_chunk).await;
    c
}

async fn sync_chat(client: &mut Conn, ids: &versions::Ids, tag: &str) {
    let mut chat = Writer::new();
    chat.string(tag);
    client.send(&chat.packet(ids.play_sb_chat)).await.unwrap();
    let ack = read_until(client, ids.play_cb_system_chat).await;
    assert!(contains(&ack.data, &format!("ack:{tag}")));
}

#[tokio::test]
async fn anticheat_e2e_water_chunk_allows_swimming_up_while_air_flags() {
    let lobby = water_world_backend_774().await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            anticheat: AntiCheatConfig {
                enabled: true,
                action: "alert".into(),
                setback: false,
                world_tracking: true,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("lobby", lobby)],
    )
    .await;

    let ids = versions::ids(PROTO_774).unwrap();
    let mut swimmer = join_774(addr, "WaterSwimmer").await;
    let mut flyer = join_774(addr, "AirClimber").await;

    // Wait past the 3-second join grace for both players at once.
    tokio::time::sleep(Duration::from_millis(3200)).await;

    // 1. WaterSwimmer swims straight up inside the water column at (2.5, 64..69.2, 3.5).
    swimmer
        .send(&move_pos_packet_774(&ids, 2.5, 64.0, 3.5, false))
        .await
        .unwrap();
    for i in 1..=20 {
        tokio::time::sleep(Duration::from_millis(55)).await;
        let y = 64.0 + i as f64 * 0.26;
        swimmer
            .send(&move_pos_packet_774(&ids, 2.5, y, 3.5, false))
            .await
            .unwrap();
    }
    sync_chat(&mut swimmer, &ids, "after-swim").await;

    let m_swim = proxy.metrics.render(proxy.as_ref());
    assert!(
        !m_swim.contains(r#"sweep_anticheat_flags_total{check="fly"}"#),
        "swimming up in tracked water must not flag fly: {m_swim}"
    );
    assert!(
        !m_swim.contains(r#"sweep_anticheat_flags_total{check="spider"}"#),
        "swimming up in tracked water must not flag spider: {m_swim}"
    );
    assert!(
        !m_swim.contains(r#"sweep_anticheat_flags_total{check="highjump"}"#),
        "swimming up in tracked water must not flag highjump: {m_swim}"
    );

    // 2. AirClimber performs the exact same upward climb in open air at (10.5, 64..69.2, 10.5) -> must flag!
    flyer
        .send(&move_pos_packet_774(&ids, 10.5, 64.0, 10.5, false))
        .await
        .unwrap();
    for i in 1..=15 {
        tokio::time::sleep(Duration::from_millis(55)).await;
        let y = 64.0 + i as f64 * 0.26;
        flyer
            .send(&move_pos_packet_774(&ids, 10.5, y, 10.5, false))
            .await
            .unwrap();
    }
    sync_chat(&mut flyer, &ids, "after-air").await;

    let m_air = proxy.metrics.render(proxy.as_ref());
    assert!(
        m_air.contains(r#"sweep_anticheat_flags_total{check="fly"}"#)
            || m_air.contains(r#"sweep_anticheat_flags_total{check="spider"}"#),
        "same upward climb in open air must flag fly or spider: {m_air}"
    );
}
