use super::*;
use crate::protocol::Writer;
use crate::versions::p;

fn enabled_cfg() -> AntiCheatConfig {
    AntiCheatConfig {
        enabled: true,
        action: "kick".into(),
        vl_kick: 10,
        ..Default::default()
    }
}

fn after_join(base: Instant) -> Instant {
    base + JOIN_GRACE + Duration::from_secs(1)
}

fn pos_move(x: f64, y: f64, z: f64, on_ground: bool) -> MovePacket {
    MovePacket {
        pos: Some((x, y, z)),
        rot: None,
        on_ground,
    }
}

#[test]
fn config_validation() {
    let mut cfg = AntiCheatConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.validate().is_ok());

    cfg.action = "ban".into();
    assert!(cfg.validate().is_err());

    cfg.action = "kick".into();
    cfg.vl_kick = 0;
    assert!(cfg.validate().is_err());

    cfg.vl_kick = 15;
    cfg.max_horizontal_speed = 0.0;
    assert!(cfg.validate().is_err());

    cfg.max_horizontal_speed = f64::NAN;
    assert!(cfg.validate().is_err());

    cfg.max_horizontal_speed = 1.25;
    cfg.max_packets_per_sec = 0;
    assert!(cfg.validate().is_err());

    cfg.max_packets_per_sec = 26;
    cfg.max_reach = 0.0;
    assert!(cfg.validate().is_err());

    cfg.max_reach = f64::NAN;
    assert!(cfg.validate().is_err());

    cfg.max_reach = 3.4;
    cfg.max_cps = 0;
    assert!(cfg.validate().is_err());

    cfg.max_cps = 20;
    assert!(cfg.validate().is_ok());
}

#[test]
fn bad_packets_pitch_nan_and_bounds() {
    let cfg = enabled_cfg();
    let now = Instant::now();
    let mut ac = AntiCheatState::new(now);

    // Impossible pitch flags even during join grace.
    let v = ac
        .check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: Some((0.0, 95.0)),
                on_ground: true,
            },
            now,
        )
        .expect("pitch > 90 should flag");
    assert_eq!(v.check, "bad_packets");

    // NaN coordinate flags.
    let v = ac
        .check_move(&cfg, pos_move(f64::NAN, 64.0, 0.0, true), now)
        .expect("NaN pos should flag");
    assert_eq!(v.check, "bad_packets");
    assert!(v.should_kick); // 5 + 5 >= 10

    // Out of bounds coordinate flags.
    let v = ac
        .check_move(&cfg, pos_move(3.1e7, 64.0, 0.0, true), now)
        .expect("out-of-bounds pos should flag");
    assert_eq!(v.check, "bad_packets");
}

#[test]
fn fly_detected_and_creative_exempt() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    // Initial grounded position.
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), t)
            .is_none()
    );

    // Hover airborne for 20 ticks after a normal takeoff -> should flag fly.
    let mut flagged = false;
    for i in 1..=20 {
        t += Duration::from_millis(50);
        if let Some(v) = ac.check_move(&cfg, pos_move(i as f64 * 0.2, 64.42, 0.0, false), t) {
            assert_eq!(v.check, "fly");
            flagged = true;
            break;
        }
    }
    assert!(flagged, "sustained hovering should flag fly");

    // Creative / allow_flying must never flag fly.
    let mut ac_fly = AntiCheatState::new(base);
    ac_fly.on_abilities(true);
    let mut t = after_join(base);
    assert!(
        ac_fly
            .check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), t)
            .is_none()
    );
    for i in 1..=30 {
        t += Duration::from_millis(50);
        assert!(
            ac_fly
                .check_move(
                    &cfg,
                    pos_move(i as f64 * 0.5, 64.0 + i as f64 * 0.3, 0.0, false),
                    t
                )
                .is_none()
        );
    }
}

#[test]
fn nofall_detected_without_false_positive_on_landing() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    // Legitimate fall from cliff and single landing tick with dy = -1.0 onto a 1/64-aligned block (78.0).
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 80.0, 0.0, false), t)
            .is_none()
    );
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 79.0, 0.0, false), t)
            .is_none()
    );
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 78.0, 0.0, true), t)
            .is_none()
    );
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 78.0, 0.0, true), t)
            .is_none()
    );

    // NoFall: steep fall while claiming on_ground = true across ticks.
    t += Duration::from_millis(50);
    let v = ac
        .check_move(&cfg, pos_move(0.0, 77.0, 0.0, true), t)
        .expect("steep fall claiming on_ground should flag");
    assert_eq!(v.check, "nofall");

    // Sustained moderate fall (dy = -0.25) claiming on_ground = true.
    let mut ac2 = AntiCheatState::new(base);
    let mut t2 = after_join(base);
    assert!(
        ac2.check_move(&cfg, pos_move(0.0, 80.0, 0.0, true), t2)
            .is_none()
    );
    let mut flagged = false;
    for step in 1..=4 {
        t2 += Duration::from_millis(50);
        if let Some(v) = ac2.check_move(
            &cfg,
            pos_move(0.0, 80.0 - step as f64 * 0.25, 0.0, true),
            t2,
        ) {
            assert_eq!(v.check, "nofall");
            flagged = true;
            break;
        }
    }
    assert!(
        flagged,
        "sustained falling with on_ground=true should flag nofall"
    );
}

#[test]
fn speed_detected_and_grace_protects_teleport_and_velocity() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), t)
            .is_none()
    );
    t += Duration::from_millis(50);
    let v = ac
        .check_move(&cfg, pos_move(2.5, 64.0, 0.0, true), t)
        .expect("2.5 blocks/tick should flag speed");
    assert_eq!(v.check, "speed");

    // Teleport grace prevents false flag.
    ac.on_server_position(
        ServerPosition {
            x: 100.0,
            y: 64.0,
            z: 100.0,
            rel_x: false,
            rel_y: false,
            rel_z: false,
        },
        t,
    );
    assert!(!ac.on_teleport_confirm(Some(1), t));
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(&cfg, pos_move(105.0, 64.0, 100.0, false), t)
            .is_none()
    );

    // Velocity grace prevents false flag on knockback.
    t += Duration::from_secs(3);
    ac.on_velocity(t);
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(&cfg, pos_move(108.0, 65.5, 100.0, false), t)
            .is_none()
    );
}

#[test]
fn timer_detected_and_normal_20tps_passes() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    // Normal 20 packets/sec passes cleanly.
    for _ in 0..40 {
        t += Duration::from_millis(50);
        assert!(
            ac.check_move(
                &cfg,
                MovePacket {
                    pos: None,
                    rot: None,
                    on_ground: true,
                },
                t,
            )
            .is_none()
        );
    }

    // Burst of 30 packets within 300ms flags timer.
    let mut flagged = false;
    for _ in 0..30 {
        t += Duration::from_millis(10);
        if let Some(v) = ac.check_move(
            &cfg,
            MovePacket {
                pos: None,
                rot: None,
                on_ground: true,
            },
            t,
        ) {
            assert_eq!(v.check, "timer");
            flagged = true;
            break;
        }
    }
    assert!(flagged, "30 packets in 300ms should flag timer");
}

#[test]
fn normal_sprint_jump_never_flags() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    let mut x = 0.0;
    let mut y = 64.0;
    assert!(ac.check_move(&cfg, pos_move(x, y, 0.0, true), t).is_none());

    // Simulate 3 consecutive vanilla sprint-jumps (~12 ticks each):
    // horizontal speed boosts to ~0.612 on jump then decays by 0.91 + 0.026 per air tick.
    let dy_curve = [
        0.42, 0.3332, 0.2481, 0.1647, 0.0830, 0.0030, -0.0755, -0.1524, -0.2278, -0.3016, -0.3740,
        -0.1207,
    ];
    for _jump in 0..3 {
        let mut horiz = 0.612;
        for (idx, &dy) in dy_curve.iter().enumerate() {
            t += Duration::from_millis(50);
            if idx > 0 {
                horiz = horiz * 0.91 + 0.026;
            }
            x += horiz;
            y = if idx == dy_curve.len() - 1 {
                64.0
            } else {
                y + dy
            };
            let on_ground = idx == dy_curve.len() - 1;
            let res = ac.check_move(&cfg, pos_move(x, y, 0.0, on_ground), t);
            assert!(
                res.is_none(),
                "normal sprint-jump tick {idx} should not flag: {res:?}"
            );
        }
    }
}

#[test]
fn vl_decay_reduces_violation_level() {
    let mut cfg = enabled_cfg();
    cfg.vl_decay_secs = 10;
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);

    let v = ac
        .check_move(
            &cfg,
            MovePacket {
                pos: None,
                rot: Some((0.0, 91.0)),
                on_ground: true,
            },
            base,
        )
        .unwrap();
    assert_eq!(v.vl, 5);

    // After 35 seconds, 3 VL should decay (5 -> 2).
    let later = base + Duration::from_secs(35);
    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: None,
                rot: Some((0.0, 0.0)),
                on_ground: true,
            },
            later,
        )
        .is_none()
    );
    assert_eq!(ac.vl(), 2);
}

#[test]
fn protocol_on_ground_bit_and_cb_position_layouts() {
    // 1.21.1 (767): plain bool byte.
    assert!(!parse_on_ground(0x00, p::V1_21));
    assert!(parse_on_ground(0x01, p::V1_21));
    // 1.21.2 (768): flags byte (bit 0 = on_ground, bit 1 = horizontal_collision).
    assert!(!parse_on_ground(0x02, p::V1_21_2));
    assert!(parse_on_ground(0x03, p::V1_21_2));

    // 1.20.2-1.21.1 cb_position layout: x, y, z, yaw, pitch, flags(u8), teleport_id(varint)
    let mut old = Vec::new();
    old.extend_from_slice(&10.0f64.to_be_bytes());
    old.extend_from_slice(&70.0f64.to_be_bytes());
    old.extend_from_slice(&(-5.0f64).to_be_bytes());
    old.extend_from_slice(&0.0f32.to_be_bytes());
    old.extend_from_slice(&0.0f32.to_be_bytes());
    old.push(0x02); // rel_y = true
    old.push(1); // teleport_id = 1
    let parsed = parse_cb_position(&old, p::V1_21).unwrap();
    assert_eq!((parsed.x, parsed.y, parsed.z), (10.0, 70.0, -5.0));
    assert!(!parsed.rel_x && parsed.rel_y && !parsed.rel_z);

    // 1.21.2+ cb_position layout: teleport_id(varint), x, y, z, dx, dy, dz, yaw, pitch, flags(u32)
    let mut modern = Vec::new();
    modern.push(7); // teleport_id = 7
    modern.extend_from_slice(&12.5f64.to_be_bytes());
    modern.extend_from_slice(&64.0f64.to_be_bytes());
    modern.extend_from_slice(&3.5f64.to_be_bytes());
    modern.extend_from_slice(&0.0f64.to_be_bytes());
    modern.extend_from_slice(&0.0f64.to_be_bytes());
    modern.extend_from_slice(&0.0f64.to_be_bytes());
    modern.extend_from_slice(&0.0f32.to_be_bytes());
    modern.extend_from_slice(&0.0f32.to_be_bytes());
    modern.extend_from_slice(&0x05u32.to_be_bytes()); // rel_x & rel_z
    let parsed = parse_cb_position(&modern, p::V1_21_2).unwrap();
    assert_eq!((parsed.x, parsed.y, parsed.z), (12.5, 64.0, 3.5));
    assert!(parsed.rel_x && !parsed.rel_y && parsed.rel_z);
}

#[test]
fn flags_stationary_hover_antikick_bobbing_and_ground_spoof_climb() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let after_grace = base + Duration::from_secs(5);

    // 1. Stationary mid-air hover (MoveGround with pos=None, on_ground=false)
    let mut ac = AntiCheatState::new(base);
    let mut flagged = false;
    for i in 0..16u64 {
        let t = after_grace + Duration::from_millis(50 * i);
        if let Some(v) = ac.check_move(
            &cfg,
            MovePacket {
                pos: None,
                rot: None,
                on_ground: false,
            },
            t,
        ) {
            assert_eq!(v.check, "fly");
            flagged = true;
            break;
        }
    }
    assert!(flagged, "stationary mid-air hover should flag fly");

    // 2. Anti-kick slow-glide bobbing (dy = -0.07)
    let mut ac = AntiCheatState::new(base);
    let mut y = 80.0;
    let mut flagged = false;
    for i in 0..18u64 {
        let t = after_grace + Duration::from_millis(50 * i);
        y -= 0.07;
        if let Some(v) = ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, y, 0.0)),
                rot: None,
                on_ground: false,
            },
            t,
        ) {
            assert_eq!(v.check, "fly");
            flagged = true;
            break;
        }
    }
    assert!(flagged, "anti-kick slow-glide fly should flag fly");

    // 3. Ground-spoofed vertical climb fallback to fly when step is disabled (on_ground = true, dy = 0.8)
    let mut fly_only_cfg = enabled_cfg();
    fly_only_cfg.step = false;
    let mut ac = AntiCheatState::new(base);
    assert!(
        ac.check_move(
            &fly_only_cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: None,
                on_ground: true,
            },
            after_grace,
        )
        .is_none()
    );
    let v = ac
        .check_move(
            &fly_only_cfg,
            MovePacket {
                pos: Some((0.0, 64.8, 0.0)),
                rot: None,
                on_ground: true,
            },
            after_grace + Duration::from_millis(50),
        )
        .expect("ground-spoofed climb should flag fly when step is disabled");
    assert_eq!(v.check, "fly");
}

#[test]
fn flags_sustained_speed_clicktp_and_blink() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let after_grace = base + Duration::from_secs(5);

    // 1. Sustained speed hack (0.70 blocks/tick, below single-tick 0.95 spike)
    let mut ac = AntiCheatState::new(base);
    let mut x = 0.0;
    let mut flagged = false;
    for i in 0..12u64 {
        let t = after_grace + Duration::from_millis(50 * i);
        x += 0.70;
        if let Some(v) = ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((x, 64.0, 0.0)),
                rot: None,
                on_ground: true,
            },
            t,
        ) {
            assert_eq!(v.check, "speed");
            flagged = true;
            break;
        }
    }
    assert!(flagged, "sustained 0.70 b/tick speed should flag speed");

    // 2. ClickTP (10 blocks in 1 tick without server teleport)
    let mut ac = AntiCheatState::new(base);
    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: None,
                on_ground: true,
            },
            after_grace,
        )
        .is_none()
    );
    let v = ac
        .check_move(
            &cfg,
            MovePacket {
                pos: Some((10.0, 64.0, 0.0)),
                rot: None,
                on_ground: true,
            },
            after_grace + Duration::from_millis(50),
        )
        .expect("10-block single-tick jump should flag clicktp");
    assert_eq!(v.check, "clicktp");

    // 3. Blink (1s silence gap followed by rapid burst covering > 3 blocks; timer disabled here to isolate blink)
    let mut blink_cfg = enabled_cfg();
    blink_cfg.timer = false;
    let mut ac = AntiCheatState::new(base);
    assert!(
        ac.check_move(
            &blink_cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: None,
                on_ground: true,
            },
            after_grace,
        )
        .is_none()
    );
    let after_gap = after_grace + Duration::from_secs(1);
    let mut bx = 0.0;
    let mut blink_flagged = false;
    for i in 0..12u64 {
        bx += 0.35;
        if let Some(v) = ac.check_move(
            &blink_cfg,
            MovePacket {
                pos: Some((bx, 64.0, 0.0)),
                rot: None,
                on_ground: true,
            },
            after_gap + Duration::from_millis(5 * i),
        ) {
            assert_eq!(v.check, "blink");
            blink_flagged = true;
            break;
        }
    }
    assert!(
        blink_flagged,
        "1s gap + rapid distance burst should flag blink"
    );
}

#[test]
fn grim_timer_balance_catches_115x_and_blink_flush_allows_jitter() {
    let mut cfg = enabled_cfg();
    cfg.blink = false;
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    // 1. Brief symmetric network jitter (90ms then 10ms) and steady 50ms never flag.
    let jitter_pattern = [50, 90, 10, 50, 75, 25, 50, 110, 5, 50, 50, 50];
    for &dt in &jitter_pattern {
        t += Duration::from_millis(dt);
        assert!(
            ac.check_move(
                &cfg,
                MovePacket {
                    pos: None,
                    rot: None,
                    on_ground: true,
                },
                t,
            )
            .is_none(),
            "brief jitter dt={dt}ms should not flag timer"
        );
    }

    // 2. 1.15x timer hack (~43ms per tick) flags timer cleanly.
    let mut ac_fast = AntiCheatState::new(base);
    let mut tf = after_join(base);
    let mut fast_flagged = false;
    for _ in 0..30 {
        tf += Duration::from_millis(43);
        if let Some(v) = ac_fast.check_move(
            &cfg,
            MovePacket {
                pos: None,
                rot: None,
                on_ground: true,
            },
            tf,
        ) {
            assert_eq!(v.check, "timer");
            fast_flagged = true;
            break;
        }
    }
    assert!(fast_flagged, "1.15x timer (43ms/tick) should flag timer");

    // 3. Blink packet flush after 2s silence is caught by TimerLimit (-120ms clamp).
    let mut ac_blink = AntiCheatState::new(base);
    let mut tb = after_join(base);
    assert!(
        ac_blink
            .check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), tb)
            .is_none()
    );
    // 2-second lag/blink pause -> balance clamped to -120ms, NOT -1950ms.
    tb += Duration::from_secs(2);
    let mut flush_flagged = false;
    for i in 0..10 {
        tb += Duration::from_millis(5);
        if let Some(v) = ac_blink.check_move(&cfg, pos_move(i as f64 * 0.2, 64.0, 0.0, true), tb) {
            assert_eq!(v.check, "timer");
            flush_flagged = true;
            break;
        }
    }
    assert!(
        flush_flagged,
        "Blink packet flush should be caught by TimerLimit balance clock"
    );
}

#[test]
fn grim_gravity_prediction_catches_airjump_and_allows_vanilla_jump() {
    let cfg = enabled_cfg();
    let base = Instant::now();

    // 1. Exact vanilla jump parabola passes with zero flags.
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    let mut y = 64.0;
    assert!(
        ac.check_move(&cfg, pos_move(0.0, y, 0.0, true), t)
            .is_none()
    );
    let mut dy = 0.42;
    for tick in 0..11 {
        t += Duration::from_millis(50);
        y += dy;
        let res = ac.check_move(&cfg, pos_move(0.0, y, 0.0, false), t);
        assert!(
            res.is_none(),
            "vanilla jump tick {tick} (dy={dy:.4}) should not flag: {res:?}"
        );
        dy = (dy - 0.08) * 0.98;
    }
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), t)
            .is_none()
    );

    // 2. Mid-air AirJump / HighJump after apex flags fly immediately.
    let mut ac_jump = AntiCheatState::new(base);
    let mut tj = after_join(base);
    assert!(
        ac_jump
            .check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), tj)
            .is_none()
    );
    let steps = [64.42, 64.7532, 65.0013, 65.42]; // sudden +0.4187 boost on air_tick 4!
    let mut flagged = false;
    for &ny in &steps {
        tj += Duration::from_millis(50);
        if let Some(v) = ac_jump.check_move(&cfg, pos_move(0.0, ny, 0.0, false), tj) {
            assert_eq!(v.check, "fly");
            flagged = true;
            break;
        }
    }
    assert!(flagged, "mid-air jump boost should flag fly");
}

#[test]
fn grim_air_drag_catches_bhop_strafe_at_045_blocks_per_tick() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    let mut x = 0.0;
    let mut y = 64.0;
    assert!(ac.check_move(&cfg, pos_move(x, y, 0.0, true), t).is_none());

    // Constant 0.45 b/tick in mid-air following a normal vertical parabola violates 0.91 air drag.
    let mut dy = 0.42;
    let mut flagged = false;
    for _ in 0..10 {
        t += Duration::from_millis(50);
        x += 0.45;
        y += dy;
        dy = (dy - 0.08) * 0.98;
        if let Some(v) = ac.check_move(&cfg, pos_move(x, y, 0.0, false), t) {
            assert_eq!(v.check, "speed");
            flagged = true;
            break;
        }
    }
    assert!(
        flagged,
        "constant 0.45 b/tick air-speed / bhop should flag speed"
    );
}

#[test]
fn grim_groundspoof_1_64_grid_detection() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    assert!(
        ac.check_move(&cfg, pos_move(0.0, 70.0, 0.0, false), t)
            .is_none()
    );
    // Landing on a valid 1/64 grid boundary (slab at 69.5, carpet at 69.0625) passes.
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 69.5, 0.0, true), t)
            .is_none()
    );
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 69.0625, 0.0, true), t)
            .is_none()
    );

    // Moving downward with on_ground = true on an off-1/64 Y (68.73) flags nofall (groundspoof).
    t += Duration::from_millis(50);
    let v = ac
        .check_move(&cfg, pos_move(0.0, 68.73, 0.0, true), t)
        .expect("off-1/64-grid downward on_ground should flag nofall");
    assert_eq!(v.check, "nofall");
    assert!(v.detail.contains("groundspoof"));
}

#[test]
fn setback_cb_position_roundtrip_and_teleport_confirm_absorption() {
    // 1. Round-trip encode_cb_position for 1.20.2–1.21.1 and 1.21.2+.
    for proto in [p::V1_21, p::V1_21_2] {
        let tid = SETBACK_TELEPORT_ID_BASE + 7;
        let pkt = encode_cb_position(0x40, proto, 12.5, 64.0, -8.25, 90.0, -15.0, tid);
        assert_eq!(pkt.id, 0x40);
        let parsed = parse_cb_position(&pkt.data, proto).unwrap();
        assert_eq!((parsed.x, parsed.y, parsed.z), (12.5, 64.0, -8.25));
        assert!(!parsed.rel_x && !parsed.rel_y && !parsed.rel_z);
        assert_eq!(parse_cb_position_teleport_id(&pkt.data, proto), Some(tid));
    }

    // 2. ClickTP triggers setback to last_valid_pos, and teleport_confirm absorbs the setback ID.
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    cfg.setback = true;
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((1.0, 64.0, 2.0)),
                rot: Some((45.0, 10.0)),
                on_ground: true,
            },
            t,
        )
        .is_none()
    );
    t += Duration::from_millis(50);
    let v = ac
        .check_move(&cfg, pos_move(20.0, 64.0, 2.0, true), t)
        .expect("ClickTP should flag");
    assert_eq!(v.check, "clicktp");
    let sb = v.setback.expect("setback should be issued");
    assert_eq!((sb.x, sb.y, sb.z), (1.0, 64.0, 2.0));
    assert_eq!((sb.yaw, sb.pitch), (45.0, 10.0));
    assert_eq!(sb.teleport_id, SETBACK_TELEPORT_ID_BASE);

    // Confirming the setback teleport ID is absorbed (returns true).
    assert!(ac.on_teleport_confirm(Some(sb.teleport_id), t));
    // Duplicate or backend teleport ID is NOT absorbed (returns false).
    assert!(!ac.on_teleport_confirm(Some(sb.teleport_id), t));
    assert!(!ac.on_teleport_confirm(Some(1), t));
}

#[test]
fn highjump_takeoff_and_height_detection() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();
    let mut t = after_join(base);

    // 1. Impossible jump takeoff (dy = 0.85 > 0.65) flags highjump + setback.
    let mut ac = AntiCheatState::new(base);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), t)
            .is_none()
    );
    t += Duration::from_millis(50);
    let v = ac
        .check_move(&cfg, pos_move(0.0, 64.85, 0.0, false), t)
        .expect("dy=0.85 takeoff should flag highjump");
    assert_eq!(v.check, "highjump");
    assert_eq!(v.vl, 3);
    assert!(v.setback.is_some());

    // 2. Jump Boost II takeoff (dy = 0.62) passes cleanly.
    let mut ac_jb = AntiCheatState::new(base);
    let mut tj = after_join(base);
    assert!(
        ac_jb
            .check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), tj)
            .is_none()
    );
    tj += Duration::from_millis(50);
    assert!(
        ac_jb
            .check_move(&cfg, pos_move(0.0, 64.62, 0.0, false), tj)
            .is_none()
    );

    // 3. Mid-air height > 2.65 above launch_y flags highjump (isolate from fly/spider).
    let mut hj_cfg = cfg.clone();
    hj_cfg.fly = false;
    hj_cfg.spider = false;
    let mut ac_h = AntiCheatState::new(base);
    let mut th = after_join(base);
    assert!(
        ac_h.check_move(&hj_cfg, pos_move(0.0, 64.0, 0.0, true), th)
            .is_none()
    );
    let mut y = 64.0;
    let mut flagged = false;
    for _ in 0..8 {
        th += Duration::from_millis(50);
        y += 0.40;
        if let Some(v) = ac_h.check_move(&hj_cfg, pos_move(0.0, y, 0.0, false), th) {
            assert_eq!(v.check, "highjump");
            assert!(v.setback.is_some());
            flagged = true;
            break;
        }
    }
    assert!(flagged, "exceeding 2.65 blocks height should flag highjump");
}

#[test]
fn step_detection_and_vanilla_step_allowed() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();
    let mut t = after_join(base);
    let mut ac = AntiCheatState::new(base);

    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), t)
            .is_none()
    );
    // Vanilla 0.5-block slab step passes.
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(&cfg, pos_move(0.2, 64.5, 0.0, true), t)
            .is_none()
    );
    // Vanilla 0.6-block max step passes.
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(&cfg, pos_move(0.4, 65.1, 0.0, true), t)
            .is_none()
    );
    // 0.75-block instant ground step flags "step" (+2 VL + setback).
    t += Duration::from_millis(50);
    let v = ac
        .check_move(&cfg, pos_move(0.6, 65.85, 0.0, true), t)
        .expect("dy=0.75 ground step should flag step");
    assert_eq!(v.check, "step");
    assert_eq!(v.vl, 2);
    assert!(v.setback.is_some());
}

#[test]
fn spider_wall_climb_detected_and_vanilla_ladder_allowed() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();

    // 1. Vanilla ladder climb (dy = 0.1176) never flags spider.
    let mut ac_ladder = AntiCheatState::new(base);
    let mut tl = after_join(base);
    let mut yl = 64.0;
    assert!(
        ac_ladder
            .check_move(&cfg, pos_move(0.0, yl, 0.0, true), tl)
            .is_none()
    );
    // Disable fly here only to confirm spider itself never flags on 0.1176 ladder climb.
    let mut ladder_cfg = cfg.clone();
    ladder_cfg.fly = false;
    for _ in 0..20 {
        tl += Duration::from_millis(50);
        yl += 0.1176;
        assert!(
            ac_ladder
                .check_move(&ladder_cfg, pos_move(0.0, yl, 0.0, false), tl)
                .is_none()
        );
    }

    // 2. Spider wall climb (dy = 0.20, horiz = 0.0) flags spider on tick 6 with setback.
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    let mut y = 64.0;
    assert!(
        ac.check_move(&cfg, pos_move(0.0, y, 0.0, true), t)
            .is_none()
    );
    let mut flagged = false;
    for _ in 0..8 {
        t += Duration::from_millis(50);
        y += 0.20;
        if let Some(v) = ac.check_move(&cfg, pos_move(0.0, y, 0.0, false), t) {
            assert_eq!(v.check, "spider");
            assert_eq!(v.vl, 2);
            assert!(v.setback.is_some());
            flagged = true;
            break;
        }
    }
    assert!(
        flagged,
        "sustained 0.20 b/tick wall climb should flag spider"
    );
}

#[test]
fn reach_detection_creative_exempt_and_lag_compensation() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();
    let t = after_join(base);
    let mut ac = AntiCheatState::new(base);

    // Player at (0, 64, 0) facing +Z (yaw = 0, pitch = 0).
    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: Some((0.0, 0.0)),
                on_ground: true,
            },
            t,
        )
        .is_none()
    );

    // Unknown entity skips cleanly.
    assert!(ac.check_attack(&cfg, 999, 0, t).is_none());

    // Spawn player entity 10 (type 128 on 1.21.1) at (0, 64, 3.0) -> valid hit.
    ac.on_entity_spawn(10, 128, 0.0, 64.0, 3.0, p::V1_21, t);
    assert!(ac.check_attack(&cfg, 10, 0, t).is_none());

    // Spawn player entity 11 at (0, 64, 5.5) -> eye-to-AABB dist = 5.1 > 3.5 -> flags reach.
    ac.on_entity_spawn(11, 128, 0.0, 64.0, 5.5, p::V1_21, t);
    let v = ac
        .check_attack(&cfg, 11, 0, t)
        .expect("5.1b attack should flag reach");
    assert_eq!(v.check, "reach");
    assert_eq!(v.vl, 3);
    assert!(v.setback.is_none());

    // Creative mode (gamemode = 1) is exempt from reach.
    ac.on_gamemode(1, t);
    assert!(ac.check_attack(&cfg, 11, 0, t).is_none());
    ac.on_gamemode(0, t);

    // Ping-windowed lag compensation: entity 12 starts at z=3.0 (in range), then moves away to z=5.5
    // 100ms later. Attacking 200ms after spawn with 150ms ping (window 300ms) sees z=3.0 -> valid hit!
    let t_lag = t + Duration::from_millis(200);
    ac.on_entity_spawn(12, 128, 0.0, 64.0, 3.0, p::V1_21, t_lag);
    ac.on_entity_rel_move(12, 0.0, 0.0, 1.5, t_lag + Duration::from_millis(50));
    ac.on_entity_rel_move(12, 0.0, 0.0, 1.0, t_lag + Duration::from_millis(100));
    assert!(
        ac.check_attack(&cfg, 12, 150, t_lag + Duration::from_millis(200))
            .is_none(),
        "lag-compensated entity still has an in-range position within ping+150ms window"
    );
    // Once more than ping+150ms has passed since moving out of range -> flags reach.
    let v = ac
        .check_attack(&cfg, 12, 150, t_lag + Duration::from_millis(450))
        .expect("once all in-range positions age out of the ping window, reach should flag");
    assert_eq!(v.check, "reach");
}

#[test]
fn killaura_multi_aura_and_back_attack() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();
    let t = after_join(base);

    // 1. Multi-aura: attacking 3 distinct entities within 100ms twice within 5s flags killaura (+4 VL).
    let mut ac = AntiCheatState::new(base);
    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: Some((0.0, 0.0)),
                on_ground: true,
            },
            t,
        )
        .is_none()
    );
    ac.on_entity_spawn(1, 128, 0.0, 64.0, 2.0, p::V1_21, t);
    ac.on_entity_spawn(2, 128, 0.1, 64.0, 2.2, p::V1_21, t);
    ac.on_entity_spawn(3, 128, -0.1, 64.0, 2.1, p::V1_21, t);

    // First 3-target burst is buffered.
    assert!(ac.check_attack(&cfg, 1, 0, t).is_none());
    assert!(
        ac.check_attack(&cfg, 2, 0, t + Duration::from_millis(20))
            .is_none()
    );
    assert!(
        ac.check_attack(&cfg, 3, 0, t + Duration::from_millis(40))
            .is_none(),
        "first multi-aura burst should be buffered"
    );
    // Second 3-target burst within 5s flags killaura.
    let t2 = t + Duration::from_secs(1);
    assert!(ac.check_attack(&cfg, 1, 0, t2).is_none());
    assert!(
        ac.check_attack(&cfg, 2, 0, t2 + Duration::from_millis(20))
            .is_none()
    );
    let v = ac
        .check_attack(&cfg, 3, 0, t2 + Duration::from_millis(40))
        .expect("2nd 3-target burst within 5s should flag killaura");
    assert_eq!(v.check, "killaura");
    assert_eq!(v.vl, 4);
    assert!(v.setback.is_none());

    // 2. Back-attack aura: player facing +Z attacks entity at z = -2.5 (behind player).
    let mut ac2 = AntiCheatState::new(base);
    assert!(
        ac2.check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: Some((0.0, 0.0)),
                on_ground: true,
            },
            t,
        )
        .is_none()
    );
    ac2.on_entity_spawn(20, 128, 0.0, 64.0, -2.5, p::V1_21, t);
    let v = ac2
        .check_attack(&cfg, 20, 0, t)
        .expect("attacking entity behind back should flag killaura");
    assert_eq!(v.check, "killaura");
    assert_eq!(v.vl, 3);
    assert!(v.detail.contains("back-attack"));
}

#[test]
fn hitboxes_ray_miss_vs_valid_aim() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();
    let t = after_join(base);
    let mut ac = AntiCheatState::new(base);

    // Player at (0, 64, 0) facing +Z (yaw = 0, pitch = 0).
    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: Some((0.0, 0.0)),
                on_ground: true,
            },
            t,
        )
        .is_none()
    );
    // Entity off to the side at (2.0, 64.0, 2.0): in front (dot > 0), within reach (~2.2b),
    // but the +Z look ray misses its expanded AABB [1.25..2.75].
    ac.on_entity_spawn(30, 128, 2.0, 64.0, 2.0, p::V1_21, t);
    let v = ac
        .check_attack(&cfg, 30, 0, t)
        .expect("ray missing expanded hitbox should flag hitboxes");
    assert_eq!(v.check, "hitboxes");
    assert_eq!(v.vl, 3);
    assert!(v.setback.is_none());

    // Turn toward (2.0, 64.0, 2.0) (yaw = -45 deg faces +X/+Z) -> valid hit!
    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: None,
                rot: Some((-45.0, 0.0)),
                on_ground: true,
            },
            t + Duration::from_millis(50),
        )
        .is_none()
    );
    assert!(
        ac.check_attack(&cfg, 30, 0, t + Duration::from_millis(50))
            .is_none(),
        "aiming directly at target should pass hitboxes"
    );
}

#[test]
fn entity_packet_parsers_roundtrip() {
    // spawn_entity
    let mut w = Writer::new();
    w.varint(77)
        .bytes(&[0u8; 16])
        .varint(128)
        .bytes(&1.5f64.to_be_bytes())
        .bytes(&64.0f64.to_be_bytes())
        .bytes(&(-3.25f64).to_be_bytes());
    assert_eq!(
        parse_cb_spawn_entity(&w.0),
        Some((77, 128, 1.5, 64.0, -3.25))
    );

    // rel_entity_move
    let mut w = Writer::new();
    w.varint(77)
        .bytes(&2048i16.to_be_bytes())
        .bytes(&0i16.to_be_bytes())
        .bytes(&(-4096i16).to_be_bytes())
        .bool(true);
    assert_eq!(parse_cb_entity_rel_move(&w.0), Some((77, 0.5, 0.0, -1.0)));

    // entity_teleport (< 1.21.2)
    let mut w = Writer::new();
    w.varint(77)
        .bytes(&10.0f64.to_be_bytes())
        .bytes(&70.0f64.to_be_bytes())
        .bytes(&20.0f64.to_be_bytes())
        .bytes(&[0, 0, 1]);
    let (eid, sp) = parse_cb_entity_teleport(&w.0, p::V1_21).unwrap();
    assert_eq!(eid, 77);
    assert_eq!((sp.x, sp.y, sp.z), (10.0, 70.0, 20.0));
    assert!(!sp.rel_x && !sp.rel_y && !sp.rel_z);

    // entity_teleport (>= 1.21.2 with rel_x)
    let mut w = Writer::new();
    w.varint(77)
        .bytes(&2.0f64.to_be_bytes())
        .bytes(&70.0f64.to_be_bytes())
        .bytes(&20.0f64.to_be_bytes())
        .bytes(&0.0f64.to_be_bytes())
        .bytes(&0.0f64.to_be_bytes())
        .bytes(&0.0f64.to_be_bytes())
        .bytes(&0.0f32.to_be_bytes())
        .bytes(&0.0f32.to_be_bytes())
        .bytes(&0x01u32.to_be_bytes())
        .bool(true);
    let (eid, sp) = parse_cb_entity_teleport(&w.0, p::V1_21_2).unwrap();
    assert_eq!(eid, 77);
    assert!(sp.rel_x && !sp.rel_y && !sp.rel_z);

    // entity_position_sync
    let mut w = Writer::new();
    w.varint(77)
        .bytes(&5.0f64.to_be_bytes())
        .bytes(&65.0f64.to_be_bytes())
        .bytes(&6.0f64.to_be_bytes());
    assert_eq!(
        parse_cb_entity_position_sync(&w.0),
        Some((77, 5.0, 65.0, 6.0))
    );

    // remove_entities
    let mut w = Writer::new();
    w.varint(2).varint(77).varint(78);
    assert_eq!(parse_cb_remove_entities(&w.0), Some(vec![77, 78]));

    // interact attack (pre-26.1) vs interact right-click
    let mut w = Writer::new();
    w.varint(77).varint(1).bool(false);
    assert_eq!(parse_sb_interact_attack(&w.0, p::V1_21), Some(77));
    assert_eq!(parse_sb_interact_attack(&w.0, p::V26_1), None);

    let mut w = Writer::new();
    w.varint(77).varint(0).varint(0).bool(false);
    assert_eq!(parse_sb_interact_attack(&w.0, p::V1_21), None);

    // 26.1+ attack
    let mut w = Writer::new();
    w.varint(77);
    assert_eq!(parse_sb_attack(&w.0), Some(77));

    // 26.3 respawn gamemode (VarInt)
    let mut w = Writer::new();
    w.varint(0)
        .string("minecraft:overworld")
        .bytes(&0i64.to_be_bytes())
        .varint(1);
    assert_eq!(parse_cb_respawn_gamemode(&w.0, p::V26_3), Some(1));
}
