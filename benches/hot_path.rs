//! Realistic hot-path benchmarks for Sweep's steady-state packet forwarding:
//! - Both directions (backend -> client, client -> backend)
//! - Compression threshold 256 (matched and mismatched)
//! - Encryption OFF and ON (AES-128 CFB8)
//! - Survival server packet mixes (small entity moves, 10-100 KB compressed chunks, chat, player moves)
//! - Allocation counting via a counting `#[global_allocator]` (bench binary only)
//! - End-to-end 200-session scale test (20 pkt/s client + 200 pkt/s backend) measuring CPU ms / player-second
//!
//! Run with:
//!   cargo bench --bench hot_path
//!   cargo bench --bench hot_path -- --smoke
//!   cargo bench --bench hot_path -- --filter session

use std::alloc::{GlobalAlloc, Layout as AllocLayout, System};
use std::collections::BTreeMap;
use std::hint::black_box;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use flate2::{Compression, write::ZlibEncoder};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;
use tokio::sync::{Barrier, Semaphore};

use sweep::codec::{Cfb8, Conn};
use sweep::config::{Config, Forwarding};
use sweep::limits::LimitsConfig;
use sweep::perms::{Permissions, PermissionsConfig};
use sweep::protocol::{Packet, Writer, write_varint};
use sweep::session::{self, Proxy};
use sweep::versions::{self, Ids};

// ---------------------------------------------------------------------------
// Counting global allocator (bench binary only)
// ---------------------------------------------------------------------------

struct CountingAlloc;

static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: AllocLayout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: AllocLayout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: AllocLayout, new_size: usize) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[derive(Clone, Copy)]
struct AllocSnap {
    count: u64,
    bytes: u64,
}

fn alloc_snap() -> AllocSnap {
    AllocSnap {
        count: ALLOC_COUNT.load(Ordering::Relaxed),
        bytes: ALLOC_BYTES.load(Ordering::Relaxed),
    }
}

fn alloc_diff(before: AllocSnap, after: AllocSnap) -> AllocSnap {
    AllocSnap {
        count: after.count.saturating_sub(before.count),
        bytes: after.bytes.saturating_sub(before.bytes),
    }
}

// ---------------------------------------------------------------------------
// CLI config & output formatting
// ---------------------------------------------------------------------------

const PROTO: i32 = 767; // 1.21.1
const SECRET: &str = "bench-secret";

struct BenchConfig {
    smoke: bool,
    filter: Option<String>,
}

impl BenchConfig {
    fn from_args() -> Self {
        let mut smoke = std::env::var("SWEEP_BENCH_SMOKE").is_ok_and(|v| v == "1" || v == "true");
        let mut filter = None;
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--smoke" => smoke = true,
                "--filter" => filter = args.next(),
                "--bench" => {}
                other if !other.starts_with('-') && filter.is_none() => {
                    filter = Some(other.to_string());
                }
                _ => {}
            }
        }
        Self { smoke, filter }
    }

    fn matches(&self, name: &str) -> bool {
        self.filter.as_deref().is_none_or(|f| name.contains(f))
    }

    fn scale(&self, n: usize) -> usize {
        if self.smoke { (n / 20).max(20) } else { n }
    }
}

fn print_header(title: &str) {
    println!("\n=== {title} ===");
    println!(
        "{:<38} {:>9} {:>11} {:>11} {:>11}",
        "scenario", "packets", "ns/pkt", "allocs/pkt", "bytes/pkt"
    );
    println!("{}", "-".repeat(84));
}

fn print_row(name: &str, packets: usize, elapsed: Duration, allocs: AllocSnap) {
    let ns_per_pkt = elapsed.as_secs_f64() * 1e9 / packets as f64;
    let allocs_per_pkt = allocs.count as f64 / packets as f64;
    let bytes_per_pkt = allocs.bytes as f64 / packets as f64;
    println!(
        "{:<38} {:>9} {:>11.1} {:>11.2} {:>11.1}",
        name, packets, ns_per_pkt, allocs_per_pkt, bytes_per_pkt
    );
}

// ---------------------------------------------------------------------------
// Realistic survival server packet builders
// ---------------------------------------------------------------------------

fn encode_wire_frame(packet: &Packet, threshold: Option<usize>) -> Vec<u8> {
    let mut body = Vec::with_capacity(packet.data.len() + 5);
    write_varint(&mut body, packet.id);
    body.extend_from_slice(&packet.data);

    let inner = match threshold {
        Some(t) if body.len() >= t => {
            let mut out = Vec::with_capacity(body.len() / 2 + 8);
            write_varint(&mut out, body.len() as i32);
            let mut enc = ZlibEncoder::new(out, Compression::new(3));
            enc.write_all(&body).unwrap();
            enc.finish().unwrap()
        }
        Some(_) => {
            let mut out = Vec::with_capacity(body.len() + 1);
            out.push(0);
            out.extend_from_slice(&body);
            out
        }
        None => body,
    };
    let mut frame = Vec::with_capacity(inner.len() + 5);
    write_varint(&mut frame, inner.len() as i32);
    frame.extend_from_slice(&inner);
    frame
}

/// Generates a semi-compressible chunk payload whose zlib-compressed wire frame
/// sits cleanly in the 10-100 KB compressed range.
fn make_chunk_packet(ids: &Ids, chunk_x: i32, chunk_z: i32, raw_size: usize) -> Packet {
    let mut data = Vec::with_capacity(raw_size);
    data.extend_from_slice(&chunk_x.to_be_bytes());
    data.extend_from_slice(&chunk_z.to_be_bytes());
    let mut state: u32 = (chunk_x as u32)
        .wrapping_mul(0x9E37_79B1)
        .wrapping_add((chunk_z as u32).wrapping_mul(0x85EB_CA6B))
        ^ 0x1234_5678;
    while data.len() < raw_size {
        // Mix short repeated runs with pseudo-random bytes so zlib compresses ~2.5-3.5x.
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let run = ((state >> 28) & 0x03) as usize + 1;
        let val = (state >> 16) as u8;
        for _ in 0..run {
            if data.len() >= raw_size {
                break;
            }
            data.push(val);
        }
        if data.len() < raw_size {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            data.push((state >> 24) as u8);
        }
    }
    Packet::new(ids.play_cb_map_chunk, data)
}

fn make_rel_entity_move(ids: &Ids, entity_id: i32) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id)
        .bytes(&[0x00, 0x40, 0x00, 0x00, 0xFF, 0xE0, 0x01]);
    w.packet(ids.play_cb_rel_entity_move)
}

fn make_entity_move_look(ids: &Ids, entity_id: i32) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id)
        .bytes(&[0x00, 0x20, 0x00, 0x10, 0x00, 0x30, 0x42, 0x11, 0x01]);
    w.packet(ids.play_cb_entity_move_look)
}

fn make_entity_teleport(ids: &Ids, entity_id: i32) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id)
        .bytes(&128.5f64.to_be_bytes())
        .bytes(&64.0f64.to_be_bytes())
        .bytes(&(-42.25f64).to_be_bytes())
        .bytes(&[0x30, 0x10, 0x01]);
    w.packet(ids.play_cb_entity_teleport)
}

fn make_entity_head_rot(ids: &Ids, entity_id: i32) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id).bytes(&[0x55]);
    w.packet(ids.play_cb_head_rotation)
}

fn make_cb_system_chat(ids: &Ids, msg: &str) -> Packet {
    let mut data = sweep::component::Text::new()
        .push(msg, "white")
        .encode(PROTO);
    data.push(0); // overlay = false
    Packet::new(ids.play_cb_system_chat, data)
}

fn make_sb_move_pos(ids: &Ids, tick: usize) -> Packet {
    let x = 100.0 + (tick as f64) * 0.15;
    let y = 64.0f64;
    let z = -20.0 + (tick as f64) * 0.05;
    let mut w = Writer::new();
    w.bytes(&x.to_be_bytes())
        .bytes(&y.to_be_bytes())
        .bytes(&z.to_be_bytes())
        .bool(true);
    w.packet(ids.play_sb_move_pos)
}

fn make_sb_move_pos_rot(ids: &Ids, tick: usize) -> Packet {
    let x = 100.0 + (tick as f64) * 0.15;
    let y = 64.0f64;
    let z = -20.0 + (tick as f64) * 0.05;
    let yaw = ((tick * 7) % 360) as f32;
    let pitch = 12.5f32;
    let mut w = Writer::new();
    w.bytes(&x.to_be_bytes())
        .bytes(&y.to_be_bytes())
        .bytes(&z.to_be_bytes())
        .bytes(&yaw.to_be_bytes())
        .bytes(&pitch.to_be_bytes())
        .bool(true);
    w.packet(ids.play_sb_move_pos_rot)
}

fn make_sb_swing(ids: &Ids) -> Packet {
    Packet::new(ids.play_sb_swing.unwrap_or(0x36), vec![0])
}

fn make_sb_chat(ids: &Ids, msg: &str) -> Packet {
    let mut w = Writer::new();
    w.string(msg)
        .bytes(&1_700_000_000_000i64.to_be_bytes())
        .bytes(&42i64.to_be_bytes())
        .bool(false) // no signature
        .varint(0) // message count / offset
        .bytes(&[0, 0, 0]); // acknowledged bitset
    w.packet(ids.play_sb_chat)
}

/// Builds a 100-packet survival Backend -> Client corpus:
/// - 85 small entity movement packets (10-40 bytes)
/// - 3 chunk data packets (15-45 KB compressed wire size)
/// - 7 small uninspected entity head rotation / world updates
/// - 5 system chat packets
fn build_b2c_survival_corpus(ids: &Ids) -> Vec<Packet> {
    let mut out = Vec::with_capacity(100);
    for i in 0..100 {
        let pkt = match i {
            10 => make_chunk_packet(ids, 1, 2, 32 * 1024),
            45 => make_chunk_packet(ids, -3, 4, 64 * 1024),
            80 => make_chunk_packet(ids, 7, -5, 48 * 1024),
            i if i % 20 == 5 => make_cb_system_chat(ids, "<Player1> anyone want to trade iron?"),
            i if i % 14 == 3 => make_entity_head_rot(ids, 1000 + i),
            i if i % 5 == 0 => make_entity_teleport(ids, 200 + i),
            i if i % 2 == 0 => make_entity_move_look(ids, 200 + i),
            _ => make_rel_entity_move(ids, 200 + i),
        };
        out.push(pkt);
    }
    // Sanity-check compressed chunk wire sizes fall inside 10-100 KB.
    for &idx in &[10usize, 45, 80] {
        let wire = encode_wire_frame(&out[idx], Some(256));
        assert!(
            (10_000..=100_000).contains(&wire.len()),
            "chunk wire size {} not in 10-100 KB",
            wire.len()
        );
    }
    out
}

/// Builds a 100-packet survival Client -> Backend corpus:
/// - 85 player movement packets (move_pos & move_pos_rot, 25-33 bytes)
/// - 10 small uninspected client packets (swing)
/// - 5 chat packets
fn build_c2b_survival_corpus(ids: &Ids) -> Vec<Packet> {
    let mut out = Vec::with_capacity(100);
    for i in 0..100 {
        let pkt = match i {
            i if i % 20 == 19 => make_sb_chat(ids, "heading back to base now"),
            i if i % 10 == 4 => make_sb_swing(ids),
            i if i % 2 == 0 => make_sb_move_pos_rot(ids, i),
            _ => make_sb_move_pos(ids, i),
        };
        out.push(pkt);
    }
    out
}

/// Pre-encodes a corpus of packets into a single contiguous wire buffer (optionally encrypted)
/// and returns `(bytes, packet_count)`.
fn preencode_batch(
    corpus: &[Packet],
    repeats: usize,
    threshold: Option<usize>,
    key: Option<&[u8; 16]>,
) -> (Vec<u8>, usize) {
    let mut one_round = Vec::new();
    for pkt in corpus {
        one_round.extend_from_slice(&encode_wire_frame(pkt, threshold));
    }
    let mut all = Vec::with_capacity(one_round.len() * repeats);
    for _ in 0..repeats {
        all.extend_from_slice(&one_round);
    }
    if let Some(k) = key {
        let mut cipher = Cfb8::new(k);
        cipher.encrypt(&mut all);
    }
    (all, corpus.len() * repeats)
}

// ---------------------------------------------------------------------------
// Section 1: Codec Steady-State Forwarding Benchmarks
// ---------------------------------------------------------------------------

async fn tcp_pair_raw() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (a, b) = tokio::join!(TcpStream::connect(addr), listener.accept());
    let a = a.unwrap();
    let b = b.unwrap().0;
    let _ = a.set_nodelay(true);
    let _ = b.set_nodelay(true);
    (a, b)
}

struct CodecRelayCase<'a> {
    name: &'a str,
    corpus: &'a [Packet],
    in_threshold: i32,
    out_threshold: i32,
    encrypt_in: bool,
    encrypt_out: bool,
    peek_chunk_id: Option<i32>,
    warmup_rounds: usize,
    measure_rounds: usize,
}

async fn run_codec_relay_bench(case: &CodecRelayCase<'_>) -> (usize, Duration, AllocSnap) {
    let CodecRelayCase {
        corpus,
        in_threshold,
        out_threshold,
        encrypt_in,
        encrypt_out,
        peek_chunk_id,
        warmup_rounds,
        measure_rounds,
        ..
    } = *case;
    let key: [u8; 16] = [
        0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f,
        0x3c,
    ];
    let in_thresh_opt = (in_threshold >= 0).then_some(in_threshold as usize);
    let out_thresh_opt = (out_threshold >= 0).then_some(out_threshold as usize);

    let (mut sender_sock, proxy_in_sock) = tcp_pair_raw().await;
    let (proxy_out_sock, mut receiver_sock) = tcp_pair_raw().await;

    let mut proxy_in = Conn::new(proxy_in_sock);
    let mut proxy_out = Conn::new(proxy_out_sock);
    proxy_in.set_compression(in_threshold);
    proxy_out.set_compression(out_threshold);
    if encrypt_in {
        proxy_in.enable_encryption(&key);
    }
    if encrypt_out {
        proxy_out.enable_encryption(&key);
    }

    // Pre-encode ALL bytes (warmup + measure) outside the timed & alloc-counted window.
    let total_rounds = warmup_rounds + measure_rounds;
    let (wire_in, _) = preencode_batch(
        corpus,
        total_rounds,
        in_thresh_opt,
        encrypt_in.then_some(&key),
    );
    let warmup_pkts = corpus.len() * warmup_rounds;
    let measure_pkts = corpus.len() * measure_rounds;

    // Pre-compute expected output byte count so receiver drains without parsing/allocating.
    let mut expected_out_per_round = 0usize;
    for pkt in corpus {
        expected_out_per_round += encode_wire_frame(pkt, out_thresh_opt).len();
    }
    let expected_total_out = expected_out_per_round * total_rounds;

    let send_task = tokio::spawn(async move {
        // Send in realistic 16 KiB chunks so proxy reads natural bursts.
        for chunk in wire_in.chunks(16 * 1024) {
            sender_sock.write_all(chunk).await.unwrap();
        }
        sender_sock
    });

    let recv_task = tokio::spawn(async move {
        let mut sink = vec![0u8; 64 * 1024];
        let mut got = 0usize;
        while got < expected_total_out {
            let n = receiver_sock.read(&mut sink).await.unwrap();
            assert!(
                n > 0,
                "receiver hit unexpected EOF at {got}/{expected_total_out}"
            );
            got += n;
        }
        got
    });

    // Warmup
    for _ in 0..warmup_pkts {
        let raw = proxy_in.reader.read_raw().await.unwrap().unwrap();
        if peek_chunk_id == Some(raw.id) {
            let hdr = raw.peek_payload::<8>().unwrap();
            black_box(hdr);
        }
        proxy_out.writer.write_raw(raw).await.unwrap();
    }

    let before_alloc = alloc_snap();
    let start = Instant::now();
    for _ in 0..measure_pkts {
        let raw = proxy_in.reader.read_raw().await.unwrap().unwrap();
        if peek_chunk_id == Some(raw.id) {
            let hdr = raw.peek_payload::<8>().unwrap();
            black_box(hdr);
        }
        proxy_out.writer.write_raw(raw).await.unwrap();
    }
    let elapsed = start.elapsed();
    let after_alloc = alloc_snap();

    let _sender = send_task.await.unwrap();
    let got_bytes = recv_task.await.unwrap();
    black_box(got_bytes);

    (measure_pkts, elapsed, alloc_diff(before_alloc, after_alloc))
}

fn bench_codec_forwarding(cfg: &BenchConfig, rt: &Runtime, ids: &Ids) {
    print_header("1. Codec Steady-State Forwarding (loopback TCP, compression=256)");
    let b2c = build_b2c_survival_corpus(ids);
    let c2b = build_c2b_survival_corpus(ids);
    let chunks: Vec<Packet> = vec![
        make_chunk_packet(ids, 1, 2, 32 * 1024),
        make_chunk_packet(ids, -3, 4, 64 * 1024),
        make_chunk_packet(ids, 7, -5, 48 * 1024),
    ];

    let rounds = cfg.scale(100); // 10,000 packets full; 500 packets smoke
    let warmup = (rounds / 10).max(2);

    let cases = [
        CodecRelayCase {
            name: "codec_b2c_survival_comp256_plain",
            corpus: &b2c,
            in_threshold: 256,
            out_threshold: 256,
            encrypt_in: false,
            encrypt_out: false,
            peek_chunk_id: Some(ids.play_cb_map_chunk),
            warmup_rounds: warmup,
            measure_rounds: rounds,
        },
        CodecRelayCase {
            name: "codec_b2c_survival_comp256_enc",
            corpus: &b2c,
            in_threshold: 256,
            out_threshold: 256,
            encrypt_in: false,
            encrypt_out: true,
            peek_chunk_id: Some(ids.play_cb_map_chunk),
            warmup_rounds: warmup,
            measure_rounds: rounds,
        },
        CodecRelayCase {
            name: "codec_c2b_survival_comp256_plain",
            corpus: &c2b,
            in_threshold: 256,
            out_threshold: 256,
            encrypt_in: false,
            encrypt_out: false,
            peek_chunk_id: None,
            warmup_rounds: warmup,
            measure_rounds: rounds,
        },
        CodecRelayCase {
            name: "codec_c2b_survival_comp256_enc",
            corpus: &c2b,
            in_threshold: 256,
            out_threshold: 256,
            encrypt_in: true,
            encrypt_out: false,
            peek_chunk_id: None,
            warmup_rounds: warmup,
            measure_rounds: rounds,
        },
        CodecRelayCase {
            name: "codec_b2c_mismatch_64_to_256",
            corpus: &b2c,
            in_threshold: 64,
            out_threshold: 256,
            encrypt_in: false,
            encrypt_out: false,
            peek_chunk_id: Some(ids.play_cb_map_chunk),
            warmup_rounds: warmup,
            measure_rounds: (rounds / 4).max(4),
        },
        CodecRelayCase {
            name: "codec_chunk_compressed_plain",
            corpus: &chunks,
            in_threshold: 256,
            out_threshold: 256,
            encrypt_in: false,
            encrypt_out: false,
            peek_chunk_id: Some(ids.play_cb_map_chunk),
            warmup_rounds: warmup,
            measure_rounds: (rounds / 2).max(10),
        },
        CodecRelayCase {
            name: "codec_chunk_compressed_enc",
            corpus: &chunks,
            in_threshold: 256,
            out_threshold: 256,
            encrypt_in: false,
            encrypt_out: true,
            peek_chunk_id: Some(ids.play_cb_map_chunk),
            warmup_rounds: warmup,
            measure_rounds: (rounds / 2).max(10),
        },
    ];

    for case in &cases {
        if !cfg.matches(case.name) {
            continue;
        }
        let (pkts, elapsed, allocs) = rt.block_on(run_codec_relay_bench(case));
        print_row(case.name, pkts, elapsed, allocs);
    }
}

// ---------------------------------------------------------------------------
// Shared Proxy / Fake Backend / Fake Client helpers (matching src/tests/helpers.rs)
// ---------------------------------------------------------------------------

async fn start_bench_proxy(
    client_threshold: i32,
    max_players: i32,
    backend_addr: String,
) -> (SocketAddr, Arc<Proxy>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let limits = LimitsConfig {
        exempt: vec!["127.0.0.0/8".into(), "::1".into()],
        max_connections_per_ip: 0,
        ..Default::default()
    };
    let mut cfg = Config {
        bind: String::new(),
        motd: "bench".into(),
        max_players,
        online_mode: false,
        prevent_proxy_connections: false,
        kick_existing_player: false,
        compression_threshold: client_threshold,
        forwarding: Forwarding::Modern,
        forwarding_secret: SECRET.into(),
        favicon: None,
        ping_passthrough: Default::default(),
        seamless_switch: true,
        try_servers: vec!["survival".into()],
        servers: BTreeMap::from([("survival".into(), backend_addr)]),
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
        limits,
        timeouts: Default::default(),
        plugins: Default::default(),
        groups: Default::default(),
        metrics: Default::default(),
        limbo: Default::default(),
        floodgate: Default::default(),
        anticheat: Default::default(),
        vanish: Default::default(),
        diagnostics: Default::default(),
    };
    cfg.prepare(Path::new(".")).unwrap();
    let perms_cfg = PermissionsConfig {
        storage: "sqlite:perms.db".into(),
        ..Default::default()
    };
    let perms = Arc::new(Permissions::open(&perms_cfg, dir.path()).await.unwrap());
    let proxy = Arc::new(Proxy::new(cfg, None, perms).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let p_accept = proxy.clone();
    tokio::spawn(async move {
        while let Ok((s, a)) = listener.accept().await {
            let p = p_accept.clone();
            tokio::spawn(async move {
                let _ = session::handle(p, s, a).await;
            });
        }
    });
    (addr, proxy, dir)
}

fn make_play_login_packet(ids: &Ids, entity_id: i32) -> Packet {
    let mut login = Writer::new();
    login
        .bytes(&entity_id.to_be_bytes())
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
        .bytes(&[0u8, 255u8])
        .bool(false)
        .bool(false)
        .bool(false)
        .varint(0)
        .bool(false);
    login.packet(ids.play_cb_login)
}

/// Minimal raw-stream Minecraft framing helper for bench fake clients/backends so that after
/// handshake/config completes, the bench owns the raw `TcpStream` and can stream pre-encoded
/// wire bytes with zero harness allocations!
struct RawEndpoint {
    stream: TcpStream,
    buf: Vec<u8>,
    threshold: Option<usize>,
}

impl RawEndpoint {
    fn new(stream: TcpStream) -> Self {
        let _ = stream.set_nodelay(true);
        Self {
            stream,
            buf: Vec::with_capacity(4096),
            threshold: None,
        }
    }

    fn set_compression(&mut self, thresh: i32) {
        self.threshold = (thresh >= 0).then_some(thresh as usize);
    }

    async fn send(&mut self, pkt: &Packet) {
        let wire = encode_wire_frame(pkt, self.threshold);
        self.stream.write_all(&wire).await.unwrap();
    }

    async fn read(&mut self) -> Packet {
        use std::io::Read as _;
        loop {
            if let Some((len, n)) = sweep::protocol::peek_varint(&self.buf).unwrap() {
                let total = n + len as usize;
                if self.buf.len() >= total {
                    let frame: Vec<u8> = self.buf.drain(..total).collect();
                    let body = &frame[n..];
                    let payload_buf;
                    let raw_body = if self.threshold.is_some() {
                        let (data_len, dl_n) = sweep::protocol::peek_varint(body).unwrap().unwrap();
                        let rest = &body[dl_n..];
                        if data_len == 0 {
                            rest
                        } else {
                            let mut out = Vec::with_capacity(data_len as usize);
                            flate2::read::ZlibDecoder::new(rest)
                                .read_to_end(&mut out)
                                .unwrap();
                            payload_buf = out;
                            &payload_buf[..]
                        }
                    } else {
                        body
                    };
                    let mut r = sweep::protocol::Reader::new(raw_body);
                    let id = r.varint().unwrap();
                    return Packet::new(id, r.remaining().to_vec());
                }
            }
            let mut tmp = [0u8; 4096];
            let n = self.stream.read(&mut tmp).await.unwrap();
            assert!(n > 0, "RawEndpoint unexpected EOF");
            self.buf.extend_from_slice(&tmp[..n]);
        }
    }

    fn into_stream(self) -> (TcpStream, Vec<u8>) {
        (self.stream, self.buf)
    }
}

async fn raw_backend_to_play(
    s: TcpStream,
    ids: &Ids,
    backend_threshold: i32,
) -> (TcpStream, Vec<u8>) {
    let mut c = RawEndpoint::new(s);
    let _hs = c.read().await;
    let _start = c.read().await;
    if backend_threshold >= 0 {
        let mut w = Writer::new();
        w.varint(backend_threshold);
        c.send(&w.packet(0x03)).await;
        c.set_compression(backend_threshold);
    }
    let mut w = Writer::new();
    w.varint(7).string("velocity:player_info").bytes(&[4]);
    c.send(&w.packet(0x04)).await;
    let resp = c.read().await;
    assert_eq!(resp.id, 0x02);
    c.send(&Packet::new(0x02, vec![])).await;
    assert_eq!(c.read().await.id, 0x03);
    c.send(&Packet::new(ids.cfg_cb_finish, vec![])).await;
    loop {
        if c.read().await.id == ids.cfg_sb_finish_ack {
            break;
        }
    }
    c.send(&make_play_login_packet(ids, 1)).await;
    c.send(&Packet::new(ids.play_cb_commands, vec![1, 0, 0, 0]))
        .await;
    c.into_stream()
}

async fn raw_client_to_play(
    proxy_addr: SocketAddr,
    ids: &Ids,
    name: &str,
    uuid: uuid::Uuid,
    expected_threshold: i32,
) -> (TcpStream, Vec<u8>) {
    let stream = TcpStream::connect(proxy_addr).await.unwrap();
    let mut c = RawEndpoint::new(stream);
    let mut w = Writer::new();
    w.varint(PROTO).string("localhost").u16(25565).varint(2);
    c.send(&w.packet(0x00)).await;
    let mut w = Writer::new();
    w.string(name).uuid(&uuid);
    c.send(&w.packet(0x00)).await;
    if expected_threshold >= 0 {
        let comp = c.read().await;
        assert_eq!(comp.id, 0x03);
        let thresh = comp.reader().varint().unwrap();
        c.set_compression(thresh);
    }
    assert_eq!(c.read().await.id, 0x02);
    c.send(&Packet::new(0x03, vec![])).await;
    loop {
        if c.read().await.id == ids.cfg_cb_finish {
            break;
        }
    }
    c.send(&Packet::new(ids.cfg_sb_finish_ack, vec![])).await;
    loop {
        if c.read().await.id == ids.play_cb_commands {
            break;
        }
    }
    c.into_stream()
}

async fn run_session_stream_bench(
    ids: &Ids,
    corpus: &[Packet],
    client_to_backend: bool,
    client_threshold: i32,
    backend_threshold: i32,
    warmup_rounds: usize,
    measure_rounds: usize,
) -> (usize, Duration, AllocSnap) {
    let ids_copy = *ids;
    let src_thresh = if client_to_backend {
        client_threshold
    } else {
        backend_threshold
    };
    let dst_thresh = if client_to_backend {
        backend_threshold
    } else {
        client_threshold
    };

    let (warmup_wire, _) = preencode_batch(
        corpus,
        warmup_rounds,
        (src_thresh >= 0).then_some(src_thresh as usize),
        None,
    );
    let (measure_wire, measure_pkts) = preencode_batch(
        corpus,
        measure_rounds,
        (src_thresh >= 0).then_some(src_thresh as usize),
        None,
    );
    let mut expected_dst_per_round = 0usize;
    for pkt in corpus {
        expected_dst_per_round +=
            encode_wire_frame(pkt, (dst_thresh >= 0).then_some(dst_thresh as usize)).len();
    }
    let expected_warmup_dst = expected_dst_per_round * warmup_rounds;
    let expected_measure_dst = expected_dst_per_round * measure_rounds;

    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap().to_string();
    let (proxy_addr, _proxy, _dir) = start_bench_proxy(client_threshold, 10, backend_addr).await;

    let (b_tx, b_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (s, _) = backend_listener.accept().await.unwrap();
        let res = raw_backend_to_play(s, &ids_copy, backend_threshold).await;
        let _ = b_tx.send(res);
    });

    let (client_sock, client_leftover) = raw_client_to_play(
        proxy_addr,
        ids,
        "BenchPlayer",
        uuid::Uuid::from_u128(1),
        client_threshold,
    )
    .await;
    let (backend_sock, backend_leftover) = b_rx.await.unwrap();

    let (mut sender_sock, mut receiver_sock, initial_got) = if client_to_backend {
        (client_sock, backend_sock, backend_leftover.len())
    } else {
        (backend_sock, client_sock, client_leftover.len())
    };

    // Warmup phase
    let warmup_send = tokio::spawn(async move {
        for chunk in warmup_wire.chunks(16 * 1024) {
            sender_sock.write_all(chunk).await.unwrap();
        }
        sender_sock
    });
    let mut sink = vec![0u8; 64 * 1024];
    let mut got = initial_got;
    while got < expected_warmup_dst {
        let n = receiver_sock.read(&mut sink).await.unwrap();
        assert!(n > 0);
        got += n;
    }
    let extra = got - expected_warmup_dst;
    let mut sender_sock = warmup_send.await.unwrap();

    // Measure phase (sender & receiver allocate 0 bytes!)
    let before_alloc = alloc_snap();
    let start = Instant::now();
    let measure_send = tokio::spawn(async move {
        for chunk in measure_wire.chunks(16 * 1024) {
            sender_sock.write_all(chunk).await.unwrap();
        }
        sender_sock
    });
    let mut got = extra;
    while got < expected_measure_dst {
        let n = receiver_sock.read(&mut sink).await.unwrap();
        assert!(n > 0);
        got += n;
    }
    let elapsed = start.elapsed();
    let after_alloc = alloc_snap();

    let _sender = measure_send.await.unwrap();
    drop(receiver_sock);

    (measure_pkts, elapsed, alloc_diff(before_alloc, after_alloc))
}

fn bench_session_forwarding(cfg: &BenchConfig, rt: &Runtime, ids: &Ids) {
    print_header("2. Full Session Steady-State Forwarding (Proxy + session::handle)");
    let b2c = build_b2c_survival_corpus(ids);
    let c2b = build_c2b_survival_corpus(ids);

    let rounds = cfg.scale(100);
    let warmup = (rounds / 10).max(2);

    struct SessionCase<'a> {
        name: &'a str,
        corpus: &'a [Packet],
        c2b_dir: bool,
        c_thresh: i32,
        b_thresh: i32,
        rounds: usize,
    }

    let cases = [
        SessionCase {
            name: "session_b2c_survival_comp256",
            corpus: &b2c,
            c2b_dir: false,
            c_thresh: 256,
            b_thresh: 256,
            rounds,
        },
        SessionCase {
            name: "session_c2b_survival_comp256",
            corpus: &c2b,
            c2b_dir: true,
            c_thresh: 256,
            b_thresh: 256,
            rounds,
        },
        SessionCase {
            name: "session_b2c_mismatch_64_to_256",
            corpus: &b2c,
            c2b_dir: false,
            c_thresh: 256,
            b_thresh: 64,
            rounds: (rounds / 4).max(4),
        },
    ];

    for c in &cases {
        if !cfg.matches(c.name) {
            continue;
        }
        let (pkts, elapsed, allocs) = rt.block_on(run_session_stream_bench(
            ids, c.corpus, c.c2b_dir, c.c_thresh, c.b_thresh, warmup, c.rounds,
        ));
        print_row(c.name, pkts, elapsed, allocs);
    }
}

// ---------------------------------------------------------------------------
// Section 3: 200-Session End-to-End Scale Benchmark (CPU ms / player-second)
// ---------------------------------------------------------------------------

/// Reads cumulative user+system CPU time of the current process via `ps -o time=` (zero unsafe).
fn process_cpu_time() -> Option<Duration> {
    let pid = std::process::id().to_string();
    let output = Command::new("ps")
        .args(["-o", "time=", "-p", &pid])
        .output()
        .ok()?;
    let s = std::str::from_utf8(&output.stdout).ok()?.trim();
    // Format on macOS/BSD: `M:SS.cc` or `H:MM:SS.cc`; on Linux: `HH:MM:SS`.
    let parts: Vec<&str> = s.split(':').collect();
    let secs = match parts.as_slice() {
        [m, s] => m.parse::<f64>().ok()? * 60.0 + s.parse::<f64>().ok()?,
        [h, m, s] => {
            h.parse::<f64>().ok()? * 3600.0
                + m.parse::<f64>().ok()? * 60.0
                + s.parse::<f64>().ok()?
        }
        _ => return None,
    };
    Some(Duration::from_secs_f64(secs))
}

async fn run_200_session_bench(ids: &Ids, num_sessions: usize, duration_secs: u64) {
    // 20 ticks/sec (50ms per tick):
    // - Client sends 1 packet/tick = 20 pkt/s (move_pos_rot / move_pos / occasional chat & swing)
    // - Backend sends 10 packets/tick = 200 pkt/s (9 entity moves + 1 periodic chunk/chat/head_rot)
    let ticks_per_sec = 20usize;
    let total_ticks = ticks_per_sec * duration_secs as usize;
    let warmup_ticks = 10usize; // 0.5s warmup

    // Pre-encode client packets (20-packet cycle = 1 second of 20 pkt/s)
    let client_frames: Arc<Vec<Vec<u8>>> = Arc::new(
        (0..20)
            .map(|i| {
                let pkt = if i == 19 {
                    make_sb_chat(ids, "hello world")
                } else if i == 9 {
                    make_sb_swing(ids)
                } else if i % 2 == 0 {
                    make_sb_move_pos_rot(ids, i)
                } else {
                    make_sb_move_pos(ids, i)
                };
                encode_wire_frame(&pkt, Some(256))
            })
            .collect(),
    );

    // Pre-encode backend ticks (20 ticks = 1 second of 200 pkt/s, 10 packets per tick).
    // Include 1 realistic 16 KiB compressed chunk every 20 ticks (~1 chunk/sec/player)
    // plus small entity movement packets & occasional system chat.
    let backend_tick_batches: Arc<Vec<(Vec<u8>, usize)>> = Arc::new(
        (0..20)
            .map(|tick| {
                let mut buf = Vec::new();
                for j in 0..10 {
                    let pkt = if tick == 0 && j == 9 {
                        make_chunk_packet(ids, tick, j, 32 * 1024)
                    } else if tick == 10 && j == 9 {
                        make_cb_system_chat(ids, "<Server> tip: use /server to switch")
                    } else if j == 8 {
                        make_entity_head_rot(ids, 500 + j)
                    } else if j % 3 == 0 {
                        make_entity_teleport(ids, 100 + j)
                    } else if j % 2 == 0 {
                        make_entity_move_look(ids, 100 + j)
                    } else {
                        make_rel_entity_move(ids, 100 + j)
                    };
                    buf.extend_from_slice(&encode_wire_frame(&pkt, Some(256)));
                }
                (buf, 10usize)
            })
            .collect(),
    );

    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap().to_string();
    let (proxy_addr, _proxy, _dir) =
        start_bench_proxy(256, (num_sessions + 50) as i32, backend_addr).await;

    let ids_copy = *ids;
    let start_barrier = Arc::new(Barrier::new(num_sessions * 2 + 1));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let client_bytes_rx = Arc::new(AtomicUsize::new(0));
    let backend_bytes_rx = Arc::new(AtomicUsize::new(0));
    let packets_sent = Arc::new(AtomicUsize::new(0));

    // Accept loop on fake backend for all `num_sessions` connections.
    let b_barrier = start_barrier.clone();
    let b_batches = backend_tick_batches.clone();
    let b_stop = stop_flag.clone();
    let b_rx_counter = backend_bytes_rx.clone();
    let b_pkts_counter = packets_sent.clone();
    let backend_mgr = tokio::spawn(async move {
        let mut handles = Vec::with_capacity(num_sessions);
        for _ in 0..num_sessions {
            let (s, _) = backend_listener.accept().await.unwrap();
            let barrier = b_barrier.clone();
            let batches = b_batches.clone();
            let stop = b_stop.clone();
            let rx_counter = b_rx_counter.clone();
            let pkts_counter = b_pkts_counter.clone();
            handles.push(tokio::spawn(async move {
                let (stream, _) = raw_backend_to_play(s, &ids_copy, 256).await;
                let (mut rd, mut wr) = stream.into_split();
                let rd_stop = stop.clone();
                let reader = tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    while !rd_stop.load(Ordering::Relaxed) {
                        match rd.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                rx_counter.fetch_add(n, Ordering::Relaxed);
                            }
                        }
                    }
                });

                // Warmup ticks
                let mut iv = tokio::time::interval(Duration::from_millis(50));
                iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                for t in 0..warmup_ticks {
                    iv.tick().await;
                    let (bytes, _) = &batches[t % batches.len()];
                    if wr.write_all(bytes).await.is_err() {
                        break;
                    }
                }

                // Wait for all sessions to enter steady state together.
                barrier.wait().await;

                for t in 0..total_ticks {
                    iv.tick().await;
                    let (bytes, count) = &batches[t % batches.len()];
                    if wr.write_all(bytes).await.is_err() {
                        break;
                    }
                    pkts_counter.fetch_add(*count, Ordering::Relaxed);
                }
                let _ = wr.shutdown().await;
                reader.abort();
            }));
        }
        for h in handles {
            let _ = h.await;
        }
    });

    // Connect all `num_sessions` fake clients (throttled to 16 concurrent handshakes so we
    // never overflow the OS TCP listen backlog on macOS/Linux before steady state begins).
    let connect_sem = Arc::new(Semaphore::new(16));
    let mut client_handles = Vec::with_capacity(num_sessions);
    for i in 0..num_sessions {
        let ids_c = *ids;
        let barrier = start_barrier.clone();
        let frames = client_frames.clone();
        let stop = stop_flag.clone();
        let rx_counter = client_bytes_rx.clone();
        let pkts_counter = packets_sent.clone();
        let sem = connect_sem.clone();
        client_handles.push(tokio::spawn(async move {
            let name = format!("P{i:03}");
            let uuid = uuid::Uuid::from_u128((i + 1) as u128);
            let permit = sem.acquire_owned().await.unwrap();
            let (stream, _) = raw_client_to_play(proxy_addr, &ids_c, &name, uuid, 256).await;
            drop(permit);
            let (mut rd, mut wr) = stream.into_split();
            let rd_stop = stop.clone();
            let reader = tokio::spawn(async move {
                let mut buf = [0u8; 16 * 1024];
                while !rd_stop.load(Ordering::Relaxed) {
                    match rd.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            rx_counter.fetch_add(n, Ordering::Relaxed);
                        }
                    }
                }
            });

            let mut iv = tokio::time::interval(Duration::from_millis(50));
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            for t in 0..warmup_ticks {
                iv.tick().await;
                if wr.write_all(&frames[t % frames.len()]).await.is_err() {
                    break;
                }
            }

            barrier.wait().await;

            for t in 0..total_ticks {
                iv.tick().await;
                if wr.write_all(&frames[t % frames.len()]).await.is_err() {
                    break;
                }
                pkts_counter.fetch_add(1, Ordering::Relaxed);
            }
            let _ = wr.shutdown().await;
            reader.abort();
        }));
    }

    // Release all sessions into the timed steady-state window simultaneously.
    let cpu_before = process_cpu_time();
    let alloc_before = alloc_snap();
    let wall_start = Instant::now();
    start_barrier.wait().await;

    for h in client_handles {
        let _ = h.await;
    }
    stop_flag.store(true, Ordering::Relaxed);
    let _ = backend_mgr.await;

    let wall_elapsed = wall_start.elapsed();
    let alloc_after = alloc_snap();
    let cpu_after = process_cpu_time();

    let allocs = alloc_diff(alloc_before, alloc_after);
    let total_pkts = packets_sent.load(Ordering::Relaxed).max(1);
    let player_secs = num_sessions as f64 * wall_elapsed.as_secs_f64();
    let cpu_ms = match (cpu_before, cpu_after) {
        (Some(b), Some(a)) => a.saturating_sub(b).as_secs_f64() * 1000.0,
        _ => f64::NAN,
    };
    let cpu_ms_per_player_sec = cpu_ms / player_secs;

    println!("\n=== 3. End-to-End Scale ({num_sessions} sessions, 20 c2b + 200 b2c pkt/s) ===");
    println!(
        "sessions={num_sessions}  wall={:.2}s  player_secs={:.1}  packets={total_pkts}  \
         c_rx={}MiB  b_rx={}KiB",
        wall_elapsed.as_secs_f64(),
        player_secs,
        client_bytes_rx.load(Ordering::Relaxed) / (1024 * 1024),
        backend_bytes_rx.load(Ordering::Relaxed) / 1024,
    );
    println!(
        "cpu_total={:.1}ms  cpu_ms/player-sec={:.3}  allocs/pkt={:.2}  alloc_bytes/pkt={:.1}",
        cpu_ms,
        cpu_ms_per_player_sec,
        allocs.count as f64 / total_pkts as f64,
        allocs.bytes as f64 / total_pkts as f64,
    );
}

fn main() {
    let cfg = BenchConfig::from_args();
    let ids = versions::ids(PROTO).expect("protocol 767");

    println!(
        "Sweep hot-path forwarding benchmarks (protocol {PROTO}){}",
        if cfg.smoke { " [smoke]" } else { "" }
    );

    let rt = Runtime::new().expect("tokio runtime");
    bench_codec_forwarding(&cfg, &rt, &ids);
    bench_session_forwarding(&cfg, &rt, &ids);

    if cfg.matches("e2e_200_sessions") {
        let (sessions, secs) = if cfg.smoke { (20, 1) } else { (200, 4) };
        rt.block_on(run_200_session_bench(&ids, sessions, secs));
    }
}
