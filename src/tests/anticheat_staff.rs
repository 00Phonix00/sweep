use std::time::Duration;

use serde_json::json;
use tokio::sync::mpsc;

use super::helpers::*;
use crate::anticheat::AntiCheatConfig;
use crate::auth;
use crate::console::{self, Outcome};
use crate::perms::Node;
use crate::plugins::{Host, Plugins};
use crate::protocol::{Packet, Writer};
use crate::versions;

fn bad_pitch_packet(ids: &versions::Ids, pitch: f32) -> Packet {
    let mut w = Writer::new();
    w.bytes(&0.0f64.to_be_bytes())
        .bytes(&64.0f64.to_be_bytes())
        .bytes(&0.0f64.to_be_bytes())
        .bytes(&0.0f32.to_be_bytes())
        .bytes(&pitch.to_be_bytes())
        .bytes(&[1u8]);
    w.packet(ids.play_sb_move_pos_rot)
}

#[tokio::test]
async fn anticheat_punish_commands_kicks_client_and_writes_jsonl_log() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let lobby = fake_backend("lobby", ev_tx).await;
    let ac_cfg = AntiCheatConfig {
        enabled: true,
        action: "alert".into(),
        vl_kick: 5,
        punish_commands: vec!["kick <player> &cPunished for <check> (VL <vl>) on <server>".into()],
        log_file: "logs/anticheat.log".into(),
        ..Default::default()
    };
    let (addr, proxy, dir) = start_proxy_with(
        ProxyOpts {
            anticheat: ac_cfg,
            ..Default::default()
        },
        &[("lobby", lobby)],
    )
    .await;

    let (mut cheater, _) = join_as(addr, "PunishTarget", "localhost", None).await;
    let ids = versions::ids(PROTO).unwrap();

    // Impossible pitch (+5 VL >= vl_kick=5) triggers punish_commands -> console::execute kick.
    cheater.send(&bad_pitch_packet(&ids, 95.0)).await.unwrap();

    let kick = read_until(&mut cheater, ids.play_cb_disconnect).await;
    assert!(
        contains(&kick.data, "bad_packets")
            && contains(&kick.data, "VL 5")
            && contains(&kick.data, "lobby"),
        "expected disconnect from punish_commands with expanded placeholders"
    );

    let rendered = proxy.metrics.render(proxy.as_ref());
    assert!(
        rendered.contains(r#"sweep_anticheat_punishments_total{check="bad_packets"} 1"#),
        "metrics should record punishment: {rendered}"
    );

    // Wait briefly for the background JSONL log writer to flush.
    let log_path = dir.path().join("logs").join("anticheat.log");
    let mut content = String::new();
    for _ in 0..40 {
        if let Ok(s) = std::fs::read_to_string(&log_path)
            && !s.is_empty()
        {
            content = s;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let first_line = content
        .lines()
        .next()
        .expect("anticheat.log should contain a JSON line");
    let record: serde_json::Value = serde_json::from_str(first_line).unwrap();
    assert_eq!(record["name"], "PunishTarget");
    assert_eq!(record["server"], "lobby");
    assert_eq!(record["check"], "bad_packets");
    assert_eq!(record["vl"], 5);
    assert!(record["time"].as_str().unwrap().ends_with('Z'));
}

#[tokio::test]
async fn anticheat_staff_commands_exempt_reset_and_alerts_toggle() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let lobby = fake_backend("lobby", ev_tx).await;
    let ac_cfg = AntiCheatConfig {
        enabled: true,
        action: "alert".into(),
        alert_cooldown_ms: 0,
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

    let (mut staff, _) = join_as(addr, "StaffMod", "localhost", None).await;
    let staff_uuid = auth::offline_uuid("StaffMod");
    for perm in [
        "sweep.anticheat.alerts",
        "sweep.anticheat.bypass",
        "sweep.command.anticheat",
    ] {
        proxy
            .perms
            .set_user_node(staff_uuid, Node::new(perm))
            .await
            .unwrap();
    }
    proxy.bump_perm_epoch();

    let (mut suspect, _) = join_as(addr, "Suspect", "localhost", None).await;
    let ids = versions::ids(PROTO).unwrap();

    // 1. Suspect flags bad_packets -> Staff receives hoverable/clickable alert mentioning /server lobby.
    suspect.send(&bad_pitch_packet(&ids, 95.0)).await.unwrap();
    let alert = read_until(&mut staff, ids.play_cb_system_chat).await;
    assert!(
        contains(&alert.data, "Suspect")
            && contains(&alert.data, "bad_packets")
            && contains(&alert.data, "/server lobby"),
        "expected rich alert with click command /server lobby"
    );

    // 2. Console `/ac info`, `/ac top`, `/ac checks`.
    let Outcome::Lines(info_lines) = console::execute(&proxy, "ac info Suspect").await else {
        panic!("expected lines");
    };
    let info_text = info_lines.join("\n");
    assert!(info_text.contains("Total VL: 5"), "got: {info_text}");
    assert!(info_text.contains("bad_packets=5"), "got: {info_text}");

    let Outcome::Lines(top_lines) = console::execute(&proxy, "ac top").await else {
        panic!("expected lines");
    };
    assert!(
        top_lines
            .iter()
            .any(|l| l.contains("Suspect") && l.contains("VL 5")),
        "top should include Suspect: {top_lines:?}"
    );

    let Outcome::Lines(checks_lines) = console::execute(&proxy, "anticheat checks").await else {
        panic!("expected lines");
    };
    assert!(checks_lines.iter().any(|l| l.contains("bad_packets")));

    // 3. Staff runs `/ac alerts` in-game to mute alerts, then Suspect flags again -> no alert.
    command(&mut staff, "ac alerts").await;
    let reply = read_until(&mut staff, ids.play_cb_system_chat).await;
    assert!(contains(&reply.data, "disabled"));

    suspect.send(&bad_pitch_packet(&ids, 96.0)).await.unwrap();
    // Wait until VL reaches 10 on snapshot so we know the flag was processed.
    for _ in 0..40 {
        if proxy
            .ac_player_summary("Suspect")
            .is_some_and(|s| s.snapshot.total_vl >= 10)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_no_packet(&mut staff).await;

    // Re-enable alerts.
    command(&mut staff, "ac alerts").await;
    let reply = read_until(&mut staff, ids.play_cb_system_chat).await;
    assert!(contains(&reply.data, "enabled"));

    // 4. Exempt Suspect from bad_packets for 60s -> next bad_packets does NOT raise VL or alert.
    let Outcome::Lines(ex_lines) =
        console::execute(&proxy, "ac exempt Suspect 60 bad_packets").await
    else {
        panic!("expected lines");
    };
    assert!(ex_lines[0].contains("Exempted Suspect from bad_packets"));
    // Give control message a moment to reach the session.
    tokio::time::sleep(Duration::from_millis(40)).await;
    suspect.send(&bad_pitch_packet(&ids, 97.0)).await.unwrap();
    assert_no_packet(&mut staff).await;
    assert_eq!(
        proxy
            .ac_player_summary("Suspect")
            .unwrap()
            .snapshot
            .total_vl,
        10
    );

    // 5. Reset Suspect's VLs -> Total VL becomes 0.
    let Outcome::Lines(reset_lines) = console::execute(&proxy, "ac reset Suspect").await else {
        panic!("expected lines");
    };
    assert!(reset_lines[0].contains("Reset all anti-cheat VLs"));
    assert_eq!(
        proxy
            .ac_player_summary("Suspect")
            .unwrap()
            .snapshot
            .total_vl,
        0
    );
}

#[tokio::test]
async fn anticheat_alert_aggregation_emits_repeat_count() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let lobby = fake_backend("lobby", ev_tx).await;
    let ac_cfg = AntiCheatConfig {
        enabled: true,
        action: "alert".into(),
        alert_cooldown_ms: 150,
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

    let (mut staff, _) = join_as(addr, "AggStaff", "localhost", None).await;
    let staff_uuid = auth::offline_uuid("AggStaff");
    proxy
        .perms
        .set_user_node(staff_uuid, Node::new("sweep.anticheat.alerts"))
        .await
        .unwrap();
    proxy.bump_perm_epoch();

    let (mut spammer, _) = join_as(addr, "Spammer", "localhost", None).await;
    let ids = versions::ids(PROTO).unwrap();

    // Send 3 rapid flags within 150ms: 1st emits immediately, 2nd & 3rd are suppressed.
    spammer.send(&bad_pitch_packet(&ids, 95.0)).await.unwrap();
    spammer.send(&bad_pitch_packet(&ids, 96.0)).await.unwrap();
    spammer.send(&bad_pitch_packet(&ids, 97.0)).await.unwrap();

    let first = read_until(&mut staff, ids.play_cb_system_chat).await;
    assert!(contains(&first.data, "Spammer") && contains(&first.data, "bad_packets"));
    assert!(!contains(&first.data, "x2") && !contains(&first.data, "x3"));

    // Wait past cooldown, send 4th flag -> should emit aggregated "x3".
    tokio::time::sleep(Duration::from_millis(200)).await;
    spammer.send(&bad_pitch_packet(&ids, 98.0)).await.unwrap();

    let second = read_until(&mut staff, ids.play_cb_system_chat).await;
    assert!(
        contains(&second.data, "x3"),
        "expected aggregated repeat count x3 in second alert"
    );
}

#[tokio::test]
async fn anticheat_plugin_flag_cancel_and_host_ops() {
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

    // Load a plugin subscribed to `anticheat_flag` that cancels every flag.
    let cancel_wasm = wat_event_recorder_with_response(
        "ac_cancel",
        &["anticheat_flag"],
        Some(r#"{"cancel":true}"#),
    );
    let mut plugins = Plugins::none();
    plugins
        .load_bytes("ac_cancel.wasm", &cancel_wasm, proxy.clone())
        .unwrap();
    proxy.set_plugins(plugins);

    let (mut staff, _) = join_as(addr, "PlugStaff", "localhost", None).await;
    let staff_uuid = auth::offline_uuid("PlugStaff");
    proxy
        .perms
        .set_user_node(staff_uuid, Node::new("sweep.anticheat.alerts"))
        .await
        .unwrap();
    proxy.bump_perm_epoch();

    let (mut player, _) = join_as(addr, "CancelledPlayer", "localhost", None).await;
    let ids = versions::ids(PROTO).unwrap();

    // Would kick immediately if not cancelled by the plugin.
    player.send(&bad_pitch_packet(&ids, 95.0)).await.unwrap();

    let ev_str = wait_for_data(&proxy, "ac_cancel", "last_event").await;
    let ev_text = ev_str.as_str().unwrap();
    assert!(
        ev_text.contains("'event':'anticheat_flag'"),
        "got: {ev_text}"
    );
    assert!(ev_text.contains("'check':'bad_packets'"), "got: {ev_text}");
    assert!(ev_text.contains("'server':'lobby'"), "got: {ev_text}");

    // Staff received no alert and player was NOT kicked (still connected).
    assert_no_packet(&mut staff).await;
    assert_no_packet_except_ac_pings(&mut player, ids.play_cb_ping).await;

    // Test API 1.9 host ops directly via Host::call.
    assert_eq!(
        proxy.call(
            "ac_cancel",
            &json!({"op": "anticheat_info", "player": "OfflineNobody"})
        ),
        serde_json::Value::Null
    );
    let info = proxy.call(
        "ac_cancel",
        &json!({"op": "anticheat_info", "player": "CancelledPlayer"}),
    );
    assert_eq!(info["total"], 0);
    assert_eq!(info["exempt"], false);

    let ex = proxy.call(
        "ac_cancel",
        &json!({"op": "anticheat_exempt", "player": "CancelledPlayer", "seconds": 30, "check": "fly"}),
    );
    assert_eq!(ex, json!({"ok": true}));
    let info2 = proxy.call(
        "ac_cancel",
        &json!({"op": "anticheat_info", "player": "CancelledPlayer"}),
    );
    assert_eq!(info2["exempt"], true);

    let rst = proxy.call(
        "ac_cancel",
        &json!({"op": "anticheat_reset", "player": "CancelledPlayer"}),
    );
    assert_eq!(rst, json!({"ok": true}));
}

#[tokio::test]
async fn anticheat_plugin_cancel_rolls_back_vl_and_slow_plugin_hits_fuel_limit() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let lobby = fake_backend("lobby", ev_tx).await;
    let ac_cfg = AntiCheatConfig {
        enabled: true,
        action: "kick".into(),
        vl_kick: 10,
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

    // 1. Load a plugin that cancels anticheat_flag.
    let cancel_wasm = wat_event_recorder_with_response(
        "ac_cancel_rb",
        &["anticheat_flag"],
        Some(r#"{"cancel":true}"#),
    );
    let mut plugins = Plugins::none();
    plugins
        .load_bytes("ac_cancel_rb.wasm", &cancel_wasm, proxy.clone())
        .unwrap();
    proxy.set_plugins(plugins);

    let (mut player, _) = join_as(addr, "RollbackPlayer", "localhost", None).await;
    let ids = versions::ids(PROTO).unwrap();

    // Send bad_packets (+5 VL) while cancelling plugin is active.
    player.send(&bad_pitch_packet(&ids, 95.0)).await.unwrap();
    let _ = wait_for_data(&proxy, "ac_cancel_rb", "last_event").await;

    // Remove the cancelling plugin and trigger bad_packets again:
    // if VL was properly rolled back, VL is now 5 (< vl_kick=10), NOT 10 (no kick)!
    proxy.set_plugins(Plugins::none());
    player.send(&bad_pitch_packet(&ids, 96.0)).await.unwrap();
    for _ in 0..40 {
        if proxy
            .ac_player_summary("RollbackPlayer")
            .is_some_and(|s| s.snapshot.total_vl > 0)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let summary = proxy.ac_player_summary("RollbackPlayer").unwrap();
    assert_eq!(
        summary.snapshot.total_vl, 5,
        "cancelled flag must roll back VL inside AntiCheatState, not leave phantom VL"
    );

    // 2. Load a slow/infinite-loop plugin subscribed to `anticheat_flag` -> must trap at fuel
    //    limit without stalling the session, and the flag (5 + 5 = 10 >= vl_kick) still kicks!
    let manifest = r#"{"abi":1,"name":"ac_slow","version":"1.0","events":["anticheat_flag"]}"#;
    let slow_wat = format!(
        r#"
        (module
            (memory (export "memory") 1)
            (global $heap (mut i32) (i32.const 1024))
            (data (i32.const 16) "{m_esc}")
            (func (export "sweep_alloc") (param $len i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $heap))
                (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                (local.get $ptr)
            )
            (func (export "sweep_init") (result i64)
                (i64.or
                    (i64.shl (i64.const 16) (i64.const 32))
                    (i64.const {m_len})
                )
            )
            (func (export "sweep_event") (param i32 i32) (result i64)
                (loop $spin (br $spin))
                (i64.const 0)
            )
        )
        "#,
        m_esc = manifest.replace('\\', "\\\\").replace('"', "\\\""),
        m_len = manifest.len(),
    );
    let slow_wasm = wat::parse_str(&slow_wat).unwrap();
    let mut plugins2 = Plugins::none();
    plugins2
        .load_bytes("ac_slow.wasm", &slow_wasm, proxy.clone())
        .unwrap();
    proxy.set_plugins(plugins2);

    player.send(&bad_pitch_packet(&ids, 97.0)).await.unwrap();
    let kick = read_until(&mut player, ids.play_cb_disconnect).await;
    assert!(
        contains(&kick.data, "bad_packets"),
        "slow/out-of-fuel plugin must not stall session or block kick"
    );
}

#[tokio::test]
async fn anticheat_console_command_queue_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = crate::config::Config::load_or_create(&dir.path().join("sweep.toml")).unwrap();
    let perms = crate::perms::Permissions::open(&cfg.permissions, dir.path())
        .await
        .unwrap();
    let proxy = crate::session::Proxy::new(cfg, None, std::sync::Arc::new(perms)).unwrap();

    // Without spawning the background console consumer, queue accepts exactly capacity items.
    for i in 0..crate::session::CONSOLE_COMMAND_QUEUE_CAPACITY {
        assert!(
            proxy.enqueue_console_command(format!("alert msg-{i}")),
            "command #{i} should fit in bounded console queue"
        );
    }
    assert!(
        !proxy.enqueue_console_command("alert overflow".into()),
        "console command queue must reject overflow instead of growing unbounded"
    );
}

#[tokio::test]
async fn anticheat_seamless_switch_preserves_vl_and_maps_entity_ids() {
    use tokio::net::{TcpListener, TcpStream};

    async fn eid_backend(name: &'static str, entity_id: i32) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            loop {
                let (s, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let _ = run_eid_backend(s, name, entity_id).await;
                });
            }
        });
        addr
    }

    async fn run_eid_backend(
        s: TcpStream,
        name: &'static str,
        entity_id: i32,
    ) -> anyhow::Result<()> {
        use hmac::{Hmac, Mac};
        use sha2::Sha256;

        let mut c = crate::codec::Conn::new(s);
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

        // Identical registries on both backends so seamless switch stays screen-free.
        let mut w = Writer::new();
        w.string("sweep:server").bytes(name.as_bytes());
        c.send(&w.packet(0x01)).await?;
        c.send(&Packet::new(0x07, b"shared-registry".to_vec()))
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
        let mut login = Writer::new();
        login
            .bytes(&entity_id.to_be_bytes())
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
            .bytes(&[0u8]) // game_mode = survival
            .bytes(&[0xFFu8]) // previous_game_mode = -1
            .bool(false) // is_debug
            .bool(false) // is_flat
            .bool(false) // has_death_location
            .varint(0) // portal_cooldown
            .bool(false); // enforces_secure_chat

        if name == "alpha" {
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

            c.send(&login.packet(ids.play_cb_login)).await?;
        } else {
            c.send(&login.packet(ids.play_cb_login)).await?;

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
        }

        loop {
            let p = c.read().await?;
            if p.id == ids.play_sb_chat {
                let msg = p.reader().string(256).unwrap_or_default();
                let mut w = Writer::new();
                w.string(&format!("echo:{name}:{msg}")).bool(false);
                c.send(&w.packet(ids.play_cb_system_chat)).await?;
            }
        }
    }

    let srv_a = eid_backend("alpha", 10).await;
    let srv_b = eid_backend("beta", 50).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: true,
            anticheat: AntiCheatConfig {
                enabled: true,
                action: "alert".into(),
                ..Default::default()
            },
            ..Default::default()
        },
        &[("alpha", srv_a), ("beta", srv_b)],
    )
    .await;

    let ids = versions::ids(PROTO).unwrap();
    let (mut player, _) = join_as(addr, "Switcher", "localhost", None).await;
    // Wait for alpha's play_cb_login so world.dimension and entity_map (10) are established.
    let _ = read_until(&mut player, ids.play_cb_login).await;

    // 1. Flag bad_packets on alpha -> VL becomes 5.
    player.send(&bad_pitch_packet(&ids, 95.0)).await.unwrap();
    for _ in 0..40 {
        if proxy
            .ac_player_summary("Switcher")
            .is_some_and(|s| s.snapshot.total_vl == 5)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(
        proxy
            .ac_player_summary("Switcher")
            .unwrap()
            .snapshot
            .total_vl,
        5
    );

    // 2. Seamlessly switch to beta (entity_id 50 on backend, still 10 on client!).
    let _ = console::execute(&proxy, "send Switcher beta").await;
    let welcome = read_until(&mut player, ids.play_cb_system_chat).await;
    assert!(
        contains(&welcome.data, "welcome to beta")
            || contains(
                &read_until(&mut player, ids.play_cb_system_chat).await.data,
                "welcome to beta"
            )
    );

    // 3. Client sends entity_action with its own client entity_id (10):
    //    entity_map must map 10 -> 50 (beta's player id) so badpackets_action does NOT false-flag!
    let mut act = Writer::new();
    act.varint(10).varint(3).varint(0); // start_sprinting
    player
        .send(&act.packet(ids.play_sb_entity_action))
        .await
        .unwrap();

    // Sync via chat echo on beta.
    let mut chat = Writer::new();
    chat.string("sync-beta");
    player.send(&chat.packet(ids.play_sb_chat)).await.unwrap();
    let echo = read_until(&mut player, ids.play_cb_system_chat).await;
    assert!(contains(&echo.data, "echo:beta:sync-beta"));

    // VL persisted across switch (still 5) and no badpackets_action false flag occurred!
    let summary = proxy.ac_player_summary("Switcher").unwrap();
    assert_eq!(summary.server, "beta");
    assert_eq!(summary.snapshot.total_vl, 5);
    assert_eq!(summary.snapshot.check_vls.get("badpackets_action"), None);
}
