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
async fn seamless_switch_skips_reconfiguration() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let b = fake_backend("b", tx.clone()).await;
    let (proxy, _dir) = start_proxy(true, &[("a", a), ("b", b)]).await;
    let mut c = join(proxy).await;

    command(&mut c, "server b").await;
    let msg = expect(&mut c, 0x6C).await;
    assert!(contains(&msg.data, "Connecting to "));
    expect(&mut c, 0x0F).await; // title clear (leftover cleanup), and no Start Configuration
    let welcome = expect(&mut c, 0x6C).await; // straight into b's play packets
    assert!(contains(&welcome.data, "welcome to b"));
    expect(&mut c, 0x11).await;

    // b got the replayed client settings even though the client never reconfigured
    loop {
        if next_event(&mut ev).await == "b:client_info:[1, 2, 3]" {
            break;
        }
    }
}

#[tokio::test]
async fn seamless_switch_falls_back_when_registries_differ() {
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let m = fake_backend("modded", tx.clone()).await;
    let (proxy, _dir) = start_proxy(true, &[("a", a), ("modded", m)]).await;
    let mut c = join(proxy).await;

    command(&mut c, "server modded").await;
    expect(&mut c, 0x6C).await; // connecting
    expect(&mut c, 0x0F).await; // title clear
    expect(&mut c, 0x69).await; // Start Configuration: normal switch
    c.send(&Packet::new(0x0C, vec![])).await.unwrap();
    // the buffered configuration from "modded" is replayed, then play continues
    assert_eq!(client_configure(&mut c).await, "modded");
}

#[tokio::test]
async fn groups_load_balance_and_server_command() {
    use crate::balance::{GroupsConfig, Strategy};
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let b = fake_backend("b", tx).await;

    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            try_servers: Some(vec!["lobbies".into()]),
            groups: GroupsConfig {
                strategy: Strategy::LeastPlayers,
                groups: BTreeMap::from([("lobbies".into(), vec!["a".into(), "b".into()])]),
            },
            ..Default::default()
        },
        &[("a", a), ("b", b)],
    )
    .await;

    let (mut c_alice, srv1) = join_as(addr, "Alice", "localhost", None).await;
    assert_eq!(srv1, "a");

    let (c_bob, srv2) = join_as(addr, "Bob", "localhost", None).await;
    assert_eq!(srv2, "b");

    let mut w = Writer::new();
    w.varint(7).string("/server ");
    c_alice.send(&w.packet(0x0B)).await.unwrap();
    let sugg = expect(&mut c_alice, 0x10).await;
    assert!(contains(&sugg.data, "lobbies"));

    drop(c_bob);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while proxy.online() > 1 {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    command(&mut c_alice, "server lobbies").await;
    let msg = expect(&mut c_alice, 0x6C).await;
    assert!(contains(&msg.data, "Connecting to ") && contains(&msg.data, "b"));
    expect(&mut c_alice, 0x0F).await;
    expect(&mut c_alice, 0x69).await;
    c_alice.send(&Packet::new(0x0C, vec![])).await.unwrap();
    assert_eq!(client_configure(&mut c_alice).await, "b");
}

async fn bungee_backend(name: &'static str, ev: mpsc::UnboundedSender<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let ev = ev.clone();
            tokio::spawn(async move {
                let mut c = Conn::new(s);
                let _hs = c.read().await.unwrap();
                let _start = c.read().await.unwrap();
                let mut w = Writer::new();
                w.varint(16);
                c.send(&w.packet(0x03)).await.unwrap();
                c.set_compression(16);
                c.send(&Packet::new(0x02, vec![])).await.unwrap();
                assert_eq!(c.read().await.unwrap().id, 0x03);
                let mut w = Writer::new();
                w.string("sweep:server").bytes(name.as_bytes());
                c.send(&w.packet(0x01)).await.unwrap();
                c.send(&Packet::new(0x07, b"vanilla-registry".to_vec()))
                    .await
                    .unwrap();
                loop {
                    let p = c.read().await.unwrap();
                    if p.id == 0x00 {
                        break;
                    }
                }
                c.send(&Packet::new(0x03, vec![])).await.unwrap();
                while c.read().await.unwrap().id != 0x03 {}

                let mut w = Writer::new();
                w.bytes(
                    &crate::component::Text::new()
                        .push(format!("welcome to {name}"), "white")
                        .encode(PROTO),
                )
                .bytes(&[0]);
                c.send(&w.packet(0x6C)).await.unwrap();
                let mut w = Writer::new();
                w.varint(2)
                    .bytes(&[0x00])
                    .varint(1)
                    .varint(1)
                    .bytes(&[0x05])
                    .varint(0)
                    .string("spawn")
                    .varint(0);
                c.send(&w.packet(0x11)).await.unwrap();

                while let Ok(Some(p)) = c.reader.read().await {
                    if p.id == 0x04 {
                        let cmd = p.reader().string(256).unwrap();
                        if cmd == "bungee_probe" {
                            let mut payload = Vec::new();
                            crate::bungeecord::write_utf(&mut payload, "PlayerCount").unwrap();
                            crate::bungeecord::write_utf(&mut payload, "ALL").unwrap();
                            let mut w = Writer::new();
                            w.string("bungeecord:main").bytes(&payload);
                            c.send(&w.packet(0x19)).await.unwrap();

                            let mut payload = Vec::new();
                            crate::bungeecord::write_utf(&mut payload, "GetServers").unwrap();
                            let mut w = Writer::new();
                            w.string("bungeecord:main").bytes(&payload);
                            c.send(&w.packet(0x19)).await.unwrap();
                        } else if cmd == "bungee_connect_b" {
                            let mut payload = Vec::new();
                            crate::bungeecord::write_utf(&mut payload, "Connect").unwrap();
                            crate::bungeecord::write_utf(&mut payload, "b").unwrap();
                            let mut w = Writer::new();
                            w.string("bungeecord:main").bytes(&payload);
                            c.send(&w.packet(0x19)).await.unwrap();
                        }
                    } else if p.id == 0x12 {
                        let mut r = p.reader();
                        let ch = r.string(32767).unwrap();
                        if ch == "bungeecord:main" {
                            let mut cur = r.remaining();
                            let sub = crate::bungeecord::read_utf(&mut cur).unwrap();
                            match sub.as_str() {
                                "PlayerCount" => {
                                    let target = crate::bungeecord::read_utf(&mut cur).unwrap();
                                    let count = i32::from_be_bytes(cur[..4].try_into().unwrap());
                                    let _ = ev.send(format!("PlayerCount:{target}:{count}"));
                                }
                                "GetServers" => {
                                    let list = crate::bungeecord::read_utf(&mut cur).unwrap();
                                    let _ = ev.send(format!("GetServers:{list}"));
                                }
                                _ => {}
                            }
                        }
                    }
                }
            });
        }
    });
    addr
}

#[tokio::test]
async fn bungeecord_channel_queries_and_connect() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = bungee_backend("a", ev_tx.clone()).await;
    let b = fake_backend("b", ev_tx).await;
    let (addr, _proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a), ("b", b)]).await;

    let mut c = join(addr).await;

    command(&mut c, "bungee_probe").await;
    assert_eq!(next_event(&mut ev).await, "PlayerCount:ALL:1");
    assert_eq!(next_event(&mut ev).await, "GetServers:a, b");

    command(&mut c, "bungee_connect_b").await;
    let msg = expect(&mut c, 0x6C).await;
    assert!(contains(&msg.data, "Connecting to ") && contains(&msg.data, "b"));
    expect(&mut c, 0x0F).await;
    expect(&mut c, 0x69).await;
    c.send(&Packet::new(0x0C, vec![])).await.unwrap();
    assert_eq!(client_configure(&mut c).await, "b");
}

#[test]
fn resume_cookie_encode_and_verify() {
    let key = [0x42u8; 32];
    let uuid = crate::auth::offline_uuid("Notch");
    let now = 1_700_000_000_000u64;
    let expires = now + 60_000;

    let cookie = session::encode_resume_cookie(&key, "survival", uuid, expires);
    assert_eq!(
        session::verify_resume_cookie(&key, &cookie, uuid, now + 10_000).as_deref(),
        Some("survival")
    );
    // Boundary: exact expiry timestamp still valid, 1 ms later expired.
    assert_eq!(
        session::verify_resume_cookie(&key, &cookie, uuid, expires).as_deref(),
        Some("survival")
    );
    assert_eq!(
        session::verify_resume_cookie(&key, &cookie, uuid, expires + 1),
        None
    );

    // UUID mismatch
    let other_uuid = crate::auth::offline_uuid("Alex");
    assert_eq!(
        session::verify_resume_cookie(&key, &cookie, other_uuid, now),
        None
    );

    // Wrong HMAC key
    let wrong_key = [0x24u8; 32];
    assert_eq!(
        session::verify_resume_cookie(&wrong_key, &cookie, uuid, now),
        None
    );

    // Tampered payload bytes & tampered HMAC tag
    let mut tampered_body = cookie.clone();
    tampered_body[5] ^= 0xFF;
    assert_eq!(
        session::verify_resume_cookie(&key, &tampered_body, uuid, now),
        None
    );
    let mut tampered_sig = cookie.clone();
    let last = tampered_sig.len() - 1;
    tampered_sig[last] ^= 0x01;
    assert_eq!(
        session::verify_resume_cookie(&key, &tampered_sig, uuid, now),
        None
    );

    // Truncated / malformed
    assert_eq!(
        session::verify_resume_cookie(&key, &cookie[..10], uuid, now),
        None
    );

    // Hex key round-trip
    let hex = session::encode_hex_key(&key);
    assert_eq!(hex.len(), 64);
    assert_eq!(session::decode_hex_key(&hex), Some(key));
    assert_eq!(session::decode_hex_key("zz"), None);

    // Transfer target fallback
    assert_eq!(
        session::resolve_transfer_target("play.example.com", 25577, "0.0.0.0:25565"),
        ("play.example.com".to_string(), 25577)
    );
    assert_eq!(
        session::resolve_transfer_target("", 0, "0.0.0.0:25570"),
        ("127.0.0.1".to_string(), 25570)
    );
}

#[tokio::test]
async fn transfer_op_and_restart_drain() {
    use crate::plugins::Host;

    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a_767 = fake_backend_proto("a", 767, ev_tx.clone()).await;
    let b_767 = fake_backend_proto("b", 767, ev_tx.clone()).await;
    let old_764 = fake_backend_proto("old", 764, ev_tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            try_servers: Some(vec!["a".into()]),
            forced_hosts: BTreeMap::from([("old.local".into(), vec!["old".into()])]),
            ..Default::default()
        },
        &[("a", a_767), ("b", b_767), ("old", old_764)],
    )
    .await;

    let (mut modern_c, srv_m) =
        login_and_configure_proto(addr, "ModernPlayer", 767, "play.example.com", 25577).await;
    assert_eq!(srv_m, "a");
    let (mut legacy_c, srv_l) =
        login_and_configure_proto(addr, "LegacyPlayer", 764, "old.local", 25565).await;
    assert_eq!(srv_l, "old");

    // Plugin transfer op: returns ok=false for older (1.20.2) and offline players.
    assert_eq!(
        proxy.call(
            "testplug",
            &serde_json::json!({
                "op": "transfer",
                "player": "LegacyPlayer",
                "host": "play.other.net",
                "port": 25565
            }),
        ),
        serde_json::json!({"ok": false})
    );
    assert_eq!(
        proxy.call(
            "testplug",
            &serde_json::json!({
                "op": "transfer",
                "player": "NoSuchPlayer",
                "host": "play.other.net",
                "port": 25565
            }),
        ),
        serde_json::json!({"ok": false})
    );
    // Plugin transfer op: sends Transfer packet to 1.20.5+ client and returns ok=true.
    assert_eq!(
        proxy.call(
            "testplug",
            &serde_json::json!({
                "op": "transfer",
                "player": "ModernPlayer",
                "host": "play.other.net",
                "port": 25566
            }),
        ),
        serde_json::json!({"ok": true})
    );
    let ids_767 = crate::versions::ids(767).unwrap();
    let transfer_pkt = expect(&mut modern_c, ids_767.play_cb_transfer.unwrap()).await;
    let mut r = transfer_pkt.reader();
    assert_eq!(r.string(255).unwrap(), "play.other.net");
    assert_eq!(r.varint().unwrap(), 25566);

    // Reconnect ModernPlayer onto server "b" (via forced host) and test restart drain alongside
    // LegacyPlayer (1.20.2) and LoginPlayer (still in login before Login Acknowledged).
    let (mut modern2_c, srv_m2) =
        login_and_configure_proto(addr, "ModernResume", 767, "resume.example.com", 25578).await;
    assert_eq!(srv_m2, "a");
    assert!(proxy.control("ModernResume", crate::session::Control::Send("b".into())));
    expect(&mut modern2_c, ids_767.play_cb_system_chat).await;
    expect(&mut modern2_c, ids_767.play_cb_title_clear).await;
    expect(&mut modern2_c, ids_767.play_cb_start_config).await;
    modern2_c
        .send(&Packet::new(ids_767.play_sb_config_ack, vec![]))
        .await
        .unwrap();
    let p = expect(&mut modern2_c, ids_767.cfg_cb_plugin).await;
    assert_eq!(p.reader().string(64).unwrap(), "sweep:server");
    expect(&mut modern2_c, ids_767.cfg_cb_registry).await;
    expect(&mut modern2_c, ids_767.cfg_cb_finish).await;
    modern2_c
        .send(&Packet::new(ids_767.cfg_sb_finish_ack, vec![]))
        .await
        .unwrap();
    let welcome_b = expect(&mut modern2_c, ids_767.play_cb_system_chat).await;
    assert!(contains(&welcome_b.data, "welcome to b"));
    expect(&mut modern2_c, ids_767.play_cb_commands).await;

    // LoginPlayer: enters login and sits waiting before sending Login Acknowledged.
    let mut login_c = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(767).string("localhost").u16(25565).varint(2);
    login_c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("LoginPlayer").uuid(&uuid::Uuid::nil());
    login_c.send(&w.packet(0x00)).await.unwrap();
    let comp = expect(&mut login_c, 0x03).await;
    login_c.set_compression(comp.reader().varint().unwrap());
    expect(&mut login_c, 0x02).await;

    // Drain for restart: 1.20.5+ in-play gets Store Cookie + Transfer; legacy & login get kicked.
    proxy.drain_for_restart(Duration::from_secs(3)).await;

    let store_pkt = expect(&mut modern2_c, ids_767.play_cb_store_cookie.unwrap()).await;
    let mut sr = store_pkt.reader();
    assert_eq!(sr.string(255).unwrap(), session::RESUME_COOKIE_KEY);
    let cookie_bytes = sr.byte_array(5120).unwrap().to_vec();
    let verified = session::verify_resume_cookie(
        &proxy.resume_key(),
        &cookie_bytes,
        crate::auth::offline_uuid("ModernResume"),
        session::now_unix_ms(),
    );
    assert_eq!(verified.as_deref(), Some("b"));

    let xfer_pkt = expect(&mut modern2_c, ids_767.play_cb_transfer.unwrap()).await;
    let mut tr = xfer_pkt.reader();
    assert_eq!(tr.string(255).unwrap(), "resume.example.com");
    assert_eq!(tr.varint().unwrap(), 25578);

    let ids_764 = crate::versions::ids(764).unwrap();
    let legacy_kick = expect(&mut legacy_c, ids_764.play_cb_disconnect).await;
    assert!(contains(
        &legacy_kick.data,
        "The proxy is restarting. Please reconnect in a few seconds."
    ));

    let login_kick = expect(&mut login_c, 0x00).await;
    assert!(contains(
        &login_kick.data,
        "The proxy is restarting. Please reconnect in a few seconds."
    ));
    assert_eq!(proxy.online(), 0);
}

#[tokio::test]
async fn transfer_intent_cookie_resume_fallback_and_reject() {
    use crate::plugins::Host;

    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend_proto("a", 767, ev_tx.clone()).await;
    let b = fake_backend_proto("b", 767, ev_tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            try_servers: Some(vec!["a".into()]),
            ..Default::default()
        },
        &[("a", a), ("b", b)],
    )
    .await;

    // Register a plugin that records what `choose_server` proposed via `data_set`.
    let choose_manifest =
        r#"{"abi":1,"name":"chooser","version":"1.0.0","events":["choose_server"]}"#;
    let req_b = r#"{"op":"data_set","key":"proposed","value":"b"}"#;
    let req_a = r#"{"op":"data_set","key":"proposed","value":"a"}"#;
    let empty_resp = "{}";
    let needle = r#""server":"b""#;
    let mut off = 16384usize;
    let mut data_segs = String::new();
    let mut alloc_str = |s: &str| -> (usize, usize) {
        let p = off;
        let esc = wat_escape(s);
        data_segs.push_str(&format!("  (data (i32.const {p}) \"{esc}\")\n"));
        off += s.len() + 16;
        (p, s.len())
    };
    let (man_ptr, man_len) = alloc_str(choose_manifest);
    let (pb_ptr, pb_len) = alloc_str(req_b);
    let (pa_ptr, pa_len) = alloc_str(req_a);
    let (resp_ptr, resp_len) = alloc_str(empty_resp);
    let (needle_ptr, needle_len) = alloc_str(needle);
    let wat_src = format!(
        r#"(module
          (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
          (memory (export "memory") 1)
          (global $hp (mut i32) (i32.const 1024))
          {data_segs}
          (func $pack (param $ptr i32) (param $len i32) (result i64)
            (i64.or (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32)) (i64.extend_i32_u (local.get $len))))
          (func (export "sweep_alloc") (param $n i32) (result i32)
            (local $p i32)
            (local.set $p (global.get $hp))
            (global.set $hp (i32.add (local.get $p) (local.get $n)))
            (local.get $p))
          (func (export "sweep_init") (result i64)
            (call $pack (i32.const {man_ptr}) (i32.const {man_len})))
          (func $has_b (param $ptr i32) (param $len i32) (result i32)
            (local $i i32)
            (local $j i32)
            (local $limit i32)
            (if (i32.lt_u (local.get $len) (i32.const {needle_len})) (then (return (i32.const 0))))
            (local.set $limit (i32.sub (local.get $len) (i32.const {needle_len})))
            (block $outer
              (loop $loop_i
                (local.set $j (i32.const 0))
                (block $mismatch
                  (loop $loop_j
                    (br_if $mismatch (i32.ne
                      (i32.load8_u (i32.add (local.get $ptr) (i32.add (local.get $i) (local.get $j))))
                      (i32.load8_u (i32.add (i32.const {needle_ptr}) (local.get $j)))))
                    (local.set $j (i32.add (local.get $j) (i32.const 1)))
                    (br_if $loop_j (i32.lt_u (local.get $j) (i32.const {needle_len})))))
                (if (i32.eq (local.get $j) (i32.const {needle_len})) (then (return (i32.const 1))))
                (local.set $i (i32.add (local.get $i) (i32.const 1)))
                (br_if $loop_i (i32.le_u (local.get $i) (local.get $limit)))))
            (i32.const 0))
          (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
            (if (call $has_b (local.get $ptr) (local.get $len))
              (then (drop (call $host_call (i32.const {pb_ptr}) (i32.const {pb_len}))))
              (else (drop (call $host_call (i32.const {pa_ptr}) (i32.const {pa_len})))))
            (call $pack (i32.const {resp_ptr}) (i32.const {resp_len})))
        )"#,
    );
    let wasm = wat::parse_str(&wat_src).unwrap();
    std::fs::create_dir_all(proxy.plugins_dir()).unwrap();
    std::fs::write(proxy.plugins_dir().join("01_chooser.wasm"), &wasm).unwrap();
    proxy.load_plugin_file("01_chooser.wasm").await.unwrap();

    let ids = crate::versions::ids(767).unwrap();
    let connect_transfer = |user: String, cookie_payload: Option<Vec<u8>>| async move {
        let mut c = Conn::new(TcpStream::connect(addr).await.unwrap());
        let mut w = Writer::new();
        w.varint(767).string("localhost").u16(25565).varint(3);
        c.send(&w.packet(0x00)).await.unwrap();
        let mut w = Writer::new();
        w.string(&user).uuid(&uuid::Uuid::nil());
        c.send(&w.packet(0x00)).await.unwrap();

        let req = expect(&mut c, ids.login_cb_cookie_request.unwrap()).await;
        assert_eq!(
            req.reader().string(255).unwrap(),
            session::RESUME_COOKIE_KEY
        );
        let mut resp = Writer::new();
        resp.string(session::RESUME_COOKIE_KEY);
        match cookie_payload {
            Some(bytes) => resp.bool(true).byte_array(&bytes),
            None => resp.bool(false),
        };
        c.send(&resp.packet(ids.login_sb_cookie_response.unwrap()))
            .await
            .unwrap();

        let comp = expect(&mut c, 0x03).await;
        c.set_compression(comp.reader().varint().unwrap());
        expect(&mut c, 0x02).await;
        c.send(&Packet::new(0x03, vec![])).await.unwrap();
        c.send(&Packet::new(ids.cfg_sb_client_info, vec![1, 2, 3]))
            .await
            .unwrap();

        let p = expect(&mut c, ids.cfg_cb_plugin).await;
        let mut r = p.reader();
        assert_eq!(r.string(64).unwrap(), "sweep:server");
        let server = String::from_utf8(r.remaining().to_vec()).unwrap();
        expect(&mut c, ids.cfg_cb_registry).await;
        expect(&mut c, ids.cfg_cb_finish).await;
        c.send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
            .await
            .unwrap();
        expect(&mut c, ids.play_cb_system_chat).await;
        expect(&mut c, ids.play_cb_commands).await;
        (c, server)
    };

    // 1. Valid cookie -> goes to server "b" (skipping try=["a"]), choose_server receives "b".
    let now = session::now_unix_ms();
    let valid = session::encode_resume_cookie(
        &proxy.resume_key(),
        "b",
        crate::auth::offline_uuid("ValidUser"),
        now + 60_000,
    );
    let (_c1, srv1) = connect_transfer("ValidUser".into(), Some(valid)).await;
    assert_eq!(srv1, "b");
    assert_eq!(
        proxy.call(
            "chooser",
            &serde_json::json!({"op": "data_get", "key": "proposed"})
        ),
        serde_json::json!("b")
    );

    // 2. Forged/tampered cookie -> falls back to try=["a"].
    let mut forged = session::encode_resume_cookie(
        &proxy.resume_key(),
        "b",
        crate::auth::offline_uuid("ForgedUser"),
        now + 60_000,
    );
    let last = forged.len() - 1;
    forged[last] ^= 0x5A;
    let (_c2, srv2) = connect_transfer("ForgedUser".into(), Some(forged)).await;
    assert_eq!(srv2, "a");
    assert_eq!(
        proxy.call(
            "chooser",
            &serde_json::json!({"op": "data_get", "key": "proposed"})
        ),
        serde_json::json!("a")
    );

    // 3. Expired cookie -> falls back to try=["a"].
    let expired = session::encode_resume_cookie(
        &proxy.resume_key(),
        "b",
        crate::auth::offline_uuid("ExpiredUser"),
        now.saturating_sub(1_000),
    );
    let (_c3, srv3) = connect_transfer("ExpiredUser".into(), Some(expired)).await;
    assert_eq!(srv3, "a");

    // 4. UUID mismatch cookie -> falls back to try=["a"].
    let wrong_user = session::encode_resume_cookie(
        &proxy.resume_key(),
        "b",
        crate::auth::offline_uuid("SomeoneElse"),
        now + 60_000,
    );
    let (_c4, srv4) = connect_transfer("MismatchUser".into(), Some(wrong_user)).await;
    assert_eq!(srv4, "a");

    // 5. Cookie pointing to an unknown/removed server -> falls back to try=["a"].
    let unknown_srv = session::encode_resume_cookie(
        &proxy.resume_key(),
        "removed_server",
        crate::auth::offline_uuid("RemovedSrvUser"),
        now + 60_000,
    );
    let (_c5, srv5) = connect_transfer("RemovedSrvUser".into(), Some(unknown_srv)).await;
    assert_eq!(srv5, "a");

    // 6. Missing cookie -> falls back to try=["a"].
    let (_c6, srv6) = connect_transfer("MissingUser".into(), None).await;
    assert_eq!(srv6, "a");

    // 6. accept_transfers = false -> disconnects immediately on intent 3.
    let a2 = fake_backend_proto("a", 767, ev_tx).await;
    let (addr_rej, _proxy_rej, _dir_rej) = start_proxy_with(
        ProxyOpts {
            try_servers: Some(vec!["a".into()]),
            accept_transfers: Some(false),
            ..Default::default()
        },
        &[("a", a2)],
    )
    .await;
    let mut c_rej = Conn::new(TcpStream::connect(addr_rej).await.unwrap());
    let mut w = Writer::new();
    w.varint(767).string("localhost").u16(25565).varint(3);
    c_rej.send(&w.packet(0x00)).await.unwrap();
    let kick = expect(&mut c_rej, 0x00).await;
    assert!(contains(&kick.data, "Transfers are not accepted"));
}

#[tokio::test]
async fn play_read_timeout_closes_silent_session() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;

    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        bind: String::new(),
        motd: "test".into(),
        max_players: 10,
        online_mode: false,
        prevent_proxy_connections: false,
        kick_existing_player: false,
        compression_threshold: 64,
        forwarding: Forwarding::Modern,
        forwarding_secret: SECRET.into(),
        favicon: None,
        ping_passthrough: Default::default(),
        seamless_switch: false,
        try_servers: vec!["a".into()],
        servers: BTreeMap::from([("a".into(), a)]),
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
        read_timeout_secs: 1,
        bungee_plugin_channel: true,
        accept_transfers: true,
        limits: crate::limits::LimitsConfig {
            exempt: vec!["127.0.0.0/8".into(), "::1".into()],
            ..Default::default()
        },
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
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let p_clone = proxy.clone();
    tokio::spawn(async move {
        if let Ok((stream, addr)) = listener.accept().await {
            let _ = session::handle(p_clone, stream, addr).await;
        }
    });

    let (mut c, _srv) =
        login_and_configure_proto(proxy_addr, "IdlePlayer", PROTO, "localhost", 25565).await;
    assert_eq!(proxy.player_list().len(), 1);

    // Stay silent longer than read_timeout_secs (1s); proxy should close the connection
    // (either directly on client read timeout, or with a Play Disconnect 0x1D if the
    // backend read timeout fires first, followed immediately by EOF).
    let res = tokio::time::timeout(Duration::from_secs(3), async {
        match c.read().await {
            Err(e) => Err(e),
            Ok(pkt) if pkt.id == 0x1D => c.read().await,
            Ok(other) => Ok(other),
        }
    })
    .await;
    assert!(
        matches!(res, Ok(Err(_))),
        "expected silent connection to be closed by read_timeout_secs, got {res:?}"
    );
}

#[tokio::test]
async fn play_passthrough_preserves_compressed_frames_and_inspects_handled_packets() {
    use crate::protocol::write_varint;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write as _;

    fn encode_level9_frame(pkt_id: i32, payload: &[u8]) -> Vec<u8> {
        let mut body = Vec::with_capacity(payload.len() + 5);
        write_varint(&mut body, pkt_id);
        body.extend_from_slice(payload);
        let mut inner = Vec::new();
        write_varint(&mut inner, body.len() as i32);
        let mut enc = ZlibEncoder::new(inner, Compression::best());
        enc.write_all(&body).unwrap();
        let inner = enc.finish().unwrap();
        let mut wire = Vec::new();
        write_varint(&mut wire, inner.len() as i32);
        wire.extend_from_slice(&inner);
        wire
    }

    let ids = crate::versions::ids(PROTO).unwrap();

    // Uninspected Play packet IDs on 1.21.1 (767):
    // 0x64 (update_time / uninspected cb) and 0x00 (bundle_delimiter, 0-byte payload).
    let cb_uninspected_id = 0x64;
    let cb_uninspected_payload: Vec<u8> = (0..2048).map(|i| ((i * 5 + 3) & 0xff) as u8).collect();
    let cb_uninspected_wire = encode_level9_frame(cb_uninspected_id, &cb_uninspected_payload);

    let mut chunk_payload = Vec::with_capacity(2056);
    chunk_payload.extend_from_slice(&5i32.to_be_bytes());
    chunk_payload.extend_from_slice(&(-3i32).to_be_bytes());
    chunk_payload.extend((0..2048).map(|i| ((i / 8) ^ (i % 13)) as u8));
    let chunk_wire = encode_level9_frame(ids.play_cb_map_chunk, &chunk_payload);

    // Uninspected serverbound Play packet ID (e.g. 0x36 swing_arm / generic sb).
    let sb_uninspected_id = 0x36;
    let sb_uninspected_payload: Vec<u8> = (0..2048).map(|i| ((i * 11 + 1) & 0xff) as u8).collect();
    let sb_uninspected_wire = encode_level9_frame(sb_uninspected_id, &sb_uninspected_payload);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = listener.local_addr().unwrap().to_string();

    let (sb_wire_tx, mut sb_wire_rx) = mpsc::channel::<Vec<u8>>(1);
    let cb_wire_clone = cb_uninspected_wire.clone();
    let chunk_wire_clone = chunk_wire.clone();

    tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        let mut c = Conn::new(s);
        let _hs = c.read().await.unwrap();
        let _start = c.read().await.unwrap();

        // Match the proxy's client-side compression threshold (64 in test config).
        let mut w = Writer::new();
        w.varint(64);
        c.send(&w.packet(0x03)).await.unwrap();
        c.set_compression(64);

        c.send(&Packet::new(0x02, vec![])).await.unwrap(); // Login Success
        assert_eq!(c.read().await.unwrap().id, 0x03); // Login Ack

        // Config -> Play
        c.send(&Packet::new(ids.cfg_cb_finish, vec![]))
            .await
            .unwrap();
        loop {
            let p = c.read().await.unwrap();
            if p.id == ids.cfg_sb_finish_ack {
                break;
            }
        }

        // Send Play Login first (clears awaiting_login).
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
        c.send(&login.packet(ids.play_cb_login)).await.unwrap();

        // Send minimal command tree so client can_receive_chat = true.
        c.send(&Packet::new(ids.play_cb_commands, vec![1, 0, 0, 0]))
            .await
            .unwrap();

        // 1. Send level-9 compressed uninspected packet directly on the wire.
        c.writer.write_raw_test_bytes(&cb_wire_clone).await;
        // 2. Send level-9 compressed chunk packet directly on the wire.
        c.writer.write_raw_test_bytes(&chunk_wire_clone).await;
        // 3. Send zero-length bundle delimiter packet (id 0x00).
        c.send(&Packet::new(0x00, vec![])).await.unwrap();
        // 4. Send inspected keepalive packet.
        c.send(&Packet::new(
            ids.play_cb_keepalive,
            0x1122_3344_5566_7788i64.to_be_bytes().to_vec(),
        ))
        .await
        .unwrap();

        // Read client's keepalive ack and level-9 compressed uninspected serverbound packet.
        let ka = c.read().await.unwrap();
        assert_eq!(ka.id, ids.play_sb_keepalive);
        assert_eq!(ka.data, 0x1122_3344_5566_7788i64.to_be_bytes());

        let sb_raw = c.reader.read_raw().await.unwrap().unwrap();
        assert_eq!(sb_raw.id, sb_uninspected_id);
        let _ = sb_wire_tx.send(sb_raw.raw_frame().to_vec()).await;
        // Keep the backend connection alive while the client finishes testing `/server`.
        let _ = c.read().await;
    });

    let (addr, _proxy, _dir) = start_proxy_with(
        ProxyOpts {
            try_servers: Some(vec!["a".into()]),
            ..Default::default()
        },
        &[("a", backend_addr)],
    )
    .await;

    let mut c = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("PassUser").uuid(&uuid::Uuid::from_u128(42));
    c.send(&w.packet(0x00)).await.unwrap();

    // Expect Set Compression (64) and Login Success.
    let comp = expect(&mut c, 0x03).await;
    let thresh = comp.reader().varint().unwrap();
    assert_eq!(thresh, 64);
    c.set_compression(thresh);
    let _ls = expect(&mut c, 0x02).await;
    c.send(&Packet::new(0x03, vec![])).await.unwrap();

    // Config -> Play
    let _fin = read_until(&mut c, ids.cfg_cb_finish).await;
    c.send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
        .await
        .unwrap();
    let _login = read_until(&mut c, ids.play_cb_login).await;
    let _cmds = read_until(&mut c, ids.play_cb_commands).await;

    // 1. Verify uninspected large packet arrived with EXACT level-9 wire bytes!
    let got_uninspected = tokio::time::timeout(Duration::from_secs(5), c.reader.read_raw())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(got_uninspected.id, cb_uninspected_id);
    assert_eq!(
        got_uninspected.raw_frame(),
        &cb_uninspected_wire[..],
        "uninspected Play packet must pass through without recompression"
    );

    // 2. Verify chunk packet arrived with EXACT level-9 wire bytes!
    let got_chunk = tokio::time::timeout(Duration::from_secs(5), c.reader.read_raw())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(got_chunk.id, ids.play_cb_map_chunk);
    assert_eq!(
        got_chunk.raw_frame(),
        &chunk_wire[..],
        "chunk packet must pass through without full decompress/recompress"
    );

    // 3. Verify zero-length bundle delimiter arrived intact.
    let got_bundle = expect(&mut c, 0x00).await;
    assert!(got_bundle.data.is_empty());

    // 4. Verify inspected keepalive arrived and reply to it.
    let got_ka = expect(&mut c, ids.play_cb_keepalive).await;
    assert_eq!(got_ka.data, 0x1122_3344_5566_7788i64.to_be_bytes());
    c.send(&Packet::new(ids.play_sb_keepalive, got_ka.data))
        .await
        .unwrap();

    // 5. Send level-9 compressed uninspected serverbound packet and verify backend got exact wire bytes!
    c.writer.write_raw_test_bytes(&sb_uninspected_wire).await;
    let got_sb_wire = tokio::time::timeout(Duration::from_secs(5), sb_wire_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        got_sb_wire, sb_uninspected_wire,
        "serverbound uninspected Play packet must pass through without recompression"
    );

    // 6. Verify inspected proxy command `/server` still gets intercepted by Sweep!
    let mut w = Writer::new();
    w.string("server");
    c.send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
        .await
        .unwrap();
    let reply = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&reply.data, "a"));
}

#[tokio::test]
async fn login_cookie_passthrough_initial_join() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = listener.local_addr().unwrap().to_string();
    let ev_b = ev_tx.clone();
    tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        let mut c = Conn::new(s);
        let _hs = c.read().await.unwrap();
        let _start = c.read().await.unwrap();

        let mut w = Writer::new();
        w.varint(16);
        c.send(&w.packet(0x03)).await.unwrap();
        c.set_compression(16);

        // 1. Request a plugin cookie during Login (0x05) -> expect Login CookieResponse (0x04) with payload.
        let mut w = Writer::new();
        w.string("myplugin:session");
        c.send(&w.packet(0x05)).await.unwrap();
        let resp = expect(&mut c, 0x04).await;
        let mut r = resp.reader();
        assert_eq!(r.string(32767).unwrap(), "myplugin:session");
        assert!(r.bool().unwrap(), "expected cookie payload");
        assert_eq!(r.byte_array(5120).unwrap(), b"tok-12345");
        ev_b.send("cookie:myplugin:session=tok-12345".into())
            .unwrap();

        // 2. Requesting Sweep's internal resume cookie must be answered false without forwarding to client.
        let mut w = Writer::new();
        w.string(session::RESUME_COOKIE_KEY);
        c.send(&w.packet(0x05)).await.unwrap();
        let resp = expect(&mut c, 0x04).await;
        let mut r = resp.reader();
        assert_eq!(r.string(32767).unwrap(), session::RESUME_COOKIE_KEY);
        assert!(
            !r.bool().unwrap(),
            "sweep:resume must not be exposed to backends"
        );

        // 3. Request a missing cookie during Login -> client replies false, relayed verbatim.
        let mut w = Writer::new();
        w.string("myplugin:empty");
        c.send(&w.packet(0x05)).await.unwrap();
        let resp = expect(&mut c, 0x04).await;
        let mut r = resp.reader();
        assert_eq!(r.string(32767).unwrap(), "myplugin:empty");
        assert!(!r.bool().unwrap(), "expected absent cookie");
        ev_b.send("cookie:myplugin:empty=none".into()).unwrap();

        c.send(&Packet::new(0x02, vec![])).await.unwrap(); // Login Success
        assert_eq!(c.read().await.unwrap().id, 0x03); // Login Acknowledged

        // Configuration: verify early Client Information buffered during cookie exchange still arrives.
        let mut w = Writer::new();
        w.string("sweep:server").bytes(b"cookie_login");
        c.send(&w.packet(0x01)).await.unwrap();
        c.send(&Packet::new(0x07, b"vanilla-registry".to_vec()))
            .await
            .unwrap();
        let info = expect(&mut c, 0x00).await;
        assert_eq!(info.data, vec![1, 2, 3]);
        ev_b.send("client_info:ok".into()).unwrap();

        c.send(&Packet::new(0x03, vec![])).await.unwrap(); // Finish Configuration
        assert_eq!(c.read().await.unwrap().id, 0x03); // Finish Ack

        let mut w = Writer::new();
        w.bytes(
            &crate::component::Text::new()
                .push("welcome to cookie_login", "white")
                .encode(PROTO),
        )
        .bytes(&[0]);
        c.send(&w.packet(0x6C)).await.unwrap();
        let mut w = Writer::new();
        w.varint(2)
            .bytes(&[0x00])
            .varint(1)
            .varint(1)
            .bytes(&[0x05])
            .varint(0)
            .string("spawn")
            .varint(0);
        c.send(&w.packet(0x11)).await.unwrap();
        let _ = c.reader.read().await;
    });

    let (proxy_addr, _dir) = start_proxy(false, &[("cookie_login", backend_addr)]).await;
    let ids = crate::versions::ids(PROTO).unwrap();

    let mut c = Conn::new(TcpStream::connect(proxy_addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("CookieTester").uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    let comp = expect(&mut c, 0x03).await;
    c.set_compression(comp.reader().varint().unwrap());
    expect(&mut c, 0x02).await;
    c.send(&Packet::new(0x03, vec![])).await.unwrap(); // Login Acknowledged -> Config state

    // Send Client Information immediately (before cookie request arrives), like a real client.
    c.send(&Packet::new(ids.cfg_sb_client_info, vec![1, 2, 3]))
        .await
        .unwrap();

    // Receive forwarded cookie request #1 (bridged to Configuration CookieRequest 0x00).
    let req1 = expect(&mut c, ids.cfg_cb_cookie_request.unwrap()).await;
    assert_eq!(req1.reader().string(32767).unwrap(), "myplugin:session");
    let mut resp1 = Writer::new();
    resp1
        .string("myplugin:session")
        .bool(true)
        .byte_array(b"tok-12345");
    c.send(&resp1.packet(ids.cfg_sb_cookie_response.unwrap()))
        .await
        .unwrap();

    // Receive forwarded cookie request #2 (sweep:resume was NOT forwarded to client).
    let req2 = expect(&mut c, ids.cfg_cb_cookie_request.unwrap()).await;
    assert_eq!(req2.reader().string(32767).unwrap(), "myplugin:empty");
    let mut resp2 = Writer::new();
    resp2.string("myplugin:empty").bool(false);
    c.send(&resp2.packet(ids.cfg_sb_cookie_response.unwrap()))
        .await
        .unwrap();

    assert_eq!(client_configure(&mut c).await, "cookie_login");
    assert_eq!(
        next_event(&mut ev).await,
        "cookie:myplugin:session=tok-12345"
    );
    assert_eq!(next_event(&mut ev).await, "cookie:myplugin:empty=none");
    assert_eq!(next_event(&mut ev).await, "client_info:ok");
}

#[tokio::test]
async fn seamless_switch_falls_back_on_config_cookie_request() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx.clone()).await;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b_addr = listener.local_addr().unwrap().to_string();
    let ev_b = ev_tx.clone();
    tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        let mut c = Conn::new(s);
        let _hs = c.read().await.unwrap();
        let _start = c.read().await.unwrap();

        let mut w = Writer::new();
        w.varint(16);
        c.send(&w.packet(0x03)).await.unwrap();
        c.set_compression(16);
        c.send(&Packet::new(0x02, vec![])).await.unwrap(); // Login Success
        assert_eq!(c.read().await.unwrap().id, 0x03); // Login Acknowledged

        // Configuration: identical registry to "a", PLUS a Configuration CookieRequest.
        let mut w = Writer::new();
        w.string("sweep:server").bytes(b"cookie_cfg");
        c.send(&w.packet(0x01)).await.unwrap();
        c.send(&Packet::new(0x07, b"vanilla-registry".to_vec()))
            .await
            .unwrap();
        let mut cw = Writer::new();
        cw.string("myplugin:switch_cookie");
        c.send(&cw.packet(0x00)).await.unwrap(); // cfg_cb_cookie_request

        // Read client_info (replayed by seamless attempt) and then the client's CookieResponse.
        loop {
            let p = c.read().await.unwrap();
            match p.id {
                0x00 => {} // client_info
                0x01 => {
                    // cfg_sb_cookie_response
                    let mut r = p.reader();
                    let key = r.string(32767).unwrap();
                    assert_eq!(key, "myplugin:switch_cookie");
                    assert!(r.bool().unwrap(), "expected switch cookie payload");
                    let payload = std::str::from_utf8(r.byte_array(5120).unwrap())
                        .unwrap()
                        .to_owned();
                    ev_b.send(format!("cookie_cfg:cookie:{key}={payload}"))
                        .unwrap();
                    break;
                }
                other => panic!("cookie_cfg: unexpected config packet 0x{other:02X}"),
            }
        }

        c.send(&Packet::new(0x03, vec![])).await.unwrap(); // Finish Configuration
        assert_eq!(c.read().await.unwrap().id, 0x03); // Finish Ack

        let mut w = Writer::new();
        w.bytes(
            &crate::component::Text::new()
                .push("welcome to cookie_cfg", "white")
                .encode(PROTO),
        )
        .bytes(&[0]);
        c.send(&w.packet(0x6C)).await.unwrap();
        let mut w = Writer::new();
        w.varint(2)
            .bytes(&[0x00])
            .varint(1)
            .varint(1)
            .bytes(&[0x05])
            .varint(0)
            .string("spawn")
            .varint(0);
        c.send(&w.packet(0x11)).await.unwrap();
        let _ = c.reader.read().await;
    });

    let (proxy_addr, _dir) = start_proxy(true, &[("a", a), ("cookie_cfg", b_addr)]).await;
    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = join(proxy_addr).await;

    command(&mut c, "server cookie_cfg").await;
    expect(&mut c, ids.play_cb_system_chat).await; // Connecting to cookie_cfg...
    expect(&mut c, ids.play_cb_title_clear).await; // leftover cleanup
    expect(&mut c, ids.play_cb_start_config).await; // seamless aborted -> normal reconfiguration!
    c.send(&Packet::new(ids.play_sb_config_ack, vec![]))
        .await
        .unwrap();

    // Buffered configuration packets are replayed to the client, ending with cfg_cb_cookie_request.
    let srv_pkt = expect(&mut c, ids.cfg_cb_plugin).await;
    let mut r = srv_pkt.reader();
    assert_eq!(r.string(64).unwrap(), "sweep:server");
    assert_eq!(r.remaining(), b"cookie_cfg");
    expect(&mut c, ids.cfg_cb_registry).await;

    let req = expect(&mut c, ids.cfg_cb_cookie_request.unwrap()).await;
    assert_eq!(
        req.reader().string(32767).unwrap(),
        "myplugin:switch_cookie"
    );
    let mut resp = Writer::new();
    resp.string("myplugin:switch_cookie")
        .bool(true)
        .byte_array(b"switch-payload-99");
    c.send(&resp.packet(ids.cfg_sb_cookie_response.unwrap()))
        .await
        .unwrap();

    expect(&mut c, ids.cfg_cb_finish).await;
    c.send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
        .await
        .unwrap();
    let welcome = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&welcome.data, "welcome to cookie_cfg"));
    expect(&mut c, ids.play_cb_commands).await;

    loop {
        if next_event(&mut ev).await == "cookie_cfg:cookie:myplugin:switch_cookie=switch-payload-99"
        {
            break;
        }
    }
}

#[tokio::test]
async fn seamless_switch_cross_dimension_uses_respawn() {
    fn build_spawn_info(proto: i32, dim_type: i32, dim_name: &str, game_mode: u8) -> Vec<u8> {
        let mut w = Writer::new();
        if proto >= crate::versions::p::V1_20_5 {
            w.varint(dim_type);
        } else {
            w.string(dim_name);
        }
        w.string(dim_name)
            .bytes(&0x1234_5678i64.to_be_bytes())
            .bytes(&[game_mode, 255u8]) // game_mode, previous_game_mode (-1)
            .bool(false) // is_debug
            .bool(false) // is_flat
            .bool(false) // has_death_location
            .varint(0); // portal_cooldown
        if proto >= crate::versions::p::V1_21_2 {
            w.varint(63); // sea_level
        }
        w.0
    }

    fn build_login(proto: i32, entity_id: i32, dim_type: i32, dim_name: &str) -> Vec<u8> {
        let spawn = build_spawn_info(proto, dim_type, dim_name, 0);
        let mut w = Writer::new();
        w.bytes(&entity_id.to_be_bytes())
            .bool(false) // hardcore
            .varint(3)
            .string("minecraft:overworld")
            .string("minecraft:the_nether")
            .string("minecraft:the_end")
            .varint(20) // max players
            .varint(10) // view distance
            .varint(8) // simulation distance
            .bool(false) // reduced debug
            .bool(true) // respawn screen
            .bool(false) // limited crafting
            .bytes(&spawn);
        if proto >= crate::versions::p::V1_20_5 {
            w.bool(false); // enforces_secure_chat
        }
        w.0
    }

    async fn dim_backend(
        name: &'static str,
        proto: i32,
        entity_id: i32,
        dim_type: i32,
        dim_name: &'static str,
        ev: mpsc::UnboundedSender<String>,
    ) -> String {
        let ids = crate::versions::ids(proto).unwrap();
        let pp = crate::packets::play_packets(proto).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            loop {
                let (s, _) = listener.accept().await.unwrap();
                let ev = ev.clone();
                tokio::spawn(async move {
                    let mut c = Conn::new(s);
                    let _hs = c.read().await.unwrap();
                    let _start = c.read().await.unwrap();
                    let mut w = Writer::new();
                    w.varint(16);
                    c.send(&w.packet(0x03)).await.unwrap();
                    c.set_compression(16);
                    c.send(&Packet::new(0x02, vec![])).await.unwrap();
                    assert_eq!(c.read().await.unwrap().id, 0x03);

                    let mut w = Writer::new();
                    w.string("sweep:server").bytes(name.as_bytes());
                    c.send(&w.packet(ids.cfg_cb_plugin)).await.unwrap();
                    c.send(&Packet::new(
                        ids.cfg_cb_registry,
                        b"vanilla-registry".to_vec(),
                    ))
                    .await
                    .unwrap();
                    loop {
                        let p = c.read().await.unwrap();
                        if p.id == ids.cfg_sb_client_info {
                            break;
                        }
                    }
                    c.send(&Packet::new(ids.cfg_cb_finish, vec![]))
                        .await
                        .unwrap();
                    while c.read().await.unwrap().id != ids.cfg_sb_finish_ack {}

                    // Send full Login packet for this backend's dimension.
                    let login_data = build_login(proto, entity_id, dim_type, dim_name);
                    c.send(&Packet::new(pp.cb_login.unwrap(), login_data))
                        .await
                        .unwrap();

                    // Send a scoreboard objective and team so we can verify cleanup on switch.
                    let mut obj = Writer::new();
                    obj.string("board").bytes(&[0]);
                    c.send(&obj.packet(pp.cb_scoreboard_objective.unwrap()))
                        .await
                        .unwrap();
                    let mut team = Writer::new();
                    team.string("team1").bytes(&[0]);
                    c.send(&team.packet(pp.cb_teams.unwrap())).await.unwrap();

                    // Send an entity-id packet targeting our player entity_id to verify remapping.
                    let mut status = Writer::new();
                    status.bytes(&entity_id.to_be_bytes()).bytes(&[24u8]);
                    c.send(&status.packet(pp.cb_entity_status.unwrap()))
                        .await
                        .unwrap();

                    // Minimal command tree so chat/commands work.
                    c.send(&Packet::new(ids.play_cb_commands, vec![1, 0, 0, 0]))
                        .await
                        .unwrap();

                    while let Ok(Some(p)) = c.reader.read().await {
                        if Some(p.id) == ids.play_sb_unsigned_command {
                            let cmd = p.reader().string(256).unwrap();
                            if cmd == "portal_nether" {
                                let mut respawn =
                                    build_spawn_info(proto, 1, "minecraft:the_nether", 0);
                                respawn.push(3u8); // KEEP_ALL_DATA (portal travel)
                                c.send(&Packet::new(pp.cb_respawn.unwrap(), respawn))
                                    .await
                                    .unwrap();
                            }
                        } else if p.id == pp.sb_entity[2].0 {
                            // entity_action (VarInt0)
                            let target = p.reader().varint().unwrap();
                            let _ = ev.send(format!("{name}:entity_action:{target}"));
                        }
                    }
                });
            }
        });
        addr
    }

    // Test on 1.21.11 (774, has VarInt dimension_type + sea_level + sb_player_loaded).
    let proto = 774;
    let ids = crate::versions::ids(proto).unwrap();
    let pp = crate::packets::play_packets(proto).unwrap();
    let (ev_tx, mut ev) = mpsc::unbounded_channel();

    let a = dim_backend("a", proto, 10, 0, "minecraft:overworld", ev_tx.clone()).await;
    let b = dim_backend("b", proto, 42, 0, "minecraft:overworld", ev_tx.clone()).await;
    let c_end = dim_backend("end", proto, 77, 2, "minecraft:the_end", ev_tx.clone()).await;
    let d_nether = dim_backend("nether", proto, 99, 1, "minecraft:the_nether", ev_tx).await;

    let (addr, _proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: true,
            try_servers: Some(vec!["a".into()]),
            ..Default::default()
        },
        &[("a", a), ("b", b), ("end", c_end), ("nether", d_nether)],
    )
    .await;

    // 1. Join backend "a" (Overworld, client_id = 10).
    let mut client = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(proto).string("localhost").u16(25565).varint(2);
    client.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("NetherTraveler").uuid(&uuid::Uuid::nil());
    client.send(&w.packet(0x00)).await.unwrap();
    let comp = expect(&mut client, 0x03).await;
    client.set_compression(comp.reader().varint().unwrap());
    expect(&mut client, 0x02).await;
    client.send(&Packet::new(0x03, vec![])).await.unwrap();
    client
        .send(&Packet::new(ids.cfg_sb_client_info, vec![1, 2, 3]))
        .await
        .unwrap();
    expect(&mut client, ids.cfg_cb_plugin).await;
    expect(&mut client, ids.cfg_cb_registry).await;
    expect(&mut client, ids.cfg_cb_finish).await;
    client
        .send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
        .await
        .unwrap();

    let login = expect(&mut client, pp.cb_login.unwrap()).await;
    assert_eq!(
        crate::seamless::parse_login(&login.data, proto)
            .unwrap()
            .dimension
            .name,
        "minecraft:overworld"
    );
    read_until(&mut client, ids.play_cb_commands).await;

    // 2. Travel through a Nether portal on backend "a" -> receives cb_respawn (Nether).
    let mut w = Writer::new();
    w.string("portal_nether");
    client
        .send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
        .await
        .unwrap();
    let nether_respawn = expect(&mut client, pp.cb_respawn.unwrap()).await;
    assert_eq!(
        crate::seamless::parse_respawn_dimension(&nether_respawn.data, proto)
            .unwrap()
            .name,
        "minecraft:the_nether"
    );

    // Helper to switch to `target` and verify a clean cross-dimension Respawn switch
    // (no Start Configuration, no raw Login in Play, scoreboards removed, Respawn with
    // data_kept=0, entity id remapped to client_id=10).
    async fn switch_and_verify(
        client: &mut Conn,
        proto: i32,
        ids: &crate::versions::Ids,
        pp: &crate::packets::PlayPackets,
        target: &str,
        expected_dim: &str,
        expected_server_id: i32,
    ) {
        let mut w = Writer::new();
        w.string(&format!("server {target}"));
        client
            .send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
            .await
            .unwrap();

        let mut saw_obj_remove = false;
        let mut saw_team_remove = false;
        let mut saw_respawn = false;
        let mut saw_remapped_status = false;

        loop {
            let p = tokio::time::timeout(Duration::from_secs(5), client.read())
                .await
                .unwrap()
                .unwrap();
            assert_ne!(
                p.id, ids.play_cb_start_config,
                "cross-dimension switch to {target} should not reconfigure"
            );
            assert_ne!(
                p.id,
                pp.cb_login.unwrap(),
                "cross-dimension switch to {target} must send Respawn, not raw Login in Play"
            );
            if Some(p.id) == pp.cb_scoreboard_objective {
                let mut r = p.reader();
                if r.string(64).unwrap() == "board" && r.bytes(1).unwrap()[0] == 1 {
                    saw_obj_remove = true;
                }
            } else if Some(p.id) == pp.cb_teams {
                let mut r = p.reader();
                if r.string(64).unwrap() == "team1" && r.bytes(1).unwrap()[0] == 1 {
                    saw_team_remove = true;
                }
            } else if Some(p.id) == pp.cb_respawn {
                let dim = crate::seamless::parse_respawn_dimension(&p.data, proto).unwrap();
                assert_eq!(dim.name, expected_dim);
                assert_eq!(
                    *p.data.last().unwrap(),
                    0u8,
                    "synthesized Respawn must have data_kept = 0"
                );
                saw_respawn = true;
            } else if Some(p.id) == pp.cb_entity_status {
                let mut r = p.reader();
                let eid = r.i32().unwrap();
                let status = r.bytes(1).unwrap()[0];
                if status == 24 {
                    assert_eq!(
                        eid, 10,
                        "backend entity id {expected_server_id} must be rewritten to client_id 10"
                    );
                    saw_remapped_status = true;
                }
            } else if p.id == ids.play_cb_commands {
                break;
            }
        }

        assert!(saw_obj_remove, "old scoreboard objective must be removed");
        assert!(saw_team_remove, "old team must be removed");
        assert!(saw_respawn, "must receive synthesized cb_respawn");
        assert!(
            saw_remapped_status,
            "backend entity status must be rewritten to client_id"
        );
    }

    // 3. Nether (on "a") -> Overworld (on "b")
    switch_and_verify(&mut client, proto, &ids, pp, "b", "minecraft:overworld", 42).await;

    // Verify serverbound entity packet (client_id=10) is rewritten to server_id=42 on backend "b".
    let mut act = Writer::new();
    act.varint(10).varint(0).varint(0);
    client.send(&act.packet(pp.sb_entity[2].0)).await.unwrap();
    assert_eq!(next_event(&mut ev).await, "b:entity_action:42");

    // 4. Overworld (on "b") -> End (on "end")
    switch_and_verify(&mut client, proto, &ids, pp, "end", "minecraft:the_end", 77).await;

    // 5. End (on "end") -> Nether (on "nether")
    switch_and_verify(
        &mut client,
        proto,
        &ids,
        pp,
        "nether",
        "minecraft:the_nether",
        99,
    )
    .await;

    // 6. Nether (on "nether") -> End (on "end")
    switch_and_verify(&mut client, proto, &ids, pp, "end", "minecraft:the_end", 77).await;
}

#[tokio::test]
async fn seamless_switch_26_3_unloads_chunks_and_remaps_entities() {
    fn build_login_26_3(entity_id: i32) -> Vec<u8> {
        let mut w = Writer::new();
        w.bytes(&entity_id.to_be_bytes())
            .bool(false) // hardcore
            .varint(1)
            .string("minecraft:overworld")
            .varint(20) // max players
            .varint(10) // view distance
            .varint(8) // simulation distance
            .bool(false) // reduced debug
            .bool(true) // respawn screen
            .bool(false) // limited crafting
            // CommonPlayerSpawnInfo (26.3: VarInt dim_type, optional VarInt prev_game_mode, sea_level)
            .varint(0) // dimension_type
            .string("minecraft:overworld")
            .bytes(&0x1234_5678i64.to_be_bytes())
            .bytes(&[0u8]) // game_mode
            .varint(0) // previous_game_mode (OptionalInt.empty())
            .bool(false) // is_debug
            .bool(false) // is_flat
            .bool(false) // has_death_location
            .varint(0) // portal_cooldown
            .varint(63) // sea_level
            .bool(false); // enforces_secure_chat
        w.0
    }

    async fn backend_26_3(
        name: &'static str,
        entity_id: i32,
        send_chunk: Option<(i32, i32)>,
        send_entity_packets: bool,
        ev: mpsc::UnboundedSender<String>,
    ) -> String {
        let proto = 777;
        let ids = crate::versions::ids(proto).unwrap();
        let pp = crate::packets::play_packets(proto).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            loop {
                let (s, _) = listener.accept().await.unwrap();
                let ev = ev.clone();
                tokio::spawn(async move {
                    let mut c = Conn::new(s);
                    let _hs = c.read().await.unwrap();
                    let _start = c.read().await.unwrap();
                    let mut w = Writer::new();
                    w.varint(16);
                    c.send(&w.packet(0x03)).await.unwrap();
                    c.set_compression(16);
                    c.send(&Packet::new(0x02, vec![])).await.unwrap();
                    assert_eq!(c.read().await.unwrap().id, 0x03);

                    let mut w = Writer::new();
                    w.string("sweep:server").bytes(name.as_bytes());
                    c.send(&w.packet(ids.cfg_cb_plugin)).await.unwrap();
                    c.send(&Packet::new(
                        ids.cfg_cb_registry,
                        b"vanilla-26-3-registry".to_vec(),
                    ))
                    .await
                    .unwrap();
                    loop {
                        let p = c.read().await.unwrap();
                        if p.id == ids.cfg_sb_client_info {
                            break;
                        }
                    }
                    c.send(&Packet::new(ids.cfg_cb_finish, vec![]))
                        .await
                        .unwrap();
                    while c.read().await.unwrap().id != ids.cfg_sb_finish_ack {}

                    c.send(&Packet::new(
                        pp.cb_login.unwrap(),
                        build_login_26_3(entity_id),
                    ))
                    .await
                    .unwrap();

                    if let Some((cx, cz)) = send_chunk {
                        let mut chunk = Writer::new();
                        chunk
                            .bytes(&cx.to_be_bytes())
                            .bytes(&cz.to_be_bytes())
                            .bytes(&[0u8; 4]);
                        c.send(&chunk.packet(pp.cb_map_chunk.unwrap()))
                            .await
                            .unwrap();
                    }

                    if send_entity_packets {
                        // Entity status (Int0)
                        let mut status = Writer::new();
                        status.bytes(&entity_id.to_be_bytes()).bytes(&[24u8]);
                        c.send(&status.packet(pp.cb_entity_status.unwrap()))
                            .await
                            .unwrap();

                        // 26.3 SWING_ANIMATION (0x7B, VarInt0)
                        let mut swing = Writer::new();
                        swing.varint(entity_id).varint(0).varint(1);
                        c.send(&swing.packet(0x7B)).await.unwrap();
                    }

                    c.send(&Packet::new(ids.play_cb_commands, vec![1, 0, 0, 0]))
                        .await
                        .unwrap();

                    while let Ok(Some(p)) = c.reader.read().await {
                        if p.id == 0x2A {
                            // entity_action (VarInt0)
                            let target = p.reader().varint().unwrap();
                            let _ = ev.send(format!("{name}:entity_action:{target}"));
                        } else if p.id == 0x3F {
                            // spectate_entity (OptionalVarInt0)
                            let raw = p.reader().varint().unwrap();
                            let _ = ev.send(format!("{name}:spectate:{raw}"));
                        }
                    }
                });
            }
        });
        addr
    }

    let proto = 777;
    let ids = crate::versions::ids(proto).unwrap();
    let pp = crate::packets::play_packets(proto).expect("26.3 (777) must have PlayPackets");
    assert_eq!(pp.cb_login, Some(0x32));
    assert_eq!(pp.cb_map_chunk, Some(0x2E));
    assert_eq!(pp.cb_unload_chunk, Some(0x26));

    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = backend_26_3("a", 10, Some((3, -2)), false, ev_tx.clone()).await;
    let b = backend_26_3("b", 77, None, true, ev_tx).await;

    let (addr, _proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: true,
            try_servers: Some(vec!["a".into()]),
            ..Default::default()
        },
        &[("a", a), ("b", b)],
    )
    .await;

    // 1. Join backend "a" as a 26.3 (777) client (client_id = 10).
    let mut client = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(proto).string("localhost").u16(25565).varint(2);
    client.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("Player263").uuid(&uuid::Uuid::nil());
    client.send(&w.packet(0x00)).await.unwrap();
    let comp = expect(&mut client, 0x03).await;
    client.set_compression(comp.reader().varint().unwrap());
    expect(&mut client, 0x02).await;
    client.send(&Packet::new(0x03, vec![])).await.unwrap();
    client
        .send(&Packet::new(ids.cfg_sb_client_info, vec![1, 2, 3]))
        .await
        .unwrap();
    expect(&mut client, ids.cfg_cb_plugin).await;
    expect(&mut client, ids.cfg_cb_registry).await;
    expect(&mut client, ids.cfg_cb_finish).await;
    client
        .send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
        .await
        .unwrap();

    let login = expect(&mut client, 0x32).await;
    assert_eq!(
        crate::seamless::parse_login(&login.data, proto)
            .unwrap()
            .dimension
            .name,
        "minecraft:overworld"
    );
    expect(&mut client, 0x2E).await; // map_chunk (3, -2)
    read_until(&mut client, ids.play_cb_commands).await;

    // 2. Switch to backend "b" in the same dimension (Overworld).
    let mut w = Writer::new();
    w.string("server b");
    client
        .send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
        .await
        .unwrap();

    let mut saw_unload_chunk = false;
    let mut saw_remapped_status = false;
    let mut saw_remapped_swing = false;

    loop {
        let p = tokio::time::timeout(Duration::from_secs(5), client.read())
            .await
            .unwrap()
            .unwrap();
        assert_ne!(
            p.id, ids.play_cb_start_config,
            "26.3 same-dimension seamless switch must stay in Play (no StartConfiguration)"
        );
        assert_ne!(
            p.id, 0x32,
            "26.3 same-dimension seamless switch must not send Login in Play"
        );
        if p.id == 0x26 {
            let mut r = p.reader();
            let cz = r.i32().unwrap();
            let cx = r.i32().unwrap();
            if (cx, cz) == (3, -2) {
                saw_unload_chunk = true;
            }
        } else if p.id == 0x22 {
            let mut r = p.reader();
            let eid = r.i32().unwrap();
            let status = r.bytes(1).unwrap()[0];
            if status == 24 {
                assert_eq!(eid, 10, "entity_status entity_id 77 must remap to 10");
                saw_remapped_status = true;
            }
        } else if p.id == 0x7B {
            let eid = p.reader().varint().unwrap();
            assert_eq!(eid, 10, "SWING_ANIMATION entity_id 77 must remap to 10");
            saw_remapped_swing = true;
        } else if p.id == ids.play_cb_commands {
            break;
        }
    }

    assert!(saw_unload_chunk, "must unload chunk (3, -2) via 0x26");
    assert!(saw_remapped_status, "must remap entity_status to client_id");
    assert!(
        saw_remapped_swing,
        "must remap 26.3 SWING_ANIMATION (0x7B) to client_id"
    );

    // 3. Verify serverbound entity_action (0x2A) and spectate_entity (0x3F, OptionalVarInt0).
    let mut act = Writer::new();
    act.varint(10).varint(0).varint(0);
    client.send(&act.packet(0x2A)).await.unwrap();
    assert_eq!(next_event(&mut ev).await, "b:entity_action:77");

    let mut spec = Writer::new();
    spec.varint(10 + 1); // OptionalInt.of(10)
    client.send(&spec.packet(0x3F)).await.unwrap();
    assert_eq!(next_event(&mut ev).await, "b:spectate:78"); // OptionalInt.of(77)

    let mut spec_none = Writer::new();
    spec_none.varint(0); // OptionalInt.empty()
    client.send(&spec_none.packet(0x3F)).await.unwrap();
    assert_eq!(next_event(&mut ev).await, "b:spectate:0");
}
