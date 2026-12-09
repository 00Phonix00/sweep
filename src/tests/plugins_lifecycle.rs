#![allow(unused_imports)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use hmac::{Hmac, Mac};
use sha2::Sha256;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use crate::codec::Conn;
use crate::config::{Config, Forwarding};
use crate::console::{self, Outcome};
use crate::perms::{Permissions, PermissionsConfig};
use crate::ping::{self, Status};
use crate::plugins::{Host, Plugins};
use crate::protocol::{Packet, Writer};
use crate::session::{self, Proxy};

use super::helpers::*;
use super::limbo_ping::controllable_limbo_backend;

fn wat_trapping_init_plugin() -> Vec<u8> {
    let src = r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 1)
            (func (export "sweep_alloc") (param $len i32) (result i32) (i32.const 16))
            (func (export "sweep_free") (param $ptr i32) (param $len i32))
            (func (export "sweep_init") (result i64) (unreachable))
            (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64) (i64.const 0))
        )
    "#;
    wat::parse_str(src).expect("valid trapping wat")
}

fn wat_timer_counter_and_hold_plugin(name: &str, hold_ms: u64) -> Vec<u8> {
    let manifest = format!(
        r#"{{"abi":1,"name":"{name}","version":"1.0.0","events":["timer","login","gui_close"]}}"#
    );
    let hold_resp = format!(r#"{{"hold":{hold_ms}}}"#);
    // On "timer", write {"op":"data_set","key":"ticks","value":"tick"} (or increment via in-memory counter).
    let tick_prefix = r#"{"op":"data_set","key":"ticks","value":"#;
    let tick_suffix = r#"}"#;
    let close_req = r#"{"op":"data_set","key":"gui_closed","value":true}"#;
    let src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 1)
            (global $heap (mut i32) (i32.const 4096))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 512) "{hold_esc}")
            (data (i32.const 1024) "{tpfx_esc}")
            (data (i32.const 1152) "{tsfx_esc}")
            (data (i32.const 1280) "{close_esc}")
            (func $pack (param $ptr i32) (param $len i32) (result i64)
                (i64.or
                    (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                    (i64.extend_i32_u (local.get $len))
                )
            )
            (func (export "sweep_alloc") (param $len i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $heap))
                (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                (local.get $ptr)
            )
            (func (export "sweep_free") (param $ptr i32) (param $len i32))
            (func (export "sweep_init") (result i64)
                (call $pack (i32.const 16) (i32.const {m_len}))
            )
            (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                (local $c i32)
                (local $out i32)
                ;; offset 10: 't' (116) = timer, 'l' (108) = login, 'g' (103) = gui_close
                (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 10))) (i32.const 116))
                    (then
                        (local.set $c (i32.add (i32.load (i32.const 3000)) (i32.const 1)))
                        (i32.store (i32.const 3000) (local.get $c))
                        (local.set $out (global.get $heap))
                        (global.set $heap (i32.add (local.get $out) (i32.const 128)))
                        (memory.copy (local.get $out) (i32.const 1024) (i32.const {tpfx_len}))
                        (i32.store8 (i32.add (local.get $out) (i32.const {tpfx_len})) (i32.add (i32.const 48) (local.get $c)))
                        (memory.copy (i32.add (local.get $out) (i32.const {tpfx_plus1})) (i32.const 1152) (i32.const {tsfx_len}))
                        (drop (call $host_call (local.get $out) (i32.const {t_total})))
                        (return (i64.const 0))
                    )
                )
                (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 10))) (i32.const 103))
                    (then
                        (drop (call $host_call (i32.const 1280) (i32.const {close_len})))
                        (return (i64.const 0))
                    )
                )
                (call $pack (i32.const 512) (i32.const {hold_len}))
            )
        )
        "#,
        m_esc = wat_escape(&manifest),
        m_len = manifest.len(),
        hold_esc = wat_escape(&hold_resp),
        hold_len = hold_resp.len(),
        tpfx_esc = wat_escape(tick_prefix),
        tpfx_len = tick_prefix.len(),
        tpfx_plus1 = tick_prefix.len() + 1,
        tsfx_esc = wat_escape(tick_suffix),
        tsfx_len = tick_suffix.len(),
        t_total = tick_prefix.len() + 1 + tick_suffix.len(),
        close_esc = wat_escape(close_req),
        close_len = close_req.len(),
    );
    wat::parse_str(&src).expect("valid timer/hold wat")
}

#[tokio::test]
async fn plugin_hot_reload_load_order_failure_recovery_and_permissions() {
    use crate::plugins::Host;

    let proto = 774;
    let ids = crate::versions::ids(proto).unwrap();
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend_proto("a", proto, ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
    std::fs::create_dir_all(proxy.plugins_dir()).unwrap();

    // Load 02_second.wasm first.
    let v1_second = wat_static_plugin(
        r#"{"abi":1,"name":"second","version":"1.0.0","events":["choose_server","command"],"commands":[{"name":"sec"}]}"#,
        Some(r#"{"server":"from_second","reply":"sec_v1"}"#),
        Some(r#"{"op":"data_set","key":"init_ran","value":"v1"}"#),
    );
    std::fs::write(proxy.plugins_dir().join("02_second.wasm"), &v1_second).unwrap();

    let Outcome::Lines(lines) = console::execute(&proxy, "plugin load 02_second.wasm").await else {
        panic!("expected lines");
    };
    assert!(lines[0].contains("Loaded plugin second 1.0.0"), "{lines:?}");

    // Path traversal or duplicate load or name clash must fail.
    let Outcome::Lines(bad_path) = console::execute(&proxy, "plugin load ../evil.wasm").await
    else {
        panic!("expected lines");
    };
    assert!(bad_path[0].starts_with("Error:"), "{bad_path:?}");
    let Outcome::Lines(dup_file) = console::execute(&proxy, "plugin load 02_second.wasm").await
    else {
        panic!("expected lines");
    };
    assert!(dup_file[0].starts_with("Error:"), "{dup_file:?}");

    let clash_wasm = wat_static_plugin(
        r#"{"abi":1,"name":"second","version":"9.9.9","events":[]}"#,
        None,
        None,
    );
    std::fs::write(proxy.plugins_dir().join("03_clash.wasm"), &clash_wasm).unwrap();
    let Outcome::Lines(dup_name) = console::execute(&proxy, "plugin load 03_clash.wasm").await
    else {
        panic!("expected lines");
    };
    assert!(dup_name[0].starts_with("Error:"), "{dup_name:?}");
    std::fs::remove_file(proxy.plugins_dir().join("03_clash.wasm")).unwrap();

    // Connect a player and verify command tree refresh when loading 01_first.wasm later.
    let mut c = join_proto(addr, "Tester", proto).await;

    let v1_first = wat_static_plugin(
        r#"{"abi":1,"name":"first","version":"1.0.0","events":["choose_server","command"],"commands":[{"name":"fst"}]}"#,
        Some(r#"{"server":"from_first","reply":"fst_v1"}"#),
        None,
    );
    std::fs::write(proxy.plugins_dir().join("01_first.wasm"), &v1_first).unwrap();

    let Outcome::Lines(lines) = console::execute(&proxy, "plugin load 01_first.wasm").await else {
        panic!("expected lines");
    };
    assert!(lines[0].contains("Loaded plugin first 1.0.0"), "{lines:?}");

    // Online client receives refreshed command tree containing `fst`.
    let refreshed_tree = expect(&mut c, ids.play_cb_commands).await;
    assert!(contains(&refreshed_tree.data, "fst"));

    // File-name order puts 01_first.wasm before 02_second.wasm so `first` wins `choose_server`.
    let choose = proxy
        .plugins()
        .dispatch(
            &crate::plugins::Event::ChooseServer {
                player: serde_json::json!({"name": "Tester"}),
                server: "a".into(),
            },
            proxy.clone(),
        )
        .await;
    assert_eq!(choose.server.as_deref(), Some("from_first"));

    // `plugin list` shows name, version, file, enabled/disabled, events.
    let Outcome::Lines(list_lines) = console::execute(&proxy, "plugin list").await else {
        panic!("expected lines");
    };
    let list_joined = list_lines.join("\n");
    assert!(
        list_joined
            .contains("first 1.0.0 (01_first.wasm) [enabled] events: choose_server, command"),
        "{list_joined}"
    );
    assert!(
        list_joined
            .contains("second 1.0.0 (02_second.wasm) [enabled] events: choose_server, command"),
        "{list_joined}"
    );

    // Reloading `second` with invalid bytes or trapping sweep_init keeps the old v1 instance.
    std::fs::write(proxy.plugins_dir().join("02_second.wasm"), b"not wasm").unwrap();
    let Outcome::Lines(err_corrupt) = console::execute(&proxy, "plugin reload second").await else {
        panic!("expected lines");
    };
    assert!(err_corrupt[0].starts_with("Error:"), "{err_corrupt:?}");

    std::fs::write(
        proxy.plugins_dir().join("02_second.wasm"),
        wat_trapping_init_plugin(),
    )
    .unwrap();
    let Outcome::Lines(err_trap) = console::execute(&proxy, "plugin reload second").await else {
        panic!("expected lines");
    };
    assert!(err_trap[0].starts_with("Error:"), "{err_trap:?}");

    // Old v1 instance is still serving `sec`.
    let Outcome::Lines(sec_old) = console::execute(&proxy, "sec").await else {
        panic!("expected lines");
    };
    assert_eq!(sec_old, vec!["sec_v1"]);

    // Reloading `second` with a valid v2 swaps the instance and runs the new sweep_init.
    let v2_second = wat_static_plugin(
        r#"{"abi":1,"name":"second","version":"2.0.0","events":["choose_server","command"],"commands":[{"name":"sec"}]}"#,
        Some(r#"{"server":"from_second_v2","reply":"sec_v2"}"#),
        Some(r#"{"op":"data_set","key":"init_ran","value":"v2"}"#),
    );
    std::fs::write(proxy.plugins_dir().join("02_second.wasm"), &v2_second).unwrap();
    let Outcome::Lines(ok_reload) = console::execute(&proxy, "plugin reload second").await else {
        panic!("expected lines");
    };
    assert!(
        ok_reload[0].contains("Reloaded plugin second 2.0.0"),
        "{ok_reload:?}"
    );
    assert_eq!(
        proxy.call(
            "second",
            &serde_json::json!({"op": "data_get", "key": "init_ran"}),
        ),
        serde_json::json!("v2")
    );
    let Outcome::Lines(sec_new) = console::execute(&proxy, "sec").await else {
        panic!("expected lines");
    };
    assert_eq!(sec_new, vec!["sec_v2"]);

    // `plugin reload all` reloads each plugin independently (one fails, one succeeds).
    let v2_first = wat_static_plugin(
        r#"{"abi":1,"name":"first","version":"2.0.0","events":["choose_server","command"],"commands":[{"name":"fst"}]}"#,
        Some(r#"{"server":"from_first_v2","reply":"fst_v2"}"#),
        None,
    );
    std::fs::write(proxy.plugins_dir().join("01_first.wasm"), &v2_first).unwrap();
    std::fs::write(
        proxy.plugins_dir().join("02_second.wasm"),
        wat_trapping_init_plugin(),
    )
    .unwrap();
    let Outcome::Lines(reload_all) = console::execute(&proxy, "plugin reload all").await else {
        panic!("expected lines");
    };
    assert_eq!(reload_all.len(), 2, "{reload_all:?}");
    assert!(
        reload_all[0].contains("Reloaded plugin first 2.0.0"),
        "{reload_all:?}"
    );
    assert!(
        reload_all[1].starts_with("Error: failed to reload second"),
        "{reload_all:?}"
    );

    let Outcome::Lines(fst_new) = console::execute(&proxy, "fst").await else {
        panic!("expected lines");
    };
    assert_eq!(fst_new, vec!["fst_v2"]);
    let Outcome::Lines(sec_still_v2) = console::execute(&proxy, "sec").await else {
        panic!("expected lines");
    };
    assert_eq!(sec_still_v2, vec!["sec_v2"]);

    // In-game `/plugin` command is gated by `sweep.command.plugin`.
    let mut w = Writer::new();
    w.string("plugin list");
    c.send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
        .await
        .unwrap();
    let denied = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(
        &denied.data,
        "You don't have permission to use this command."
    ));

    console::execute(
        &proxy,
        "perm user tester permission set sweep.command.plugin true",
    )
    .await;
    let mut w = Writer::new();
    w.string("plugin list");
    c.send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
        .await
        .unwrap();
    let allowed = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&allowed.data, "2 plugin(s) loaded"));

    // Tab suggestions for `plugin`.
    assert_eq!(
        crate::admin::plugin_suggestions(&proxy, &["re"]),
        vec!["reload".to_string()]
    );
    assert_eq!(
        crate::admin::plugin_suggestions(&proxy, &["reload", ""]),
        vec!["first".to_string(), "second".to_string(), "all".to_string()]
    );

    // Failure-disabled plugin shows `[disabled]` in `plugin list` and re-enables on reload.
    let bad_event_wasm = wat_static_plugin(
        r#"{"abi":1,"name":"broken","version":"1.0.0","events":["disconnect"]}"#,
        Some("not json{"),
        None,
    );
    std::fs::write(proxy.plugins_dir().join("03_broken.wasm"), &bad_event_wasm).unwrap();
    console::execute(&proxy, "plugin load 03_broken.wasm").await;
    for _ in 0..5 {
        proxy
            .plugins()
            .dispatch(
                &crate::plugins::Event::Disconnect {
                    player: serde_json::json!({"name": "Tester"}),
                },
                proxy.clone(),
            )
            .await;
    }
    proxy.plugins().flush().await;
    let Outcome::Lines(list_with_disabled) = console::execute(&proxy, "plugin list").await else {
        panic!("expected lines");
    };
    assert!(
        list_with_disabled
            .iter()
            .any(|l| l.contains("broken 1.0.0 (03_broken.wasm) [disabled]")),
        "{list_with_disabled:?}"
    );
    let fixed_wasm = wat_static_plugin(
        r#"{"abi":1,"name":"broken","version":"1.0.1","events":["disconnect"]}"#,
        None,
        None,
    );
    std::fs::write(proxy.plugins_dir().join("03_broken.wasm"), &fixed_wasm).unwrap();
    console::execute(&proxy, "plugin reload broken").await;
    let Outcome::Lines(list_reenabled) = console::execute(&proxy, "plugin list").await else {
        panic!("expected lines");
    };
    assert!(
        list_reenabled
            .iter()
            .any(|l| l.contains("broken 1.0.1 (03_broken.wasm) [enabled]")),
        "{list_reenabled:?}"
    );
}

#[tokio::test]
async fn plugin_unload_releases_timers_menus_npcs_and_login_holds() {
    use crate::plugins::Host;

    let proto = 774;
    let ids = crate::versions::ids(proto).unwrap();
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend_proto("a", proto, ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
    std::fs::create_dir_all(proxy.plugins_dir()).unwrap();

    // First join Alice before loading the login-holding plugin.
    let mut c_alice = join_proto(addr, "Alice", proto).await;

    std::fs::write(
        proxy.plugins_dir().join("01_owner.wasm"),
        wat_timer_counter_and_hold_plugin("owner", 5000),
    )
    .unwrap();
    let Outcome::Lines(loaded) = console::execute(&proxy, "plugin load 01_owner.wasm").await else {
        panic!("expected lines");
    };
    assert!(loaded[0].contains("Loaded plugin owner"), "{loaded:?}");

    // Persist a config file + data key (both must remain after unload).
    let _ = proxy.call(
        "owner",
        &serde_json::json!({"op": "config", "default": "k = 1\n"}),
    );

    // 1) Start a 60 ms repeating timer and verify it fires at least once.
    assert_eq!(
        proxy.call(
            "owner",
            &serde_json::json!({"op": "schedule", "id": "hb", "every_ms": 60}),
        ),
        serde_json::json!({"ok": true})
    );
    let first_tick = wait_for_data(&proxy, "owner", "ticks").await;
    let ticks_before_unload = first_tick.as_u64().unwrap();

    // 2) Open a GUI menu for Alice.
    assert_eq!(
        proxy.call(
            "owner",
            &serde_json::json!({
                "op": "gui_open",
                "player": "Alice",
                "id": "main",
                "title": "&8Menu",
                "rows": 1,
                "items": [{"slot": 0, "item": "stone"}],
            }),
        ),
        serde_json::json!({"ok": true})
    );
    expect(&mut c_alice, ids.play_cb_open_screen).await;
    expect(&mut c_alice, ids.play_cb_container_content).await;

    // 3) Create an NPC on server "a" and observe spawn on Alice.
    assert_eq!(
        proxy.call(
            "owner",
            &serde_json::json!({
                "op": "npc_create",
                "id": "guide",
                "server": "a",
                "x": 1.0,
                "y": 64.0,
                "z": 1.0,
            }),
        ),
        serde_json::json!({"ok": true})
    );
    expect(&mut c_alice, ids.play_cb_player_info_update).await;
    let spawn = expect(&mut c_alice, ids.play_cb_spawn_entity).await;
    let npc_entity_id = spawn.reader().varint().unwrap();
    expect(&mut c_alice, ids.play_cb_entity_metadata).await;
    expect(&mut c_alice, ids.play_cb_head_rotation).await;
    expect(&mut c_alice, ids.play_cb_teams).await;

    // 4) Start Bob connecting -> held by `owner` for 5000 ms.
    let mut c_bob = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(proto).string("localhost").u16(25565).varint(2);
    c_bob.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("Bob").uuid(&uuid::Uuid::nil());
    c_bob.send(&w.packet(0x00)).await.unwrap();

    // Wait briefly so Bob enters login hold, then verify Bob hasn't gotten compression/login yet.
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Unload `owner`!
    let unload_started = std::time::Instant::now();
    let Outcome::Lines(unloaded) = console::execute(&proxy, "plugin unload owner").await else {
        panic!("expected lines");
    };
    assert_eq!(unloaded, vec!["Unloaded plugin owner."]);

    // Alice receives Close Container 127 and Remove Entities (for NPC) — and NO gui_close event!
    let mut saw_close = false;
    let mut saw_remove = false;
    for _ in 0..8 {
        let pkt = tokio::time::timeout(Duration::from_secs(2), c_alice.read())
            .await
            .expect("expected close/despawn packet on Alice")
            .unwrap();
        if pkt.id == ids.play_cb_container_close {
            assert_eq!(pkt.reader().varint().unwrap(), 127);
            saw_close = true;
        } else if pkt.id == ids.play_cb_remove_entities {
            let mut r = pkt.reader();
            let count = r.varint().unwrap();
            let mut removed = Vec::with_capacity(count as usize);
            for _ in 0..count {
                removed.push(r.varint().unwrap());
            }
            assert!(removed.contains(&npc_entity_id), "{removed:?}");
            saw_remove = true;
        }
        if saw_close && saw_remove {
            break;
        }
    }
    assert!(saw_close, "Alice did not receive Close Container 127");
    assert!(saw_remove, "Alice did not receive Remove Entities for NPC");
    assert!(
        proxy
            .call(
                "owner",
                &serde_json::json!({"op": "data_get", "key": "gui_closed"}),
            )
            .is_null(),
        "unload must not emit gui_close"
    );

    // Bob's held login completes immediately (well under the 5000 ms hold).
    expect(&mut c_bob, 0x03).await;
    assert!(
        unload_started.elapsed() < Duration::from_secs(1),
        "held login should have been released on unload"
    );

    // Timers stopped firing.
    let ticks_at_unload = proxy
        .call(
            "owner",
            &serde_json::json!({"op": "data_get", "key": "ticks"}),
        )
        .as_u64()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(160)).await;
    let ticks_later = proxy
        .call(
            "owner",
            &serde_json::json!({"op": "data_get", "key": "ticks"}),
        )
        .as_u64()
        .unwrap();
    assert!(ticks_at_unload >= ticks_before_unload);
    assert_eq!(
        ticks_later, ticks_at_unload,
        "timer kept firing after unload"
    );

    // Data and config files remain on disk.
    assert!(proxy.plugins_dir().join("owner.data.json").exists());
    assert!(proxy.plugins_dir().join("owner.toml").exists());
}

#[tokio::test]
async fn plugin_reload_drops_late_http_responses() {
    use crate::plugins::Host;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = listener.local_addr().unwrap().to_string();
    let (release_tx, release_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut rx = release_rx.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                loop {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            req.extend_from_slice(&buf[..n]);
                            if req.windows(4).any(|w| w == b"\r\n\r\n") || req.len() >= 16384 {
                                break;
                            }
                        }
                    }
                }
                let _ = rx.wait_for(|v| *v).await;
                let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nlate";
                let _ = stream.write_all(resp).await;
                let _ = stream.flush().await;
                let _ = stream.shutdown().await;
            });
        }
    });

    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let (_addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
    std::fs::create_dir_all(proxy.plugins_dir()).unwrap();

    let manifest_v1 = r#"{"abi":1,"name":"httprel","version":"1.0.0","events":["command","http_response"],"commands":[{"name":"gohttp"}],"http":["127.0.0.1"]}"#;
    let req_json = format!(r#"{{"op":"http","url":"http://{http_addr}/slow"}}"#);
    let wasm_v1 = wat_http_tester_plugin(manifest_v1, &req_json);
    std::fs::write(proxy.plugins_dir().join("01_http.wasm"), &wasm_v1).unwrap();
    console::execute(&proxy, "plugin load 01_http.wasm").await;

    // Trigger in-flight HTTP request in v1.
    let Outcome::Lines(lines) = console::execute(&proxy, "gohttp").await else {
        panic!("expected lines");
    };
    assert!(lines[0].contains("id"), "{lines:?}");

    // Reload to v2 while the v1 HTTP request is still blocked on the server.
    let manifest_v2 = r#"{"abi":1,"name":"httprel","version":"2.0.0","events":["command","http_response"],"commands":[{"name":"gohttp"}],"http":["127.0.0.1"]}"#;
    let wasm_v2 = wat_http_tester_plugin(manifest_v2, &req_json);
    std::fs::write(proxy.plugins_dir().join("01_http.wasm"), &wasm_v2).unwrap();
    let Outcome::Lines(reloaded) = console::execute(&proxy, "plugin reload httprel").await else {
        panic!("expected lines");
    };
    assert!(
        reloaded[0].contains("Reloaded plugin httprel 2.0.0"),
        "{reloaded:?}"
    );

    // Clear `resp` key, then release the old HTTP response.
    proxy.call(
        "httprel",
        &serde_json::json!({"op": "data_set", "key": "resp", "value": null}),
    );
    let _ = release_tx.send(true);
    tokio::time::sleep(Duration::from_millis(120)).await;

    // Late response for old instance must be dropped (not delivered to v2).
    assert!(
        proxy
            .call(
                "httprel",
                &serde_json::json!({"op": "data_get", "key": "resp"}),
            )
            .is_null(),
        "late HTTP response from old instance reached new instance!"
    );

    // A fresh HTTP request issued by v2 DOES arrive normally.
    console::execute(&proxy, "gohttp").await;
    let fresh = wait_for_data(&proxy, "httprel", "resp").await;
    let ev: serde_json::Value =
        serde_json::from_str(&fresh.as_str().unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(ev["status"], 200);
    assert_eq!(ev["body"], "late");
}

#[tokio::test]
async fn plugins_auto_reload_picks_up_changed_and_new_files() {
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let (_addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            plugins_auto_reload: true,
            plugins: Default::default(),
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;
    std::fs::create_dir_all(proxy.plugins_dir()).unwrap();

    // 1) New file picked up by `check_plugins_auto_reload_once`.
    let v1 = wat_static_plugin(
        r#"{"abi":1,"name":"autowatch","version":"1.0.0","events":["choose_server"]}"#,
        Some(r#"{"server":"srv_v1"}"#),
        None,
    );
    std::fs::write(proxy.plugins_dir().join("02_auto.wasm"), &v1).unwrap();
    proxy.check_plugins_auto_reload_once().await;
    proxy.plugins().flush().await;

    let info = proxy.plugins().info();
    assert_eq!(info.len(), 1);
    assert_eq!(info[0].version, "1.0.0");

    // 2) Changed file picked up by `check_plugins_auto_reload_once`.
    let v2 = wat_static_plugin(
        r#"{"abi":1,"name":"autowatch","version":"2.0.0-updated","events":["choose_server"]}"#,
        Some(r#"{"server":"srv_v2"}"#),
        None,
    );
    std::fs::write(proxy.plugins_dir().join("02_auto.wasm"), &v2).unwrap();
    proxy.check_plugins_auto_reload_once().await;
    proxy.plugins().flush().await;

    let info = proxy.plugins().info();
    assert_eq!(info.len(), 1);
    assert_eq!(info[0].version, "2.0.0-updated");

    // 3) Injectable interval `spawn_auto_reload` picks up a new earlier file in file-name order.
    proxy.spawn_auto_reload(Duration::from_millis(25));
    let early = wat_static_plugin(
        r#"{"abi":1,"name":"early","version":"1.0.0","events":["choose_server"]}"#,
        Some(r#"{"server":"srv_early"}"#),
        None,
    );
    std::fs::write(proxy.plugins_dir().join("01_early.wasm"), &early).unwrap();

    let mut found = false;
    for _ in 0..40 {
        if proxy.plugins().info().len() == 2 {
            found = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(found, "spawn_auto_reload did not pick up 01_early.wasm");

    let ev = crate::plugins::Event::ChooseServer {
        player: serde_json::json!({"name": "Tester"}),
        server: "a".into(),
    };
    assert_eq!(
        proxy
            .plugins()
            .dispatch(&ev, proxy.clone())
            .await
            .server
            .as_deref(),
        Some("srv_early")
    );
}

fn wat_init_ops_reload_plugin(
    manifest_json: &str,
    init_reqs: &[&str],
    tick_key: Option<&str>,
    trap_in_init: bool,
) -> Vec<u8> {
    let m_len = manifest_json.len();
    let m_esc = wat_escape(manifest_json);

    let mut data_defs = String::new();
    let mut init_calls = String::new();
    let mut offset = 256usize;
    for req in init_reqs {
        let len = req.len();
        data_defs.push_str(&format!(
            "(data (i32.const {offset}) \"{}\")\n",
            wat_escape(req)
        ));
        init_calls.push_str(&format!(
            "(drop (call $host_call (i32.const {offset}) (i32.const {len})))\n"
        ));
        offset += len + 16;
    }

    let old_t_req = r#"{"op":"data_set","key":"saw_old_t","value":true}"#;
    let init_t_req = r#"{"op":"data_set","key":"saw_init_timer","value":true}"#;
    let shared_t_req = r#"{"op":"data_set","key":"saw_shared_t","value":true}"#;
    let http_req = r#"{"op":"data_set","key":"saw_http","value":true}"#;
    let tick_req_storage = tick_key
        .map(|k| format!(r#"{{"op":"data_set","key":"{k}","value":true}}"#))
        .unwrap_or_default();

    let old_off = offset.max(2048);
    let init_off = old_off + 128;
    let shared_off = init_off + 128;
    let http_off = shared_off + 128;
    let tick_off = http_off + 128;

    let timer_handler = if let Some(_k) = tick_key {
        format!(
            r#"
            (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 10))) (i32.const 116))
                (then
                    (drop (call $host_call (i32.const {tick_off}) (i32.const {})))
                    (return (i64.const 0))
                )
            )
            "#,
            tick_req_storage.len()
        )
    } else {
        format!(
            r#"
            (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 10))) (i32.const 116))
                (then
                    (local.set $first (i32.load8_u (i32.add (local.get $ptr) (i32.const 23))))
                    (if (i32.eq (local.get $first) (i32.const 111))
                        (then (drop (call $host_call (i32.const {old_off}) (i32.const {old_len}))))
                    )
                    (if (i32.eq (local.get $first) (i32.const 105))
                        (then (drop (call $host_call (i32.const {init_off}) (i32.const {init_len}))))
                    )
                    (if (i32.eq (local.get $first) (i32.const 115))
                        (then (drop (call $host_call (i32.const {shared_off}) (i32.const {shared_len}))))
                    )
                    (return (i64.const 0))
                )
            )
            "#,
            old_len = old_t_req.len(),
            init_len = init_t_req.len(),
            shared_len = shared_t_req.len(),
        )
    };

    let tick_data = if tick_key.is_some() {
        format!(
            r#"(data (i32.const {tick_off}) "{}")"#,
            wat_escape(&tick_req_storage)
        )
    } else {
        String::new()
    };

    let init_ret = if trap_in_init {
        "(unreachable)\n(i64.const 0)".to_string()
    } else {
        format!("(call $pack (i32.const 16) (i32.const {m_len}))")
    };
    let src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 2)
            (global $heap (mut i32) (i32.const 8192))
            (data (i32.const 16) "{m_esc}")
            {data_defs}
            (data (i32.const {old_off}) "{old_esc}")
            (data (i32.const {init_off}) "{init_esc}")
            (data (i32.const {shared_off}) "{shared_esc}")
            (data (i32.const {http_off}) "{http_esc}")
            {tick_data}
            (func $pack (param $ptr i32) (param $len i32) (result i64)
                (i64.or
                    (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                    (i64.extend_i32_u (local.get $len))
                )
            )
            (func (export "sweep_alloc") (param $len i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $heap))
                (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                (local.get $ptr)
            )
            (func (export "sweep_free") (param $ptr i32) (param $len i32))
            (func (export "sweep_init") (result i64)
                {init_calls}
                {init_ret}
            )
            (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                (local $first i32)
                {timer_handler}
                (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 10))) (i32.const 104))
                    (then
                        (drop (call $host_call (i32.const {http_off}) (i32.const {http_len})))
                        (return (i64.const 0))
                    )
                )
                (i64.const 0)
            )
        )
        "#,
        old_esc = wat_escape(old_t_req),
        init_esc = wat_escape(init_t_req),
        shared_esc = wat_escape(shared_t_req),
        http_esc = wat_escape(http_req),
        http_len = http_req.len(),
    );
    wat::parse_str(&src).expect("valid init ops wat")
}

#[tokio::test]
async fn plugin_reload_keeps_sweep_init_timers_npcs_and_http_while_releasing_old_ones() {
    use crate::plugins::Host;

    let http_addr = spawn_http_server("200 OK", "", b"ok-from-init".to_vec()).await;

    let proto = 774;
    let ids = crate::versions::ids(proto).unwrap();
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend_proto("a", proto, ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
    std::fs::create_dir_all(proxy.plugins_dir()).unwrap();

    let mut c_alice = join_proto(addr, "Alice", proto).await;

    // v1 loaded cleanly, then creates old-only timer/NPC and shared-id timer/NPC.
    let v1_manifest = r#"{"abi":1,"name":"initops","version":"1.0.0","events":["timer","http_response"],"http":["127.0.0.1"]}"#;
    let v1_wasm = wat_init_ops_reload_plugin(v1_manifest, &[], Some("v1_fired"), false);
    std::fs::write(proxy.plugins_dir().join("01_initops.wasm"), &v1_wasm).unwrap();
    let Outcome::Lines(loaded) = console::execute(&proxy, "plugin load 01_initops.wasm").await
    else {
        panic!("expected lines");
    };
    assert!(
        loaded[0].contains("Loaded plugin initops 1.0.0"),
        "{loaded:?}"
    );

    assert_eq!(
        proxy.call(
            "initops",
            &serde_json::json!({"op": "schedule", "id": "old_t", "every_ms": 60}),
        ),
        serde_json::json!({"ok": true})
    );
    assert_eq!(
        proxy.call(
            "initops",
            &serde_json::json!({"op": "schedule", "id": "shared_t", "every_ms": 60}),
        ),
        serde_json::json!({"ok": true})
    );
    assert_eq!(wait_for_data(&proxy, "initops", "v1_fired").await, true);

    assert_eq!(
        proxy.call(
            "initops",
            &serde_json::json!({
                "op": "npc_create",
                "id": "old_npc",
                "server": "a",
                "x": 1.0,
                "y": 64.0,
                "z": 1.0,
            }),
        ),
        serde_json::json!({"ok": true})
    );
    expect(&mut c_alice, ids.play_cb_player_info_update).await;
    let old_spawn = expect(&mut c_alice, ids.play_cb_spawn_entity).await;
    let old_npc_entity_id = old_spawn.reader().varint().unwrap();
    expect(&mut c_alice, ids.play_cb_entity_metadata).await;
    expect(&mut c_alice, ids.play_cb_head_rotation).await;
    expect(&mut c_alice, ids.play_cb_teams).await;

    assert_eq!(
        proxy.call(
            "initops",
            &serde_json::json!({
                "op": "npc_create",
                "id": "shared_npc",
                "server": "a",
                "x": 2.0,
                "y": 64.0,
                "z": 2.0,
            }),
        ),
        serde_json::json!({"ok": true})
    );
    expect(&mut c_alice, ids.play_cb_player_info_update).await;
    expect(&mut c_alice, ids.play_cb_spawn_entity).await;
    expect(&mut c_alice, ids.play_cb_entity_metadata).await;
    expect(&mut c_alice, ids.play_cb_head_rotation).await;
    expect(&mut c_alice, ids.play_cb_teams).await;

    // v2 schedules timers, creates/replaces NPCs, and issues an HTTP request inside sweep_init.
    let v2_manifest = r#"{"abi":1,"name":"initops","version":"2.0.0","events":["timer","http_response"],"http":["127.0.0.1"]}"#;
    let init_t_req = r#"{"op":"schedule","id":"init_timer","every_ms":60}"#;
    let shared_t_req = r#"{"op":"schedule","id":"shared_t","every_ms":60}"#;
    let init_npc_req =
        r#"{"op":"npc_create","id":"init_npc","server":"a","x":3.0,"y":64.0,"z":3.0}"#;
    let shared_npc_req =
        r#"{"op":"npc_create","id":"shared_npc","server":"a","x":5.0,"y":64.0,"z":5.0}"#;
    let http_req = format!(r#"{{"op":"http","url":"http://{http_addr}/init"}}"#);
    let v2_wasm = wat_init_ops_reload_plugin(
        v2_manifest,
        &[
            init_t_req,
            shared_t_req,
            init_npc_req,
            shared_npc_req,
            &http_req,
        ],
        None,
        false,
    );
    std::fs::write(proxy.plugins_dir().join("01_initops.wasm"), &v2_wasm).unwrap();
    let Outcome::Lines(reloaded) = console::execute(&proxy, "plugin reload initops").await else {
        panic!("expected lines");
    };
    assert!(
        reloaded[0].contains("Reloaded plugin initops 2.0.0"),
        "{reloaded:?}"
    );

    // Timers scheduled in v2's sweep_init fire to v2, and HTTP response from sweep_init arrives.
    assert_eq!(
        wait_for_data(&proxy, "initops", "saw_init_timer").await,
        true
    );
    assert_eq!(wait_for_data(&proxy, "initops", "saw_shared_t").await, true);
    assert_eq!(wait_for_data(&proxy, "initops", "saw_http").await, true);

    // Wait past several timer intervals and confirm old-only timer never fires to v2.
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert!(
        proxy
            .call(
                "initops",
                &serde_json::json!({"op": "data_get", "key": "saw_old_t"}),
            )
            .is_null(),
        "old instance timer must not fire after reload"
    );

    // NPCs created/replaced in v2's sweep_init still exist, and old-only NPC is gone.
    let list = proxy.call("initops", &serde_json::json!({"op": "npc_list"}));
    let arr = list.as_array().unwrap();
    let npc_ids: Vec<&str> = arr.iter().map(|n| n["id"].as_str().unwrap()).collect();
    assert_eq!(npc_ids, vec!["init_npc", "shared_npc"], "{arr:?}");
    assert_eq!(arr[1]["x"], 5.0);

    // Alice receives Remove Entities for `old_npc` (and not for `init_npc` / `shared_npc`).
    let mut saw_old_remove = false;
    for _ in 0..16 {
        let Ok(pkt) = tokio::time::timeout(Duration::from_millis(400), c_alice.read()).await else {
            break;
        };
        let pkt = pkt.unwrap();
        if pkt.id == ids.play_cb_remove_entities {
            let mut r = pkt.reader();
            let count = r.varint().unwrap();
            let mut removed = Vec::with_capacity(count as usize);
            for _ in 0..count {
                removed.push(r.varint().unwrap());
            }
            if removed.contains(&old_npc_entity_id) {
                saw_old_remove = true;
            }
        }
    }
    assert!(saw_old_remove, "Alice did not receive despawn for old_npc");

    // Failed reload after creating a new-instance NPC/timer in sweep_init keeps v2 intact
    // and cleans up the partial v3 resources.
    let v3_trap = wat_init_ops_reload_plugin(
        v2_manifest,
        &[
            r#"{"op":"schedule","id":"bad_t","every_ms":60}"#,
            r#"{"op":"npc_create","id":"bad_npc","server":"a","x":9.0,"y":64.0,"z":9.0}"#,
        ],
        None,
        true,
    );
    std::fs::write(proxy.plugins_dir().join("01_initops.wasm"), &v3_trap).unwrap();
    let Outcome::Lines(err_reload) = console::execute(&proxy, "plugin reload initops").await else {
        panic!("expected lines");
    };
    assert!(err_reload[0].starts_with("Error:"), "{err_reload:?}");

    let list_after_fail = proxy.call("initops", &serde_json::json!({"op": "npc_list"}));
    let arr_after_fail = list_after_fail.as_array().unwrap();
    let ids_after_fail: Vec<&str> = arr_after_fail
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids_after_fail, vec!["init_npc", "shared_npc"]);

    // Unload releases all remaining timers and NPCs owned by v2.
    let Outcome::Lines(unloaded) = console::execute(&proxy, "plugin unload initops").await else {
        panic!("expected lines");
    };
    assert_eq!(unloaded, vec!["Unloaded plugin initops."]);
    assert_eq!(
        proxy.call("initops", &serde_json::json!({"op": "npc_list"})),
        serde_json::json!([])
    );
    proxy.call(
        "initops",
        &serde_json::json!({"op": "data_set", "key": "saw_init_timer", "value": null}),
    );
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert!(
        proxy
            .call(
                "initops",
                &serde_json::json!({"op": "data_get", "key": "saw_init_timer"}),
            )
            .is_null(),
        "timer must stop after unload"
    );
}

fn wat_enable_tracker_plugin(
    manifest_json: &str,
    tag: &str,
    extra_enable_req: Option<&str>,
    response_json: Option<&str>,
) -> Vec<u8> {
    let m_len = manifest_json.len();
    let m_esc = wat_escape(manifest_json);

    let r_startup = format!(r#"{{"op":"data_set","key":"{tag}_reason","value":"startup"}}"#);
    let r_load = format!(r#"{{"op":"data_set","key":"{tag}_reason","value":"load"}}"#);
    let r_reload = format!(r#"{{"op":"data_set","key":"{tag}_reason","value":"reload"}}"#);
    let c1 = format!(r#"{{"op":"data_set","key":"{tag}_count","value":1}}"#);
    let c2 = format!(r#"{{"op":"data_set","key":"{tag}_count","value":2}}"#);
    let c3 = format!(r#"{{"op":"data_set","key":"{tag}_count","value":3}}"#);
    let t_req = format!(r#"{{"op":"data_set","key":"{tag}_timer","value":true}}"#);

    let mut data_defs = String::new();
    let mut off = 256usize;
    let mut alloc_str = |s: &str| -> (usize, usize) {
        let pos = off;
        let len = s.len();
        data_defs.push_str(&format!("(data (i32.const {pos}) \"{}\")\n", wat_escape(s)));
        off += len + 16;
        (pos, len)
    };

    let (p_s, l_s) = alloc_str(&r_startup);
    let (p_l, l_l) = alloc_str(&r_load);
    let (p_r, l_r) = alloc_str(&r_reload);
    let (p_c1, l_c1) = alloc_str(&c1);
    let (p_c2, l_c2) = alloc_str(&c2);
    let (p_c3, l_c3) = alloc_str(&c3);
    let (p_t, l_t) = alloc_str(&t_req);

    let extra_call = if let Some(req) = extra_enable_req {
        let (p_ex, l_ex) = alloc_str(req);
        format!("(drop (call $host_call (i32.const {p_ex}) (i32.const {l_ex})))")
    } else {
        String::new()
    };

    let ret_expr = if let Some(resp) = response_json {
        let (p_resp, l_resp) = alloc_str(resp);
        format!("(call $pack (i32.const {p_resp}) (i32.const {l_resp}))")
    } else {
        "(i64.const 0)".to_string()
    };

    let src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 2)
            (global $heap (mut i32) (i32.const 8192))
            (global $count (mut i32) (i32.const 0))
            (data (i32.const 16) "{m_esc}")
            {data_defs}
            (func $pack (param $ptr i32) (param $len i32) (result i64)
                (i64.or
                    (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                    (i64.extend_i32_u (local.get $len))
                )
            )
            (func (export "sweep_alloc") (param $len i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $heap))
                (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                (local.get $ptr)
            )
            (func (export "sweep_free") (param $ptr i32) (param $len i32))
            (func (export "sweep_init") (result i64)
                (call $pack (i32.const 16) (i32.const {m_len}))
            )
            (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                (local $ch i32)
                (if (i32.and
                        (i32.ge_u (local.get $len) (i32.const 30))
                        (i32.and
                            (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 10))) (i32.const 101))
                            (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 11))) (i32.const 110))
                        )
                    )
                    (then
                        (global.set $count (i32.add (global.get $count) (i32.const 1)))
                        (if (i32.eq (global.get $count) (i32.const 1))
                            (then (drop (call $host_call (i32.const {p_c1}) (i32.const {l_c1}))))
                            (else
                                (if (i32.eq (global.get $count) (i32.const 2))
                                    (then (drop (call $host_call (i32.const {p_c2}) (i32.const {l_c2}))))
                                    (else (drop (call $host_call (i32.const {p_c3}) (i32.const {l_c3}))))
                                )
                            )
                        )
                        (local.set $ch (i32.load8_u (i32.add (local.get $ptr) (i32.const 28))))
                        (if (i32.eq (local.get $ch) (i32.const 115))
                            (then (drop (call $host_call (i32.const {p_s}) (i32.const {l_s}))))
                        )
                        (if (i32.eq (local.get $ch) (i32.const 108))
                            (then (drop (call $host_call (i32.const {p_l}) (i32.const {l_l}))))
                        )
                        (if (i32.eq (local.get $ch) (i32.const 114))
                            (then (drop (call $host_call (i32.const {p_r}) (i32.const {l_r}))))
                        )
                        {extra_call}
                        (return {ret_expr})
                    )
                )
                (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 10))) (i32.const 116))
                    (then
                        (drop (call $host_call (i32.const {p_t}) (i32.const {l_t})))
                        (return (i64.const 0))
                    )
                )
                {ret_expr}
            )
        )
        "#
    );
    wat::parse_str(&src).expect("valid enable tracker wat")
}

#[tokio::test]
async fn plugin_enable_event_startup_load_reload_and_subscription() {
    use crate::plugins::{Host, Plugins};

    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let (_addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            plugins_auto_reload: true,
            plugins: Default::default(),
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;
    std::fs::create_dir_all(proxy.plugins_dir()).unwrap();

    // 1) Startup: `sub` subscribes to `enable` (and schedules a timer + creates an NPC);
    //    `unsub` does not subscribe to `enable`.
    let sub_v1 = wat_enable_tracker_plugin(
        r#"{"abi":1,"name":"sub","version":"1.0.0","events":["enable","timer"]}"#,
        "v1",
        Some(r#"{"op":"schedule","id":"startup_t","after_ms":50}"#),
        Some(r#"{"deny":"should be ignored"}"#),
    );
    let unsub_wasm = wat_enable_tracker_plugin(
        r#"{"abi":1,"name":"unsub","version":"1.0.0","events":["connected"]}"#,
        "unsub",
        None,
        None,
    );
    std::fs::write(proxy.plugins_dir().join("01_sub.wasm"), &sub_v1).unwrap();
    std::fs::write(proxy.plugins_dir().join("02_unsub.wasm"), &unsub_wasm).unwrap();

    let loaded = Plugins::load_dir(&proxy.plugins_dir(), proxy.clone()).unwrap();
    proxy.set_plugins(loaded);

    // Calling dispatch_startup_enable twice delivers "startup" only once.
    proxy.dispatch_startup_enable();
    proxy.dispatch_startup_enable();
    proxy.plugins().flush().await;

    assert_eq!(
        proxy.call(
            "sub",
            &serde_json::json!({"op": "data_get", "key": "v1_reason"}),
        ),
        serde_json::json!("startup")
    );
    assert_eq!(
        proxy.call(
            "sub",
            &serde_json::json!({"op": "data_get", "key": "v1_count"}),
        ),
        serde_json::json!(1)
    );
    assert_eq!(wait_for_data(&proxy, "sub", "v1_timer").await, true);
    assert!(
        proxy
            .call(
                "unsub",
                &serde_json::json!({"op": "data_get", "key": "unsub_reason"}),
            )
            .is_null(),
        "unsubscribed plugin must not receive enable"
    );

    // 2) `plugin load` delivers "load" only to the newly loaded plugin.
    let dyn_v1 = wat_enable_tracker_plugin(
        r#"{"abi":1,"name":"dyn","version":"1.0.0","events":["enable"]}"#,
        "d1",
        Some(r#"{"op":"npc_create","id":"gate","server":"a","x":1.0,"y":64.0,"z":1.0}"#),
        None,
    );
    std::fs::write(proxy.plugins_dir().join("03_dyn.wasm"), &dyn_v1).unwrap();
    let Outcome::Lines(load_out) = console::execute(&proxy, "plugin load 03_dyn.wasm").await else {
        panic!("expected lines");
    };
    assert!(
        load_out[0].contains("Loaded plugin dyn 1.0.0"),
        "{load_out:?}"
    );
    proxy.plugins().flush().await;
    assert_eq!(
        proxy.call(
            "dyn",
            &serde_json::json!({"op": "data_get", "key": "d1_reason"}),
        ),
        serde_json::json!("load")
    );
    assert_eq!(
        proxy.call(
            "sub",
            &serde_json::json!({"op": "data_get", "key": "v1_count"}),
        ),
        serde_json::json!(1),
        "loading another plugin must not re-fire enable on existing plugins"
    );
    let npcs = proxy.call("dyn", &serde_json::json!({"op": "npc_list"}));
    assert_eq!(npcs.as_array().unwrap().len(), 1);

    // 3) `plugin reload <name>` delivers "reload" to the NEW instance.
    let sub_v2 = wat_enable_tracker_plugin(
        r#"{"abi":1,"name":"sub","version":"2.0.0","events":["enable"]}"#,
        "v2",
        None,
        None,
    );
    std::fs::write(proxy.plugins_dir().join("01_sub.wasm"), &sub_v2).unwrap();
    let Outcome::Lines(rel_out) = console::execute(&proxy, "plugin reload sub").await else {
        panic!("expected lines");
    };
    assert!(
        rel_out[0].contains("Reloaded plugin sub 2.0.0"),
        "{rel_out:?}"
    );
    proxy.plugins().flush().await;
    assert_eq!(
        proxy.call(
            "sub",
            &serde_json::json!({"op": "data_get", "key": "v2_reason"}),
        ),
        serde_json::json!("reload")
    );
    assert_eq!(
        proxy.call(
            "sub",
            &serde_json::json!({"op": "data_get", "key": "v2_count"}),
        ),
        serde_json::json!(1)
    );
    assert_eq!(
        proxy.call(
            "sub",
            &serde_json::json!({"op": "data_get", "key": "v1_count"}),
        ),
        serde_json::json!(1),
        "old instance must not receive reload"
    );

    // 4) `plugin reload all` delivers "reload" to each subscribed reloaded plugin.
    let sub_v3 = wat_enable_tracker_plugin(
        r#"{"abi":1,"name":"sub","version":"3.0.0","events":["enable"]}"#,
        "v3",
        None,
        None,
    );
    let dyn_v2 = wat_enable_tracker_plugin(
        r#"{"abi":1,"name":"dyn","version":"2.0.0","events":["enable"]}"#,
        "d2",
        None,
        None,
    );
    std::fs::write(proxy.plugins_dir().join("01_sub.wasm"), &sub_v3).unwrap();
    std::fs::write(proxy.plugins_dir().join("03_dyn.wasm"), &dyn_v2).unwrap();
    let Outcome::Lines(rel_all) = console::execute(&proxy, "plugin reload all").await else {
        panic!("expected lines");
    };
    assert_eq!(rel_all.len(), 3, "{rel_all:?}");
    proxy.plugins().flush().await;
    assert_eq!(
        proxy.call(
            "sub",
            &serde_json::json!({"op": "data_get", "key": "v3_reason"}),
        ),
        serde_json::json!("reload")
    );
    assert_eq!(
        proxy.call(
            "dyn",
            &serde_json::json!({"op": "data_get", "key": "d2_reason"}),
        ),
        serde_json::json!("reload")
    );
    assert!(
        proxy
            .call(
                "unsub",
                &serde_json::json!({"op": "data_get", "key": "unsub_reason"}),
            )
            .is_null()
    );

    // 5) Auto-reload delivers "reload" on modified plugin and "load" on new plugin.
    let sub_v4 = wat_enable_tracker_plugin(
        r#"{"abi":1,"name":"sub","version":"4.0.0","events":["enable"]}"#,
        "v4",
        None,
        None,
    );
    let autonew = wat_enable_tracker_plugin(
        r#"{"abi":1,"name":"autonew","version":"1.0.0","events":["enable"]}"#,
        "an1",
        None,
        None,
    );
    std::fs::write(proxy.plugins_dir().join("01_sub.wasm"), &sub_v4).unwrap();
    std::fs::write(proxy.plugins_dir().join("04_autonew.wasm"), &autonew).unwrap();
    proxy.check_plugins_auto_reload_once().await;
    proxy.plugins().flush().await;

    assert_eq!(
        proxy.call(
            "sub",
            &serde_json::json!({"op": "data_get", "key": "v4_reason"}),
        ),
        serde_json::json!("reload")
    );
    assert_eq!(
        proxy.call(
            "autonew",
            &serde_json::json!({"op": "data_get", "key": "an1_reason"}),
        ),
        serde_json::json!("load")
    );
}

// ---------------------------------------------------------------------------
// Integrated limbo tests

#[tokio::test]
async fn plugin_trap_increments_proxy_plugin_failure_metric() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        bind: String::new(),
        motd: "test".into(),
        max_players: 10,
        online_mode: false,
        prevent_proxy_connections: false,
        kick_existing_player: false,
        compression_threshold: 64,
        forwarding: Forwarding::None,
        forwarding_secret: String::new(),
        favicon: None,
        ping_passthrough: Default::default(),
        seamless_switch: false,
        try_servers: vec!["a".into()],
        servers: BTreeMap::from([("a".into(), "127.0.0.1:25566".into())]),
        forced_hosts: BTreeMap::new(),
        proxy_protocol: false,
        proxy_protocol_trusted: Vec::new(),
        proxy_protocol_trusted_cidrs: Vec::new(),
        favicon_data: None,
        permissions: Default::default(),
        plugins_dir: "plugins".into(),
        plugins_auto_reload: false,
        plugins: Default::default(),
        control_socket: None,
        read_timeout_secs: 30,
        bungee_plugin_channel: true,
        accept_transfers: true,
        limits: Default::default(),
        timeouts: Default::default(),
        groups: Default::default(),
        metrics: Default::default(),
        limbo: Default::default(),
        floodgate: Default::default(),
        anticheat: Default::default(),
        vanish: Default::default(),
        diagnostics: Default::default(),
    };
    let perms = test_perms(dir.path()).await;
    let proxy = Arc::new(Proxy::new(cfg, None, perms).unwrap());

    let manifest = r#"{"abi":1,"name":"boom","version":"1.0","events":["login"]}"#;
    let m_len = manifest.len();
    let m_esc = manifest.replace('\\', "\\\\").replace('"', "\\\"");
    let src = format!(
        r#"
        (module
            (memory (export "memory") 1)
            (global $heap (mut i32) (i32.const 4096))
            (data (i32.const 16) "{m_esc}")
            (func $pack (param $ptr i32) (param $len i32) (result i64)
                (i64.or
                    (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                    (i64.extend_i32_u (local.get $len))
                )
            )
            (func (export "sweep_alloc") (param $len i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $heap))
                (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                (local.get $ptr)
            )
            (func (export "sweep_init") (result i64)
                (call $pack (i32.const 16) (i32.const {m_len}))
            )
            (func (export "sweep_event") (param i32 i32) (result i64)
                unreachable
            )
        )
        "#
    );
    let wasm = wat::parse_str(&src).unwrap();
    let mut plugins = crate::plugins::Plugins::none();
    plugins
        .load_bytes("boom.wasm", &wasm, proxy.clone())
        .unwrap();
    proxy.set_plugins(plugins);

    let _ = proxy
        .plugins()
        .dispatch(
            &crate::plugins::Event::Login {
                player: serde_json::json!({"name": "Steve"}),
            },
            proxy.clone(),
        )
        .await;

    let rendered = proxy.metrics.render(proxy.as_ref());
    assert!(
        rendered.contains("sweep_plugin_failures_total{plugin=\"boom\"} 1\n"),
        "expected plugin failure metric in:\n{rendered}"
    );
}

#[tokio::test]
async fn plugins_1_8_disable_lifecycle_events() {
    use crate::plugins::Host;

    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx).await;
    let (_addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
    proxy.bind_self();

    let plugins_dir = proxy.plugins_dir();
    std::fs::create_dir_all(&plugins_dir).unwrap();
    let wasm = wat_event_recorder_with_response("life", &["disable"], None);
    std::fs::write(plugins_dir.join("life.wasm"), &wasm).unwrap();

    proxy.load_plugin_file("life.wasm").await.unwrap();
    assert_eq!(
        proxy.call(
            "life",
            &serde_json::json!({"op": "data_get", "key": "last_event"})
        ),
        serde_json::Value::Null
    );

    // Reload delivers disable(reason="reload") to the old instance before swap.
    proxy.reload_plugin_by_name("life").await.unwrap();
    let reload_ev = proxy
        .call(
            "life",
            &serde_json::json!({"op": "data_get", "key": "last_event"}),
        )
        .as_str()
        .unwrap()
        .to_string();
    assert!(reload_ev.contains("'event':'disable'"), "got: {reload_ev}");
    assert!(reload_ev.contains("'reason':'reload'"), "got: {reload_ev}");

    // Unload delivers disable(reason="unload") before removal.
    proxy.unload_plugin("life").await.unwrap();
    let unload_ev = proxy
        .call(
            "life",
            &serde_json::json!({"op": "data_get", "key": "last_event"}),
        )
        .as_str()
        .unwrap()
        .to_string();
    assert!(unload_ev.contains("'reason':'unload'"), "got: {unload_ev}");

    // Reload again and test shutdown disable (fires once only).
    proxy.load_plugin_file("life.wasm").await.unwrap();
    proxy.call(
        "life",
        &serde_json::json!({"op": "data_set", "key": "last_event", "value": null}),
    );
    proxy.dispatch_shutdown_disable().await;
    let shutdown_ev = proxy
        .call(
            "life",
            &serde_json::json!({"op": "data_get", "key": "last_event"}),
        )
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        shutdown_ev.contains("'reason':'shutdown'"),
        "got: {shutdown_ev}"
    );

    // Calling dispatch_shutdown_disable a second time is a no-op.
    proxy.call(
        "life",
        &serde_json::json!({"op": "data_set", "key": "last_event", "value": null}),
    );
    proxy.dispatch_shutdown_disable().await;
    assert_eq!(
        proxy.call(
            "life",
            &serde_json::json!({"op": "data_get", "key": "last_event"})
        ),
        serde_json::Value::Null
    );
}

#[tokio::test]
async fn plugins_1_8_server_status_transitions() {
    use crate::plugins::Host;

    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let (a_addr, a_online) = controllable_limbo_backend("a", ev_tx).await;
    let (_addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a_addr)]).await;
    proxy.bind_self();

    let mut plugins = Plugins::none();
    let wasm = wat_event_recorder_with_response("watcher", &["server_status"], None);
    plugins
        .load_bytes("watcher.wasm", &wasm, proxy.clone())
        .unwrap();
    proxy.set_plugins(plugins);

    // Initial ping establishes baseline online state -> no transition event yet.
    ping::ping_all(&proxy).await;
    proxy.plugins().flush().await;
    assert_eq!(
        proxy.call(
            "watcher",
            &serde_json::json!({"op": "data_get", "key": "last_event"})
        ),
        serde_json::Value::Null
    );

    // Transition online -> offline.
    a_online.send(false).unwrap();
    ping::ping_all(&proxy).await;
    proxy.plugins().flush().await;
    let down_ev = proxy
        .call(
            "watcher",
            &serde_json::json!({"op": "data_get", "key": "last_event"}),
        )
        .as_str()
        .unwrap()
        .to_string();
    assert!(down_ev.contains("server_status"), "got: {down_ev}");
    assert!(down_ev.contains("'online':false"), "got: {down_ev}");

    // Transition offline -> online.
    a_online.send(true).unwrap();
    ping::ping_all(&proxy).await;
    proxy.plugins().flush().await;
    let up_ev = proxy
        .call(
            "watcher",
            &serde_json::json!({"op": "data_get", "key": "last_event"}),
        )
        .as_str()
        .unwrap()
        .to_string();
    assert!(up_ev.contains("server_status"), "got: {up_ev}");
    assert!(up_ev.contains("'online':true"), "got: {up_ev}");
}

#[tokio::test]
async fn plugins_1_8_cached_atomic_kv_and_data_keys() {
    use crate::plugins::Host;

    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx).await;
    let (_addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    // Empty initially.
    assert_eq!(
        proxy.call("kv", &serde_json::json!({"op": "data_keys"})),
        serde_json::json!([])
    );

    // Write multiple keys.
    assert_eq!(
        proxy.call(
            "kv",
            &serde_json::json!({"op": "data_set", "key": "user:bob", "value": 2})
        ),
        serde_json::json!({"ok": true})
    );
    assert_eq!(
        proxy.call(
            "kv",
            &serde_json::json!({"op": "data_set", "key": "user:alice", "value": 1})
        ),
        serde_json::json!({"ok": true})
    );
    assert_eq!(
        proxy.call(
            "kv",
            &serde_json::json!({"op": "data_set", "key": "cfg:motd", "value": "hi"})
        ),
        serde_json::json!({"ok": true})
    );

    // Sorted all keys and prefix-filtered keys.
    assert_eq!(
        proxy.call("kv", &serde_json::json!({"op": "data_keys"})),
        serde_json::json!(["cfg:motd", "user:alice", "user:bob"])
    );
    assert_eq!(
        proxy.call(
            "kv",
            &serde_json::json!({"op": "data_keys", "prefix": "user:"})
        ),
        serde_json::json!(["user:alice", "user:bob"])
    );
    assert_eq!(
        proxy.call(
            "kv",
            &serde_json::json!({"op": "data_keys", "prefix": "none:"})
        ),
        serde_json::json!([])
    );
    assert!(
        proxy
            .call("kv", &serde_json::json!({"op": "data_keys", "prefix": 123}))
            .get("error")
            .is_some()
    );

    // Delete a key with null.
    assert_eq!(
        proxy.call(
            "kv",
            &serde_json::json!({"op": "data_set", "key": "user:bob", "value": null})
        ),
        serde_json::json!({"ok": true})
    );
    assert_eq!(
        proxy.call("kv", &serde_json::json!({"op": "data_keys"})),
        serde_json::json!(["cfg:motd", "user:alice"])
    );

    // Verify file persisted cleanly on disk and no temp files remain.
    let data_path = proxy.plugins_dir().join("kv.data.json");
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&data_path).unwrap()).unwrap();
    assert_eq!(raw, serde_json::json!({"cfg:motd": "hi", "user:alice": 1}));
    for entry in std::fs::read_dir(proxy.plugins_dir()).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".tmp."), "leftover temp file: {name}");
    }
}

#[tokio::test]
async fn plugins_1_8_rich_text_and_hex_message() {
    use crate::plugins::Host;

    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let (mut c, _) = join_as(addr, "HexPlayer", "localhost", None).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:HexPlayer@127.0.0.1");
    let ids = crate::versions::ids(PROTO).unwrap();

    // 1. Hex RGB via legacy text
    let r1 = proxy.call(
        "rich",
        &serde_json::json!({
            "op": "message",
            "player": "HexPlayer",
            "text": "&#FF5500OrangeHello"
        }),
    );
    assert_eq!(r1, serde_json::json!({"ok": true}));
    let pkt1 = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&pkt1.data, "#ff5500"));
    assert!(contains(&pkt1.data, "OrangeHello"));

    // 2. Structured component JSON with click, hover, and children
    let r2 = proxy.call(
        "rich",
        &serde_json::json!({
            "op": "message",
            "player": "HexPlayer",
            "component": {
                "text": "Click ",
                "color": "#00ccff",
                "bold": true,
                "click": { "action": "run_command", "value": "/server a" },
                "hover": "&aGo to A",
                "extra": [
                    { "text": "NOW", "color": "gold", "underlined": true }
                ]
            }
        }),
    );
    assert_eq!(r2, serde_json::json!({"ok": true}));
    let pkt2 = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&pkt2.data, "#00ccff"));
    assert!(contains(&pkt2.data, "/server a"));
    assert!(contains(&pkt2.data, "Go to A"));
    assert!(contains(&pkt2.data, "NOW"));

    // 3. Broadcast with structured component
    let r3 = proxy.call(
        "rich",
        &serde_json::json!({
            "op": "message",
            "player": "*",
            "component": { "text": "BroadcastRich", "color": "#abcdef" }
        }),
    );
    assert_eq!(r3, serde_json::json!({"ok": true, "sent": 1}));
    let pkt3 = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&pkt3.data, "#abcdef"));
    assert!(contains(&pkt3.data, "BroadcastRich"));

    // 4. Invalid component returns error
    let r4 = proxy.call(
        "rich",
        &serde_json::json!({
            "op": "message",
            "player": "HexPlayer",
            "component": { "text": "bad", "color": "not_a_color" }
        }),
    );
    assert!(r4.get("error").is_some());
}

#[tokio::test]
async fn plugins_1_8_player_command_cancellable() {
    use crate::plugins::Host;

    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    // Plugin cancels `player_command` when event JSON contains `"blocked"`.
    let manifest = r#"{"abi":1,"name":"cmdguard","version":"1.0","events":["player_command"]}"#;
    let cancel_resp = r#"{"cancel":"&cCommand blocked!"}"#;
    let needle = "blocked";
    let ds_pfx = r#"{"op":"data_set","key":"last_cmd","value":"seen"}"#;
    let src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 2)
            (global $heap (mut i32) (i32.const 4096))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 1024) "{r_esc}")
            (data (i32.const 1536) "{n_esc}")
            (data (i32.const 2048) "{ds_esc}")
            (func $pack (param $ptr i32) (param $len i32) (result i64)
                (i64.or
                    (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                    (i64.extend_i32_u (local.get $len))
                )
            )
            (func (export "sweep_alloc") (param $len i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $heap))
                (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                (local.get $ptr)
            )
            (func (export "sweep_free") (param $ptr i32) (param $len i32))
            (func (export "sweep_init") (result i64)
                (call $pack (i32.const 16) (i32.const {m_len}))
            )
            (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                (local $i i32)
                (local $j i32)
                (local $matched i32)
                (drop (call $host_call (i32.const 2048) (i32.const {ds_len})))
                (local.set $i (i32.const 0))
                (block $outer
                    (loop $loop
                        (br_if $outer (i32.gt_u (i32.add (local.get $i) (i32.const {n_len})) (local.get $len)))
                        (local.set $j (i32.const 0))
                        (local.set $matched (i32.const 1))
                        (block $inner
                            (loop $iloop
                                (br_if $inner (i32.ge_u (local.get $j) (i32.const {n_len})))
                                (if (i32.ne
                                    (i32.load8_u (i32.add (local.get $ptr) (i32.add (local.get $i) (local.get $j))))
                                    (i32.load8_u (i32.add (i32.const 1536) (local.get $j))))
                                    (then
                                        (local.set $matched (i32.const 0))
                                        (br $inner)
                                    )
                                )
                                (local.set $j (i32.add (local.get $j) (i32.const 1)))
                                (br $iloop)
                            )
                        )
                        (if (local.get $matched)
                            (then
                                (return (call $pack (i32.const 1024) (i32.const {r_len})))
                            )
                        )
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (br $loop)
                    )
                )
                (i64.const 0)
            )
        )
        "#,
        m_esc = wat_escape(manifest),
        m_len = manifest.len(),
        r_esc = wat_escape(cancel_resp),
        r_len = cancel_resp.len(),
        n_esc = wat_escape(needle),
        n_len = needle.len(),
        ds_esc = wat_escape(ds_pfx),
        ds_len = ds_pfx.len(),
    );
    let mut plugins = Plugins::none();
    plugins
        .load_bytes(
            "cmdguard.wasm",
            &wat::parse_str(&src).unwrap(),
            proxy.clone(),
        )
        .unwrap();
    proxy.set_plugins(plugins);

    let (mut c, _) = join_as(addr, "Runner", "localhost", None).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Runner@127.0.0.1");
    let ids = crate::versions::ids(PROTO).unwrap();

    // Proxy command `/server` must NOT fire `player_command`.
    command(&mut c, "server").await;
    let _list_msg = expect(&mut c, ids.play_cb_system_chat).await;
    assert_eq!(
        proxy.call(
            "cmdguard",
            &serde_json::json!({"op": "data_get", "key": "last_cmd"})
        ),
        serde_json::Value::Null
    );

    // Backend command `/blocked arg1` is cancelled: player gets message, backend does NOT receive it.
    command(&mut c, "blocked arg1").await;
    let cancel_msg = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&cancel_msg.data, "Command blocked!"));
    assert_eq!(
        proxy.call(
            "cmdguard",
            &serde_json::json!({"op": "data_get", "key": "last_cmd"})
        ),
        serde_json::json!("seen")
    );

    // Backend command `/allowed foo` IS forwarded to backend (fake_backend echoes packets? Let's verify no cancel msg & ev doesn't error).
    // Note: fake_backend records `a:pkt:<id>` for play packets? Let's check by sending `/allowed foo` and verifying it doesn't send cancel msg and session stays alive.
    command(&mut c, "allowed foo").await;
    // Send a proxy command right after to prove `/allowed foo` produced no cancel message.
    command(&mut c, "server").await;
    let next_msg = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(
        contains(&next_msg.data, "Servers"),
        "expected /server output, not a cancel message"
    );
}

#[tokio::test]
async fn plugins_1_8_command_aliases() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let manifest = r#"{"abi":1,"name":"hubplug","version":"1.0","events":["command","tab_complete"],"commands":[{"name":"hub","description":"Go to hub","aliases":["h","lobby"]}]}"#;
    let resp = r#"{"reply":"&aHubReply","suggestions":["alpha","beta"]}"#;
    let wasm = wat_static_plugin(manifest, Some(resp), None);
    let mut plugins = Plugins::none();
    plugins
        .load_bytes("hubplug.wasm", &wasm, proxy.clone())
        .unwrap();
    proxy.set_plugins(plugins);

    // Join player and verify Brigadier commands packet contains `hub`, `h`, and `lobby`.
    let (mut c, _) = join_as(addr, "AliasUser", "localhost", None).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:AliasUser@127.0.0.1");
    let ids = crate::versions::ids(PROTO).unwrap();

    // Trigger a commands refresh so we can directly inspect the injected Brigadier tree.
    proxy.broadcast(|| crate::session::Control::RefreshCommands);
    let cmds_pkt = expect(&mut c, ids.play_cb_commands).await;
    assert!(contains(&cmds_pkt.data, "hub"));
    assert!(contains(&cmds_pkt.data, "lobby"));

    // In-game alias dispatch: `/h test`
    command(&mut c, "h test").await;
    let reply = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&reply.data, "HubReply"));

    // In-game tab-complete on alias: `/lobby a`
    let mut w = Writer::new();
    w.varint(7).string("/lobby a");
    c.send(&w.packet(ids.play_sb_suggestions_request))
        .await
        .unwrap();
    let sugg = expect(&mut c, ids.play_cb_suggestions).await;
    assert!(contains(&sugg.data, "alpha"));
    assert!(contains(&sugg.data, "beta"));

    // Console alias dispatch: `h test`
    match console::execute(&proxy, "h test").await {
        console::Outcome::Lines(lines) => assert_eq!(lines, vec!["HubReply"]),
        _ => panic!("expected console lines"),
    }
}

#[tokio::test]
async fn plugins_1_8_permissions_mutation_host_ops() {
    use crate::plugins::Host;

    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    // Create a `vip` group with `sweep.vip.perk` = true.
    proxy.perms.create_group("vip").await.unwrap();
    proxy
        .perms
        .set_group_node("vip", crate::perms::Node::new("sweep.vip.perk"))
        .await
        .unwrap();

    // Load two plugins: `denied` (no permissions cap) and `allowed` ("permissions": true).
    let mut plugins = Plugins::none();
    plugins
        .load_bytes(
            "denied.wasm",
            &wat_static_plugin(r#"{"abi":1,"name":"denied","version":"1.0"}"#, None, None),
            proxy.clone(),
        )
        .unwrap();
    plugins
        .load_bytes(
            "allowed.wasm",
            &wat_static_plugin(
                r#"{"abi":1,"name":"allowed","version":"1.0","permissions":true}"#,
                None,
                None,
            ),
            proxy.clone(),
        )
        .unwrap();
    proxy.set_plugins(plugins);

    let (_c, _) = join_as(addr, "PermUser", "localhost", None).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:PermUser@127.0.0.1");

    // 1. Plugin without `"permissions": true` is rejected on all 4 ops.
    for req in [
        serde_json::json!({"op": "perm_user_set", "player": "PermUser", "permission": "demo.a"}),
        serde_json::json!({"op": "perm_user_unset", "player": "PermUser", "permission": "demo.a"}),
        serde_json::json!({"op": "perm_user_group_add", "player": "PermUser", "group": "vip"}),
        serde_json::json!({"op": "perm_user_group_remove", "player": "PermUser", "group": "vip"}),
    ] {
        let res = proxy.call("denied", &req);
        assert!(
            res.get("error").is_some(),
            "expected capability error for {req}, got {res}"
        );
    }

    // 2. perm_user_set (global & server-scoped & expiry)
    assert_eq!(
        proxy.call(
            "allowed",
            &serde_json::json!({
                "op": "has_permission",
                "player": "PermUser",
                "permission": "demo.fly"
            })
        ),
        serde_json::json!(false)
    );
    assert_eq!(
        proxy.call(
            "allowed",
            &serde_json::json!({
                "op": "perm_user_set",
                "player": "PermUser",
                "permission": "demo.fly",
                "value": true,
                "server": "a",
                "expiry_secs": 3600
            })
        ),
        serde_json::json!({"ok": true})
    );
    assert_eq!(
        proxy.call(
            "allowed",
            &serde_json::json!({
                "op": "has_permission",
                "player": "PermUser",
                "permission": "demo.fly"
            })
        ),
        serde_json::json!(true)
    );

    // 3. perm_user_unset (server-scoped)
    assert_eq!(
        proxy.call(
            "allowed",
            &serde_json::json!({
                "op": "perm_user_unset",
                "player": "PermUser",
                "permission": "demo.fly",
                "server": "a"
            })
        ),
        serde_json::json!({"ok": true, "removed": true})
    );
    assert_eq!(
        proxy.call(
            "allowed",
            &serde_json::json!({
                "op": "perm_user_unset",
                "player": "PermUser",
                "permission": "demo.fly",
                "server": "a"
            })
        ),
        serde_json::json!({"ok": true, "removed": false})
    );
    assert_eq!(
        proxy.call(
            "allowed",
            &serde_json::json!({
                "op": "has_permission",
                "player": "PermUser",
                "permission": "demo.fly"
            })
        ),
        serde_json::json!(false)
    );

    // 4. perm_user_group_add / perm_user_group_remove
    assert!(
        proxy
            .call(
                "allowed",
                &serde_json::json!({
                    "op": "perm_user_group_add",
                    "player": "PermUser",
                    "group": "nonexistent"
                })
            )
            .get("error")
            .is_some()
    );
    assert_eq!(
        proxy.call(
            "allowed",
            &serde_json::json!({
                "op": "perm_user_group_add",
                "player": "PermUser",
                "group": "vip",
                "expiry_secs": 3600
            })
        ),
        serde_json::json!({"ok": true})
    );
    assert_eq!(
        proxy.call(
            "allowed",
            &serde_json::json!({
                "op": "has_permission",
                "player": "PermUser",
                "permission": "sweep.vip.perk"
            })
        ),
        serde_json::json!(true)
    );
    assert_eq!(
        proxy.call(
            "allowed",
            &serde_json::json!({
                "op": "perm_user_group_remove",
                "player": "PermUser",
                "group": "vip"
            })
        ),
        serde_json::json!({"ok": true, "removed": true})
    );
    assert_eq!(
        proxy.call(
            "allowed",
            &serde_json::json!({
                "op": "has_permission",
                "player": "PermUser",
                "permission": "sweep.vip.perk"
            })
        ),
        serde_json::json!(false)
    );
}
