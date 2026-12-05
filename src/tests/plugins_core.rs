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

#[tokio::test]
async fn plugin_end_to_end_and_login_deny() {
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let manifest = r#"{"abi":1,"name":"testplug","version":"1.0.0","events":["connected","command"],"commands":[{"name":"ping","description":"Ping"}]}"#;
    let host_msg = r#"{"op":"message","player":"Tester","text":"&aWelcome from plugin"}"#;
    let reply = r#"{"reply":"pong"}"#;
    let wat_src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 1)
            (global $heap (mut i32) (i32.const 4096))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 1024) "{h_esc}")
            (data (i32.const 2048) "{r_esc}")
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
                ;; event "connected" has 'n' (110) at offset 12; event "command" has 'm' (109).
                (if (result i64) (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 12))) (i32.const 110))
                    (then
                        (drop (call $host_call (i32.const 1024) (i32.const {h_len})))
                        (i64.const 0)
                    )
                    (else
                        (call $pack (i32.const 2048) (i32.const {r_len}))
                    )
                )
            )
        )
        "#,
        m_esc = wat_escape(manifest),
        h_esc = wat_escape(host_msg),
        r_esc = wat_escape(reply),
        m_len = manifest.len(),
        h_len = host_msg.len(),
        r_len = reply.len(),
    );
    let wasm = wat::parse_str(&wat_src).unwrap();
    let mut plugins = Plugins::none();
    plugins
        .load_bytes("testplug.wasm", &wasm, proxy.as_ref())
        .unwrap();
    proxy.set_plugins(plugins);

    // Console `plugins` lists it, and console `ping` gets "pong".
    let Outcome::Lines(lines) = console::execute(&proxy, "plugins").await else {
        panic!("expected lines");
    };
    assert!(
        lines
            .iter()
            .any(|l| l.contains("testplug") && l.contains("1.0.0")),
        "{lines:?}"
    );

    let Outcome::Lines(lines) = console::execute(&proxy, "ping").await else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["pong"]);

    // Join: client receives the welcome message sent via host_call on `connected`.
    let mut c = join(addr).await;
    let welcome = expect(&mut c, 0x6C).await;
    assert!(contains(&welcome.data, "Welcome from plugin"));

    // /ping in game gets "pong".
    command(&mut c, "ping").await;
    let pong = expect(&mut c, 0x6C).await;
    assert!(contains(&pong.data, "pong"));

    // Separate proxy with a plugin denying `login`.
    let a2 = fake_backend("a", tx).await;
    let (addr2, proxy2, _dir2) = start_proxy_with(ProxyOpts::default(), &[("a", a2)]).await;
    let deny_manifest = r#"{"abi":1,"name":"gate","version":"1.0.0","events":["login"]}"#;
    let deny_resp = r#"{"deny":"&cDenied by plugin"}"#;
    let deny_src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 1)
            (global $heap (mut i32) (i32.const 4096))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 1024) "{r_esc}")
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
                (call $pack (i32.const 1024) (i32.const {r_len}))
            )
        )
        "#,
        m_esc = wat_escape(deny_manifest),
        r_esc = wat_escape(deny_resp),
        m_len = deny_manifest.len(),
        r_len = deny_resp.len(),
    );
    let mut plugins2 = Plugins::none();
    plugins2
        .load_bytes(
            "gate.wasm",
            &wat::parse_str(&deny_src).unwrap(),
            proxy2.as_ref(),
        )
        .unwrap();
    proxy2.set_plugins(plugins2);

    let mut c2 = Conn::new(TcpStream::connect(addr2).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c2.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("Tester").uuid(&uuid::Uuid::nil());
    c2.send(&w.packet(0x00)).await.unwrap();
    let disc = expect(&mut c2, 0x00).await;
    assert!(contains(&disc.data, "Denied by plugin"));
}

#[tokio::test]
async fn plugin_send_from_command_does_not_deadlock() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let b = fake_backend("b", tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a), ("b", b)]).await;

    let manifest = r#"{"abi":1,"name":"mover","version":"1.0.0","events":["command","switch","connected"],"commands":[{"name":"go"}]}"#;
    let send_req = r#"{"op":"send","player":"Tester","server":"b"}"#;
    let reply = r#"{"reply":"moving"}"#;
    let wat_src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 1)
            (global $heap (mut i32) (i32.const 4096))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 1024) "{s_esc}")
            (data (i32.const 2048) "{r_esc}")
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
                ;; event "command" has 'm' (109) at offset 12.
                (if (result i64) (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 12))) (i32.const 109))
                    (then
                        (drop (call $host_call (i32.const 1024) (i32.const {s_len})))
                        (call $pack (i32.const 2048) (i32.const {r_len}))
                    )
                    (else
                        (i64.const 0)
                    )
                )
            )
        )
        "#,
        m_esc = wat_escape(manifest),
        s_esc = wat_escape(send_req),
        r_esc = wat_escape(reply),
        m_len = manifest.len(),
        s_len = send_req.len(),
        r_len = reply.len(),
    );
    let mut plugins = Plugins::none();
    plugins
        .load_bytes(
            "mover.wasm",
            &wat::parse_str(&wat_src).unwrap(),
            proxy.as_ref(),
        )
        .unwrap();
    proxy.set_plugins(plugins);

    let mut c = join(addr).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Tester@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    command(&mut c, "go").await;
    let reply_pkt = expect(&mut c, 0x6C).await;
    assert!(contains(&reply_pkt.data, "moving"));
    let conn_pkt = expect(&mut c, 0x6C).await;
    assert!(contains(&conn_pkt.data, "Connecting to "));
    expect(&mut c, 0x0F).await;
    expect(&mut c, 0x69).await;
    c.send(&Packet::new(0x0C, vec![])).await.unwrap();
    assert_eq!(client_configure(&mut c).await, "b");
}

#[tokio::test]
async fn host_ops_and_data_persistence() {
    use crate::plugins::Host;
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    // data_set / data_get round-trip and delete on null
    assert_eq!(
        proxy.call("myplug", &serde_json::json!({"op": "data_get", "key": "k"})),
        serde_json::Value::Null
    );
    assert_eq!(
        proxy.call(
            "myplug",
            &serde_json::json!({"op": "data_set", "key": "k", "value": {"n": 42}})
        ),
        serde_json::json!({"ok": true})
    );
    assert_eq!(
        proxy.call("myplug", &serde_json::json!({"op": "data_get", "key": "k"})),
        serde_json::json!({"n": 42})
    );
    assert_eq!(
        proxy.call(
            "myplug",
            &serde_json::json!({"op": "data_set", "key": "k", "value": null})
        ),
        serde_json::json!({"ok": true})
    );
    assert_eq!(
        proxy.call("myplug", &serde_json::json!({"op": "data_get", "key": "k"})),
        serde_json::Value::Null
    );

    let _c = join(addr).await;
    let players = proxy.call("myplug", &serde_json::json!({"op": "players"}));
    assert_eq!(players.as_array().unwrap().len(), 1);
    assert_eq!(players[0]["name"], "Tester");
    assert_eq!(players[0]["server"], "a");

    let servers = proxy.call("myplug", &serde_json::json!({"op": "servers"}));
    assert_eq!(servers[0]["name"], "a");
    assert_eq!(servers[0]["players"], 1);

    assert_eq!(
        proxy.call(
            "myplug",
            &serde_json::json!({"op": "has_permission", "player": "Tester", "permission": "x.y"})
        ),
        serde_json::Value::Bool(false)
    );
    console::execute(&proxy, "perm user tester permission set x.y true").await;
    assert_eq!(
        proxy.call(
            "myplug",
            &serde_json::json!({"op": "has_permission", "player": "Tester", "permission": "x.y"})
        ),
        serde_json::Value::Bool(true)
    );
}

#[tokio::test]
async fn plugins_1_1_timer_chat_plugin_message_and_console() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let manifest = r#"{"abi":1,"name":"p11","version":"1.1.0","events":["connected","timer","chat","plugin_message"],"channels":["test:chan"],"console":true}"#;
    let sched_req = r#"{"op":"schedule","id":"t1","after_secs":1}"#;
    let timer_msg = r#"{"op":"message","player":"Tester","text":"&aTimer fired!"}"#;
    let console_req = r#"{"op":"console","command":"alert ConsoleOk"}"#;
    let chat_msg = r#"{"op":"message","player":"Tester","text":"&bSawChat"}"#;
    let pm_req = r#"{"op":"plugin_message","player":"Tester","channel":"test:chan","data":"AQID","to":"client"}"#;

    let wat_src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 1)
            (global $heap (mut i32) (i32.const 4096))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 512) "{sched_esc}")
            (data (i32.const 1024) "{tmsg_esc}")
            (data (i32.const 1536) "{con_esc}")
            (data (i32.const 2048) "{cmsg_esc}")
            (data (i32.const 2560) "{pm_esc}")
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
                (local $b0 i32)
                (local.set $b0 (i32.load8_u (i32.add (local.get $ptr) (i32.const 10))))
                (if (i32.eq (local.get $b0) (i32.const 116))
                    (then
                        (drop (call $host_call (i32.const 1024) (i32.const {tmsg_len})))
                        (drop (call $host_call (i32.const 1536) (i32.const {con_len})))
                        (return (i64.const 0))
                    )
                )
                (if (i32.eq (local.get $b0) (i32.const 112))
                    (then
                        (drop (call $host_call (i32.const 2560) (i32.const {pm_len})))
                        (return (i64.const 0))
                    )
                )
                (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 11))) (i32.const 111))
                    (then
                        (drop (call $host_call (i32.const 512) (i32.const {sched_len})))
                    )
                    (else
                        (drop (call $host_call (i32.const 2048) (i32.const {cmsg_len})))
                    )
                )
                (i64.const 0)
            )
        )
        "#,
        m_esc = wat_escape(manifest),
        sched_esc = wat_escape(sched_req),
        tmsg_esc = wat_escape(timer_msg),
        con_esc = wat_escape(console_req),
        cmsg_esc = wat_escape(chat_msg),
        pm_esc = wat_escape(pm_req),
        m_len = manifest.len(),
        sched_len = sched_req.len(),
        tmsg_len = timer_msg.len(),
        con_len = console_req.len(),
        cmsg_len = chat_msg.len(),
        pm_len = pm_req.len(),
    );
    let mut plugins = Plugins::none();
    plugins
        .load_bytes(
            "p11.wasm",
            &wat::parse_str(&wat_src).unwrap(),
            proxy.as_ref(),
        )
        .unwrap();
    proxy.set_plugins(plugins);

    let mut c = join(addr).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Tester@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    let mut w = Writer::new();
    w.string("hello chat");
    c.send(&w.packet(0x06)).await.unwrap();
    let saw_chat = expect(&mut c, 0x6C).await;
    assert!(contains(&saw_chat.data, "SawChat"));

    let mut w = Writer::new();
    w.string("test:chan").bytes(&[4, 5]);
    c.send(&w.packet(0x12)).await.unwrap();
    let pm_reply = expect(&mut c, 0x19).await;
    let mut r = pm_reply.reader();
    assert_eq!(r.string(64).unwrap(), "test:chan");
    assert_eq!(r.remaining(), &[1, 2, 3]);

    let mut got_timer = false;
    let mut got_console = false;
    for _ in 0..2 {
        let pkt = expect(&mut c, 0x6C).await;
        if contains(&pkt.data, "Timer fired!") {
            got_timer = true;
        }
        if contains(&pkt.data, "ConsoleOk") {
            got_console = true;
        }
    }
    assert!(got_timer && got_console);
}

#[tokio::test]
async fn plugins_1_2_players_meta_and_ping_from_keepalive() {
    use crate::plugins::Host;
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let wasm = wat_host_caller_plugin("p12meta", "checkplayers", r#"{"op":"players"}"#);
    let mut plugins = Plugins::none();
    plugins
        .load_bytes("p12meta.wasm", &wasm, proxy.as_ref())
        .unwrap();
    proxy.set_plugins(plugins);

    // Set default group prefix via console command (quoted so trailing space is preserved).
    let Outcome::Lines(lines) =
        console::execute(&proxy, r#"perm group default meta setprefix 10 "&7[P] ""#).await
    else {
        panic!("expected lines");
    };
    assert!(lines.iter().any(|l| l.contains(r#""&7[P] ""#)), "{lines:?}");

    let mut c = join(addr).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Tester@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    // Before any keep-alive, ping is null and meta fields are populated.
    let players = proxy.call("p12meta", &serde_json::json!({"op": "players"}));
    assert_eq!(players[0]["group"], "default");
    assert_eq!(players[0]["prefix"], "&7[P] ");
    assert_eq!(players[0]["suffix"], serde_json::Value::Null);
    assert_eq!(players[0]["weight"], 0);
    assert_eq!(players[0]["ping"], serde_json::Value::Null);

    // Also verify from inside the WASM plugin via /checkplayers.
    let Outcome::Lines(lines) = console::execute(&proxy, "checkplayers").await else {
        panic!("expected lines");
    };
    assert!(lines[0].contains("'prefix':'[P] '"), "{lines:?}");
    assert!(lines[0].contains("'group':'default'"), "{lines:?}");
    assert!(lines[0].contains("'weight':0"), "{lines:?}");
    assert!(lines[0].contains("'ping':null"), "{lines:?}");

    // Trigger keepalive from backend -> client waits 10ms -> answers -> players op shows ping.
    command(&mut c, "keepalive").await;
    assert_eq!(next_event(&mut ev).await, "a:command:keepalive");
    let ka = expect(&mut c, 0x26).await;
    let ka_id = ka.reader().i64().unwrap();
    assert_eq!(ka_id, 987_654_321);

    tokio::time::sleep(Duration::from_millis(10)).await;
    c.send(&Packet::new(0x18, ka_id.to_be_bytes().to_vec()))
        .await
        .unwrap();
    assert_eq!(next_event(&mut ev).await, "a:keepalive:987654321");

    let players = proxy.call("p12meta", &serde_json::json!({"op": "players"}));
    let ping = players[0]["ping"]
        .as_u64()
        .expect("ping should be measured");
    assert!(ping >= 5, "expected ping >= 5ms, got {ping}");
}

#[tokio::test]
async fn plugins_1_2_config_and_ms_timer() {
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let manifest = r#"{"abi":1,"name":"cfgms","version":"1.2.0","events":["connected","timer","command"],"commands":[{"name":"readcfg"}]}"#;
    let cfg_req = r#"{"op":"config","default":"greeting = \"hello\"\ninterval_ms = 60\n"}"#;
    let sched_req = r#"{"op":"schedule","id":"fast","after_ms":60}"#;
    let timer_msg = r#"{"op":"message","player":"Tester","text":"&aMsTimerFired"}"#;
    let prefix = r#"{"reply":"#;
    let suffix = r#"}"#;

    let wat_src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 1)
            (global $heap (mut i32) (i32.const 4096))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 512) "{cfg_esc}")
            (data (i32.const 1024) "{sched_esc}")
            (data (i32.const 1536) "{tmsg_esc}")
            (data (i32.const 2048) "{pfx_esc}")
            (data (i32.const 2064) "{sfx_esc}")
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
                (local $b i32)
                (local $res i64)
                (local $rptr i32)
                (local $rlen i32)
                (local $out i32)
                (local $i i32)
                (local $ch i32)
                ;; event "timer" has 't' (116) at offset 10; "command" has 'm' (109) at offset 12.
                (local.set $b (i32.load8_u (i32.add (local.get $ptr) (i32.const 10))))
                (if (i32.eq (local.get $b) (i32.const 116))
                    (then
                        (drop (call $host_call (i32.const 1536) (i32.const {tmsg_len})))
                        (return (i64.const 0))
                    )
                )
                (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 12))) (i32.const 109))
                    (then
                        (local.set $res (call $host_call (i32.const 512) (i32.const {cfg_len})))
                        (local.set $rptr (i32.wrap_i64 (i64.shr_u (local.get $res) (i64.const 32))))
                        (local.set $rlen (i32.wrap_i64 (local.get $res)))
                        (local.set $out (global.get $heap))
                        (global.set $heap (i32.add (local.get $out) (i32.add (local.get $rlen) (i32.const 32))))
                        (memory.copy (local.get $out) (i32.const 2048) (i32.const {pfx_len}))
                        (i32.store8 (i32.add (local.get $out) (i32.const {pfx_len})) (i32.const 34))
                        (local.set $i (i32.const 0))
                        (block $done
                            (loop $loop
                                (br_if $done (i32.ge_u (local.get $i) (local.get $rlen)))
                                (local.set $ch (i32.load8_u (i32.add (local.get $rptr) (local.get $i))))
                                (if (i32.eq (local.get $ch) (i32.const 34))
                                    (then (local.set $ch (i32.const 39)))
                                )
                                (i32.store8
                                    (i32.add (local.get $out) (i32.add (i32.const {pfx_plus1}) (local.get $i)))
                                    (local.get $ch)
                                )
                                (local.set $i (i32.add (local.get $i) (i32.const 1)))
                                (br $loop)
                            )
                        )
                        (i32.store8
                            (i32.add (local.get $out) (i32.add (i32.const {pfx_plus1}) (local.get $rlen)))
                            (i32.const 34)
                        )
                        (memory.copy
                            (i32.add (local.get $out) (i32.add (i32.const {pfx_plus2}) (local.get $rlen)))
                            (i32.const 2064)
                            (i32.const {sfx_len})
                        )
                        (return (call $pack (local.get $out) (i32.add (local.get $rlen) (i32.const {wrap_len}))))
                    )
                )
                ;; connected: schedule 60ms timer
                (drop (call $host_call (i32.const 1024) (i32.const {sched_len})))
                (i64.const 0)
            )
        )
        "#,
        m_esc = wat_escape(manifest),
        m_len = manifest.len(),
        cfg_esc = wat_escape(cfg_req),
        cfg_len = cfg_req.len(),
        sched_esc = wat_escape(sched_req),
        sched_len = sched_req.len(),
        tmsg_esc = wat_escape(timer_msg),
        tmsg_len = timer_msg.len(),
        pfx_esc = wat_escape(prefix),
        pfx_len = prefix.len(),
        pfx_plus1 = prefix.len() + 1,
        pfx_plus2 = prefix.len() + 2,
        sfx_esc = wat_escape(suffix),
        sfx_len = suffix.len(),
        wrap_len = prefix.len() + 2 + suffix.len(),
    );
    let mut plugins = Plugins::none();
    plugins
        .load_bytes(
            "cfgms.wasm",
            &wat::parse_str(&wat_src).unwrap(),
            proxy.as_ref(),
        )
        .unwrap();
    proxy.set_plugins(plugins);

    // Command triggers config op: writes default file and returns parsed JSON.
    let Outcome::Lines(lines) = console::execute(&proxy, "readcfg").await else {
        panic!("expected lines");
    };
    let parsed: serde_json::Value = serde_json::from_str(&lines[0].replace('\'', "\"")).unwrap();
    assert_eq!(
        parsed,
        serde_json::json!({"greeting": "hello", "interval_ms": 60})
    );
    let cfg_path = proxy.plugins_dir().join("cfgms.toml");
    assert_eq!(
        std::fs::read_to_string(&cfg_path).unwrap(),
        "greeting = \"hello\"\ninterval_ms = 60\n"
    );

    // Joining triggers connected -> 60ms timer -> fires well under 500ms.
    let mut c = join(addr).await;
    let pkt = tokio::time::timeout(Duration::from_millis(500), c.read())
        .await
        .expect("ms timer did not fire within 500ms")
        .unwrap();
    assert_eq!(pkt.id, 0x6C);
    assert!(contains(&pkt.data, "MsTimerFired"));

    // Verify proxy and time ops too.
    use crate::plugins::Host;
    let pinfo = proxy.call("cfgms", &serde_json::json!({"op": "proxy"}));
    assert_eq!(
        pinfo,
        serde_json::json!({
            "online": 1,
            "max": 10,
            "version": env!("CARGO_PKG_VERSION"),
        })
    );
    let tinfo = proxy.call("cfgms", &serde_json::json!({"op": "time"}));
    assert!(tinfo["unix_ms"].as_u64().unwrap() > 1_700_000_000_000);
}

#[tokio::test]
async fn plugins_1_2_switch_seamless_vs_reconfiguration() {
    use crate::plugins::Host;
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx.clone()).await;
    let b = fake_backend("b", ev_tx.clone()).await;
    let m = fake_backend("modded", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: true,
            ..Default::default()
        },
        &[("a", a), ("b", b), ("modded", m)],
    )
    .await;

    let mut c = join(addr).await;

    // Activate header and sidebar on server a
    proxy.call(
        "swplug",
        &serde_json::json!({
            "op": "tab",
            "updates": [{"player": "Tester", "header": "&bHead", "footer": "&7Foot"}]
        }),
    );
    expect(&mut c, 0x6D).await;

    proxy.call(
        "swplug",
        &serde_json::json!({
            "op": "sidebar",
            "updates": [{"player": "Tester", "title": "&bSB", "lines": ["&fLine"]}]
        }),
    );
    expect(&mut c, 0x5E).await; // create objective
    expect(&mut c, 0x61).await; // score
    expect(&mut c, 0x57).await; // display slot 1

    // 1. Seamless switch to b: re-sends header/footer, does NOT re-create objective
    command(&mut c, "server b").await;
    let msg = expect(&mut c, 0x6C).await;
    assert!(contains(&msg.data, "Connecting to "));
    expect(&mut c, 0x0F).await; // title clear
    let hf = expect(&mut c, 0x6D).await; // header/footer re-sent
    assert!(contains(&hf.data, "Head"));
    let welcome = expect(&mut c, 0x6C).await; // straight to b's play packets
    assert!(contains(&welcome.data, "welcome to b"));
    expect(&mut c, 0x11).await; // command tree

    // 2. Reconfiguration switch to modded: re-creates objective after config finishes
    command(&mut c, "server modded").await;
    expect(&mut c, 0x6C).await; // Connecting to modded
    expect(&mut c, 0x0F).await; // title clear
    expect(&mut c, 0x69).await; // start configuration
    c.send(&Packet::new(0x0C, vec![])).await.unwrap(); // config ack

    expect(&mut c, 0x01).await; // sweep:server
    expect(&mut c, 0x07).await; // registry data
    expect(&mut c, 0x03).await; // finish configuration
    c.send(&Packet::new(0x03, vec![])).await.unwrap(); // finish ack -> re-enters PLAY

    let hf2 = expect(&mut c, 0x6D).await;
    assert!(contains(&hf2.data, "Head"));
    let obj2 = expect(&mut c, 0x5E).await;
    let mut r = obj2.reader();
    assert_eq!(r.string(32767).unwrap(), "sweep_sidebar");
    assert_eq!(r.bytes(1).unwrap()[0], 0); // create
    expect(&mut c, 0x61).await; // score
    expect(&mut c, 0x57).await; // display objective
    let welcome_m = expect(&mut c, 0x6C).await;
    assert!(contains(&welcome_m.data, "welcome to modded"));
    expect(&mut c, 0x11).await;
}

#[tokio::test]
async fn plugins_1_3_http_success_allowlist_redirect_and_body_cap() {
    use crate::plugins::Host;

    let ok_addr = spawn_http_server("200 OK", "", b"hello from local server".to_vec()).await;
    let redir_addr =
        spawn_http_server("302 Found", "Location: /other\r\n", b"moved".to_vec()).await;
    let big_body = vec![b'x'; 100 * 1024];
    let big_addr = spawn_http_server("200 OK", "", big_body).await;

    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let (_addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let m_ok = r#"{"abi":1,"name":"http_ok","version":"1.3.0","events":["command","http_response"],"commands":[{"name":"httpok"}],"http":["127.0.0.1"]}"#;
    let req_ok = format!(r#"{{"op":"http","url":"http://{ok_addr}/hello"}}"#);

    let m_redir = r#"{"abi":1,"name":"http_redir","version":"1.3.0","events":["command","http_response"],"commands":[{"name":"httpredir"}],"http":["127.0.0.1"]}"#;
    let req_redir = format!(r#"{{"op":"http","url":"http://{redir_addr}/go"}}"#);

    let m_big = r#"{"abi":1,"name":"http_big","version":"1.3.0","events":["command","http_response"],"commands":[{"name":"httpbig"}],"http":["127.0.0.1"]}"#;
    let req_big = format!(r#"{{"op":"http","url":"http://{big_addr}/big"}}"#);

    let mut plugins = Plugins::none();
    plugins
        .load_bytes(
            "01_ok.wasm",
            &wat_http_tester_plugin(m_ok, &req_ok),
            proxy.as_ref(),
        )
        .unwrap();
    plugins
        .load_bytes(
            "02_redir.wasm",
            &wat_http_tester_plugin(m_redir, &req_redir),
            proxy.as_ref(),
        )
        .unwrap();
    plugins
        .load_bytes(
            "03_big.wasm",
            &wat_http_tester_plugin(m_big, &req_big),
            proxy.as_ref(),
        )
        .unwrap();
    proxy.set_plugins(plugins);

    // 1) 200 OK with body and matching id.
    let Outcome::Lines(lines) = console::execute(&proxy, "httpok").await else {
        panic!("expected lines");
    };
    let call_res: serde_json::Value = serde_json::from_str(&lines[0].replace('\'', "\"")).unwrap();
    let id_ok = call_res["id"].as_u64().expect("expected numeric id");

    let raw_ev = wait_for_data(&proxy, "http_ok", "resp").await;
    let raw_str = raw_ev.as_str().unwrap().replace('\'', "\"");
    let ev: serde_json::Value =
        serde_json::from_str(&raw_str).unwrap_or_else(|e| panic!("bad resp json `{raw_str}`: {e}"));
    assert_eq!(
        ev,
        serde_json::json!({
            "event": "http_response",
            "id": id_ok,
            "status": 200,
            "body": "hello from local server",
            "error": null,
        })
    );

    // 2) Host not in allowlist -> error.
    let denied = proxy.call(
        "http_ok",
        &serde_json::json!({"op": "http", "url": "http://not-allowed.example/test"}),
    );
    assert!(
        denied
            .get("error")
            .and_then(serde_json::Value::as_str)
            .is_some()
    );

    // 3) Redirects are not followed: 302 status delivered directly.
    let Outcome::Lines(lines) = console::execute(&proxy, "httpredir").await else {
        panic!("expected lines");
    };
    let call_redir: serde_json::Value =
        serde_json::from_str(&lines[0].replace('\'', "\"")).unwrap();
    let id_redir = call_redir["id"].as_u64().unwrap();
    assert!(id_redir > id_ok);

    let raw_redir = wait_for_data(&proxy, "http_redir", "resp").await;
    let ev_redir: serde_json::Value =
        serde_json::from_str(&raw_redir.as_str().unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(ev_redir["id"], id_redir);
    assert_eq!(ev_redir["status"], 302);
    assert_eq!(ev_redir["body"], "moved");
    assert!(ev_redir["error"].is_null());

    // 4) 100 KiB response body is cut to 64 KiB.
    let Outcome::Lines(lines) = console::execute(&proxy, "httpbig").await else {
        panic!("expected lines");
    };
    let call_big: serde_json::Value = serde_json::from_str(&lines[0].replace('\'', "\"")).unwrap();
    let id_big = call_big["id"].as_u64().unwrap();
    assert!(id_big > id_redir);

    let raw_big = wait_for_data(&proxy, "http_big", "resp").await;
    let ev_big: serde_json::Value =
        serde_json::from_str(&raw_big.as_str().unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(ev_big["id"], id_big);
    assert_eq!(ev_big["status"], 200);
    let body_str = ev_big["body"].as_str().unwrap();
    assert_eq!(body_str.len(), 64 * 1024);
    assert!(body_str.bytes().all(|b| b == b'x'));
}

#[tokio::test]
async fn plugins_1_3_http_inflight_limit_and_decrement() {
    use crate::plugins::Host;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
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
                let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                let _ = stream.write_all(resp).await;
                let _ = stream.flush().await;
                let _ = stream.shutdown().await;
            });
        }
    });

    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let (_paddr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let manifest = r#"{"abi":1,"name":"lim","version":"1.3.0","events":["http_response"],"http":["127.0.0.1"]}"#;
    let wasm = wat_http_tester_plugin(manifest, "{}");
    let mut plugins = Plugins::none();
    plugins
        .load_bytes("lim.wasm", &wasm, proxy.as_ref())
        .unwrap();
    proxy.set_plugins(plugins);

    let req = serde_json::json!({"op": "http", "url": format!("http://{addr}/slow")});
    for _ in 0..32 {
        let res = proxy.call("lim", &req);
        assert!(res.get("id").is_some(), "expected id, got {res}");
    }
    let over = proxy.call("lim", &req);
    assert!(
        over.get("error").is_some(),
        "expected error on 33rd request, got {over}"
    );

    // Release held server responses; in-flight counter must drop back down.
    let _ = release_tx.send(true);
    let raw_ev = wait_for_data(&proxy, "lim", "resp").await;
    let ev: serde_json::Value =
        serde_json::from_str(&raw_ev.as_str().unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(ev["status"], 200);
    assert_eq!(ev["body"], "ok");

    let mut recovered = false;
    for _ in 0..50 {
        let res = proxy.call("lim", &req);
        if res.get("id").is_some() {
            recovered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        recovered,
        "in-flight counter did not decrement after completion"
    );
}

#[tokio::test]
async fn plugins_1_3_login_hold_deny_allow_timeout_and_disconnect() {
    use crate::plugins::Host;

    // 1) Hold, then timer (after_ms 100) calls login_decision deny -> client gets deny message.
    let (tx1, _ev1) = mpsc::unbounded_channel();
    let a1 = fake_backend("a", tx1).await;
    let (addr1, proxy1, _dir1) = start_proxy_with(ProxyOpts::default(), &[("a", a1)]).await;
    let mut plugins1 = Plugins::none();
    plugins1
        .load_bytes(
            "hold_deny.wasm",
            &wat_login_hold_plugin(
                "holddeny",
                3000,
                Some(r#"{"op":"login_decision","player":"tester","deny":"&cVPN blocked"}"#),
            ),
            proxy1.as_ref(),
        )
        .unwrap();
    proxy1.set_plugins(plugins1);

    let mut c1 = Conn::new(TcpStream::connect(addr1).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c1.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("Tester").uuid(&uuid::Uuid::nil());
    c1.send(&w.packet(0x00)).await.unwrap();
    let disc = expect(&mut c1, 0x00).await;
    assert!(contains(&disc.data, "VPN blocked"));
    assert_eq!(
        proxy1.call(
            "holddeny",
            &serde_json::json!({"op": "data_get", "key": "dec"})
        ),
        serde_json::json!({"ok": true})
    );

    // 2) Hold, then timer (after_ms 100) calls login_decision allow -> client joins.
    let (tx2, _ev2) = mpsc::unbounded_channel();
    let a2 = fake_backend("a", tx2).await;
    let (addr2, proxy2, _dir2) = start_proxy_with(ProxyOpts::default(), &[("a", a2)]).await;
    let mut plugins2 = Plugins::none();
    plugins2
        .load_bytes(
            "hold_allow.wasm",
            &wat_login_hold_plugin(
                "holdallow",
                3000,
                Some(r#"{"op":"login_decision","player":"Tester","deny":null}"#),
            ),
            proxy2.as_ref(),
        )
        .unwrap();
    proxy2.set_plugins(plugins2);

    let _c2 = join(addr2).await;
    assert_eq!(
        proxy2.call(
            "holdallow",
            &serde_json::json!({"op": "data_get", "key": "dec"})
        ),
        serde_json::json!({"ok": true})
    );

    // 3) Hold never decided -> client joins after the hold time and a warning is logged.
    #[derive(Clone, Default)]
    struct LogBuf(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for LogBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let logs = LogBuf::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer({
            let logs = logs.clone();
            move || logs.clone()
        })
        .finish();
    let _log_guard = tracing::subscriber::set_default(subscriber);

    let (tx3, _ev3) = mpsc::unbounded_channel();
    let a3 = fake_backend("a", tx3).await;
    let (addr3, proxy3, _dir3) = start_proxy_with(ProxyOpts::default(), &[("a", a3)]).await;
    let mut plugins3 = Plugins::none();
    plugins3
        .load_bytes(
            "hold_timeout.wasm",
            &wat_login_hold_plugin("holdtimeout", 150, None),
            proxy3.as_ref(),
        )
        .unwrap();
    proxy3.set_plugins(plugins3);

    let started = std::time::Instant::now();
    let _c3 = join(addr3).await;
    assert!(
        started.elapsed() >= Duration::from_millis(120),
        "expected client join to wait for hold timeout"
    );
    let logged = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    assert!(
        logged.contains("holdtimeout"),
        "expected warning naming `holdtimeout`, got: {logged}"
    );

    // 4) Client disconnects while held -> pending hold entry is cleaned up.
    let (tx4, _ev4) = mpsc::unbounded_channel();
    let a4 = fake_backend("a", tx4).await;
    let (addr4, proxy4, _dir4) = start_proxy_with(ProxyOpts::default(), &[("a", a4)]).await;
    let mut plugins4 = Plugins::none();
    plugins4
        .load_bytes(
            "hold_disc.wasm",
            &wat_login_hold_plugin("holddisc", 5000, None),
            proxy4.as_ref(),
        )
        .unwrap();
    proxy4.set_plugins(plugins4);

    let mut c4 = Conn::new(TcpStream::connect(addr4).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c4.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("Tester").uuid(&uuid::Uuid::nil());
    c4.send(&w.packet(0x00)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(c4);

    let mut cleaned = false;
    for _ in 0..50 {
        // Wait until the joining entry is removed (session exited), then verify login_decision is false.
        let p = proxy4.call(
            "holddisc",
            &serde_json::json!({"op": "player", "name": "Tester"}),
        );
        if p.is_null() {
            let dec = proxy4.call(
                "holddisc",
                &serde_json::json!({"op": "login_decision", "player": "Tester", "deny": null}),
            );
            assert_eq!(dec, serde_json::json!({"ok": false}));
            cleaned = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        cleaned,
        "pending login hold was not cleaned up on disconnect"
    );
}

#[tokio::test]
async fn plugins_1_5_server_list_event_and_favicon_validation() {
    use crate::plugins::Host;

    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend_proto("a", 774, ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let too_many_players: Vec<String> = (1..=25).map(|i| format!("&aLine {i}")).collect();
    let r1 = serde_json::json!({
        "motd": "&bLine 1\n&7Line 2",
        "online": 120,
        "max": 500,
        "players": too_many_players,
        "version_name": "&cMaintenance",
        "version_protocol": -1,
        "favicon": "not-a-png-data-url"
    })
    .to_string();
    let r2 = serde_json::json!({
        "motd": "&4ShouldNotWin",
        "online": 999
    })
    .to_string();

    let mut plugins = Plugins::none();
    plugins
        .load_bytes(
            "01_motd.wasm",
            &wat_event_recorder_with_response("motd1", &["server_list"], Some(&r1)),
            proxy.as_ref(),
        )
        .unwrap();
    plugins
        .load_bytes(
            "02_motd2.wasm",
            &wat_event_recorder_with_response("motd2", &["server_list"], Some(&r2)),
            proxy.as_ref(),
        )
        .unwrap();
    proxy.set_plugins(plugins);

    let json = status_ping(addr, 774, "PLAY.Example.COM.").await;
    assert_eq!(json["version"]["name"], "§cMaintenance");
    assert_eq!(json["version"]["protocol"], -1);
    assert_eq!(json["players"]["online"], 120);
    assert_eq!(json["players"]["max"], 500);
    let sample = json["players"]["sample"].as_array().unwrap();
    assert_eq!(sample.len(), 20);
    assert_eq!(sample[0]["name"], "§aLine 1");
    assert_eq!(sample[0]["id"], "00000000-0000-0000-0000-000000000000");
    assert_eq!(sample[19]["name"], "§aLine 20");
    assert!(json["description"].is_object());
    let desc_str = json["description"].to_string();
    assert!(desc_str.contains("Line 1") && desc_str.contains("Line 2"));
    assert!(desc_str.contains("aqua"));
    // Invalid favicon must be ignored
    assert!(json.get("favicon").is_none());

    let raw_ev = proxy.call(
        "motd1",
        &serde_json::json!({"op": "data_get", "key": "last_event"}),
    );
    let ev_val: serde_json::Value =
        serde_json::from_str(&raw_ev.as_str().unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(
        ev_val,
        serde_json::json!({
            "event": "server_list",
            "address": "127.0.0.1",
            "protocol": 774,
            "host": "play.example.com",
        })
    );

    // Valid favicon is included; >64 KiB favicon is ignored
    let (ev_tx2, _ev2) = mpsc::unbounded_channel();
    let a2 = fake_backend_proto("a", 774, ev_tx2).await;
    let (addr2, proxy2, _dir2) = start_proxy_with(ProxyOpts::default(), &[("a", a2)]).await;
    let valid_fav = "data:image/png;base64,iVBORw0KGgo=";
    let mut plugins2 = Plugins::none();
    plugins2
        .load_bytes(
            "01_fav.wasm",
            &wat_event_recorder_with_response(
                "favok",
                &["server_list"],
                Some(&serde_json::json!({"favicon": valid_fav}).to_string()),
            ),
            proxy2.as_ref(),
        )
        .unwrap();
    proxy2.set_plugins(plugins2);
    let json2 = status_ping(addr2, 774, "localhost").await;
    assert_eq!(json2["favicon"], valid_fav);

    let (ev_tx3, _ev3) = mpsc::unbounded_channel();
    let a3 = fake_backend_proto("a", 774, ev_tx3).await;
    let (addr3, proxy3, _dir3) = start_proxy_with(ProxyOpts::default(), &[("a", a3)]).await;
    let oversized_fav = format!("data:image/png;base64,{}", "A".repeat(65 * 1024));
    let mut plugins3 = Plugins::none();
    plugins3
        .load_bytes(
            "01_favbig.wasm",
            &wat_event_recorder_with_response(
                "favbig",
                &["server_list"],
                Some(&serde_json::json!({"favicon": oversized_fav}).to_string()),
            ),
            proxy3.as_ref(),
        )
        .unwrap();
    proxy3.set_plugins(plugins3);
    let json3 = status_ping(addr3, 774, "localhost").await;
    assert!(json3.get("favicon").is_none());
}

#[tokio::test]
async fn plugins_1_5_chat_cancel_ack_and_message_filters() {
    use crate::plugins::Host;

    let proto = 774;
    let ids = crate::versions::ids(proto).unwrap();

    // 1) Chat cancel with message -> not forwarded, backend receives chat_ack(offset), player receives cancel message.
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend_proto("a", proto, ev_tx.clone()).await;
    let b = fake_backend_proto("b", proto, ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a), ("b", b)]).await;

    let mut plugins = Plugins::none();
    plugins
        .load_bytes(
            "01_false.wasm",
            &wat_event_recorder_with_response("noncancel", &["chat"], Some(r#"{"cancel":false}"#)),
            proxy.as_ref(),
        )
        .unwrap();
    plugins
        .load_bytes(
            "02_mute.wasm",
            &wat_event_recorder_with_response(
                "muter",
                &["chat", "switch"],
                Some(r#"{"cancel":"&cYou are muted"}"#),
            ),
            proxy.as_ref(),
        )
        .unwrap();
    proxy.set_plugins(plugins);

    let mut c_alice = join_proto(addr, "Alice", proto).await;
    let mut w = Writer::new();
    w.string("hello world")
        .bytes(&1000i64.to_be_bytes())
        .bytes(&2000i64.to_be_bytes())
        .bool(false) // no signature
        .varint(5) // offset
        .bytes(&[0u8; 3]) // acknowledged bitset
        .bytes(&[0u8]); // checksum (>= 770)
    c_alice.send(&w.packet(ids.play_sb_chat)).await.unwrap();

    let msg = expect(&mut c_alice, ids.play_cb_system_chat).await;
    assert!(contains(&msg.data, "You are muted"));
    assert_eq!(next_event(&mut ev).await, "a:chat_ack:5");
    assert!(
        tokio::time::timeout(Duration::from_millis(50), ev.recv())
            .await
            .is_err(),
        "cancelled chat must not be forwarded to backend"
    );

    // 2) Silent cancel ({"cancel": true}) on chat and switch
    let (ev_tx2, mut ev2) = mpsc::unbounded_channel();
    let a2 = fake_backend_proto("a", proto, ev_tx2.clone()).await;
    let b2 = fake_backend_proto("b", proto, ev_tx2).await;
    let (addr2, proxy2, _dir2) =
        start_proxy_with(ProxyOpts::default(), &[("a", a2), ("b", b2)]).await;
    let mut plugins2 = Plugins::none();
    plugins2
        .load_bytes(
            "01_silent.wasm",
            &wat_event_recorder_with_response(
                "silent",
                &["chat", "switch"],
                Some(r#"{"cancel":true}"#),
            ),
            proxy2.as_ref(),
        )
        .unwrap();
    proxy2.set_plugins(plugins2);

    let mut c1 = join_proto(addr2, "Alice", proto).await;
    let mut w = Writer::new();
    w.string("secret")
        .bytes(&1000i64.to_be_bytes())
        .bytes(&2000i64.to_be_bytes())
        .bool(false)
        .varint(9)
        .bytes(&[0u8; 3])
        .bytes(&[0u8]);
    c1.send(&w.packet(ids.play_sb_chat)).await.unwrap();
    assert_eq!(next_event(&mut ev2).await, "a:chat_ack:9");
    assert!(
        tokio::time::timeout(Duration::from_millis(50), c1.read())
            .await
            .is_err(),
        "silent cancel must not send a chat message to player"
    );

    // Switch with {"cancel": true} stays silent and does not switch
    let mut w = Writer::new();
    w.string("server b");
    c1.send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), c1.read())
            .await
            .is_err()
    );

    // 3) message op with server and permission filters and {"ok": true, "sent": N}
    let (ev_tx3, _ev3) = mpsc::unbounded_channel();
    let a3 = fake_backend_proto("a", proto, ev_tx3.clone()).await;
    let b3 = fake_backend_proto("b", proto, ev_tx3).await;
    let (addr3, proxy3, _dir3) =
        start_proxy_with(ProxyOpts::default(), &[("a", a3), ("b", b3)]).await;
    let mut c_a = join_proto(addr3, "Alice", proto).await;
    let mut c_b = join_proto(addr3, "Bob", proto).await;

    // Move Bob to server b
    let mut w = Writer::new();
    w.string("server b");
    c_b.send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
        .await
        .unwrap();
    expect(&mut c_b, ids.play_cb_system_chat).await; // Connecting to b...
    expect(&mut c_b, ids.play_cb_title_clear).await;
    expect(&mut c_b, ids.play_cb_start_config).await;
    c_b.send(&Packet::new(ids.play_sb_config_ack, vec![]))
        .await
        .unwrap();
    expect(&mut c_b, ids.cfg_cb_plugin).await;
    expect(&mut c_b, ids.cfg_cb_registry).await;
    expect(&mut c_b, ids.cfg_cb_finish).await;
    c_b.send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
        .await
        .unwrap();
    expect(&mut c_b, ids.play_cb_system_chat).await; // welcome to b
    expect(&mut c_b, ids.play_cb_commands).await;

    let res_b = proxy3.call(
        "chatplug",
        &serde_json::json!({"op": "message", "player": "*", "text": "&bOnlyB", "server": "b"}),
    );
    assert_eq!(res_b, serde_json::json!({"ok": true, "sent": 1}));
    let msg_b = expect(&mut c_b, ids.play_cb_system_chat).await;
    assert!(contains(&msg_b.data, "OnlyB"));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), c_a.read())
            .await
            .is_err()
    );

    console::execute(&proxy3, "perm user alice permission set chat.vip true").await;
    let res_perm = proxy3.call(
        "chatplug",
        &serde_json::json!({"op": "message", "player": "*", "text": "&eVipOnly", "permission": "chat.vip"}),
    );
    assert_eq!(res_perm, serde_json::json!({"ok": true, "sent": 1}));
    let msg_a = expect(&mut c_a, ids.play_cb_system_chat).await;
    assert!(contains(&msg_a.data, "VipOnly"));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), c_b.read())
            .await
            .is_err()
    );

    let res_all = proxy3.call(
        "chatplug",
        &serde_json::json!({"op": "message", "player": "*", "text": "&aEveryone"}),
    );
    assert_eq!(res_all, serde_json::json!({"ok": true, "sent": 2}));
    assert!(contains(
        &expect(&mut c_a, ids.play_cb_system_chat).await.data,
        "Everyone"
    ));
    assert!(contains(
        &expect(&mut c_b, ids.play_cb_system_chat).await.data,
        "Everyone"
    ));
}

#[tokio::test]
async fn plugins_1_5_nametag_teams_join_anti_override_and_disconnect() {
    use crate::plugins::Host;

    let proto = 774;
    let ids = crate::versions::ids(proto).unwrap();
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend_proto("a", proto, ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let mut c_alice = join_proto(addr, "Alice", proto).await;

    // 1) nametag op on Alice sends team add (mode 0) to Alice
    let res = proxy.call(
        "tagplug",
        &serde_json::json!({
            "op": "nametag",
            "updates": [{
                "player": "Alice",
                "prefix": "&c[Admin] ",
                "suffix": " &7*",
                "color": "red",
                "visible": true
            }]
        }),
    );
    assert_eq!(res, serde_json::json!({"ok": true, "updated": 1}));

    let add_alice = expect(&mut c_alice, ids.play_cb_teams).await;
    let alice_team_name = {
        let mut r = add_alice.reader();
        let tname = r.string(16).unwrap();
        assert_eq!(r.bytes(1).unwrap()[0], 0); // mode 0 add
        tname
    };
    assert!(alice_team_name.starts_with("~9999"));
    assert!(contains(&add_alice.data, "[Admin] "));
    assert!(contains(&add_alice.data, "Alice"));

    // 2) Bob joins later -> immediately receives Alice's team on join via set_all_looks(Looks::all())
    let stream_bob = TcpStream::connect(addr).await.unwrap();
    let mut c_bob = Conn::new(stream_bob);
    let mut w = Writer::new();
    w.varint(proto).string("localhost").u16(25565).varint(2);
    c_bob.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("Bob").uuid(&uuid::Uuid::nil());
    c_bob.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c_bob, 0x03).await;
    c_bob.set_compression(64);
    expect(&mut c_bob, 0x02).await;
    c_bob.send(&Packet::new(0x03, vec![])).await.unwrap();
    c_bob
        .send(&Packet::new(ids.cfg_sb_client_info, vec![1, 2, 3]))
        .await
        .unwrap();
    expect(&mut c_bob, ids.cfg_cb_plugin).await;
    expect(&mut c_bob, ids.cfg_cb_registry).await;
    expect(&mut c_bob, ids.cfg_cb_finish).await;
    c_bob
        .send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
        .await
        .unwrap();

    let bob_init_team = expect(&mut c_bob, ids.play_cb_teams).await;
    {
        let mut r = bob_init_team.reader();
        assert_eq!(r.string(16).unwrap(), alice_team_name);
        assert_eq!(r.bytes(1).unwrap()[0], 0);
    }
    expect(&mut c_bob, ids.play_cb_system_chat).await;
    expect(&mut c_bob, ids.play_cb_commands).await;

    // 3) Backend team add listing ["Alice", "BackendOnly"] has Alice stripped;
    //    backend team join listing only ["Alice"] is dropped completely.
    let mut w = Writer::new();
    w.string("send_backend_teams");
    c_alice
        .send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
        .await
        .unwrap();

    let filtered_add = expect(&mut c_alice, ids.play_cb_teams).await;
    assert!(contains(&filtered_add.data, "BackendOnly"));
    assert!(!contains(&filtered_add.data, "Alice"));
    // Next packet must be the sentinel system chat ("teams_done"), proving the join packet was dropped!
    let sentinel = expect(&mut c_alice, ids.play_cb_system_chat).await;
    assert!(contains(&sentinel.data, "teams_done"));

    // 4) "*" default creates a team for Bob, and disconnecting Bob broadcasts team remove (mode 1) to Alice
    let res_star = proxy.call(
        "tagplug",
        &serde_json::json!({
            "op": "nametag",
            "updates": [{"player": "*", "prefix": "&7[Member] "}]
        }),
    );
    assert_eq!(res_star, serde_json::json!({"ok": true, "updated": 2}));
    let bob_add_on_alice = expect(&mut c_alice, ids.play_cb_teams).await;
    let bob_team_name = {
        let mut r = bob_add_on_alice.reader();
        let tname = r.string(16).unwrap();
        assert_eq!(r.bytes(1).unwrap()[0], 0);
        tname
    };
    assert!(contains(&bob_add_on_alice.data, "Bob"));
    expect(&mut c_bob, ids.play_cb_teams).await; // Bob also gets Bob's team

    // Bob leaves -> Alice gets mode 1 remove for Bob's team
    drop(c_bob);
    let bob_rem = read_until(&mut c_alice, ids.play_cb_teams).await;
    let mut r = bob_rem.reader();
    assert_eq!(r.string(16).unwrap(), bob_team_name);
    assert_eq!(r.bytes(1).unwrap()[0], 1); // mode 1 remove

    // 5) Reset Alice's nametag and clear "*" -> Alice's team is removed (mode 1)
    proxy.call(
        "tagplug",
        &serde_json::json!({
            "op": "nametag",
            "updates": [
                {"player": "*", "prefix": null},
                {"player": "Alice", "reset": true}
            ]
        }),
    );
    let alice_rem = expect(&mut c_alice, ids.play_cb_teams).await;
    let mut r = alice_rem.reader();
    assert_eq!(r.string(16).unwrap(), alice_team_name);
    assert_eq!(r.bytes(1).unwrap()[0], 1); // mode 1 remove
}

#[tokio::test]
async fn plugin_config_in_init_uses_file_stem_not_wasm_extension() {
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend_proto("a", 774, ev_tx).await;
    let (_addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let req = r#"{"op":"config","default":"enabled = true\n"}"#;
    let manifest = r#"{"abi":1,"name":"myplug","version":"0.1.0","events":[]}"#;
    let req_off = 1024usize;
    let man_off = 2048usize;
    let wat = format!(
        r#"(module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (memory (export "memory") 1)
            (data (i32.const {req_off}) "{req_esc}")
            (data (i32.const {man_off}) "{man_esc}")
            (func (export "sweep_alloc") (param i32) (result i32) (i32.const 4096))
            (func (export "sweep_init") (result i64)
                (drop (call $host_call (i32.const {req_off}) (i32.const {req_len})))
                (i64.or
                    (i64.shl (i64.extend_i32_u (i32.const {man_off})) (i64.const 32))
                    (i64.extend_i32_u (i32.const {man_len})))
            )
            (func (export "sweep_event") (param i32 i32) (result i64) (i64.const 0))
        )"#,
        req_esc = req.replace('\\', "\\\\").replace('"', "\\\""),
        req_len = req.len(),
        man_esc = manifest.replace('\\', "\\\\").replace('"', "\\\""),
        man_len = manifest.len(),
    );
    let wasm = wat::parse_str(&wat).unwrap();

    let mut plugins = Plugins::none();
    plugins
        .load_bytes("myplug.wasm", &wasm, proxy.as_ref())
        .unwrap();

    let plugins_dir = proxy.plugins_dir();
    assert!(
        plugins_dir.join("myplug.toml").exists(),
        "expected plugins/myplug.toml to be created"
    );
    assert!(
        !plugins_dir.join("myplug.wasm.toml").exists(),
        "plugins/myplug.wasm.toml must NOT be created"
    );
}

