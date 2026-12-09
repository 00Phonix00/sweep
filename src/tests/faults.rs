//! Fault-injection and reliability tests: misbehaving backends, misbehaving clients,
//! timeouts, bounded send buffers, zip bombs, pre-login memory bounds, and runtime kill switches.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use super::helpers::*;
use crate::anticheat::AntiCheatConfig;
use crate::codec::{self, Conn};
use crate::config::{PingPassthrough, TimeoutsConfig};
use crate::console::{self, Outcome};
use crate::limbo::{Capture, LimboConfig};
use crate::limits::LimitsConfig;
use crate::protocol::{Packet, Writer};
use crate::session::Feature;
use crate::vanish::VanishConfig;

fn valid_capture_767() -> Capture {
    let mut reg = Writer::new();
    reg.string("minecraft:dimension_type")
        .varint(1)
        .string("minecraft:overworld")
        .bool(false);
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
    Capture::new(PROTO, vec![reg.packet(0x07)], login.0)
}

/// Fault 1a: backends that accept TCP but never send, stall mid-login, or send a partial frame
/// during login must time out after `[timeouts] backend_login_ms` and fall back cleanly.
#[tokio::test]
async fn fault_backend_login_hangs_timeout_and_fallback() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let silent = fault_backend(FaultBackendMode::AcceptNeverSend).await;
    let mid_login = fault_backend(FaultBackendMode::StallMidLogin).await;
    let partial = fault_backend(FaultBackendMode::PartialFrameInLogin).await;
    let good = fake_backend("good", ev_tx).await;

    let (proxy_addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            try_servers: Some(vec![
                "silent".into(),
                "mid_login".into(),
                "partial".into(),
                "good".into(),
            ]),
            timeouts: TimeoutsConfig {
                backend_login_ms: 150,
                ..Default::default()
            },
            ..Default::default()
        },
        &[
            ("silent", silent.clone()),
            ("mid_login", mid_login.clone()),
            ("partial", partial.clone()),
            ("good", good),
        ],
    )
    .await;

    let (c, server) = tokio::time::timeout(
        Duration::from_secs(3),
        join_as(proxy_addr, "LoginFallback", "localhost", None),
    )
    .await
    .expect("player must not hang forever during backend login");
    assert_eq!(server, "good");
    assert_eq!(proxy.metrics.disconnect_count("backend_login_timeout"), 3);
    drop(c.writer);

    // When all backends hang during login and limbo is disabled, player receives a clear disconnect.
    let (proxy_down, proxy2, _dir2) = start_proxy_with(
        ProxyOpts {
            try_servers: Some(vec!["silent".into()]),
            timeouts: TimeoutsConfig {
                backend_login_ms: 120,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("silent", silent.clone())],
    )
    .await;

    let mut c2 = Conn::new(TcpStream::connect(proxy_down).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c2.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("AllHung").uuid(&uuid::Uuid::nil());
    c2.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c2, 0x03).await;
    c2.set_compression(64);
    expect(&mut c2, 0x02).await;
    c2.send(&Packet::new(0x03, vec![])).await.unwrap();
    let disc = expect(&mut c2, 0x02).await; // cfg_cb_disconnect in 1.21.1
    assert!(
        contains(&disc.data, "timed out"),
        "expected clear timeout reason in disconnect, got {:?}",
        String::from_utf8_lossy(&disc.data)
    );
    assert_eq!(proxy2.metrics.disconnect_count("backend_login_timeout"), 1);
    assert_eq!(proxy2.metrics.disconnect_count("no_server_available"), 1);

    // When all backends hang during login and limbo.join_when_down is enabled, player lands in limbo.
    let (proxy_limbo_addr, proxy_limbo, _dir3) = start_proxy_with(
        ProxyOpts {
            try_servers: Some(vec!["silent".into()]),
            timeouts: TimeoutsConfig {
                backend_login_ms: 120,
                ..Default::default()
            },
            limbo: LimboConfig {
                enabled: true,
                join_when_down: true,
                probe: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("silent", silent)],
    )
    .await;
    proxy_limbo.limbo.insert(valid_capture_767());

    let mut c3 = Conn::new(TcpStream::connect(proxy_limbo_addr).await.unwrap());
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c3.send(&w.packet(0x00)).await.unwrap();
    let mut w = Writer::new();
    w.string("HungToLimbo").uuid(&uuid::Uuid::nil());
    c3.send(&w.packet(0x00)).await.unwrap();
    expect(&mut c3, 0x03).await;
    c3.set_compression(64);
    expect(&mut c3, 0x02).await;
    c3.send(&Packet::new(0x03, vec![])).await.unwrap();
    let _reg = read_until(&mut c3, 0x07).await;
    let _fin = read_until(&mut c3, 0x03).await;
    c3.send(&Packet::new(0x03, vec![])).await.unwrap();
    let _play_login = read_until(&mut c3, 0x2B).await;
    assert_eq!(proxy_limbo.server_players("limbo"), 1);
}

/// Fault 1b: backends that stall mid-configuration (or send a partial frame in config) must time out
/// within `backend_login_ms` and fall back to the next `try` server—both on initial join and mid-switch.
#[tokio::test]
async fn fault_backend_stall_mid_config_falls_back() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let bad = fault_backend(FaultBackendMode::StallMidConfig { name: "bad" }).await;
    let partial_cfg = fault_backend(FaultBackendMode::PartialFrameInConfig).await;
    let good = fake_backend("good", ev_tx).await;

    let (proxy_addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: true,
            try_servers: Some(vec!["bad".into(), "partial_cfg".into(), "good".into()]),
            timeouts: TimeoutsConfig {
                backend_login_ms: 200,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("bad", bad), ("partial_cfg", partial_cfg), ("good", good)],
    )
    .await;

    let (mut c, server, chats) = tokio::time::timeout(
        Duration::from_secs(3),
        join_as_resilient(proxy_addr, "StallCfg", "localhost"),
    )
    .await
    .expect("player should not be stuck on loading screen");
    assert_eq!(server, "good");
    assert!(
        chats.iter().any(|m| m.contains("welcome to good")),
        "expected welcome from fallback server, got {chats:?}"
    );
    assert_eq!(proxy.metrics.disconnect_count("backend_config_timeout"), 2);

    // Mid-switch seamless stall: `/server bad` while on `good` must time out and fall back to `good`.
    command(&mut c, "server bad").await;
    let mut saw_good = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let p = tokio::time::timeout(Duration::from_secs(2), c.read())
            .await
            .expect("switch fallback timed out")
            .expect("player must not be disconnected on mid-switch config stall");
        if p.id == 0x69 {
            // Reconfigure fallback
            c.send(&Packet::new(0x0C, vec![])).await.unwrap();
        } else if p.id == 0x03 {
            // Finish config (only in Config state; harmless check by server state)
            let _ = c.send(&Packet::new(0x03, vec![])).await;
        } else if p.id == 0x6C && contains(&p.data, "welcome to good") {
            saw_good = true;
            break;
        }
    }
    assert!(
        saw_good,
        "expected fallback back to `good` after seamless stall"
    );
    assert_eq!(proxy.server_players("good"), 1);
    assert!(proxy.metrics.disconnect_count("backend_config_timeout") >= 3);
}

/// Fault 2: backend that hangs completely silent during Play (connection stays open, no keep-alives)
/// is detected via `[timeouts] backend_idle_ms` and treated as a backend crash (fallback & limbo).
#[tokio::test]
async fn fault_backend_hang_in_play_detected_and_falls_back() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let hung = fault_backend(FaultBackendMode::HangInPlay { name: "hung" }).await;
    let good = fake_backend("good", ev_tx).await;

    let (proxy_addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: false,
            try_servers: Some(vec!["hung".into(), "good".into()]),
            timeouts: TimeoutsConfig {
                backend_login_ms: 2000,
                backend_idle_ms: 250,
            },
            ..Default::default()
        },
        &[("hung", hung.clone()), ("good", good)],
    )
    .await;

    let (mut c, first) = join_as(proxy_addr, "PlayHung", "localhost", None).await;
    assert_eq!(first, "hung");

    // Client stays active while backend sends nothing at all.
    c.send(&Packet::new(0x18, 123i64.to_be_bytes().to_vec()))
        .await
        .unwrap();

    // Proxy should detect backend silence after ~250 ms and fall back to `good`.
    let start_cfg = tokio::time::timeout(Duration::from_secs(2), read_until(&mut c, 0x69))
        .await
        .expect("backend_idle_ms must trigger fallback to good");
    assert_eq!(start_cfg.id, 0x69);
    c.send(&Packet::new(0x0C, vec![])).await.unwrap();
    let srv = client_configure(&mut c).await;
    assert_eq!(srv, "good");
    assert_eq!(proxy.server_players("good"), 1);
    assert_eq!(proxy.metrics.disconnect_count("backend_idle_timeout"), 1);

    // Also verify sole hung backend falls back to limbo when `limbo.fallback = true`.
    let (limbo_addr, limbo_proxy, _dir2) = start_proxy_with(
        ProxyOpts {
            try_servers: Some(vec!["hung".into()]),
            timeouts: TimeoutsConfig {
                backend_login_ms: 2000,
                backend_idle_ms: 200,
            },
            limbo: LimboConfig {
                enabled: true,
                fallback: true,
                probe: false,
                ..Default::default()
            },
            ..Default::default()
        },
        &[("hung", hung)],
    )
    .await;
    limbo_proxy.limbo.insert(valid_capture_767());

    let (mut c2, first2) = join_as(limbo_addr, "PlayHungLimbo", "localhost", None).await;
    assert_eq!(first2, "hung");
    // Wait for fallback to limbo (Play system chat mentioning "went down" + limbo gamemode/commands).
    let went_down = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let p = read(&mut c2).await;
            if p.id == 0x6C && contains(&p.data, "went down") {
                return p;
            }
        }
    })
    .await
    .expect("sole hung backend must move player to limbo");
    assert!(contains(&went_down.data, "limbo"));
    assert_eq!(limbo_proxy.server_players("limbo"), 1);
    assert_eq!(
        limbo_proxy.metrics.disconnect_count("backend_idle_timeout"),
        1
    );
}

/// Fault 3a: client stops reading while backend floods data -> bounded outbound buffer
/// (`[limits] client_send_buffer_bytes`) disconnects the stalled client without blocking others.
#[tokio::test]
async fn fault_client_stops_reading_bounded_buffer_and_isolation() {
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let flood = fault_backend(FaultBackendMode::FloodPlay {
        name: "flood",
        payload_bytes: 16 * 1024,
        count: 600,
    })
    .await;
    let healthy = fake_backend("healthy", ev_tx).await;

    let (proxy_addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            try_servers: Some(vec!["flood".into()]),
            forced_hosts: std::collections::BTreeMap::from([(
                "healthy.test".into(),
                vec!["healthy".into()],
            )]),
            limits: Some(LimitsConfig {
                client_send_buffer_bytes: 64 * 1024,
                exempt: vec!["127.0.0.0/8".into(), "::1".into()],
                ..Default::default()
            }),
            ..Default::default()
        },
        &[("flood", flood), ("healthy", healthy)],
    )
    .await;

    // Healthy player joins `healthy`.
    let (mut good_c, good_srv) = join_as(proxy_addr, "GoodPlayer", "healthy.test", None).await;
    assert_eq!(good_srv, "healthy");

    // Slow player joins `flood`, triggers the flood, and stops reading completely (socket stays open!).
    let (mut stalled_c, flood_srv) =
        client_join_then_stop_reading(proxy_addr, "StalledClient").await;
    assert_eq!(flood_srv, "flood");
    command(&mut stalled_c, "flood").await;
    let _hold_open = stalled_c;

    // Meanwhile, the healthy player must continue exchanging packets unimpeded.
    command(&mut good_c, "keepalive").await;
    let ka = read_until(&mut good_c, 0x26).await;
    assert_eq!(ka.reader().i64().unwrap(), 987_654_321);

    // Wait for the stalled client's outbound buffer to overflow and disconnect it.
    let mut disconnected = false;
    for _ in 0..100 {
        if proxy.server_players("flood") == 0
            && proxy
                .metrics
                .disconnect_count("client_send_buffer_exceeded")
                >= 1
        {
            disconnected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        disconnected,
        "stalled client must be disconnected when client_send_buffer_bytes is exceeded (players={}, metric={})",
        proxy.server_players("flood"),
        proxy
            .metrics
            .disconnect_count("client_send_buffer_exceeded")
    );
    // Healthy player is still online and responsive.
    assert_eq!(proxy.server_players("healthy"), 1);
    command(&mut good_c, "pingtest").await;
    while let Ok(ev) = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv()).await {
        if ev.as_deref() == Some("healthy:command:pingtest") {
            return;
        }
    }
    panic!("healthy player command did not reach backend");
}

/// Fault 3b: backend stops reading while client floods Play packets -> bounded backend outbound
/// buffer drops the stalled backend promptly and falls back to a healthy server.
#[tokio::test]
async fn fault_backend_stops_reading_bounded_buffer_falls_back() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let stalled = fault_backend(FaultBackendMode::StopReadingInPlay { name: "stalled" }).await;
    let good = fake_backend("good", ev_tx).await;

    let (proxy_addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: false,
            try_servers: Some(vec!["stalled".into(), "good".into()]),
            timeouts: TimeoutsConfig {
                backend_login_ms: 2000,
                backend_idle_ms: 30_000, // much longer than test timeout to prove buffer cap triggered it
            },
            limits: Some(LimitsConfig {
                client_send_buffer_bytes: 64 * 1024,
                exempt: vec!["127.0.0.0/8".into(), "::1".into()],
                ..Default::default()
            }),
            ..Default::default()
        },
        &[("stalled", stalled), ("good", good)],
    )
    .await;

    let (c, first) = join_as(proxy_addr, "Flooder", "localhost", None).await;
    assert_eq!(first, "stalled");

    // Flood incompressible passthrough packets (id 0x55) from client toward the non-reading backend.
    let mut payload = vec![0u8; 16 * 1024];
    for (i, b) in payload.iter_mut().enumerate() {
        *b = ((i.wrapping_mul(173) ^ (i >> 2)) & 0xFF) as u8;
    }
    let pkt = Packet::new(0x55, payload);
    let mut w = c.writer;
    let mut r = c.reader;

    let flood_task = tokio::spawn(async move {
        for _ in 0..600 {
            if w.write(&pkt).await.is_err() {
                break;
            }
        }
        w
    });

    // Wait for proxy to drop stalled backend and send play_cb_start_config (0x69) to fall back to `good`.
    let got_reconfig = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let p = r
                .read()
                .await
                .unwrap()
                .expect("client should not be dropped");
            if p.id == 0x69 {
                return p;
            }
        }
    })
    .await
    .expect("proxy must drop stalled backend via send buffer cap and start fallback");
    assert_eq!(got_reconfig.id, 0x69);

    flood_task.abort();
    assert!(
        proxy
            .metrics
            .disconnect_count("backend_send_buffer_exceeded")
            >= 1,
        "expected backend_send_buffer_exceeded metric"
    );
    assert_eq!(proxy.server_players("good"), 1);
}

/// Fault 4a: slowloris client trickling 1 byte per 200 ms and partial-frame stall before login
/// are bounded and closed by `login_timeout_secs`, recording `login_timeout` metrics.
#[tokio::test]
async fn fault_slowloris_and_partial_frame_pre_login_timed_out() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let (proxy_addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            limits: Some(LimitsConfig {
                login_timeout_secs: 1,
                exempt: vec!["127.0.0.0/8".into(), "::1".into()],
                ..Default::default()
            }),
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;

    let mut partial = client_partial_frame_and_stall(proxy_addr).await;
    let mut trickle_payload = vec![0x10u8; 20];
    trickle_payload[0] = 19;
    let slowloris_closed = tokio::spawn(async move {
        client_slowloris_trickle(proxy_addr, &trickle_payload, Duration::from_millis(200)).await
    });

    let mut buf = [0u8; 16];
    let partial_res = tokio::time::timeout(Duration::from_secs(3), partial.read(&mut buf)).await;
    assert!(
        matches!(partial_res, Ok(Ok(0)) | Ok(Err(_))),
        "expected partial-frame client to be closed by login_timeout_secs, got {partial_res:?}"
    );
    assert!(
        slowloris_closed.await.unwrap(),
        "expected slowloris client to be closed by login_timeout_secs"
    );
    assert!(
        proxy.metrics.disconnect_count("login_timeout") >= 2,
        "expected >= 2 login_timeout disconnect metrics, got {}",
        proxy.metrics.disconnect_count("login_timeout")
    );
}

/// Fault 4b: client sends a 2 MiB frame header pre-login and stalls -> rejected immediately
/// before buffering 2 MiB, recording `protocol_error`.
#[tokio::test]
async fn fault_client_2mib_header_pre_login_rejected_immediately() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let (proxy_addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let mut s = client_2mib_header_and_stall(proxy_addr).await;
    let mut buf = [0u8; 32];
    let closed = tokio::time::timeout(Duration::from_millis(500), s.read(&mut buf)).await;
    assert!(
        matches!(closed, Ok(Ok(0)) | Ok(Err(_))),
        "expected immediate close on 2 MiB pre-login frame header, got {closed:?}"
    );
    for _ in 0..20 {
        if proxy.metrics.disconnect_count("protocol_error") >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(proxy.metrics.disconnect_count("protocol_error") >= 1);
}

/// Fault 5: 100 MiB zip bomb (honest 100 MiB header and lying 500-byte header) from both client
/// and backend is rejected cleanly without allocating 100 MiB.
#[tokio::test]
async fn fault_zip_bomb_rejected_without_allocating() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let bomb_backend = fault_backend(FaultBackendMode::ZipBombInPlay {
        name: "bomb",
        claimed_uncompressed: 100 * 1024 * 1024 + 1,
        packet_id: 0x6C,
    })
    .await;

    let (proxy_addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: false,
            try_servers: Some(vec!["a".into()]),
            forced_hosts: std::collections::BTreeMap::from([(
                "bomb.test".into(),
                vec!["bomb".into()],
            )]),
            ..Default::default()
        },
        &[("a", a), ("bomb", bomb_backend)],
    )
    .await;

    // Sanity-check that the generated zip bomb is a valid zlib stream starting with `[0x06, 0, ...]`.
    {
        use std::io::Read as _;
        let zlib = zip_bomb_100mib_zlib(0x06);
        let mut prefix = vec![0u8; 1024];
        flate2::read::ZlibDecoder::new(&zlib[..])
            .read_exact(&mut prefix)
            .expect("zip bomb must be valid zlib");
        assert_eq!(prefix[0], 0x06);
        assert!(prefix[1..].iter().all(|&b| b == 0));
    }

    // Client -> proxy Case 1: Honest header claiming 100 MiB uncompressed.
    let (mut c1, _) = join_as(proxy_addr, "BombHonest", "localhost", None).await;
    let bomb1 = build_zip_bomb_frame(100 * 1024 * 1024 + 1, 0x06);
    c1.writer.write_raw_test_bytes(&bomb1).await;
    let res1 = tokio::time::timeout(Duration::from_secs(2), c1.read()).await;
    assert!(
        matches!(res1, Ok(Err(_))),
        "expected connection closed on 100 MiB claimed zip bomb, got {res1:?}"
    );

    // Client -> proxy Case 2: Lying header claiming 500 bytes on inspected Chat (0x06) packet.
    let (mut c2, _) = join_as(proxy_addr, "BombLying", "localhost", None).await;
    let bomb2 = build_zip_bomb_frame(500, 0x06);
    c2.writer.write_raw_test_bytes(&bomb2).await;
    let res2 = tokio::time::timeout(Duration::from_secs(2), c2.read()).await;
    assert!(
        matches!(res2, Ok(Err(_))),
        "expected connection closed on lying-header zip bomb, got {res2:?}"
    );
    for _ in 0..20 {
        if proxy.metrics.disconnect_count("client_protocol_error") >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(proxy.metrics.disconnect_count("client_protocol_error") >= 2);

    // Backend -> proxy Case 3: Backend sends 100 MiB zip bomb in Play; proxy drops bad backend
    // and falls back the player to healthy server `a`.
    let (mut c3, first) = join_as(proxy_addr, "BackendBomb", "bomb.test", None).await;
    assert_eq!(first, "bomb");
    let start_cfg = read_until(&mut c3, 0x69).await;
    assert_eq!(start_cfg.id, 0x69);
    c3.send(&Packet::new(0x0C, vec![])).await.unwrap();
    let fallback_srv = client_configure(&mut c3).await;
    assert_eq!(fallback_srv, "a");
    assert!(proxy.metrics.disconnect_count("backend_protocol_error") >= 1);
}

/// Fault 6a: abrupt TCP RST from backend mid-switch falls back to `try` server and leaves
/// session state (anticheat, vanish, tab/commands) consistent afterwards.
#[tokio::test]
async fn fault_backend_rst_mid_switch_and_state_consistency() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;
    let rst = fault_backend(FaultBackendMode::RstMidConfig {
        name: "rst",
        registry: "modded-registry",
    })
    .await;

    let (proxy_addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: false,
            try_servers: Some(vec!["a".into()]),
            anticheat: AntiCheatConfig {
                enabled: true,
                bad_packets: true,
                vl_kick: 100,
                ..Default::default()
            },
            vanish: VanishConfig {
                enabled: true,
                storage_file: String::new(),
                ..Default::default()
            },
            ..Default::default()
        },
        &[("a", a), ("rst", rst)],
    )
    .await;

    let (mut c, first) = join_as(proxy_addr, "RstPlayer", "localhost", None).await;
    assert_eq!(first, "a");
    let (_viewer, _) = join_as(proxy_addr, "Viewer", "localhost", None).await;

    // Vanish RstPlayer before the mid-switch RST.
    let uuid = crate::auth::offline_uuid("RstPlayer");
    assert!(proxy.set_vanish_online(uuid, true, false, false));
    assert!(proxy.is_vanished(uuid));
    assert_eq!(proxy.visible_online(), 1); // only Viewer is visible

    // Switch to `rst` (non-seamless): `rst` abruptly sends TCP RST mid-config.
    command(&mut c, "server rst").await;
    let start_cfg = read_until(&mut c, 0x69).await;
    assert_eq!(start_cfg.id, 0x69);
    c.send(&Packet::new(0x0C, vec![])).await.unwrap();

    // Expect fallback back to `a` in Config state rather than disconnect.
    let mut saw_welcome = false;
    let mut saw_commands = false;
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let p = c
                .read()
                .await
                .expect("player should fall back, not disconnect");
            if p.id == 0x03 {
                c.send(&Packet::new(0x03, vec![])).await.unwrap();
                break;
            }
        }
        loop {
            let p = read(&mut c).await;
            if p.id == 0x6C && contains(&p.data, "welcome to a") {
                saw_welcome = true;
            } else if p.id == 0x11 && contains(&p.data, "spawn") {
                saw_commands = true;
                break;
            }
        }
    })
    .await
    .expect("fallback back to `a` timed out");

    assert!(saw_welcome && saw_commands);
    assert_eq!(proxy.server_players("a"), 2);

    // State consistency checks after fallback:
    // 1. Vanish state is preserved.
    assert!(proxy.is_vanished(uuid));
    assert_eq!(proxy.visible_online(), 1);
    assert_eq!(proxy.visible_server_players("a"), 1);

    // 2. Anticheat is active and catches a bad packet (pitch = 120.0) cleanly after fallback.
    // First send a fake play_cb_login wasn't sent by fake_backend, so awaiting_login becomes false
    // once any play packet reached client (welcome to a already did!).
    let mut bad_rot = Writer::new();
    bad_rot
        .bytes(&0.0f32.to_be_bytes()) // yaw
        .bytes(&120.0f32.to_be_bytes()) // impossible pitch > 90
        .bool(true);
    c.send(&bad_rot.packet(0x1C)).await.unwrap(); // play_sb_move_rot in 1.21.1
    let mut flagged = false;
    for _ in 0..40 {
        let rendered = proxy.metrics.render(proxy.as_ref());
        if rendered.contains("sweep_anticheat_flags_total{check=\"bad_packets\"}") {
            flagged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        flagged,
        "anticheat must continue flagging bad packets cleanly after mid-switch RST fallback"
    );
}

/// Fault 6b: sole backend restarts abruptly while player is connected -> player falls back to
/// limbo and automatically reconnects once the backend comes back up, with consistent state.
#[tokio::test]
async fn fault_backend_restart_limbo_fallback_and_auto_reconnect() {
    let mut main_srv = RestartableBackend::start("main").await;

    let (proxy_addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            seamless: true,
            try_servers: Some(vec!["main".into()]),
            limbo: LimboConfig {
                enabled: true,
                fallback: true,
                probe: false,
                reconnect: true,
                reconnect_delay_ms: 20,
                ..Default::default()
            },
            vanish: VanishConfig {
                enabled: true,
                storage_file: String::new(),
                ..Default::default()
            },
            ..Default::default()
        },
        &[("main", main_srv.addr.clone())],
    )
    .await;

    // Initial ping records `main` as online.
    crate::ping::ping_all(&proxy).await;
    assert!(proxy.status("main").is_some_and(|s| !s.is_offline()));

    let (mut c, srv, _) = join_as_resilient(proxy_addr, "RestartPlayer", "localhost").await;
    assert_eq!(srv, "main");
    let uuid = crate::auth::offline_uuid("RestartPlayer");
    assert!(proxy.set_vanish_online(uuid, true, false, false));

    // Crash `main` abruptly with TCP RST -> player lands in limbo.
    main_srv.crash();
    let went_down = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let p = read(&mut c).await;
            if p.id == 0x6C && contains(&p.data, "went down") {
                return p;
            }
        }
    })
    .await
    .expect("player should fall back to limbo when sole backend crashes");
    assert!(contains(&went_down.data, "limbo"));
    assert_eq!(proxy.server_players("limbo"), 1);
    assert!(proxy.is_vanished(uuid));

    // Probe detects `main` is offline.
    crate::ping::ping_all(&proxy).await;
    assert!(proxy.status("main").is_some_and(|s| s.is_offline()));

    // Restart `main` on the same port -> `ping_all` detects recovery -> limbo auto-reconnects!
    main_srv.restart("main").await;
    crate::ping::ping_all(&proxy).await;
    assert!(proxy.status("main").is_some_and(|s| !s.is_offline()));

    let reconnected = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let p = read(&mut c).await;
            if p.id == 0x6C && contains(&p.data, "welcome to main") {
                return true;
            }
        }
    })
    .await
    .expect("player should auto-reconnect from limbo after backend restarts");
    assert!(reconnected);
    assert_eq!(proxy.server_players("main"), 1);
    assert_eq!(proxy.server_players("limbo"), 0);
    assert!(proxy.is_vanished(uuid));
}

/// Fault 7: 500 idle half-open pre-login connections stay under a strict memory budget,
/// per-IP connection limits protect against single-IP floods, and legit logins still succeed.
#[tokio::test]
async fn fault_500_idle_pre_login_memory_budget_and_limits() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;

    // Direct codec check: idle pre-login connection uses <= 1 KiB buffer and allocates no Decompress.
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (cli, srv) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let _cli = cli.unwrap();
        let mut conn = Conn::new(srv.unwrap().0);
        conn.set_max_frame(codec::PRE_LOGIN_MAX_FRAME);
        assert_eq!(conn.reader.buffer_capacity(), 0);
        assert!(!conn.reader.has_decompress());
        let _ = tokio::time::timeout(Duration::from_millis(20), conn.read()).await;
        assert!(
            conn.reader.buffer_capacity() <= 1024,
            "idle pre-login read buffer must be <= 1024 bytes, got {}",
            conn.reader.buffer_capacity()
        );
        assert!(
            !conn.reader.has_decompress(),
            "idle pre-login connection must not eagerly allocate zlib Decompress state"
        );
    }

    // Part A: Per-IP connection limits protect against a single abusive IP while letting another IP log in.
    let (limited_addr, limited_proxy, _dir_a) = start_proxy_with(
        ProxyOpts {
            proxy_protocol: true,
            limits: Some(LimitsConfig {
                connections_per_ip_per_sec: 100,
                max_connections_per_ip: 8,
                login_timeout_secs: 30,
                exempt: vec![],
                ..Default::default()
            }),
            ..Default::default()
        },
        &[("a", a.clone())],
    )
    .await;

    let mut abusive = Vec::with_capacity(32);
    for port in 40000..40032u16 {
        let mut s = TcpStream::connect(limited_addr).await.unwrap();
        let hdr = format!("PROXY TCP4 198.51.100.10 127.0.0.1 {port} 25565\r\n");
        let _ = s.write_all(hdr.as_bytes()).await;
        abusive.push(s);
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        limited_proxy.pre_login_connections() <= 8,
        "per-IP max_connections_per_ip=8 must cap single IP at <= 8, got {}",
        limited_proxy.pre_login_connections()
    );
    let legit_hdr = b"PROXY TCP4 203.0.113.5 127.0.0.1 50000 25565\r\n";
    let (_legit_c, srv) = join_as(limited_addr, "LegitIp", "localhost", Some(legit_hdr)).await;
    assert_eq!(srv, "a");
    drop(abusive);

    // Part B: 500 concurrent accepted idle half-open pre-login connections stay under memory budget
    // and a legitimate login still succeeds meanwhile.
    let (proxy_addr, proxy, _dir_b) = start_proxy_with(
        ProxyOpts {
            limits: Some(LimitsConfig {
                connections_per_ip_per_sec: 0,
                max_connections_per_ip: 0,
                logins_per_ip_per_min: 0,
                logins_per_sec: 0,
                login_timeout_secs: 30,
                exempt: vec!["127.0.0.0/8".into(), "::1".into()],
                ..Default::default()
            }),
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;

    let mut idle_conns = Vec::with_capacity(500);
    for _ in 0..500 {
        idle_conns.push(TcpStream::connect(proxy_addr).await.unwrap());
    }

    // Wait until the proxy has accepted all 500 idle connections into pre-login.
    for _ in 0..100 {
        if proxy.pre_login_connections() == 500 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(proxy.pre_login_connections(), 500);
    // Strict budget: <= 2 MiB total accounted pre-login buffer across 500 idle connections (actual: 500 KiB).
    let accounted_bytes = proxy.pre_login_buffer_bytes();
    assert!(
        accounted_bytes <= 2 * 1024 * 1024,
        "500 idle pre-login connections exceeded 2 MiB buffer budget: {accounted_bytes} bytes"
    );

    // Legit player logs in and plays while all 500 idle connections remain open.
    let (_legit, srv) = tokio::time::timeout(
        Duration::from_secs(3),
        join_as(proxy_addr, "Legit500", "localhost", None),
    )
    .await
    .expect("legit login must succeed while 500 idle connections are open");
    assert_eq!(srv, "a");

    // Closing the 500 idle connections releases all pre-login accounting cleanly.
    drop(idle_conns);
    for _ in 0..100 {
        if proxy.pre_login_connections() == 0 && proxy.pre_login_buffer_bytes() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(proxy.pre_login_connections(), 0);
    assert_eq!(proxy.pre_login_buffer_bytes(), 0);
}

/// Fault 8: runtime kill switches (`feature disable|enable <anticheat|vanish|plugins|limbo>`)
/// turn each subsystem off without restart via both console and `sweep ctl` Unix control socket.
#[tokio::test]
async fn fault_kill_switches_disable_and_enable_subsystems() {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let a = fake_backend("a", ev_tx).await;

    let (proxy_addr, proxy, dir) = start_proxy_with(
        ProxyOpts {
            anticheat: AntiCheatConfig {
                enabled: true,
                bad_packets: true,
                vl_kick: 100,
                ..Default::default()
            },
            vanish: VanishConfig {
                enabled: true,
                storage_file: String::new(),
                ..Default::default()
            },
            limbo: LimboConfig {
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

    // Load a simple plugin that overrides server_list MOTD.
    let plugin_dir = dir.path().join("plugins");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let wasm = wat_static_plugin(
        r#"{"abi":1,"name":"motd_test","version":"1.0","events":["server_list"]}"#,
        Some(r#"{"motd":"Plugin MOTD"}"#),
        None,
    );
    std::fs::write(plugin_dir.join("motd_test.wasm"), wasm).unwrap();
    proxy.load_plugin_file("motd_test.wasm").await.unwrap();

    // Start Unix control socket to exercise `sweep ctl` path end-to-end.
    #[cfg(unix)]
    let ctl_sock = {
        let sock = dir.path().join("ctl.sock");
        let listener = crate::control::bind(&sock).unwrap();
        let p = proxy.clone();
        tokio::spawn(crate::control::serve(listener, p));
        sock
    };

    // Initial status shows all 4 enabled.
    let Outcome::Lines(status_lines) = console::execute(&proxy, "feature status").await else {
        panic!("expected lines");
    };
    assert_eq!(status_lines.len(), 4);
    assert!(status_lines.iter().all(|l| l.contains("enabled")));

    // 1. Plugins kill switch: MOTD comes from plugin when enabled, falls back to config when disabled.
    let ping1 = status_ping(proxy_addr, PROTO, "localhost").await;
    assert!(ping1["description"].to_string().contains("Plugin MOTD"));

    #[cfg(unix)]
    {
        let out = crate::control::send_command(&ctl_sock, "feature disable plugins")
            .await
            .unwrap();
        assert!(out.contains("feature plugins disabled"));
    }
    #[cfg(not(unix))]
    {
        let _ = console::execute(&proxy, "feature disable plugins").await;
    }
    assert!(!proxy.feature_enabled(Feature::Plugins));
    let ping2 = status_ping(proxy_addr, PROTO, "localhost").await;
    assert!(
        !ping2["description"].to_string().contains("Plugin MOTD"),
        "plugin MOTD must not run when plugins feature is disabled"
    );

    let _ = console::execute(&proxy, "feature enable plugins").await;
    let ping3 = status_ping(proxy_addr, PROTO, "localhost").await;
    assert!(ping3["description"].to_string().contains("Plugin MOTD"));

    // 2. Limbo kill switch.
    assert!(proxy.limbo_active());
    let _ = console::execute(&proxy, "feature disable limbo").await;
    assert!(!proxy.limbo_active());
    let _ = console::execute(&proxy, "feature enable limbo").await;
    assert!(proxy.limbo_active());

    // 3. Vanish kill switch.
    let (mut c, _) = join_as(proxy_addr, "SwitchTester", "localhost", None).await;
    let uuid = crate::auth::offline_uuid("SwitchTester");
    assert!(proxy.set_vanish_online(uuid, true, false, false));
    assert_eq!(proxy.visible_online(), 0);
    let _ = console::execute(&proxy, "feature disable vanish").await;
    assert_eq!(proxy.visible_online(), 1);
    let _ = console::execute(&proxy, "feature enable vanish").await;
    assert_eq!(proxy.visible_online(), 0);

    // 4. Anti-cheat kill switch: disable anticheat -> bad packet does NOT increment flags;
    // re-enable -> bad packet increments flags.
    let _ = console::execute(&proxy, "feature disable anticheat").await;
    let mut bad_rot = Writer::new();
    bad_rot
        .bytes(&0.0f32.to_be_bytes())
        .bytes(&120.0f32.to_be_bytes())
        .bool(true);
    let bad_pkt = bad_rot.packet(0x1C);
    c.send(&bad_pkt).await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !proxy
            .metrics
            .render(proxy.as_ref())
            .contains("sweep_anticheat_flags_total{check=\"bad_packets\"}"),
        "anticheat must not flag while disabled via kill switch"
    );

    let _ = console::execute(&proxy, "feature enable anticheat").await;
    c.send(&bad_pkt).await.unwrap();
    let mut flagged = false;
    for _ in 0..40 {
        if proxy
            .metrics
            .render(proxy.as_ref())
            .contains("sweep_anticheat_flags_total{check=\"bad_packets\"}")
        {
            flagged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        flagged,
        "anticheat must flag again after `feature enable anticheat`"
    );

    // Invalid feature name returns helpful error.
    let Outcome::Lines(bad_lines) = console::execute(&proxy, "feature disable bogus").await else {
        panic!("expected lines");
    };
    assert!(bad_lines[0].contains("unknown feature"));
}

/// Fault: backend answers status pings slowly (exceeds 3s ping timeout) while another is fast.
/// Expected: ping_all marks slow backend offline and fast backend online without hanging,
/// and client server-list pings with ping_passthrough never stall.
#[tokio::test]
async fn fault_slow_status_ping_does_not_block_fast_backend() {
    let slow = fault_backend(FaultBackendMode::SlowStatusPing {
        delay: Duration::from_secs(10),
    })
    .await;
    let fast = fault_backend(FaultBackendMode::SlowStatusPing {
        delay: Duration::from_millis(10),
    })
    .await;

    let (proxy_addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            ping_passthrough: PingPassthrough::Description,
            try_servers: Some(vec!["slow".into(), "fast".into()]),
            ..Default::default()
        },
        &[("slow", slow), ("fast", fast)],
    )
    .await;

    tokio::time::timeout(Duration::from_secs(5), crate::ping::ping_all(&proxy))
        .await
        .expect("ping_all must complete within ping timeout");

    assert!(
        proxy.status("slow").is_some_and(|s| s.is_offline()),
        "slow backend should be marked offline"
    );
    assert!(
        proxy.status("fast").is_some_and(|s| !s.is_offline()),
        "fast backend should be marked online"
    );

    // Client status ping answers immediately using cached status (falls through to fast backend).
    let json = tokio::time::timeout(
        Duration::from_secs(1),
        status_ping(proxy_addr, PROTO, "localhost"),
    )
    .await
    .expect("client status ping must not block on slow backend");
    assert!(json["description"].to_string().contains("slow backend"));
}
