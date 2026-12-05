//! Self-contained microbenchmarks for Sweep's `codec`, `packets`, and `seamless` hot paths.
//!
//! Run with:
//!   cargo bench --bench codec_packets
//!   cargo bench --bench codec_packets -- --smoke
//!   cargo bench --bench codec_packets -- --filter cfb8

use std::hint::black_box;
use std::time::{Duration, Instant};

use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;

use sweep::codec::{Cfb8, Conn};
use sweep::packets::{Layout, play_packets};
use sweep::protocol::{Packet, Writer};
use sweep::seamless::{EntityMap, LayoutTable, rewrite};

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
                "--bench" => {} // passed automatically by `cargo bench`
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

    fn scale(&self, iters: usize) -> usize {
        if self.smoke {
            (iters / 25).max(5)
        } else {
            iters
        }
    }
}

fn print_header(section: &str) {
    println!("\n=== {section} ===");
    println!(
        "{:<44} {:>10} {:>12} {:>14} {:>12}",
        "benchmark", "iters", "ns/op", "ops/sec", "MiB/s"
    );
    println!("{}", "-".repeat(96));
}

fn print_result(name: &str, iters: usize, elapsed: Duration, bytes_per_op: Option<usize>) {
    let secs = elapsed.as_secs_f64().max(1e-12);
    let ns_per_op = (secs * 1e9) / iters as f64;
    let ops_per_sec = iters as f64 / secs;
    let mib_s = match bytes_per_op {
        Some(b) => format!(
            "{:.1}",
            (b as f64 * iters as f64) / (1024.0 * 1024.0) / secs
        ),
        None => "-".to_string(),
    };
    println!(
        "{:<44} {:>10} {:>12.1} {:>14.0} {:>12}",
        name, iters, ns_per_op, ops_per_sec, mib_s
    );
}

fn run_sync(
    cfg: &BenchConfig,
    name: &str,
    base_iters: usize,
    bytes_per_op: Option<usize>,
    mut f: impl FnMut(),
) {
    if !cfg.matches(name) {
        return;
    }
    let iters = cfg.scale(base_iters);
    let warmup = (iters / 10).max(2);
    for _ in 0..warmup {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    print_result(name, iters, start.elapsed(), bytes_per_op);
}

fn pseudo_chunk_payload(size: usize, chunk_x: i32, chunk_z: i32) -> Vec<u8> {
    // Realistic Minecraft chunk payload: 8-byte (x, z) header + semi-compressible block/light data.
    let mut data = Vec::with_capacity(size);
    data.extend_from_slice(&chunk_x.to_be_bytes());
    data.extend_from_slice(&chunk_z.to_be_bytes());
    let mut state: u32 = 0x1234_5678;
    while data.len() < size {
        // Mix repeated palette runs (like air/stone sections) with light entropy.
        let run = (state & 0x1F) as usize + 8;
        let val = ((state >> 8) & 0x0F) as u8;
        for _ in 0..run {
            if data.len() >= size {
                break;
            }
            data.push(val);
        }
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        if data.len() < size {
            data.push((state >> 24) as u8);
        }
    }
    data
}

fn bench_cfb8(cfg: &BenchConfig) {
    print_header("AES-128 CFB8 Throughput (src/codec.rs)");
    let key: [u8; 16] = [
        0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f,
        0x3c,
    ];

    for &(label, size, iters) in &[
        ("cfb8_encrypt_64B", 64usize, 50_000usize),
        ("cfb8_encrypt_1KiB", 1024, 10_000),
        ("cfb8_encrypt_16KiB", 16 * 1024, 1_000),
    ] {
        let mut cipher = Cfb8::new(&key);
        let mut buf: Vec<u8> = (0..size).map(|i| (i & 0xff) as u8).collect();
        run_sync(cfg, label, iters, Some(size), || {
            cipher.encrypt(black_box(&mut buf));
        });
    }

    for &(label, size, iters) in &[
        ("cfb8_decrypt_64B", 64usize, 50_000usize),
        ("cfb8_decrypt_1KiB", 1024, 10_000),
        ("cfb8_decrypt_16KiB", 16 * 1024, 1_000),
    ] {
        let mut cipher = Cfb8::new(&key);
        let mut buf: Vec<u8> = (0..size).map(|i| (i & 0xff) as u8).collect();
        run_sync(cfg, label, iters, Some(size), || {
            cipher.decrypt(black_box(&mut buf));
        });
    }
}

async fn loopback_pair(compression_threshold: i32) -> (Conn, Conn) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (client, server) = tokio::join!(TcpStream::connect(addr), listener.accept());
    let mut a = Conn::new(client.unwrap());
    let mut b = Conn::new(server.unwrap().0);
    a.set_compression(compression_threshold);
    b.set_compression(compression_threshold);
    (a, b)
}

async fn bench_relay_mode(payload_size: usize, iters: usize, passthrough: bool) -> Duration {
    let pp = play_packets(774).expect("protocol 774 table");
    let chunk_id = pp.cb_map_chunk.expect("cb_map_chunk");
    let pkt = Packet::new(chunk_id, pseudo_chunk_payload(payload_size, 12, -34));

    let (mut sender, mut proxy_in) = loopback_pair(256).await;
    let (mut proxy_out, mut receiver) = loopback_pair(256).await;

    let warmup = (iters / 10).max(2);
    let total = warmup + iters;

    let send_task = tokio::spawn(async move {
        for _ in 0..total {
            sender.writer.write(&pkt).await.unwrap();
        }
    });

    let recv_task = tokio::spawn(async move {
        let mut received = 0usize;
        for _ in 0..total {
            let raw = receiver.reader.read_raw().await.unwrap().unwrap();
            received += black_box(raw.payload_len);
        }
        received
    });

    // Warmup
    for _ in 0..warmup {
        if passthrough {
            let raw = proxy_in.reader.read_raw().await.unwrap().unwrap();
            proxy_out.writer.write_raw(raw).await.unwrap();
        } else {
            let p = proxy_in.reader.read().await.unwrap().unwrap();
            proxy_out.writer.write(&p).await.unwrap();
        }
    }

    let start = Instant::now();
    for _ in 0..iters {
        if passthrough {
            let raw = proxy_in.reader.read_raw().await.unwrap().unwrap();
            proxy_out.writer.write_raw(raw).await.unwrap();
        } else {
            let p = proxy_in.reader.read().await.unwrap().unwrap();
            proxy_out.writer.write(&p).await.unwrap();
        }
    }
    let elapsed = start.elapsed();

    send_task.await.unwrap();
    let _ = black_box(recv_task.await.unwrap());
    elapsed
}

async fn bench_chunk_peek_vs_decode(cfg: &BenchConfig) {
    let pp = play_packets(774).expect("protocol 774 table");
    let chunk_id = pp.cb_map_chunk.expect("cb_map_chunk");
    let payload_size = 32 * 1024;
    let pkt = Packet::new(chunk_id, pseudo_chunk_payload(payload_size, 42, -99));

    let (mut sender, mut receiver) = loopback_pair(256).await;
    let send_task = tokio::spawn(async move {
        sender.writer.write(&pkt).await.unwrap();
    });
    let raw = receiver.reader.read_raw().await.unwrap().unwrap();
    send_task.await.unwrap();

    // Sanity check: peeked coordinates match full decode.
    let prefix = raw.peek_payload::<8>().unwrap();
    let x = i32::from_be_bytes(prefix[0..4].try_into().unwrap());
    let z = i32::from_be_bytes(prefix[4..8].try_into().unwrap());
    assert_eq!((x, z), (42, -99));

    run_sync(
        cfg,
        "cb_map_chunk_peek_payload_8B_32KiB",
        10_000,
        Some(payload_size),
        || {
            let hdr = raw.peek_payload::<8>().unwrap();
            let cx = i32::from_be_bytes(hdr[0..4].try_into().unwrap());
            let cz = i32::from_be_bytes(hdr[4..8].try_into().unwrap());
            black_box((cx, cz));
        },
    );

    run_sync(
        cfg,
        "cb_map_chunk_full_decode_32KiB",
        2_000,
        Some(payload_size),
        || {
            let decoded = raw.decode().unwrap();
            let mut r = decoded.reader();
            let cx = r.i32().unwrap();
            let cz = r.i32().unwrap();
            black_box((cx, cz));
        },
    );
}

fn bench_codec_relay(cfg: &BenchConfig, rt: &Runtime) {
    print_header("Compressed Packet Relay vs RawPacket Passthrough (src/codec.rs)");

    for &(size_label, size, iters) in &[
        ("4KiB", 4 * 1024usize, 1_000usize),
        ("32KiB", 32 * 1024usize, 300usize),
    ] {
        let decode_name = format!("relay_decode_reencode_{size_label}");
        if cfg.matches(&decode_name) {
            let n = cfg.scale(iters);
            let elapsed = rt.block_on(bench_relay_mode(size, n, false));
            print_result(&decode_name, n, elapsed, Some(size));
        }

        let passthrough_name = format!("relay_raw_passthrough_{size_label}");
        if cfg.matches(&passthrough_name) {
            let n = cfg.scale(iters);
            let elapsed = rt.block_on(bench_relay_mode(size, n, true));
            print_result(&passthrough_name, n, elapsed, Some(size));
        }
    }
}

fn bench_packets_and_entity_rewrite(cfg: &BenchConfig, rt: &Runtime) {
    print_header(
        "cb_map_chunk Header Peek & Entity-ID Rewriting (src/packets.rs, src/seamless.rs)",
    );

    rt.block_on(bench_chunk_peek_vs_decode(cfg));

    let pp = play_packets(774).expect("protocol 774 table");
    let cb_table = LayoutTable::new(pp.cb_entity);
    let map = EntityMap {
        client: 100,
        server: 42_000,
    };

    // Table lookup hot path across a mix of entity and non-entity packet IDs.
    let sample_ids: [i32; 8] = [0x01, 0x1D, 0x25, 0x2E, 0x42, 0x58, 0x67, 0x70];
    run_sync(cfg, "layout_table_lookup_8x", 500_000, None, || {
        let mut hits = 0u32;
        for &id in &sample_ids {
            if cb_table.get(black_box(id)).is_some() {
                hits += 1;
            }
        }
        black_box(hits);
    });

    // Layout::VarInt0 — hit (player's own entity ID rewritten) vs miss (other entity untouched).
    let mut w = Writer::new();
    w.varint(42_000).bytes(&[1, 2, 3, 4, 5, 6, 7, 8]);
    let varint0_hit = w.packet(0x2E);
    run_sync(cfg, "entity_rewrite_varint0_hit", 200_000, None, || {
        let mut pk = varint0_hit.clone();
        rewrite(&mut pk, Layout::VarInt0, &map);
        black_box(pk.data);
    });

    let mut w = Writer::new();
    w.varint(999).bytes(&[1, 2, 3, 4, 5, 6, 7, 8]);
    let varint0_miss = w.packet(0x2E);
    run_sync(cfg, "entity_rewrite_varint0_miss", 200_000, None, || {
        let mut pk = varint0_miss.clone();
        rewrite(&mut pk, Layout::VarInt0, &map);
        black_box(pk.data);
    });

    // Layout::Destroy — 32 entity IDs with one matching the player.
    let mut w = Writer::new();
    w.varint(32);
    for i in 0..32 {
        w.varint(if i == 15 { 42_000 } else { 500 + i });
    }
    let destroy_pkt = w.packet(pp.cb_entity_destroy.unwrap_or(0x42));
    run_sync(cfg, "entity_rewrite_destroy_32_ids", 100_000, None, || {
        let mut pk = destroy_pkt.clone();
        rewrite(&mut pk, Layout::Destroy, &map);
        black_box(pk.data);
    });

    // Layout::Damage — entity + damage_type + source(+1) + direct(+1) + optional position.
    let mut w = Writer::new();
    w.varint(42_000)
        .varint(5)
        .varint(101) // client_id + 1
        .varint(42_001) // server_id + 1
        .bytes(&[0]);
    let damage_pkt = w.packet(0x1A);
    run_sync(cfg, "entity_rewrite_damage", 200_000, None, || {
        let mut pk = damage_pkt.clone();
        rewrite(&mut pk, Layout::Damage, &map);
        black_box(pk.data);
    });

    // Layout::Passengers — vehicle + 4 passengers.
    let mut w = Writer::new();
    w.varint(777)
        .varint(4)
        .varint(100)
        .varint(101)
        .varint(42_000)
        .varint(103);
    let passengers_pkt = w.packet(0x5F);
    run_sync(cfg, "entity_rewrite_passengers_4", 200_000, None, || {
        let mut pk = passengers_pkt.clone();
        rewrite(&mut pk, Layout::Passengers, &map);
        black_box(pk.data);
    });

    // Layout::IntInt — attach_entity (two big-endian i32s).
    let mut w = Writer::new();
    w.bytes(&42_000i32.to_be_bytes())
        .bytes(&100i32.to_be_bytes());
    let int_int_pkt = w.packet(0x59);
    run_sync(cfg, "entity_rewrite_int_int", 200_000, None, || {
        let mut pk = int_int_pkt.clone();
        rewrite(&mut pk, Layout::IntInt, &map);
        black_box(pk.data);
    });
}

fn main() {
    let cfg = BenchConfig::from_args();
    println!(
        "Sweep codec & packets microbenchmarks{}",
        if cfg.smoke { " (smoke mode)" } else { "" }
    );

    let rt = Runtime::new().expect("tokio runtime");
    bench_cfb8(&cfg);
    bench_codec_relay(&cfg, &rt);
    bench_packets_and_entity_rewrite(&cfg, &rt);
}
