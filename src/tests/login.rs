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
async fn full_session() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx.clone()).await;
    let b = fake_backend("b", ev_tx.clone()).await;

    let cfg = Config {
        bind: String::new(),
        motd: "&aHello".into(),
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
        try_servers: vec!["a".into(), "b".into()],
        servers: BTreeMap::from([("a".into(), a), ("b".into(), b)]),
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
    let perms_dir = tempfile::tempdir().unwrap();
    let perms = test_perms(perms_dir.path()).await;
    let proxy = Arc::new(Proxy::new(cfg, None, perms).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (s, addr) = listener.accept().await.unwrap();
            let p = proxy.clone();
            tokio::spawn(async move {
                if let Err(e) = session::handle(p, s, addr).await {
                    eprintln!("session error: {e:#}");
                }
            });
        }
    });

    // --- status ping
    let mut c = Conn::new(TcpStream::connect(proxy_addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(1);
    c.send(&w.packet(0x00)).await.unwrap();
    c.send(&Packet::new(0x00, vec![])).await.unwrap();
    let status = expect(&mut c, 0x00).await;
    let json: serde_json::Value =
        serde_json::from_str(&status.reader().string(32767).unwrap()).unwrap();
    assert_eq!(json["version"]["protocol"], PROTO);
    assert_eq!(json["description"]["text"], "§aHello");
    c.send(&Packet::new(0x01, 42i64.to_be_bytes().to_vec()))
        .await
        .unwrap();
    assert_eq!(expect(&mut c, 0x01).await.data, 42i64.to_be_bytes());

    // --- login
    let mut c = Conn::new(TcpStream::connect(proxy_addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("Tester").uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    let comp = expect(&mut c, 0x03).await;
    assert_eq!(comp.reader().varint().unwrap(), 64);
    c.set_compression(64);
    let success = expect(&mut c, 0x02).await;
    assert_eq!(
        &success.data[..16],
        crate::auth::offline_uuid("Tester").as_bytes()
    );
    c.send(&Packet::new(0x03, vec![])).await.unwrap(); // login acknowledged
    let settings = vec![9u8; 100]; // bigger than the threshold: travels compressed
    c.send(&Packet::new(0x00, settings.clone())).await.unwrap(); // client information

    assert_eq!(next_event(&mut ev).await, "a:forwarded:Tester@127.0.0.1");
    assert_eq!(client_configure(&mut c).await, "a");
    assert_eq!(
        next_event(&mut ev).await,
        format!("a:client_info:{settings:?}")
    );

    // --- /server lists servers
    command(&mut c, "server").await;
    let list = expect(&mut c, 0x6C).await;
    assert!(contains(&list.data, "Servers") && contains(&list.data, "you are here"));
    assert!(contains(&list.data, "run_command") && contains(&list.data, "/server b"));

    // --- tab completion for /server
    let mut w = Writer::new();
    w.varint(42).string("/server ");
    c.send(&w.packet(0x0B)).await.unwrap();
    let sugg = expect(&mut c, 0x10).await;
    let mut r = sugg.reader();
    assert_eq!(r.varint().unwrap(), 42); // transaction id
    assert_eq!(r.varint().unwrap(), 8); // start
    assert_eq!(r.varint().unwrap(), 0); // length
    assert_eq!(r.varint().unwrap(), 2); // a, b
    assert!(contains(&sugg.data, "You are here"));
    let mut w = Writer::new();
    w.varint(43).string("/server B");
    c.send(&w.packet(0x0B)).await.unwrap();
    let sugg = expect(&mut c, 0x10).await;
    let mut r = sugg.reader();
    r.varint().unwrap();
    r.varint().unwrap();
    assert_eq!(r.varint().unwrap(), 1);
    assert_eq!(r.varint().unwrap(), 1);
    assert_eq!(r.string(16).unwrap(), "b");

    // --- /server b switches through the configuration phase
    command(&mut c, "server b").await;
    let msg = expect(&mut c, 0x6C).await;
    assert!(contains(&msg.data, "Connecting to ") && contains(&msg.data, "..."));
    expect(&mut c, 0x0F).await; // title clear (leftover cleanup)
    expect(&mut c, 0x69).await; // start configuration
    c.send(&Packet::new(0x0C, vec![])).await.unwrap(); // configuration acknowledged
    assert_eq!(client_configure(&mut c).await, "b");
    let mut got = vec![
        next_event(&mut ev).await,
        next_event(&mut ev).await,
        next_event(&mut ev).await,
    ];
    got.sort();
    let mut want = vec![
        "a:closed".to_string(),
        "b:forwarded:Tester@127.0.0.1".to_string(),
        format!("b:client_info:{settings:?}"), // replayed by the proxy
    ];
    want.sort();
    assert_eq!(got, want);

    // --- non-proxy commands reach the backend; a kick falls back to the other server
    command(&mut c, "kickme").await;
    assert_eq!(next_event(&mut ev).await, "b:command:kickme");
    let kicked = expect(&mut c, 0x6C).await;
    assert!(contains(&kicked.data, "Kicked from ") && contains(&kicked.data, "bye from server"));
    assert!(contains(&kicked.data, "You were moved to "));
    expect(&mut c, 0x0F).await;
    expect(&mut c, 0x69).await;
    c.send(&Packet::new(0x0C, vec![])).await.unwrap();
    assert_eq!(client_configure(&mut c).await, "a");
}

#[tokio::test]
async fn forced_host_routes_to_its_server() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let b = fake_backend("b", tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            forced_hosts: BTreeMap::from([("b.example.com".into(), vec!["b".into()])]),
            ..Default::default()
        },
        &[("a", a), ("b", b)],
    )
    .await;

    let (c1, server1) = join_with(addr, "B.Example.com.", None).await;
    assert_eq!(server1, "b");
    assert_eq!(next_event(&mut ev).await, "b:forwarded:Tester@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "b:client_info:[1, 2, 3]");
    drop(c1);
    assert_eq!(next_event(&mut ev).await, "b:closed");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while proxy.online() > 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "player did not go offline"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let (_c2, server2) = join_with(addr, "localhost", None).await;
    assert_eq!(server2, "a");
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Tester@127.0.0.1");
}

#[tokio::test]
async fn wildcard_forced_hosts_route_clients() {
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let b = fake_backend("b", tx.clone()).await;
    let c = fake_backend("c", tx).await;
    let (addr, _proxy, _dir) = start_proxy_with(
        ProxyOpts {
            forced_hosts: BTreeMap::from([
                ("*.Example.com".into(), vec!["b".into()]),
                ("vip.example.com".into(), vec!["c".into()]),
            ]),
            ..Default::default()
        },
        &[("a", a), ("b", b), ("c", c)],
    )
    .await;

    let (_c1, srv1) = join_as(addr, "SubUser", "play.example.com", None).await;
    assert_eq!(srv1, "b");

    let (_c2, srv2) = join_as(addr, "VipUser", "VIP.Example.COM.", None).await;
    assert_eq!(srv2, "c");

    let (_c3, srv3) = join_as(addr, "ApexUser", "example.com", None).await;
    assert_eq!(srv3, "a");
}

#[tokio::test]
async fn proxy_protocol_sets_player_ip() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let (addr, _proxy, _dir) = start_proxy_with(
        ProxyOpts {
            proxy_protocol: true,
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;

    let (c, server) = join_with(
        addr,
        "localhost",
        Some(b"PROXY TCP4 203.0.113.7 127.0.0.1 51234 25565\r\n"),
    )
    .await;
    assert_eq!(server, "a");
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Tester@203.0.113.7");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");
    drop(c);
    assert_eq!(next_event(&mut ev).await, "a:closed");

    let mut raw = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    let _ = raw.send(&w.packet(0x00)).await;
    let res = tokio::time::timeout(Duration::from_secs(6), raw.read())
        .await
        .expect("proxy did not close unheadered connection within 6s");
    assert!(res.is_err());
    tokio::task::yield_now().await;
    assert!(ev.try_recv().is_err());
}

#[tokio::test]
async fn proxy_protocol_trusted_selectively_parses_headers() {
    // Case 1: proxy_protocol enabled, only 10.0.0.0/8 trusted => 127.0.0.1 connects as raw TCP.
    let (tx1, mut ev1) = mpsc::unbounded_channel();
    let a1 = fake_backend("a", tx1).await;
    let (addr1, _proxy1, _dir1) = start_proxy_with(
        ProxyOpts {
            proxy_protocol: true,
            proxy_protocol_trusted: vec!["10.0.0.0/8".into()],
            ..Default::default()
        },
        &[("a", a1)],
    )
    .await;

    let (c1, srv1) = join_with(addr1, "localhost", None).await;
    assert_eq!(srv1, "a");
    assert_eq!(next_event(&mut ev1).await, "a:forwarded:Tester@127.0.0.1");
    drop(c1);

    // Case 2: proxy_protocol enabled, 127.0.0.0/8 trusted => 127.0.0.1 MUST send PROXY header.
    let (tx2, mut ev2) = mpsc::unbounded_channel();
    let a2 = fake_backend("a", tx2).await;
    let (addr2, _proxy2, _dir2) = start_proxy_with(
        ProxyOpts {
            proxy_protocol: true,
            proxy_protocol_trusted: vec!["127.0.0.0/8".into()],
            ..Default::default()
        },
        &[("a", a2)],
    )
    .await;

    let (c2, srv2) = join_with(
        addr2,
        "localhost",
        Some(b"PROXY TCP4 203.0.113.42 127.0.0.1 44444 25565\r\n"),
    )
    .await;
    assert_eq!(srv2, "a");
    assert_eq!(
        next_event(&mut ev2).await,
        "a:forwarded:Tester@203.0.113.42"
    );
    assert_eq!(next_event(&mut ev2).await, "a:client_info:[1, 2, 3]");
    drop(c2);
    assert_eq!(next_event(&mut ev2).await, "a:closed");

    // Plain TCP from a trusted IP without PROXY header is rejected.
    let mut raw = Conn::new(TcpStream::connect(addr2).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    let _ = raw.send(&w.packet(0x00)).await;
    let res = tokio::time::timeout(Duration::from_secs(6), raw.read())
        .await
        .expect("proxy did not close unheadered connection from trusted IP");
    assert!(res.is_err());
}

#[tokio::test]
async fn limits_drop_rapid_connections_reject_login_and_allow_exempt() {
    use crate::limits::LimitsConfig;
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx).await;

    // 1. Tight connection rate limit: burst = 2 (rate * 2), 3rd rapid connection is dropped silently.
    let (addr, _proxy, _dir) = start_proxy_with(
        ProxyOpts {
            limits: Some(LimitsConfig {
                connections_per_ip_per_sec: 1,
                logins_per_ip_per_min: 0,
                logins_per_sec: 0,
                max_connections_per_ip: 10,
                login_timeout_secs: 5,
                exempt: vec![],
                ..Default::default()
            }),
            ..Default::default()
        },
        &[("a", a.clone())],
    )
    .await;

    let _s1 = TcpStream::connect(addr).await.unwrap();
    let _s2 = TcpStream::connect(addr).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let mut dropped = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(1);
    let _ = dropped.send(&w.packet(0x00)).await;
    let res = tokio::time::timeout(Duration::from_secs(2), dropped.read())
        .await
        .expect("dropped connection must close promptly");
    assert!(res.is_err());

    // 2. Login rate limit: 2nd login gets Login Disconnect with the rate-limit message.
    let (addr2, proxy2, _dir2) = start_proxy_with(
        ProxyOpts {
            limits: Some(LimitsConfig {
                connections_per_ip_per_sec: 0,
                logins_per_ip_per_min: 1,
                logins_per_sec: 50,
                max_connections_per_ip: 0,
                login_timeout_secs: 5,
                exempt: vec![],
                ..Default::default()
            }),
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;

    let _c1 = join(addr2).await;

    let mut c2 = Conn::new(TcpStream::connect(addr2).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c2.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("Bob").uuid(&uuid::Uuid::nil());
    c2.send(&w.packet(0x00)).await.unwrap();
    let disc = expect(&mut c2, 0x00).await;
    assert!(contains(&disc.data, "You are connecting too fast."));

    // 3. Exempt CIDR bypasses all checks even with limit = 1.
    proxy2.limiter.set_config(&LimitsConfig {
        connections_per_ip_per_sec: 1,
        logins_per_ip_per_min: 1,
        logins_per_sec: 1,
        max_connections_per_ip: 1,
        login_timeout_secs: 5,
        exempt: vec!["127.0.0.0/8".into()],
        ..Default::default()
    });
    let (_c2_ok, srv2) = join_as(addr2, "Bob", "localhost", None).await;
    let (_c3_ok, srv3) = join_as(addr2, "Charlie", "localhost", None).await;
    assert_eq!(srv2, "a");
    assert_eq!(srv3, "a");
}

#[tokio::test]
async fn max_players_enforced_and_bypassed_by_permission() {
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            max_players: Some(1),
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;

    let (_c1, srv1) = join_as(addr, "Alice", "localhost", None).await;
    assert_eq!(srv1, "a");
    assert_eq!(proxy.online(), 1);

    // Second player is rejected while server is full.
    let reason = attempt_login_disconnect(addr, "Bob").await;
    assert!(
        reason.contains("Server is full"),
        "unexpected disconnect reason: {reason}"
    );
    assert_eq!(proxy.online(), 1);

    // Grant `sweep.bypass.max_players` to Bob; Bob should now be allowed in.
    let bob_uuid = crate::auth::offline_uuid("Bob");
    proxy.perms.load_user(bob_uuid, "Bob").await.unwrap();
    proxy.perms.unload_user(bob_uuid);
    let out = crate::admin::perm_command(
        &proxy.perms,
        &[
            "user",
            "Bob",
            "permission",
            "set",
            "sweep.bypass.max_players",
        ],
    )
    .await;
    assert_eq!(out, vec!["Set sweep.bypass.max_players = true for bob."]);

    let (_c2, srv2) = join_as(addr, "Bob", "localhost", None).await;
    assert_eq!(srv2, "a");
    assert_eq!(proxy.online(), 2);

    // `max_players = 0` disables enforcement (unlimited).
    let (tx0, _ev0) = mpsc::unbounded_channel();
    let a0 = fake_backend("a", tx0).await;
    let (addr0, proxy0, _dir0) = start_proxy_with(
        ProxyOpts {
            max_players: Some(0),
            ..Default::default()
        },
        &[("a", a0)],
    )
    .await;
    let (_u1, _) = join_as(addr0, "Unlimited1", "localhost", None).await;
    let (_u2, _) = join_as(addr0, "Unlimited2", "localhost", None).await;
    assert_eq!(proxy0.online(), 2);
}

#[tokio::test]
async fn kick_existing_player_enabled_and_disabled() {
    // Default (`kick_existing_player = false`): duplicate login is rejected.
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let (_c1, _) = join_as(addr, "Alice", "localhost", None).await;
    let reason = attempt_login_disconnect(addr, "Alice").await;
    assert!(
        reason.contains("already connected"),
        "unexpected disconnect reason: {reason}"
    );
    assert_eq!(proxy.online(), 1);

    // Enabled (`kick_existing_player = true`), also with `max_players = 1` so replacing self
    // succeeds even at capacity.
    let (tx2, _ev2) = mpsc::unbounded_channel();
    let a2 = fake_backend("a", tx2).await;
    let (addr2, proxy2, _dir2) = start_proxy_with(
        ProxyOpts {
            max_players: Some(1),
            kick_existing_player: true,
            ..Default::default()
        },
        &[("a", a2)],
    )
    .await;

    let (mut first, srv1) = join_as(addr2, "Alice", "localhost", None).await;
    assert_eq!(srv1, "a");
    assert_eq!(proxy2.online(), 1);

    let (second, srv2) = join_as(addr2, "Alice", "localhost", None).await;
    assert_eq!(srv2, "a");

    // First session receives Play Disconnect.
    let ids = crate::versions::ids(PROTO).unwrap();
    let kick_pkt = tokio::time::timeout(
        Duration::from_secs(3),
        expect(&mut first, ids.play_cb_disconnect),
    )
    .await
    .expect("timed out waiting for existing player kick");
    assert!(
        contains(&kick_pkt.data, "Logged in from another location"),
        "expected duplicate login kick message"
    );
    drop(first);

    // Wait briefly for the kicked session's cleanup guards to drop and verify the new session
    // remains registered in `proxy2.players`.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(proxy2.online(), 1);
    drop(second);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(proxy2.online(), 0);
}

fn test_floodgate_data() -> crate::floodgate::FloodgateData {
    crate::floodgate::FloodgateData {
        version: "1.21.50".into(),
        username: "Steve Bed".into(),
        xuid: "2535412345678901".into(),
        xuid_i64: 2_535_412_345_678_901,
        device_os: 7,
        language_code: "en_US".into(),
        ui_profile: 0,
        input_mode: 1,
        ip: "198.51.100.42".parse().unwrap(),
        linked_raw: "null".into(),
        linked: None,
        from_proxy: "0".into(),
        subscribe_id: 0,
        verify_code: "vcode".into(),
    }
}

async fn start_floodgate_proxy(
    dir: &Path,
    online_mode: bool,
    forwarding: Forwarding,
    fg_cfg: crate::floodgate::FloodgateConfig,
    servers: &[(&str, String)],
    forced_hosts: BTreeMap<String, Vec<String>>,
) -> (std::net::SocketAddr, Arc<Proxy>) {
    let mut toml_servers = String::new();
    for (name, addr) in servers {
        toml_servers.push_str(&format!("{name} = \"{addr}\"\n"));
    }
    let mut toml_forced = String::new();
    for (host, list) in &forced_hosts {
        let quoted: Vec<String> = list.iter().map(|s| format!("\"{s}\"")).collect();
        toml_forced.push_str(&format!("\"{host}\" = [{}]\n", quoted.join(", ")));
    }
    let fwd_str = match forwarding {
        Forwarding::None => "none",
        Forwarding::Legacy => "legacy",
        Forwarding::Modern => "modern",
    };
    let toml_text = format!(
        r#"bind = "127.0.0.1:0"
motd = "test"
max_players = 10
online_mode = {online_mode}
compression_threshold = 64
forwarding = "{fwd_str}"
forwarding_secret = "{SECRET}"
try = ["{first}"]

[servers]
{toml_servers}
[forced_hosts]
{toml_forced}
[limits]
exempt = ["127.0.0.0/8", "::1", "198.51.100.0/24"]

[floodgate]
enabled = {enabled}
key_file = "{key_file}"
username_prefix = "{prefix}"
replace_spaces = {replace_spaces}
send_floodgate_data = {send_fg}
"#,
        first = servers[0].0,
        enabled = fg_cfg.enabled,
        key_file = fg_cfg.key_file,
        prefix = fg_cfg.username_prefix,
        replace_spaces = fg_cfg.replace_spaces,
        send_fg = fg_cfg.send_floodgate_data,
    );
    let cfg_path = dir.join("sweep.toml");
    std::fs::write(&cfg_path, toml_text).unwrap();
    let cfg = Config::load(&cfg_path).unwrap();
    let perms = test_perms(dir).await;
    let proxy = Arc::new(Proxy::new(cfg, Some(cfg_path), perms).unwrap());
    proxy.spawn_background();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let p_accept = proxy.clone();
    tokio::spawn(async move {
        loop {
            let (s, a) = listener.accept().await.unwrap();
            let p = p_accept.clone();
            tokio::spawn(async move {
                let _ = session::handle(p, s, a).await;
            });
        }
    });
    (addr, proxy)
}

#[tokio::test]
async fn floodgate_online_mode_login_and_java_fallback() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx.clone()).await;
    let b = fake_backend("b", ev_tx.clone()).await;

    let dir = tempfile::tempdir().unwrap();
    let key = *b"0123456789abcdef";
    std::fs::write(dir.path().join("key.pem"), key).unwrap();

    let fg_cfg = crate::floodgate::FloodgateConfig {
        enabled: true,
        key_file: "key.pem".into(),
        username_prefix: ".".into(),
        replace_spaces: true,
        send_floodgate_data: false,
        key: None,
    };
    let forced = BTreeMap::from([("bedrock.example.com".into(), vec!["b".into()])]);
    let (proxy_addr, proxy) = start_floodgate_proxy(
        dir.path(),
        true,
        Forwarding::Modern,
        fg_cfg,
        &[("a", a), ("b", b)],
        forced,
    )
    .await;

    let wasm = wat_capture_login_plugin("fgtest");
    let plugins_dir = dir.path().join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    std::fs::write(plugins_dir.join("fgtest.wasm"), &wasm).unwrap();
    let loaded = Plugins::load_dir(&plugins_dir, proxy.clone()).unwrap();
    proxy.set_plugins(loaded);

    // 1) Online-mode proxy + Floodgate handshake -> skips encryption, logs in under derived name/UUID.
    let data = test_floodgate_data();
    let token = data.encrypt_with_iv(&key, b"twelvebyteiv", None);
    let handshake_host = format!("bedrock.example.com\0{token}");

    let mut c = Conn::new(TcpStream::connect(proxy_addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string(&handshake_host).u16(25565).varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("Steve Bed").uuid(&uuid::Uuid::new_v4());
    c.send(&w.packet(0x00)).await.unwrap();

    // Expect Set Compression (0x03), NOT Encryption Request (0x01).
    let comp = expect(&mut c, 0x03).await;
    assert_eq!(comp.reader().varint().unwrap(), 64);
    c.set_compression(64);
    let success = expect(&mut c, 0x02).await;
    let mut r = success.reader();
    let got_uuid = r.uuid().unwrap();
    let got_name = r.string(16).unwrap();
    let prop_count = r.varint().unwrap();
    assert_eq!(
        got_uuid,
        uuid::Uuid::from_u64_pair(0, 2_535_412_345_678_901)
    );
    assert_eq!(got_name, ".Steve_Bed");
    assert_eq!(prop_count, 0);

    c.send(&Packet::new(0x03, vec![])).await.unwrap(); // login acknowledged
    c.send(&Packet::new(0x00, vec![1, 2, 3])).await.unwrap(); // client information

    // Forced host "bedrock.example.com" routes to backend "b" with derived name and real IP.
    assert_eq!(
        next_event(&mut ev).await,
        "b:forwarded:.Steve_Bed@198.51.100.42"
    );
    assert_eq!(client_configure(&mut c).await, "b");

    let login_ev = proxy.call(
        "fgtest",
        &serde_json::json!({"op": "data_get", "key": "last_login"}),
    );
    let p_json = &login_ev["player"];
    assert_eq!(p_json["name"], ".Steve_Bed");
    assert_eq!(p_json["ip"], "198.51.100.42");
    assert_eq!(
        p_json["bedrock"],
        serde_json::json!({
            "xuid": "2535412345678901",
            "gamertag": "Steve Bed",
            "version": "1.21.50",
            "device_os": 7,
            "language": "en_US",
            "ui_profile": 0,
            "input_mode": 1,
            "linked": false,
        })
    );

    let online_player = proxy.call(
        "fgtest",
        &serde_json::json!({"op": "player", "name": ".Steve_Bed"}),
    );
    assert_eq!(online_player["bedrock"]["xuid"], "2535412345678901");

    // 2) Normal Java player on the same online-mode proxy still receives Encryption Request (0x01).
    let mut java_c = Conn::new(TcpStream::connect(proxy_addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    java_c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("JavaPlayer").uuid(&uuid::Uuid::nil());
    java_c.send(&w.packet(0x00)).await.unwrap();
    let enc = expect(&mut java_c, 0x01).await;
    assert!(!enc.data.is_empty());
}

#[tokio::test]
async fn floodgate_invalid_data_refused_and_disabled_ignored() {
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;

    let dir = tempfile::tempdir().unwrap();
    let key = *b"0123456789abcdef";
    std::fs::write(dir.path().join("key.pem"), key).unwrap();

    let fg_cfg = crate::floodgate::FloodgateConfig {
        enabled: true,
        key_file: "key.pem".into(),
        ..Default::default()
    };
    let (proxy_addr, _proxy) = start_floodgate_proxy(
        dir.path(),
        true,
        Forwarding::Modern,
        fg_cfg,
        &[("a", a.clone())],
        BTreeMap::new(),
    )
    .await;

    // 1) Tampered Floodgate payload -> Login Disconnect ("Invalid Floodgate data")
    let data = test_floodgate_data();
    let valid = data.encrypt_with_iv(&key, b"twelvebyteiv", None);
    let mut tampered = valid.clone();
    let last_ch = tampered.pop().unwrap();
    tampered.push(if last_ch == 'A' { 'B' } else { 'A' });

    let mut c = Conn::new(TcpStream::connect(proxy_addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO)
        .string(&format!("localhost\0{tampered}"))
        .u16(25565)
        .varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("Steve").uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    let disc = expect(&mut c, 0x00).await;
    assert!(contains(&disc.data, "Invalid Floodgate data"));

    // 2) Wrong field count (11 fields) -> Login Disconnect ("Invalid Floodgate data length")
    let bad_fields_str = [
        "1.21.50",
        "Steve",
        "2535412345678901",
        "7",
        "en_US",
        "0",
        "1",
        "198.51.100.42",
        "null",
        "0",
        "0",
    ]
    .join("\0");
    let bad_fields =
        crate::floodgate::encrypt_raw_with_iv(&key, b"twelvebyteiv", bad_fields_str.as_bytes());
    let mut c = Conn::new(TcpStream::connect(proxy_addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO)
        .string(&format!("localhost\0{bad_fields}"))
        .u16(25565)
        .varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("Steve").uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    let disc = expect(&mut c, 0x00).await;
    assert!(contains(&disc.data, "Invalid Floodgate data length"));

    // 3) When floodgate.enabled = false, Floodgate tokens are ignored and online-mode sends 0x01.
    let dir2 = tempfile::tempdir().unwrap();
    let (disabled_addr, _p2) = start_floodgate_proxy(
        dir2.path(),
        true,
        Forwarding::Modern,
        crate::floodgate::FloodgateConfig::default(),
        &[("a", a)],
        BTreeMap::new(),
    )
    .await;
    let mut c = Conn::new(TcpStream::connect(disabled_addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO)
        .string(&format!("localhost\0{valid}"))
        .u16(25565)
        .varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("JavaName").uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c, 0x01).await;
}

async fn floodgate_capturing_backend(
    forwarding: Forwarding,
    hs_tx: mpsc::UnboundedSender<String>,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let hs_tx = hs_tx.clone();
            tokio::spawn(async move {
                let mut c = Conn::new(s);
                let Ok(hs) = c.read().await else { return };
                let mut r = hs.reader();
                let _proto = r.varint().unwrap();
                let host = r.string(4096).unwrap();
                let _ = hs_tx.send(host);
                let _start = c.read().await.unwrap();

                if forwarding == Forwarding::Modern {
                    let mut w = Writer::new();
                    w.varint(7).string("velocity:player_info").bytes(&[4]);
                    c.send(&w.packet(0x04)).await.unwrap();
                    let _resp = c.read().await.unwrap();
                }

                c.send(&Packet::new(0x02, vec![])).await.unwrap();
                let _ = c.read().await;
                c.send(&Packet::new(0x03, vec![])).await.unwrap();
            });
        }
    });
    addr
}

#[tokio::test]
async fn floodgate_send_floodgate_data_appends_to_backend_handshake() {
    let key = *b"0123456789abcdef";
    let data = test_floodgate_data();
    let client_token = data.encrypt_with_iv(&key, b"clientiv1234", None);

    for forwarding in [Forwarding::Modern, Forwarding::Legacy] {
        let (hs_tx, mut hs_rx) = mpsc::unbounded_channel();
        let backend_addr = floodgate_capturing_backend(forwarding, hs_tx).await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("key.pem"), key).unwrap();

        let fg_cfg = crate::floodgate::FloodgateConfig {
            enabled: true,
            key_file: "key.pem".into(),
            username_prefix: ".".into(),
            replace_spaces: true,
            send_floodgate_data: true,
            key: None,
        };
        let (proxy_addr, _proxy) = start_floodgate_proxy(
            dir.path(),
            true,
            forwarding,
            fg_cfg,
            &[("a", backend_addr)],
            BTreeMap::new(),
        )
        .await;

        let mut c = Conn::new(TcpStream::connect(proxy_addr).await.unwrap());
        let mut w = Writer::new();
        w.varint(PROTO)
            .string(&format!("localhost\0{client_token}"))
            .u16(25565)
            .varint(2);
        c.send(&w.packet(0x00)).await.unwrap();
        let mut w = Writer::new();
        w.string("Steve Bed").uuid(&uuid::Uuid::nil());
        c.send(&w.packet(0x00)).await.unwrap();

        expect(&mut c, 0x03).await;
        c.set_compression(64);
        expect(&mut c, 0x02).await;
        c.send(&Packet::new(0x03, vec![])).await.unwrap();
        c.send(&Packet::new(0x00, vec![1, 2])).await.unwrap();

        let backend_hs_host = tokio::time::timeout(Duration::from_secs(5), hs_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let parts: Vec<&str> = backend_hs_host.split('\0').collect();
        assert_eq!(parts[0], "127.0.0.1");
        assert!(parts[1].starts_with(crate::floodgate::HEADER));
        let reencrypted = crate::floodgate::FloodgateData::decrypt(parts[1], &key).unwrap();
        assert_eq!(reencrypted.from_proxy, "1");
        assert_eq!(reencrypted.username, "Steve Bed");
        assert_eq!(reencrypted.xuid, "2535412345678901");
        assert_eq!(
            reencrypted.ip,
            "198.51.100.42".parse::<std::net::IpAddr>().unwrap()
        );

        if forwarding == Forwarding::Legacy {
            assert_eq!(parts.len(), 5, "{parts:?}");
            assert_eq!(parts[2], "198.51.100.42");
            assert_eq!(
                parts[3],
                uuid::Uuid::from_u64_pair(0, 2_535_412_345_678_901)
                    .simple()
                    .to_string()
            );
            assert_eq!(parts[4], "[]");
        } else {
            assert_eq!(parts.len(), 2, "{parts:?}");
        }
    }
}

#[tokio::test]
async fn floodgate_key_validation_and_reload_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("sweep.toml");
    let base_toml = r#"bind = "127.0.0.1:0"
motd = "test"
max_players = 10
online_mode = true
compression_threshold = 64
forwarding = "modern"
forwarding_secret = "test-secret"
try = ["a"]

[servers]
a = "127.0.0.1:30066"

[floodgate]
enabled = true
key_file = "key.pem"
"#;
    std::fs::write(&cfg_path, base_toml).unwrap();

    // Missing key_file -> startup error
    assert!(Config::load(&cfg_path).is_err());

    // Wrong size key_file -> startup error
    std::fs::write(dir.path().join("key.pem"), b"short").unwrap();
    assert!(Config::load(&cfg_path).is_err());

    // Valid 16-byte key_file -> loads cleanly; reload with broken key keeps old key
    let key = *b"0123456789abcdef";
    std::fs::write(dir.path().join("key.pem"), key).unwrap();
    let cfg = Config::load(&cfg_path).unwrap();
    let perms = test_perms(dir.path()).await;
    let proxy = Proxy::new(cfg, Some(cfg_path.clone()), perms).unwrap();

    std::fs::write(dir.path().join("key.pem"), b"broken").unwrap();
    let warnings = proxy.reload().unwrap();
    assert!(!warnings.is_empty());
    assert_eq!(proxy.cfg().floodgate.key.as_ref().unwrap().0, key);
}

fn wat_capture_login_plugin(name: &str) -> Vec<u8> {
    let manifest = format!(r#"{{"abi":1,"name":"{name}","version":"1.0","events":["login"]}}"#);
    let m_len = manifest.len();
    let m_esc = manifest.replace('\\', "\\\\").replace('"', "\\\"");
    let prefix = r#"{"op":"data_set","key":"last_login","value":"#;
    let p_len = prefix.len();
    let p_esc = prefix.replace('\\', "\\\\").replace('"', "\\\"");
    let wat = format!(
        r#"(module
            (import "sweep" "host_call" (func $host (param i32 i32) (result i64)))
            (memory (export "memory") 2)
            (global $bump (mut i32) (i32.const 16384))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 512) "{p_esc}")
            (func (export "sweep_alloc") (param $n i32) (result i32)
                (local $p i32)
                (local.set $p (global.get $bump))
                (global.set $bump (i32.add (local.get $p) (local.get $n)))
                (local.get $p))
            (func (export "sweep_free") (param $ptr i32) (param $len i32))
            (func (export "sweep_init") (result i64)
                (i64.or
                    (i64.shl (i64.const 16) (i64.const 32))
                    (i64.const {m_len})
                ))
            (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                (local $dst i32)
                (local.set $dst (i32.const 2048))
                (memory.copy (local.get $dst) (i32.const 512) (i32.const {p_len}))
                (memory.copy (i32.add (local.get $dst) (i32.const {p_len})) (local.get $ptr) (local.get $len))
                (i32.store8 (i32.add (local.get $dst) (i32.add (i32.const {p_len}) (local.get $len))) (i32.const 125))
                (drop (call $host (local.get $dst) (i32.add (i32.const {total_extra}) (local.get $len))))
                (i64.const 0))
        )"#,
        total_extra = p_len + 1
    );
    wat::parse_str(&wat).unwrap()
}

#[tokio::test]
async fn floodgate_java_player_gets_bedrock_null() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let (addr, proxy, dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let wasm = wat_capture_login_plugin("javacheck");
    let plugins_dir = dir.path().join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    std::fs::write(plugins_dir.join("javacheck.wasm"), &wasm).unwrap();
    let loaded = Plugins::load_dir(&plugins_dir, proxy.clone()).unwrap();
    proxy.set_plugins(loaded);

    let mut c = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("JavaGuy").uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c, 0x03).await;
    c.set_compression(64);
    expect(&mut c, 0x02).await;
    c.send(&Packet::new(0x03, vec![])).await.unwrap();
    c.send(&Packet::new(0x00, vec![1, 2])).await.unwrap();
    assert_eq!(next_event(&mut ev).await, "a:forwarded:JavaGuy@127.0.0.1");
    assert_eq!(client_configure(&mut c).await, "a");

    let login_ev = proxy.call(
        "javacheck",
        &serde_json::json!({"op": "data_get", "key": "last_login"}),
    );
    let obj = login_ev["player"].as_object().unwrap();
    assert_eq!(obj.get("bedrock"), Some(&serde_json::Value::Null));
}

#[tokio::test]
async fn protocol_26_3_status_login_and_play() {
    let proto = crate::versions::p::V26_3;
    let ids = crate::versions::ids(proto).unwrap();
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend_proto("a", proto, ev_tx).await;
    let (addr, _proxy) = start_proxy(true, &[("a", a)]).await;

    // 1) Status ping reports 777 and updated version range
    let status = status_ping(addr, proto, "localhost").await;
    assert_eq!(status["version"]["protocol"], proto);
    assert!(status["version"]["name"].as_str().unwrap().contains("26.3"));

    // 2) Handshake + Login (including 26.2+ session_id UUID in Login Success) + Config + Play
    let mut c = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(proto).string("localhost").u16(25565).varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("Player263").uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c, 0x03).await;
    c.set_compression(64);
    let login_success = expect(&mut c, 0x02).await;
    // Verify Login Success contains uuid + name + 0 properties + trailing 16-byte session_id
    let mut r = login_success.reader();
    let _uuid = r.bytes(16).unwrap();
    assert_eq!(r.string(16).unwrap(), "Player263");
    assert_eq!(r.varint().unwrap(), 0);
    assert_eq!(r.remaining().len(), 16);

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
    let welcome = expect(&mut c, ids.play_cb_system_chat).await;
    assert_eq!(welcome.id, 0x7C);
    expect(&mut c, ids.play_cb_commands).await;

    // 3) Play chat forwarding works on 26.3
    let mut chat = Writer::new();
    chat.string("hello 26.3");
    c.send(&chat.packet(ids.play_sb_chat)).await.unwrap();
    assert_eq!(next_event(&mut ev).await, "a:chat:hello 26.3");
}
