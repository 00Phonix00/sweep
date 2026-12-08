use hmac::{Hmac, Mac};
use sha2::Sha256;
use tokio::net::{TcpListener, TcpStream};

use super::helpers::*;
use crate::anticheat::AntiCheatConfig;
use crate::anticheat::world::{BlockClass, PLAYER_HALF_WIDTH};
use crate::auth;
use crate::codec::Conn;
use crate::protocol::{Packet, Writer};
use crate::versions;

const PROTO_774: i32 = 774; // 1.21.11

// 1.21.11 (774) block state IDs.
const STATE_AIR: i32 = 0;
const STATE_STONE: i32 = 1;
const STATE_WATER: i32 = 86;
const STATE_COBWEB: i32 = 2047;
const STATE_OAK_STAIRS_WATERLOGGED: i32 = 3706;
const STATE_LADDER: i32 = 5519;
const STATE_SLIME: i32 = 12330;
const STATE_BLUE_ICE: i32 = 15073;

fn pack_block_pos(x: i32, y: i32, z: i32) -> i64 {
    (((x as i64) & 0x3FF_FFFF) << 38) | (((z as i64) & 0x3FF_FFFF) << 12) | ((y as i64) & 0xFFF)
}

fn pack_section_pos(sx: i32, sy: i32, sz: i32) -> i64 {
    (((sx as i64) & 0x3F_FFFF) << 42) | (((sz as i64) & 0x3F_FFFF) << 20) | ((sy as i64) & 0xF_FFFF)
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
    // Single-valued biome palette.
    buf.bytes(&[0u8]).varint(0);
}

fn build_test_chunk_774(ids: &versions::Ids, cx: i32, cz: i32) -> Packet {
    let mut sec = Writer::new();
    // Sections 0..7 (y = -64..47): stone.
    for _ in 0..7 {
        write_single_section_774(&mut sec, STATE_STONE);
    }
    // Section 7 (y = 48..63): stone everywhere except slime_block at (8, 63, 9) -> local (8, 15, 9).
    let mut sec7_blocks = [0u8; 4096];
    sec7_blocks[(15 << 8) | (9 << 4) | 8] = 1;
    write_indirect_section_774(&mut sec, &[STATE_STONE, STATE_SLIME], &sec7_blocks);

    // Section 8 (y = 64..79): air + water(2,0,3), waterlogged oak_stairs(4,0,5), ladder(6,1,7).
    let mut sec8_blocks = [0u8; 4096];
    sec8_blocks[(3 << 4) | 2] = 1;
    sec8_blocks[(5 << 4) | 4] = 2;
    sec8_blocks[(1 << 8) | (7 << 4) | 6] = 3;
    write_indirect_section_774(
        &mut sec,
        &[
            STATE_AIR,
            STATE_WATER,
            STATE_OAK_STAIRS_WATERLOGGED,
            STATE_LADDER,
        ],
        &sec8_blocks,
    );

    // Sections 9..24 (y = 80..319): air.
    for _ in 9..24 {
        write_single_section_774(&mut sec, STATE_AIR);
    }

    let mut w = Writer::new();
    w.bytes(&cx.to_be_bytes())
        .bytes(&cz.to_be_bytes())
        .varint(0) // empty heightmaps array (1.21.5+)
        .byte_array(&sec.0)
        .varint(0) // block entities
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0);
    w.packet(ids.play_cb_map_chunk)
}

async fn world_backend_774() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let _ = world_backend_774_conn(s).await;
            });
        }
    });
    addr
}

async fn world_backend_774_conn(s: TcpStream) -> anyhow::Result<()> {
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

    // Config phase: send real minecraft:dimension_type registry entry for overworld (-64..320).
    let mut reg = Writer::new();
    reg.string("minecraft:dimension_type")
        .varint(1)
        .string("minecraft:overworld")
        .bool(true);
    reg.bytes(&[0x0A]); // Compound
    reg.bytes(&[0x03])
        .u16(5)
        .bytes(b"min_y")
        .bytes(&(-64i32).to_be_bytes());
    reg.bytes(&[0x03])
        .u16(6)
        .bytes(b"height")
        .bytes(&384i32.to_be_bytes());
    reg.bytes(&[0x00]); // TAG_End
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

    // Play phase: Login, chunk (0, 0), block_change, multi_block_change, then wait for "unload" chat.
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

    c.send(&build_test_chunk_774(&ids, 0, 0)).await?;

    let mut bc = Writer::new();
    bc.bytes(&pack_block_pos(1, 64, 1).to_be_bytes())
        .varint(STATE_COBWEB);
    c.send(&bc.packet(ids.play_cb_block_change)).await?;

    let mut mbc = Writer::new();
    mbc.bytes(&pack_section_pos(0, 4, 0).to_be_bytes())
        .varint(1)
        .varint((STATE_BLUE_ICE << 12) | ((3 << 8) | (3 << 4)));
    c.send(&mbc.packet(ids.play_cb_multi_block_change)).await?;

    loop {
        let p = c.read().await?;
        if p.id == ids.play_sb_chat {
            let msg = p.reader().string(256).unwrap_or_default();
            if msg == "unload" {
                let mut u = Writer::new();
                u.bytes(&0i32.to_be_bytes()).bytes(&0i32.to_be_bytes());
                c.send(&u.packet(ids.play_cb_unload_chunk)).await?;
            }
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

    // Wait for finish configuration and acknowledge.
    read_until(&mut c, ids.cfg_cb_finish).await;
    c.send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
        .await
        .unwrap();
    c
}

#[tokio::test]
async fn anticheat_world_tracker_tracks_chunks_and_block_updates_end_to_end() {
    let lobby = world_backend_774().await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            anticheat: AntiCheatConfig {
                enabled: true,
                world_tracking: true,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("lobby", lobby)],
    )
    .await;

    let ids = versions::ids(PROTO_774).unwrap();
    let mut client = join_774(addr, "WorldPlayer").await;
    let uuid = auth::offline_uuid("WorldPlayer");

    // Wait until the client has received login, chunk, block_change, and multi_block_change.
    read_until(&mut client, ids.play_cb_login).await;
    read_until(&mut client, ids.play_cb_map_chunk).await;
    read_until(&mut client, ids.play_cb_block_change).await;
    read_until(&mut client, ids.play_cb_multi_block_change).await;

    let (stone, water, stairs, ladder, slime, cobweb, ice, air, unloaded, solid_below, env_water) =
        proxy
            .inspect_ac_world(uuid, |w| {
                (
                    w.class_at(0, 63, 0),
                    w.class_at(2, 64, 3),
                    w.class_at(4, 64, 5),
                    w.class_at(6, 65, 7),
                    w.class_at(8, 63, 9),
                    w.class_at(1, 64, 1),
                    w.class_at(3, 64, 3),
                    w.class_at(10, 80, 10),
                    w.class_at(16, 64, 0),
                    w.solid_below(8.5, 64.0, 9.5, PLAYER_HALF_WIDTH),
                    w.touching_player(4.5, 64.0, 5.5),
                )
            })
            .await
            .expect("player session must respond");

    assert_eq!(stone, Some(BlockClass::SOLID));
    assert_eq!(water, Some(BlockClass::WATER));
    assert_eq!(stairs, Some(BlockClass::WATER | BlockClass::SHORT));
    assert_eq!(ladder, Some(BlockClass::CLIMBABLE));
    assert_eq!(slime, Some(BlockClass::SLIME));
    assert_eq!(cobweb, Some(BlockClass::COBWEB));
    assert_eq!(ice, Some(BlockClass::ICE));
    assert_eq!(air, Some(BlockClass::AIR));
    assert_eq!(unloaded, None);
    assert_eq!(solid_below, Some(true));
    assert!(env_water.water && env_water.short && !env_water.unknown);

    // Ask backend to unload chunk (0, 0), wait for unload packet, and verify class_at is None.
    let mut chat = Writer::new();
    chat.string("unload");
    client.send(&chat.packet(ids.play_sb_chat)).await.unwrap();
    read_until(&mut client, ids.play_cb_unload_chunk).await;

    let after_unload = proxy
        .inspect_ac_world(uuid, |w| (w.chunk_count(), w.class_at(0, 63, 0)))
        .await
        .expect("player session must respond");
    assert_eq!(after_unload, (0, None));
}

#[tokio::test]
async fn anticheat_world_tracking_disabled_does_not_store_chunks() {
    let lobby = world_backend_774().await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            anticheat: AntiCheatConfig {
                enabled: true,
                world_tracking: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("lobby", lobby)],
    )
    .await;

    let ids = versions::ids(PROTO_774).unwrap();
    let mut client = join_774(addr, "NoTrackPlayer").await;
    let uuid = auth::offline_uuid("NoTrackPlayer");

    read_until(&mut client, ids.play_cb_map_chunk).await;
    read_until(&mut client, ids.play_cb_multi_block_change).await;

    let res = proxy
        .inspect_ac_world(uuid, |w| (w.chunk_count(), w.class_at(0, 63, 0)))
        .await
        .expect("player session must respond");
    assert_eq!(res, (0, None));
}
