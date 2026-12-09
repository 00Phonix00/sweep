use std::time::{Duration, Instant};

use super::entities::{EntitySize, entity_size};
use super::*;
use crate::protocol::Writer;
use crate::versions::p;

// Protocol 767 (1.21.1) entity type IDs from entities-1.21.1.json.
const P767_CHICKEN: i32 = 19;
const P767_ENDER_DRAGON: i32 = 31;
const P767_GHAST: i32 = 45;
const P767_MAGMA_CUBE: i32 = 67;
const P767_SLIME: i32 = 93;
const P767_PLAYER: i32 = 128;

fn combat_cfg() -> AntiCheatConfig {
    AntiCheatConfig {
        enabled: true,
        action: "alert".into(),
        ..Default::default()
    }
}

fn setup_player(cfg: &AntiCheatConfig, base: Instant, t: Instant, yaw: f32) -> AntiCheatState {
    let mut ac = AntiCheatState::new(base);
    let mv = MovePacket {
        pos: Some((0.0, 64.0, 0.0)),
        rot: Some((yaw, 0.0)),
        on_ground: true,
    };
    ac.on_move_rotation(mv.rot);
    assert!(ac.check_move(cfg, mv, &MoveEnv::unknown(), t).is_none());
    ac
}

#[test]
fn entity_size_table_spot_checks() {
    // 1.20.2 (764): chicken=15, ender_dragon=27, ghast=41, magma_cube=62, slime=88, player=122
    assert_eq!(
        entity_size(p::V1_20_2, 122),
        Some(EntitySize::Fixed {
            width: 0.6,
            height: 1.8
        })
    );
    assert_eq!(
        entity_size(p::V1_20_2, 88),
        Some(EntitySize::Scalable { base: 0.52 })
    );
    assert_eq!(
        entity_size(p::V1_20_2, 41),
        Some(EntitySize::Fixed {
            width: 4.0,
            height: 4.0
        })
    );
    assert_eq!(
        entity_size(p::V1_20_2, 15),
        Some(EntitySize::Fixed {
            width: 0.4,
            height: 0.7
        })
    );
    assert_eq!(entity_size(p::V1_20_2, 27), Some(EntitySize::Exempt));

    // 1.21.1 (767): chicken=19, ender_dragon=31, ghast=45, magma_cube=67, slime=93, player=128
    assert_eq!(
        entity_size(p::V1_21, P767_PLAYER),
        Some(EntitySize::Fixed {
            width: 0.6,
            height: 1.8
        })
    );
    assert_eq!(
        entity_size(p::V1_21, P767_SLIME),
        Some(EntitySize::Scalable { base: 0.52 })
    );
    assert_eq!(
        entity_size(p::V1_21, P767_MAGMA_CUBE),
        Some(EntitySize::Scalable { base: 0.52 })
    );
    assert_eq!(
        entity_size(p::V1_21, P767_GHAST),
        Some(EntitySize::Fixed {
            width: 4.0,
            height: 4.0
        })
    );
    assert_eq!(
        entity_size(p::V1_21, P767_CHICKEN),
        Some(EntitySize::Fixed {
            width: 0.4,
            height: 0.7
        })
    );
    assert_eq!(
        entity_size(p::V1_21, P767_ENDER_DRAGON),
        Some(EntitySize::Exempt)
    );

    // 1.21.6 (771): chicken=25, ender_dragon=41, ghast=55, slime=112, player=149
    assert_eq!(
        entity_size(p::V1_21_6, 149),
        Some(EntitySize::Fixed {
            width: 0.6,
            height: 1.8
        })
    );
    assert_eq!(
        entity_size(p::V1_21_6, 112),
        Some(EntitySize::Scalable { base: 0.52 })
    );
    assert_eq!(
        entity_size(p::V1_21_6, 55),
        Some(EntitySize::Fixed {
            width: 4.0,
            height: 4.0
        })
    );
    assert_eq!(
        entity_size(p::V1_21_6, 25),
        Some(EntitySize::Fixed {
            width: 0.4,
            height: 0.7
        })
    );

    // 26.1 (775): chicken=26, ender_dragon=43, ghast=57, slime=117, player=155
    assert_eq!(
        entity_size(p::V26_1, 155),
        Some(EntitySize::Fixed {
            width: 0.6,
            height: 1.8
        })
    );
    assert_eq!(
        entity_size(p::V26_1, 117),
        Some(EntitySize::Scalable { base: 0.52 })
    );
    assert_eq!(
        entity_size(p::V26_1, 57),
        Some(EntitySize::Fixed {
            width: 4.0,
            height: 4.0
        })
    );
    assert_eq!(
        entity_size(p::V26_1, 26),
        Some(EntitySize::Fixed {
            width: 0.4,
            height: 0.7
        })
    );
    assert_eq!(entity_size(p::V26_1, 43), Some(EntitySize::Exempt));
    assert_eq!(entity_size(p::V26_1, 999), None);

    // 26.2 (776): bee=11 (0.55x0.5), chicken=26, ender_dragon=43, ghast=57, slime=117,
    // sulfur_cube=130 (Scalable 0.49), player=156
    assert_eq!(
        entity_size(p::V26_2, 11),
        Some(EntitySize::Fixed {
            width: 0.55,
            height: 0.5
        })
    );
    assert_eq!(
        entity_size(p::V26_2, 26),
        Some(EntitySize::Fixed {
            width: 0.4,
            height: 0.7
        })
    );
    assert_eq!(entity_size(p::V26_2, 43), Some(EntitySize::Exempt));
    assert_eq!(
        entity_size(p::V26_2, 57),
        Some(EntitySize::Fixed {
            width: 4.0,
            height: 4.0
        })
    );
    assert_eq!(
        entity_size(p::V26_2, 117),
        Some(EntitySize::Scalable { base: 0.52 })
    );
    assert_eq!(
        entity_size(p::V26_2, 130),
        Some(EntitySize::Scalable { base: 0.49 })
    );
    assert_eq!(
        entity_size(p::V26_2, 156),
        Some(EntitySize::Fixed {
            width: 0.6,
            height: 1.8
        })
    );
    assert_eq!(entity_size(p::V26_2, 999), None);

    // 26.3 (777): bee=11, chicken=26, cushion=33 (1.0x0.25), ender_dragon=44, ghast=58,
    // poplar_boat=106, poplar_chest_boat=107, slime=120, sulfur_cube=133, player=159
    assert_eq!(
        entity_size(p::V26_3, 33),
        Some(EntitySize::Fixed {
            width: 1.0,
            height: 0.25
        })
    );
    assert_eq!(entity_size(p::V26_3, 44), Some(EntitySize::Exempt));
    assert_eq!(
        entity_size(p::V26_3, 58),
        Some(EntitySize::Fixed {
            width: 4.0,
            height: 4.0
        })
    );
    assert_eq!(
        entity_size(p::V26_3, 106),
        Some(EntitySize::Fixed {
            width: 1.375,
            height: 0.5625
        })
    );
    assert_eq!(
        entity_size(p::V26_3, 107),
        Some(EntitySize::Fixed {
            width: 1.375,
            height: 0.5625
        })
    );
    assert_eq!(
        entity_size(p::V26_3, 120),
        Some(EntitySize::Scalable { base: 0.52 })
    );
    assert_eq!(
        entity_size(p::V26_3, 133),
        Some(EntitySize::Scalable { base: 0.49 })
    );
    assert_eq!(
        entity_size(p::V26_3, 159),
        Some(EntitySize::Fixed {
            width: 0.6,
            height: 1.8
        })
    );
    assert_eq!(entity_size(p::V26_3, 999), None);
    assert_eq!(entity_size(p::V1_21, -1), None);
    assert_eq!(entity_size(700, 0), None);
}

#[test]
fn reach_with_big_small_slime_exempt_and_unknown_entities() {
    let cfg = combat_cfg();
    let base = Instant::now();
    let t = base + Duration::from_secs(5);
    let mut ac = setup_player(&cfg, base, t, 0.0);
    assert_eq!(ac.reach_limit(&cfg), cfg.max_reach);

    // Ghast (4.0 x 4.0) at z = 5.0 -> edge at 5.0 - 2.0 - 0.1 = 2.9 <= 3.5 -> passes!
    ac.on_entity_spawn(1, P767_GHAST, 0.0, 64.0, 5.0, p::V1_21, t);
    assert!(ac.check_attack(&cfg, 1, 0, t).is_none());
    ac.on_swing(&cfg, t);

    // Ghast at z = 6.5 -> edge at 6.5 - 2.0 - 0.1 = 4.4 > 3.5 -> flags reach!
    ac.on_entity_spawn(2, P767_GHAST, 0.0, 64.0, 6.5, p::V1_21, t);
    let v = ac
        .check_attack(&cfg, 2, 0, t)
        .expect("ghast at 4.4b edge should flag reach");
    assert_eq!(v.check, "reach");
    ac.on_swing(&cfg, t);

    // Slime with unknown metadata size assumes size 4 (2.08 x 2.08, half_w = 1.04):
    // at z = 4.2 -> edge at 4.2 - 1.04 - 0.1 = 3.06 <= 3.5 -> passes!
    ac.on_entity_spawn(3, P767_SLIME, 0.0, 64.0, 4.2, p::V1_21, t);
    assert!(ac.has_scalable_entities());
    assert!(ac.is_scalable_entity(3));
    assert!(ac.check_attack(&cfg, 3, 0, t).is_none());
    ac.on_swing(&cfg, t);

    // Once metadata reports size 1 (0.52 x 0.52, half_w = 0.26):
    // at z = 4.2 -> edge at 4.2 - 0.26 - 0.1 = 3.84 > 3.5 -> flags reach!
    ac.on_entity_slime_size(3, 1);
    let v = ac
        .check_attack(&cfg, 3, 0, t)
        .expect("size-1 slime at z=4.2 should flag reach");
    assert_eq!(v.check, "reach");
    ac.on_swing(&cfg, t);

    // Removing the slime drops scalable_entities back to 0.
    ac.on_entities_remove(&[3]);
    assert!(!ac.has_scalable_entities());

    // Chicken (0.4 x 0.7, half_w = 0.2) at z = 3.85:
    // edge at z = 3.55, top = 64.8 -> dist from sneak eye (65.27) = hypot(3.55, 0.47) = 3.58 > 3.5 -> flags reach!
    ac.on_entity_spawn(4, P767_CHICKEN, 0.0, 64.0, 3.85, p::V1_21, t);
    let v = ac
        .check_attack(&cfg, 4, 0, t)
        .expect("chicken at z=3.85 should flag reach");
    assert_eq!(v.check, "reach");
    ac.on_swing(&cfg, t);

    // Ender dragon (multipart) is exempt even at 12 blocks and off-angle.
    ac.on_entity_spawn(5, P767_ENDER_DRAGON, 10.0, 64.0, -10.0, p::V1_21, t);
    assert!(ac.check_attack(&cfg, 5, 0, t).is_none());
    ac.on_swing(&cfg, t);

    // Unknown entity type ID is skipped leniently for reach/hitboxes.
    ac.on_entity_spawn(6, 9999, 0.0, 64.0, 20.0, p::V1_21, t);
    assert!(ac.check_attack(&cfg, 6, 0, t).is_none());
}

#[test]
fn ping_windowed_reach_allows_moving_target_with_150ms_ping() {
    let cfg = combat_cfg();
    let base = Instant::now();
    let t0 = base + Duration::from_secs(5);
    let mut ac = setup_player(&cfg, base, t0, 0.0);

    // Target spawns in range at z = 3.0 at t0.
    ac.on_entity_spawn(10, P767_PLAYER, 0.0, 64.0, 3.0, p::V1_21, t0);
    // Target moves out of range to z = 5.5 at t0 + 100ms.
    ac.on_entity_rel_move(10, 0.0, 0.0, 2.5, t0 + Duration::from_millis(100));

    // At t0 + 200ms with 150ms ping: window is 150 + 150 = 300ms ([t0 - 100ms, t0 + 200ms]),
    // which includes the z = 3.0 position -> legit hit passes!
    assert!(
        ac.check_attack(&cfg, 10, 150, t0 + Duration::from_millis(200))
            .is_none(),
        "legit hit against moving target within ping+150ms window must pass"
    );
    ac.on_swing(&cfg, t0 + Duration::from_millis(200));

    // At t0 + 450ms with 150ms ping: window is 300ms ([t0 + 150ms, t0 + 450ms]).
    // Latest position at or before t0 + 150ms is z = 5.5 (from t0 + 100ms); z = 3.0 is expired -> flags reach!
    let v = ac
        .check_attack(&cfg, 10, 150, t0 + Duration::from_millis(450))
        .expect("target out of range for longer than ping+150ms should flag reach");
    assert_eq!(v.check, "reach");
}

#[test]
fn sneak_eye_height_reach_and_sneak_parsers() {
    let cfg = combat_cfg();
    let base = Instant::now();
    let t = base + Duration::from_secs(5);
    let mut ac = setup_player(&cfg, base, t, 0.0);

    // Look straight down at a player directly below at y = 60.0 (top + 0.1 = 61.9).
    // From standing eye (65.62): dist = 3.72 > 3.5.
    // From sneaking eye (65.27): dist = 3.37 <= 3.5 -> lenient min eye height passes!
    let mv = MovePacket {
        pos: Some((0.0, 64.0, 0.0)),
        rot: Some((0.0, 90.0)),
        on_ground: true,
    };
    ac.on_move_rotation(mv.rot);
    assert!(
        ac.check_move(&cfg, mv, &MoveEnv::unknown(), t + Duration::from_millis(50))
            .is_none()
    );
    ac.on_entity_spawn(20, P767_PLAYER, 0.0, 60.0, 0.0, p::V1_21, t);
    ac.on_sneak(true);
    assert!(ac.is_sneaking());
    assert!(
        ac.check_attack(&cfg, 20, 0, t + Duration::from_millis(50))
            .is_none(),
        "sneak eye height 1.27 must allow downward hit within 3.37 blocks"
    );

    // Target even lower at y = 59.5 (top + 0.1 = 61.4): dist from 1.27 eye = 3.87 > 3.5 -> flags reach.
    ac.on_entity_spawn(21, P767_PLAYER, 0.0, 59.5, 0.0, p::V1_21, t);
    let v = ac
        .check_attack(&cfg, 21, 0, t + Duration::from_millis(50))
        .expect("3.87b downward reach even while sneaking should flag");
    assert_eq!(v.check, "reach");

    // Pre-1.21.6 entity_action sneak parser (action 0 = start, 1 = stop; ignored on 1.21.6+).
    let mut start = Writer::new();
    start.varint(42).varint(0).varint(0);
    assert_eq!(parse_sb_entity_action_sneak(&start.0, p::V1_21), Some(true));
    assert_eq!(parse_sb_entity_action_sneak(&start.0, p::V1_21_6), None);

    let mut stop = Writer::new();
    stop.varint(42).varint(1).varint(0);
    assert_eq!(parse_sb_entity_action_sneak(&stop.0, p::V1_21), Some(false));
    assert_eq!(parse_sb_entity_action_sneak(&stop.0, p::V1_21_6), None);

    // 1.21.2+ player_input shift bit (0x20).
    assert_eq!(parse_sb_player_input_sneak(&[0x20]), Some(true));
    assert_eq!(parse_sb_player_input_sneak(&[0x21]), Some(true));
    assert_eq!(parse_sb_player_input_sneak(&[0x41]), Some(false));
    assert_eq!(parse_sb_player_input_sneak(&[]), None);
}

#[test]
fn killaura_multi_aura_requires_two_bursts_in_5s_and_two_rotations() {
    let cfg = combat_cfg();
    let base = Instant::now();
    let t = base + Duration::from_secs(5);
    let mut ac = setup_player(&cfg, base, t, 0.0);

    ac.on_entity_spawn(1, P767_PLAYER, 0.0, 64.0, 2.0, p::V1_21, t);
    ac.on_entity_spawn(2, P767_PLAYER, 0.1, 64.0, 2.1, p::V1_21, t);
    ac.on_entity_spawn(3, P767_PLAYER, -0.1, 64.0, 2.2, p::V1_21, t);

    // Burst 1: 3 distinct entities in 40ms -> buffered (no flag yet).
    for (idx, eid) in [1, 2, 3].into_iter().enumerate() {
        let ts = t + Duration::from_millis(idx as u64 * 20);
        assert!(ac.check_attack(&cfg, eid, 0, ts).is_none());
        assert!(ac.on_swing(&cfg, ts).is_none());
    }

    // Burst 2 after 6 seconds (> 5s buffer window) -> resets buffer, still no flag!
    let t_late = t + Duration::from_secs(6);
    for (idx, eid) in [1, 2, 3].into_iter().enumerate() {
        let ts = t_late + Duration::from_millis(idx as u64 * 20);
        assert!(ac.check_attack(&cfg, eid, 0, ts).is_none());
        assert!(ac.on_swing(&cfg, ts).is_none());
    }

    // Burst 3 just 2 seconds after Burst 2 (within 5s) -> flags killaura!
    let t_again = t_late + Duration::from_secs(2);
    assert!(ac.check_attack(&cfg, 1, 0, t_again).is_none());
    ac.on_swing(&cfg, t_again);
    assert!(
        ac.check_attack(&cfg, 2, 0, t_again + Duration::from_millis(20))
            .is_none()
    );
    ac.on_swing(&cfg, t_again + Duration::from_millis(20));
    let v = ac
        .check_attack(&cfg, 3, 0, t_again + Duration::from_millis(40))
        .expect("2nd multi-aura burst within 5s must flag killaura");
    assert_eq!(v.check, "killaura");
    assert_eq!(v.vl, 4);

    // Two-rotation tolerance for back-attack & hitboxes:
    // Player faces +Z (yaw 0), turns 180 deg in 1 tick (last_rot=180, prev_rot=0):
    // prev_rot still faces entity 1 at z=2.0 -> accepted!
    let mut ac2 = setup_player(&cfg, base, t, 0.0);
    ac2.on_entity_spawn(1, P767_PLAYER, 0.0, 64.0, 2.5, p::V1_21, t);
    ac2.on_move_rotation(Some((180.0, 0.0)));
    assert!(
        ac2.check_attack(&cfg, 1, 0, t + Duration::from_millis(50))
            .is_none(),
        "prev_rot still facing target must pass back-attack & hitboxes"
    );
    // Second tick still facing 180 (both last_rot and prev_rot are 180) -> flags back-attack!
    ac2.on_move_rotation(Some((180.0, 0.0)));
    let v = ac2
        .check_attack(&cfg, 1, 0, t + Duration::from_millis(100))
        .expect("both rotations facing away must flag back-attack");
    assert_eq!(v.check, "killaura");
    assert!(v.detail.contains("back-attack"));
}

#[test]
fn autoclicker_jittery_passes_high_cps_and_constant_flag_and_digging_ignored() {
    let cfg = combat_cfg();
    let base = Instant::now();

    // 1. Legit jittery ~12 CPS (intervals varying 55..115ms, stddev ~21ms) passes over 4 seconds.
    let mut ac = AntiCheatState::new(base);
    let mut t = base + Duration::from_secs(5);
    let jitter_ms = [60, 105, 70, 115, 58, 95, 72, 110, 65, 100];
    for i in 0..50 {
        t += Duration::from_millis(jitter_ms[i % jitter_ms.len()]);
        let res = ac.on_swing(&cfg, t);
        assert!(
            res.is_none(),
            "legit jittery 12 CPS should never flag: {res:?}"
        );
    }

    // 2. Brief 1-second burst of 22 CPS (with natural human jitter) followed by slowing down does NOT flag.
    let mut ac_burst = AntiCheatState::new(base);
    let mut tb = base + Duration::from_secs(5);
    let jitter_fast = [28, 62, 30, 60, 25, 65];
    for i in 0..22 {
        tb += Duration::from_millis(jitter_fast[i % jitter_fast.len()]);
        assert!(
            ac_burst.on_swing(&cfg, tb).is_none(),
            "single 1s burst of 22 CPS must not flag"
        );
    }
    tb += Duration::from_millis(400);
    assert!(ac_burst.on_swing(&cfg, tb).is_none());

    // 3. Sustained 25 CPS (> max_cps=20) with jitter across 2 consecutive seconds flags autoclicker.
    let mut ac_fast = AntiCheatState::new(base);
    let mut tf = base + Duration::from_secs(5);
    let fast_dts = [30, 50, 32, 48, 28, 52]; // avg 40ms = 25 CPS, stddev ~10ms (so CPS triggers, not consistency)
    let mut flagged = false;
    for i in 0..60 {
        tf += Duration::from_millis(fast_dts[i % fast_dts.len()]);
        if let Some(v) = ac_fast.on_swing(&cfg, tf) {
            assert_eq!(v.check, "autoclicker");
            assert!(v.detail.contains("cps="));
            flagged = true;
            break;
        }
    }
    assert!(flagged, "sustained 25 CPS for 2s must flag autoclicker");

    // 4. Machine-like constant 10 CPS (0ms stddev over 20 intervals) flags autoclicker.
    let mut ac_const = AntiCheatState::new(base);
    let mut tc = base + Duration::from_secs(5);
    let mut const_flagged = false;
    for _ in 0..25 {
        tc += Duration::from_millis(100);
        if let Some(v) = ac_const.on_swing(&cfg, tc) {
            assert_eq!(v.check, "autoclicker");
            assert!(v.detail.contains("consistent"));
            assert_eq!(v.vl, 1);
            const_flagged = true;
            break;
        }
    }
    assert!(
        const_flagged,
        "constant 10 CPS (0ms stddev) must flag autoclicker"
    );

    // 5. Swings while digging (`player_action` start_digging=0) are ignored until cancel/finish (1/2).
    let mut ac_dig = AntiCheatState::new(base);
    let mut td = base + Duration::from_secs(5);
    ac_dig.on_player_action(0);
    assert!(ac_dig.is_digging());
    for _ in 0..60 {
        td += Duration::from_millis(30);
        assert!(
            ac_dig.on_swing(&cfg, td).is_none(),
            "swings while digging must be ignored by autoclicker"
        );
    }
    ac_dig.on_player_action(2);
    assert!(!ac_dig.is_digging());
}

#[test]
fn noswing_allows_vanilla_orders_and_flags_5_of_10_missing() {
    let cfg = combat_cfg();
    let base = Instant::now();
    let mut t = base + Duration::from_secs(5);

    // 1. Vanilla 1.20.2+ order: attack then swing within 5ms -> never flags.
    let mut ac = setup_player(&cfg, base, t, 0.0);
    ac.on_entity_spawn(1, P767_PLAYER, 0.0, 64.0, 2.0, p::V1_21, t);
    for _ in 0..15 {
        t += Duration::from_millis(500);
        assert!(ac.check_attack(&cfg, 1, 0, t).is_none());
        assert!(ac.on_swing(&cfg, t + Duration::from_millis(5)).is_none());
    }

    // 2. Swing-before-attack order within 10ms -> never flags.
    let mut ac2 = setup_player(&cfg, base, t, 0.0);
    ac2.on_entity_spawn(1, P767_PLAYER, 0.0, 64.0, 2.0, p::V1_21, t);
    for _ in 0..15 {
        t += Duration::from_millis(500);
        assert!(ac2.on_swing(&cfg, t).is_none());
        assert!(
            ac2.check_attack(&cfg, 1, 0, t + Duration::from_millis(10))
                .is_none()
        );
    }

    // 3. Attacks with NO swings: first 5 attacks do not flag until 5 attacks have expired >50ms without swing.
    let mut ac3 = setup_player(&cfg, base, t, 0.0);
    ac3.on_entity_spawn(1, P767_PLAYER, 0.0, 64.0, 2.0, p::V1_21, t);
    for _ in 0..5 {
        t += Duration::from_millis(500);
        assert!(ac3.check_attack(&cfg, 1, 0, t).is_none());
    }
    // 6th attack expires the 5th missing-swing attack -> flags noswing!
    t += Duration::from_millis(500);
    let v = ac3
        .check_attack(&cfg, 1, 0, t)
        .expect("5 attacks without swing must flag noswing");
    assert_eq!(v.check, "noswing");
    assert_eq!(v.vl, 1);

    // 4. When observe_swing = false, noswing never flags.
    let mut ac4 = setup_player(&cfg, base, t, 0.0);
    ac4.on_entity_spawn(1, 159 /* 26.3 player */, 0.0, 64.0, 2.0, p::V26_3, t);
    for _ in 0..15 {
        t += Duration::from_millis(500);
        assert!(
            ac4.check_attack_with_swing(&cfg, 1, 0, false, t).is_none(),
            "noswing must stay silent when swing packet is not observable"
        );
    }
}

#[test]
fn multi_interact_flags_once_per_open_container_and_ignores_window_zero() {
    let cfg = combat_cfg();
    let base = Instant::now();
    let t = base + Duration::from_secs(5);
    let mut ac = setup_player(&cfg, base, t, 0.0);
    ac.on_entity_spawn(1, P767_PLAYER, 0.0, 64.0, 2.0, p::V1_21, t);

    // Window 0 (player inventory) is ignored.
    ac.on_container_open(0);
    assert!(ac.check_attack(&cfg, 1, 0, t).is_none());
    ac.on_swing(&cfg, t);

    // Open chest (window 1) -> first attack flags multi_interact (+2 VL).
    ac.on_container_open(1);
    // Closing window 0 does NOT clear the open chest!
    ac.on_container_close(0);
    let v = ac
        .check_attack(&cfg, 1, 0, t + Duration::from_millis(100))
        .expect("attack while chest open must flag multi_interact");
    assert_eq!(v.check, "multi_interact");
    assert_eq!(v.vl, 2);
    ac.on_swing(&cfg, t + Duration::from_millis(100));

    // Second attack while the SAME container is still open does NOT flag multi_interact again.
    assert!(
        ac.check_attack(&cfg, 1, 0, t + Duration::from_millis(200))
            .is_none()
    );
    ac.on_swing(&cfg, t + Duration::from_millis(200));

    // Close chest -> attacking passes cleanly.
    ac.on_container_close(1);
    assert!(
        ac.check_attack(&cfg, 1, 0, t + Duration::from_millis(300))
            .is_none()
    );
    ac.on_swing(&cfg, t + Duration::from_millis(300));

    // Open a new container (window 2) -> flags once again.
    ac.on_container_open(2);
    let v = ac
        .check_attack(&cfg, 1, 0, t + Duration::from_millis(400))
        .expect("new open container must flag multi_interact once");
    assert_eq!(v.check, "multi_interact");
}

#[test]
fn slime_metadata_and_container_parsers() {
    // Slime metadata with index 0 (byte), index 2 (optional NBT component present),
    // index 6 (pose varint), index 10 (empty particles list), index 16 (size = 2).
    let mut w = Writer::new();
    w.varint(55); // entity_id
    w.bytes(&[0, 0, 0x00]); // index 0, type 0 (byte), val 0
    // index 2, type 6 (optional_component), present=true, anonymous NBT TAG_String "hi"
    w.bytes(&[2, 6, 1, 0x08, 0x00, 0x02, b'h', b'i']);
    w.bytes(&[6]).varint(21).varint(0); // index 6, type 21 (pose on 1.21.1), standing=0
    w.bytes(&[10]).varint(18).varint(0); // index 10, type 18 (particles on 1.21.1), count=0
    w.bytes(&[16]).varint(1).varint(2); // index 16, type 1 (varint), size=2
    w.bytes(&[0xFF]);
    assert_eq!(parse_cb_entity_metadata_id(&w.0), Some(55));
    assert_eq!(
        parse_cb_entity_metadata_slime_size(&w.0, p::V1_21),
        Some((55, 2))
    );

    // 1.20.2 (string component) + size 4
    let mut w764 = Writer::new();
    w764.varint(56);
    w764.bytes(&[2, 6, 1]).string("{\"text\":\"slime\"}");
    w764.bytes(&[16, 1, 4, 0xFF]);
    assert_eq!(
        parse_cb_entity_metadata_slime_size(&w764.0, p::V1_20_2),
        Some((56, 4))
    );

    // Truncated/malformed metadata never panics and returns None.
    assert_eq!(parse_cb_entity_metadata_slime_size(&[], p::V1_21), None);
    assert_eq!(
        parse_cb_entity_metadata_slime_size(&[55, 2, 6, 1, 0x0A, 0xFF], p::V1_21),
        None
    );

    // Container close window_id: u8 pre-1.21.2, VarInt on 1.21.2+.
    assert_eq!(parse_container_close_window_id(&[5], p::V1_21), Some(5));
    let mut w_varint = Writer::new();
    w_varint.varint(130);
    assert_eq!(
        parse_container_close_window_id(&w_varint.0, p::V1_21_2),
        Some(130)
    );

    // Open screen window_id (VarInt on all versions).
    let mut w_open = Writer::new();
    w_open.varint(3).varint(2);
    assert_eq!(parse_cb_open_screen_window_id(&w_open.0), Some(3));

    // Player action status.
    let mut w_dig = Writer::new();
    w_dig.varint(0);
    assert_eq!(parse_sb_player_action_status(&w_dig.0), Some(0));
}
