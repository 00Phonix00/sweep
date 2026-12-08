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
        .load_bytes("ac_cancel.wasm", &cancel_wasm, proxy.as_ref())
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
    assert_no_packet(&mut player).await;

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
