//! Plugin runtime isolation, async dispatch, inter-plugin RPC, dependency ordering,
//! and hot-reload tests + before/after benchmark harness.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::net::TcpListener;

use crate::codec::Conn;
use crate::plugins::Plugins;
use crate::protocol::{Packet, Writer};
use crate::versions;

use super::helpers::*;

/// Builds a WAT plugin that subscribes to `events` and optionally registers `cmd_name`.
/// On every event, it executes a busy loop of `spin_iters` iterations before returning `reply_json`
/// (or null pointer 0 if `reply_json` is `None`).
fn wat_spin_plugin(
    name: &str,
    events: &[&str],
    cmd_name: Option<&str>,
    spin_iters: u32,
    reply_json: Option<&str>,
) -> Vec<u8> {
    let events_json = serde_json::to_string(events).unwrap();
    let cmds_json = match cmd_name {
        Some(cmd) => format!(r#"[{{"name":"{cmd}","description":"Bench command"}}]"#),
        None => "[]".to_string(),
    };
    let manifest = format!(
        r#"{{"abi":1,"name":"{name}","version":"1.0.0","events":{events_json},"commands":{cmds_json}}}"#
    );
    let m_esc = wat_escape(&manifest);
    let m_len = manifest.len();
    let (resp_data, ret_expr) = match reply_json {
        Some(r) => (
            format!(r#"(data (i32.const 1024) "{}")"#, wat_escape(r)),
            format!("(call $pack (i32.const 1024) (i32.const {}))", r.len()),
        ),
        None => (String::new(), "(i64.const 0)".to_string()),
    };
    let spin_loop = if spin_iters > 0 {
        format!(
            r#"
            (local.set $i (i32.const {spin_iters}))
            (block $done
                (loop $spin
                    (br_if $done (i32.eqz (local.get $i)))
                    (local.set $i (i32.sub (local.get $i) (i32.const 1)))
                    (br $spin)
                )
            )
            "#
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
                (local $i i32)
                {spin_loop}
                {ret_expr}
            )
        )
        "#
    );
    wat::parse_str(&src).expect("valid wat")
}

/// Echo backend for benchmarking: performs the normal Velocity modern handshake and config phase,
/// then echoes `play_sb_keepalive` payloads immediately as `play_cb_keepalive` and counts forwarded
/// chat packets.
async fn bench_echo_backend(chat_forwarded: Arc<AtomicU64>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let ids = versions::ids(PROTO).unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((s, _)) = listener.accept().await else {
                break;
            };
            let chat_forwarded = Arc::clone(&chat_forwarded);
            tokio::spawn(async move {
                let mut c = Conn::new(s);
                if c.read().await.is_err() {
                    return;
                }
                if c.read().await.is_err() {
                    return;
                }
                let mut w = Writer::new();
                w.varint(16);
                let _ = c.send(&w.packet(0x03)).await;
                c.set_compression(16);

                let mut w = Writer::new();
                w.varint(7).string("velocity:player_info").bytes(&[4]);
                let _ = c.send(&w.packet(0x04)).await;
                if c.read().await.is_err() {
                    return;
                }
                let _ = c.send(&Packet::new(0x02, vec![])).await;
                if c.read().await.is_err() {
                    return;
                }

                // Configuration phase
                let mut w = Writer::new();
                w.string("sweep:server").bytes(b"a");
                let _ = c.send(&w.packet(0x01)).await;
                let _ = c
                    .send(&Packet::new(0x07, b"vanilla-registry".to_vec()))
                    .await;
                loop {
                    let Ok(p) = c.read().await else {
                        return;
                    };
                    if p.id == 0x00 {
                        break;
                    }
                }
                let _ = c.send(&Packet::new(0x03, vec![])).await;
                loop {
                    let Ok(p) = c.read().await else {
                        return;
                    };
                    if p.id == 0x03 {
                        break;
                    }
                }

                // Play phase welcome + command tree
                let mut w = Writer::new();
                w.bytes(
                    &crate::component::Text::new()
                        .push("welcome to a", "white")
                        .encode(PROTO),
                )
                .bytes(&[0]);
                let _ = c.send(&w.packet(0x6C)).await;
                let mut w = Writer::new();
                w.varint(2)
                    .bytes(&[0x00])
                    .varint(1)
                    .varint(1)
                    .bytes(&[0x05])
                    .varint(0)
                    .string("spawn")
                    .varint(0);
                let _ = c.send(&w.packet(0x11)).await;

                while let Ok(Some(p)) = c.reader.read().await {
                    if p.id == ids.play_sb_keepalive {
                        let _ = c.send(&Packet::new(ids.play_cb_keepalive, p.data)).await;
                    } else if p.id == ids.play_sb_chat {
                        chat_forwarded.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    addr
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Benchmark harness: N=200 concurrent fake sessions sending chat/commands through 2 plugins
/// (one fast, one deliberately slow spinning near several million fuel), while an unrelated
/// probe player exchanges non-plugin forwarded packets.
///
/// Run with:
/// `cargo test --release --lib tests::plugins_runtime::bench_plugin_isolation_200_sessions -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn bench_plugin_isolation_200_sessions() {
    let chat_forwarded = Arc::new(AtomicU64::new(0));
    let backend_addr = bench_echo_backend(Arc::clone(&chat_forwarded)).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            max_players: Some(250),
            ..Default::default()
        },
        &[("a", backend_addr)],
    )
    .await;

    // 2 plugins: fast plugin (minimal fuel) + deliberately slow plugin (~10M fuel per event).
    let fast_wasm = wat_spin_plugin(
        "fast",
        &["chat", "command"],
        Some("fastcmd"),
        0,
        Some(r#"{"reply":"fast-ok"}"#),
    );
    let slow_wasm = wat_spin_plugin(
        "slow",
        &["chat", "command"],
        Some("slowcmd"),
        2_000_000,
        None,
    );

    let mut plugins = Plugins::none();
    plugins
        .load_bytes("01_fast.wasm", &fast_wasm, proxy.clone())
        .unwrap();
    plugins
        .load_bytes("02_slow.wasm", &slow_wasm, proxy.clone())
        .unwrap();
    proxy.set_plugins(plugins);

    // Connect 1 unrelated probe player + 200 load-generating sessions.
    let (mut probe, _) = join_as(addr, "Probe0", "localhost", None).await;

    const SESSIONS: usize = 200;
    let mut conns = Vec::with_capacity(SESSIONS);
    // Connect in parallel batches of 25 so setup stays fast.
    for batch in 0..(SESSIONS / 25) {
        let mut futs = Vec::with_capacity(25);
        for j in 0..25 {
            let idx = batch * 25 + j;
            let name = format!("Load{idx:03}");
            futs.push(async move {
                let (c, _) = join_as(addr, &name, "localhost", None).await;
                c
            });
        }
        for c in futures_join_all(futs).await {
            conns.push(c);
        }
    }

    let ids = versions::ids(PROTO).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let sent_events = Arc::new(AtomicU64::new(0));
    let fast_replies = Arc::new(AtomicU64::new(0));

    let mut load_tasks = Vec::with_capacity(SESSIONS);
    for (idx, mut conn) in conns.into_iter().enumerate() {
        let stop = Arc::clone(&stop);
        let sent_events = Arc::clone(&sent_events);
        let fast_replies = Arc::clone(&fast_replies);
        load_tasks.push(tokio::spawn(async move {
            let mut seq = 0u64;
            while !stop.load(Ordering::Relaxed) {
                if (idx + seq as usize).is_multiple_of(2) {
                    // Send chat message (hits both fast and slow plugins).
                    let mut w = Writer::new();
                    w.string("hello benchmark").bytes(&[0u8; 16]);
                    if conn.send(&w.packet(ids.play_sb_chat)).await.is_err() {
                        break;
                    }
                    sent_events.fetch_add(1, Ordering::Relaxed);
                } else {
                    // Send /fastcmd (hits only fast plugin).
                    let mut w = Writer::new();
                    w.string("fastcmd");
                    if conn.send(&w.packet(0x04)).await.is_err() {
                        break;
                    }
                    sent_events.fetch_add(1, Ordering::Relaxed);
                    // Read the reply packet (0x6C) with a short timeout.
                    if let Ok(Ok(Some(pkt))) =
                        tokio::time::timeout(Duration::from_secs(2), conn.reader.read()).await
                        && pkt.id == 0x6C
                    {
                        fast_replies.fetch_add(1, Ordering::Relaxed);
                    }
                }
                seq += 1;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }));
    }

    // Give the load sessions a brief warmup to saturate the slow plugin.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Measure unrelated player forwarding latency across 200 sequential echo round-trips.
    const PROBE_SAMPLES: usize = 200;
    let mut latencies = Vec::with_capacity(PROBE_SAMPLES);
    let bench_start = Instant::now();
    for seq in 1..=PROBE_SAMPLES as i64 {
        let payload = seq.to_be_bytes().to_vec();
        let t0 = Instant::now();
        probe
            .send(&Packet::new(ids.play_sb_keepalive, payload))
            .await
            .unwrap();
        loop {
            let pkt = tokio::time::timeout(Duration::from_secs(10), probe.read())
                .await
                .expect("probe read timed out")
                .expect("probe read failed");
            if pkt.id == ids.play_cb_keepalive && pkt.data == seq.to_be_bytes() {
                break;
            }
        }
        latencies.push(t0.elapsed());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let elapsed = bench_start.elapsed();
    stop.store(true, Ordering::Relaxed);
    for t in load_tasks {
        let _ = tokio::time::timeout(Duration::from_secs(2), t).await;
    }

    latencies.sort();
    let p50 = percentile(&latencies, 0.50);
    let p95 = percentile(&latencies, 0.95);
    let p99 = percentile(&latencies, 0.99);
    let max = *latencies.last().unwrap_or(&Duration::ZERO);
    let probe_pps = PROBE_SAMPLES as f64 / elapsed.as_secs_f64();
    let total_fast = fast_replies.load(Ordering::Relaxed);
    let total_chat = chat_forwarded.load(Ordering::Relaxed);
    let total_sent = sent_events.load(Ordering::Relaxed);
    let fast_eps = total_fast as f64 / elapsed.as_secs_f64();
    let chat_eps = total_chat as f64 / elapsed.as_secs_f64();

    println!(
        "=== Plugin Runtime Isolation Benchmark (N={SESSIONS} sessions, 2 plugins: fast + slow) ==="
    );
    println!("elapsed: {:.2}s", elapsed.as_secs_f64());
    println!(
        "unrelated player forwarding RTT: p50={:.2}ms p95={:.2}ms p99={:.2}ms max={:.2}ms ({:.1} pkt/s)",
        p50.as_secs_f64() * 1000.0,
        p95.as_secs_f64() * 1000.0,
        p99.as_secs_f64() * 1000.0,
        max.as_secs_f64() * 1000.0,
        probe_pps,
    );
    println!(
        "load throughput: sent={total_sent} fast_cmd_replies={total_fast} ({fast_eps:.1}/s) chats_forwarded={total_chat} ({chat_eps:.1}/s)",
    );
}

async fn futures_join_all<F, T>(futs: Vec<F>) -> Vec<T>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let handles: Vec<_> = futs.into_iter().map(tokio::spawn).collect();
    let mut out = Vec::with_capacity(handles.len());
    for h in handles {
        out.push(h.await.unwrap());
    }
    out
}

// ---------------------------------------------------------------------------
// Deterministic unit & integration tests for runtime isolation & API 1.11

#[derive(Default)]
struct RecordingHost {
    calls: std::sync::Mutex<Vec<(String, serde_json::Value)>>,
    dropped: std::sync::Mutex<Vec<String>>,
    timeouts: std::sync::Mutex<Vec<String>>,
    durations: std::sync::Mutex<Vec<(String, Duration)>>,
}

impl crate::plugins::Host for RecordingHost {
    fn call(&self, plugin: &str, request: &serde_json::Value) -> serde_json::Value {
        self.calls
            .lock()
            .unwrap()
            .push((plugin.to_string(), request.clone()));
        serde_json::Value::Null
    }

    fn on_plugin_event_dropped(&self, plugin: &str) {
        self.dropped.lock().unwrap().push(plugin.to_string());
    }

    fn on_plugin_timeout(&self, plugin: &str) {
        self.timeouts.lock().unwrap().push(plugin.to_string());
    }

    fn on_plugin_event_duration(&self, plugin: &str, duration: Duration) {
        self.durations
            .lock()
            .unwrap()
            .push((plugin.to_string(), duration));
    }
}

/// Builds a WAT plugin that echoes the raw event JSON back via `host_call` and optionally
/// returns a fixed response JSON.
fn wat_echo_plugin(manifest_json: &str, response_json: Option<&str>) -> Vec<u8> {
    let m_esc = wat_escape(manifest_json);
    let m_len = manifest_json.len();
    let (resp_data, ret_expr) = match response_json {
        Some(r) => (
            format!(r#"(data (i32.const 1024) "{}")"#, wat_escape(r)),
            format!("(call $pack (i32.const 1024) (i32.const {}))", r.len()),
        ),
        None => (String::new(), "(i64.const 0)".to_string()),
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
                (drop (call $host_call (local.get $ptr) (local.get $len)))
                {ret_expr}
            )
        )
        "#
    );
    wat::parse_str(&src).expect("valid wat")
}

/// Builds a WAT plugin that executes `host_call(req_json)` on every event and returns
/// `{"result": <host_call_response>}` (or `{"reply": "<sanitized_host_call_response>"}`
/// when `wrap_as_reply` is true).
fn wat_call_forwarder(manifest_json: &str, host_req_json: &str, wrap_as_reply: bool) -> Vec<u8> {
    let m_esc = wat_escape(manifest_json);
    let m_len = manifest_json.len();
    let req_esc = wat_escape(host_req_json);
    let req_len = host_req_json.len();
    let (prefix, suffix, sanitize_quotes) = if wrap_as_reply {
        (r#"{"reply":""#, r#""}"#, true)
    } else {
        (r#"{"result":"#, r#"}"#, false)
    };
    let pfx_esc = wat_escape(prefix);
    let sfx_esc = wat_escape(suffix);
    let pfx_len = prefix.len();
    let sfx_len = suffix.len();
    let quote_fix = if sanitize_quotes {
        r#"(if (i32.eq (local.get $b) (i32.const 34)) (then (local.set $b (i32.const 39))))"#
    } else {
        ""
    };
    let src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 2)
            (global $heap (mut i32) (i32.const 8192))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 1024) "{req_esc}")
            (data (i32.const 2048) "{pfx_esc}")
            (data (i32.const 2100) "{sfx_esc}")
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
                (local.set $out (global.get $heap))
                (global.set $heap (i32.add (local.get $out) (i32.add (local.get $rlen) (i32.const 64))))
                (memory.copy (local.get $out) (i32.const 2048) (i32.const {pfx_len}))
                (local.set $i (i32.const 0))
                (block $done
                    (loop $loop
                        (br_if $done (i32.ge_u (local.get $i) (local.get $rlen)))
                        (local.set $b (i32.load8_u (i32.add (local.get $rptr) (local.get $i))))
                        {quote_fix}
                        (i32.store8
                            (i32.add (local.get $out) (i32.add (i32.const {pfx_len}) (local.get $i)))
                            (local.get $b)
                        )
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (br $loop)
                    )
                )
                (memory.copy
                    (i32.add (local.get $out) (i32.add (i32.const {pfx_len}) (local.get $rlen)))
                    (i32.const 2100)
                    (i32.const {sfx_len})
                )
                (call $pack
                    (local.get $out)
                    (i32.add (i32.const {extra_len}) (local.get $rlen))
                )
            )
        )
        "#,
        extra_len = pfx_len + sfx_len
    );
    wat::parse_str(&src).expect("valid wat")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dispatch_does_not_block_unrelated_session_forwarding() {
    let chat_forwarded = Arc::new(AtomicU64::new(0));
    let backend_addr = bench_echo_backend(Arc::clone(&chat_forwarded)).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            plugins: crate::plugins::PluginsConfig {
                event_timeout_ms: 500,
                queue_capacity: 64,
            },
            ..Default::default()
        },
        &[("a", backend_addr)],
    )
    .await;

    // Deliberately heavy plugin spinning near the fuel budget on `chat`.
    let slow_wasm = wat_spin_plugin("spinner", &["chat"], None, 5_000_000, None);
    let mut plugins = Plugins::with_config(proxy.cfg().plugins.clone());
    plugins
        .load_bytes("spinner.wasm", &slow_wasm, proxy.clone())
        .unwrap();
    proxy.set_plugins(plugins);

    let (mut chat_client, _) = join_as(addr, "Chatter", "localhost", None).await;
    let (mut probe_client, _) = join_as(addr, "Probe", "localhost", None).await;
    let ids = versions::ids(PROTO).unwrap();

    // Trigger several slow chat events from Chatter in the background so the plugin thread
    // is actively busy spinning in wasmi.
    let chatter_task = tokio::spawn(async move {
        for _ in 0..4 {
            let mut w = Writer::new();
            w.string("slow chat").bytes(&[0u8; 16]);
            let _ = chat_client.send(&w.packet(ids.play_sb_chat)).await;
        }
        chat_client
    });

    // Unrelated Probe player exchanges 20 keepalive packets while spinner is busy;
    // because wasm runs off Tokio workers, every round-trip stays well below the plugin spin.
    let mut rtts = Vec::with_capacity(20);
    for seq in 1..=20i64 {
        let t0 = Instant::now();
        probe_client
            .send(&Packet::new(
                ids.play_sb_keepalive,
                seq.to_be_bytes().to_vec(),
            ))
            .await
            .unwrap();
        loop {
            let pkt = read(&mut probe_client).await;
            if pkt.id == ids.play_cb_keepalive && pkt.data == seq.to_be_bytes() {
                break;
            }
        }
        rtts.push(t0.elapsed());
    }
    rtts.sort();
    let p50 = percentile(&rtts, 0.50);
    let p99 = percentile(&rtts, 0.99);
    assert!(
        p50 < Duration::from_millis(50) && p99 < Duration::from_millis(200),
        "unrelated forwarding was delayed by slow plugin: p50={p50:?} p99={p99:?}"
    );
    let _ = chatter_task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn awaited_event_times_out_cleanly_and_records_metrics() {
    let host = Arc::new(RecordingHost::default());
    let mut plugins = Plugins::with_config(crate::plugins::PluginsConfig {
        event_timeout_ms: 40,
        queue_capacity: 64,
    });

    // 01_slow spins far longer than 40ms (hits timeout); 02_fast returns a valid server override.
    let slow = wat_spin_plugin(
        "slow",
        &["choose_server"],
        None,
        15_000_000,
        Some(r#"{"server":"from_slow"}"#),
    );
    let fast = wat_spin_plugin(
        "fast",
        &["choose_server"],
        None,
        0,
        Some(r#"{"server":"from_fast"}"#),
    );
    plugins
        .load_bytes("01_slow.wasm", &slow, host.clone())
        .unwrap();
    plugins
        .load_bytes("02_fast.wasm", &fast, host.clone())
        .unwrap();

    let t0 = Instant::now();
    let resp = plugins
        .dispatch(
            &crate::plugins::Event::ChooseServer {
                player: serde_json::json!({"name": "Steve"}),
                server: "lobby".into(),
            },
            host.clone(),
        )
        .await;
    let elapsed = t0.elapsed();

    assert_eq!(
        resp.server.as_deref(),
        Some("from_fast"),
        "healthy second plugin must still respond after first plugin times out"
    );
    assert!(
        elapsed < Duration::from_millis(400),
        "dispatch waited too long past 40ms timeout: {elapsed:?}"
    );
    assert_eq!(host.timeouts.lock().unwrap().as_slice(), ["slow"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queue_overflow_drops_notifications_and_returns_no_response_for_awaited() {
    let host = Arc::new(RecordingHost::default());
    let mut plugins = Plugins::with_config(crate::plugins::PluginsConfig {
        event_timeout_ms: 200,
        queue_capacity: 2,
    });

    // Slow plugin occupies its worker thread so a capacity-2 queue fills immediately.
    let slow = wat_spin_plugin(
        "flooded",
        &["disconnect", "chat"],
        None,
        8_000_000,
        Some(r#"{"cancel":true}"#),
    );
    plugins
        .load_bytes("flooded.wasm", &slow, host.clone())
        .unwrap();

    // Enqueue far more fire-and-forget notifications than queue_capacity=2.
    for _ in 0..20 {
        plugins.notify(
            &crate::plugins::Event::Disconnect {
                player: serde_json::json!({"name": "Notch"}),
            },
            host.clone(),
        );
    }

    // Awaited event hitting the full queue must return immediately with default (no response).
    let t0 = Instant::now();
    let resp = plugins
        .dispatch(
            &crate::plugins::Event::Chat {
                player: serde_json::json!({"name": "Notch"}),
                message: "hi".into(),
            },
            host.clone(),
        )
        .await;
    assert_eq!(resp, crate::plugins::Response::default());
    assert!(
        t0.elapsed() < Duration::from_millis(100),
        "queue-full awaited event should return promptly without blocking"
    );

    let dropped_count = host
        .dropped
        .lock()
        .unwrap()
        .iter()
        .filter(|p| p.as_str() == "flooded")
        .count();
    assert!(
        dropped_count >= 15,
        "expected >=15 dropped events on capacity-2 queue, got {dropped_count}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fire_and_forget_preserves_per_plugin_fifo_order_and_returns_immediately() {
    let host = Arc::new(RecordingHost::default());
    let mut plugins = Plugins::none();
    let recorder = wat_echo_plugin(
        r#"{"abi":1,"name":"order","version":"1.0","events":["connected"]}"#,
        None,
    );
    plugins
        .load_bytes("order.wasm", &recorder, host.clone())
        .unwrap();

    const COUNT: usize = 50;
    for i in 0..COUNT {
        let resp = plugins
            .dispatch(
                &crate::plugins::Event::Connected {
                    player: serde_json::json!({"name": "Steve"}),
                    server: format!("s{i}"),
                    previous: None,
                },
                host.clone(),
            )
            .await;
        assert_eq!(resp, crate::plugins::Response::default());
    }

    plugins.flush().await;

    let recorded = host.calls.lock().unwrap().clone();
    assert_eq!(recorded.len(), COUNT);
    for (i, (plugin, ev)) in recorded.iter().enumerate() {
        assert_eq!(plugin, "order");
        assert_eq!(ev["event"], "connected");
        assert_eq!(ev["server"], format!("s{i}"));
    }
    assert!(
        !host.durations.lock().unwrap().is_empty(),
        "event durations should be recorded"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inter_plugin_call_success_not_exported_not_loaded_and_cycle() {
    let host = Arc::new(RecordingHost::default());
    let mut plugins = Plugins::none();

    // `economy` exports `balance` (returns 42) and `bounce` (calls back into `shop.ping` -> cycle!).
    let economy_manifest =
        r#"{"abi":1,"name":"economy","version":"1.0","exports":["balance","bounce"]}"#;
    let m_esc = wat_escape(economy_manifest);
    let m_len = economy_manifest.len();
    let bal_resp = r#"{"result":42}"#;
    let bal_esc = wat_escape(bal_resp);
    let bal_len = bal_resp.len();
    let bounce_req = r#"{"op":"call","plugin":"shop","fn":"ping","args":{}}"#;
    let b_esc = wat_escape(bounce_req);
    let b_len = bounce_req.len();
    let res_pfx = r#"{"result":"#;
    let res_sfx = r#"}"#;
    let economy_src = format!(
        r#"
        (module
            (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
            (import "sweep" "log" (func $log (param i32 i32 i32)))
            (memory (export "memory") 2)
            (global $heap (mut i32) (i32.const 8192))
            (data (i32.const 16) "{m_esc}")
            (data (i32.const 512) "{bal_esc}")
            (data (i32.const 1024) "{b_esc}")
            (data (i32.const 2048) "{pfx_esc}")
            (data (i32.const 2100) "{sfx_esc}")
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
            ;; Inspect event JSON for `"bounce"` (contains 'u' = 117 near offset 30..45) vs `"balance"`.
            (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                (local $i i32)
                (local $is_bounce i32)
                (local $res i64)
                (local $rptr i32)
                (local $rlen i32)
                (local $out i32)
                (local.set $i (i32.const 0))
                (block $scan_done
                    (loop $scan
                        (br_if $scan_done (i32.ge_u (local.get $i) (local.get $len)))
                        (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (local.get $i))) (i32.const 117))
                            (then
                                (local.set $is_bounce (i32.const 1))
                                (br $scan_done)
                            )
                        )
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (br $scan)
                    )
                )
                (if (result i64) (local.get $is_bounce)
                    (then
                        (local.set $res (call $host_call (i32.const 1024) (i32.const {b_len})))
                        (local.set $rptr (i32.wrap_i64 (i64.shr_u (local.get $res) (i64.const 32))))
                        (local.set $rlen (i32.wrap_i64 (local.get $res)))
                        (local.set $out (global.get $heap))
                        (global.set $heap (i32.add (local.get $out) (i32.add (local.get $rlen) (i32.const 64))))
                        (memory.copy (local.get $out) (i32.const 2048) (i32.const {pfx_len}))
                        (memory.copy (i32.add (local.get $out) (i32.const {pfx_len})) (local.get $rptr) (local.get $rlen))
                        (memory.copy
                            (i32.add (local.get $out) (i32.add (i32.const {pfx_len}) (local.get $rlen)))
                            (i32.const 2100)
                            (i32.const {sfx_len})
                        )
                        (call $pack (local.get $out) (i32.add (i32.const {extra_len}) (local.get $rlen)))
                    )
                    (else
                        (call $pack (i32.const 512) (i32.const {bal_len}))
                    )
                )
            )
        )
        "#,
        pfx_esc = wat_escape(res_pfx),
        sfx_esc = wat_escape(res_sfx),
        pfx_len = res_pfx.len(),
        sfx_len = res_sfx.len(),
        extra_len = res_pfx.len() + res_sfx.len(),
    );
    let economy_wasm = wat::parse_str(&economy_src).unwrap();

    // Helper callers for each test scenario.
    let shop_ok = wat_call_forwarder(
        r#"{"abi":1,"name":"shop","version":"1.0","depends":["economy"],"exports":["ping"],"events":["command"],"commands":[{"name":"c_ok"}]}"#,
        r#"{"op":"call","plugin":"economy","fn":"balance","args":{"player":"Notch"}}"#,
        true,
    );
    let caller_not_exported = wat_call_forwarder(
        r#"{"abi":1,"name":"c_ne","version":"1.0","events":["command"],"commands":[{"name":"c_ne"}]}"#,
        r#"{"op":"call","plugin":"economy","fn":"secret","args":{}}"#,
        true,
    );
    let caller_not_loaded = wat_call_forwarder(
        r#"{"abi":1,"name":"c_nl","version":"1.0","events":["command"],"commands":[{"name":"c_nl"}]}"#,
        r#"{"op":"call","plugin":"ghost","fn":"balance","args":{}}"#,
        true,
    );
    let caller_self_cycle = wat_call_forwarder(
        r#"{"abi":1,"name":"c_self","version":"1.0","exports":["me"],"events":["command"],"commands":[{"name":"c_self"}]}"#,
        r#"{"op":"call","plugin":"c_self","fn":"me","args":{}}"#,
        true,
    );
    let caller_mutual_cycle = wat_call_forwarder(
        r#"{"abi":1,"name":"shop2","version":"1.0","exports":["ping"],"events":["command"],"commands":[{"name":"c_mut"}]}"#,
        r#"{"op":"call","plugin":"economy","fn":"bounce","args":{}}"#,
        true,
    );

    plugins
        .load_bytes("economy.wasm", &economy_wasm, host.clone())
        .unwrap();
    plugins
        .load_bytes("shop.wasm", &shop_ok, host.clone())
        .unwrap();
    plugins
        .load_bytes("c_ne.wasm", &caller_not_exported, host.clone())
        .unwrap();
    plugins
        .load_bytes("c_nl.wasm", &caller_not_loaded, host.clone())
        .unwrap();
    plugins
        .load_bytes("c_self.wasm", &caller_self_cycle, host.clone())
        .unwrap();
    plugins
        .load_bytes("shop2.wasm", &caller_mutual_cycle, host.clone())
        .unwrap();

    // 1) Success
    let r_ok = plugins
        .dispatch(
            &crate::plugins::Event::Command {
                player: None,
                command: "c_ok".into(),
                args: vec![],
            },
            host.clone(),
        )
        .await;
    let parsed_ok: serde_json::Value =
        serde_json::from_str(&r_ok.reply.unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(parsed_ok, serde_json::json!({"ok": true, "result": 42}));

    // 2) not_exported
    let r_ne = plugins
        .dispatch(
            &crate::plugins::Event::Command {
                player: None,
                command: "c_ne".into(),
                args: vec![],
            },
            host.clone(),
        )
        .await;
    let parsed_ne: serde_json::Value =
        serde_json::from_str(&r_ne.reply.unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(
        parsed_ne,
        serde_json::json!({"ok": false, "error": "not_exported"})
    );

    // 3) not_loaded
    let r_nl = plugins
        .dispatch(
            &crate::plugins::Event::Command {
                player: None,
                command: "c_nl".into(),
                args: vec![],
            },
            host.clone(),
        )
        .await;
    let parsed_nl: serde_json::Value =
        serde_json::from_str(&r_nl.reply.unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(
        parsed_nl,
        serde_json::json!({"ok": false, "error": "not_loaded"})
    );

    // 4) Self-call cycle (fails immediately with "cycle", no deadlock)
    let r_self = plugins
        .dispatch(
            &crate::plugins::Event::Command {
                player: None,
                command: "c_self".into(),
                args: vec![],
            },
            host.clone(),
        )
        .await;
    let parsed_self: serde_json::Value =
        serde_json::from_str(&r_self.reply.unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(
        parsed_self,
        serde_json::json!({"ok": false, "error": "cycle"})
    );

    // 5) Indirect cycle: shop -> economy -> shop (shop calls economy.bounce which calls shop.ping)
    // Add a shop command that calls economy.bounce so shop is on the call stack!
    let mut plugins2 = Plugins::none();
    let shop_bounce = wat_call_forwarder(
        r#"{"abi":1,"name":"shop","version":"1.0","depends":["economy"],"exports":["ping"],"events":["command"],"commands":[{"name":"c_bounce"}]}"#,
        r#"{"op":"call","plugin":"economy","fn":"bounce","args":{}}"#,
        true,
    );
    plugins2
        .load_bytes("economy.wasm", &economy_wasm, host.clone())
        .unwrap();
    plugins2
        .load_bytes("shop.wasm", &shop_bounce, host.clone())
        .unwrap();
    let r_mut = plugins2
        .dispatch(
            &crate::plugins::Event::Command {
                player: None,
                command: "c_bounce".into(),
                args: vec![],
            },
            host.clone(),
        )
        .await;
    let parsed_mut: serde_json::Value =
        serde_json::from_str(&r_mut.reply.unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(
        parsed_mut,
        serde_json::json!({"ok": true, "result": {"ok": false, "error": "cycle"}})
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inter_plugin_emit_delivers_custom_events_to_exact_and_wildcard_subscribers() {
    let host = Arc::new(RecordingHost::default());
    let mut plugins = Plugins::none();

    let emitter = wat_call_forwarder(
        r#"{"abi":1,"name":"shop","version":"1.0","events":["command"],"commands":[{"name":"buy"}]}"#,
        r#"{"op":"emit","channel":"shop:purchase","data":{"item":"diamond","price":25}}"#,
        true,
    );
    let exact = wat_echo_plugin(
        r#"{"abi":1,"name":"exact","version":"1.0","events":["custom:shop:purchase"]}"#,
        None,
    );
    let wild = wat_echo_plugin(
        r#"{"abi":1,"name":"wild","version":"1.0","events":["custom:*"]}"#,
        None,
    );
    let other = wat_echo_plugin(
        r#"{"abi":1,"name":"other","version":"1.0","events":["custom:chat:alert"]}"#,
        None,
    );

    plugins
        .load_bytes("01_shop.wasm", &emitter, host.clone())
        .unwrap();
    plugins
        .load_bytes("02_exact.wasm", &exact, host.clone())
        .unwrap();
    plugins
        .load_bytes("03_wild.wasm", &wild, host.clone())
        .unwrap();
    plugins
        .load_bytes("04_other.wasm", &other, host.clone())
        .unwrap();

    let resp = plugins
        .dispatch(
            &crate::plugins::Event::Command {
                player: None,
                command: "buy".into(),
                args: vec![],
            },
            host.clone(),
        )
        .await;
    let parsed: serde_json::Value =
        serde_json::from_str(&resp.reply.unwrap().replace('\'', "\"")).unwrap();
    assert_eq!(parsed, serde_json::json!({"ok": true, "delivered": 2}));

    plugins.flush().await;

    let mut recorded = host.calls.lock().unwrap().clone();
    recorded.sort_by(|a, b| a.0.cmp(&b.0));
    let expected = serde_json::json!({
        "event": "custom",
        "from": "shop",
        "channel": "shop:purchase",
        "data": {"item": "diamond", "price": 25}
    });
    assert_eq!(
        recorded,
        vec![
            ("exact".to_string(), expected.clone()),
            ("wild".to_string(), expected),
        ]
    );
}

#[test]
fn dependency_ordering_missing_dep_and_cycle_refusal_in_load_dir() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(RecordingHost::default());

    // Alphabetical order would put shop before logger and economy; dependencies must reverse that.
    let shop = wat_echo_plugin(
        r#"{"abi":1,"name":"shop","version":"1.0","depends":["economy"],"soft_depends":["logger"]}"#,
        None,
    );
    let logger = wat_echo_plugin(r#"{"abi":1,"name":"logger","version":"1.0"}"#, None);
    let economy = wat_echo_plugin(r#"{"abi":1,"name":"economy","version":"1.0"}"#, None);
    let orphan = wat_echo_plugin(
        r#"{"abi":1,"name":"orphan","version":"1.0","depends":["does_not_exist"]}"#,
        None,
    );
    let cyc_a = wat_echo_plugin(
        r#"{"abi":1,"name":"cyc_a","version":"1.0","depends":["cyc_b"]}"#,
        None,
    );
    let cyc_b = wat_echo_plugin(
        r#"{"abi":1,"name":"cyc_b","version":"1.0","depends":["cyc_a"]}"#,
        None,
    );

    std::fs::write(dir.path().join("01_shop.wasm"), &shop).unwrap();
    std::fs::write(dir.path().join("02_logger.wasm"), &logger).unwrap();
    std::fs::write(dir.path().join("03_economy.wasm"), &economy).unwrap();
    std::fs::write(dir.path().join("04_orphan.wasm"), &orphan).unwrap();
    std::fs::write(dir.path().join("05_cyc_a.wasm"), &cyc_a).unwrap();
    std::fs::write(dir.path().join("06_cyc_b.wasm"), &cyc_b).unwrap();

    let loaded = Plugins::load_dir(dir.path(), host).unwrap();
    let names: Vec<String> = loaded.list().into_iter().map(|(n, _)| n).collect();

    assert_eq!(names, vec!["logger", "economy", "shop"]);
    assert!(!names.contains(&"orphan".to_string()));
    assert!(!names.contains(&"cyc_a".to_string()));
    assert!(!names.contains(&"cyc_b".to_string()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_keeps_dependents_loaded_and_unload_warns() {
    let (tx, _ev) = tokio::sync::mpsc::unbounded_channel();
    let a = fake_backend("a", tx).await;
    let (_addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
    std::fs::create_dir_all(proxy.plugins_dir()).unwrap();

    let econ_v1 = wat_echo_plugin(
        r#"{"abi":1,"name":"economy","version":"1.0","exports":["balance"]}"#,
        Some(r#"{"result":100}"#),
    );
    let econ_v2 = wat_echo_plugin(
        r#"{"abi":1,"name":"economy","version":"2.0","exports":["balance"]}"#,
        Some(r#"{"result":250}"#),
    );
    let shop = wat_call_forwarder(
        r#"{"abi":1,"name":"shop","version":"1.0","depends":["economy"],"events":["command"],"commands":[{"name":"bal"}]}"#,
        r#"{"op":"call","plugin":"economy","fn":"balance","args":{}}"#,
        true,
    );

    std::fs::write(proxy.plugins_dir().join("economy.wasm"), &econ_v1).unwrap();
    std::fs::write(proxy.plugins_dir().join("shop.wasm"), &shop).unwrap();

    proxy.load_plugin_file("economy.wasm").await.unwrap();
    proxy.load_plugin_file("shop.wasm").await.unwrap();

    // v1 call succeeds -> 100
    let crate::console::Outcome::Lines(out1) = crate::console::execute(&proxy, "bal").await else {
        panic!("expected lines");
    };
    assert!(out1[0].contains("100"), "{out1:?}");

    // Reload economy -> v2, shop stays loaded and calls v2 -> 250
    std::fs::write(proxy.plugins_dir().join("economy.wasm"), &econ_v2).unwrap();
    let crate::console::Outcome::Lines(rel_out) =
        crate::console::execute(&proxy, "plugin reload economy").await
    else {
        panic!("expected lines");
    };
    assert!(
        rel_out[0].contains("Reloaded plugin economy 2.0"),
        "{rel_out:?}"
    );
    assert!(proxy.plugins().find_by_name("shop").is_some());

    let crate::console::Outcome::Lines(out2) = crate::console::execute(&proxy, "bal").await else {
        panic!("expected lines");
    };
    assert!(out2[0].contains("250"), "{out2:?}");

    // Unload economy -> warns that `shop` depends on it, and subsequent call returns not_loaded.
    let crate::console::Outcome::Lines(un_out) =
        crate::console::execute(&proxy, "plugin unload economy").await
    else {
        panic!("expected lines");
    };
    assert!(un_out[0].contains("Unloaded plugin economy."), "{un_out:?}");
    assert!(
        un_out
            .iter()
            .any(|l| l.contains("Warning:") && l.contains("shop")),
        "expected dependent warning in {un_out:?}"
    );

    let crate::console::Outcome::Lines(out3) = crate::console::execute(&proxy, "bal").await else {
        panic!("expected lines");
    };
    assert!(out3[0].contains("not_loaded"), "{out3:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hot_reload_during_in_flight_events_cancels_backlog_and_swaps_cleanly() {
    let (tx, _ev) = tokio::sync::mpsc::unbounded_channel();
    let a = fake_backend("a", tx).await;
    let (_addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            plugins: crate::plugins::PluginsConfig {
                event_timeout_ms: 400,
                queue_capacity: 64,
            },
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;
    std::fs::create_dir_all(proxy.plugins_dir()).unwrap();

    // v1 is deliberately slow on `chat`.
    let v1 = wat_spin_plugin(
        "hotplug",
        &["chat", "disable"],
        None,
        2_000_000,
        Some(r#"{"cancel":"from-v1"}"#),
    );
    let v2 = wat_spin_plugin(
        "hotplug",
        &["chat", "disable"],
        None,
        0,
        Some(r#"{"cancel":"from-v2"}"#),
    );

    std::fs::write(proxy.plugins_dir().join("hotplug.wasm"), &v1).unwrap();
    proxy.load_plugin_file("hotplug.wasm").await.unwrap();

    // Queue 8 in-flight awaited chat events against v1.
    let mut inflight = Vec::new();
    for i in 0..8 {
        let p = Arc::clone(&proxy);
        inflight.push(tokio::spawn(async move {
            p.dispatch_plugin(&crate::plugins::Event::Chat {
                player: serde_json::json!({"name": "Steve"}),
                message: format!("msg-{i}"),
            })
            .await
        }));
    }

    // Swap v2 onto disk and hot-reload while v1 has queued work in flight.
    tokio::time::sleep(Duration::from_millis(10)).await;
    std::fs::write(proxy.plugins_dir().join("hotplug.wasm"), &v2).unwrap();
    let info = tokio::time::timeout(
        Duration::from_secs(3),
        proxy.reload_plugin_by_name("hotplug"),
    )
    .await
    .expect("reload should not hang while events are in flight")
    .expect("reload should succeed");
    assert_eq!(info.name, "hotplug");

    // All in-flight v1 futures must complete promptly without hanging.
    for task in inflight {
        let _ = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("in-flight dispatch must resolve cleanly on reload")
            .expect("dispatch task should not panic");
    }

    // New events immediately route to v2.
    let after = proxy
        .dispatch_plugin(&crate::plugins::Event::Chat {
            player: serde_json::json!({"name": "Steve"}),
            message: "after".into(),
        })
        .await;
    assert_eq!(
        after.cancel,
        Some(crate::plugins::Cancel::Message("from-v2".into()))
    );

    // Check Prometheus metrics output contains our new plugin runtime metrics.
    let rendered = proxy.metrics.render(proxy.as_ref());
    assert!(
        rendered.contains("sweep_plugin_queue_depth{plugin=\"hotplug\"} "),
        "missing queue depth gauge:\n{rendered}"
    );
    assert!(
        rendered.contains("sweep_plugin_event_duration_seconds_count{plugin=\"hotplug\"} "),
        "missing latency histogram:\n{rendered}"
    );
}

#[test]
fn config_plugins_section_parses_and_validates() {
    let base = r#"
bind = "127.0.0.1:25565"
motd = "test"
max_players = 100
online_mode = false
compression_threshold = 256
forwarding = "none"
try = ["lobby"]

[servers]
lobby = "127.0.0.1:25566"
"#;
    let default_cfg: crate::config::Config = toml::from_str(base).unwrap();
    assert_eq!(default_cfg.plugins.event_timeout_ms, 500);
    assert_eq!(default_cfg.plugins.queue_capacity, 4096);

    let custom = format!("{base}\n[plugins]\nevent_timeout_ms = 250\nqueue_capacity = 1024\n");
    let mut cfg: crate::config::Config = toml::from_str(&custom).unwrap();
    cfg.prepare(std::path::Path::new(".")).unwrap();
    assert_eq!(cfg.plugins.event_timeout_ms, 250);
    assert_eq!(cfg.plugins.queue_capacity, 1024);

    let zero_timeout = format!("{base}\n[plugins]\nevent_timeout_ms = 0\n");
    let mut bad1: crate::config::Config = toml::from_str(&zero_timeout).unwrap();
    assert!(bad1.prepare(std::path::Path::new(".")).is_err());

    let zero_cap = format!("{base}\n[plugins]\nqueue_capacity = 0\n");
    let mut bad2: crate::config::Config = toml::from_str(&zero_cap).unwrap();
    assert!(bad2.prepare(std::path::Path::new(".")).is_err());
}
