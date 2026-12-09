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
async fn plugins_1_2_tab_header_footer_dedup_and_display_look() {
    use crate::plugins::Host;
    // Backend that broadcasts ADD_PLAYER for each connecting player to all connected clients.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr_b = listener.local_addr().unwrap().to_string();
    let (add_tx, _) = tokio::sync::broadcast::channel::<(uuid::Uuid, String)>(16);
    let peers: Arc<std::sync::Mutex<Vec<(uuid::Uuid, String)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    tokio::spawn({
        let add_tx = add_tx.clone();
        let peers = peers.clone();
        async move {
            loop {
                let (s, _) = listener.accept().await.unwrap();
                let add_tx = add_tx.clone();
                let mut add_rx = add_tx.subscribe();
                let peers = peers.clone();
                tokio::spawn(async move {
                    let mut c = Conn::new(s);
                    let _hs = c.read().await.unwrap();
                    let _start = c.read().await.unwrap();
                    let mut w = Writer::new();
                    w.varint(16);
                    c.send(&w.packet(0x03)).await.unwrap();
                    c.set_compression(16);
                    let mut w = Writer::new();
                    w.varint(7).string("velocity:player_info").bytes(&[4]);
                    c.send(&w.packet(0x04)).await.unwrap();
                    let resp = c.read().await.unwrap();
                    let mut r = resp.reader();
                    r.varint().unwrap();
                    r.bytes(1).unwrap();
                    let signed = r.remaining();
                    let (_, payload) = signed.split_at(32);
                    let mut r = crate::protocol::Reader::new(payload);
                    r.varint().unwrap();
                    let _ip = r.string(64).unwrap();
                    let uuid = r.uuid().unwrap();
                    let name = r.string(16).unwrap();

                    c.send(&Packet::new(0x02, vec![])).await.unwrap();
                    assert_eq!(c.read().await.unwrap().id, 0x03);
                    let mut w = Writer::new();
                    w.string("sweep:server").bytes(b"a");
                    c.send(&w.packet(0x01)).await.unwrap();
                    c.send(&Packet::new(0x07, b"vanilla-registry".to_vec()))
                        .await
                        .unwrap();
                    while c.read().await.unwrap().id != 0x00 {}
                    c.send(&Packet::new(0x03, vec![])).await.unwrap();
                    while c.read().await.unwrap().id != 0x03 {}

                    let mut w = Writer::new();
                    w.bytes(
                        &crate::component::Text::new()
                            .push("welcome to a", "white")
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

                    let peers_snapshot = {
                        let mut guard = peers.lock().unwrap();
                        guard.push((uuid, name.clone()));
                        guard.clone()
                    };
                    // Send existing peers + self ADD_PLAYER to this connection
                    for (pu, pn) in &peers_snapshot {
                        let mut w = Writer::new();
                        w.0.push(0x01 | 0x08);
                        w.varint(1).uuid(pu).string(pn).varint(0).bool(true);
                        c.send(&w.packet(0x3E)).await.unwrap();
                    }
                    let _ = add_tx.send((uuid, name));

                    loop {
                        tokio::select! {
                            Ok((pu, pn)) = add_rx.recv() => {
                                if pu != uuid {
                                    let mut w = Writer::new();
                                    w.0.push(0x01 | 0x08);
                                    w.varint(1).uuid(&pu).string(&pn).varint(0).bool(true);
                                    let _ = c.send(&w.packet(0x3E)).await;
                                }
                            }
                            res = c.reader.read() => {
                                if !matches!(res, Ok(Some(_))) {
                                    return;
                                }
                            }
                        }
                    }
                });
            }
        }
    });

    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", addr_b)]).await;
    let (mut c_alice, _) = join_as(addr, "Alice", "localhost", None).await;
    let (mut c_bob, _) = join_as(addr, "Bob", "localhost", None).await;

    // Drain backend's ADD_PLAYER packets on both clients.
    expect(&mut c_alice, 0x3E).await; // Alice
    expect(&mut c_alice, 0x3E).await; // Bob
    expect(&mut c_bob, 0x3E).await; // Alice
    expect(&mut c_bob, 0x3E).await; // Bob

    // 1. tab header/footer with newline
    let res = proxy.call(
        "tabtest",
        &serde_json::json!({
            "op": "tab",
            "updates": [{
                "player": "Alice",
                "header": "&bLine1\n&7Line2",
                "footer": "&eFoot"
            }]
        }),
    );
    assert_eq!(res, serde_json::json!({"ok": true, "updated": 1}));
    let hf = expect(&mut c_alice, 0x6D).await;
    assert!(contains(&hf.data, "Line1\n"));
    assert!(contains(&hf.data, "Line2"));
    assert!(contains(&hf.data, "Foot"));

    // 2. Calling again with identical values sends nothing new
    let res2 = proxy.call(
        "tabtest",
        &serde_json::json!({
            "op": "tab",
            "updates": [{
                "player": "Alice",
                "header": "&bLine1\n&7Line2",
                "footer": "&eFoot"
            }]
        }),
    );
    assert_eq!(res2, serde_json::json!({"ok": true, "updated": 1}));
    assert!(
        tokio::time::timeout(Duration::from_millis(80), c_alice.read())
            .await
            .is_err(),
        "identical tab call should emit no packets"
    );

    // 3. Setting display sends player_info_update with DISPLAY_NAME to both clients
    let res3 = proxy.call(
        "tabtest",
        &serde_json::json!({
            "op": "tab",
            "updates": [{
                "player": "Alice",
                "display": "&c[Admin] Alice"
            }]
        }),
    );
    assert_eq!(res3, serde_json::json!({"ok": true, "updated": 1}));
    let alice_uuid = crate::auth::offline_uuid("Alice");
    for client in [&mut c_alice, &mut c_bob] {
        let pkt = expect(client, 0x3E).await;
        let mut r = pkt.reader();
        assert_eq!(r.bytes(1).unwrap()[0], 0x20); // ACT_DISPLAY_NAME
        assert_eq!(r.varint().unwrap(), 1);
        assert_eq!(r.uuid().unwrap(), alice_uuid);
        assert!(r.bool().unwrap());
        assert!(contains(&pkt.data, "[Admin] Alice"));
    }
}

#[tokio::test]
async fn plugins_1_2_tab_global_across_backends() {
    use crate::plugins::Host;
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx.clone()).await;
    let b = fake_backend("b", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            forced_hosts: BTreeMap::from([("b.example.com".into(), vec!["b".into()])]),
            ..Default::default()
        },
        &[("a", a), ("b", b)],
    )
    .await;

    let (mut c_alice, srv_a) = join_as(addr, "Alice", "localhost", None).await;
    let (mut c_bob, srv_b) = join_as(addr, "Bob", "b.example.com", None).await;
    assert_eq!(srv_a, "a");
    assert_eq!(srv_b, "b");

    let res = proxy.call(
        "tabtest",
        &serde_json::json!({"op": "tab_global", "groups": [["*"]]}),
    );
    assert_eq!(res, serde_json::json!({"ok": true}));

    let p_alice = expect(&mut c_alice, 0x3E).await;
    let mut r = p_alice.reader();
    assert_ne!(r.bytes(1).unwrap()[0] & 0x01, 0); // ACT_ADD_PLAYER
    assert_eq!(r.varint().unwrap(), 1);
    assert_eq!(r.uuid().unwrap(), crate::auth::offline_uuid("Bob"));
    assert_eq!(r.string(16).unwrap(), "Bob");

    let p_bob = expect(&mut c_bob, 0x3E).await;
    let mut r = p_bob.reader();
    assert_ne!(r.bytes(1).unwrap()[0] & 0x01, 0);
    assert_eq!(r.varint().unwrap(), 1);
    assert_eq!(r.uuid().unwrap(), crate::auth::offline_uuid("Alice"));
    assert_eq!(r.string(16).unwrap(), "Alice");

    // null turns it off and removes the extra entries
    let off = proxy.call(
        "tabtest",
        &serde_json::json!({"op": "tab_global", "groups": null}),
    );
    assert_eq!(off, serde_json::json!({"ok": true}));

    let rem_alice = expect(&mut c_alice, 0x3D).await;
    let mut r = rem_alice.reader();
    assert_eq!(r.varint().unwrap(), 1);
    assert_eq!(r.uuid().unwrap(), crate::auth::offline_uuid("Bob"));

    let rem_bob = expect(&mut c_bob, 0x3D).await;
    let mut r = rem_bob.reader();
    assert_eq!(r.varint().unwrap(), 1);
    assert_eq!(r.uuid().unwrap(), crate::auth::offline_uuid("Alice"));
}

#[tokio::test]
async fn plugins_1_2_bossbar_and_sidebar() {
    use crate::plugins::Host;
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
    let mut c = join(addr).await;

    // Boss bar add
    let res = proxy.call(
        "hudplug",
        &serde_json::json!({
            "op": "bossbar",
            "updates": [{
                "player": "Tester",
                "id": "news",
                "text": "&eWelcome!",
                "progress": 0.5,
                "color": "yellow",
                "style": "notched_10"
            }]
        }),
    );
    assert_eq!(res, serde_json::json!({"ok": true, "updated": 1}));
    let add_bar = expect(&mut c, 0x0A).await;
    let mut r = add_bar.reader();
    let bar_uuid = r.uuid().unwrap();
    assert_eq!(r.varint().unwrap(), 0); // add
    assert!(contains(&add_bar.data, "Welcome!"));

    // Boss bar remove
    let res = proxy.call(
        "hudplug",
        &serde_json::json!({
            "op": "bossbar",
            "updates": [{"player": "Tester", "id": "news", "remove": true}]
        }),
    );
    assert_eq!(res, serde_json::json!({"ok": true, "updated": 1}));
    let rem_bar = expect(&mut c, 0x0A).await;
    let mut r = rem_bar.reader();
    assert_eq!(r.uuid().unwrap(), bar_uuid);
    assert_eq!(r.varint().unwrap(), 1); // remove

    // Sidebar show -> objective create + scores + display slot 1
    let res = proxy.call(
        "hudplug",
        &serde_json::json!({
            "op": "sidebar",
            "updates": [{
                "player": "Tester",
                "title": "&bBoard",
                "lines": ["&aFirst", "&7Second"]
            }]
        }),
    );
    assert_eq!(res, serde_json::json!({"ok": true, "updated": 1}));

    let obj = expect(&mut c, 0x5E).await;
    let mut r = obj.reader();
    assert_eq!(r.string(32767).unwrap(), "sweep_sidebar");
    assert_eq!(r.bytes(1).unwrap()[0], 0); // create
    assert!(contains(&obj.data, "Board"));

    let s0 = expect(&mut c, 0x61).await;
    let mut r = s0.reader();
    assert_eq!(r.string(32767).unwrap(), "l0");
    assert_eq!(r.string(32767).unwrap(), "sweep_sidebar");
    assert_eq!(r.varint().unwrap(), 15);
    assert!(contains(&s0.data, "First"));

    let s1 = expect(&mut c, 0x61).await;
    let mut r = s1.reader();
    assert_eq!(r.string(32767).unwrap(), "l1");
    assert_eq!(r.string(32767).unwrap(), "sweep_sidebar");
    assert_eq!(r.varint().unwrap(), 14);
    assert!(contains(&s1.data, "Second"));

    let disp = expect(&mut c, 0x57).await;
    let mut r = disp.reader();
    assert_eq!(r.varint().unwrap(), 1); // slot 1 = sidebar
    assert_eq!(r.string(32767).unwrap(), "sweep_sidebar");

    // Sidebar remove
    let res = proxy.call(
        "hudplug",
        &serde_json::json!({
            "op": "sidebar",
            "updates": [{"player": "Tester", "title": null}]
        }),
    );
    assert_eq!(res, serde_json::json!({"ok": true, "updated": 1}));
    let rem_obj = expect(&mut c, 0x5E).await;
    let mut r = rem_obj.reader();
    assert_eq!(r.string(32767).unwrap(), "sweep_sidebar");
    assert_eq!(r.bytes(1).unwrap()[0], 1); // remove
}

#[tokio::test]
async fn plugins_1_2_hud_defaults_overrides_and_reset() {
    use crate::plugins::Host;
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let (mut c_alice, _) = join_as(addr, "Alice", "localhost", None).await;
    let (mut c_bob, _) = join_as(addr, "Bob", "localhost", None).await;

    // 1. "*" header/footer with %player% and %online% renders per player
    let res = proxy.call(
        "tabtest",
        &serde_json::json!({
            "op": "tab",
            "updates": [{
                "player": "*",
                "header": "&bHi %player% (%online%)",
                "footer": "&7srv:%server%",
                "order": "%weight%"
            }]
        }),
    );
    assert_eq!(res, serde_json::json!({"ok": true, "updated": 2}));

    let hf_a = expect(&mut c_alice, 0x6D).await;
    assert!(contains(&hf_a.data, "Hi Alice (2)"));
    assert!(contains(&hf_a.data, "srv:a"));
    // order: "%weight%" creates proxy teams for Alice and Bob
    expect(&mut c_alice, 0x60).await;
    expect(&mut c_alice, 0x60).await;

    let hf_b = expect(&mut c_bob, 0x6D).await;
    assert!(contains(&hf_b.data, "Hi Bob (2)"));
    assert!(contains(&hf_b.data, "srv:a"));
    expect(&mut c_bob, 0x60).await;
    expect(&mut c_bob, 0x60).await;

    // 2. A player who joins later gets the default (and %online% updates to 3 for everyone)
    let mut c_charlie = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c_charlie.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("Charlie").uuid(&uuid::Uuid::nil());
    c_charlie.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c_charlie, 0x03).await;
    c_charlie.set_compression(64);
    expect(&mut c_charlie, 0x02).await;
    c_charlie.send(&Packet::new(0x03, vec![])).await.unwrap();
    c_charlie
        .send(&Packet::new(0x00, vec![1, 2, 3]))
        .await
        .unwrap();
    expect(&mut c_charlie, 0x01).await;
    expect(&mut c_charlie, 0x07).await;
    expect(&mut c_charlie, 0x03).await;
    c_charlie.send(&Packet::new(0x03, vec![])).await.unwrap();
    // Existing teams (Alice & Bob) are sent on join via set_all_looks
    expect(&mut c_charlie, 0x60).await;
    expect(&mut c_charlie, 0x60).await;
    let welcome_c = expect(&mut c_charlie, 0x6C).await;
    assert!(contains(&welcome_c.data, "welcome to a"));
    expect(&mut c_charlie, 0x11).await;

    let hf_c = expect(&mut c_charlie, 0x6D).await;
    assert!(contains(&hf_c.data, "Hi Charlie (3)"));
    assert!(contains(&hf_c.data, "srv:a"));
    expect(&mut c_charlie, 0x60).await; // Charlie's team

    let hf_a2 = read_until(&mut c_alice, 0x6D).await;
    assert!(contains(&hf_a2.data, "Hi Alice (3)"));
    expect(&mut c_alice, 0x60).await; // Charlie's team
    let hf_b2 = read_until(&mut c_bob, 0x6D).await;
    assert!(contains(&hf_b2.data, "Hi Bob (3)"));
    expect(&mut c_bob, 0x60).await; // Charlie's team

    // 3. Per-player override wins (and keeps inherited footer), Bob gets no header/footer
    let res_ov = proxy.call(
        "tabtest",
        &serde_json::json!({
            "op": "tab",
            "updates": [{
                "player": "Alice",
                "header": "&eVIP %player%",
                "order": "non_integer"
            }]
        }),
    );
    assert_eq!(res_ov, serde_json::json!({"ok": true, "updated": 1}));

    let hf_a3 = expect(&mut c_alice, 0x6D).await;
    assert!(contains(&hf_a3.data, "VIP Alice"));
    assert!(contains(&hf_a3.data, "srv:a"));
    expect(&mut c_alice, 0x60).await; // Alice's team removed (order became None)
    expect(&mut c_bob, 0x60).await; // Alice's team removed on Bob
    assert!(
        tokio::time::timeout(Duration::from_millis(80), c_bob.read())
            .await
            .is_err(),
        "per-player header override for Alice must not re-send header/footer to Bob"
    );

    // 4. reset restores the "*" default for Alice
    let res_rst = proxy.call(
        "tabtest",
        &serde_json::json!({
            "op": "tab",
            "updates": [{
                "player": "Alice",
                "reset": true
            }]
        }),
    );
    assert_eq!(res_rst, serde_json::json!({"ok": true, "updated": 1}));
    let hf_a4 = expect(&mut c_alice, 0x6D).await;
    assert!(contains(&hf_a4.data, "Hi Alice (3)"));
    expect(&mut c_alice, 0x60).await; // Alice's team restored
}

#[tokio::test]
async fn plugins_1_2_hud_ping_rerenders_without_plugin_call() {
    use crate::plugins::Host;
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
    let mut c = join(addr).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Tester@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    let res = proxy.call(
        "tabtest",
        &serde_json::json!({
            "op": "tab",
            "updates": [{
                "player": "*",
                "header": "Ping:%ping% Colored:%ping_colored%"
            }]
        }),
    );
    assert_eq!(res, serde_json::json!({"ok": true, "updated": 1}));
    let hf1 = expect(&mut c, 0x6D).await;
    assert!(contains(&hf1.data, "Ping:? Colored:?"));

    // Keep-alive measurement updates %ping% and %ping_colored% automatically.
    command(&mut c, "keepalive").await;
    assert_eq!(next_event(&mut ev).await, "a:command:keepalive");
    let ka = expect(&mut c, 0x26).await;
    let ka_id = ka.reader().i64().unwrap();
    tokio::time::sleep(Duration::from_millis(12)).await;
    c.send(&Packet::new(0x18, ka_id.to_be_bytes().to_vec()))
        .await
        .unwrap();
    assert_eq!(next_event(&mut ev).await, "a:keepalive:987654321");

    let hf2 = expect(&mut c, 0x6D).await;
    assert!(contains(&hf2.data, "Ping:"));
    assert!(!contains(&hf2.data, "Ping:?"));
    assert!(!contains(&hf2.data, "Colored:?"));
}

#[tokio::test]
async fn plugins_1_2_hud_settings_time_and_animation() {
    use crate::plugins::Host;
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
    let mut c = join(addr).await;

    let bad = proxy.call(
        "tabtest",
        &serde_json::json!({"op": "hud_settings", "refresh_ms": 10}),
    );
    assert!(
        bad.get("error").is_some(),
        "expected validation error: {bad}"
    );

    let ok = proxy.call(
        "tabtest",
        &serde_json::json!({
            "op": "hud_settings",
            "refresh_ms": 1000,
            "utc_offset_minutes": 0,
            "time_format": "%H_%M",
            "date_format": "%Y.%m.%d",
            "animations": {
                "spin": {
                    "interval_ms": 100,
                    "frames": ["FRAME_ONE", "FRAME_TWO"]
                }
            }
        }),
    );
    assert_eq!(ok, serde_json::json!({"ok": true}));

    proxy.call(
        "tabtest",
        &serde_json::json!({
            "op": "tab",
            "updates": [{
                "player": "*",
                "header": "%animation:spin% T=%time% D=%date%"
            }]
        }),
    );

    let hf1 = expect(&mut c, 0x6D).await;
    let saw_one = contains(&hf1.data, "FRAME_ONE");
    let saw_two = contains(&hf1.data, "FRAME_TWO");
    assert!(saw_one ^ saw_two, "expected first animation frame");
    assert!(contains(&hf1.data, "T=") && contains(&hf1.data, "_"));
    assert!(contains(&hf1.data, "D=") && contains(&hf1.data, "."));

    // Animation interval (100ms) drives re-render even with refresh_ms = 1000.
    let expected_next = if saw_one { "FRAME_TWO" } else { "FRAME_ONE" };
    let hf2 = expect(&mut c, 0x6D).await;
    assert!(contains(&hf2.data, expected_next));
}

#[tokio::test]
async fn plugins_1_2_hud_sidebar_default_and_null_override() {
    use crate::plugins::Host;
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let (mut c_alice, _) = join_as(addr, "Alice", "localhost", None).await;
    let (mut c_bob, _) = join_as(addr, "Bob", "localhost", None).await;

    let res = proxy.call(
        "hudplug",
        &serde_json::json!({
            "op": "sidebar",
            "updates": [{
                "player": "*",
                "title": "&bBoard",
                "lines": ["&fUser:%player%"]
            }]
        }),
    );
    assert_eq!(res, serde_json::json!({"ok": true, "updated": 2}));

    for (client, name) in [(&mut c_alice, "Alice"), (&mut c_bob, "Bob")] {
        let obj = expect(client, 0x5E).await;
        assert!(contains(&obj.data, "Board"));
        let sc = expect(client, 0x61).await;
        assert!(contains(&sc.data, &format!("User:{name}")));
        expect(client, 0x57).await;
    }

    // title: null override for Alice hides it for Alice only
    let res_hide = proxy.call(
        "hudplug",
        &serde_json::json!({
            "op": "sidebar",
            "updates": [{"player": "Alice", "title": null}]
        }),
    );
    assert_eq!(res_hide, serde_json::json!({"ok": true, "updated": 1}));

    let rem = expect(&mut c_alice, 0x5E).await;
    let mut r = rem.reader();
    assert_eq!(r.string(32767).unwrap(), "sweep_sidebar");
    assert_eq!(r.bytes(1).unwrap()[0], 1); // remove

    assert!(
        tokio::time::timeout(Duration::from_millis(80), c_bob.read())
            .await
            .is_err(),
        "hiding Alice's sidebar must not affect Bob"
    );

    // reset restores the "*" sidebar for Alice
    let res_rst = proxy.call(
        "hudplug",
        &serde_json::json!({
            "op": "sidebar",
            "updates": [{"player": "Alice", "reset": true}]
        }),
    );
    assert_eq!(res_rst, serde_json::json!({"ok": true, "updated": 1}));
    let obj_back = expect(&mut c_alice, 0x5E).await;
    assert!(contains(&obj_back.data, "Board"));
    let sc_back = expect(&mut c_alice, 0x61).await;
    assert!(contains(&sc_back.data, "User:Alice"));
    expect(&mut c_alice, 0x57).await;
}

fn wat_gui_recorder_plugin(name: &str) -> Vec<u8> {
    let manifest = format!(
        r#"{{"abi":1,"name":"{name}","version":"1.4.0","events":["gui_click","gui_close"]}}"#
    );
    let click_pfx = r#"{"op":"data_set","key":"last_click","value":""#;
    let close_pfx = r#"{"op":"data_set","key":"last_close","value":""#;
    let sfx = r#""}"#;
    let src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 4)
            (global $heap (mut i32) (i32.const 8192))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 1024) "{ck_pfx_esc}")
            (data (i32.const 1152) "{cl_pfx_esc}")
            (data (i32.const 1280) "{sfx_esc}")
            (func $pack (param $ptr i32) (param $len i32) (result i64)
                (i64.or
                    (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                    (i64.extend_i32_u (local.get $len))
                )
            )
            (func $wrap_and_call (param $pfx i32) (param $pfx_len i32) (param $src i32) (param $len i32)
                (local $out i32)
                (local $i i32)
                (local $ch i32)
                (local.set $out (global.get $heap))
                (global.set $heap (i32.add (local.get $out) (i32.add (local.get $len) (i32.add (local.get $pfx_len) (i32.const {sfx_len})))))
                (memory.copy (local.get $out) (local.get $pfx) (local.get $pfx_len))
                (local.set $i (i32.const 0))
                (block $done
                    (loop $loop
                        (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
                        (local.set $ch (i32.load8_u (i32.add (local.get $src) (local.get $i))))
                        (if (i32.eq (local.get $ch) (i32.const 34))
                            (then (local.set $ch (i32.const 39)))
                        )
                        (i32.store8
                            (i32.add (local.get $out) (i32.add (local.get $pfx_len) (local.get $i)))
                            (local.get $ch)
                        )
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (br $loop)
                    )
                )
                (memory.copy
                    (i32.add (local.get $out) (i32.add (local.get $pfx_len) (local.get $len)))
                    (i32.const 1280)
                    (i32.const {sfx_len})
                )
                (drop (call $host_call
                    (local.get $out)
                    (i32.add (local.get $len) (i32.add (local.get $pfx_len) (i32.const {sfx_len})))
                ))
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
                ;; {{"event":"gui_click",...}} has 'i' (105) at offset 16; gui_close has 'o' (111).
                (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 16))) (i32.const 105))
                    (then (call $wrap_and_call (i32.const 1024) (i32.const {ck_pfx_len}) (local.get $ptr) (local.get $len)))
                    (else (call $wrap_and_call (i32.const 1152) (i32.const {cl_pfx_len}) (local.get $ptr) (local.get $len)))
                )
                (i64.const 0)
            )
        )
        "#,
        m_esc = wat_escape(&manifest),
        m_len = manifest.len(),
        ck_pfx_esc = wat_escape(click_pfx),
        ck_pfx_len = click_pfx.len(),
        cl_pfx_esc = wat_escape(close_pfx),
        cl_pfx_len = close_pfx.len(),
        sfx_esc = wat_escape(sfx),
        sfx_len = sfx.len(),
    );
    wat::parse_str(&src).expect("valid gui recorder wat")
}

#[tokio::test]
async fn plugins_1_4_title_actionbar_sound_and_stop_sound_764_and_774() {
    use crate::plugins::Host;

    for proto in [764, 774] {
        let ids = crate::versions::ids(proto).unwrap();
        let (ev_tx, _ev) = mpsc::unbounded_channel();
        let a = fake_backend_proto("a", proto, ev_tx).await;
        let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
        let mut c = join_proto(addr, "Alice", proto).await;

        // 1) Title + subtitle + custom timings + placeholder
        let res = proxy.call(
            "tplug",
            &serde_json::json!({
                "op": "title",
                "player": "*",
                "title": "&aHi %player%",
                "subtitle": "&7Online: %online%",
                "fade_in": 5,
                "stay": 40,
                "fade_out": 15,
            }),
        );
        assert_eq!(res, serde_json::json!({"ok": true, "updated": 1}));

        let times = expect(&mut c, ids.play_cb_title_times).await;
        let mut r = times.reader();
        assert_eq!(r.i32().unwrap(), 5);
        assert_eq!(r.i32().unwrap(), 40);
        assert_eq!(r.i32().unwrap(), 15);

        let sub = expect(&mut c, ids.play_cb_title_subtitle).await;
        assert!(contains(&sub.data, "Online: 1"));

        let txt = expect(&mut c, ids.play_cb_title_text).await;
        assert!(contains(&txt.data, "Hi Alice"));

        // 2) Subtitle only -> default timings 10/70/20 + subtitle + empty title text
        let res = proxy.call(
            "tplug",
            &serde_json::json!({
                "op": "title",
                "player": "Alice",
                "subtitle": "&eSubOnly",
            }),
        );
        assert_eq!(res, serde_json::json!({"ok": true, "updated": 1}));

        let times2 = expect(&mut c, ids.play_cb_title_times).await;
        let mut r = times2.reader();
        assert_eq!(r.i32().unwrap(), 10);
        assert_eq!(r.i32().unwrap(), 70);
        assert_eq!(r.i32().unwrap(), 20);
        let sub2 = expect(&mut c, ids.play_cb_title_subtitle).await;
        assert!(contains(&sub2.data, "SubOnly"));
        let txt2 = expect(&mut c, ids.play_cb_title_text).await;
        assert!(!contains(&txt2.data, "SubOnly"));

        // 3) Clear title
        let res = proxy.call(
            "tplug",
            &serde_json::json!({"op": "title", "player": "Alice", "clear": true}),
        );
        assert_eq!(res, serde_json::json!({"ok": true, "updated": 1}));
        let clr = expect(&mut c, ids.play_cb_title_clear).await;
        assert_eq!(clr.data, vec![1]);

        // 4) Actionbar with placeholder
        let res = proxy.call(
            "tplug",
            &serde_json::json!({"op": "actionbar", "player": "Alice", "text": "&bBar %player%"}),
        );
        assert_eq!(res, serde_json::json!({"ok": true, "updated": 1}));
        let ab = expect(&mut c, ids.play_cb_action_bar).await;
        assert!(contains(&ab.data, "Bar Alice"));

        // 5) Entity sound ("ui" maps to master=0 below 771, ui=10 from 771; pitch clamped to 2.0)
        let res = proxy.call(
            "tplug",
            &serde_json::json!({
                "op": "sound",
                "player": "Alice",
                "sound": "ui.button.click",
                "category": "ui",
                "volume": 0.75,
                "pitch": 5.0,
            }),
        );
        assert_eq!(res, serde_json::json!({"ok": true, "updated": 1}));
        let snd = expect(&mut c, ids.play_cb_entity_sound).await;
        let mut r = snd.reader();
        assert_eq!(r.varint().unwrap(), 0);
        assert_eq!(r.string(256).unwrap(), "minecraft:ui.button.click");
        assert!(!r.bool().unwrap());
        let expected_cat = if proto < 771 { 0 } else { 10 };
        assert_eq!(r.varint().unwrap(), expected_cat);
        assert_eq!(r.varint().unwrap(), 0); // entity_map.client
        let vol = f32::from_be_bytes(r.bytes(4).unwrap().try_into().unwrap());
        let pitch = f32::from_be_bytes(r.bytes(4).unwrap().try_into().unwrap());
        assert!((vol - 0.75).abs() < 1e-6);
        assert!((pitch - 2.0).abs() < 1e-6);
        let _seed = r.i64().unwrap();
        assert_eq!(r.remaining().len(), 0);

        // 6) Stop sound (both category and sound -> flags = 3)
        let res = proxy.call(
            "tplug",
            &serde_json::json!({
                "op": "stop_sound",
                "player": "*",
                "category": "ui",
                "sound": "ui.button.click",
            }),
        );
        assert_eq!(res, serde_json::json!({"ok": true, "updated": 1}));
        let stop = expect(&mut c, ids.play_cb_stop_sound).await;
        let mut r = stop.reader();
        assert_eq!(r.bytes(1).unwrap()[0], 3);
        assert_eq!(r.varint().unwrap(), expected_cat);
        assert_eq!(r.string(256).unwrap(), "minecraft:ui.button.click");
        assert_eq!(r.remaining().len(), 0);
    }
}

#[tokio::test]
async fn plugins_1_4_gui_open_set_click_resync_close_and_replaced() {
    use crate::plugins::Host;

    let proto = 774;
    let ids = crate::versions::ids(proto).unwrap();
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend_proto("a", proto, ev_tx.clone()).await;
    let b = fake_backend_proto("b", proto, ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a), ("b", b)]).await;

    let mut plugins = Plugins::none();
    plugins
        .load_bytes(
            "01_owner.wasm",
            &wat_gui_recorder_plugin("owner"),
            proxy.clone(),
        )
        .unwrap();
    plugins
        .load_bytes(
            "02_bystander.wasm",
            &wat_gui_recorder_plugin("bystander"),
            proxy.clone(),
        )
        .unwrap();
    proxy.set_plugins(plugins);

    let mut c = join_proto(addr, "Tester", proto).await;

    // 1) Unknown item returns error
    let bad = proxy.call(
        "owner",
        &serde_json::json!({
            "op": "gui_open",
            "player": "Tester",
            "id": "main",
            "title": "&8Menu",
            "rows": 3,
            "items": [{"slot": 0, "item": "not_a_real_item"}],
        }),
    );
    assert_eq!(
        bad,
        serde_json::json!({"error": "unknown item 'not_a_real_item'"})
    );

    // 2) gui_open sends Open Screen + Container Content
    let ok = proxy.call(
        "owner",
        &serde_json::json!({
            "op": "gui_open",
            "player": "Tester",
            "id": "main",
            "title": "&8Shop (%player%)",
            "rows": 3,
            "items": [{
                "slot": 13,
                "item": "minecraft:diamond",
                "count": 2,
                "name": "&bBuy",
                "lore": ["&7Click me"],
                "glow": true,
            }],
        }),
    );
    assert_eq!(ok, serde_json::json!({"ok": true}));

    let open = expect(&mut c, ids.play_cb_open_screen).await;
    let mut r = open.reader();
    assert_eq!(r.varint().unwrap(), 127);
    assert_eq!(r.varint().unwrap(), 2); // rows - 1 = 2 (generic_9x3)
    assert!(contains(&open.data, "Shop (Tester)"));

    let content = expect(&mut c, ids.play_cb_container_content).await;
    let mut r = content.reader();
    assert_eq!(crate::gui::read_window_id(&mut r, proto).unwrap(), 127);
    assert_eq!(r.varint().unwrap(), 1);
    assert_eq!(r.varint().unwrap(), 27);

    // 3) Bystander cannot gui_set or gui_close owner's menu
    assert_eq!(
        proxy.call(
            "bystander",
            &serde_json::json!({
                "op": "gui_set",
                "player": "Tester",
                "id": "main",
                "items": [{"slot": 0, "item": "stone"}],
            }),
        ),
        serde_json::json!({"ok": false})
    );

    // 4) Owner gui_set updates in place and bumps state_id
    assert_eq!(
        proxy.call(
            "owner",
            &serde_json::json!({
                "op": "gui_set",
                "player": "Tester",
                "id": "main",
                "items": [{"slot": 0, "item": "stone"}, {"slot": 13, "item": null}],
            }),
        ),
        serde_json::json!({"ok": true})
    );
    let content2 = expect(&mut c, ids.play_cb_container_content).await;
    let mut r = content2.reader();
    assert_eq!(crate::gui::read_window_id(&mut r, proto).unwrap(), 127);
    assert_eq!(r.varint().unwrap(), 2);
    assert_eq!(r.varint().unwrap(), 27);

    // 5) Left click on slot 0 -> NOT forwarded to backend, owner gets gui_click, bystander gets nothing, content resent
    let mut w = Writer::new();
    crate::gui::write_window_id(&mut w, proto, 127);
    w.varint(2)
        .bytes(&0i16.to_be_bytes())
        .bytes(&[0u8])
        .varint(0)
        .varint(0)
        .bytes(&crate::items::encode_empty_carried_hashed(proto));
    c.send(&w.packet(ids.play_sb_container_click))
        .await
        .unwrap();

    let resend = expect(&mut c, ids.play_cb_container_content).await;
    let mut r = resend.reader();
    assert_eq!(crate::gui::read_window_id(&mut r, proto).unwrap(), 127);
    assert_eq!(r.varint().unwrap(), 3);

    proxy.plugins().flush().await;
    let click_raw = proxy.call(
        "owner",
        &serde_json::json!({"op": "data_get", "key": "last_click"}),
    );
    let click_ev: serde_json::Value =
        serde_json::from_str(&click_raw.as_str().unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(click_ev["event"], "gui_click");
    assert_eq!(click_ev["id"], "main");
    assert_eq!(click_ev["slot"], 0);
    assert_eq!(click_ev["click"], "left");
    assert!(click_ev.get("key").is_none());
    assert!(
        proxy
            .call(
                "bystander",
                &serde_json::json!({"op": "data_get", "key": "last_click"}),
            )
            .is_null()
    );
    // No packet was sent to backend for the plain left click.
    assert!(
        tokio::time::timeout(Duration::from_millis(40), ev.recv())
            .await
            .is_err()
    );

    // 6) Shift right click -> owner gets shift_right, content resent, AND backend gets resync click
    let mut w = Writer::new();
    crate::gui::write_window_id(&mut w, proto, 127);
    w.varint(3)
        .bytes(&5i16.to_be_bytes())
        .bytes(&[1u8])
        .varint(1)
        .varint(0)
        .bytes(&crate::items::encode_empty_carried_hashed(proto));
    c.send(&w.packet(ids.play_sb_container_click))
        .await
        .unwrap();

    let resend2 = expect(&mut c, ids.play_cb_container_content).await;
    let mut r = resend2.reader();
    assert_eq!(crate::gui::read_window_id(&mut r, proto).unwrap(), 127);
    assert_eq!(r.varint().unwrap(), 4);

    assert_eq!(
        next_event(&mut ev).await,
        "a:sb_click:win=0:state=-1:slot=-999:btn=0:mode=0"
    );
    proxy.plugins().flush().await;
    let click2_raw = proxy.call(
        "owner",
        &serde_json::json!({"op": "data_get", "key": "last_click"}),
    );
    let click2_ev: serde_json::Value =
        serde_json::from_str(&click2_raw.as_str().unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(click2_ev["slot"], 5);
    assert_eq!(click2_ev["click"], "shift_right");

    // 7) Close by player -> emits gui_close "player" (not forwarded to backend)
    c.send(&crate::gui::encode_sb_container_close(&ids, proto, 127))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    proxy.plugins().flush().await;
    let close_raw = proxy.call(
        "owner",
        &serde_json::json!({"op": "data_get", "key": "last_close"}),
    );
    let close_ev: serde_json::Value =
        serde_json::from_str(&close_raw.as_str().unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(close_ev["event"], "gui_close");
    assert_eq!(close_ev["id"], "main");
    assert_eq!(close_ev["reason"], "player");
    assert!(ev.try_recv().is_err());

    // 8) Reopen menu, then backend sends open_screen -> emits gui_close "replaced"
    proxy.call(
        "owner",
        &serde_json::json!({"op": "data_set", "key": "last_close", "value": null}),
    );
    assert_eq!(
        proxy.call(
            "owner",
            &serde_json::json!({
                "op": "gui_open",
                "player": "Tester",
                "id": "main",
                "title": "&8Again",
                "rows": 2,
                "items": [],
            }),
        ),
        serde_json::json!({"ok": true})
    );
    expect(&mut c, ids.play_cb_open_screen).await;
    expect(&mut c, ids.play_cb_container_content).await;

    let mut w = Writer::new();
    w.string("open_backend_gui");
    c.send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
        .await
        .unwrap();
    assert_eq!(next_event(&mut ev).await, "a:command:open_backend_gui");
    let backend_open = expect(&mut c, ids.play_cb_open_screen).await;
    assert_eq!(backend_open.reader().varint().unwrap(), 5);

    proxy.plugins().flush().await;
    let replaced_raw = proxy.call(
        "owner",
        &serde_json::json!({"op": "data_get", "key": "last_close"}),
    );
    let replaced_ev: serde_json::Value =
        serde_json::from_str(&replaced_raw.as_str().unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(replaced_ev["reason"], "replaced");

    // 9) Opening proxy GUI while backend window 5 is open sends sb_close(5) to backend,
    //    and plugin gui_close sends cb_close(127) to client without gui_close event.
    proxy.call(
        "owner",
        &serde_json::json!({"op": "data_set", "key": "last_close", "value": null}),
    );
    assert_eq!(
        proxy.call(
            "owner",
            &serde_json::json!({
                "op": "gui_open",
                "player": "Tester",
                "id": "main",
                "title": "&8Third",
                "rows": 1,
                "items": [],
            }),
        ),
        serde_json::json!({"ok": true})
    );
    assert_eq!(next_event(&mut ev).await, "a:sb_close:win=5");
    expect(&mut c, ids.play_cb_open_screen).await;
    expect(&mut c, ids.play_cb_container_content).await;

    assert_eq!(
        proxy.call(
            "owner",
            &serde_json::json!({"op": "gui_close", "player": "Tester", "id": "main"}),
        ),
        serde_json::json!({"ok": true})
    );
    let cb_close = expect(&mut c, ids.play_cb_container_close).await;
    assert_eq!(
        crate::gui::read_window_id(&mut cb_close.reader(), proto).unwrap(),
        127
    );
    assert!(
        proxy
            .call(
                "owner",
                &serde_json::json!({"op": "data_get", "key": "last_close"}),
            )
            .is_null()
    );

    // 10) Server switch emits gui_close "switch"
    assert_eq!(
        proxy.call(
            "owner",
            &serde_json::json!({
                "op": "gui_open",
                "player": "Tester",
                "id": "main",
                "title": "&8SwitchMenu",
                "rows": 1,
                "items": [],
            }),
        ),
        serde_json::json!({"ok": true})
    );
    expect(&mut c, ids.play_cb_open_screen).await;
    expect(&mut c, ids.play_cb_container_content).await;

    let mut w = Writer::new();
    w.string("server b");
    c.send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
        .await
        .unwrap();
    expect(&mut c, ids.play_cb_system_chat).await; // "Connecting to b..."
    let switch_raw = wait_for_data(&proxy, "owner", "last_close").await;
    let switch_ev: serde_json::Value =
        serde_json::from_str(&switch_raw.as_str().unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(switch_ev["reason"], "switch");
}

#[tokio::test]
async fn plugins_1_4_gui_closed_on_client_when_switching_servers() {
    use crate::plugins::Host;

    let proto = 774;
    let ids = crate::versions::ids(proto).unwrap();
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend_proto("a", proto, ev_tx.clone()).await;
    let b = fake_backend_proto("b", proto, ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a), ("b", b)]).await;
    let mut plugins = Plugins::none();
    plugins
        .load_bytes(
            "01_owner.wasm",
            &wat_gui_recorder_plugin("owner"),
            proxy.clone(),
        )
        .unwrap();
    proxy.set_plugins(plugins);
    let mut c = join_proto(addr, "Tester", proto).await;

    // A click in a proxy window nobody owns (left over on the client) is closed instead of ignored.
    let mut w = Writer::new();
    crate::gui::write_window_id(&mut w, proto, 127);
    w.varint(0)
        .bytes(&11i16.to_be_bytes())
        .bytes(&[0])
        .varint(0)
        .varint(0)
        .bytes(&[0]);
    c.send(&w.packet(ids.play_sb_container_click))
        .await
        .unwrap();
    let close = expect(&mut c, ids.play_cb_container_close).await;
    assert_eq!(close.reader().varint().unwrap(), 127);

    let ok = proxy.call(
        "owner",
        &serde_json::json!({"op": "gui_open", "player": "Tester", "id": "main",
            "title": "&8Servers", "rows": 3, "items": [{"slot": 11, "item": "compass"}]}),
    );
    assert_eq!(ok, serde_json::json!({"ok": true}));
    expect(&mut c, ids.play_cb_open_screen).await;
    expect(&mut c, ids.play_cb_container_content).await;

    // What a server selector does on a click: switch first, then close its menu.
    proxy.call(
        "owner",
        &serde_json::json!({"op": "send", "player": "Tester", "server": "b"}),
    );
    proxy.call(
        "owner",
        &serde_json::json!({"op": "gui_close", "player": "Tester", "id": "main"}),
    );
    let close = read_until(&mut c, ids.play_cb_container_close).await;
    assert_eq!(close.reader().varint().unwrap(), 127);
}

#[tokio::test]
async fn plugins_1_4_gui_unsupported_protocol_776() {
    use crate::plugins::Host;

    let proto = 776;
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend_proto("a", proto, ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
    let _c = join_proto(addr, "Tester", proto).await;

    let res = proxy.call(
        "owner",
        &serde_json::json!({
            "op": "gui_open",
            "player": "Tester",
            "id": "main",
            "title": "&8Menu",
            "rows": 3,
            "items": [{"slot": 0, "item": "stone"}],
        }),
    );
    assert_eq!(
        res,
        serde_json::json!({"error": "GUI menus are not supported for this client version"})
    );
}

#[tokio::test]
async fn plugins_1_4_gui_764_replace_plugin_and_player_inv_click() {
    use crate::plugins::Host;

    let proto = 764;
    let ids = crate::versions::ids(proto).unwrap();
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend_proto("a", proto, ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let mut plugins = Plugins::none();
    plugins
        .load_bytes(
            "01_alpha.wasm",
            &wat_gui_recorder_plugin("alpha"),
            proxy.clone(),
        )
        .unwrap();
    plugins
        .load_bytes(
            "02_beta.wasm",
            &wat_gui_recorder_plugin("beta"),
            proxy.clone(),
        )
        .unwrap();
    proxy.set_plugins(plugins);

    // Offline player returns ok: false
    assert_eq!(
        proxy.call(
            "alpha",
            &serde_json::json!({
                "op": "gui_open",
                "player": "Nobody",
                "id": "m",
                "title": "t",
                "rows": 1,
                "items": [],
            }),
        ),
        serde_json::json!({"ok": false})
    );

    let mut c = join_proto(addr, "Steve", proto).await;

    // Open menu as alpha on protocol 764 (u8 window id for container_content / click / close)
    assert_eq!(
        proxy.call(
            "alpha",
            &serde_json::json!({
                "op": "gui_open",
                "player": "Steve",
                "id": "m1",
                "title": "&aAlpha",
                "rows": 1,
                "items": [{"slot": 0, "item": "stone"}],
            }),
        ),
        serde_json::json!({"ok": true})
    );
    expect(&mut c, ids.play_cb_open_screen).await;
    expect(&mut c, ids.play_cb_container_content).await;

    // Number key click (mode 2, button 3) -> gui_click with key=3 + resync
    let mut w = Writer::new();
    crate::gui::write_window_id(&mut w, proto, 127);
    w.varint(1)
        .bytes(&0i16.to_be_bytes())
        .bytes(&[3u8])
        .varint(2)
        .varint(0)
        .bytes(&crate::items::encode_empty_carried_hashed(proto));
    c.send(&w.packet(ids.play_sb_container_click))
        .await
        .unwrap();
    expect(&mut c, ids.play_cb_container_content).await;
    assert_eq!(
        next_event(&mut ev).await,
        "a:sb_click:win=0:state=-1:slot=-999:btn=0:mode=0"
    );
    proxy.plugins().flush().await;
    let ck_raw = proxy.call(
        "alpha",
        &serde_json::json!({"op": "data_get", "key": "last_click"}),
    );
    let ck_ev: serde_json::Value =
        serde_json::from_str(&ck_raw.as_str().unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(ck_ev["click"], "number_key");
    assert_eq!(ck_ev["key"], 3);

    // Click on player inventory part (slot 15 >= 1*9, mode 0) -> NO gui_click, content resent, resync sent
    proxy.call(
        "alpha",
        &serde_json::json!({"op": "data_set", "key": "last_click", "value": null}),
    );
    let mut w = Writer::new();
    crate::gui::write_window_id(&mut w, proto, 127);
    w.varint(2)
        .bytes(&15i16.to_be_bytes())
        .bytes(&[0u8])
        .varint(0)
        .varint(0)
        .bytes(&crate::items::encode_empty_carried_hashed(proto));
    c.send(&w.packet(ids.play_sb_container_click))
        .await
        .unwrap();
    expect(&mut c, ids.play_cb_container_content).await;
    assert_eq!(
        next_event(&mut ev).await,
        "a:sb_click:win=0:state=-1:slot=-999:btn=0:mode=0"
    );
    proxy.plugins().flush().await;
    assert!(
        proxy
            .call(
                "alpha",
                &serde_json::json!({"op": "data_get", "key": "last_click"})
            )
            .is_null()
    );

    // Beta opens a menu -> replaces Alpha's menu and emits gui_close "replaced" to Alpha
    assert_eq!(
        proxy.call(
            "beta",
            &serde_json::json!({
                "op": "gui_open",
                "player": "Steve",
                "id": "m2",
                "title": "&bBeta",
                "rows": 1,
                "items": [],
            }),
        ),
        serde_json::json!({"ok": true})
    );
    expect(&mut c, ids.play_cb_open_screen).await;
    expect(&mut c, ids.play_cb_container_content).await;

    let cl_raw = wait_for_data(&proxy, "alpha", "last_close").await;
    let cl_ev: serde_json::Value =
        serde_json::from_str(&cl_raw.as_str().unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(cl_ev["id"], "m1");
    assert_eq!(cl_ev["reason"], "replaced");

    // Close beta's menu, then send stale click on window 127 -> dropped (never forwarded)
    assert_eq!(
        proxy.call(
            "beta",
            &serde_json::json!({"op": "gui_close", "player": "Steve", "id": "m2"}),
        ),
        serde_json::json!({"ok": true})
    );
    expect(&mut c, ids.play_cb_container_close).await;

    let mut w = Writer::new();
    crate::gui::write_window_id(&mut w, proto, 127);
    w.varint(1)
        .bytes(&0i16.to_be_bytes())
        .bytes(&[0u8])
        .varint(0)
        .varint(0)
        .bytes(&crate::items::encode_empty_carried_hashed(proto));
    c.send(&w.packet(ids.play_sb_container_click))
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), ev.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn plugins_1_5_head_player_resolves_online_textures_in_gui() {
    use crate::plugins::Host;

    for proto in [764, 774] {
        let ids = crate::versions::ids(proto).unwrap();
        let (ev_tx, _ev) = mpsc::unbounded_channel();
        let a = fake_backend_proto("a", proto, ev_tx).await;
        let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

        let mut c_alice = join_proto(addr, "Alice", proto).await;
        let _c_bob = join_proto(addr, "Bob", proto).await;

        let bob_uuid = crate::auth::offline_uuid("Bob");
        let bob_tex = "eyJ0ZXh0dXJlcyI6eyJTS0lOIjp7InVybCI6Imh0dHA6Ly9ib2IifX19";
        proxy.set_player_properties(
            bob_uuid,
            vec![crate::auth::Property {
                name: "textures".into(),
                value: bob_tex.into(),
                signature: None,
            }],
        );

        let res = proxy.call(
            "heads",
            &serde_json::json!({
                "op": "gui_open",
                "player": "Alice",
                "id": "heads_menu",
                "title": "&8Heads",
                "rows": 1,
                "items": [
                    {"slot": 0, "head_player": "bob"},
                    {"slot": 1, "head_player": "OfflineCarl"}
                ]
            }),
        );
        assert_eq!(res, serde_json::json!({"ok": true}));

        expect(&mut c_alice, ids.play_cb_open_screen).await;
        let content = expect(&mut c_alice, ids.play_cb_container_content).await;
        assert!(contains(&content.data, "Bob"));
        assert!(contains(&content.data, bob_tex));
        assert!(contains(&content.data, "OfflineCarl"));

        // gui_set with head_player by UUID also resolves textures
        let set_res = proxy.call(
            "heads",
            &serde_json::json!({
                "op": "gui_set",
                "player": "Alice",
                "id": "heads_menu",
                "items": [{"slot": 2, "head_player": bob_uuid.to_string()}]
            }),
        );
        assert_eq!(set_res, serde_json::json!({"ok": true}));
        let content2 = expect(&mut c_alice, ids.play_cb_container_content).await;
        assert!(contains(&content2.data, bob_tex));
    }
}

fn wat_npc_recorder_plugin(name: &str) -> Vec<u8> {
    let manifest =
        format!(r#"{{"abi":1,"name":"{name}","version":"1.6.0","events":["npc_click"]}}"#);
    let pfx = r#"{"op":"data_set","key":"last_click","value":""#;
    let sfx = r#""}"#;
    let src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 4)
            (global $heap (mut i32) (i32.const 8192))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 1024) "{pfx_esc}")
            (data (i32.const 1280) "{sfx_esc}")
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
                (local $out i32)
                (local $i i32)
                (local $ch i32)
                (local.set $out (global.get $heap))
                (global.set $heap (i32.add (local.get $out) (i32.add (local.get $len) (i32.add (i32.const {pfx_len}) (i32.const {sfx_len})))))
                (memory.copy (local.get $out) (i32.const 1024) (i32.const {pfx_len}))
                (local.set $i (i32.const 0))
                (block $done
                    (loop $loop
                        (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
                        (local.set $ch (i32.load8_u (i32.add (local.get $ptr) (local.get $i))))
                        (if (i32.eq (local.get $ch) (i32.const 34))
                            (then (local.set $ch (i32.const 39)))
                        )
                        (i32.store8
                            (i32.add (local.get $out) (i32.add (i32.const {pfx_len}) (local.get $i)))
                            (local.get $ch)
                        )
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (br $loop)
                    )
                )
                (memory.copy
                    (i32.add (local.get $out) (i32.add (i32.const {pfx_len}) (local.get $len)))
                    (i32.const 1280)
                    (i32.const {sfx_len})
                )
                (drop (call $host_call
                    (local.get $out)
                    (i32.add (local.get $len) (i32.add (i32.const {pfx_len}) (i32.const {sfx_len})))
                ))
                (i64.const 0)
            )
        )
        "#,
        m_esc = wat_escape(&manifest),
        m_len = manifest.len(),
        pfx_esc = wat_escape(pfx),
        pfx_len = pfx.len(),
        sfx_esc = wat_escape(sfx),
        sfx_len = sfx.len(),
    );
    wat::parse_str(&src).expect("valid npc recorder wat")
}

fn encode_move_pos_rot(x: f64, y: f64, z: f64, yaw: f32, pitch: f32) -> Vec<u8> {
    let mut w = Writer::new();
    w.bytes(&x.to_be_bytes())
        .bytes(&y.to_be_bytes())
        .bytes(&z.to_be_bytes())
        .bytes(&yaw.to_be_bytes())
        .bytes(&pitch.to_be_bytes())
        .bool(true);
    w.0
}

fn encode_move_pos(x: f64, y: f64, z: f64) -> Vec<u8> {
    let mut w = Writer::new();
    w.bytes(&x.to_be_bytes())
        .bytes(&y.to_be_bytes())
        .bytes(&z.to_be_bytes())
        .bool(true);
    w.0
}

#[tokio::test]
async fn plugins_1_6_npcs_spawn_update_remove_interact_look_position_and_switch() {
    use crate::plugins::Host;

    let proto = 774;
    let ids = crate::versions::ids(proto).unwrap();
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend_proto("a", proto, ev_tx.clone()).await;
    let b = fake_backend_proto("b", proto, ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: true,
            ..Default::default()
        },
        &[("a", a), ("b", b)],
    )
    .await;

    let mut plugins = Plugins::none();
    plugins
        .load_bytes(
            "01_owner.wasm",
            &wat_npc_recorder_plugin("owner"),
            proxy.clone(),
        )
        .unwrap();
    plugins
        .load_bytes(
            "02_bystander.wasm",
            &wat_npc_recorder_plugin("bystander"),
            proxy.clone(),
        )
        .unwrap();
    proxy.set_plugins(plugins);

    // Alice stays on "a"; Bob joins "a" and switches to "b"
    let mut c_alice = join_proto(addr, "Alice", proto).await;
    let mut c_bob = join_proto(addr, "Bob", proto).await;
    proxy.call(
        "owner",
        &serde_json::json!({"op": "send", "player": "Bob", "server": "b"}),
    );
    expect(&mut c_bob, ids.play_cb_system_chat).await; // Connecting to b
    expect(&mut c_bob, ids.play_cb_title_clear).await;
    expect(&mut c_bob, ids.play_cb_system_chat).await; // welcome to b
    expect(&mut c_bob, ids.play_cb_commands).await;
    while ev.try_recv().is_ok() {}

    // 1) npc_create on server "a" spawns 7 packets on Alice and nothing on Bob
    let res = proxy.call(
        "owner",
        &serde_json::json!({
            "op": "npc_create",
            "id": "survival",
            "server": "a",
            "x": 0.5,
            "y": 65.0,
            "z": 3.5,
            "yaw": 180.0,
            "pitch": 0.0,
            "skin": {"value": "dGV4", "signature": "sig1"},
            "hologram": ["&bSurvival", "&7Click to play"],
            "look_at_players": true
        }),
    );
    assert_eq!(res, serde_json::json!({"ok": true}));

    expect(&mut c_alice, ids.play_cb_player_info_update).await;
    let spawn = expect(&mut c_alice, ids.play_cb_spawn_entity).await;
    let npc_entity_id = spawn.reader().varint().unwrap();
    assert!(npc_entity_id >= crate::npc::ENTITY_ID_BASE);
    expect(&mut c_alice, ids.play_cb_entity_metadata).await;
    expect(&mut c_alice, ids.play_cb_head_rotation).await;
    expect(&mut c_alice, ids.play_cb_teams).await;
    let holo_spawn = expect(&mut c_alice, ids.play_cb_spawn_entity).await;
    let holo_entity_id = holo_spawn.reader().varint().unwrap();
    assert_eq!(holo_entity_id, npc_entity_id + 1);
    let holo_meta = expect(&mut c_alice, ids.play_cb_entity_metadata).await;
    assert!(contains(&holo_meta.data, "Survival"));
    assert_no_packet(&mut c_bob).await;

    // npc_list is scoped per plugin
    let list_owner = proxy.call("owner", &serde_json::json!({"op": "npc_list"}));
    assert_eq!(list_owner.as_array().unwrap().len(), 1);
    assert_eq!(list_owner[0]["id"], "survival");
    let list_bystander = proxy.call("bystander", &serde_json::json!({"op": "npc_list"}));
    assert_eq!(list_bystander, serde_json::json!([]));

    // 2) npc_update hologram sends entity_metadata to Alice
    let res = proxy.call(
        "owner",
        &serde_json::json!({
            "op": "npc_update",
            "id": "survival",
            "hologram": ["&aUpdated"]
        }),
    );
    assert_eq!(res, serde_json::json!({"ok": true}));
    let holo_meta2 = expect(&mut c_alice, ids.play_cb_entity_metadata).await;
    assert_eq!(holo_meta2.reader().varint().unwrap(), holo_entity_id);
    assert!(contains(&holo_meta2.data, "Updated"));
    assert_no_packet(&mut c_bob).await;

    // 3) player_position before movement is null; after movement returns pos & triggers look-at
    assert_eq!(
        proxy.call(
            "owner",
            &serde_json::json!({"op": "player_position", "player": "Alice"}),
        ),
        serde_json::Value::Null
    );
    c_alice
        .send(&Packet::new(
            ids.play_sb_move_pos_rot,
            encode_move_pos_rot(0.5, 65.0, 7.5, 90.0, -10.0),
        ))
        .await
        .unwrap();
    assert_eq!(next_event(&mut ev).await, "a:sb_move:0.5,65,7.5");
    let ppos = proxy.call(
        "owner",
        &serde_json::json!({"op": "player_position", "player": "Alice"}),
    );
    assert_eq!(ppos["server"], "a");
    assert_eq!(ppos["x"], 0.5);
    assert_eq!(ppos["y"], 65.0);
    assert_eq!(ppos["z"], 7.5);
    assert_eq!(ppos["yaw"], 90.0);
    assert_eq!(ppos["pitch"], -10.0);

    // Within 8 blocks -> look packets sent (toward +Z, yaw ~ 0)
    let look1 = expect(&mut c_alice, ids.play_cb_entity_rotation).await;
    assert_eq!(look1.reader().varint().unwrap(), npc_entity_id);
    let head1 = expect(&mut c_alice, ids.play_cb_head_rotation).await;
    assert_eq!(head1.reader().varint().unwrap(), npc_entity_id);

    // Tiny movement with unchanged byte angle -> no look packets sent
    c_alice
        .send(&Packet::new(
            ids.play_sb_move_pos,
            encode_move_pos(0.501, 65.0, 7.5),
        ))
        .await
        .unwrap();
    assert_eq!(next_event(&mut ev).await, "a:sb_move:0.501,65,7.5");
    assert_no_packet(&mut c_alice).await;

    // Moving outside 8 blocks -> returns to default yaw/pitch (180.0 / 0.0) once
    c_alice
        .send(&Packet::new(
            ids.play_sb_move_pos,
            encode_move_pos(20.0, 65.0, 20.0),
        ))
        .await
        .unwrap();
    assert_eq!(next_event(&mut ev).await, "a:sb_move:20,65,20");
    let look_reset = expect(&mut c_alice, ids.play_cb_entity_rotation).await;
    let mut r = look_reset.reader();
    assert_eq!(r.varint().unwrap(), npc_entity_id);
    assert_eq!(r.bytes(1).unwrap()[0] as i8, crate::npc::angle_byte(180.0));
    expect(&mut c_alice, ids.play_cb_head_rotation).await;
    c_alice
        .send(&Packet::new(
            ids.play_sb_move_pos,
            encode_move_pos(25.0, 65.0, 25.0),
        ))
        .await
        .unwrap();
    assert_eq!(next_event(&mut ev).await, "a:sb_move:25,65,25");
    assert_no_packet(&mut c_alice).await;

    // 4) Interact (right) & attack (left) on NPC id: not forwarded, owner-only, debounced
    let mut w = Writer::new();
    w.varint(npc_entity_id).varint(0).varint(0).bool(false);
    c_alice.send(&w.packet(ids.play_sb_interact)).await.unwrap();
    // Second right click within 100 ms (with sneaking=true) is debounced and still dropped
    let mut w = Writer::new();
    w.varint(npc_entity_id).varint(0).varint(0).bool(true);
    c_alice.send(&w.packet(ids.play_sb_interact)).await.unwrap();

    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(ev.try_recv().is_err());
    let ck1_raw = proxy.call(
        "owner",
        &serde_json::json!({"op": "data_get", "key": "last_click"}),
    );
    let ck1: serde_json::Value =
        serde_json::from_str(&ck1_raw.as_str().unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(ck1["event"], "npc_click");
    assert_eq!(ck1["id"], "survival");
    assert_eq!(ck1["click"], "right");
    assert_eq!(ck1["sneaking"], false);
    assert_eq!(ck1["player"]["name"], "Alice");
    assert!(
        proxy
            .call(
                "bystander",
                &serde_json::json!({"op": "data_get", "key": "last_click"}),
            )
            .is_null()
    );

    // After 100 ms debounce window, right click on hologram entity id also fires npc_click
    tokio::time::sleep(Duration::from_millis(120)).await;
    let mut w = Writer::new();
    w.varint(holo_entity_id).varint(0).varint(0).bool(true);
    c_alice.send(&w.packet(ids.play_sb_interact)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(ev.try_recv().is_err());
    let ck2_raw = proxy.call(
        "owner",
        &serde_json::json!({"op": "data_get", "key": "last_click"}),
    );
    let ck2: serde_json::Value =
        serde_json::from_str(&ck2_raw.as_str().unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(ck2["click"], "right");
    assert_eq!(ck2["sneaking"], true);

    // Offhand interact (hand=1) and interact_at (type=2) on NPC are dropped and ignored
    let mut w = Writer::new();
    w.varint(npc_entity_id).varint(0).varint(1).bool(false);
    c_alice.send(&w.packet(ids.play_sb_interact)).await.unwrap();
    let mut w = Writer::new();
    w.varint(npc_entity_id)
        .varint(2)
        .bytes(&0.0_f32.to_be_bytes())
        .bytes(&0.0_f32.to_be_bytes())
        .bytes(&0.0_f32.to_be_bytes())
        .varint(0)
        .bool(false);
    c_alice.send(&w.packet(ids.play_sb_interact)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(ev.try_recv().is_err());

    // Attack (type 1) -> left click, not forwarded
    let mut w = Writer::new();
    w.varint(npc_entity_id).varint(1).bool(true);
    c_alice.send(&w.packet(ids.play_sb_interact)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(ev.try_recv().is_err());
    let ck3_raw = proxy.call(
        "owner",
        &serde_json::json!({"op": "data_get", "key": "last_click"}),
    );
    let ck3: serde_json::Value =
        serde_json::from_str(&ck3_raw.as_str().unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(ck3["click"], "left");
    assert_eq!(ck3["sneaking"], true);

    // Interact on a backend entity id IS forwarded to backend
    let mut w = Writer::new();
    w.varint(42).varint(0).varint(0).bool(false);
    c_alice.send(&w.packet(ids.play_sb_interact)).await.unwrap();
    assert_eq!(next_event(&mut ev).await, "a:sb_interact:42");

    // 5) Switch Alice to "b" -> "a" NPC despawned, "b" NPC spawned after switch
    proxy.call(
        "owner",
        &serde_json::json!({
            "op": "npc_create",
            "id": "lobby_b",
            "server": "b",
            "x": 1.0,
            "y": 64.0,
            "z": 1.0,
            "hologram": []
        }),
    );
    // Bob receives lobby_b immediately
    expect(&mut c_bob, ids.play_cb_player_info_update).await;
    let b_spawn = expect(&mut c_bob, ids.play_cb_spawn_entity).await;
    let b_entity_id = b_spawn.reader().varint().unwrap();
    expect(&mut c_bob, ids.play_cb_entity_metadata).await;
    expect(&mut c_bob, ids.play_cb_head_rotation).await;
    expect(&mut c_bob, ids.play_cb_teams).await;

    let mut w = Writer::new();
    w.string("server b");
    c_alice
        .send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
        .await
        .unwrap();
    expect(&mut c_alice, ids.play_cb_system_chat).await; // Connecting to b
    expect(&mut c_alice, ids.play_cb_title_clear).await;
    expect(&mut c_alice, ids.play_cb_system_chat).await; // welcome to b
    // After switch completes, Alice despawns "a"'s NPC and spawns "b"'s NPC
    expect(&mut c_alice, ids.play_cb_remove_entities).await;
    expect(&mut c_alice, ids.play_cb_player_info_remove).await;
    expect(&mut c_alice, ids.play_cb_teams).await;
    expect(&mut c_alice, ids.play_cb_player_info_update).await;
    let alice_b_spawn = expect(&mut c_alice, ids.play_cb_spawn_entity).await;
    assert_eq!(alice_b_spawn.reader().varint().unwrap(), b_entity_id);
    expect(&mut c_alice, ids.play_cb_entity_metadata).await;
    expect(&mut c_alice, ids.play_cb_head_rotation).await;
    expect(&mut c_alice, ids.play_cb_teams).await;
    expect(&mut c_alice, ids.play_cb_commands).await;

    // 6) npc_remove sends remove_entities, player_info_remove, teams remove
    assert_eq!(
        proxy.call(
            "owner",
            &serde_json::json!({"op": "npc_remove", "id": "lobby_b"}),
        ),
        serde_json::json!({"ok": true})
    );
    assert_eq!(
        proxy.call(
            "owner",
            &serde_json::json!({"op": "npc_remove", "id": "lobby_b"}),
        ),
        serde_json::json!({"ok": false})
    );
    let rem = expect(&mut c_alice, ids.play_cb_remove_entities).await;
    let mut r = rem.reader();
    assert_eq!(r.varint().unwrap(), 2);
    assert_eq!(r.varint().unwrap(), b_entity_id);
    expect(&mut c_alice, ids.play_cb_player_info_remove).await;
    expect(&mut c_alice, ids.play_cb_teams).await;
}

#[tokio::test]
async fn plugins_1_6_npcs_775_attack_776_unsupported_and_world_respawn() {
    use crate::plugins::Host;

    // 1) 775 attack packet (0x01) -> left click, not forwarded
    {
        let proto = 775;
        let ids = crate::versions::ids(proto).unwrap();
        let (ev_tx, mut ev) = mpsc::unbounded_channel();
        let a = fake_backend_proto("a", proto, ev_tx).await;
        let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

        let mut plugins = Plugins::none();
        plugins
            .load_bytes(
                "01_owner.wasm",
                &wat_npc_recorder_plugin("owner"),
                proxy.clone(),
            )
            .unwrap();
        proxy.set_plugins(plugins);

        let mut c = join_proto(addr, "Alice", proto).await;
        proxy.call(
            "owner",
            &serde_json::json!({"op": "npc_create", "id": "n775", "server": "a", "x": 0.0, "y": 64.0, "z": 0.0}),
        );
        expect(&mut c, ids.play_cb_player_info_update).await;
        let spawn = expect(&mut c, ids.play_cb_spawn_entity).await;
        let eid = spawn.reader().varint().unwrap();
        expect(&mut c, ids.play_cb_entity_metadata).await;
        expect(&mut c, ids.play_cb_head_rotation).await;
        expect(&mut c, ids.play_cb_teams).await;

        let mut w = Writer::new();
        w.varint(eid);
        c.send(&w.packet(ids.play_sb_attack.unwrap()))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(ev.try_recv().is_err());

        proxy.plugins().flush().await;
        let ck_raw = proxy.call(
            "owner",
            &serde_json::json!({"op": "data_get", "key": "last_click"}),
        );
        let ck: serde_json::Value =
            serde_json::from_str(&ck_raw.as_str().unwrap().replace('\'', "\"")).unwrap();
        assert_eq!(ck["click"], "left");
        assert_eq!(ck["id"], "n775");
    }

    // 2) 776 client gets nothing and no errors
    {
        let proto = 776;
        let ids = crate::versions::ids(proto).unwrap();
        let (ev_tx, mut ev) = mpsc::unbounded_channel();
        let a = fake_backend_proto("a", proto, ev_tx).await;
        let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
        let mut c = join_proto(addr, "Client262", proto).await;

        let res = proxy.call(
            "p776",
            &serde_json::json!({
                "op": "npc_create",
                "id": "n776",
                "server": "a",
                "x": 0.0,
                "y": 64.0,
                "z": 0.0,
                "hologram": ["&aHello"]
            }),
        );
        assert_eq!(res, serde_json::json!({"ok": true}));
        assert_no_packet(&mut c).await;

        // Movement and interact on 776 pass through without errors
        c.send(&Packet::new(
            ids.play_sb_move_pos,
            encode_move_pos(1.0, 64.0, 1.0),
        ))
        .await
        .unwrap();
        assert_eq!(next_event(&mut ev).await, "a:sb_move:1,64,1");
        assert_no_packet(&mut c).await;
    }

    // 3) World filtering, cb_login / cb_respawn respawn, online skin_player, and 256 limit
    {
        let proto = 774;
        let ids = crate::versions::ids(proto).unwrap();
        let (ev_tx, mut ev) = mpsc::unbounded_channel();
        let a = fake_backend_proto("a", proto, ev_tx).await;
        let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

        let mut c = join_proto(addr, "Alice", proto).await;
        let alice_uuid = crate::auth::offline_uuid("Alice");
        proxy.set_player_properties(
            alice_uuid,
            vec![crate::auth::Property {
                name: "textures".into(),
                value: "signed_tex_val".into(),
                signature: Some("signed_tex_sig".into()),
            }],
        );

        // World-scoped NPC ("minecraft:overworld") + global-world NPC (None) with skin_player="Alice"
        assert_eq!(
            proxy.call(
                "wplug",
                &serde_json::json!({
                    "op": "npc_create",
                    "id": "ow_only",
                    "server": "a",
                    "world": "minecraft:overworld",
                    "x": 1.0,
                    "y": 64.0,
                    "z": 1.0,
                    "skin_player": "Alice"
                }),
            ),
            serde_json::json!({"ok": true})
        );
        // Not visible yet because backend hasn't sent cb_login (dimension unknown)
        assert_no_packet(&mut c).await;

        assert_eq!(
            proxy.call(
                "wplug",
                &serde_json::json!({
                    "op": "npc_create",
                    "id": "any_world",
                    "server": "a",
                    "x": 2.0,
                    "y": 64.0,
                    "z": 2.0,
                    "skin_player": "Alice"
                }),
            ),
            serde_json::json!({"ok": true})
        );
        let pi = expect(&mut c, ids.play_cb_player_info_update).await;
        assert!(contains(&pi.data, "signed_tex_val"));
        assert!(contains(&pi.data, "signed_tex_sig"));
        expect(&mut c, ids.play_cb_spawn_entity).await;
        expect(&mut c, ids.play_cb_entity_metadata).await;
        expect(&mut c, ids.play_cb_head_rotation).await;
        expect(&mut c, ids.play_cb_teams).await;

        // Trigger cb_login (minecraft:overworld) -> BOTH NPCs spawn after Login
        let mut w = Writer::new();
        w.string("send_login_overworld");
        c.send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
            .await
            .unwrap();
        assert_eq!(next_event(&mut ev).await, "a:command:send_login_overworld");
        let login_id = crate::packets::play_packets(proto)
            .unwrap()
            .cb_login
            .unwrap();
        expect(&mut c, login_id).await;
        // Both any_world and ow_only spawn (sorted by id: any_world then ow_only)
        for _ in 0..2 {
            expect(&mut c, ids.play_cb_player_info_update).await;
            expect(&mut c, ids.play_cb_spawn_entity).await;
            expect(&mut c, ids.play_cb_entity_metadata).await;
            expect(&mut c, ids.play_cb_head_rotation).await;
            expect(&mut c, ids.play_cb_teams).await;
        }

        // Movement reports world = "minecraft:overworld"
        c.send(&Packet::new(
            ids.play_sb_move_pos,
            encode_move_pos(100.0, 64.0, 100.0),
        ))
        .await
        .unwrap();
        assert_eq!(next_event(&mut ev).await, "a:sb_move:100,64,100");
        let ppos = proxy.call(
            "wplug",
            &serde_json::json!({"op": "player_position", "player": "Alice"}),
        );
        assert_eq!(ppos["world"], "minecraft:overworld");

        // Trigger cb_respawn (minecraft:the_nether) -> only any_world re-spawns
        let mut w = Writer::new();
        w.string("send_respawn_nether");
        c.send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
            .await
            .unwrap();
        assert_eq!(next_event(&mut ev).await, "a:command:send_respawn_nether");
        let respawn_id = crate::packets::play_packets(proto)
            .unwrap()
            .cb_respawn
            .unwrap();
        expect(&mut c, respawn_id).await;
        expect(&mut c, ids.play_cb_player_info_update).await;
        expect(&mut c, ids.play_cb_spawn_entity).await;
        expect(&mut c, ids.play_cb_entity_metadata).await;
        expect(&mut c, ids.play_cb_head_rotation).await;
        expect(&mut c, ids.play_cb_teams).await;
        assert_no_packet(&mut c).await;

        // Limit: 256 NPCs per plugin
        for i in 0..256 {
            let r = proxy.call(
                "limitplug",
                &serde_json::json!({
                    "op": "npc_create",
                    "id": format!("npc_{i}"),
                    "server": "unused",
                    "x": 0.0,
                    "y": 0.0,
                    "z": 0.0
                }),
            );
            assert_eq!(r, serde_json::json!({"ok": true}));
        }
        let over = proxy.call(
            "limitplug",
            &serde_json::json!({
                "op": "npc_create",
                "id": "npc_256",
                "server": "unused",
                "x": 0.0,
                "y": 0.0,
                "z": 0.0
            }),
        );
        assert!(over.get("error").is_some());
        // Replacing an existing id still succeeds at 256
        assert_eq!(
            proxy.call(
                "limitplug",
                &serde_json::json!({
                    "op": "npc_create",
                    "id": "npc_0",
                    "server": "unused",
                    "x": 1.0,
                    "y": 0.0,
                    "z": 0.0
                }),
            ),
            serde_json::json!({"ok": true})
        );
    }

    // 4) Reconfiguration switch (seamless: false) re-spawns destination server NPCs
    {
        let proto = 774;
        let ids = crate::versions::ids(proto).unwrap();
        let (ev_tx, _ev) = mpsc::unbounded_channel();
        let a = fake_backend_proto("a", proto, ev_tx.clone()).await;
        let b = fake_backend_proto("b", proto, ev_tx).await;
        let (addr, proxy, _dir) =
            start_proxy_with(ProxyOpts::default(), &[("a", a), ("b", b)]).await;

        proxy.call(
            "swplug",
            &serde_json::json!({"op": "npc_create", "id": "npc_a", "server": "a", "x": 0.0, "y": 64.0, "z": 0.0}),
        );
        proxy.call(
            "swplug",
            &serde_json::json!({"op": "npc_create", "id": "npc_b", "server": "b", "x": 5.0, "y": 64.0, "z": 5.0}),
        );

        let stream = TcpStream::connect(addr).await.unwrap();
        let mut c = Conn::new(stream);
        let mut w = Writer::new();
        w.varint(proto).string("localhost").u16(25565).varint(2);
        c.send(&w.packet(0x00)).await.unwrap();
        let mut w = Writer::new();
        w.string("Alice").uuid(&uuid::Uuid::nil());
        c.send(&w.packet(0x00)).await.unwrap();
        expect(&mut c, 0x03).await;
        c.set_compression(64);
        expect(&mut c, 0x02).await;
        c.send(&Packet::new(0x03, vec![])).await.unwrap();
        c.send(&Packet::new(ids.cfg_sb_client_info, vec![1, 2, 3]))
            .await
            .unwrap();
        expect(&mut c, ids.cfg_cb_plugin).await;
        expect(&mut c, ids.cfg_cb_registry).await;
        expect(&mut c, ids.cfg_cb_finish).await;
        c.send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
            .await
            .unwrap();
        expect(&mut c, ids.play_cb_system_chat).await; // welcome to a
        // Initial join on "a" spawns npc_a right after the first play packet
        expect(&mut c, ids.play_cb_player_info_update).await;
        expect(&mut c, ids.play_cb_spawn_entity).await;
        expect(&mut c, ids.play_cb_entity_metadata).await;
        expect(&mut c, ids.play_cb_head_rotation).await;
        expect(&mut c, ids.play_cb_teams).await;
        expect(&mut c, ids.play_cb_commands).await;

        // Reconfigure switch to "b"
        let mut w = Writer::new();
        w.string("server b");
        c.send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
            .await
            .unwrap();
        expect(&mut c, ids.play_cb_system_chat).await; // Connecting to b
        expect(&mut c, ids.play_cb_title_clear).await;
        expect(&mut c, ids.play_cb_start_config).await;
        c.send(&Packet::new(ids.play_sb_config_ack, vec![]))
            .await
            .unwrap();
        expect(&mut c, ids.cfg_cb_plugin).await;
        expect(&mut c, ids.cfg_cb_registry).await;
        expect(&mut c, ids.cfg_cb_finish).await;
        c.send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
            .await
            .unwrap();
        expect(&mut c, ids.play_cb_system_chat).await; // welcome to b
        // Re-sends npc_b after reconfiguration switch finishes
        expect(&mut c, ids.play_cb_player_info_update).await;
        expect(&mut c, ids.play_cb_spawn_entity).await;
        expect(&mut c, ids.play_cb_entity_metadata).await;
        expect(&mut c, ids.play_cb_head_rotation).await;
        expect(&mut c, ids.play_cb_teams).await;
        expect(&mut c, ids.play_cb_commands).await;
    }
}
