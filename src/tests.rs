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
use crate::ping::{self, Status};
use crate::protocol::{Packet, Writer};
use crate::session::{self, Proxy};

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
    };
    let proxy = Arc::new(Proxy::new(cfg, None).unwrap());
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
}

async fn start_proxy_with(
    opts: ProxyOpts,
    servers: &[(&str, String)],
) -> (std::net::SocketAddr, Arc<Proxy>) {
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
        try_servers: vec![servers[0].0.to_string()],
        servers: servers
            .iter()
            .map(|(n, a)| (n.to_string(), a.clone()))
            .collect(),
        forced_hosts: opts.forced_hosts,
        proxy_protocol: opts.proxy_protocol,
        favicon_data: None,
    };
    cfg.prepare(Path::new(".")).unwrap();
    let proxy = Arc::new(Proxy::new(cfg, None).unwrap());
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

async fn start_proxy(seamless: bool, servers: &[(&str, String)]) -> std::net::SocketAddr {
    start_proxy_with(
        ProxyOpts {
            seamless,
            ..Default::default()
        },
        servers,
    )
    .await
    .0
}

/// Logs in through the proxy with `host` and optional raw prefix bytes, returning
/// the connection and the server name it landed on.
async fn join_with(
    proxy: std::net::SocketAddr,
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
    w.string("Tester").uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c, 0x03).await;
    c.set_compression(64);
    expect(&mut c, 0x02).await;
    c.send(&Packet::new(0x03, vec![])).await.unwrap();
    c.send(&Packet::new(0x00, vec![1, 2, 3])).await.unwrap(); // client information
    let server = client_configure(&mut c).await;
    (c, server)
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
    let proxy = start_proxy(true, &[("a", a), ("b", b)]).await;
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
    let proxy = start_proxy(true, &[("a", a), ("modded", m)]).await;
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
    let (addr, proxy) = start_proxy_with(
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
    let (addr, _proxy) = start_proxy_with(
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
    let (addr, proxy) = start_proxy_with(ProxyOpts::default(), &[("a", a), ("b", b)]).await;
    let mut c = join(addr).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Tester@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    let Outcome::Lines(lines) = console::execute(&proxy, "send tester b") else {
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

    let Outcome::Lines(lines) = console::execute(&proxy, "send nobody b") else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["nobody is not online"]);

    let Outcome::Lines(lines) = console::execute(&proxy, "send tester nope") else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["unknown server nope"]);
}

#[tokio::test]
async fn console_kick_disconnects() {
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let (addr, proxy) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
    let mut c = join(addr).await;

    let Outcome::Lines(lines) = console::execute(&proxy, "kick Tester bye") else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["kicked Tester"]);

    let disc = expect(&mut c, 0x1D).await;
    assert!(contains(&disc.data, "bye"));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let Outcome::Lines(lines) = console::execute(&proxy, "list") else {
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

#[test]
fn console_commands() {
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
    };
    let proxy = Proxy::new(cfg, None).unwrap();

    let Outcome::Lines(lines) = console::execute(&proxy, "help") else {
        panic!("expected lines");
    };
    assert!(lines.iter().any(|l| l.contains("reload")), "{lines:?}");

    let Outcome::Lines(lines) = console::execute(&proxy, "frobnicate") else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["unknown command frobnicate, type help"]);

    let Outcome::Lines(lines) = console::execute(&proxy, "reload") else {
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
