//! End-to-end test: a scripted 1.21.1 client talks to two fake backends through the proxy.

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
use crate::plugins::Plugins;
use crate::protocol::{Packet, Writer};
use crate::session::{self, Proxy};

async fn test_perms(dir: &Path) -> Arc<Permissions> {
    let cfg = PermissionsConfig {
        storage: "sqlite:perms.db".into(),
        ..Default::default()
    };
    Arc::new(Permissions::open(&cfg, dir).await.unwrap())
}

const PROTO: i32 = 767; // 1.21.1
const SECRET: &str = "test-secret";

async fn read(conn: &mut Conn) -> Packet {
    tokio::time::timeout(Duration::from_secs(5), conn.read())
        .await
        .expect("read timed out")
        .expect("read failed")
}

async fn expect(conn: &mut Conn, id: i32) -> Packet {
    let p = read(conn).await;
    assert_eq!(
        p.id, id,
        "expected packet 0x{id:02X}, got 0x{:02X} {:?}",
        p.id, p.data
    );
    p
}

fn contains(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// A fake Paper backend with velocity forwarding. Reports what it sees on `events`.
async fn fake_backend(name: &'static str, events: mpsc::UnboundedSender<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let events = events.clone();
            tokio::spawn(async move {
                let _ = backend_conn(name, s, events).await;
            });
        }
    });
    addr
}

async fn backend_conn(
    name: &str,
    s: TcpStream,
    ev: mpsc::UnboundedSender<String>,
) -> anyhow::Result<()> {
    let mut c = Conn::new(s);
    let hs = c.read().await?;
    let mut r = hs.reader();
    assert_eq!(r.varint()?, PROTO);
    let _start = c.read().await?;

    // Different threshold than the client side, to exercise recompression.
    let mut w = Writer::new();
    w.varint(16);
    c.send(&w.packet(0x03)).await?;
    c.set_compression(16);

    let mut w = Writer::new();
    w.varint(7).string("velocity:player_info").bytes(&[4]);
    c.send(&w.packet(0x04)).await?;
    let resp = c.read().await?;
    assert_eq!(resp.id, 0x02);
    let mut r = resp.reader();
    assert_eq!(r.varint()?, 7);
    assert_eq!(r.bytes(1)?[0], 1, "success flag");
    let signed = r.remaining();
    let (sig, payload) = signed.split_at(32);
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
    mac.update(payload);
    mac.verify_slice(sig).expect("forwarding HMAC must verify");
    let mut r = crate::protocol::Reader::new(payload);
    assert_eq!(r.varint()?, 4);
    let ip = r.string(64)?;
    r.bytes(16)?;
    let player = r.string(16)?;
    ev.send(format!("{name}:forwarded:{player}@{ip}"))?;

    c.send(&Packet::new(0x02, vec![])).await?; // login success (contents unused by the proxy)
    assert_eq!(c.read().await?.id, 0x03); // login acknowledged

    // Configuration phase
    let mut w = Writer::new();
    w.string("sweep:server").bytes(name.as_bytes());
    c.send(&w.packet(0x01)).await?;
    // Registry data: identical on every server except "modded"
    let registry = if name == "modded" {
        "modded-registry"
    } else {
        "vanilla-registry"
    };
    c.send(&Packet::new(0x07, registry.as_bytes().to_vec()))
        .await?;
    loop {
        let p = c.read().await?;
        match p.id {
            0x00 => ev.send(format!("{name}:client_info:{:?}", p.data))?,
            0x02 => ev.send(format!("{name}:plugin"))?,
            _ => panic!("{name}: unexpected config packet 0x{:02X}", p.id),
        }
        if p.id == 0x00 {
            break;
        }
    }
    c.send(&Packet::new(0x03, vec![])).await?; // finish configuration
    loop {
        let p = c.read().await?;
        if p.id == 0x03 {
            break; // acknowledged
        }
    }

    // Play phase
    let mut w = Writer::new();
    w.bytes(
        &crate::component::Text::new()
            .push(format!("welcome to {name}"), "white")
            .encode(PROTO),
    )
    .bytes(&[0]);
    c.send(&w.packet(0x6C)).await?;
    // Command tree: root -> "spawn"
    let mut w = Writer::new();
    w.varint(2)
        .bytes(&[0x00])
        .varint(1)
        .varint(1)
        .bytes(&[0x05])
        .varint(0)
        .string("spawn")
        .varint(0);
    c.send(&w.packet(0x11)).await?;
    loop {
        let Some(p) = c.reader.read().await? else {
            ev.send(format!("{name}:closed"))?;
            return Ok(());
        };
        if p.id == 0x04 {
            let cmd = p.reader().string(256)?;
            ev.send(format!("{name}:command:{cmd}"))?;
            if cmd == "kickme" {
                let reason = crate::component::Text::new()
                    .push("bye from server", "white")
                    .encode(PROTO);
                c.send(&Packet::new(0x1D, reason)).await?;
                return Ok(());
            }
        }
    }
}

async fn next_event(rx: &mut mpsc::UnboundedReceiver<String>) -> String {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("event timed out")
        .unwrap()
}

/// Client side of a configuration phase: returns the name the backend announced.
async fn client_configure(c: &mut Conn) -> String {
    let p = expect(c, 0x01).await; // plugin message
    let mut r = p.reader();
    assert_eq!(r.string(64).unwrap(), "sweep:server");
    let server = String::from_utf8(r.remaining().to_vec()).unwrap();
    expect(c, 0x07).await; // registry data
    expect(c, 0x03).await; // finish configuration
    c.send(&Packet::new(0x03, vec![])).await.unwrap();
    let welcome = expect(c, 0x6C).await;
    assert!(contains(&welcome.data, &format!("welcome to {server}")));
    let tree = expect(c, 0x11).await; // command tree, with /server injected
    assert!(contains(&tree.data, "spawn") && contains(&tree.data, "minecraft:ask_server"));
    server
}

async fn command(c: &mut Conn, cmd: &str) {
    let mut w = Writer::new();
    w.string(cmd);
    c.send(&w.packet(0x04)).await.unwrap(); // unsigned chat command (1.21.1)
}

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
        compression_threshold: 64,
        forwarding: Forwarding::Modern,
        forwarding_secret: SECRET.into(),
        favicon: None,
        seamless_switch: false,
        try_servers: vec!["a".into(), "b".into()],
        servers: BTreeMap::from([("a".into(), a), ("b".into(), b)]),
        forced_hosts: BTreeMap::new(),
        proxy_protocol: false,
        favicon_data: None,
        permissions: Default::default(),
        plugins_dir: "plugins".into(),
        bungee_plugin_channel: true,
        limits: crate::limits::LimitsConfig {
            exempt: vec!["127.0.0.0/8".into(), "::1".into()],
            ..Default::default()
        },
        groups: Default::default(),
        metrics: Default::default(),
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

#[derive(Default)]
struct ProxyOpts {
    seamless: bool,
    forced_hosts: BTreeMap<String, Vec<String>>,
    proxy_protocol: bool,
    try_servers: Option<Vec<String>>,
    groups: crate::balance::GroupsConfig,
    limits: Option<crate::limits::LimitsConfig>,
}

async fn start_proxy_with(
    opts: ProxyOpts,
    servers: &[(&str, String)],
) -> (std::net::SocketAddr, Arc<Proxy>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let limits = opts.limits.unwrap_or_else(|| crate::limits::LimitsConfig {
        exempt: vec!["127.0.0.0/8".into(), "::1".into()],
        ..Default::default()
    });
    let mut cfg = Config {
        bind: String::new(),
        motd: "test".into(),
        max_players: 10,
        online_mode: false,
        compression_threshold: 64,
        forwarding: Forwarding::Modern,
        forwarding_secret: SECRET.into(),
        favicon: None,
        seamless_switch: opts.seamless,
        try_servers: opts
            .try_servers
            .unwrap_or_else(|| vec![servers[0].0.to_string()]),
        servers: servers
            .iter()
            .map(|(n, a)| (n.to_string(), a.clone()))
            .collect(),
        forced_hosts: opts.forced_hosts,
        proxy_protocol: opts.proxy_protocol,
        favicon_data: None,
        permissions: Default::default(),
        plugins_dir: dir.path().join("plugins").to_string_lossy().into_owned(),
        bungee_plugin_channel: true,
        limits,
        groups: opts.groups,
        metrics: Default::default(),
    };
    cfg.prepare(Path::new(".")).unwrap();
    let perms = test_perms(dir.path()).await;
    let proxy = Arc::new(Proxy::new(cfg, None, perms).unwrap());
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
    (addr, proxy, dir)
}

async fn start_proxy(
    seamless: bool,
    servers: &[(&str, String)],
) -> (std::net::SocketAddr, tempfile::TempDir) {
    let (addr, _, dir) = start_proxy_with(
        ProxyOpts {
            seamless,
            ..Default::default()
        },
        servers,
    )
    .await;
    (addr, dir)
}

async fn join_as(
    proxy: std::net::SocketAddr,
    name: &str,
    host: &str,
    prefix: Option<&[u8]>,
) -> (Conn, String) {
    let mut stream = TcpStream::connect(proxy).await.unwrap();
    if let Some(bytes) = prefix {
        stream.write_all(bytes).await.unwrap();
    }
    let mut c = Conn::new(stream);
    let mut w = Writer::new();
    w.varint(PROTO).string(host).u16(25565).varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string(name).uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c, 0x03).await;
    c.set_compression(64);
    expect(&mut c, 0x02).await;
    c.send(&Packet::new(0x03, vec![])).await.unwrap();
    c.send(&Packet::new(0x00, vec![1, 2, 3])).await.unwrap(); // client information
    let server = client_configure(&mut c).await;
    (c, server)
}

/// Logs in through the proxy with `host` and optional raw prefix bytes, returning
/// the connection and the server name it landed on.
async fn join_with(
    proxy: std::net::SocketAddr,
    host: &str,
    prefix: Option<&[u8]>,
) -> (Conn, String) {
    join_as(proxy, "Tester", host, prefix).await
}

/// Logs in through the proxy and finishes the first server's configuration.
async fn join(proxy: std::net::SocketAddr) -> Conn {
    let (c, server) = join_with(proxy, "localhost", None).await;
    assert_eq!(server, "a");
    c
}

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
async fn console_send_moves_player() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let b = fake_backend("b", tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a), ("b", b)]).await;
    let mut c = join(addr).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Tester@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    let Outcome::Lines(lines) = console::execute(&proxy, "send tester b").await else {
        panic!("expected lines");
    };
    assert!(lines.iter().any(|l| l.contains("sent")), "{lines:?}");

    expect(&mut c, 0x6C).await;
    expect(&mut c, 0x0F).await;
    expect(&mut c, 0x69).await;
    c.send(&Packet::new(0x0C, vec![])).await.unwrap();
    assert_eq!(client_configure(&mut c).await, "b");

    let mut saw_b_forwarded = false;
    for _ in 0..3 {
        if next_event(&mut ev).await == "b:forwarded:Tester@127.0.0.1" {
            saw_b_forwarded = true;
            break;
        }
    }
    assert!(saw_b_forwarded);

    let Outcome::Lines(lines) = console::execute(&proxy, "send nobody b").await else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["nobody is not online"]);

    let Outcome::Lines(lines) = console::execute(&proxy, "send tester nope").await else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["unknown server nope"]);
}

#[tokio::test]
async fn console_kick_disconnects() {
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
    let mut c = join(addr).await;

    let Outcome::Lines(lines) = console::execute(&proxy, "kick Tester bye").await else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["kicked Tester"]);

    let disc = expect(&mut c, 0x1D).await;
    assert!(contains(&disc.data, "bye"));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let Outcome::Lines(lines) = console::execute(&proxy, "list").await else {
            panic!("expected lines");
        };
        if lines.first().map(String::as_str) == Some("0 player(s) online") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "player still online: {lines:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn console_commands() {
    let cfg = Config {
        bind: String::new(),
        motd: "test".into(),
        max_players: 10,
        online_mode: false,
        compression_threshold: 64,
        forwarding: Forwarding::Modern,
        forwarding_secret: SECRET.into(),
        favicon: None,
        seamless_switch: false,
        try_servers: vec!["a".into()],
        servers: BTreeMap::from([("a".into(), "127.0.0.1:25566".into())]),
        forced_hosts: BTreeMap::new(),
        proxy_protocol: false,
        favicon_data: None,
        permissions: Default::default(),
        plugins_dir: "plugins".into(),
        bungee_plugin_channel: true,
        limits: crate::limits::LimitsConfig {
            exempt: vec!["127.0.0.0/8".into(), "::1".into()],
            ..Default::default()
        },
        groups: Default::default(),
        metrics: Default::default(),
    };
    let dir = tempfile::tempdir().unwrap();
    let perms = test_perms(dir.path()).await;
    let proxy = Proxy::new(cfg, None, perms).unwrap();

    let Outcome::Lines(lines) = console::execute(&proxy, "help").await else {
        panic!("expected lines");
    };
    assert!(lines.iter().any(|l| l.contains("reload")), "{lines:?}");

    let Outcome::Lines(lines) = console::execute(&proxy, "frobnicate").await else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["unknown command frobnicate, type help"]);

    let Outcome::Lines(lines) = console::execute(&proxy, "reload").await else {
        panic!("expected lines");
    };
    assert!(
        lines[0].starts_with("reload failed"),
        "unexpected reload output: {lines:?}"
    );
}

#[tokio::test]
async fn ping_reports_online_and_offline() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        let mut c = Conn::new(s);
        let hs = c.read().await.unwrap();
        assert_eq!(hs.id, 0x00);
        let req = c.read().await.unwrap();
        assert_eq!(req.id, 0x00);
        let mut w = Writer::new();
        w.string(r#"{"players":{"online":3,"max":20}}"#);
        c.send(&w.packet(0x00)).await.unwrap();
    });

    let status = ping::ping(&addr).await.unwrap();
    assert!(
        matches!(
            status,
            Status::Online {
                players: 3,
                max: 20,
                ..
            }
        ),
        "unexpected status: {status:?}"
    );
    assert!(ping::ping("127.0.0.1:1").await.is_err());
}

fn wat_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

#[tokio::test]
async fn permissions_gate() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let b = fake_backend("b", tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a), ("b", b)]).await;
    let mut c = join(addr).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Tester@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    // Without sweep.command.send, /send is denied and swallowed.
    command(&mut c, "send Tester b").await;
    let msg = expect(&mut c, 0x6C).await;
    assert!(contains(
        &msg.data,
        "You don't have permission to use this command."
    ));

    // Grant sweep.command.send via console.
    let Outcome::Lines(lines) = console::execute(
        &proxy,
        "perm user tester permission set sweep.command.send true",
    )
    .await
    else {
        panic!("expected lines");
    };
    assert!(
        lines
            .iter()
            .any(|l| l.contains("Set sweep.command.send = true"))
    );

    // Now /send works in game.
    command(&mut c, "send Tester b").await;
    let reply = expect(&mut c, 0x6C).await;
    assert!(contains(&reply.data, "sent Tester to b"));
    let connecting = expect(&mut c, 0x6C).await;
    assert!(contains(&connecting.data, "Connecting to "));
    expect(&mut c, 0x0F).await;
    expect(&mut c, 0x69).await;
    c.send(&Packet::new(0x0C, vec![])).await.unwrap();
    assert_eq!(client_configure(&mut c).await, "b");
}

#[tokio::test]
async fn server_permission_blocks_switch_and_hides_b() {
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let b = fake_backend("b", tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a), ("b", b)]).await;

    let Outcome::Lines(lines) = console::execute(
        &proxy,
        "perm group default permission set sweep.server.b false",
    )
    .await
    else {
        panic!("expected lines");
    };
    assert!(
        lines
            .iter()
            .any(|l| l.contains("Set sweep.server.b = false"))
    );

    let mut c = join(addr).await;

    // /server list hides b.
    command(&mut c, "server").await;
    let list = expect(&mut c, 0x6C).await;
    assert!(contains(&list.data, "Servers") && contains(&list.data, "(1)"));
    assert!(!contains(&list.data, "/server b"));

    // Tab completion hides b.
    let mut w = Writer::new();
    w.varint(99).string("/server ");
    c.send(&w.packet(0x0B)).await.unwrap();
    let sugg = expect(&mut c, 0x10).await;
    let mut r = sugg.reader();
    assert_eq!(r.varint().unwrap(), 99);
    assert_eq!(r.varint().unwrap(), 8);
    assert_eq!(r.varint().unwrap(), 0);
    assert_eq!(r.varint().unwrap(), 1);
    assert_eq!(r.string(16).unwrap(), "a");

    // /server b is blocked with a message.
    command(&mut c, "server b").await;
    let denied = expect(&mut c, 0x6C).await;
    assert!(contains(&denied.data, "You don't have permission to join "));
    assert!(contains(&denied.data, "b"));
}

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
    });
    let (_c2_ok, srv2) = join_as(addr2, "Bob", "localhost", None).await;
    let (_c3_ok, srv3) = join_as(addr2, "Charlie", "localhost", None).await;
    assert_eq!(srv2, "a");
    assert_eq!(srv3, "a");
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

#[tokio::test]
async fn metrics_endpoint_reports_players_and_logins() {
    use tokio::io::AsyncReadExt;
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let metrics_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let metrics_addr = metrics_listener.local_addr().unwrap();
    let metrics_task = tokio::spawn(crate::metrics::serve_listener(
        metrics_listener,
        proxy.metrics.clone(),
        proxy.clone(),
    ));

    let _c = join(addr).await;

    let mut http = TcpStream::connect(metrics_addr).await.unwrap();
    http.write_all(b"GET /metrics HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .await
        .unwrap();
    let mut body = String::new();
    http.read_to_string(&mut body).await.unwrap();

    assert!(body.contains("sweep_players_total 1\n"), "{body}");
    assert!(
        body.contains("sweep_logins_total{result=\"ok\"} 1\n"),
        "{body}"
    );
    assert!(body.contains("sweep_players{server=\"a\"} 1\n"), "{body}");

    metrics_task.abort();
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

#[test]
fn bench_config_loads_and_validates() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/sweep.toml");
    let cfg = Config::load(&path).unwrap();
    assert_eq!(cfg.try_servers, vec!["lobbies"]);
    assert!(crate::balance::is_group(&cfg.groups, "lobbies"));
}
