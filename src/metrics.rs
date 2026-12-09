//! Prometheus metrics over HTTP (`GET /metrics`), for Grafana and friends.
//!
//! # Wiring into the proxy
//!
//! 1. Construct a shared [`Metrics`] instance at startup (e.g. inside `Proxy` or `main.rs`):
//!    `let metrics = Arc::new(Metrics::new());`
//! 2. Implement [`Snapshot`] on a handle to the proxy state (`Proxy` / `Arc<Proxy>`) so
//!    scrape-time gauges read current server, player, and plugin counts without push churn.
//! 3. Spawn [`serve`] in the background with `cfg.metrics.clone()`, `metrics`, and the
//!    [`Snapshot`] handle. When `cfg.metrics.enabled` is `false`, [`serve`] returns `Ok(())`
//!    immediately.
//! 4. Call the recording methods on [`Metrics`] from the listener, login flow, session
//!    bridge, server switcher, and plugin runtime.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

/// Maximum HTTP request bytes read before closing the connection (8 KiB).
const MAX_REQUEST_BYTES: usize = 8 * 1024;

/// Maximum time allowed to read a scrape request and write the response.
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);

/// `[metrics]` in sweep.toml.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct MetricsConfig {
    pub enabled: bool,
    /// Where to serve `/metrics`. Keep it private (localhost or an internal network).
    pub bind: String,
}

impl Default for MetricsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: "127.0.0.1:9225".into(),
        }
    }
}

/// Mechanism used when moving a player between backend servers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SwitchKind {
    /// Seamless switch keeping the connection in play without a loading screen.
    Seamless,
    /// Screen-free switch resetting client state without a full reconnect screen.
    ScreenFree,
    /// Standard configuration-phase server switch.
    Reconfigure,
    /// Fallback switch after a seamless attempt could not complete.
    Fallback,
}

impl SwitchKind {
    /// Label value emitted for `sweep_switches_total{kind="..."}`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Seamless => "seamless",
            Self::ScreenFree => "screen_free",
            Self::Reconfigure => "reconfigure",
            Self::Fallback => "fallback",
        }
    }
}

/// Upper bounds (in seconds) for `sweep_plugin_event_duration_seconds` histogram buckets.
const PLUGIN_LATENCY_BUCKETS: [f64; 12] = [
    0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5,
];

#[derive(Default)]
struct LatencyHistogram {
    buckets: [u64; PLUGIN_LATENCY_BUCKETS.len()],
    count: u64,
    sum_secs: f64,
}

impl LatencyHistogram {
    fn observe(&mut self, secs: f64) {
        self.count += 1;
        self.sum_secs += secs;
        for (i, &le) in PLUGIN_LATENCY_BUCKETS.iter().enumerate() {
            if secs <= le {
                self.buckets[i] += 1;
            }
        }
    }
}

/// Live proxy state sampled on each Prometheus scrape.
///
/// Implement this on `Arc<Proxy>` (or a lightweight state handle) so [`Metrics::render`]
/// can read current backend counts, ping status, and loaded plugin count at scrape time.
pub trait Snapshot {
    /// Connected player counts as `(server_name, count)`.
    fn players_per_server(&self) -> Vec<(String, usize)>;
    /// Backend health as `(name, online, ping_ms)`.
    ///
    /// `online == None` omits `sweep_server_up` for that server until the first probe
    /// finishes; `ping_ms == None` omits `sweep_server_ping_ms`.
    fn server_status(&self) -> Vec<(String, Option<bool>, Option<u64>)>;
    /// Number of currently loaded plugins.
    fn plugins(&self) -> usize;
    /// Current queued event depth for each loaded plugin as `(plugin_name, depth)`.
    fn plugin_queue_depths(&self) -> Vec<(String, usize)> {
        Vec::new()
    }
}

/// Thread-safe Prometheus metrics collector for the proxy.
///
/// All methods take `&self` and use atomics or short-lived synchronous locks so they can
/// be called cheaply from any Tokio task without `.await`.
pub struct Metrics {
    connections: AtomicU64,
    logins_ok: AtomicU64,
    logins_failed: AtomicU64,
    players_online: AtomicU64,
    switches_seamless: AtomicU64,
    switches_screen_free: AtomicU64,
    switches_reconfigure: AtomicU64,
    switches_fallback: AtomicU64,
    kicks: AtomicU64,
    bytes_to_client: AtomicU64,
    bytes_to_backend: AtomicU64,
    rejected: Mutex<BTreeMap<&'static str, u64>>,
    disconnects: Mutex<BTreeMap<&'static str, u64>>,
    anticheat_flags: Mutex<BTreeMap<&'static str, u64>>,
    anticheat_punishments: Mutex<BTreeMap<&'static str, u64>>,
    anticheat_log_dropped: AtomicU64,
    plugin_failures: Mutex<BTreeMap<String, u64>>,
    plugin_events_dropped: Mutex<BTreeMap<String, u64>>,
    plugin_timeouts: Mutex<BTreeMap<String, u64>>,
    plugin_event_durations: Mutex<BTreeMap<String, LatencyHistogram>>,
    started: Instant,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    /// Creates a new zeroed metrics registry and starts the uptime clock.
    pub fn new() -> Self {
        Self {
            connections: AtomicU64::new(0),
            logins_ok: AtomicU64::new(0),
            logins_failed: AtomicU64::new(0),
            players_online: AtomicU64::new(0),
            switches_seamless: AtomicU64::new(0),
            switches_screen_free: AtomicU64::new(0),
            switches_reconfigure: AtomicU64::new(0),
            switches_fallback: AtomicU64::new(0),
            kicks: AtomicU64::new(0),
            bytes_to_client: AtomicU64::new(0),
            bytes_to_backend: AtomicU64::new(0),
            rejected: Mutex::new(BTreeMap::new()),
            disconnects: Mutex::new(BTreeMap::new()),
            anticheat_flags: Mutex::new(BTreeMap::new()),
            anticheat_punishments: Mutex::new(BTreeMap::new()),
            anticheat_log_dropped: AtomicU64::new(0),
            plugin_failures: Mutex::new(BTreeMap::new()),
            plugin_events_dropped: Mutex::new(BTreeMap::new()),
            plugin_timeouts: Mutex::new(BTreeMap::new()),
            plugin_event_durations: Mutex::new(BTreeMap::new()),
            started: Instant::now(),
        }
    }

    /// Call when a client TCP connection is accepted by the proxy listener.
    pub fn connection_opened(&self) {
        self.connections.fetch_add(1, Ordering::Relaxed);
    }

    /// Call when a client login attempt completes (`ok = true`) or fails (`ok = false`).
    pub fn login(&self, ok: bool) {
        if ok {
            self.logins_ok.fetch_add(1, Ordering::Relaxed);
        } else {
            self.logins_failed.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Call when a player enters the play state.
    pub fn player_joined(&self) {
        self.players_online.fetch_add(1, Ordering::Relaxed);
    }

    /// Call when a joined player disconnects (e.g. from the session drop guard).
    pub fn player_left(&self) {
        // Saturate at zero so an unmatched leave call can never wrap to u64::MAX.
        let mut n = self.players_online.load(Ordering::Relaxed);
        while n > 0 {
            match self.players_online.compare_exchange_weak(
                n,
                n - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => n = actual,
            }
        }
    }

    /// Call whenever a player switches backend servers using `kind`.
    pub fn switch(&self, kind: SwitchKind) {
        let counter = match kind {
            SwitchKind::Seamless => &self.switches_seamless,
            SwitchKind::ScreenFree => &self.switches_screen_free,
            SwitchKind::Reconfigure => &self.switches_reconfigure,
            SwitchKind::Fallback => &self.switches_fallback,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// Call when the proxy kicks a player or closes a session with a disconnect reason.
    pub fn kick(&self) {
        self.kicks.fetch_add(1, Ordering::Relaxed);
    }

    /// Call when a connection or login is rejected before play (e.g. `"rate_limit"`).
    pub fn rejected(&self, reason: &'static str) {
        let mut map = self.rejected.lock().unwrap_or_else(|e| e.into_inner());
        *map.entry(reason).or_insert(0) += 1;
    }

    /// Call when a connection or session is disconnected or times out for `reason`.
    pub fn disconnect(&self, reason: &'static str) {
        let mut map = self.disconnects.lock().unwrap_or_else(|e| e.into_inner());
        *map.entry(reason).or_insert(0) += 1;
    }

    /// Returns the recorded disconnect count for `reason`.
    pub fn disconnect_count(&self, reason: &str) -> u64 {
        let map = self.disconnects.lock().unwrap_or_else(|e| e.into_inner());
        map.get(reason).copied().unwrap_or(0)
    }

    /// Call when the integrated anti-cheat flags a player for `check`.
    pub fn anticheat_flag(&self, check: &'static str) {
        let mut map = self
            .anticheat_flags
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *map.entry(check).or_insert(0) += 1;
    }

    /// Call when the integrated anti-cheat triggers a punishment for `check`.
    pub fn anticheat_punishment(&self, check: &'static str) {
        let mut map = self
            .anticheat_punishments
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *map.entry(check).or_insert(0) += 1;
    }

    /// Call when an anti-cheat JSONL log record is dropped because the bounded queue was full.
    pub fn anticheat_log_dropped(&self) {
        self.anticheat_log_dropped.fetch_add(1, Ordering::Relaxed);
    }

    /// Call when a plugin traps, times out, or returns an error.
    pub fn plugin_failure(&self, plugin: &str) {
        let mut map = self
            .plugin_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(count) = map.get_mut(plugin) {
            *count += 1;
        } else {
            map.insert(plugin.to_owned(), 1);
        }
    }

    /// Call when an event is dropped because the plugin's bounded queue is full.
    pub fn plugin_event_dropped(&self, plugin: &str) {
        let mut map = self
            .plugin_events_dropped
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(count) = map.get_mut(plugin) {
            *count += 1;
        } else {
            map.insert(plugin.to_owned(), 1);
        }
    }

    /// Call when an awaited plugin event or inter-plugin call exceeds `event_timeout_ms`.
    pub fn plugin_timeout(&self, plugin: &str) {
        let mut map = self
            .plugin_timeouts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(count) = map.get_mut(plugin) {
            *count += 1;
        } else {
            map.insert(plugin.to_owned(), 1);
        }
    }

    /// Records the execution duration of a plugin event invocation.
    pub fn plugin_event_duration(&self, plugin: &str, duration: Duration) {
        let secs = duration.as_secs_f64();
        let mut map = self
            .plugin_event_durations
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(hist) = map.get_mut(plugin) {
            hist.observe(secs);
        } else {
            let mut hist = LatencyHistogram::default();
            hist.observe(secs);
            map.insert(plugin.to_owned(), hist);
        }
    }

    /// Call in the packet forwarding loop with payload bytes forwarded in each direction.
    pub fn bytes(&self, to_client: u64, to_backend: u64) {
        if to_client > 0 {
            self.bytes_to_client.fetch_add(to_client, Ordering::Relaxed);
        }
        if to_backend > 0 {
            self.bytes_to_backend
                .fetch_add(to_backend, Ordering::Relaxed);
        }
    }

    /// Formats all metrics and live [`Snapshot`] gauges in Prometheus 0.0.4 text format.
    pub fn render(&self, snap: &dyn Snapshot) -> String {
        let mut out = String::with_capacity(2048);

        let players_per_server = snap.players_per_server();
        write_header(
            &mut out,
            "sweep_players",
            "gauge",
            "Number of players currently connected to each backend server.",
        );
        for (server, count) in players_per_server {
            let _ = writeln!(
                out,
                "sweep_players{{server=\"{}\"}} {count}",
                escape_label(&server)
            );
        }

        write_header(
            &mut out,
            "sweep_players_total",
            "gauge",
            "Total number of players currently connected to the proxy.",
        );
        let _ = writeln!(
            out,
            "sweep_players_total {}",
            self.players_online.load(Ordering::Relaxed)
        );

        let statuses = snap.server_status();
        write_header(
            &mut out,
            "sweep_server_up",
            "gauge",
            "Whether each backend server answered its last status ping (1 = up, 0 = down).",
        );
        for (server, online, _) in &statuses {
            if let Some(up) = online {
                let _ = writeln!(
                    out,
                    "sweep_server_up{{server=\"{}\"}} {}",
                    escape_label(server),
                    u8::from(*up)
                );
            }
        }

        write_header(
            &mut out,
            "sweep_server_ping_ms",
            "gauge",
            "Last measured ping latency to each backend server in milliseconds.",
        );
        for (server, _, ping_ms) in &statuses {
            if let Some(ms) = ping_ms {
                let _ = writeln!(
                    out,
                    "sweep_server_ping_ms{{server=\"{}\"}} {ms}",
                    escape_label(server)
                );
            }
        }

        write_header(
            &mut out,
            "sweep_plugins",
            "gauge",
            "Number of currently loaded plugins.",
        );
        let _ = writeln!(out, "sweep_plugins {}", snap.plugins());

        write_header(
            &mut out,
            "sweep_connections_total",
            "counter",
            "Total number of client TCP connections accepted.",
        );
        let _ = writeln!(
            out,
            "sweep_connections_total {}",
            self.connections.load(Ordering::Relaxed)
        );

        write_header(
            &mut out,
            "sweep_logins_total",
            "counter",
            "Total number of login attempts by result.",
        );
        let _ = writeln!(
            out,
            "sweep_logins_total{{result=\"ok\"}} {}",
            self.logins_ok.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            out,
            "sweep_logins_total{{result=\"failed\"}} {}",
            self.logins_failed.load(Ordering::Relaxed)
        );

        write_header(
            &mut out,
            "sweep_switches_total",
            "counter",
            "Total number of backend server switches by mechanism.",
        );
        for (kind, count) in [
            (
                SwitchKind::Seamless,
                self.switches_seamless.load(Ordering::Relaxed),
            ),
            (
                SwitchKind::ScreenFree,
                self.switches_screen_free.load(Ordering::Relaxed),
            ),
            (
                SwitchKind::Reconfigure,
                self.switches_reconfigure.load(Ordering::Relaxed),
            ),
            (
                SwitchKind::Fallback,
                self.switches_fallback.load(Ordering::Relaxed),
            ),
        ] {
            let _ = writeln!(
                out,
                "sweep_switches_total{{kind=\"{}\"}} {count}",
                kind.as_str()
            );
        }

        write_header(
            &mut out,
            "sweep_kicks_total",
            "counter",
            "Total number of players kicked or disconnected with a reason.",
        );
        let _ = writeln!(
            out,
            "sweep_kicks_total {}",
            self.kicks.load(Ordering::Relaxed)
        );

        write_header(
            &mut out,
            "sweep_rejected_total",
            "counter",
            "Total number of pre-play connections or logins rejected by reason.",
        );
        {
            let map = self.rejected.lock().unwrap_or_else(|e| e.into_inner());
            for (reason, count) in map.iter() {
                let _ = writeln!(
                    out,
                    "sweep_rejected_total{{reason=\"{}\"}} {count}",
                    escape_label(reason)
                );
            }
        }

        write_header(
            &mut out,
            "sweep_disconnects_total",
            "counter",
            "Total number of connections disconnected or timed out by reason.",
        );
        {
            let map = self.disconnects.lock().unwrap_or_else(|e| e.into_inner());
            for (reason, count) in map.iter() {
                let _ = writeln!(
                    out,
                    "sweep_disconnects_total{{reason=\"{}\"}} {count}",
                    escape_label(reason)
                );
            }
        }

        write_header(
            &mut out,
            "sweep_anticheat_flags_total",
            "counter",
            "Total number of anti-cheat flags triggered by check.",
        );
        {
            let map = self
                .anticheat_flags
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for (check, count) in map.iter() {
                let _ = writeln!(
                    out,
                    "sweep_anticheat_flags_total{{check=\"{}\"}} {count}",
                    escape_label(check)
                );
            }
        }

        write_header(
            &mut out,
            "sweep_anticheat_punishments_total",
            "counter",
            "Total number of anti-cheat punishments triggered by check.",
        );
        {
            let map = self
                .anticheat_punishments
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for (check, count) in map.iter() {
                let _ = writeln!(
                    out,
                    "sweep_anticheat_punishments_total{{check=\"{}\"}} {count}",
                    escape_label(check)
                );
            }
        }

        write_header(
            &mut out,
            "sweep_anticheat_log_dropped_total",
            "counter",
            "Total number of anti-cheat log records dropped due to a full queue.",
        );
        let _ = writeln!(
            out,
            "sweep_anticheat_log_dropped_total {}",
            self.anticheat_log_dropped.load(Ordering::Relaxed)
        );

        write_header(
            &mut out,
            "sweep_plugin_failures_total",
            "counter",
            "Total number of plugin execution failures by plugin name.",
        );
        {
            let map = self
                .plugin_failures
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for (plugin, count) in map.iter() {
                let _ = writeln!(
                    out,
                    "sweep_plugin_failures_total{{plugin=\"{}\"}} {count}",
                    escape_label(plugin)
                );
            }
        }

        write_header(
            &mut out,
            "sweep_plugin_events_dropped_total",
            "counter",
            "Total number of plugin events dropped because a plugin queue was full.",
        );
        {
            let map = self
                .plugin_events_dropped
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for (plugin, count) in map.iter() {
                let _ = writeln!(
                    out,
                    "sweep_plugin_events_dropped_total{{plugin=\"{}\"}} {count}",
                    escape_label(plugin)
                );
            }
        }

        write_header(
            &mut out,
            "sweep_plugin_timeouts_total",
            "counter",
            "Total number of awaited plugin events or calls that timed out.",
        );
        {
            let map = self
                .plugin_timeouts
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for (plugin, count) in map.iter() {
                let _ = writeln!(
                    out,
                    "sweep_plugin_timeouts_total{{plugin=\"{}\"}} {count}",
                    escape_label(plugin)
                );
            }
        }

        let queue_depths = snap.plugin_queue_depths();
        write_header(
            &mut out,
            "sweep_plugin_queue_depth",
            "gauge",
            "Current number of queued events waiting for each plugin worker.",
        );
        for (plugin, depth) in queue_depths {
            let _ = writeln!(
                out,
                "sweep_plugin_queue_depth{{plugin=\"{}\"}} {depth}",
                escape_label(&plugin)
            );
        }

        write_header(
            &mut out,
            "sweep_plugin_event_duration_seconds",
            "histogram",
            "Execution duration of plugin event invocations in seconds.",
        );
        {
            let map = self
                .plugin_event_durations
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for (plugin, hist) in map.iter() {
                let label = escape_label(plugin);
                for (i, &le) in PLUGIN_LATENCY_BUCKETS.iter().enumerate() {
                    let _ = writeln!(
                        out,
                        "sweep_plugin_event_duration_seconds_bucket{{plugin=\"{label}\",le=\"{le}\"}} {}",
                        hist.buckets[i]
                    );
                }
                let _ = writeln!(
                    out,
                    "sweep_plugin_event_duration_seconds_bucket{{plugin=\"{label}\",le=\"+Inf\"}} {}",
                    hist.count
                );
                let _ = writeln!(
                    out,
                    "sweep_plugin_event_duration_seconds_sum{{plugin=\"{label}\"}} {:.6}",
                    hist.sum_secs
                );
                let _ = writeln!(
                    out,
                    "sweep_plugin_event_duration_seconds_count{{plugin=\"{label}\"}} {}",
                    hist.count
                );
            }
        }

        write_header(
            &mut out,
            "sweep_bytes_total",
            "counter",
            "Total number of proxied bytes forwarded by direction.",
        );
        let _ = writeln!(
            out,
            "sweep_bytes_total{{direction=\"to_client\"}} {}",
            self.bytes_to_client.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            out,
            "sweep_bytes_total{{direction=\"to_backend\"}} {}",
            self.bytes_to_backend.load(Ordering::Relaxed)
        );

        write_header(
            &mut out,
            "sweep_uptime_seconds",
            "gauge",
            "Seconds elapsed since the metrics registry started.",
        );
        let _ = writeln!(
            out,
            "sweep_uptime_seconds {}",
            self.started.elapsed().as_secs()
        );

        write_header(
            &mut out,
            "sweep_build_info",
            "gauge",
            "Build information for this Sweep instance (constant 1).",
        );
        let _ = writeln!(
            out,
            "sweep_build_info{{version=\"{}\"}} 1",
            escape_label(env!("CARGO_PKG_VERSION"))
        );

        out
    }
}

fn write_header(out: &mut String, name: &str, kind: &str, help: &str) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
}

/// Escapes a Prometheus label value per exposition format 0.0.4 (`\`, `"`, `\n`).
fn escape_label(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            c => escaped.push(c),
        }
    }
    escaped
}

/// Serves Prometheus metrics over HTTP/1.1 at `cfg.bind` if `cfg.enabled` is true.
///
/// Spawn this in a background task at proxy startup. Returns `Ok(())` immediately when
/// metrics are disabled in config.
pub async fn serve(
    cfg: MetricsConfig,
    metrics: Arc<Metrics>,
    snap: Arc<dyn Snapshot + Send + Sync>,
) -> anyhow::Result<()> {
    if !cfg.enabled {
        return Ok(());
    }
    let listener = TcpListener::bind(&cfg.bind)
        .await
        .with_context(|| format!("failed to bind metrics server on {}", cfg.bind))?;
    let local_addr = listener.local_addr().ok();
    if let Some(addr) = local_addr {
        tracing::info!("metrics listening on http://{addr}/metrics");
    }
    serve_listener(listener, metrics, snap).await
}

/// Serves Prometheus metrics over an already-bound [`TcpListener`].
///
/// Useful when binding an ephemeral port (`127.0.0.1:0`) in tests or embedding the
/// listener under custom socket setup.
pub async fn serve_listener(
    listener: TcpListener,
    metrics: Arc<Metrics>,
    snap: Arc<dyn Snapshot + Send + Sync>,
) -> anyhow::Result<()> {
    serve_listener_with_timeout(listener, metrics, snap, CONNECTION_TIMEOUT).await
}

async fn serve_listener_with_timeout(
    listener: TcpListener,
    metrics: Arc<Metrics>,
    snap: Arc<dyn Snapshot + Send + Sync>,
    conn_timeout: Duration,
) -> anyhow::Result<()> {
    loop {
        let (stream, _) = listener
            .accept()
            .await
            .context("metrics listener accept failed")?;
        let metrics = Arc::clone(&metrics);
        let snap = Arc::clone(&snap);
        tokio::spawn(async move {
            let _ = timeout(conn_timeout, handle_connection(stream, metrics, snap)).await;
        });
    }
}

async fn handle_connection(
    mut stream: TcpStream,
    metrics: Arc<Metrics>,
    snap: Arc<dyn Snapshot + Send + Sync>,
) -> anyhow::Result<()> {
    let request = read_request(&mut stream).await?;
    let Some(bytes) = request else {
        return Ok(());
    };

    let (status_line, content_type, body) = match headers_complete(&bytes)
        .then(|| parse_get_path(&bytes))
        .flatten()
    {
        Some("/metrics") => (
            "HTTP/1.1 200 OK",
            "text/plain; version=0.0.4",
            metrics.render(&*snap),
        ),
        Some("/healthz" | "/readyz") => (
            "HTTP/1.1 200 OK",
            "text/plain; charset=utf-8",
            "ok\n".to_string(),
        ),
        _ => (
            "HTTP/1.1 404 Not Found",
            "text/plain; charset=utf-8",
            "not found\n".to_string(),
        ),
    };

    let header = format!(
        "{status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.flush().await?;
    let _ = stream.shutdown().await;
    Ok(())
}

/// Reads up to [`MAX_REQUEST_BYTES`] until the end of HTTP headers (or EOF).
async fn read_request(stream: &mut TcpStream) -> anyhow::Result<Option<Vec<u8>>> {
    let mut buf = vec![0u8; MAX_REQUEST_BYTES];
    let mut total = 0;

    while total < MAX_REQUEST_BYTES {
        let n = stream.read(&mut buf[total..]).await?;
        if n == 0 {
            break;
        }
        total += n;
        if headers_complete(&buf[..total]) {
            break;
        }
    }

    if total == 0 {
        return Ok(None);
    }
    buf.truncate(total);
    Ok(Some(buf))
}

fn headers_complete(buf: &[u8]) -> bool {
    buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.windows(2).any(|w| w == b"\n\n")
}

fn parse_get_path(buf: &[u8]) -> Option<&str> {
    let first_line_end = buf.iter().position(|&b| b == b'\n').unwrap_or(buf.len());
    let line = std::str::from_utf8(&buf[..first_line_end]).ok()?;
    let line = line.trim_end_matches('\r');
    let mut parts = line.split_whitespace();
    match (parts.next(), parts.next(), parts.next()) {
        (Some("GET"), Some(path), Some(ver)) if ver.starts_with("HTTP/1.") => Some(path),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct FakeSnapshot {
        players: Vec<(String, usize)>,
        statuses: Vec<(String, Option<bool>, Option<u64>)>,
        plugin_count: usize,
    }

    impl Snapshot for FakeSnapshot {
        fn players_per_server(&self) -> Vec<(String, usize)> {
            self.players.clone()
        }

        fn server_status(&self) -> Vec<(String, Option<bool>, Option<u64>)> {
            self.statuses.clone()
        }

        fn plugins(&self) -> usize {
            self.plugin_count
        }
    }

    #[test]
    fn metrics_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Metrics>();
        assert_send_sync::<SwitchKind>();
    }

    #[test]
    fn render_snapshot_metrics_and_label_escaping() {
        let metrics = Metrics::new();
        let snap = FakeSnapshot {
            players: vec![("lobby".into(), 12), ("a\"b\\c\nd".into(), 3)],
            statuses: vec![
                ("lobby".into(), Some(true), Some(14)),
                ("down".into(), Some(false), None),
                ("pending".into(), None, None),
            ],
            plugin_count: 4,
        };

        let out = metrics.render(&snap);

        assert!(out.contains(
            "# HELP sweep_players Number of players currently connected to each backend server.\n\
             # TYPE sweep_players gauge\n\
             sweep_players{server=\"lobby\"} 12\n\
             sweep_players{server=\"a\\\"b\\\\c\\nd\"} 3\n"
        ));
        assert!(out.contains(
            "# HELP sweep_server_up Whether each backend server answered its last status ping (1 = up, 0 = down).\n\
             # TYPE sweep_server_up gauge\n\
             sweep_server_up{server=\"lobby\"} 1\n\
             sweep_server_up{server=\"down\"} 0\n"
        ));
        assert!(!out.contains("sweep_server_up{server=\"pending\"}"));
        assert!(out.contains("sweep_server_ping_ms{server=\"lobby\"} 14\n"));
        assert!(!out.contains("sweep_server_ping_ms{server=\"down\"}"));
        assert!(out.contains("sweep_plugins 4\n"));
        assert!(out.contains(&format!(
            "sweep_build_info{{version=\"{}\"}} 1\n",
            env!("CARGO_PKG_VERSION")
        )));
    }

    #[test]
    fn counters_and_player_gauge_update_correctly() {
        let metrics = Metrics::new();
        let snap = FakeSnapshot {
            players: vec![],
            statuses: vec![],
            plugin_count: 0,
        };

        metrics.connection_opened();
        metrics.connection_opened();
        metrics.login(true);
        metrics.login(true);
        metrics.login(false);
        metrics.player_joined();
        metrics.player_joined();
        metrics.player_left();
        // Extra player_left must saturate at zero instead of underflowing.
        metrics.player_left();
        metrics.player_left();
        metrics.player_joined();
        metrics.switch(SwitchKind::Seamless);
        metrics.switch(SwitchKind::ScreenFree);
        metrics.switch(SwitchKind::Reconfigure);
        metrics.switch(SwitchKind::Fallback);
        metrics.switch(SwitchKind::Seamless);
        metrics.kick();
        metrics.rejected("rate_limit");
        metrics.rejected("rate_limit");
        metrics.rejected("max_connections");
        metrics.disconnect("login_timeout");
        metrics.disconnect("login_timeout");
        metrics.disconnect("backend_idle_timeout");
        metrics.plugin_failure("bad\"plugin\\1\n");
        metrics.plugin_failure("bad\"plugin\\1\n");
        metrics.bytes(1024, 512);
        metrics.bytes(256, 488);

        let out = metrics.render(&snap);

        assert!(out.contains("sweep_connections_total 2\n"));
        assert!(out.contains("sweep_logins_total{result=\"ok\"} 2\n"));
        assert!(out.contains("sweep_logins_total{result=\"failed\"} 1\n"));
        assert!(out.contains("sweep_players_total 1\n"));
        assert!(out.contains("sweep_switches_total{kind=\"seamless\"} 2\n"));
        assert!(out.contains("sweep_switches_total{kind=\"screen_free\"} 1\n"));
        assert!(out.contains("sweep_switches_total{kind=\"reconfigure\"} 1\n"));
        assert!(out.contains("sweep_switches_total{kind=\"fallback\"} 1\n"));
        assert!(out.contains("sweep_kicks_total 1\n"));
        assert!(out.contains("sweep_rejected_total{reason=\"max_connections\"} 1\n"));
        assert!(out.contains("sweep_rejected_total{reason=\"rate_limit\"} 2\n"));
        assert!(out.contains("sweep_disconnects_total{reason=\"backend_idle_timeout\"} 1\n"));
        assert!(out.contains("sweep_disconnects_total{reason=\"login_timeout\"} 2\n"));
        assert!(out.contains("sweep_plugin_failures_total{plugin=\"bad\\\"plugin\\\\1\\n\"} 2\n"));
        assert!(out.contains("sweep_bytes_total{direction=\"to_client\"} 1280\n"));
        assert!(out.contains("sweep_bytes_total{direction=\"to_backend\"} 1000\n"));
        assert!(out.contains("sweep_uptime_seconds "));
    }

    async fn send_raw_http(addr: std::net::SocketAddr, req: &[u8]) -> String {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(req).await.unwrap();
        let mut resp = Vec::new();
        stream.read_to_end(&mut resp).await.unwrap();
        String::from_utf8(resp).unwrap()
    }

    #[tokio::test]
    async fn serve_disabled_returns_immediately() {
        let metrics = Arc::new(Metrics::new());
        let snap: Arc<dyn Snapshot + Send + Sync> = Arc::new(FakeSnapshot {
            players: vec![],
            statuses: vec![],
            plugin_count: 0,
        });
        serve(MetricsConfig::default(), metrics, snap)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn serve_listener_answers_metrics_and_404s() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let metrics = Arc::new(Metrics::new());
        metrics.connection_opened();
        let snap: Arc<dyn Snapshot + Send + Sync> = Arc::new(FakeSnapshot {
            players: vec![("lobby".into(), 7)],
            statuses: vec![("lobby".into(), Some(true), Some(5))],
            plugin_count: 2,
        });

        let task = tokio::spawn(serve_listener(listener, metrics, snap));

        let ok_resp =
            send_raw_http(addr, b"GET /metrics HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").await;
        assert!(ok_resp.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(ok_resp.contains("Content-Type: text/plain; version=0.0.4\r\n"));
        assert!(ok_resp.contains("Connection: close\r\n"));
        assert!(ok_resp.contains("sweep_players{server=\"lobby\"} 7\n"));
        assert!(ok_resp.contains("sweep_connections_total 1\n"));

        let healthz_resp =
            send_raw_http(addr, b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").await;
        assert!(healthz_resp.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(healthz_resp.ends_with("\r\n\r\nok\n"));

        let readyz_resp =
            send_raw_http(addr, b"GET /readyz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").await;
        assert!(readyz_resp.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(readyz_resp.ends_with("\r\n\r\nok\n"));

        let post_healthz = send_raw_http(
            addr,
            b"POST /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n",
        )
        .await;
        assert!(post_healthz.starts_with("HTTP/1.1 404 Not Found\r\n"));

        let missing_resp =
            send_raw_http(addr, b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").await;
        assert!(missing_resp.starts_with("HTTP/1.1 404 Not Found\r\n"));
        assert!(missing_resp.contains("Connection: close\r\n"));

        let post_resp = send_raw_http(
            addr,
            b"POST /metrics HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n",
        )
        .await;
        assert!(post_resp.starts_with("HTTP/1.1 404 Not Found\r\n"));

        // Request filling the 8 KiB cap without finishing headers must return 404.
        let mut at_cap = b"GET /metrics HTTP/1.1\r\nX-Pad: ".to_vec();
        at_cap.resize(MAX_REQUEST_BYTES, b'a');
        let cap_resp = send_raw_http(addr, &at_cap).await;
        assert!(cap_resp.starts_with("HTTP/1.1 404 Not Found\r\n"));

        // Requests larger than 8 KiB stop reading at 8 KiB and never return 200.
        let mut huge = b"GET /metrics HTTP/1.1\r\nX-Pad: ".to_vec();
        huge.resize(16 * 1024, b'a');
        huge.extend_from_slice(b"\r\n\r\n");
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let _ = stream.write_all(&huge).await;
        let mut huge_resp = Vec::new();
        if stream.read_to_end(&mut huge_resp).await.is_ok() {
            let text = String::from_utf8(huge_resp).unwrap();
            assert!(text.starts_with("HTTP/1.1 404 Not Found\r\n"));
        }

        task.abort();
    }

    #[tokio::test]
    async fn serve_connection_times_out_idle_client() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let metrics = Arc::new(Metrics::new());
        let snap: Arc<dyn Snapshot + Send + Sync> = Arc::new(FakeSnapshot {
            players: vec![],
            statuses: vec![],
            plugin_count: 0,
        });

        let task = tokio::spawn(serve_listener_with_timeout(
            listener,
            metrics,
            snap,
            Duration::from_millis(50),
        ));

        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(b"GET /metrics").await.unwrap();
        let mut buf = [0u8; 64];
        let n = tokio::time::timeout(Duration::from_secs(1), stream.read(&mut buf))
            .await
            .expect("connection should be closed by server timeout")
            .unwrap();
        assert_eq!(n, 0);

        task.abort();
    }

    #[test]
    fn plugin_runtime_metrics_render_dropped_timeouts_queue_depth_and_histogram() {
        struct QueueSnap;
        impl Snapshot for QueueSnap {
            fn players_per_server(&self) -> Vec<(String, usize)> {
                Vec::new()
            }
            fn server_status(&self) -> Vec<(String, Option<bool>, Option<u64>)> {
                Vec::new()
            }
            fn plugins(&self) -> usize {
                1
            }
            fn plugin_queue_depths(&self) -> Vec<(String, usize)> {
                vec![("shop".into(), 17)]
            }
        }

        let metrics = Metrics::new();
        metrics.plugin_event_dropped("shop");
        metrics.plugin_event_dropped("shop");
        metrics.plugin_timeout("shop");
        metrics.plugin_event_duration("shop", Duration::from_millis(3));
        metrics.plugin_event_duration("shop", Duration::from_millis(120));

        let out = metrics.render(&QueueSnap);
        assert!(out.contains("sweep_plugin_events_dropped_total{plugin=\"shop\"} 2\n"));
        assert!(out.contains("sweep_plugin_timeouts_total{plugin=\"shop\"} 1\n"));
        assert!(out.contains("sweep_plugin_queue_depth{plugin=\"shop\"} 17\n"));
        assert!(out.contains(
            "sweep_plugin_event_duration_seconds_bucket{plugin=\"shop\",le=\"0.005\"} 1\n"
        ));
        assert!(out.contains(
            "sweep_plugin_event_duration_seconds_bucket{plugin=\"shop\",le=\"0.25\"} 2\n"
        ));
        assert!(out.contains(
            "sweep_plugin_event_duration_seconds_bucket{plugin=\"shop\",le=\"+Inf\"} 2\n"
        ));
        assert!(out.contains("sweep_plugin_event_duration_seconds_count{plugin=\"shop\"} 2\n"));
    }
}
