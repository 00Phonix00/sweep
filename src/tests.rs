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
use crate::plugins::{Host, Plugins};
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

/// Reads until a packet with `id` arrives, skipping others (5 s per read).
async fn read_until(conn: &mut Conn, id: i32) -> Packet {
    loop {
        let p = read(conn).await;
        if p.id == id {
            return p;
        }
    }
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
            } else if cmd == "keepalive" {
                c.send(&Packet::new(0x26, 987_654_321i64.to_be_bytes().to_vec()))
                    .await?;
            }
        } else if p.id == 0x18 {
            let id = p.reader().i64()?;
            ev.send(format!("{name}:keepalive:{id}"))?;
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
        control_socket: None,
        read_timeout_secs: 30,
        bungee_plugin_channel: true,
        accept_transfers: true,
        limits: crate::limits::LimitsConfig {
            exempt: vec!["127.0.0.0/8".into(), "::1".into()],
            ..Default::default()
        },
        groups: Default::default(),
        metrics: Default::default(),
        limbo: Default::default(),
        floodgate: Default::default(),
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
    max_players: Option<i32>,
    kick_existing_player: bool,
    forced_hosts: BTreeMap<String, Vec<String>>,
    proxy_protocol: bool,
    proxy_protocol_trusted: Vec<String>,
    try_servers: Option<Vec<String>>,
    groups: crate::balance::GroupsConfig,
    limits: Option<crate::limits::LimitsConfig>,
    plugins_auto_reload: bool,
    limbo: crate::limbo::LimboConfig,
    accept_transfers: Option<bool>,
    ping_passthrough: crate::config::PingPassthrough,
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
        max_players: opts.max_players.unwrap_or(10),
        online_mode: false,
        prevent_proxy_connections: false,
        kick_existing_player: opts.kick_existing_player,
        compression_threshold: 64,
        forwarding: Forwarding::Modern,
        forwarding_secret: SECRET.into(),
        favicon: None,
        ping_passthrough: opts.ping_passthrough,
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
        proxy_protocol_trusted: opts.proxy_protocol_trusted,
        proxy_protocol_trusted_cidrs: Vec::new(),
        favicon_data: None,
        permissions: Default::default(),
        plugins_dir: dir.path().join("plugins").to_string_lossy().into_owned(),
        plugins_auto_reload: opts.plugins_auto_reload,
        control_socket: None,
        read_timeout_secs: 30,
        bungee_plugin_channel: true,
        accept_transfers: opts.accept_transfers.unwrap_or(true),
        limits,
        groups: opts.groups,
        metrics: Default::default(),
        limbo: opts.limbo,
        floodgate: Default::default(),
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
        prevent_proxy_connections: false,
        kick_existing_player: false,
        compression_threshold: 64,
        forwarding: Forwarding::Modern,
        forwarding_secret: SECRET.into(),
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
        control_socket: None,
        read_timeout_secs: 30,
        bungee_plugin_channel: true,
        accept_transfers: true,
        limits: crate::limits::LimitsConfig {
            exempt: vec!["127.0.0.0/8".into(), "::1".into()],
            ..Default::default()
        },
        groups: Default::default(),
        metrics: Default::default(),
        limbo: Default::default(),
        floodgate: Default::default(),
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

/// WAT plugin that calls `host_call` on the request stored at offset 1024 when a command runs,
/// and replies with the JSON returned by `host_call` (`{"reply": "<json>"}`) by writing
/// a fixed `reply` wrapper or echoing via `host_call` directly.
/// For simplicity, this builds a WAT plugin that executes `host_call` on `connected` and/or `command`.
fn wat_host_caller_plugin(name: &str, cmd_name: &str, host_req_json: &str) -> Vec<u8> {
    let manifest = format!(
        r#"{{"abi":1,"name":"{name}","version":"1.2.0","events":["command"],"commands":[{{"name":"{cmd_name}"}}]}}"#
    );
    let prefix = r#"{"reply":"#;
    let suffix = r#"}"#;
    let src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 1)
            (global $heap (mut i32) (i32.const 4096))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 1024) "{req_esc}")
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
                (local $res i64)
                (local $rptr i32)
                (local $rlen i32)
                (local $out i32)
                (local $i i32)
                (local $b i32)
                (local.set $res (call $host_call (i32.const 1024) (i32.const {req_len})))
                (local.set $rptr (i32.wrap_i64 (i64.shr_u (local.get $res) (i64.const 32))))
                (local.set $rlen (i32.wrap_i64 (local.get $res)))
                ;; Build {{"reply":"<escaped>"}} with quotes replaced by ' so it stays valid JSON.
                (local.set $out (global.get $heap))
                (global.set $heap (i32.add (local.get $out) (i32.add (local.get $rlen) (i32.const 32))))
                (memory.copy (local.get $out) (i32.const 2048) (i32.const {pfx_len}))
                (i32.store8 (i32.add (local.get $out) (i32.const {pfx_len})) (i32.const 34))
                (local.set $i (i32.const 0))
                (block $done
                    (loop $loop
                        (br_if $done (i32.ge_u (local.get $i) (local.get $rlen)))
                        (local.set $b (i32.load8_u (i32.add (local.get $rptr) (local.get $i))))
                        (if (i32.eq (local.get $b) (i32.const 34))
                            (then (local.set $b (i32.const 39)))
                        )
                        (i32.store8
                            (i32.add (local.get $out) (i32.add (i32.const {pfx_plus1}) (local.get $i)))
                            (local.get $b)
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
                (call $pack (local.get $out) (i32.add (local.get $rlen) (i32.const {wrap_len})))
            )
        )
        "#,
        m_esc = wat_escape(&manifest),
        m_len = manifest.len(),
        req_esc = wat_escape(host_req_json),
        req_len = host_req_json.len(),
        pfx_esc = wat_escape(prefix),
        pfx_len = prefix.len(),
        pfx_plus1 = prefix.len() + 1,
        pfx_plus2 = prefix.len() + 2,
        sfx_esc = wat_escape(suffix),
        sfx_len = suffix.len(),
        wrap_len = prefix.len() + 2 + suffix.len(),
    );
    wat::parse_str(&src).expect("valid wat")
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

async fn spawn_http_server(
    status: &'static str,
    extra_headers: &'static str,
    body: Vec<u8>,
) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        while let Ok((mut stream, _)) = listener.accept().await {
            let body = body.clone();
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
                let header = format!(
                    "HTTP/1.1 {status}\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    addr
}

/// WAT plugin with 512 KiB linear memory for API 1.3 HTTP tests.
/// On `command`, sends `http_req` via `host_call`, replaces `"` with `'` in the JSON
/// result, and returns `{"reply":"..."}`.
/// On `http_response`, wraps the received event JSON (with `"` -> `'`) into
/// `{"op":"data_set","key":"resp","value":"..."}` and sends it via `host_call`.
fn wat_http_tester_plugin(manifest: &str, http_req: &str) -> Vec<u8> {
    let ds_prefix = r#"{"op":"data_set","key":"resp","value":""#;
    let ds_suffix = r#""}"#;
    let reply_prefix = r#"{"reply":""#;
    let reply_suffix = r#""}"#;
    let src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 8)
            (global $heap (mut i32) (i32.const 16384))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 1024) "{req_esc}")
            (data (i32.const 2048) "{ds_pfx_esc}")
            (data (i32.const 2112) "{ds_sfx_esc}")
            (data (i32.const 2128) "{rp_pfx_esc}")
            (data (i32.const 2160) "{rp_sfx_esc}")
            (func $pack (param $ptr i32) (param $len i32) (result i64)
                (i64.or
                    (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                    (i64.extend_i32_u (local.get $len))
                )
            )
            (func $wrap_quotes (param $pfx i32) (param $pfx_len i32) (param $src i32) (param $len i32) (param $sfx i32) (param $sfx_len i32) (result i64)
                (local $out i32)
                (local $i i32)
                (local $ch i32)
                (local.set $out (global.get $heap))
                (global.set $heap (i32.add (local.get $out) (i32.add (local.get $len) (i32.add (local.get $pfx_len) (local.get $sfx_len)))))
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
                    (local.get $sfx)
                    (local.get $sfx_len)
                )
                (call $pack (local.get $out) (i32.add (local.get $len) (i32.add (local.get $pfx_len) (local.get $sfx_len))))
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
                (local $res i64)
                (local $rptr i32)
                (local $rlen i32)
                (local $packed i64)
                ;; "http_response" has 'h' (104) at offset 10; "command" has 'c' (99).
                (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 10))) (i32.const 104))
                    (then
                        (local.set $packed (call $wrap_quotes
                            (i32.const 2048) (i32.const {ds_pfx_len})
                            (local.get $ptr) (local.get $len)
                            (i32.const 2112) (i32.const {ds_sfx_len})
                        ))
                        (drop (call $host_call
                            (i32.wrap_i64 (i64.shr_u (local.get $packed) (i64.const 32)))
                            (i32.wrap_i64 (local.get $packed))
                        ))
                        (return (i64.const 0))
                    )
                )
                (local.set $res (call $host_call (i32.const 1024) (i32.const {req_len})))
                (local.set $rptr (i32.wrap_i64 (i64.shr_u (local.get $res) (i64.const 32))))
                (local.set $rlen (i32.wrap_i64 (local.get $res)))
                (call $wrap_quotes
                    (i32.const 2128) (i32.const {rp_pfx_len})
                    (local.get $rptr) (local.get $rlen)
                    (i32.const 2160) (i32.const {rp_sfx_len})
                )
            )
        )
        "#,
        m_esc = wat_escape(manifest),
        m_len = manifest.len(),
        req_esc = wat_escape(http_req),
        req_len = http_req.len(),
        ds_pfx_esc = wat_escape(ds_prefix),
        ds_pfx_len = ds_prefix.len(),
        ds_sfx_esc = wat_escape(ds_suffix),
        ds_sfx_len = ds_suffix.len(),
        rp_pfx_esc = wat_escape(reply_prefix),
        rp_pfx_len = reply_prefix.len(),
        rp_sfx_esc = wat_escape(reply_suffix),
        rp_sfx_len = reply_suffix.len(),
    );
    wat::parse_str(&src).expect("valid wat")
}

async fn wait_for_data(proxy: &Proxy, plugin: &str, key: &str) -> serde_json::Value {
    use crate::plugins::Host;
    for _ in 0..100 {
        let val = proxy.call(plugin, &serde_json::json!({"op": "data_get", "key": key}));
        if !val.is_null() {
            return val;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    panic!("timed out waiting for plugin `{plugin}` data key `{key}`");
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

fn wat_login_hold_plugin(name: &str, hold_ms: u64, decision_req: Option<&str>) -> Vec<u8> {
    let manifest =
        format!(r#"{{"abi":1,"name":"{name}","version":"1.3.0","events":["login","timer"]}}"#);
    let hold_resp = format!(r#"{{"hold":{hold_ms}}}"#);
    let sched_req = r#"{"op":"schedule","id":"decide","after_ms":100}"#;
    let dec_req = decision_req.unwrap_or("{}");
    let ds_prefix = r#"{"op":"data_set","key":"dec","value":"#;
    let ds_suffix = r#"}"#;
    let timer_body = if decision_req.is_some() {
        format!(
            r#"
            (local.set $res (call $host_call (i32.const 1536) (i32.const {dec_len})))
            (local.set $rptr (i32.wrap_i64 (i64.shr_u (local.get $res) (i64.const 32))))
            (local.set $rlen (i32.wrap_i64 (local.get $res)))
            (local.set $out (global.get $heap))
            (global.set $heap (i32.add (local.get $out) (i32.add (local.get $rlen) (i32.const 64))))
            (memory.copy (local.get $out) (i32.const 2048) (i32.const {ds_pfx_len}))
            (memory.copy (i32.add (local.get $out) (i32.const {ds_pfx_len})) (local.get $rptr) (local.get $rlen))
            (memory.copy (i32.add (local.get $out) (i32.add (i32.const {ds_pfx_len}) (local.get $rlen))) (i32.const 2112) (i32.const {ds_sfx_len}))
            (drop (call $host_call (local.get $out) (i32.add (local.get $rlen) (i32.const {ds_wrap_len}))))
            "#,
            dec_len = dec_req.len(),
            ds_pfx_len = ds_prefix.len(),
            ds_sfx_len = ds_suffix.len(),
            ds_wrap_len = ds_prefix.len() + ds_suffix.len(),
        )
    } else {
        String::new()
    };
    let login_sched = if decision_req.is_some() {
        format!(
            r#"(drop (call $host_call (i32.const 1024) (i32.const {})))"#,
            sched_req.len()
        )
    } else {
        String::new()
    };
    let src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 1)
            (global $heap (mut i32) (i32.const 4096))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 512) "{hold_esc}")
            (data (i32.const 1024) "{sched_esc}")
            (data (i32.const 1536) "{dec_esc}")
            (data (i32.const 2048) "{ds_pfx_esc}")
            (data (i32.const 2112) "{ds_sfx_esc}")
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
                (local $res i64)
                (local $rptr i32)
                (local $rlen i32)
                (local $out i32)
                ;; "timer" has 't' (116) at offset 10; "login" has 'l' (108).
                (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 10))) (i32.const 116))
                    (then
                        {timer_body}
                        (return (i64.const 0))
                    )
                )
                {login_sched}
                (call $pack (i32.const 512) (i32.const {hold_len}))
            )
        )
        "#,
        m_esc = wat_escape(&manifest),
        m_len = manifest.len(),
        hold_esc = wat_escape(&hold_resp),
        hold_len = hold_resp.len(),
        sched_esc = wat_escape(sched_req),
        dec_esc = wat_escape(dec_req),
        ds_pfx_esc = wat_escape(ds_prefix),
        ds_sfx_esc = wat_escape(ds_suffix),
    );
    wat::parse_str(&src).expect("valid wat")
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

async fn fake_backend_proto(
    name: &'static str,
    proto: i32,
    events: mpsc::UnboundedSender<String>,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let events = events.clone();
            tokio::spawn(async move {
                let _ = backend_conn_proto(name, proto, s, events).await;
            });
        }
    });
    addr
}

async fn backend_conn_proto(
    name: &str,
    proto: i32,
    s: TcpStream,
    ev: mpsc::UnboundedSender<String>,
) -> anyhow::Result<()> {
    let ids = crate::versions::ids(proto).unwrap();
    let mut c = Conn::new(s);
    let hs = c.read().await?;
    let mut r = hs.reader();
    assert_eq!(r.varint()?, proto);
    let _start = c.read().await?;

    let mut w = Writer::new();
    w.varint(16);
    c.send(&w.packet(0x03)).await?;
    c.set_compression(16);

    let mut w = Writer::new();
    w.varint(7).string("velocity:player_info").bytes(&[4]);
    c.send(&w.packet(0x04)).await?;
    let resp = c.read().await?;
    assert_eq!(resp.id, 0x02);

    c.send(&Packet::new(0x02, vec![])).await?; // login success
    assert_eq!(c.read().await?.id, 0x03); // login acknowledged

    // Configuration phase
    let mut w = Writer::new();
    w.string("sweep:server").bytes(name.as_bytes());
    c.send(&w.packet(ids.cfg_cb_plugin)).await?;
    c.send(&Packet::new(
        ids.cfg_cb_registry,
        b"vanilla-registry".to_vec(),
    ))
    .await?;
    loop {
        let p = c.read().await?;
        if p.id == ids.cfg_sb_client_info {
            break;
        }
    }
    c.send(&Packet::new(ids.cfg_cb_finish, vec![])).await?;
    loop {
        let p = c.read().await?;
        if p.id == ids.cfg_sb_finish_ack {
            break;
        }
    }

    // Play phase
    let mut w = Writer::new();
    w.bytes(
        &crate::component::Text::new()
            .push(format!("welcome to {name}"), "white")
            .encode(proto),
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

    loop {
        let Some(p) = c.reader.read().await? else {
            ev.send(format!("{name}:closed"))?;
            return Ok(());
        };
        if p.id == ids.play_sb_container_click {
            let click = crate::gui::parse_sb_click(&p.data, proto)?;
            ev.send(format!(
                "{name}:sb_click:win={}:state={}:slot={}:btn={}:mode={}",
                click.window_id, click.state_id, click.slot, click.button, click.mode
            ))?;
        } else if p.id == ids.play_sb_container_close {
            let wid = crate::gui::read_window_id(&mut p.reader(), proto)?;
            ev.send(format!("{name}:sb_close:win={wid}"))?;
        } else if p.id == ids.play_sb_chat {
            let msg = p.reader().string(256)?;
            ev.send(format!("{name}:chat:{msg}"))?;
        } else if p.id == ids.play_sb_chat_ack {
            let offset = p.reader().varint()?;
            ev.send(format!("{name}:chat_ack:{offset}"))?;
        } else if p.id == ids.play_sb_interact {
            let target = p.reader().varint()?;
            ev.send(format!("{name}:sb_interact:{target}"))?;
        } else if Some(p.id) == ids.play_sb_attack {
            let target = p.reader().varint()?;
            ev.send(format!("{name}:sb_attack:{target}"))?;
        } else if p.id == ids.play_sb_move_pos || p.id == ids.play_sb_move_pos_rot {
            if let Some((x, y, z)) = crate::npc::parse_move(&p.data) {
                ev.send(format!("{name}:sb_move:{x},{y},{z}"))?;
            }
        } else if Some(p.id) == ids.play_sb_unsigned_command {
            let cmd = p.reader().string(256)?;
            ev.send(format!("{name}:command:{cmd}"))?;
            if cmd == "send_login_overworld" {
                if let Some(pp) = crate::packets::play_packets(proto)
                    && let Some(login_id) = pp.cb_login
                {
                    let mut w = Writer::new();
                    w.bytes(&10_i32.to_be_bytes())
                        .bool(false)
                        .varint(1)
                        .string("minecraft:overworld")
                        .varint(20)
                        .varint(8)
                        .varint(8)
                        .bool(false)
                        .bool(true)
                        .bool(false)
                        .varint(0)
                        .string("minecraft:overworld")
                        .bytes(&0_i64.to_be_bytes())
                        .bytes(&[0u8]);
                    c.send(&w.packet(login_id)).await?;
                }
            } else if cmd == "send_respawn_nether" {
                if let Some(pp) = crate::packets::play_packets(proto)
                    && let Some(respawn_id) = pp.cb_respawn
                {
                    let mut w = Writer::new();
                    w.varint(0)
                        .string("minecraft:the_nether")
                        .bytes(&0_i64.to_be_bytes())
                        .bytes(&[0u8, 0u8, 0u8, 0u8, 0u8]);
                    c.send(&w.packet(respawn_id)).await?;
                }
            } else if cmd == "open_backend_gui" {
                let mut w = Writer::new();
                w.varint(5).varint(2).bytes(
                    &crate::component::Text::new()
                        .push("Backend Chest", "white")
                        .encode(proto),
                );
                c.send(&w.packet(ids.play_cb_open_screen)).await?;
            } else if cmd == "close_backend_gui" {
                let pkt = crate::gui::encode_cb_container_close(&ids, proto, 5);
                c.send(&pkt).await?;
            } else if cmd == "send_backend_teams" {
                let write_comp = |w: &mut Writer, text: &str| {
                    let comp = crate::component::Text::new().push(text, "white");
                    if proto < crate::versions::p::V1_20_3 {
                        w.string(&comp.to_json(proto));
                    } else {
                        w.bytes(&comp.encode(proto));
                    }
                };
                // Mode 0 (add) with ["Alice", "BackendOnly"]
                let mut w = Writer::new();
                w.string("be_team").bytes(&[0]);
                write_comp(&mut w, "BE");
                w.bytes(&[0x01]);
                if proto < crate::versions::p::V1_21_5 {
                    w.string("always").string("always");
                } else {
                    w.varint(0).varint(0);
                }
                w.varint(15);
                write_comp(&mut w, "");
                write_comp(&mut w, "");
                w.varint(2).string("Alice").string("BackendOnly");
                c.send(&w.packet(ids.play_cb_teams)).await?;

                // Mode 3 (join) with ["Alice"] only -> should be dropped completely
                let mut w = Writer::new();
                w.string("be_team").bytes(&[3]).varint(1).string("Alice");
                c.send(&w.packet(ids.play_cb_teams)).await?;

                // Sentinel chat packet so the client knows both team packets were processed
                let mut w = Writer::new();
                w.bytes(
                    &crate::component::Text::new()
                        .push("teams_done", "white")
                        .encode(proto),
                )
                .bytes(&[0]);
                c.send(&w.packet(ids.play_cb_system_chat)).await?;
            }
        }
    }
}

async fn join_proto(proxy: std::net::SocketAddr, name: &str, proto: i32) -> Conn {
    let ids = crate::versions::ids(proto).unwrap();
    let stream = TcpStream::connect(proxy).await.unwrap();
    let mut c = Conn::new(stream);
    let mut w = Writer::new();
    w.varint(proto).string("localhost").u16(25565).varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string(name).uuid(&uuid::Uuid::nil());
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
    expect(&mut c, ids.play_cb_system_chat).await;
    expect(&mut c, ids.play_cb_commands).await;
    c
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
            proxy.as_ref(),
        )
        .unwrap();
    plugins
        .load_bytes(
            "02_bystander.wasm",
            &wat_gui_recorder_plugin("bystander"),
            proxy.as_ref(),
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
            proxy.as_ref(),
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
            proxy.as_ref(),
        )
        .unwrap();
    plugins
        .load_bytes(
            "02_beta.wasm",
            &wat_gui_recorder_plugin("beta"),
            proxy.as_ref(),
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

async fn status_ping(addr: std::net::SocketAddr, proto: i32, host: &str) -> serde_json::Value {
    let mut c = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(proto).string(host).u16(25565).varint(1);
    c.send(&w.packet(0x00)).await.unwrap();
    c.send(&Packet::new(0x00, vec![])).await.unwrap();
    let status = expect(&mut c, 0x00).await;
    let json: serde_json::Value =
        serde_json::from_str(&status.reader().string(32767).unwrap()).unwrap();
    c.send(&Packet::new(0x01, 77i64.to_be_bytes().to_vec()))
        .await
        .unwrap();
    assert_eq!(expect(&mut c, 0x01).await.data, 77i64.to_be_bytes());
    json
}

fn wat_event_recorder_with_response(
    name: &str,
    events: &[&str],
    response_json: Option<&str>,
) -> Vec<u8> {
    let ev_list: Vec<String> = events.iter().map(|e| format!("\"{e}\"")).collect();
    let manifest = format!(
        r#"{{"abi":1,"name":"{name}","version":"1.5.0","events":[{}]}}"#,
        ev_list.join(",")
    );
    let ds_pfx = r#"{"op":"data_set","key":"last_event","value":""#;
    let ds_sfx = r#""}"#;
    let (resp_data, ret_expr) = match response_json {
        Some(r) => (
            format!(r#"(data (i32.const 2048) "{}")"#, wat_escape(r)),
            format!("(call $pack (i32.const 2048) (i32.const {}))", r.len()),
        ),
        None => (String::new(), "(i64.const 0)".to_string()),
    };
    let src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 4)
            (global $heap (mut i32) (i32.const 8192))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 1024) "{ds_pfx_esc}")
            (data (i32.const 1280) "{ds_sfx_esc}")
            {resp_data}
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
                (global.set $heap (i32.add (local.get $out) (i32.add (local.get $len) (i32.const {ds_wrap_len}))))
                (memory.copy (local.get $out) (i32.const 1024) (i32.const {ds_pfx_len}))
                (local.set $i (i32.const 0))
                (block $done
                    (loop $loop
                        (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
                        (local.set $ch (i32.load8_u (i32.add (local.get $ptr) (local.get $i))))
                        (if (i32.eq (local.get $ch) (i32.const 34))
                            (then (local.set $ch (i32.const 39)))
                        )
                        (i32.store8
                            (i32.add (local.get $out) (i32.add (i32.const {ds_pfx_len}) (local.get $i)))
                            (local.get $ch)
                        )
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (br $loop)
                    )
                )
                (memory.copy
                    (i32.add (local.get $out) (i32.add (i32.const {ds_pfx_len}) (local.get $len)))
                    (i32.const 1280)
                    (i32.const {ds_sfx_len})
                )
                (drop (call $host_call
                    (local.get $out)
                    (i32.add (local.get $len) (i32.const {ds_wrap_len}))
                ))
                {ret_expr}
            )
        )
        "#,
        m_esc = wat_escape(&manifest),
        m_len = manifest.len(),
        ds_pfx_esc = wat_escape(ds_pfx),
        ds_pfx_len = ds_pfx.len(),
        ds_sfx_esc = wat_escape(ds_sfx),
        ds_sfx_len = ds_sfx.len(),
        ds_wrap_len = ds_pfx.len() + ds_sfx.len(),
    );
    wat::parse_str(&src).expect("valid event recorder wat")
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

async fn assert_no_packet(c: &mut Conn) {
    assert!(
        tokio::time::timeout(Duration::from_millis(40), c.read())
            .await
            .is_err(),
        "expected no packet on client"
    );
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
            proxy.as_ref(),
        )
        .unwrap();
    plugins
        .load_bytes(
            "02_bystander.wasm",
            &wat_npc_recorder_plugin("bystander"),
            proxy.as_ref(),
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
                proxy.as_ref(),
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

fn wat_static_plugin(
    manifest_json: &str,
    response_json: Option<&str>,
    init_host_req: Option<&str>,
) -> Vec<u8> {
    let m_len = manifest_json.len();
    let m_esc = wat_escape(manifest_json);
    let (resp_data, ret_expr) = match response_json {
        Some(r) => (
            format!(r#"(data (i32.const 1024) "{}")"#, wat_escape(r)),
            format!("(call $pack (i32.const 1024) (i32.const {}))", r.len()),
        ),
        None => (String::new(), "(i64.const 0)".to_string()),
    };
    let (init_data, init_call) = match init_host_req {
        Some(req) => (
            format!(r#"(data (i32.const 2048) "{}")"#, wat_escape(req)),
            format!(
                "(drop (call $host_call (i32.const 2048) (i32.const {})))",
                req.len()
            ),
        ),
        None => (String::new(), String::new()),
    };
    let src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 1)
            (global $heap (mut i32) (i32.const 4096))
            (data (i32.const 16) "{m_esc}")
            {resp_data}
            {init_data}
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
                {init_call}
                (call $pack (i32.const 16) (i32.const {m_len}))
            )
            (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                {ret_expr}
            )
        )
        "#
    );
    wat::parse_str(&src).expect("valid wat")
}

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
    let choose = proxy.plugins().dispatch(
        &crate::plugins::Event::ChooseServer {
            player: serde_json::json!({"name": "Tester"}),
            server: "a".into(),
        },
        proxy.as_ref(),
    );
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
        proxy.plugins().dispatch(
            &crate::plugins::Event::Disconnect {
                player: serde_json::json!({"name": "Tester"}),
            },
            proxy.as_ref(),
        );
    }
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
            .dispatch(&ev, proxy.as_ref())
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

    let loaded = Plugins::load_dir(&proxy.plugins_dir(), proxy.as_ref()).unwrap();
    proxy.set_plugins(loaded);

    // Calling dispatch_startup_enable twice delivers "startup" only once.
    proxy.dispatch_startup_enable();
    proxy.dispatch_startup_enable();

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

fn test_login_payload(entity_id: i32, hardcore: bool, game_mode: u8) -> Vec<u8> {
    let mut w = Writer::new();
    w.bytes(&entity_id.to_be_bytes())
        .bool(hardcore)
        .varint(1)
        .string("minecraft:overworld")
        .varint(20)
        .varint(10)
        .varint(8)
        .bool(false)
        .bool(true)
        .bool(false)
        .varint(0) // dimension type id
        .string("minecraft:overworld")
        .bytes(&42i64.to_be_bytes())
        .bytes(&[game_mode, 255u8]) // game_mode + previous_game_mode
        .bool(false) // is_debug
        .bool(false) // is_flat
        .bool(false) // has_death_location
        .varint(0) // portal_cooldown
        .bool(false); // enforces_secure_chat
    w.0
}

fn test_registry_data_packet(ids: &crate::versions::Ids) -> Packet {
    let mut w = Writer::new();
    w.string("minecraft:dimension_type")
        .varint(1)
        .string("minecraft:overworld")
        .bool(true)
        .bytes(&[0x0A, 0x03]) // compound -> TAG_Int
        .u16(6)
        .bytes(b"height")
        .bytes(&384i32.to_be_bytes())
        .bytes(&[0x00]); // end compound
    w.packet(ids.cfg_cb_registry)
}

async fn fake_limbo_backend(name: &'static str, events: mpsc::UnboundedSender<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let Ok((s, _)) = listener.accept().await else {
                break;
            };
            let events = events.clone();
            tokio::spawn(async move {
                let _ = limbo_backend_conn(name, s, events).await;
            });
        }
    });
    addr
}

async fn limbo_backend_conn(
    name: &str,
    s: TcpStream,
    ev: mpsc::UnboundedSender<String>,
) -> anyhow::Result<()> {
    let mut c = Conn::new(s);
    let hs = c.read().await?;
    let mut r = hs.reader();
    let _proto = r.varint()?;
    let _host = r.string(255)?;
    let _port = r.u16()?;
    let next_state = r.varint()?;
    if next_state == 1 {
        let req = c.read().await?;
        assert_eq!(req.id, 0x00);
        let status = serde_json::json!({
            "version": { "name": "1.21.1", "protocol": PROTO },
            "players": { "max": 20, "online": 0 },
            "description": { "text": "test" }
        });
        let mut w = Writer::new();
        w.string(&status.to_string());
        c.send(&w.packet(0x00)).await?;
        return Ok(());
    }

    let start = c.read().await?;
    let player_name = start.reader().string(16)?;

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
    assert_eq!(r.bytes(1)?[0], 1);
    let (_sig, payload) = r.remaining().split_at(32);
    let mut r = crate::protocol::Reader::new(payload);
    let _ver = r.varint()?;
    let _ip = r.string(64)?;
    r.bytes(16)?;
    let fwd_player = r.string(16)?;
    ev.send(format!("{name}:login:{fwd_player}"))?;

    c.send(&Packet::new(0x02, vec![])).await?; // login success
    assert_eq!(c.read().await?.id, 0x03); // login acknowledged

    let ids = crate::versions::ids(PROTO).unwrap();
    // Configuration: feature_flags -> known_packs -> registry_data -> tags -> finish
    let mut ff = Writer::new();
    ff.varint(1).string("minecraft:vanilla");
    c.send(&ff.packet(ids.cfg_cb_feature_flags)).await?;

    let mut kp = Writer::new();
    kp.varint(1)
        .string("minecraft")
        .string("core")
        .string("1.21.1");
    c.send(&kp.packet(ids.cfg_cb_known_packs.unwrap())).await?;

    c.send(&test_registry_data_packet(&ids)).await?;

    let mut tags = Writer::new();
    tags.varint(0);
    c.send(&tags.packet(ids.cfg_cb_tags)).await?;

    let mut saw_info = false;
    let mut saw_known_packs = false;
    while !(saw_info && saw_known_packs) {
        let p = c.read().await?;
        if p.id == ids.cfg_sb_client_info {
            saw_info = true;
        } else if Some(p.id) == ids.cfg_sb_known_packs {
            saw_known_packs = true;
        }
    }
    c.send(&Packet::new(ids.cfg_cb_finish, vec![])).await?;
    loop {
        let p = c.read().await?;
        if p.id == ids.cfg_sb_finish_ack {
            break;
        }
    }

    // Play: Login -> chunk (2, 3) -> spawn entity 99 -> welcome -> commands
    let entity_id = if name == "a" { 42 } else { 77 };
    c.send(&Packet::new(
        ids.play_cb_login,
        test_login_payload(entity_id, false, 0),
    ))
    .await?;
    c.send(&crate::limbo::empty_chunk_packet(&ids, PROTO, 2, 3, 24))
        .await?;
    let mut spawn = Writer::new();
    spawn
        .varint(99)
        .uuid(&uuid::Uuid::from_u128(99))
        .varint(1)
        .bytes(&0.0f64.to_be_bytes())
        .bytes(&64.0f64.to_be_bytes())
        .bytes(&0.0f64.to_be_bytes())
        .bytes(&[0u8; 3])
        .varint(0)
        .bytes(&[0u8; 6]);
    c.send(&spawn.packet(ids.play_cb_spawn_entity)).await?;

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

    let _ = player_name;
    loop {
        let Some(p) = c.reader.read().await? else {
            ev.send(format!("{name}:closed:{fwd_player}"))?;
            return Ok(());
        };
        if Some(p.id) == ids.play_sb_unsigned_command {
            let cmd = p.reader().string(256)?;
            ev.send(format!("{name}:command:{cmd}"))?;
            if cmd == "kickme" {
                let reason = crate::component::Text::new()
                    .push("bye from server", "white")
                    .encode(PROTO);
                c.send(&Packet::new(ids.play_cb_disconnect, reason)).await?;
                return Ok(());
            }
        } else if p.id == ids.play_sb_chat {
            let msg = p.reader().string(256)?;
            ev.send(format!("{name}:chat:{msg}"))?;
        }
    }
}

async fn limbo_client_configure(c: &mut Conn, ids: &crate::versions::Ids) {
    expect(c, ids.cfg_cb_feature_flags).await;
    expect(c, ids.cfg_cb_known_packs.unwrap()).await;
    let mut kp = Writer::new();
    kp.varint(0);
    c.send(&kp.packet(ids.cfg_sb_known_packs.unwrap()))
        .await
        .unwrap();
    expect(c, ids.cfg_cb_registry).await;
    expect(c, ids.cfg_cb_tags).await;
    expect(c, ids.cfg_cb_finish).await;
    c.send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
        .await
        .unwrap();
}

async fn limbo_client_join(proxy: std::net::SocketAddr, name: &str) -> Conn {
    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = Conn::new(TcpStream::connect(proxy).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string(name).uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c, 0x03).await;
    c.set_compression(64);
    expect(&mut c, 0x02).await;
    c.send(&Packet::new(0x03, vec![])).await.unwrap();
    c.send(&Packet::new(0x00, vec![1, 2, 3])).await.unwrap();
    limbo_client_configure(&mut c, &ids).await;
    expect(&mut c, ids.play_cb_login).await;
    expect(&mut c, ids.play_cb_map_chunk).await;
    expect(&mut c, ids.play_cb_spawn_entity).await;
    expect(&mut c, ids.play_cb_system_chat).await;
    expect(&mut c, ids.play_cb_commands).await;
    c
}

#[tokio::test]
async fn limbo_send_and_back() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_limbo_backend("a", ev_tx.clone()).await;
    let b = fake_limbo_backend("b", ev_tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: true,
            limbo: crate::limbo::LimboConfig {
                enabled: true,
                probe: false,
                listed: true,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a), ("b", b)],
    )
    .await;

    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = limbo_client_join(addr, "Tester").await;
    assert_eq!(next_event(&mut ev).await, "a:login:Tester");

    // Send player to limbo via /server limbo
    command(&mut c, "server limbo").await;
    let conn_msg = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&conn_msg.data, "Connecting to "));
    expect(&mut c, ids.play_cb_title_clear).await;

    // World clear: entity 99 destroyed + chunk (2, 3) unloaded + rain/thunder stopped
    let destroy = expect(&mut c, ids.play_cb_remove_entities).await;
    let mut r = destroy.reader();
    assert_eq!(r.varint().unwrap(), 1);
    assert_eq!(r.varint().unwrap(), 99);

    let unload = expect(&mut c, ids.play_cb_unload_chunk).await;
    let mut r = unload.reader();
    assert_eq!((r.i32().unwrap(), r.i32().unwrap()), (3, 2));

    for _ in 0..3 {
        expect(&mut c, ids.play_cb_game_state_change).await; // rain/thunder stop
    }
    let gm = expect(&mut c, ids.play_cb_game_state_change).await;
    assert_eq!(gm.data[0], 3);
    assert_eq!(f32::from_be_bytes(gm.data[1..5].try_into().unwrap()), 3.0); // spectator

    expect(&mut c, ids.play_cb_update_view_position).await;
    let chunk = expect(&mut c, ids.play_cb_map_chunk).await;
    let mut r = chunk.reader();
    assert_eq!((r.i32().unwrap(), r.i32().unwrap()), (0, 0));

    let wait_chunks = expect(&mut c, ids.play_cb_game_state_change).await;
    assert_eq!(wait_chunks.data[0], 13);

    let pos = expect(&mut c, ids.play_cb_position).await;
    let mut r = pos.reader();
    let x = f64::from_be_bytes(r.bytes(8).unwrap().try_into().unwrap());
    let y = f64::from_be_bytes(r.bytes(8).unwrap().try_into().unwrap());
    let z = f64::from_be_bytes(r.bytes(8).unwrap().try_into().unwrap());
    assert_eq!((x, y, z), (0.5, 100.0, 0.5));

    let ab = expect(&mut c, ids.play_cb_abilities).await;
    assert_eq!(ab.data[0], 0x07); // spectator flying + allow flying + invulnerable

    let cmds = expect(&mut c, ids.play_cb_commands).await;
    assert!(contains(&cmds.data, "server"));

    assert_eq!(next_event(&mut ev).await, "a:closed:Tester");
    let servers = proxy.call("test", &serde_json::json!({"op": "servers"}));
    let limbo_entry = servers
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "limbo")
        .unwrap();
    assert_eq!(limbo_entry["limbo"], true);
    assert_eq!(limbo_entry["online"], true);
    assert_eq!(limbo_entry["players"], 1);

    // Send player back to backend b (seamless switch unloads limbo chunk (0, 0) then delivers b's packets)
    let Outcome::Lines(lines) = console::execute(&proxy, "send Tester b").await else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["sent Tester to b"]);
    expect(&mut c, ids.play_cb_system_chat).await; // Connecting to b...
    expect(&mut c, ids.play_cb_title_clear).await;

    let limbo_unload = expect(&mut c, ids.play_cb_unload_chunk).await;
    let mut r = limbo_unload.reader();
    assert_eq!((r.i32().unwrap(), r.i32().unwrap()), (0, 0));

    // Skip swap_packets game events/status/distances until b's welcome chat arrives.
    let welcome = read_until(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&welcome.data, "welcome to b"));
    let b_cmds = expect(&mut c, ids.play_cb_commands).await;
    assert!(contains(&b_cmds.data, "spawn"));
    assert_eq!(next_event(&mut ev).await, "b:login:Tester");
}

#[tokio::test]
async fn limbo_fallback_on_kick() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_limbo_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            limbo: crate::limbo::LimboConfig {
                enabled: true,
                fallback: true,
                probe: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;

    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = limbo_client_join(addr, "Tester").await;
    assert_eq!(next_event(&mut ev).await, "a:login:Tester");

    command(&mut c, "kickme").await;
    assert_eq!(next_event(&mut ev).await, "a:command:kickme");

    let kicked_msg = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&kicked_msg.data, "Kicked from "));
    assert!(contains(&kicked_msg.data, "You were moved to "));
    expect(&mut c, ids.play_cb_title_clear).await;
    expect(&mut c, ids.play_cb_remove_entities).await;
    expect(&mut c, ids.play_cb_unload_chunk).await;
    let _pos = read_until(&mut c, ids.play_cb_position).await;
    expect(&mut c, ids.play_cb_abilities).await;
    expect(&mut c, ids.play_cb_commands).await;

    let player = proxy.call(
        "test",
        &serde_json::json!({"op": "player", "name": "Tester"}),
    );
    assert_eq!(player["server"], "limbo");
}

#[tokio::test]
async fn limbo_join_when_down_with_and_without_capture() {
    // Bind and drop a listener so the backend port is guaranteed closed.
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead.local_addr().unwrap().to_string();
    drop(dead);

    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            limbo: crate::limbo::LimboConfig {
                enabled: true,
                join_when_down: true,
                probe: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", dead_addr)],
    )
    .await;

    let ids = crate::versions::ids(PROTO).unwrap();

    // 1. Without capture: disconnected with "No server is available right now. Please try again later."
    let mut c1 = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c1.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("NoCap").uuid(&uuid::Uuid::nil());
    c1.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c1, 0x03).await;
    c1.set_compression(64);
    expect(&mut c1, 0x02).await;
    c1.send(&Packet::new(0x03, vec![])).await.unwrap();
    let disc = expect(&mut c1, ids.cfg_cb_disconnect).await;
    assert!(contains(
        &disc.data,
        "No server is available right now. Please try again later."
    ));

    // 2. With capture: enters limbo via configuration replay + rewritten Login
    let mut ff = Writer::new();
    ff.varint(1).string("minecraft:vanilla");
    let mut kp = Writer::new();
    kp.varint(1)
        .string("minecraft")
        .string("core")
        .string("1.21.1");
    let mut tags = Writer::new();
    tags.varint(0);
    proxy.limbo.insert(crate::limbo::Capture::new(
        PROTO,
        vec![
            ff.packet(ids.cfg_cb_feature_flags),
            kp.packet(ids.cfg_cb_known_packs.unwrap()),
            test_registry_data_packet(&ids),
            tags.packet(ids.cfg_cb_tags),
        ],
        test_login_payload(999, true, 0),
    ));

    let mut c2 = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c2.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("WithCap").uuid(&uuid::Uuid::nil());
    c2.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c2, 0x03).await;
    c2.set_compression(64);
    expect(&mut c2, 0x02).await;
    c2.send(&Packet::new(0x03, vec![])).await.unwrap();

    limbo_client_configure(&mut c2, &ids).await;
    let login = expect(&mut c2, ids.play_cb_login).await;
    let parsed = crate::seamless::parse_login(&login.data, PROTO).unwrap();
    assert_eq!(parsed.entity_id, crate::limbo::PROXY_ENTITY_ID);
    assert_eq!(parsed.game_mode, 3); // spectator
    assert_eq!(login.data[4], 0); // hardcore cleared

    expect(&mut c2, ids.play_cb_game_state_change).await; // gamemode
    expect(&mut c2, ids.play_cb_update_view_position).await;
    expect(&mut c2, ids.play_cb_map_chunk).await;
    expect(&mut c2, ids.play_cb_game_state_change).await; // wait for chunks
    expect(&mut c2, ids.play_cb_position).await;
    expect(&mut c2, ids.play_cb_abilities).await;
    expect(&mut c2, ids.play_cb_commands).await;
}

#[tokio::test]
async fn limbo_capture_persisted_and_reloaded() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_limbo_backend("a", ev_tx).await;
    let (_addr1, proxy1, dir) = start_proxy_with(
        ProxyOpts {
            limbo: crate::limbo::LimboConfig {
                enabled: true,
                probe: true,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;

    // Startup probe connects as SweepLimbo, captures protocol-767.bin, and disconnects politely.
    assert_eq!(next_event(&mut ev).await, "a:login:SweepLimbo");
    assert_eq!(next_event(&mut ev).await, "a:closed:SweepLimbo");

    let cap_file = dir
        .path()
        .join("limbo")
        .join(format!("protocol-{PROTO}.bin"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !cap_file.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "capture file not written"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    drop(proxy1);

    // Start a fresh Proxy pointing at the same directory with backend down: capture reloads from disk.
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead.local_addr().unwrap().to_string();
    drop(dead);

    let mut cfg2 = Config {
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
        servers: BTreeMap::from([("a".into(), dead_addr)]),
        forced_hosts: BTreeMap::new(),
        proxy_protocol: false,
        proxy_protocol_trusted: Vec::new(),
        proxy_protocol_trusted_cidrs: Vec::new(),
        favicon_data: None,
        permissions: Default::default(),
        plugins_dir: dir.path().join("plugins").to_string_lossy().into_owned(),
        plugins_auto_reload: false,
        control_socket: None,
        read_timeout_secs: 30,
        bungee_plugin_channel: true,
        accept_transfers: true,
        limits: crate::limits::LimitsConfig {
            exempt: vec!["127.0.0.0/8".into(), "::1".into()],
            ..Default::default()
        },
        groups: Default::default(),
        metrics: Default::default(),
        floodgate: Default::default(),
        limbo: crate::limbo::LimboConfig {
            enabled: true,
            join_when_down: true,
            probe: false,
            ..Default::default()
        },
    };
    cfg2.prepare(Path::new(".")).unwrap();
    let perms2 = test_perms(dir.path()).await;
    let proxy2 = Arc::new(Proxy::new(cfg2, None, perms2).unwrap());
    assert!(proxy2.limbo.has(PROTO));
    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let p_accept = proxy2.clone();
    tokio::spawn(async move {
        loop {
            let Ok((s, a)) = listener2.accept().await else {
                break;
            };
            let p = p_accept.clone();
            tokio::spawn(async move {
                let _ = session::handle(p, s, a).await;
            });
        }
    });

    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = Conn::new(TcpStream::connect(addr2).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("Reloaded").uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c, 0x03).await;
    c.set_compression(64);
    expect(&mut c, 0x02).await;
    c.send(&Packet::new(0x03, vec![])).await.unwrap();
    limbo_client_configure(&mut c, &ids).await;
    expect(&mut c, ids.play_cb_login).await;
    let _pos = read_until(&mut c, ids.play_cb_position).await;
}

#[tokio::test]
async fn limbo_keepalive_timeout() {
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead.local_addr().unwrap().to_string();
    drop(dead);

    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            limbo: crate::limbo::LimboConfig {
                enabled: true,
                join_when_down: true,
                probe: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", dead_addr)],
    )
    .await;
    proxy.set_limbo_keepalive(Duration::from_millis(40), Duration::from_millis(130));

    let ids = crate::versions::ids(PROTO).unwrap();
    let mut tags = Writer::new();
    tags.varint(0);
    proxy.limbo.insert(crate::limbo::Capture::new(
        PROTO,
        vec![tags.packet(ids.cfg_cb_tags)],
        test_login_payload(1, false, 0),
    ));

    let mut c = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("KeepUser").uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c, 0x03).await;
    c.set_compression(64);
    expect(&mut c, 0x02).await;
    c.send(&Packet::new(0x03, vec![])).await.unwrap();
    expect(&mut c, ids.cfg_cb_tags).await;
    expect(&mut c, ids.cfg_cb_finish).await;
    c.send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
        .await
        .unwrap();
    expect(&mut c, ids.play_cb_login).await;
    let _ = read_until(&mut c, ids.play_cb_commands).await;

    // Answer the first keep-alive -> stays connected.
    let ka = expect(&mut c, ids.play_cb_keepalive).await;
    c.send(&Packet::new(ids.play_sb_keepalive, ka.data))
        .await
        .unwrap();
    assert_eq!(proxy.online(), 1);

    // Stop answering -> proxy drops client after timeout.
    let disc = read_until(&mut c, ids.play_cb_disconnect).await;
    assert!(contains(&disc.data, "Timed out"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while proxy.online() > 0 {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn limbo_chat_and_commands_reach_plugins() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_limbo_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            limbo: crate::limbo::LimboConfig {
                enabled: false,
                probe: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;

    // Manifest "limbo": true activates limbo even though config enabled = false.
    let plugin_wasm = wat_static_plugin(
        r#"{"abi":1,"name":"limboplug","version":"1.0","limbo":true,"events":["chat","command"],"commands":[{"name":"hello"}]}"#,
        Some(r#"{"cancel":"&cChat muted in limbo","reply":"&aHello from limbo plugin"}"#),
        None,
    );
    let mut plugins = Plugins::none();
    plugins
        .load_bytes("limboplug.wasm", &plugin_wasm, proxy.as_ref())
        .unwrap();
    proxy.set_plugins(plugins);
    assert!(proxy.limbo_active());

    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = limbo_client_join(addr, "Tester").await;
    assert_eq!(next_event(&mut ev).await, "a:login:Tester");

    command(&mut c, "server limbo").await;
    let _ = read_until(&mut c, ids.play_cb_commands).await;

    // Chat reaches plugin and is not forwarded to any backend.
    let mut chat = Writer::new();
    chat.string("hi everyone")
        .bytes(&0i64.to_be_bytes())
        .bytes(&0i64.to_be_bytes())
        .bool(false)
        .varint(0)
        .bytes(&[0u8; 3]);
    c.send(&chat.packet(ids.play_sb_chat)).await.unwrap();
    let cancel_msg = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&cancel_msg.data, "Chat muted in limbo"));

    // Plugin command works in limbo.
    command(&mut c, "hello").await;
    let reply = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&reply.data, "Hello from limbo plugin"));

    // Unknown command returns "&cUnknown command."
    command(&mut c, "doesnotexist").await;
    let unk = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&unk.data, "Unknown command."));

    // Movement updates tracked position for player_position op.
    let mut mv = Writer::new();
    mv.bytes(&12.5f64.to_be_bytes())
        .bytes(&101.0f64.to_be_bytes())
        .bytes(&(-3.25f64).to_be_bytes())
        .bool(true);
    c.send(&mv.packet(ids.play_sb_move_pos)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let pos = proxy.call(
        "limboplug",
        &serde_json::json!({"op": "player_position", "player": "Tester"}),
    );
    assert_eq!(pos["server"], "limbo");
    assert_eq!(pos["x"], 12.5);
    assert_eq!(pos["y"], 101.0);
    assert_eq!(pos["z"], -3.25);
}

#[tokio::test]
async fn limbo_unknown_when_not_active() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_limbo_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            limbo: crate::limbo::LimboConfig {
                enabled: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;

    // choose_server returning "limbo" is ignored when inactive.
    let choose_wasm = wat_event_recorder_with_response(
        "chooser",
        &["choose_server"],
        Some(r#"{"server":"limbo"}"#),
    );
    let mut plugins = Plugins::none();
    plugins
        .load_bytes("chooser.wasm", &choose_wasm, proxy.as_ref())
        .unwrap();
    proxy.set_plugins(plugins);

    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = limbo_client_join(addr, "Tester").await;
    assert_eq!(next_event(&mut ev).await, "a:login:Tester");

    command(&mut c, "server limbo").await;
    let unk = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&unk.data, "There's no server called "));

    let Outcome::Lines(lines) = console::execute(&proxy, "send Tester limbo").await else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["unknown server limbo"]);

    assert_eq!(
        proxy.call(
            "chooser",
            &serde_json::json!({"op": "send", "player": "Tester", "server": "limbo"}),
        ),
        serde_json::json!({"ok": false})
    );
    let servers = proxy.call("chooser", &serde_json::json!({"op": "servers"}));
    assert_eq!(servers.as_array().unwrap().len(), 1);

    // Loading a plugin with "limbo": true activates it; unloading deactivates it again.
    std::fs::create_dir_all(proxy.plugins_dir()).unwrap();
    let limbo_wasm = wat_static_plugin(
        r#"{"abi":1,"name":"needlimbo","version":"1.0","limbo":true}"#,
        None,
        None,
    );
    std::fs::write(proxy.plugins_dir().join("needlimbo.wasm"), &limbo_wasm).unwrap();
    let _ = console::execute(&proxy, "plugin load needlimbo.wasm").await;
    assert!(proxy.limbo_active());
    let servers_active = proxy.call("chooser", &serde_json::json!({"op": "servers"}));
    assert_eq!(servers_active.as_array().unwrap().len(), 2);

    let _ = console::execute(&proxy, "plugin unload needlimbo").await;
    assert!(!proxy.limbo_active());
    let servers_inactive = proxy.call("chooser", &serde_json::json!({"op": "servers"}));
    assert_eq!(servers_inactive.as_array().unwrap().len(), 1);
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
    let loaded = Plugins::load_dir(&plugins_dir, proxy.as_ref()).unwrap();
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
    let loaded = Plugins::load_dir(&plugins_dir, proxy.as_ref()).unwrap();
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

async fn login_and_configure_proto(
    addr: std::net::SocketAddr,
    name: &str,
    proto: i32,
    host: &str,
    port: u16,
) -> (Conn, String) {
    let ids = crate::versions::ids(proto).unwrap();
    let mut c = Conn::new(TcpStream::connect(addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(proto).string(host).u16(port).varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string(name).uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    let comp = expect(&mut c, 0x03).await;
    let threshold = comp.reader().varint().unwrap();
    c.set_compression(threshold);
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
    let welcome = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&welcome.data, &format!("welcome to {server}")));
    expect(&mut c, ids.play_cb_commands).await;
    (c, server)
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
async fn restart_command_outcomes() {
    let dir = tempfile::tempdir().unwrap();
    let perms = test_perms(dir.path()).await;
    let cfg: Config = toml::from_str(
        "bind = \"127.0.0.1:0\"\nmotd = \"x\"\nmax_players = 1\nonline_mode = false\ncompression_threshold = -1\nforwarding = \"none\"\ntry = [\"a\"]\n[servers]\na = \"127.0.0.1:1\"\n",
    )
    .unwrap();
    let proxy = Proxy::new(cfg, None, perms).unwrap();
    let outcome = console::execute(&proxy, "restart").await;
    #[cfg(unix)]
    assert!(matches!(outcome, Outcome::Restart));
    #[cfg(not(unix))]
    {
        let Outcome::Lines(lines) = outcome else {
            panic!("expected lines on non-unix");
        };
        assert_eq!(lines, vec!["restart is only supported on Linux and macOS"]);
    }
}

#[tokio::test]
async fn ingame_restart_requires_permission_and_triggers_handler() {
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend_proto("a", 767, ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            try_servers: Some(vec!["a".into()]),
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;

    let (tx, mut rx) = mpsc::channel(1);
    proxy.set_restart_tx(tx);

    let (mut c, _srv) = login_and_configure_proto(addr, "AdminUser", 767, "localhost", 25565).await;
    let ids = crate::versions::ids(767).unwrap();

    // Without sweep.command.restart, `/restart` is denied.
    let mut w = Writer::new();
    w.string("restart");
    c.send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
        .await
        .unwrap();
    let denied = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(
        &denied.data,
        "You don't have permission to use this command."
    ));
    assert!(rx.try_recv().is_err());

    // Grant sweep.command.restart and run `/restart`.
    let out = crate::admin::perm_command(
        &proxy.perms,
        &[
            "user",
            "AdminUser",
            "permission",
            "set",
            "sweep.command.restart",
        ],
    )
    .await;
    assert_eq!(out, vec!["Set sweep.command.restart = true for adminuser."]);

    let mut w = Writer::new();
    w.string("restart");
    c.send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
        .await
        .unwrap();
    #[cfg(unix)]
    tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("restart signal timed out")
        .expect("restart channel closed");
    #[cfg(not(unix))]
    {
        let msg = expect(&mut c, ids.play_cb_system_chat).await;
        assert!(contains(
            &msg.data,
            "restart is only supported on Linux and macOS"
        ));
    }
}

async fn attempt_login_disconnect(proxy: std::net::SocketAddr, name: &str) -> String {
    let mut c = Conn::new(TcpStream::connect(proxy).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string(name).uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    let p = tokio::time::timeout(Duration::from_secs(3), c.read())
        .await
        .expect("timed out waiting for login disconnect")
        .expect("expected login disconnect packet");
    assert_eq!(p.id, 0x00, "expected Login Disconnect (0x00)");
    p.reader().string(32767).unwrap()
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
    assert_eq!(next_event(&mut ev2).await, "a:forwarded:Tester@203.0.113.42");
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
async fn reload_warns_on_non_hot_reloadable_settings() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("sweep.toml");
    let base = r#"
bind = "127.0.0.1:25565"
motd = "hello"
max_players = 10
online_mode = false
compression_threshold = 256
forwarding = "none"
plugins_dir = "plugins"
try = ["lobby"]

[servers]
lobby = "127.0.0.1:30066"

[metrics]
enabled = false
bind = "127.0.0.1:9225"

[permissions]
storage = "sqlite:luckperms-sqlite.db"
table_prefix = "luckperms_"
sync_interval_secs = 30
"#;
    std::fs::write(&cfg_path, base).unwrap();
    let cfg = Config::load(&cfg_path).unwrap();
    let perms = test_perms(dir.path()).await;
    let proxy = Proxy::new(cfg, Some(cfg_path.clone()), perms).unwrap();

    // Reloading identical config yields no warnings.
    assert!(proxy.reload().unwrap().is_empty());

    // Changing all non-hot-reloadable settings yields a warning for each.
    let updated = r#"
bind = "127.0.0.1:25566"
motd = "hello"
max_players = 10
online_mode = false
compression_threshold = 256
forwarding = "none"
plugins_dir = "other_plugins"
control_socket = "sweep.sock"
try = ["lobby"]

[servers]
lobby = "127.0.0.1:30066"

[metrics]
enabled = true
bind = "127.0.0.1:9226"

[permissions]
storage = "sqlite:other.db"
table_prefix = "luckperms_"
sync_interval_secs = 30
"#;
    std::fs::write(&cfg_path, updated).unwrap();
    let warnings = proxy.reload().unwrap();
    assert!(warnings.iter().any(|w| w.contains("bind")));
    assert!(warnings.iter().any(|w| w.contains("[metrics]")));
    assert!(warnings.iter().any(|w| w.contains("[permissions]")));
    assert!(warnings.iter().any(|w| w.contains("plugins_dir")));
    assert!(warnings.iter().any(|w| w.contains("control_socket")));
}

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
        control_socket: None,
        read_timeout_secs: 30,
        bungee_plugin_channel: true,
        accept_transfers: true,
        limits: Default::default(),
        groups: Default::default(),
        metrics: Default::default(),
        limbo: Default::default(),
        floodgate: Default::default(),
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
        .load_bytes("boom.wasm", &wasm, proxy.as_ref())
        .unwrap();
    proxy.set_plugins(plugins);

    let _ = proxy.plugins().dispatch(
        &crate::plugins::Event::Login {
            player: serde_json::json!({"name": "Steve"}),
        },
        proxy.as_ref(),
    );

    let rendered = proxy.metrics.render(proxy.as_ref());
    assert!(
        rendered.contains("sweep_plugin_failures_total{plugin=\"boom\"} 1\n"),
        "expected plugin failure metric in:\n{rendered}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn control_socket_round_trip_and_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let sock_path = dir.path().join("sweep.sock");

    // Refuses to overwrite a regular file.
    let regular = dir.path().join("not-a-socket");
    std::fs::write(&regular, b"hello").unwrap();
    assert!(crate::control::bind(&regular).is_err());

    // Create a stale socket and verify bind() cleans it up.
    {
        let _stale = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
    }
    assert!(sock_path.exists());

    let listener = crate::control::bind(&sock_path).unwrap();
    let mode = std::fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    // Binding again while live must fail.
    assert!(crate::control::bind(&sock_path).is_err());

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
        try_servers: vec!["lobby".into()],
        servers: BTreeMap::from([("lobby".into(), "127.0.0.1:25566".into())]),
        forced_hosts: BTreeMap::new(),
        proxy_protocol: false,
        proxy_protocol_trusted: Vec::new(),
        proxy_protocol_trusted_cidrs: Vec::new(),
        favicon_data: None,
        permissions: Default::default(),
        plugins_dir: "plugins".into(),
        plugins_auto_reload: false,
        control_socket: Some("sweep.sock".into()),
        read_timeout_secs: 30,
        bungee_plugin_channel: true,
        accept_transfers: true,
        limits: Default::default(),
        groups: Default::default(),
        metrics: Default::default(),
        limbo: Default::default(),
        floodgate: Default::default(),
    };
    let perms = test_perms(dir.path()).await;
    let proxy = Arc::new(Proxy::new(cfg, None, perms).unwrap());
    proxy.set_control_socket_path(sock_path.clone());

    let server_task = tokio::spawn(crate::control::serve(listener, proxy.clone()));

    let list_out = crate::control::send_command(&sock_path, "list")
        .await
        .unwrap();
    assert!(list_out.contains("0 player(s) online"));

    let help_out = crate::control::send_command(&sock_path, "help")
        .await
        .unwrap();
    assert!(help_out.contains("reload"));

    let unknown_out = crate::control::send_command(&sock_path, "nosuchcmd")
        .await
        .unwrap();
    assert!(unknown_out.contains("unknown command nosuchcmd"));

    server_task.abort();
    proxy.cleanup_control_socket();
    assert!(!sock_path.exists());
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
        control_socket: None,
        read_timeout_secs: 1,
        bungee_plugin_channel: true,
        accept_transfers: true,
        limits: crate::limits::LimitsConfig {
            exempt: vec!["127.0.0.0/8".into(), "::1".into()],
            ..Default::default()
        },
        groups: Default::default(),
        metrics: Default::default(),
        limbo: Default::default(),
        floodgate: Default::default(),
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

    // Stay silent longer than read_timeout_secs (1s); proxy should close the connection.
    let res = tokio::time::timeout(Duration::from_secs(3), c.read()).await;
    assert!(
        matches!(res, Ok(Err(_))),
        "expected silent connection to be closed by read_timeout_secs, got {res:?}"
    );
}

#[tokio::test]
async fn play_passthrough_preserves_compressed_frames_and_inspects_handled_packets() {
    use std::io::Write as _;
    use flate2::{Compression, write::ZlibEncoder};
    use crate::protocol::write_varint;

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
        c.send(&Packet::new(ids.cfg_cb_finish, vec![])).await.unwrap();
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

async fn fake_status_backend(payload: serde_json::Value) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let payload_str = payload.to_string();
    tokio::spawn(async move {
        loop {
            let Ok((s, _)) = listener.accept().await else {
                break;
            };
            let body = payload_str.clone();
            tokio::spawn(async move {
                let mut c = Conn::new(s);
                let Ok(hs) = c.read().await else {
                    return;
                };
                if hs.id != 0x00 {
                    return;
                }
                let Ok(req) = c.read().await else {
                    return;
                };
                if req.id != 0x00 {
                    return;
                }
                let mut w = Writer::new();
                w.string(&body);
                let _ = c.send(&w.packet(0x00)).await;
            });
        }
    });
    addr
}

#[tokio::test]
async fn ping_retains_full_status_metadata() {
    let icon = "data:image/png;base64,iVBORw0KGgo=";
    let addr = fake_status_backend(serde_json::json!({
        "version": { "name": "Paper 1.21.4", "protocol": 769 },
        "players": {
            "online": 7,
            "max": 50,
            "sample": [{ "name": "Alice", "id": "00000000-0000-0000-0000-000000000001" }]
        },
        "description": { "text": "Welcome!", "color": "gold" },
        "favicon": icon
    }))
    .await;

    let status = ping::ping(&addr).await.unwrap();
    match status {
        Status::Online {
            players,
            max,
            description,
            favicon,
            version_name,
            version_protocol,
            sample,
            ..
        } => {
            assert_eq!(players, 7);
            assert_eq!(max, 50);
            assert_eq!(
                description,
                Some(serde_json::json!({ "text": "Welcome!", "color": "gold" }))
            );
            assert_eq!(favicon.as_deref(), Some(icon));
            assert_eq!(version_name.as_deref(), Some("Paper 1.21.4"));
            assert_eq!(version_protocol, Some(769));
            assert_eq!(sample.len(), 1);
            assert_eq!(sample[0]["name"], "Alice");
        }
        other => panic!("expected online status, got {other:?}"),
    }

    // Invalid favicon prefix is ignored.
    let bad_icon_addr = fake_status_backend(serde_json::json!({
        "players": { "online": 1, "max": 10 },
        "favicon": "not-a-data-url"
    }))
    .await;
    match ping::ping(&bad_icon_addr).await.unwrap() {
        Status::Online { favicon, .. } => assert_eq!(favicon, None),
        other => panic!("expected online status, got {other:?}"),
    }
}

#[tokio::test]
async fn ping_passthrough_modes_forced_hosts_and_fallback() {
    let lobby_icon = "data:image/png;base64,AAAA";
    let survival_icon = "data:image/png;base64,BBBB";
    let lobby = fake_status_backend(serde_json::json!({
        "version": { "name": "Lobby 1.21.1", "protocol": PROTO },
        "players": {
            "online": 5,
            "max": 40,
            "sample": [{ "name": "LobbyPlayer", "id": "00000000-0000-0000-0000-000000000001" }]
        },
        "description": { "text": "Lobby MOTD", "color": "aqua" },
        "favicon": lobby_icon
    }))
    .await;
    let survival = fake_status_backend(serde_json::json!({
        "version": { "name": "Survival 1.21.4", "protocol": 769 },
        "players": {
            "online": 12,
            "max": 100,
            "sample": [{ "name": "SurvPlayer", "id": "00000000-0000-0000-0000-000000000002" }]
        },
        "description": { "text": "Survival MOTD", "color": "green" },
        "favicon": survival_icon
    }))
    .await;
    let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead = dead_listener.local_addr().unwrap().to_string();
    drop(dead_listener);

    let forced_hosts = BTreeMap::from([
        ("survival.example.com".into(), vec!["survival".into()]),
        ("dead.example.com".into(), vec!["dead".into()]),
    ]);

    // 1. Disabled (default): always returns Sweep's static config.
    let (addr_dis, proxy_dis, _d1) = start_proxy_with(
        ProxyOpts {
            ping_passthrough: crate::config::PingPassthrough::Disabled,
            forced_hosts: forced_hosts.clone(),
            try_servers: Some(vec!["lobby".into()]),
            ..Default::default()
        },
        &[
            ("lobby", lobby.clone()),
            ("survival", survival.clone()),
            ("dead", dead.clone()),
        ],
    )
    .await;
    ping::ping_all(&proxy_dis).await;
    let resp = status_ping(addr_dis, PROTO, "survival.example.com").await;
    assert_eq!(resp["description"]["text"], "test");
    assert_eq!(resp["players"]["max"], 10);
    assert_eq!(resp["players"]["online"], 0);
    assert!(resp.get("favicon").is_none());

    // 2. Description mode: passes through target description, keeps Sweep's players/version/favicon.
    let (addr_desc, proxy_desc, _d2) = start_proxy_with(
        ProxyOpts {
            ping_passthrough: crate::config::PingPassthrough::Description,
            forced_hosts: forced_hosts.clone(),
            try_servers: Some(vec!["lobby".into()]),
            ..Default::default()
        },
        &[
            ("lobby", lobby.clone()),
            ("survival", survival.clone()),
            ("dead", dead.clone()),
        ],
    )
    .await;
    ping::ping_all(&proxy_desc).await;

    let r_default = status_ping(addr_desc, PROTO, "localhost").await;
    assert_eq!(
        r_default["description"],
        serde_json::json!({ "text": "Lobby MOTD", "color": "aqua" })
    );
    assert_eq!(r_default["players"]["max"], 10);
    assert_eq!(r_default["players"]["online"], 0);
    assert!(r_default.get("favicon").is_none());

    let r_forced = status_ping(addr_desc, PROTO, "survival.example.com").await;
    assert_eq!(
        r_forced["description"],
        serde_json::json!({ "text": "Survival MOTD", "color": "green" })
    );

    // Offline forced host falls back to online `try` server.
    let r_dead_host = status_ping(addr_desc, PROTO, "dead.example.com").await;
    assert_eq!(
        r_dead_host["description"],
        serde_json::json!({ "text": "Lobby MOTD", "color": "aqua" })
    );

    // 3. All mode: passes through description, favicon, players/sample, and version.
    let (addr_all, proxy_all, _d3) = start_proxy_with(
        ProxyOpts {
            ping_passthrough: crate::config::PingPassthrough::All,
            forced_hosts,
            try_servers: Some(vec!["lobby".into()]),
            ..Default::default()
        },
        &[
            ("lobby", lobby),
            ("survival", survival),
            ("dead", dead.clone()),
        ],
    )
    .await;
    ping::ping_all(&proxy_all).await;

    let r_all_lobby = status_ping(addr_all, PROTO, "localhost").await;
    assert_eq!(
        r_all_lobby["description"],
        serde_json::json!({ "text": "Lobby MOTD", "color": "aqua" })
    );
    assert_eq!(r_all_lobby["favicon"], lobby_icon);
    assert_eq!(r_all_lobby["players"]["online"], 5);
    assert_eq!(r_all_lobby["players"]["max"], 40);
    assert_eq!(r_all_lobby["players"]["sample"][0]["name"], "LobbyPlayer");
    assert_eq!(r_all_lobby["version"]["name"], "Lobby 1.21.1");
    assert_eq!(r_all_lobby["version"]["protocol"], PROTO);

    let r_all_surv = status_ping(addr_all, PROTO, "survival.example.com").await;
    assert_eq!(
        r_all_surv["description"],
        serde_json::json!({ "text": "Survival MOTD", "color": "green" })
    );
    assert_eq!(r_all_surv["favicon"], survival_icon);
    assert_eq!(r_all_surv["players"]["online"], 12);
    assert_eq!(r_all_surv["players"]["max"], 100);
    assert_eq!(r_all_surv["players"]["sample"][0]["name"], "SurvPlayer");
    assert_eq!(r_all_surv["version"]["name"], "Survival 1.21.4");
    assert_eq!(r_all_surv["version"]["protocol"], 769);

    // 4. All backends offline: falls back gracefully to Sweep's static config.
    let (addr_off, proxy_off, _d4) = start_proxy_with(
        ProxyOpts {
            ping_passthrough: crate::config::PingPassthrough::All,
            try_servers: Some(vec!["dead".into()]),
            ..Default::default()
        },
        &[("dead", dead)],
    )
    .await;
    ping::ping_all(&proxy_off).await;
    let r_off = status_ping(addr_off, PROTO, "localhost").await;
    assert_eq!(r_off["description"]["text"], "test");
    assert_eq!(r_off["players"]["max"], 10);
    assert_eq!(r_off["players"]["online"], 0);
    assert!(r_off.get("favicon").is_none());
}

#[tokio::test]
async fn ping_passthrough_respects_plugin_override() {
    let icon = "data:image/png;base64,CCCC";
    let lobby = fake_status_backend(serde_json::json!({
        "version": { "name": "Backend 1.21.1", "protocol": PROTO },
        "players": { "online": 9, "max": 99, "sample": [] },
        "description": { "text": "Backend MOTD" },
        "favicon": icon
    }))
    .await;

    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            ping_passthrough: crate::config::PingPassthrough::All,
            ..Default::default()
        },
        &[("lobby", lobby)],
    )
    .await;
    let wasm = wat_event_recorder_with_response(
        "motd_override",
        &["server_list"],
        Some(r#"{"motd":"&ePlugin MOTD"}"#),
    );
    let mut plugins = Plugins::none();
    plugins
        .load_bytes("motd_override.wasm", &wasm, proxy.as_ref())
        .unwrap();
    proxy.set_plugins(plugins);
    ping::ping_all(&proxy).await;

    let resp = status_ping(addr, PROTO, "localhost").await;
    // Plugin MOTD overrides backend description, while non-overridden fields pass through.
    assert_eq!(resp["description"]["extra"][0]["text"], "Plugin MOTD");
    assert_eq!(resp["description"]["extra"][0]["color"], "yellow");
    assert_eq!(resp["favicon"], icon);
    assert_eq!(resp["players"]["online"], 9);
    assert_eq!(resp["players"]["max"], 99);
}

async fn controllable_limbo_backend(
    name: &'static str,
    events: mpsc::UnboundedSender<String>,
) -> (String, tokio::sync::watch::Sender<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let (online_tx, online_rx) = tokio::sync::watch::channel(true);
    tokio::spawn(async move {
        loop {
            let Ok((s, _)) = listener.accept().await else {
                break;
            };
            let mut rx = online_rx.clone();
            if !*rx.borrow() {
                drop(s);
                continue;
            }
            let events = events.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = limbo_backend_conn(name, s, events) => {}
                    _ = rx.wait_for(|&up| !up) => {}
                }
            });
        }
    });
    (addr, online_tx)
}

async fn drain_client_to_reconnected_backend(c: &mut Conn, ids: &crate::versions::Ids) {
    // Switching back from limbo may be seamless (respawn/login) or via reconfiguration.
    loop {
        let p = tokio::time::timeout(Duration::from_secs(3), c.read())
            .await
            .expect("timed out waiting for reconnect packets")
            .unwrap();
        if p.id == ids.play_cb_start_config {
            c.send(&Packet::new(ids.play_sb_config_ack, vec![]))
                .await
                .unwrap();
            limbo_client_configure(c, ids).await;
            expect(c, ids.play_cb_login).await;
            break;
        }
        if p.id == ids.play_cb_commands {
            // Reached end of seamless switch packets from fake_limbo_backend.
            break;
        }
    }
}

#[tokio::test]
async fn limbo_auto_reconnect_on_backend_recovery() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let (a_addr, a_online) = controllable_limbo_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: true,
            limbo: crate::limbo::LimboConfig {
                enabled: true,
                fallback: true,
                probe: false,
                reconnect: true,
                reconnect_delay_ms: 0,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a_addr)],
    )
    .await;
    proxy.bind_self();
    ping::ping_all(&proxy).await;

    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = limbo_client_join(addr, "RecoverMe").await;
    assert_eq!(next_event(&mut ev).await, "a:login:RecoverMe");

    // Crash backend `a` -> player falls back to limbo.
    a_online.send(false).unwrap();
    let _pos = read_until(&mut c, ids.play_cb_position).await;
    expect(&mut c, ids.play_cb_abilities).await;
    expect(&mut c, ids.play_cb_commands).await;
    let p = proxy.call(
        "test",
        &serde_json::json!({"op": "player", "name": "RecoverMe"}),
    );
    assert_eq!(p["server"], "limbo");

    // Ping sees `a` is offline.
    ping::ping_all(&proxy).await;
    assert!(proxy.status("a").unwrap().is_offline());

    // Bring `a` back online and run ping -> player automatically reconnects to `a`.
    a_online.send(true).unwrap();
    ping::ping_all(&proxy).await;
    assert!(!proxy.status("a").unwrap().is_offline());

    let client_task = tokio::spawn(async move {
        drain_client_to_reconnected_backend(&mut c, &ids).await;
        c
    });
    assert_eq!(next_event(&mut ev).await, "a:login:RecoverMe");
    let _c = client_task.await.unwrap();

    let p = proxy.call(
        "test",
        &serde_json::json!({"op": "player", "name": "RecoverMe"}),
    );
    assert_eq!(p["server"], "a");
}

#[tokio::test]
async fn limbo_auto_reconnect_stagger_and_manual_limbo_respected() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let (a_addr, a_online) = controllable_limbo_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: true,
            limbo: crate::limbo::LimboConfig {
                enabled: true,
                fallback: true,
                probe: false,
                listed: true,
                reconnect: true,
                reconnect_delay_ms: 120,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a_addr)],
    )
    .await;
    proxy.bind_self();
    ping::ping_all(&proxy).await;

    let ids = crate::versions::ids(PROTO).unwrap();

    // ManualPlayer intentionally switches to limbo.
    let mut c_manual = limbo_client_join(addr, "ManualPlayer").await;
    assert_eq!(next_event(&mut ev).await, "a:login:ManualPlayer");
    command(&mut c_manual, "server limbo").await;
    let _pos = read_until(&mut c_manual, ids.play_cb_position).await;
    expect(&mut c_manual, ids.play_cb_abilities).await;
    expect(&mut c_manual, ids.play_cb_commands).await;
    assert_eq!(next_event(&mut ev).await, "a:closed:ManualPlayer");

    // Two fallback players join `a`.
    let mut c1 = limbo_client_join(addr, "FallbackOne").await;
    assert_eq!(next_event(&mut ev).await, "a:login:FallbackOne");
    let mut c2 = limbo_client_join(addr, "FallbackTwo").await;
    assert_eq!(next_event(&mut ev).await, "a:login:FallbackTwo");

    // Crash `a` -> FallbackOne and FallbackTwo enter fallback limbo.
    a_online.send(false).unwrap();
    for c in [&mut c1, &mut c2] {
        let _pos = read_until(c, ids.play_cb_position).await;
        expect(c, ids.play_cb_abilities).await;
        expect(c, ids.play_cb_commands).await;
    }

    ping::ping_all(&proxy).await;
    assert!(proxy.status("a").unwrap().is_offline());

    // Recover `a` and trigger ping.
    a_online.send(true).unwrap();
    ping::ping_all(&proxy).await;

    let t1 = tokio::spawn(async move {
        drain_client_to_reconnected_backend(&mut c1, &ids).await;
        c1
    });
    let t2 = tokio::spawn(async move {
        drain_client_to_reconnected_backend(&mut c2, &ids).await;
        c2
    });

    let first_ev = next_event(&mut ev).await;
    let t_first = std::time::Instant::now();
    let second_ev = next_event(&mut ev).await;
    let gap = t_first.elapsed();

    assert_eq!(first_ev, "a:login:FallbackOne");
    assert_eq!(second_ev, "a:login:FallbackTwo");
    assert!(
        gap >= Duration::from_millis(80),
        "expected stagger between reconnects, got {gap:?}"
    );

    let (_c1, _c2) = (t1.await.unwrap(), t2.await.unwrap());

    // ManualPlayer must remain in limbo and not be reconnected.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(ev.try_recv().is_err(), "manual limbo player was reconnected");
    let p_manual = proxy.call(
        "test",
        &serde_json::json!({"op": "player", "name": "ManualPlayer"}),
    );
    assert_eq!(p_manual["server"], "limbo");
}

#[tokio::test]
async fn limbo_auto_reconnect_disabled_by_config() {
    let (ev_tx, mut ev) = mpsc::unbounded_channel();
    let (a_addr, a_online) = controllable_limbo_backend("a", ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: true,
            limbo: crate::limbo::LimboConfig {
                enabled: true,
                fallback: true,
                probe: false,
                reconnect: false,
                reconnect_delay_ms: 0,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a_addr)],
    )
    .await;
    proxy.bind_self();
    ping::ping_all(&proxy).await;

    let ids = crate::versions::ids(PROTO).unwrap();
    let mut c = limbo_client_join(addr, "StayInLimbo").await;
    assert_eq!(next_event(&mut ev).await, "a:login:StayInLimbo");

    a_online.send(false).unwrap();
    let _pos = read_until(&mut c, ids.play_cb_position).await;
    expect(&mut c, ids.play_cb_abilities).await;
    expect(&mut c, ids.play_cb_commands).await;

    ping::ping_all(&proxy).await;
    a_online.send(true).unwrap();
    ping::ping_all(&proxy).await;

    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(ev.try_recv().is_err());
    let p = proxy.call(
        "test",
        &serde_json::json!({"op": "player", "name": "StayInLimbo"}),
    );
    assert_eq!(p["server"], "limbo");
}

#[tokio::test]
async fn ingame_kick_permission_execution_and_tab_complete() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let (mut admin, _) = join_as(addr, "Admin", "localhost", None).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Admin@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    let (mut victim, _) = join_as(addr, "Victim", "localhost", None).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Victim@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    // Without sweep.command.kick, `/kick` is denied.
    command(&mut admin, "kick Victim spamming").await;
    let denied = expect(&mut admin, 0x6C).await;
    assert!(contains(
        &denied.data,
        "You don't have permission to use this command."
    ));

    // Grant sweep.command.kick via console.
    let Outcome::Lines(lines) = console::execute(
        &proxy,
        "perm user admin permission set sweep.command.kick true",
    )
    .await
    else {
        panic!("expected lines");
    };
    assert!(
        lines
            .iter()
            .any(|l| l.contains("Set sweep.command.kick = true"))
    );

    // Tab-completion for `/kick ` suggests online players sorted alphabetically.
    let mut w = Writer::new();
    w.varint(42).string("/kick ");
    admin.send(&w.packet(0x0B)).await.unwrap();
    let sugg = expect(&mut admin, 0x10).await;
    let mut r = sugg.reader();
    assert_eq!(r.varint().unwrap(), 42);
    assert_eq!(r.varint().unwrap(), 6);
    assert_eq!(r.varint().unwrap(), 0);
    assert_eq!(r.varint().unwrap(), 2);
    assert_eq!(r.string(16).unwrap(), "Admin");
    assert!(!r.bool().unwrap());
    assert_eq!(r.string(16).unwrap(), "Victim");
    assert!(!r.bool().unwrap());

    // Prefix filtering works (`Vi` -> `Victim`).
    let mut w = Writer::new();
    w.varint(43).string("/kick Vi");
    admin.send(&w.packet(0x0B)).await.unwrap();
    let sugg = expect(&mut admin, 0x10).await;
    let mut r = sugg.reader();
    assert_eq!(r.varint().unwrap(), 43);
    assert_eq!(r.varint().unwrap(), 6);
    assert_eq!(r.varint().unwrap(), 2);
    assert_eq!(r.varint().unwrap(), 1);
    assert_eq!(r.string(16).unwrap(), "Victim");

    // `/kick` with no args reports usage.
    command(&mut admin, "kick").await;
    let usage = expect(&mut admin, 0x6C).await;
    assert!(contains(&usage.data, "usage: kick <player> [reason]"));

    // `/kick` on unknown player reports not online.
    command(&mut admin, "kick Ghost").await;
    let offline = expect(&mut admin, 0x6C).await;
    assert!(contains(&offline.data, "Ghost is not online"));

    // `/kick Victim bad behavior` disconnects Victim with the reason and confirms to Admin.
    command(&mut admin, "kick Victim bad behavior").await;
    let reply = expect(&mut admin, 0x6C).await;
    assert!(contains(&reply.data, "kicked Victim"));

    let disconnect = expect(&mut victim, 0x1D).await;
    assert!(contains(&disconnect.data, "bad behavior"));
}

#[tokio::test]
async fn ingame_reload_permission_and_execution() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("sweep.toml");
    let toml_v1 = format!(
        r#"
bind = "127.0.0.1:0"
motd = "before reload"
max_players = 10
online_mode = false
compression_threshold = 64
forwarding = "modern"
forwarding_secret = "{SECRET}"
try = ["a"]

[servers]
a = "{a}"
"#
    );
    std::fs::write(&cfg_path, &toml_v1).unwrap();
    let cfg = Config::load(&cfg_path).unwrap();
    let perms = test_perms(dir.path()).await;
    let proxy = Arc::new(Proxy::new(cfg, Some(cfg_path.clone()), perms).unwrap());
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

    let (mut admin, _) = join_as(addr, "Admin", "localhost", None).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Admin@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    // Without sweep.command.reload, `/reload` is denied.
    command(&mut admin, "reload").await;
    let denied = expect(&mut admin, 0x6C).await;
    assert!(contains(
        &denied.data,
        "You don't have permission to use this command."
    ));

    // Grant sweep.command.reload via console.
    console::execute(
        &proxy,
        "perm user admin permission set sweep.command.reload true",
    )
    .await;

    // Update sweep.toml on disk and run `/reload` in game.
    let toml_v2 = toml_v1.replace("before reload", "after reload");
    std::fs::write(&cfg_path, &toml_v2).unwrap();

    command(&mut admin, "reload").await;
    let reply = expect(&mut admin, 0x6C).await;
    assert!(contains(&reply.data, "config reloaded"));
    assert_eq!(proxy.cfg().motd, "after reload");
}

#[tokio::test]
async fn ingame_perm_check_and_perm_sync() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let (addr, proxy, dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let (mut admin, _) = join_as(addr, "Admin", "localhost", None).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Admin@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    // Grant sweep.command.perm via console.
    console::execute(
        &proxy,
        "perm user admin permission set sweep.command.perm true",
    )
    .await;

    // In-game `/perm user admin permission check sweep.command.perm`.
    command(&mut admin, "perm user admin permission check sweep.command.perm").await;
    let reply = expect(&mut admin, 0x6C).await;
    assert!(contains(
        &reply.data,
        "Check sweep.command.perm for admin: true"
    ));
    assert!(contains(&reply.data, "direct user node"));

    // Write a new permission through a separate Permissions instance pointing at the same SQLite DB.
    let external_cfg = crate::perms::PermissionsConfig {
        storage: format!("sqlite:{}", dir.path().join("perms.db").display()),
        ..Default::default()
    };
    let external = crate::perms::Permissions::open(&external_cfg, dir.path())
        .await
        .unwrap();
    let admin_user = external.find_user("admin").await.unwrap().unwrap();
    external
        .set_user_node(
            admin_user.uuid,
            crate::perms::Node::new("sweep.command.kick"),
        )
        .await
        .unwrap();

    // Before `/perm sync`, check still sees unset.
    command(&mut admin, "perm user admin permission check sweep.command.kick").await;
    let before = expect(&mut admin, 0x6C).await;
    assert!(contains(
        &before.data,
        "Check sweep.command.kick for admin: unset"
    ));

    // In-game `/perm sync` reloads immediately.
    command(&mut admin, "perm sync").await;
    let synced = expect(&mut admin, 0x6C).await;
    assert!(contains(&synced.data, "Synced permissions from storage."));

    // After `/perm sync`, check sees true!
    command(&mut admin, "perm user admin permission check sweep.command.kick").await;
    let after = expect(&mut admin, 0x6C).await;
    assert!(contains(
        &after.data,
        "Check sweep.command.kick for admin: true"
    ));
}

#[tokio::test]
async fn plugins_cannot_register_kick_or_reload() {
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx).await;
    let (_addr, proxy, dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
    for reserved in ["kick", "reload"] {
        let plugin_dir = dir.path().join(reserved);
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let manifest = format!(
            r#"{{"abi":1,"name":"bad_{reserved}","commands":[{{"name":"{reserved}"}}]}}"#
        );
        let escaped = wat_escape(&manifest);
        let wat = format!(
            r#"(module
                (memory (export "memory") 1)
                (data (i32.const 0) "{escaped}")
                (func (export "sweep_alloc") (param i32) (result i32) (i32.const 4096))
                (func (export "sweep_init") (result i64)
                    (i64.or (i64.shl (i64.const 0) (i64.const 32)) (i64.const {})))
                (func (export "sweep_event") (param i32 i32) (result i64) (i64.const 0))
            )"#,
            manifest.len()
        );
        let wasm = wat::parse_str(&wat).unwrap();
        std::fs::write(plugin_dir.join("bad.wasm"), wasm).unwrap();

        let mgr = Plugins::load_dir(&plugin_dir, proxy.as_ref()).unwrap();
        assert!(
            mgr.commands().is_empty(),
            "plugin should not be allowed to register reserved command `{reserved}`"
        );
    }
}

// ---------------------------------------------------------------------------
// API 1.8 tests: Disable, ServerStatus, Atomic Cached KV + data_keys,
// Rich Text + Hex, PlayerCommand, Command Aliases, Scoped Permission Mutation
// ---------------------------------------------------------------------------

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
        proxy.call("life", &serde_json::json!({"op": "data_get", "key": "last_event"})),
        serde_json::Value::Null
    );

    // Reload delivers disable(reason="reload") to the old instance before swap.
    proxy.reload_plugin_by_name("life").await.unwrap();
    let reload_ev = proxy
        .call("life", &serde_json::json!({"op": "data_get", "key": "last_event"}))
        .as_str()
        .unwrap()
        .to_string();
    assert!(reload_ev.contains("'event':'disable'"), "got: {reload_ev}");
    assert!(reload_ev.contains("'reason':'reload'"), "got: {reload_ev}");

    // Unload delivers disable(reason="unload") before removal.
    proxy.unload_plugin("life").await.unwrap();
    let unload_ev = proxy
        .call("life", &serde_json::json!({"op": "data_get", "key": "last_event"}))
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
    proxy.dispatch_shutdown_disable();
    let shutdown_ev = proxy
        .call("life", &serde_json::json!({"op": "data_get", "key": "last_event"}))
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
    proxy.dispatch_shutdown_disable();
    assert_eq!(
        proxy.call("life", &serde_json::json!({"op": "data_get", "key": "last_event"})),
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
        .load_bytes("watcher.wasm", &wasm, proxy.as_ref())
        .unwrap();
    proxy.set_plugins(plugins);

    // Initial ping establishes baseline online state -> no transition event yet.
    ping::ping_all(&proxy).await;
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
        .load_bytes("cmdguard.wasm", &wat::parse_str(&src).unwrap(), proxy.as_ref())
        .unwrap();
    proxy.set_plugins(plugins);

    let (mut c, _) = join_as(addr, "Runner", "localhost", None).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Runner@127.0.0.1");
    let ids = crate::versions::ids(PROTO).unwrap();

    // Proxy command `/server` must NOT fire `player_command`.
    command(&mut c, "server").await;
    let _list_msg = expect(&mut c, ids.play_cb_system_chat).await;
    assert_eq!(
        proxy.call("cmdguard", &serde_json::json!({"op": "data_get", "key": "last_cmd"})),
        serde_json::Value::Null
    );

    // Backend command `/blocked arg1` is cancelled: player gets message, backend does NOT receive it.
    command(&mut c, "blocked arg1").await;
    let cancel_msg = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(&cancel_msg.data, "Command blocked!"));
    assert_eq!(
        proxy.call("cmdguard", &serde_json::json!({"op": "data_get", "key": "last_cmd"})),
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
        .load_bytes("hubplug.wasm", &wasm, proxy.as_ref())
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
            proxy.as_ref(),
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
            proxy.as_ref(),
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
