use std::time::{Duration, Instant};

use hmac::{Hmac, Mac};
use sha2::Sha256;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use super::helpers::*;
use crate::anticheat::hardness::{self, ToolCategory};
use crate::anticheat::interact::{
    PlayerActionPacket, UseItemOnPacket, min_break_ticks, parse_sb_player_action,
    parse_sb_use_item_on,
};
use crate::anticheat::world::{RaycastHit, World};
use crate::anticheat::{
    ALERT_ONLY_CHECKS, AntiCheatConfig, AntiCheatState, AttributeKind, MoveEnv, MovePacket,
    effect_id, parse_cb_update_attributes,
};
use crate::codec::Conn;
use crate::protocol::{Packet, Writer};
use crate::versions::{self, p};

const PROTO_774: i32 = 774; // 1.21.11
const STATE_AIR_774: i32 = 0;
const STATE_STONE_774: i32 = 1;
const STATE_DIRT_774: i32 = 10;
const STATE_BEDROCK_774: i32 = 85;
const STATE_GLASS_774: i32 = 562;
const STATE_OBSIDIAN_774: i32 = 3168;
const STATE_GLASS_PANE_774: i32 = 8099;
const STATE_BAMBOO_774: i32 = 15077;

fn enabled_cfg() -> AntiCheatConfig {
    AntiCheatConfig {
        enabled: true,
        action: "alert".into(),
        ..Default::default()
    }
}

fn pack_pos(x: i32, y: i32, z: i32) -> i64 {
    (((x as i64) & 0x3FF_FFFF) << 38) | (((z as i64) & 0x3FF_FFFF) << 12) | ((y as i64) & 0xFFF)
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

/// Builds a 1.21.11 chunk `(cx, cz)` where y = -64..=63 is stone, section 8 (`y = 64..=79`)
/// uses `palette` + `sec8_blocks`, and higher sections are air.
fn build_chunk_data_774(cx: i32, cz: i32, palette: &[i32], sec8_blocks: &[u8; 4096]) -> Vec<u8> {
    let mut sec = Writer::new();
    for _ in 0..8 {
        write_single_section_774(&mut sec, STATE_STONE_774);
    }
    write_indirect_section_774(&mut sec, palette, sec8_blocks);
    for _ in 9..24 {
        write_single_section_774(&mut sec, STATE_AIR_774);
    }
    let mut w = Writer::new();
    w.bytes(&cx.to_be_bytes())
        .bytes(&cz.to_be_bytes())
        .varint(0)
        .byte_array(&sec.0)
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0);
    w.0
}

fn set_local(blocks: &mut [u8; 4096], lx: usize, ly: usize, lz: usize, palette_idx: u8) {
    blocks[(ly << 8) | (lz << 4) | lx] = palette_idx;
}

fn world_with_blocks_774(entries: &[(usize, usize, usize, i32)]) -> World {
    let mut palette = vec![STATE_AIR_774];
    let mut blocks = [0u8; 4096];
    for &(lx, ly, lz, sid) in entries {
        let idx = if let Some(pos) = palette.iter().position(|&s| s == sid) {
            pos as u8
        } else {
            let pos = palette.len() as u8;
            palette.push(sid);
            pos
        };
        set_local(&mut blocks, lx, ly, lz, idx);
    }
    let mut world = World::new(PROTO_774);
    world.on_login(None, Some(8));
    world.on_chunk_data(&build_chunk_data_774(0, 0, &palette, &blocks));
    world
}

fn ready_state(base: Instant, pos: (f64, f64, f64), rot: (f32, f32)) -> (AntiCheatState, Instant) {
    let mut ac = AntiCheatState::new(base);
    ac.on_login(42, 0, base);
    let t = base + Duration::from_secs(5); // past 3 s join grace
    let cfg = enabled_cfg();
    let mv = MovePacket {
        pos: Some(pos),
        rot: Some(rot),
        on_ground: true,
    };
    ac.on_move_rotation(mv.rot);
    let _ = ac.check_move(&cfg, mv, &MoveEnv::unknown(), t);
    (ac, t)
}

fn dig_act(status: i32, x: i32, y: i32, z: i32, face: i8) -> PlayerActionPacket {
    PlayerActionPacket {
        status,
        x,
        y,
        z,
        face,
    }
}

#[allow(clippy::too_many_arguments)]
fn use_on(
    hand: i32,
    x: i32,
    y: i32,
    z: i32,
    face: i32,
    cx: f32,
    cy: f32,
    cz: f32,
) -> UseItemOnPacket {
    UseItemOnPacket {
        hand,
        x,
        y,
        z,
        face,
        cursor_x: cx,
        cursor_y: cy,
        cursor_z: cz,
        inside_block: false,
    }
}

#[test]
fn hardness_generator_spot_checks() {
    for proto in 764..=777 {
        assert!(
            hardness::table_for_protocol(proto).is_some(),
            "expected hardness table for protocol {proto}"
        );
    }
    assert!(hardness::table_for_protocol(778).is_none());

    // 1.21.11 (774) spot checks.
    let t774 = hardness::table_for_protocol(774).unwrap();
    let stone = t774.lookup(STATE_STONE_774 as u32);
    assert_eq!(stone.hardness(), 1.5);
    assert_eq!(stone.tool, ToolCategory::ToolGold);

    let obsidian = t774.lookup(STATE_OBSIDIAN_774 as u32);
    assert_eq!(obsidian.hardness(), 50.0);
    assert_eq!(obsidian.tool, ToolCategory::ToolNetherite);

    let dirt = t774.lookup(STATE_DIRT_774 as u32);
    assert_eq!(dirt.hardness(), 0.5);
    assert_eq!(dirt.tool, ToolCategory::ToolGold);

    let glass = t774.lookup(STATE_GLASS_774 as u32);
    assert_eq!(glass.hardness(), 0.3);
    assert_eq!(glass.tool, ToolCategory::None);

    let bedrock = t774.lookup(STATE_BEDROCK_774 as u32);
    assert_eq!(bedrock.hardness(), -1.0);
    assert!(bedrock.is_unbreakable());
    assert!(!bedrock.is_instant());

    let air = t774.lookup(STATE_AIR_774 as u32);
    assert_eq!(air.hardness(), 0.0);
    assert!(air.is_instant());

    let bamboo = t774.lookup(STATE_BAMBOO_774 as u32);
    assert_eq!(bamboo.tool, ToolCategory::SwordInstant);
    assert!(bamboo.is_instant());

    assert!(t774.lookup(999_999).is_unknown());

    // 1.20.2 (764) and 26.1 (775) cross-version spot checks.
    let t764 = hardness::table_for_protocol(764).unwrap();
    assert_eq!(t764.lookup(1).hardness(), 1.5); // stone
    assert_eq!(t764.lookup(10).hardness(), 0.5); // dirt
    assert_eq!(t764.lookup(79).hardness(), -1.0); // bedrock
    assert_eq!(t764.lookup(519).hardness(), 0.3); // glass
    assert_eq!(t764.lookup(2354).hardness(), 50.0); // obsidian
    assert!(t764.lookup(12945).is_instant()); // bamboo

    let t775 = hardness::table_for_protocol(775).unwrap();
    assert_eq!(t775.lookup(1).hardness(), 1.5); // stone
    assert_eq!(t775.lookup(85).hardness(), -1.0); // bedrock
    assert_eq!(t775.lookup(3369).hardness(), 50.0); // obsidian

    // 26.2 (776) and 26.3 (777) jar-extracted spot checks.
    let t776 = hardness::table_for_protocol(776).unwrap();
    assert_eq!(t776.lookup(1).hardness(), 1.5); // stone
    assert_eq!(t776.lookup(10).hardness(), 0.5); // dirt
    assert_eq!(t776.lookup(85).hardness(), -1.0); // bedrock
    assert_eq!(t776.lookup(3369).hardness(), 50.0); // obsidian
    assert_eq!(t776.lookup(30416).hardness(), 3.0); // deepslate
    assert!(t776.lookup(15279).is_instant()); // bamboo
    assert_eq!(t776.lookup(24688).hardness(), 1.5); // potent_sulfur
    assert_eq!(t776.lookup(25926).hardness(), 1.5); // cinnabar

    let t777 = hardness::table_for_protocol(777).unwrap();
    assert_eq!(t777.lookup(1).hardness(), 1.5); // stone
    assert_eq!(t777.lookup(10).hardness(), 0.5); // dirt
    assert_eq!(t777.lookup(88).hardness(), -1.0); // bedrock
    assert_eq!(t777.lookup(4925).hardness(), 50.0); // obsidian
    assert_eq!(t777.lookup(33773).hardness(), 3.0); // deepslate
    assert!(t777.lookup(18636).is_instant()); // bamboo
    assert_eq!(t777.lookup(27).hardness(), 2.0); // poplar_planks
    assert_eq!(t777.lookup(2425).hardness(), 0.8); // white_wool_stairs
    assert_eq!(t777.lookup(2425).tool, ToolCategory::Shears5);
    assert_eq!(t777.lookup(519).hardness(), 0.2); // red_poplar_leaves
    assert_eq!(t777.lookup(519).tool, ToolCategory::Shears15);
    assert!(t777.lookup(2367).is_instant()); // red_shrub
    assert!(t777.lookup(11227).is_instant()); // shelf_mushroom

    // Min break ticks sanity: obsidian (Netherite Eff V + Haste II = 49.0 speed -> ceil(1500/49) = 31).
    assert_eq!(min_break_ticks(obsidian, 0, 1.0, 0.0), Some(31));
    assert_eq!(min_break_ticks(glass, 0, 1.0, 0.0), Some(7));
    assert_eq!(min_break_ticks(bedrock, 0, 1.0, 0.0), None);
    assert_eq!(min_break_ticks(air, 0, 1.0, 0.0), Some(0));
}

#[test]
fn interact_parsers_and_attributes_handle_valid_and_malformed() {
    // Valid negative coordinates in player_action.
    let mut w = Writer::new();
    w.varint(0)
        .bytes(&pack_pos(-12, -5, 34).to_be_bytes())
        .bytes(&[2u8])
        .varint(7);
    assert_eq!(
        parse_sb_player_action(&w.0),
        Some(PlayerActionPacket {
            status: 0,
            x: -12,
            y: -5,
            z: 34,
            face: 2,
        })
    );
    assert_eq!(parse_sb_player_action(&[]), None);
    assert_eq!(parse_sb_player_action(&[0, 1, 2]), None);

    // Valid use_item_on and malformed/NaN inputs.
    let mut w = Writer::new();
    w.varint(0)
        .bytes(&pack_pos(5, 64, -3).to_be_bytes())
        .varint(1)
        .bytes(&0.5f32.to_be_bytes())
        .bytes(&1.0f32.to_be_bytes())
        .bytes(&0.25f32.to_be_bytes())
        .bool(false)
        .varint(1);
    let parsed = parse_sb_use_item_on(&w.0).unwrap();
    assert_eq!(
        (parsed.hand, parsed.x, parsed.y, parsed.z, parsed.face),
        (0, 5, 64, -3, 1)
    );
    assert!((parsed.cursor_x - 0.5).abs() < 1e-6);
    assert!((parsed.cursor_z - 0.25).abs() < 1e-6);
    assert!(!parsed.inside_block);

    let mut w_nan = Writer::new();
    w_nan
        .varint(0)
        .bytes(&pack_pos(5, 64, 5).to_be_bytes())
        .varint(1)
        .bytes(&f32::NAN.to_be_bytes())
        .bytes(&0.5f32.to_be_bytes())
        .bytes(&0.5f32.to_be_bytes())
        .bool(false);
    assert_eq!(parse_sb_use_item_on(&w_nan.0), None);
    assert_eq!(parse_sb_use_item_on(&[0, 1, 2, 3]), None);

    // Attribute IDs for block_interaction_range across 766, 774, and 776/777.
    for (proto, attr_id) in [(p::V1_20_5, 6), (774, 6), (p::V26_2, 8), (p::V26_3, 8)] {
        let mut wa = Writer::new();
        wa.varint(42)
            .varint(1)
            .varint(attr_id)
            .bytes(&7.5f64.to_be_bytes())
            .varint(0);
        let (eid, attrs) = parse_cb_update_attributes(&wa.0, proto).unwrap();
        assert_eq!(eid, 42);
        assert_eq!(attrs, vec![(AttributeKind::BlockInteractionRange, 7.5)]);
    }
}

#[test]
fn fastbreak_legit_passes_cheat_and_unbreakable_and_no_start_flag() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let world = world_with_blocks_774(&[
        (4, 1, 5, STATE_OBSIDIAN_774),
        (5, 1, 5, STATE_GLASS_774),
        (6, 1, 5, STATE_BEDROCK_774),
        (7, 1, 5, STATE_BAMBOO_774),
        (8, 1, 5, STATE_STONE_774),
    ]);

    // 1. Legit obsidian breaks (1600 ms >= 31 ticks * 50ms) and glass breaks (400 ms) pass.
    let (mut ac, mut t) = ready_state(base, (5.5, 64.0, 3.5), (0.0, 0.0));
    for _ in 0..5 {
        assert!(
            ac.check_player_action(&cfg, dig_act(0, 4, 65, 5, 2), Some(&world), 40, t)
                .is_none()
        );
        t += Duration::from_millis(1600);
        assert!(
            ac.check_player_action(&cfg, dig_act(2, 4, 65, 5, 2), Some(&world), 40, t)
                .is_none()
        );
        t += Duration::from_millis(200);
    }
    for _ in 0..5 {
        assert!(
            ac.check_player_action(&cfg, dig_act(0, 5, 65, 5, 2), Some(&world), 40, t)
                .is_none()
        );
        t += Duration::from_millis(400);
        assert!(
            ac.check_player_action(&cfg, dig_act(2, 5, 65, 5, 2), Some(&world), 40, t)
                .is_none()
        );
        t += Duration::from_millis(200);
    }

    // 2. Instant-break (bamboo) and creative mode are exempt.
    for _ in 0..5 {
        assert!(
            ac.check_player_action(&cfg, dig_act(0, 7, 65, 5, 2), Some(&world), 0, t)
                .is_none()
        );
        t += Duration::from_millis(5);
        assert!(
            ac.check_player_action(&cfg, dig_act(2, 7, 65, 5, 2), Some(&world), 0, t)
                .is_none()
        );
        t += Duration::from_millis(100);
    }
    ac.on_gamemode(1, t);
    for _ in 0..5 {
        assert!(
            ac.check_player_action(&cfg, dig_act(0, 4, 65, 5, 2), Some(&world), 0, t)
                .is_none()
        );
        t += Duration::from_millis(10);
        assert!(
            ac.check_player_action(&cfg, dig_act(2, 4, 65, 5, 2), Some(&world), 0, t)
                .is_none()
        );
        t += Duration::from_millis(100);
    }

    // 3. FastBreak on obsidian (100 ms per break) flags on the 3rd within 30 s.
    let (mut ac, mut t) = ready_state(base, (4.5, 64.0, 3.5), (0.0, 0.0));
    let mut flagged_at = None;
    for i in 1..=4 {
        assert!(
            ac.check_player_action(&cfg, dig_act(0, 4, 65, 5, 2), Some(&world), 20, t)
                .is_none()
        );
        t += Duration::from_millis(100);
        if let Some((v, drop)) =
            ac.check_player_action(&cfg, dig_act(2, 4, 65, 5, 2), Some(&world), 20, t)
        {
            assert_eq!(v.check, "fastbreak");
            assert!(!drop);
            flagged_at = Some(i);
            break;
        }
        t += Duration::from_millis(200);
    }
    assert_eq!(
        flagged_at,
        Some(3),
        "fastbreak must flag on 3rd fast obsidian break"
    );

    // 4. High Haste (Haste XX) exempts fast obsidian break (no false positive on OP servers).
    let (mut ac_op, mut t) = ready_state(base, (4.5, 64.0, 3.5), (0.0, 0.0));
    ac_op.on_entity_effect(effect_id::HASTE, 19, 1000, t); // Haste 20 -> 5x speed
    for _ in 0..5 {
        assert!(
            ac_op
                .check_player_action(&cfg, dig_act(0, 4, 65, 5, 2), Some(&world), 20, t)
                .is_none()
        );
        t += Duration::from_millis(700);
        assert!(
            ac_op
                .check_player_action(&cfg, dig_act(2, 4, 65, 5, 2), Some(&world), 20, t)
                .is_none()
        );
        t += Duration::from_millis(200);
    }

    // 5. Bedrock (unbreakable) finish_digging flags after buffer 3.
    let (mut ac_bed, mut t) = ready_state(base, (6.5, 64.0, 3.5), (0.0, 0.0));
    let mut bed_flag = None;
    for i in 1..=4 {
        let _ = ac_bed.check_player_action(&cfg, dig_act(0, 6, 65, 5, 2), Some(&world), 20, t);
        t += Duration::from_secs(2);
        if let Some((v, _)) =
            ac_bed.check_player_action(&cfg, dig_act(2, 6, 65, 5, 2), Some(&world), 20, t)
        {
            assert_eq!(v.check, "fastbreak");
            bed_flag = Some(i);
            break;
        }
        t += Duration::from_millis(200);
    }
    assert_eq!(bed_flag, Some(3));

    // 6. Finish digging without a start for a non-instant block (stone) flags after buffer 3.
    let (mut ac_ns, mut t) = ready_state(base, (8.5, 64.0, 3.5), (0.0, 0.0));
    let mut ns_flag = None;
    for i in 1..=4 {
        if let Some((v, _)) =
            ac_ns.check_player_action(&cfg, dig_act(2, 8, 65, 5, 2), Some(&world), 20, t)
        {
            assert_eq!(v.check, "fastbreak");
            ns_flag = Some(i);
            break;
        }
        t += Duration::from_millis(200);
    }
    assert_eq!(ns_flag, Some(3));
}

#[test]
fn nuker_legit_passes_burst_and_far_break_flag() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let world = world_with_blocks_774(&[
        (3, 1, 5, STATE_BAMBOO_774),
        (4, 1, 5, STATE_BAMBOO_774),
        (5, 1, 5, STATE_BAMBOO_774),
        (6, 1, 5, STATE_BAMBOO_774),
        (2, 1, 5, STATE_STONE_774),
        (7, 1, 5, STATE_STONE_774),
        (8, 1, 5, STATE_STONE_774),
        (9, 1, 5, STATE_STONE_774),
    ]);

    // 1. Legit: 1 instant break every 60 ms never flags nuker.
    let (mut ac, mut t) = ready_state(base, (4.5, 64.0, 3.5), (0.0, 0.0));
    for i in 0..10 {
        let bx = 3 + (i % 3);
        assert!(
            ac.check_player_action(&cfg, dig_act(0, bx, 65, 5, 2), Some(&world), 20, t)
                .is_none()
        );
        t += Duration::from_millis(60);
    }

    // 1b. Legit: tapping 4 stone blocks without Haste II is not instant-break and never flags nuker.
    let (mut ac_stone, mut t) = ready_state(base, (5.5, 64.0, 3.5), (0.0, 0.0));
    for bx in [2, 7, 8, 9] {
        assert!(
            ac_stone
                .check_player_action(&cfg, dig_act(0, bx, 65, 5, 2), Some(&world), 20, t)
                .is_none()
        );
        t += Duration::from_millis(5);
    }

    // 2a. Single 3-block burst in 20 ms (e.g. 100 ms TCP coalescing stall) is buffered; a 2nd burst
    //     within 10 s flags nuker.
    let (mut ac_buf, mut t) = ready_state(base, (4.5, 64.0, 3.5), (0.0, 0.0));
    for bx in 3..=5 {
        assert!(
            ac_buf
                .check_player_action(&cfg, dig_act(0, bx, 65, 5, 2), Some(&world), 20, t)
                .is_none()
        );
        t += Duration::from_millis(10);
    }
    t += Duration::from_millis(200);
    assert!(
        ac_buf
            .check_player_action(&cfg, dig_act(0, 3, 65, 5, 2), Some(&world), 20, t)
            .is_none()
    );
    t += Duration::from_millis(10);
    assert!(
        ac_buf
            .check_player_action(&cfg, dig_act(0, 4, 65, 5, 2), Some(&world), 20, t)
            .is_none()
    );
    t += Duration::from_millis(10);
    let (v, drop) = ac_buf
        .check_player_action(&cfg, dig_act(0, 5, 65, 5, 2), Some(&world), 20, t)
        .expect("2nd 3-block burst within 10s must flag nuker");
    assert_eq!(v.check, "nuker");
    assert!(!drop);

    // 2b. Single-tick burst of 4 different instant-break blocks within 50 ms flags nuker immediately.
    let (mut ac_burst, mut t) = ready_state(base, (4.5, 64.0, 3.5), (0.0, 0.0));
    for bx in 3..=5 {
        assert!(
            ac_burst
                .check_player_action(&cfg, dig_act(0, bx, 65, 5, 2), Some(&world), 20, t)
                .is_none()
        );
        t += Duration::from_millis(10);
    }
    let (v, drop) = ac_burst
        .check_player_action(&cfg, dig_act(0, 6, 65, 5, 2), Some(&world), 20, t)
        .expect("4 distinct instant breaks in 30ms must flag nuker immediately");
    assert_eq!(v.check, "nuker");
    assert!(!drop);

    // 3. Same position repeated 3 times in 50 ms does NOT count as 3 distinct positions.
    let (mut ac_same, mut t) = ready_state(base, (4.5, 64.0, 3.5), (0.0, 0.0));
    for _ in 0..4 {
        assert!(
            ac_same
                .check_player_action(&cfg, dig_act(0, 3, 65, 5, 2), Some(&world), 20, t)
                .is_none()
        );
        t += Duration::from_millis(5);
    }

    // 4. Breaking a block > 6 blocks from eye (finish_digging at x=14 -> dist ~9) flags nuker.
    let (mut ac_far, t) = ready_state(base, (4.5, 64.0, 3.5), (0.0, 0.0));
    let (v, _) = ac_far
        .check_player_action(&cfg, dig_act(2, 14, 65, 3, 4), Some(&world), 20, t)
        .expect("finish_digging 9 blocks away must flag nuker");
    assert_eq!(v.check, "nuker");
}

#[test]
fn block_reach_respects_gamemode_attributes_and_drop_policy() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let (mut ac, t) = ready_state(base, (0.5, 64.0, 0.5), (0.0, 0.0));

    // Survival default limit = 4.5 + 0.5 = 5.0.
    // Block at (5, 65, 0) has min_x = 5.0 -> distance from eye (0.5, 65.62, 0.5) is 4.5 -> PASS.
    assert!(
        ac.check_player_action(&cfg, dig_act(0, 5, 65, 0, 4), None, 20, t)
            .is_none()
    );
    assert!(
        ac.check_use_item_on(&cfg, use_on(0, 5, 65, 0, 4, 0.0, 0.5, 0.5), None, t)
            .is_none()
    );

    // Block at (6, 65, 0): distance = 5.5 > 5.0 -> dig start flags AND drops!
    let (v, drop) = ac
        .check_player_action(&cfg, dig_act(0, 6, 65, 0, 4), None, 20, t)
        .expect("5.5b survival dig start must flag block_reach");
    assert_eq!(v.check, "block_reach");
    assert!(drop, "dig start block_reach must drop packet");

    // use_item_on at 6.5 blocks -> flags WITHOUT dropping (<= 8.0).
    let (v, drop) = ac
        .check_use_item_on(&cfg, use_on(0, 7, 65, 0, 4, 0.0, 0.5, 0.5), None, t)
        .expect("6.5b use_item_on must flag block_reach");
    assert_eq!(v.check, "block_reach");
    assert!(!drop, "use_item_on <= 8 blocks must not drop");

    // use_item_on at 9.5 blocks -> flags AND drops (> 8.0).
    let (v, drop) = ac
        .check_use_item_on(&cfg, use_on(0, 10, 65, 0, 4, 0.0, 0.5, 0.5), None, t)
        .expect("9.5b use_item_on must flag block_reach");
    assert_eq!(v.check, "block_reach");
    assert!(drop, "use_item_on > 8 blocks must drop");

    // Creative mode raises default reach to 5.0 + 0.5 = 5.5 -> 5.5 passes, 6.5 flags.
    ac.on_gamemode(1, t);
    assert!(
        ac.check_player_action(&cfg, dig_act(0, 6, 65, 0, 4), None, 20, t)
            .is_none()
    );
    assert!(
        ac.check_player_action(&cfg, dig_act(0, 7, 65, 0, 4), None, 20, t)
            .is_some()
    );

    // 1.20.5+ block_interaction_range attribute = 7.0 -> limit = 7.5 -> 7.5 passes, 8.5 flags.
    ac.on_gamemode(0, t);
    let t2 = t + Duration::from_secs(3);
    ac.on_update_attributes(&[(AttributeKind::BlockInteractionRange, 7.0)]);
    assert!(
        ac.check_player_action(&cfg, dig_act(0, 8, 65, 0, 4), None, 20, t2)
            .is_none()
    );
    let (v, drop) = ac
        .check_player_action(&cfg, dig_act(0, 9, 65, 0, 4), None, 20, t2)
        .expect("8.5b exceeds attribute 7.0 + 0.5");
    assert_eq!(v.check, "block_reach");
    assert!(drop);
}

#[test]
fn wallinteract_raycast_allows_visible_partial_unknown_and_flags_solid_wall() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    // Player at (2.5, 64.0, 2.5) (eye at y=65.62 and 65.27):
    // - Solid stone wall at x=4, y=64..=66, z=1..=3.
    // - Target block behind solid wall at (5, 65, 2).
    // - Partial glass pane at (2, 65, 4) with target behind it at (2, 65, 5).
    // - Corner-peek setup: solid block at (2, 65, 0) does NOT block face 3 (+Z) of (3, 65, 0) from (2.5, 65.62, 2.5).
    let mut blocks = vec![
        (5, 1, 2, STATE_STONE_774),      // target behind wall
        (2, 1, 4, STATE_GLASS_PANE_774), // partial (SHORT) pane
        (2, 1, 5, STATE_STONE_774),      // target behind pane
        (2, 1, 0, STATE_STONE_774),      // corner neighbor
        (3, 1, 0, STATE_STONE_774),      // corner-visible target
    ];
    for ly in 0..=2 {
        for lz in 1..=3 {
            blocks.push((4, ly, lz, STATE_STONE_774));
        }
    }
    let world = world_with_blocks_774(&blocks);

    // Direct raycast unit checks.
    assert_eq!(
        world.raycast_solid_full((2.5, 65.62, 2.5), (5.5, 65.5, 2.5), (5, 65, 2)),
        RaycastHit::Blocked(4, 65, 2)
    );
    assert_eq!(
        world.raycast_solid_full((2.5, 65.62, 2.5), (2.5, 65.5, 5.5), (2, 65, 5)),
        RaycastHit::Clear
    );
    assert_eq!(
        world.raycast_solid_full((2.5, 65.62, 2.5), (-2.5, 65.5, 2.5), (-3, 65, 2)),
        RaycastHit::Unknown
    );

    let (mut ac, mut t) = ready_state(base, (2.5, 64.0, 2.5), (-90.0, 0.0));

    // 1. Legit: digging/interacting through partial glass pane passes.
    for _ in 0..5 {
        assert!(
            ac.check_player_action(&cfg, dig_act(0, 2, 65, 5, 2), Some(&world), 20, t)
                .is_none()
        );
        assert!(
            ac.check_use_item_on(&cfg, use_on(0, 2, 65, 5, 2, 0.5, 0.5, 0.0), Some(&world), t)
                .is_none()
        );
        t += Duration::from_millis(200);
    }

    // 2. Legit: corner-visible block (3, 65, 0) passes.
    for _ in 0..5 {
        assert!(
            ac.check_player_action(&cfg, dig_act(0, 3, 65, 0, 3), Some(&world), 20, t)
                .is_none()
        );
        t += Duration::from_millis(200);
    }

    // 3. Unknown chunk (-2, 65, 2) skips cleanly without flagging.
    for _ in 0..5 {
        assert!(
            ac.check_player_action(&cfg, dig_act(0, -2, 65, 2, 5), Some(&world), 20, t)
                .is_none()
        );
        t += Duration::from_millis(200);
    }

    // 4. Cheat: digging behind full solid stone wall 3 times within 10 s flags wallinteract.
    let mut flagged_at = None;
    for i in 1..=4 {
        if let Some((v, drop)) =
            ac.check_player_action(&cfg, dig_act(0, 5, 65, 2, 4), Some(&world), 20, t)
        {
            assert_eq!(v.check, "wallinteract");
            assert!(!drop);
            flagged_at = Some(i);
            break;
        }
        t += Duration::from_millis(300);
    }
    assert_eq!(flagged_at, Some(3));

    // 5. Cheat: use_item_on behind full solid stone wall 3 times within 10 s flags wallinteract.
    let mut place_flag = None;
    for i in 1..=4 {
        if let Some((v, drop)) =
            ac.check_use_item_on(&cfg, use_on(0, 5, 65, 2, 4, 0.0, 0.5, 0.5), Some(&world), t)
        {
            assert_eq!(v.check, "wallinteract");
            assert!(!drop);
            place_flag = Some(i);
            break;
        }
        t += Duration::from_millis(300);
    }
    assert_eq!(place_flag, Some(3));
}

#[test]
fn fastplace_legit_and_offhand_dedup_pass_sustained_cheat_flags() {
    let cfg = enabled_cfg();
    let base = Instant::now();

    // 1. Legit: 8 placements/sec for 4 seconds passes.
    let (mut ac, mut t) = ready_state(base, (0.5, 64.0, 0.5), (0.0, 30.0));
    for _ in 0..32 {
        assert!(
            ac.check_use_item_on(&cfg, use_on(0, 0, 64, 2, 2, 0.4, 0.6, 0.0), None, t)
                .is_none()
        );
        t += Duration::from_millis(125);
    }

    // 2. Legit: 6 main-hand + 6 off-hand fallback pairs/sec (12 raw packets/sec) deduplicates and passes.
    let (mut ac_off, mut t) = ready_state(base, (0.5, 64.0, 0.5), (0.0, 30.0));
    for _ in 0..24 {
        assert!(
            ac_off
                .check_use_item_on(&cfg, use_on(0, 0, 64, 2, 2, 0.4, 0.6, 0.0), None, t)
                .is_none()
        );
        assert!(
            ac_off
                .check_use_item_on(
                    &cfg,
                    use_on(1, 0, 64, 2, 2, 0.4, 0.6, 0.0),
                    None,
                    t + Duration::from_millis(2)
                )
                .is_none()
        );
        t += Duration::from_millis(160);
    }

    // 3. Legit fast butterfly clicking (14 placements/sec for 3 seconds) passes.
    let (mut ac_bf, mut t) = ready_state(base, (0.5, 64.0, 0.5), (0.0, 30.0));
    for _ in 0..42 {
        assert!(
            ac_bf
                .check_use_item_on(&cfg, use_on(0, 0, 64, 2, 2, 0.4, 0.6, 0.0), None, t)
                .is_none()
        );
        t += Duration::from_millis(72);
    }

    // 3b. Brief 1-second burst at 20/sec does NOT flag.
    let (mut ac_burst, mut t) = ready_state(base, (0.5, 64.0, 0.5), (0.0, 30.0));
    for _ in 0..20 {
        assert!(
            ac_burst
                .check_use_item_on(&cfg, use_on(0, 0, 64, 2, 2, 0.4, 0.6, 0.0), None, t)
                .is_none()
        );
        t += Duration::from_millis(50);
    }

    // 4. Cheat: 20 placements/sec (0-tick fastplace) sustained for 3 seconds flags fastplace (never drops).
    let (mut ac_cheat, mut t) = ready_state(base, (0.5, 64.0, 0.5), (0.0, 30.0));
    let mut flagged = false;
    for _ in 0..65 {
        if let Some((v, drop)) =
            ac_cheat.check_use_item_on(&cfg, use_on(0, 0, 64, 2, 2, 0.43, 0.61, 0.0), None, t)
        {
            assert_eq!(v.check, "fastplace");
            assert!(!drop);
            flagged = true;
            break;
        }
        t += Duration::from_millis(48);
    }
    assert!(
        flagged,
        "sustained 20/s use_item_on for >2s must flag fastplace"
    );
}

#[test]
fn scaffold_is_alert_only_legit_passes_and_all_three_heuristics_flag() {
    let mut cfg = enabled_cfg();
    cfg.action = "kick".into();
    cfg.vl_kick = 1;
    assert!(ALERT_ONLY_CHECKS.contains(&"scaffold"));
    assert_eq!(cfg.check_punish_vl("scaffold"), u32::MAX);

    let base = Instant::now();

    // 1. Legit bridging (varying non-rounded cursors, looking down toward block, crouching at 0.13 b/tick) passes.
    let (mut ac_legit, mut t) = ready_state(base, (0.5, 64.0, 0.5), (0.0, 76.0));
    ac_legit.on_sneak(true);
    let mut z_legit = 0.5;
    for i in 0..15 {
        for _ in 0..7 {
            t += Duration::from_millis(50);
            z_legit += 0.13;
            let mv = MovePacket {
                pos: Some((0.5, 64.0, z_legit)),
                rot: Some((0.0, 76.0)),
                on_ground: true,
            };
            ac_legit.on_move_rotation(mv.rot);
            assert!(
                ac_legit
                    .check_move(&cfg, mv, &MoveEnv::unknown(), t)
                    .is_none()
            );
        }
        let bz = z_legit.floor() as i32;
        let cx = 0.317 + (i as f32 * 0.037) % 0.4;
        let cy = 0.413 + (i as f32 * 0.053) % 0.3;
        let res = ac_legit.check_use_item_on(&cfg, use_on(0, 0, 63, bz, 3, cx, cy, 1.0), None, t);
        assert!(
            res.is_none(),
            "legit bridge at step {i} must not flag: {res:?}"
        );
    }

    // 2. Legit godbridge (walking backward along +Z while facing -Z yaw=180, ~0.28 b/tick, placing every ~200 ms, varied cursor) passes.
    let (mut ac_gb, mut t) = ready_state(base, (0.5, 64.0, 0.5), (180.0, 78.0));
    for step in 1..=60 {
        t += Duration::from_millis(50);
        let z = 0.5 + f64::from(step) * 0.28;
        let mv = MovePacket {
            pos: Some((0.5, 64.0, z)),
            rot: Some((180.0, 78.0)),
            on_ground: true,
        };
        ac_gb.on_move_rotation(mv.rot);
        let _ = ac_gb.check_move(&cfg, mv, &MoveEnv::unknown(), t);
        if step % 4 == 0 {
            let bz = z.floor() as i32;
            let cx = 0.213 + ((step as f32 * 0.071) % 0.5);
            let cy = 0.517 + ((step as f32 * 0.043) % 0.3);
            let res = ac_gb.check_use_item_on(&cfg, use_on(0, 0, 63, bz, 3, cx, cy, 1.0), None, t);
            assert!(
                res.is_none(),
                "legit godbridge at step {step} must not flag: {res:?}"
            );
        }
    }

    // 3. Heuristic (a): constant/rounded cursor (0.5, 0.5) on 8 consecutive distinct below blocks flags.
    let (mut ac_a, mut t) = ready_state(base, (0.5, 64.0, 0.5), (0.0, 75.0));
    let mut flagged_a = None;
    let mut z_a = 0.5;
    for i in 1..=10 {
        for _ in 0..5 {
            t += Duration::from_millis(50);
            z_a += 0.2;
            let mv = MovePacket {
                pos: Some((0.5, 64.0, z_a)),
                rot: Some((0.0, 75.0)),
                on_ground: true,
            };
            ac_a.on_move_rotation(mv.rot);
            let _ = ac_a.check_move(&cfg, mv, &MoveEnv::unknown(), t);
        }
        if let Some((v, drop)) =
            ac_a.check_use_item_on(&cfg, use_on(0, 0, 63, i, 3, 0.5, 0.5, 1.0), None, t)
        {
            assert_eq!(v.check, "scaffold");
            assert!(!drop);
            assert!(!v.should_kick, "scaffold must be alert-only by default");
            flagged_a = Some(i);
            break;
        }
    }
    assert_eq!(flagged_a, Some(8));

    // 4. Heuristic (b): looking up (pitch = -25) while placing below feet flags on 3rd within 10 s.
    let (mut ac_b, mut t) = ready_state(base, (0.5, 64.0, 0.5), (0.0, -25.0));
    // Ensure prev_rot is also looking up.
    t += Duration::from_millis(50);
    ac_b.on_move_rotation(Some((0.0, -25.0)));
    let _ = ac_b.check_move(
        &cfg,
        MovePacket {
            pos: Some((0.5, 64.0, 0.5)),
            rot: Some((0.0, -25.0)),
            on_ground: true,
        },
        &MoveEnv::unknown(),
        t,
    );
    let mut flagged_b = None;
    for i in 1..=4 {
        t += Duration::from_millis(300);
        if let Some((v, _)) =
            ac_b.check_use_item_on(&cfg, use_on(0, 0, 63, 0, 3, 0.317, 0.421, 1.0), None, t)
        {
            assert_eq!(v.check, "scaffold");
            assert!(!v.should_kick);
            flagged_b = Some(i);
            break;
        }
    }
    assert_eq!(flagged_b, Some(3));

    // 4b. Heuristic (b) horizontal: facing +Z (yaw = 0) while placing on block behind at z=0 from player z=1.5 flags.
    let (mut ac_b2, mut t) = ready_state(base, (0.5, 64.0, 1.5), (0.0, 45.0));
    t += Duration::from_millis(50);
    ac_b2.on_move_rotation(Some((0.0, 45.0)));
    let _ = ac_b2.check_move(
        &cfg,
        MovePacket {
            pos: Some((0.5, 64.0, 1.5)),
            rot: Some((0.0, 45.0)),
            on_ground: true,
        },
        &MoveEnv::unknown(),
        t,
    );
    let mut flagged_b2 = None;
    for i in 1..=4 {
        t += Duration::from_millis(300);
        if let Some((v, _)) =
            ac_b2.check_use_item_on(&cfg, use_on(0, 0, 63, 0, 3, 0.317, 0.421, 1.0), None, t)
        {
            assert_eq!(v.check, "scaffold");
            flagged_b2 = Some(i);
            break;
        }
    }
    assert_eq!(flagged_b2, Some(3));

    // 5. Heuristic (c): uncrouched bridging speed > 0.30 b/tick placing every tick for > 2 s flags.
    let mut cfg_c = enabled_cfg();
    cfg_c.fastplace = false; // isolate scaffold heuristic (c)
    let (mut ac_c, mut t) = ready_state(base, (0.5, 64.0, 0.5), (0.0, 78.0));
    let mut flagged_c = false;
    let mut z = 0.5;
    for step in 1..=50 {
        t += Duration::from_millis(50);
        z += 0.35;
        let mv = MovePacket {
            pos: Some((0.5, 64.0, z)),
            rot: Some((0.0, 78.0)),
            on_ground: true,
        };
        ac_c.on_move_rotation(mv.rot);
        let _ = ac_c.check_move(&cfg_c, mv, &MoveEnv::unknown(), t);
        let bz = z.floor() as i32;
        let cx = 0.137 + ((step as f32 * 0.063) % 0.6);
        let cy = 0.241 + ((step as f32 * 0.047) % 0.5);
        if let Some((v, _)) =
            ac_c.check_use_item_on(&cfg_c, use_on(0, 0, 63, bz, 3, cx, cy, 1.0), None, t)
        {
            assert_eq!(v.check, "scaffold");
            flagged_c = true;
            break;
        }
    }
    assert!(
        flagged_c,
        "uncrouched >0.3 b/tick every-tick bridging for >2s must flag scaffold"
    );
}

// ---------------------------------------------------------------------------
// End-to-end proxy test (no sleeps: tests chunk tracking + fastbreak + nuker
// + play_sb_use_item_on passthrough on protocol 774).
// ---------------------------------------------------------------------------

async fn interact_backend_774(tx: mpsc::UnboundedSender<Packet>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let tx = tx.clone();
            tokio::spawn(async move {
                let _ = interact_backend_conn_774(s, tx).await;
            });
        }
    });
    addr
}

async fn interact_backend_conn_774(
    s: TcpStream,
    tx: mpsc::UnboundedSender<Packet>,
) -> anyhow::Result<()> {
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

    // Config phase
    let mut w = Writer::new();
    w.string("sweep:server").bytes(b"lobby");
    c.send(&w.packet(ids.cfg_cb_plugin)).await?;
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

    // Play phase: Login (entity_id = 42, survival) + Chunk (0, 0) with obsidian + bamboo.
    let mut w = Writer::new();
    w.bytes(&42i32.to_be_bytes())
        .bool(false)
        .varint(1)
        .string("minecraft:overworld")
        .varint(20)
        .varint(8)
        .varint(8)
        .bool(false)
        .bool(true)
        .bool(false)
        .varint(0)
        .string("minecraft:overworld")
        .bytes(&0i64.to_be_bytes())
        .bytes(&[0u8])
        .bytes(&[0xFFu8])
        .bool(false)
        .bool(false)
        .bool(false)
        .varint(0)
        .varint(63)
        .bool(false);
    c.send(&w.packet(ids.play_cb_login)).await?;

    let mut sec8 = [0u8; 4096];
    set_local(&mut sec8, 4, 1, 5, 1); // obsidian at (4, 65, 5)
    set_local(&mut sec8, 5, 1, 5, 2); // bamboo at (5, 65, 5)
    set_local(&mut sec8, 6, 1, 5, 2); // bamboo at (6, 65, 5)
    set_local(&mut sec8, 7, 1, 5, 2); // bamboo at (7, 65, 5)
    set_local(&mut sec8, 8, 1, 5, 2); // bamboo at (8, 65, 5)
    let chunk_data = build_chunk_data_774(
        0,
        0,
        &[STATE_AIR_774, STATE_OBSIDIAN_774, STATE_BAMBOO_774],
        &sec8,
    );
    c.send(&Packet::new(ids.play_cb_map_chunk, chunk_data))
        .await?;

    loop {
        let p = c.read().await?;
        let _ = tx.send(p.clone());
        if p.id == ids.play_sb_chat {
            let mut r = p.reader();
            let msg = r.string(256).unwrap_or_default();
            let mut w = Writer::new();
            w.bytes(
                &crate::component::Text::new()
                    .push(format!("ack:{msg}"), "white")
                    .encode(PROTO_774),
            )
            .bool(false);
            c.send(&w.packet(ids.play_cb_system_chat)).await?;
        }
    }
}

async fn join_774(addr: std::net::SocketAddr, name: &str) -> Conn {
    let ids = versions::ids(PROTO_774).unwrap();
    let mut c = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut hs = Writer::new();
    hs.varint(PROTO_774)
        .string("localhost")
        .u16(25565)
        .varint(2);
    c.send(&hs.packet(0x00)).await.unwrap();
    let mut ls = Writer::new();
    ls.string(name).bytes(&[0u8; 16]);
    c.send(&ls.packet(0x00)).await.unwrap();

    loop {
        let p = c.read().await.unwrap();
        if p.id == 0x03 {
            let t = p.reader().varint().unwrap();
            c.set_compression(t);
        } else if p.id == 0x02 {
            break;
        }
    }
    c.send(&Packet::new(0x03, vec![])).await.unwrap();
    let mut ci = Writer::new();
    ci.string("en_us")
        .bytes(&[8, 0])
        .bool(true)
        .bytes(&[0x7F])
        .varint(1)
        .bool(false)
        .bool(true)
        .varint(0);
    c.send(&ci.packet(ids.cfg_sb_client_info)).await.unwrap();
    read_until(&mut c, ids.cfg_cb_finish).await;
    c.send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
        .await
        .unwrap();
    read_until(&mut c, ids.play_cb_login).await;
    read_until(&mut c, ids.play_cb_map_chunk).await;
    c
}

fn player_action_pkt(ids: &versions::Ids, status: i32, x: i32, y: i32, z: i32, face: u8) -> Packet {
    let mut w = Writer::new();
    w.varint(status)
        .bytes(&pack_pos(x, y, z).to_be_bytes())
        .bytes(&[face])
        .varint(1);
    w.packet(ids.play_sb_player_action)
}

#[allow(clippy::too_many_arguments)]
fn use_item_on_pkt(
    ids: &versions::Ids,
    hand: i32,
    x: i32,
    y: i32,
    z: i32,
    face: i32,
    cx: f32,
    cy: f32,
    cz: f32,
) -> Packet {
    let mut w = Writer::new();
    w.varint(hand)
        .bytes(&pack_pos(x, y, z).to_be_bytes())
        .varint(face)
        .bytes(&cx.to_be_bytes())
        .bytes(&cy.to_be_bytes())
        .bytes(&cz.to_be_bytes())
        .bool(false)
        .bool(false) // 1.21.2+ world_border_hit
        .varint(1);
    w.packet(ids.play_sb_use_item_on)
}

#[tokio::test]
async fn anticheat_e2e_block_interact_fastbreak_nuker_and_use_item_on() {
    let (pkt_tx, mut pkt_rx) = mpsc::unbounded_channel();
    let lobby = interact_backend_774(pkt_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            anticheat: AntiCheatConfig {
                enabled: true,
                action: "alert".into(),
                world_tracking: true,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("lobby", lobby)],
    )
    .await;

    let ids = versions::ids(PROTO_774).unwrap();
    let mut player = join_774(addr, "BlockCheater").await;

    // 1. Legit use_item_on reaches backend cleanly.
    player
        .send(&use_item_on_pkt(&ids, 0, 4, 65, 5, 2, 0.37, 0.52, 0.0))
        .await
        .unwrap();

    // 2. FastBreak on tracked obsidian (4, 65, 5): 3 instant start+finish pairs -> flags fastbreak!
    for _ in 0..3 {
        player
            .send(&player_action_pkt(&ids, 0, 4, 65, 5, 2))
            .await
            .unwrap();
        player
            .send(&player_action_pkt(&ids, 2, 4, 65, 5, 2))
            .await
            .unwrap();
    }

    // 3. Nuker: 4 distinct instant-break bamboo blocks broken immediately in one burst -> flags nuker!
    for bx in 5..=8 {
        player
            .send(&player_action_pkt(&ids, 0, bx, 65, 5, 2))
            .await
            .unwrap();
    }

    // Synchronization barrier via chat echo.
    let mut chat = Writer::new();
    chat.string("sync-interact");
    player.send(&chat.packet(ids.play_sb_chat)).await.unwrap();
    let ack = read_until(&mut player, ids.play_cb_system_chat).await;
    assert!(contains(&ack.data, "ack:sync-interact"));

    let mut saw_use_item_on = false;
    while let Ok(p) = pkt_rx.try_recv() {
        if p.id == ids.play_sb_use_item_on {
            saw_use_item_on = true;
        }
    }
    assert!(saw_use_item_on, "legit use_item_on must reach backend");

    let rendered = proxy.metrics.render(proxy.as_ref());
    assert!(
        rendered.contains(r#"sweep_anticheat_flags_total{check="fastbreak"} 1"#),
        "expected fastbreak flag in metrics: {rendered}"
    );
    assert!(
        rendered.contains(r#"sweep_anticheat_flags_total{check="nuker"} 1"#),
        "expected nuker flag in metrics: {rendered}"
    );
}

#[test]
fn interact_pending_transaction_union_rtt_26_3_change_direction_and_vanilla_fps() {
    use crate::anticheat::latency::TransactionEvent;
    use crate::versions::p;

    let cfg = enabled_cfg();
    let base = Instant::now();

    // 1. Pending BlockInteractionRange increase via transaction must allow extended reach
    //    immediately (lenient union) before pong arrives, then enforce after pong.
    let (mut ac, mut t) = ready_state(base, (0.5, 64.0, 0.5), (0.0, 0.0));
    let tx1 = ac
        .queue_transaction(
            TransactionEvent::UpdateAttributes(vec![(AttributeKind::BlockInteractionRange, 7.0)]),
            t,
        )
        .expect("tx1 queued");
    // Distance to (8, 65, 0) is 7.5: allowed while tx1 is pending!
    assert!(
        ac.check_player_action(&cfg, dig_act(0, 8, 65, 0, 4), None, 20, t)
            .is_none()
    );
    assert!(
        ac.check_use_item_on(&cfg, use_on(0, 8, 65, 0, 4, 0.0, 0.5, 0.5), None, t)
            .is_none()
    );
    // Acknowledge tx1 -> RTT = 300ms measured.
    t += Duration::from_millis(300);
    assert!(ac.on_transaction_pong(&cfg, tx1, t).is_none());
    assert_eq!(ac.transaction_rtt_ms(), Some(300));

    // Pending reduction back to 4.5 still allows 7.5 while in flight, then rejects after pong.
    let tx2 = ac
        .queue_transaction(
            TransactionEvent::UpdateAttributes(vec![(AttributeKind::BlockInteractionRange, 4.5)]),
            t,
        )
        .expect("tx2 queued");
    assert!(
        ac.check_player_action(&cfg, dig_act(0, 8, 65, 0, 4), None, 20, t)
            .is_none()
    );
    t += Duration::from_millis(20);
    assert!(ac.on_transaction_pong(&cfg, tx2, t).is_none());
    let (v, drop) = ac
        .check_player_action(&cfg, dig_act(0, 8, 65, 0, 4), None, 20, t)
        .expect("after pong reduced range to 4.5, 7.5 must flag block_reach");
    assert_eq!(v.check, "block_reach");
    assert!(drop);

    // 2. Respawn transaction resets block interaction attributes.
    let tx_r = ac
        .queue_transaction(
            TransactionEvent::UpdateAttributes(vec![(AttributeKind::BlockInteractionRange, 8.0)]),
            t,
        )
        .unwrap();
    t += Duration::from_millis(20);
    ac.on_transaction_pong(&cfg, tx_r, t);
    assert_eq!(ac.block_reach_limit(), 8.5);
    let tx_resp = ac
        .queue_transaction(TransactionEvent::Respawn { gamemode: Some(0) }, t)
        .unwrap();
    t += Duration::from_millis(20);
    ac.on_transaction_pong(&cfg, tx_resp, t);
    assert_eq!(ac.block_reach_limit(), 5.0);

    // 3. FastBreak uses measured transaction RTT (400ms -> 200ms jitter) even if keepalive ping is 20ms.
    let world_obs = world_with_blocks_774(&[(3, 1, 5, STATE_OBSIDIAN_774)]);
    let (mut ac_fb, mut t) = ready_state(base, (3.5, 64.0, 3.5), (0.0, 0.0));
    let tx_rtt = ac_fb
        .queue_transaction(
            TransactionEvent::UpdateAttributes(vec![(AttributeKind::BlockBreakSpeed, 1.0)]),
            t,
        )
        .unwrap();
    t += Duration::from_millis(400);
    ac_fb.on_transaction_pong(&cfg, tx_rtt, t);
    assert_eq!(ac_fb.transaction_rtt_ms(), Some(400));
    // Obsidian expected_ms = (31 - 1) * 50 = 1500ms; with 400ms RTT jitter = 200ms -> min = 1300ms.
    // 1350ms passes (would have flagged under stale 20ms keepalive ping where min = 1450ms!).
    for _ in 0..4 {
        assert!(
            ac_fb
                .check_player_action(&cfg, dig_act(0, 3, 65, 5, 2), Some(&world_obs), 20, t)
                .is_none()
        );
        t += Duration::from_millis(1350);
        assert!(
            ac_fb
                .check_player_action(&cfg, dig_act(2, 3, 65, 5, 2), Some(&world_obs), 20, t)
                .is_none()
        );
        t += Duration::from_millis(100);
    }

    // 4. 26.3 CHANGE_DESTROY_DIRECTION (status 1) preserves active dig timer & does not arm digging when idle.
    let (mut ac_26, mut t) = ready_state(base, (3.5, 64.0, 3.5), (0.0, 0.0));
    ac_26.on_player_action_for_protocol(1, p::V26_3);
    assert!(
        !ac_26.is_digging(),
        "CHANGE_DESTROY_DIRECTION must not arm digging when not already digging"
    );
    // Start dig (status 0), then CHANGE_DESTROY_DIRECTION (status 1) mid-dig, then STOP (status 3) after 1600ms -> PASS.
    ac_26.on_player_action_for_protocol(0, p::V26_3);
    assert!(ac_26.is_digging());
    assert!(
        ac_26
            .check_player_action_for_protocol(
                &cfg,
                dig_act(0, 3, 65, 5, 2),
                p::V26_3,
                Some(&world_obs),
                20,
                t
            )
            .is_none()
    );
    t += Duration::from_millis(800);
    ac_26.on_player_action_for_protocol(1, p::V26_3);
    assert!(ac_26.is_digging());
    assert!(
        ac_26
            .check_player_action_for_protocol(
                &cfg,
                dig_act(1, 3, 65, 5, 4),
                p::V26_3,
                Some(&world_obs),
                20,
                t
            )
            .is_none()
    );
    t += Duration::from_millis(800);
    ac_26.on_player_action_for_protocol(3, p::V26_3);
    assert!(!ac_26.is_digging());
    assert!(
        ac_26
            .check_player_action_for_protocol(
                &cfg,
                dig_act(3, 3, 65, 5, 4),
                p::V26_3,
                Some(&world_obs),
                20,
                t
            )
            .is_none()
    );

    // 5. WallInteract passes in 1x1 trapdoor crawl tunnel (solid stone ceiling at y+1) and when
    //    instamining a tunnel before server block_change arrives (recently dug blocker).
    let crawl_world = world_with_blocks_774(&[
        (2, 1, 2, STATE_STONE_774), // ceiling at y=65 directly above player at (2.5, 64.0, 2.5)
        (3, 1, 2, STATE_STONE_774), // ceiling above tunnel
        (4, 0, 2, STATE_STONE_774), // target block at y=64 in 1x1 tunnel
        (4, 1, 2, STATE_STONE_774), // ceiling above target
    ]);
    let (mut ac_crawl, mut t) = ready_state(base, (2.5, 64.0, 2.5), (-90.0, 0.0));
    for _ in 0..5 {
        assert!(
            ac_crawl
                .check_player_action(&cfg, dig_act(0, 4, 64, 2, 4), Some(&crawl_world), 20, t)
                .is_none(),
            "1x1 crawl tunnel mining must not flag wallinteract"
        );
        t += Duration::from_millis(200);
    }

    // Instamine tunnel race: dig (4, 65, 2) (bamboo/instant), then dig (5, 65, 2) behind solid stone (4, 65, 2)
    // simulated via finish_digging on (4, 65, 2) before server block_change arrives.
    let tunnel_world = world_with_blocks_774(&[
        (4, 1, 2, STATE_STONE_774),
        (5, 1, 2, STATE_STONE_774),
        (4, 0, 2, STATE_STONE_774),
        (4, 2, 2, STATE_STONE_774),
        (4, 1, 1, STATE_STONE_774),
        (4, 1, 3, STATE_STONE_774),
    ]);
    let (mut ac_tun, mut t) = ready_state(base, (2.5, 64.0, 2.5), (-90.0, 0.0));
    for _ in 0..5 {
        // Finish digging front block (4, 65, 2), then immediately start digging behind it (5, 65, 2).
        let _ =
            ac_tun.check_player_action(&cfg, dig_act(0, 4, 65, 2, 4), Some(&tunnel_world), 20, t);
        t += Duration::from_millis(300);
        let _ =
            ac_tun.check_player_action(&cfg, dig_act(2, 4, 65, 2, 4), Some(&tunnel_world), 20, t);
        t += Duration::from_millis(20);
        assert!(
            ac_tun
                .check_player_action(&cfg, dig_act(0, 5, 65, 2, 4), Some(&tunnel_world), 20, t)
                .is_none(),
            "digging behind a just-broken block before block_change arrives must not flag wallinteract"
        );
        t += Duration::from_millis(200);
    }

    // 6. Scaffold must NOT flag vanilla Shift+S sneak-bridging with stationary mouse (constant cursor).
    let (mut ac_sneak, mut t) = ready_state(base, (0.5, 64.0, 0.5), (0.0, 76.0));
    ac_sneak.on_sneak(true);
    let mut z_s = 0.5;
    for i in 1..=12 {
        for _ in 0..6 {
            t += Duration::from_millis(50);
            z_s += 0.13;
            let mv = MovePacket {
                pos: Some((0.5, 64.0, z_s)),
                rot: Some((0.0, 76.0)),
                on_ground: true,
            };
            ac_sneak.on_move_rotation(mv.rot);
            let _ = ac_sneak.check_move(&cfg, mv, &MoveEnv::unknown(), t);
        }
        assert!(
            ac_sneak
                .check_use_item_on(&cfg, use_on(0, 0, 63, i, 3, 0.3712, 0.6481, 1.0), None, t)
                .is_none(),
            "vanilla stationary-mouse Shift+S bridging must not flag scaffold at block {i}"
        );
    }
}
