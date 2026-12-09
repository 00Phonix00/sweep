//! Shared test fixtures, fake backends, and WAT plugin builders.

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
use crate::perms::{Permissions, PermissionsConfig};
use crate::protocol::{Packet, Writer};
use crate::session::{self, Proxy};

pub(super) async fn test_perms(dir: &Path) -> Arc<Permissions> {
    let cfg = PermissionsConfig {
        storage: "sqlite:perms.db".into(),
        ..Default::default()
    };
    Arc::new(Permissions::open(&cfg, dir).await.unwrap())
}

pub(super) const PROTO: i32 = 767; // 1.21.1

pub(super) const SECRET: &str = "test-secret";

pub(super) async fn read(conn: &mut Conn) -> Packet {
    tokio::time::timeout(Duration::from_secs(5), conn.read())
        .await
        .expect("read timed out")
        .expect("read failed")
}

pub(super) async fn expect(conn: &mut Conn, id: i32) -> Packet {
    let p = read(conn).await;
    assert_eq!(
        p.id, id,
        "expected packet 0x{id:02X}, got 0x{:02X} {:?}",
        p.id, p.data
    );
    p
}

/// Reads until a packet with `id` arrives, skipping others (5 s per read).
pub(super) async fn read_until(conn: &mut Conn, id: i32) -> Packet {
    loop {
        let p = read(conn).await;
        if p.id == id {
            return p;
        }
    }
}

pub(super) fn contains(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// A fake Paper backend with velocity forwarding. Reports what it sees on `events`.
pub(super) async fn fake_backend(
    name: &'static str,
    events: mpsc::UnboundedSender<String>,
) -> String {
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

pub(super) async fn backend_conn(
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

pub(super) async fn next_event(rx: &mut mpsc::UnboundedReceiver<String>) -> String {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("event timed out")
        .unwrap()
}

/// Client side of a configuration phase: returns the name the backend announced.
pub(super) async fn client_configure(c: &mut Conn) -> String {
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

pub(super) async fn command(c: &mut Conn, cmd: &str) {
    let mut w = Writer::new();
    w.string(cmd);
    c.send(&w.packet(0x04)).await.unwrap(); // unsigned chat command (1.21.1)
}

#[derive(Default)]
pub(super) struct ProxyOpts {
    pub(super) seamless: bool,
    pub(super) max_players: Option<i32>,
    pub(super) kick_existing_player: bool,
    pub(super) forced_hosts: BTreeMap<String, Vec<String>>,
    pub(super) proxy_protocol: bool,
    pub(super) proxy_protocol_trusted: Vec<String>,
    pub(super) try_servers: Option<Vec<String>>,
    pub(super) groups: crate::balance::GroupsConfig,
    pub(super) limits: Option<crate::limits::LimitsConfig>,
    pub(super) timeouts: crate::config::TimeoutsConfig,
    pub(super) plugins_auto_reload: bool,
    pub(super) plugins: crate::plugins::PluginsConfig,
    pub(super) limbo: crate::limbo::LimboConfig,
    pub(super) accept_transfers: Option<bool>,
    pub(super) ping_passthrough: crate::config::PingPassthrough,
    pub(super) anticheat: crate::anticheat::AntiCheatConfig,
    pub(super) vanish: crate::vanish::VanishConfig,
    pub(super) diagnostics: crate::crash::DiagnosticsConfig,
}

pub(super) async fn start_proxy_with(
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
        plugins: opts.plugins,
        control_socket: None,
        read_timeout_secs: 30,
        bungee_plugin_channel: true,
        accept_transfers: opts.accept_transfers.unwrap_or(true),
        limits,
        timeouts: opts.timeouts,
        groups: opts.groups,
        metrics: Default::default(),
        limbo: opts.limbo,
        floodgate: Default::default(),
        anticheat: opts.anticheat,
        vanish: opts.vanish,
        diagnostics: opts.diagnostics,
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

pub(super) async fn start_proxy(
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

pub(super) async fn join_as(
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
pub(super) async fn join_with(
    proxy: std::net::SocketAddr,
    host: &str,
    prefix: Option<&[u8]>,
) -> (Conn, String) {
    join_as(proxy, "Tester", host, prefix).await
}

/// Logs in through the proxy and finishes the first server's configuration.
pub(super) async fn join(proxy: std::net::SocketAddr) -> Conn {
    let (c, server) = join_with(proxy, "localhost", None).await;
    assert_eq!(server, "a");
    c
}

pub(super) fn wat_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// WAT plugin that calls `host_call` on the request stored at offset 1024 when a command runs,
/// and replies with the JSON returned by `host_call` (`{"reply": "<json>"}`) by writing
/// a fixed `reply` wrapper or echoing via `host_call` directly.
/// For simplicity, this builds a WAT plugin that executes `host_call` on `connected` and/or `command`.
pub(super) fn wat_host_caller_plugin(name: &str, cmd_name: &str, host_req_json: &str) -> Vec<u8> {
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

pub(super) async fn spawn_http_server(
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
pub(super) fn wat_http_tester_plugin(manifest: &str, http_req: &str) -> Vec<u8> {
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

pub(super) async fn wait_for_data(proxy: &Proxy, plugin: &str, key: &str) -> serde_json::Value {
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

pub(super) fn wat_login_hold_plugin(
    name: &str,
    hold_ms: u64,
    decision_req: Option<&str>,
) -> Vec<u8> {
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

pub(super) async fn fake_backend_proto(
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

pub(super) async fn backend_conn_proto(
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

pub(super) async fn join_proto(proxy: std::net::SocketAddr, name: &str, proto: i32) -> Conn {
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

pub(super) async fn status_ping(
    addr: std::net::SocketAddr,
    proto: i32,
    host: &str,
) -> serde_json::Value {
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

pub(super) fn wat_event_recorder_with_response(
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

/// Like [`assert_no_packet`], but skips anticheat clock-sync pings (`play_cb_ping` with a
/// proxy-reserved transaction id), which the proxy sends to moving players.
pub(super) async fn assert_no_packet_except_ac_pings(c: &mut Conn, ping_id: i32) {
    loop {
        match tokio::time::timeout(Duration::from_millis(40), c.read()).await {
            Err(_) => return,
            Ok(Ok(p))
                if p.id == ping_id
                    && p.reader()
                        .i32()
                        .is_ok_and(crate::anticheat::latency::is_proxy_transaction_id) => {}
            Ok(other) => panic!(
                "expected no packet on client, got {:?}",
                other.map(|p| p.id)
            ),
        }
    }
}

pub(super) async fn assert_no_packet(c: &mut Conn) {
    assert!(
        tokio::time::timeout(Duration::from_millis(40), c.read())
            .await
            .is_err(),
        "expected no packet on client"
    );
}

pub(super) async fn login_and_configure_proto(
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

pub(super) async fn attempt_login_disconnect(proxy: std::net::SocketAddr, name: &str) -> String {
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

pub(super) fn wat_static_plugin(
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

// =========================================================================
// Fault-injection helpers (fake backends and fake clients)
// =========================================================================

/// Sets `SO_LINGER` with a 0-second timeout so dropping `stream` sends a TCP RST.
pub(super) fn force_rst(stream: TcpStream) {
    let _ = socket2::SockRef::from(&stream).set_linger(Some(Duration::ZERO));
    drop(stream);
}

/// Fault modes for [`fault_backend`].
#[derive(Clone)]
pub(super) enum FaultBackendMode {
    /// Accepts TCP connections and holds them open without sending any bytes.
    AcceptNeverSend,
    /// Reads Handshake + Login Start, sends compression + velocity query, then stalls forever.
    StallMidLogin,
    /// Completes Login, sends one config packet (`sweep:server`), then stalls forever before finish.
    StallMidConfig { name: &'static str },
    /// Completes Login and Config, enters Play, then stays completely silent (no keepalives).
    HangInPlay { name: &'static str },
    /// Accepts TCP, reads handshake, sends a partial frame (length VarInt + 1 byte), then stalls.
    PartialFrameInLogin,
    /// Completes Login, sends a partial frame in Config, then stalls.
    PartialFrameInConfig,
    /// Completes Login, sends one config packet, then abruptly closes with TCP RST.
    RstMidConfig {
        name: &'static str,
        registry: &'static str,
    },
    /// Completes Login + Config + Play welcome, then floods the client with large Play packets.
    FloodPlay {
        name: &'static str,
        payload_bytes: usize,
        count: usize,
    },
    /// Completes Login + Config + Play welcome, then stops reading from the socket while keeping it open.
    StopReadingInPlay { name: &'static str },
    /// Completes Login + Config + Play welcome, then sends a 100 MiB zip bomb packet.
    ZipBombInPlay {
        name: &'static str,
        claimed_uncompressed: i32,
        packet_id: i32,
    },
    /// Answers server list status pings after sleeping `delay`.
    SlowStatusPing { delay: Duration },
}

/// Returns a valid zlib stream decompressing to `[packet_id][100 MiB of zeros]`.
///
/// Constructed directly as an RFC 1951 fixed-Huffman zero-run block so debug test builds
/// generate a genuine 100 MiB zip bomb in < 1 ms without starving Tokio worker threads.
pub(super) fn zip_bomb_100mib_zlib(packet_id: u8) -> Vec<u8> {
    assert!(
        packet_id <= 143,
        "fixed-Huffman helper supports packet_id <= 143"
    );
    const ZEROS: usize = 100 * 1024 * 1024;
    const MOD_ADLER: u64 = 65521;

    struct BitWriter {
        out: Vec<u8>,
        acc: u64,
        bits: u32,
    }
    impl BitWriter {
        fn push(&mut self, val: u64, n: u32) {
            self.acc |= val << self.bits;
            self.bits += n;
            while self.bits >= 8 {
                self.out.push((self.acc & 0xFF) as u8);
                self.acc >>= 8;
                self.bits -= 8;
            }
        }
        fn finish(mut self) -> Vec<u8> {
            if self.bits > 0 {
                self.out.push((self.acc & 0xFF) as u8);
            }
            self.out
        }
    }

    let mut bw = BitWriter {
        out: Vec::with_capacity(700 * 1024),
        acc: 0,
        bits: 0,
    };
    // Zlib header (CMF=0x78, FLG=0x01; (0x7801 % 31) == 0).
    bw.out.push(0x78);
    bw.out.push(0x01);
    // DEFLATE header: BFINAL=1, BTYPE=01 (fixed Huffman).
    bw.push(0b011, 3);
    // Literal `packet_id` followed by one literal 0x00 byte.
    bw.push(u64::from((0x30u8 + packet_id).reverse_bits()), 8);
    let zero_lit = u64::from(0x30u8.reverse_bits());
    bw.push(zero_lit, 8);

    // Emit remaining (ZEROS - 1) zeros via (length=258, dist=1) back-references (13 bits each).
    let remaining = ZEROS - 1;
    let runs = remaining / 258;
    let tail = remaining % 258;
    // Symbol 285 (length 258): 8-bit fixed Huffman code 0b1100_0101, reversed = 0xA3,
    // followed by 5-bit distance code 0 (distance 1) = 0b00000 -> 13-bit value 0x00A3.
    let run_code = u64::from(0xC5u8.reverse_bits());
    for _ in 0..runs {
        bw.push(run_code, 13);
    }
    for _ in 0..tail {
        bw.push(zero_lit, 8);
    }
    // End-of-block symbol 256 (7 zero bits).
    bw.push(0, 7);

    let mut out = bw.finish();
    // Adler-32 over [packet_id, 0 * ZEROS].
    let s1 = (1 + u64::from(packet_id)) % MOD_ADLER;
    let s2 = (((ZEROS as u64) + 1) % MOD_ADLER * s1) % MOD_ADLER;
    let adler = ((s2 as u32) << 16) | (s1 as u32);
    out.extend_from_slice(&adler.to_be_bytes());
    out
}

/// Builds a compressed Minecraft wire frame whose `data_len` header claims `claimed_uncompressed`
/// bytes while its zlib body decompresses to 100 MiB + 1 byte (leading byte `packet_id`).
pub(super) fn build_zip_bomb_frame(claimed_uncompressed: i32, packet_id: u8) -> Vec<u8> {
    let zlib = zip_bomb_100mib_zlib(packet_id);
    let mut inner = Vec::with_capacity(zlib.len() + 5);
    crate::protocol::write_varint(&mut inner, claimed_uncompressed);
    inner.extend_from_slice(&zlib);
    let mut frame = Vec::with_capacity(inner.len() + 5);
    crate::protocol::write_varint(&mut frame, inner.len() as i32);
    frame.extend_from_slice(&inner);
    frame
}

/// Spawns a fault-injecting fake backend server on an ephemeral loopback port.
/// Returns its `"127.0.0.1:<port>"` address.
pub(super) async fn fault_backend(mode: FaultBackendMode) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let mode = mode.clone();
            tokio::spawn(async move {
                let _ = run_fault_backend_conn(stream, mode).await;
            });
        }
    });
    addr
}

async fn fault_backend_complete_login(c: &mut Conn) -> anyhow::Result<()> {
    let _hs = c.read().await?;
    let _start = c.read().await?;

    let mut w = Writer::new();
    w.varint(16);
    c.send(&w.packet(0x03)).await?;
    c.set_compression(16);

    let mut w = Writer::new();
    w.varint(7).string("velocity:player_info").bytes(&[4]);
    c.send(&w.packet(0x04)).await?;
    let _resp = c.read().await?;

    c.send(&Packet::new(0x02, vec![])).await?; // Login Success
    let _ack = c.read().await?; // Login Acknowledged
    Ok(())
}

async fn fault_backend_complete_config_and_welcome(c: &mut Conn, name: &str) -> anyhow::Result<()> {
    let mut w = Writer::new();
    w.string("sweep:server").bytes(name.as_bytes());
    c.send(&w.packet(0x01)).await?;
    c.send(&Packet::new(0x07, b"vanilla-registry".to_vec()))
        .await?;
    loop {
        let p = c.read().await?;
        if p.id == 0x00 {
            break;
        }
    }
    c.send(&Packet::new(0x03, vec![])).await?;
    loop {
        let p = c.read().await?;
        if p.id == 0x03 {
            break;
        }
    }

    // Play welcome + command tree
    let mut w = Writer::new();
    w.bytes(
        &crate::component::Text::new()
            .push(format!("welcome to {name}"), "white")
            .encode(PROTO),
    )
    .bytes(&[0]);
    c.send(&w.packet(0x6C)).await?;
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
    Ok(())
}

async fn run_fault_backend_conn(
    mut stream: TcpStream,
    mode: FaultBackendMode,
) -> anyhow::Result<()> {
    match mode {
        FaultBackendMode::AcceptNeverSend => {
            let _keep_open = stream;
            std::future::pending::<()>().await;
        }
        FaultBackendMode::StallMidLogin => {
            let mut c = Conn::new(stream);
            let _hs = c.read().await?;
            let _start = c.read().await?;
            let mut w = Writer::new();
            w.varint(16);
            c.send(&w.packet(0x03)).await?;
            c.set_compression(16);
            let mut w = Writer::new();
            w.varint(7).string("velocity:player_info").bytes(&[4]);
            c.send(&w.packet(0x04)).await?;
            let _resp = c.read().await?;
            // Stall forever before Login Success.
            let _keep_open = c;
            std::future::pending::<()>().await;
        }
        FaultBackendMode::StallMidConfig { name } => {
            let mut c = Conn::new(stream);
            fault_backend_complete_login(&mut c).await?;
            let mut w = Writer::new();
            w.string("sweep:server").bytes(name.as_bytes());
            c.send(&w.packet(0x01)).await?;
            // Stall forever before Finish Configuration.
            let _keep_open = c;
            std::future::pending::<()>().await;
        }
        FaultBackendMode::HangInPlay { name } => {
            let mut c = Conn::new(stream);
            fault_backend_complete_login(&mut c).await?;
            fault_backend_complete_config_and_welcome(&mut c, name).await?;
            // Keep TCP open and never send another packet (no keepalives).
            let _keep_open = c;
            std::future::pending::<()>().await;
        }
        FaultBackendMode::PartialFrameInLogin => {
            // Read a few bytes then send a partial frame header (len = 50, only 1 byte of body).
            let mut buf = [0u8; 64];
            let _ = tokio::io::AsyncReadExt::read(&mut stream, &mut buf).await;
            stream.write_all(&[50u8, 0x02]).await?;
            let _keep_open = stream;
            std::future::pending::<()>().await;
        }
        FaultBackendMode::PartialFrameInConfig => {
            let mut c = Conn::new(stream);
            fault_backend_complete_login(&mut c).await?;
            // Write raw partial frame (claims 100 bytes, sends only 2) and stall.
            c.writer.write_raw_test_bytes(&[100u8, 0x00, 0x01]).await;
            let _keep_open = c;
            std::future::pending::<()>().await;
        }
        FaultBackendMode::RstMidConfig { name, registry } => {
            let mut c = Conn::new(stream);
            fault_backend_complete_login(&mut c).await?;
            let mut w = Writer::new();
            w.string("sweep:server").bytes(name.as_bytes());
            c.send(&w.packet(0x01)).await?;
            c.send(&Packet::new(0x07, registry.as_bytes().to_vec()))
                .await?;
            // Wait briefly for client info, then send a genuine TCP RST via SO_LINGER=0.
            let _ = tokio::time::timeout(Duration::from_millis(200), c.read()).await;
            let Conn { reader, writer } = c;
            if let Ok(reunited) = reader.into_inner().reunite(writer.into_inner()) {
                force_rst(reunited);
            }
        }
        FaultBackendMode::FloodPlay {
            name,
            payload_bytes,
            count,
        } => {
            let mut c = Conn::new(stream);
            fault_backend_complete_login(&mut c).await?;
            fault_backend_complete_config_and_welcome(&mut c, name).await?;
            // Wait for the client to trigger the flood (so join/config completes deterministically).
            let _trigger = c.read().await?;
            // Send incompressible pseudo-random bytes in Play packets (id 0x55: unused passthrough).
            let mut payload = vec![0u8; payload_bytes];
            for (i, b) in payload.iter_mut().enumerate() {
                *b = ((i.wrapping_mul(131) ^ (i >> 3)) & 0xFF) as u8;
            }
            let pkt = Packet::new(0x55, payload);
            for _ in 0..count {
                if c.send(&pkt).await.is_err() {
                    break;
                }
            }
            let _keep_open = c;
            std::future::pending::<()>().await;
        }
        FaultBackendMode::StopReadingInPlay { name } => {
            let mut c = Conn::new(stream);
            fault_backend_complete_login(&mut c).await?;
            fault_backend_complete_config_and_welcome(&mut c, name).await?;
            // Stop reading completely while holding the socket open.
            let _keep_open = c;
            std::future::pending::<()>().await;
        }
        FaultBackendMode::ZipBombInPlay {
            name,
            claimed_uncompressed,
            packet_id,
        } => {
            let mut c = Conn::new(stream);
            fault_backend_complete_login(&mut c).await?;
            fault_backend_complete_config_and_welcome(&mut c, name).await?;
            let bomb = build_zip_bomb_frame(claimed_uncompressed, packet_id as u8);
            c.writer.write_raw_test_bytes(&bomb).await;
            let _keep_open = c;
            std::future::pending::<()>().await;
        }
        FaultBackendMode::SlowStatusPing { delay } => {
            let mut c = Conn::new(stream);
            let hs = c.read().await?;
            let mut r = hs.reader();
            let _proto = r.varint()?;
            let _host = r.string(255)?;
            let _port = r.u16()?;
            let state = r.varint()?;
            if state == 1 {
                let _req = c.read().await?;
                tokio::time::sleep(delay).await;
                let json = serde_json::json!({
                    "version": { "name": "1.21.1", "protocol": PROTO },
                    "players": { "max": 20, "online": 0 },
                    "description": { "text": "slow backend" }
                })
                .to_string();
                let mut w = Writer::new();
                w.string(&json);
                c.send(&w.packet(0x00)).await?;
            }
        }
    }
    Ok(())
}

/// Fake client helper: opens TCP and sends a partial frame (VarInt length = 40 + 2 bytes), then stalls.
pub(super) async fn client_partial_frame_and_stall(addr: std::net::SocketAddr) -> TcpStream {
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(&[40u8, 0x00, 0x7F]).await.unwrap();
    s
}

/// Fake client helper: trickles `bytes` one byte every `interval`, returning `Ok(true)` if the
/// server closed the connection before all bytes were sent.
pub(super) async fn client_slowloris_trickle(
    addr: std::net::SocketAddr,
    bytes: &[u8],
    interval: Duration,
) -> bool {
    let Ok(mut s) = TcpStream::connect(addr).await else {
        return true;
    };
    for &b in bytes {
        if s.write_all(&[b]).await.is_err() {
            return true;
        }
        tokio::time::sleep(interval).await;
    }
    let mut buf = [0u8; 16];
    matches!(
        tokio::time::timeout(
            interval * 2,
            tokio::io::AsyncReadExt::read(&mut s, &mut buf)
        )
        .await,
        Ok(Ok(0)) | Ok(Err(_))
    )
}

/// Fake client helper: sends a 3-byte VarInt announcing a 2 MiB (`2_097_151`) frame, then stalls.
pub(super) async fn client_2mib_header_and_stall(addr: std::net::SocketAddr) -> TcpStream {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let mut header = Vec::new();
    crate::protocol::write_varint(&mut header, 2_097_151);
    header.push(0x00); // 1 byte of body, then stall
    let _ = s.write_all(&header).await;
    s
}

/// Fake client helper: completes login + config + enters Play, then returns the raw split
/// connection without reading any further packets.
pub(super) async fn client_join_then_stop_reading(
    proxy: std::net::SocketAddr,
    name: &str,
) -> (Conn, String) {
    join_as(proxy, name, "localhost", None).await
}

/// Joins through `proxy` tolerating multiple `sweep:server` / registry packets during Config
/// (as happens when a first backend stalls or RSTs mid-configuration and Sweep falls back).
/// Returns `(conn, final_server_name, chat_messages_seen_before_commands)`.
pub(super) async fn join_as_resilient(
    proxy: std::net::SocketAddr,
    name: &str,
    host: &str,
) -> (Conn, String, Vec<String>) {
    let mut c = Conn::new(TcpStream::connect(proxy).await.unwrap());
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
    c.send(&Packet::new(0x00, vec![1, 2, 3])).await.unwrap();

    let mut server = String::new();
    loop {
        let p = read(&mut c).await;
        match p.id {
            0x01 => {
                let mut r = p.reader();
                if r.string(64).ok().as_deref() == Some("sweep:server") {
                    server = String::from_utf8(r.remaining().to_vec()).unwrap();
                }
            }
            0x03 => {
                c.send(&Packet::new(0x03, vec![])).await.unwrap();
                break;
            }
            _ => {}
        }
    }

    let mut chats = Vec::new();
    loop {
        let p = read(&mut c).await;
        if p.id == 0x6C {
            chats.push(String::from_utf8_lossy(&p.data).into_owned());
        } else if p.id == 0x11 {
            break;
        }
    }
    (c, server, chats)
}

/// A fake backend that supports real Play Login packets (for limbo capture & restart testing),
/// status pings, and abrupt crash/restart on the exact same TCP port.
pub(super) struct RestartableBackend {
    pub(super) addr: String,
    crash_tx: tokio::sync::broadcast::Sender<()>,
    accept_task: Option<tokio::task::JoinHandle<()>>,
}

impl RestartableBackend {
    pub(super) async fn start(name: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (crash_tx, _) = tokio::sync::broadcast::channel(4);
        let task = Self::spawn_accept(listener, name, crash_tx.clone());
        Self {
            addr,
            crash_tx,
            accept_task: Some(task),
        }
    }

    /// Abruptly kills the listener and drops every active connection with TCP RST.
    pub(super) fn crash(&mut self) {
        if let Some(t) = self.accept_task.take() {
            t.abort();
        }
        let _ = self.crash_tx.send(());
    }

    /// Re-binds the exact same port and resumes accepting connections and status pings.
    pub(super) async fn restart(&mut self, name: &'static str) {
        let mut last_err = None;
        for _ in 0..20 {
            match TcpListener::bind(&self.addr).await {
                Ok(listener) => {
                    self.accept_task =
                        Some(Self::spawn_accept(listener, name, self.crash_tx.clone()));
                    return;
                }
                Err(e) => {
                    last_err = Some(e);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        }
        panic!("failed to rebind {} after crash: {:?}", self.addr, last_err);
    }

    fn spawn_accept(
        listener: TcpListener,
        name: &'static str,
        crash_tx: tokio::sync::broadcast::Sender<()>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let mut rx = crash_tx.subscribe();
                tokio::spawn(async move {
                    let _ = Self::handle_conn(stream, name, &mut rx).await;
                });
            }
        })
    }

    async fn handle_conn(
        stream: TcpStream,
        name: &str,
        crash_rx: &mut tokio::sync::broadcast::Receiver<()>,
    ) -> anyhow::Result<()> {
        let mut c = Conn::new(stream);
        let hs = c.read().await?;
        let mut r = hs.reader();
        let _proto = r.varint()?;
        let _host = r.string(255)?;
        let _port = r.u16()?;
        let next_state = r.varint()?;
        if next_state == 1 {
            let _req = c.read().await?;
            let json = serde_json::json!({
                "version": { "name": "1.21.1", "protocol": PROTO },
                "players": { "max": 20, "online": 0 },
                "description": { "text": format!("server {name}") }
            })
            .to_string();
            let mut w = Writer::new();
            w.string(&json);
            c.send(&w.packet(0x00)).await?;
            return Ok(());
        }

        let _start = c.read().await?;
        let mut w = Writer::new();
        w.varint(16);
        c.send(&w.packet(0x03)).await?;
        c.set_compression(16);
        let mut w = Writer::new();
        w.varint(7).string("velocity:player_info").bytes(&[4]);
        c.send(&w.packet(0x04)).await?;
        let _resp = c.read().await?;
        c.send(&Packet::new(0x02, vec![])).await?;
        let _ack = c.read().await?;

        // Config phase with minimal valid dimension_type registry (so limbo captures it cleanly).
        let mut w = Writer::new();
        w.string("sweep:server").bytes(name.as_bytes());
        c.send(&w.packet(0x01)).await?;
        let mut reg = Writer::new();
        reg.string("minecraft:dimension_type")
            .varint(1)
            .string("minecraft:overworld")
            .bool(false);
        c.send(&reg.packet(0x07)).await?;
        loop {
            let p = c.read().await?;
            if p.id == 0x00 {
                break;
            }
        }
        c.send(&Packet::new(0x03, vec![])).await?;
        loop {
            let p = c.read().await?;
            if p.id == 0x03 {
                break;
            }
        }

        // Valid 1.21.1 Play Login packet (id 0x2B) so limbo captures it cleanly.
        let mut login = Writer::new();
        login
            .bytes(&42i32.to_be_bytes())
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
            .bytes(&0i64.to_be_bytes())
            .bytes(&[0u8, 255u8, 0u8, 0u8, 0u8, 0u8, 0u8]);
        c.send(&login.packet(0x2B)).await?;

        let mut w = Writer::new();
        w.bytes(
            &crate::component::Text::new()
                .push(format!("welcome to {name}"), "white")
                .encode(PROTO),
        )
        .bytes(&[0]);
        c.send(&w.packet(0x6C)).await?;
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
            tokio::select! {
                _ = crash_rx.recv() => {
                    let Conn { reader, writer } = c;
                    if let Ok(reunited) = reader.into_inner().reunite(writer.into_inner()) {
                        force_rst(reunited);
                    }
                    return Ok(());
                }
                res = c.reader.read() => {
                    match res? {
                        Some(_) => {}
                        None => return Ok(()),
                    }
                }
            }
        }
    }
}

impl Drop for RestartableBackend {
    fn drop(&mut self) {
        self.crash();
    }
}
