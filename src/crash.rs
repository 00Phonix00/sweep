//! Crash reports, on-demand diagnostic bundles, log ring buffer, and config sanitization.

use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rand::RngCore;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::config::{Config, Forwarding, PingPassthrough};
use crate::session::Proxy;
use crate::versions;

/// Maximum number of formatted log lines retained in memory for reports.
pub const LOG_BUFFER_CAPACITY: usize = 200;

/// Maximum byte length of a single cached log line (strictly bounds ring buffer memory).
pub const MAX_LOG_LINE_BYTES: usize = 1024;

/// Maximum number of automatic crash reports written per rolling hour.
pub const MAX_CRASHES_PER_HOUR: usize = 10;

/// Rolling rate-limit window for automatic crash reports.
pub const CRASH_RATE_WINDOW: Duration = Duration::from_secs(3600);

/// Maximum number of report files retained in `crash_dir` (oldest deleted first).
pub const MAX_REPORT_FILES: usize = 50;

/// Placeholder replacing redacted secret values.
pub const REDACTED: &str = "<redacted>";

/// `[diagnostics]` section in `sweep.toml`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct DiagnosticsConfig {
    /// Directory where crash and diagnostic reports are written (relative to `sweep.toml`).
    pub crash_dir: String,
    /// Whether to include online player usernames in diagnostic/crash reports (default `false`).
    pub include_player_names: bool,
}

impl Default for DiagnosticsConfig {
    fn default() -> Self {
        Self {
            crash_dir: "crash-reports".into(),
            include_player_names: false,
        }
    }
}

/// Resolves a configured `crash_dir` against `base_dir` if relative.
pub fn resolve_crash_dir(base_dir: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base_dir.join(p)
    }
}

/// Sweep crate version from Cargo.
pub fn sweep_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Build-time git commit hash, if available when Sweep was compiled.
pub fn git_commit() -> Option<&'static str> {
    option_env!("SWEEP_GIT_COMMIT").filter(|s| !s.is_empty())
}

/// Build-time `rustc --version` string, if available when Sweep was compiled.
pub fn rustc_version() -> Option<&'static str> {
    option_env!("SWEEP_RUSTC_VERSION").filter(|s| !s.is_empty())
}

/// Process start time fallback when no active context has been registered yet.
fn process_start() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}

/// Process-wide random salt used for irreversible but consistent player IP hashing.
fn ip_hash_salt() -> &'static [u8; 16] {
    static SALT: OnceLock<[u8; 16]> = OnceLock::new();
    SALT.get_or_init(|| {
        let mut buf = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut buf);
        buf
    })
}

/// Replaces an IP address with a short SHA-256 hash prefix (`ip:<12 hex chars>`).
pub fn hash_ip(ip: &str) -> String {
    hash_ip_with_salt(ip, ip_hash_salt())
}

/// Deterministic variant of [`hash_ip`] with an explicit salt (useful in tests).
pub fn hash_ip_with_salt(ip: &str, salt: &[u8]) -> String {
    let trimmed = ip.trim();
    let normalized = if let Ok(sa) = trimmed.parse::<SocketAddr>() {
        sa.ip().to_string()
    } else if let Ok(addr) = trimmed.parse::<IpAddr>() {
        addr.to_string()
    } else {
        trimmed.to_string()
    };
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(b":");
    hasher.update(normalized.as_bytes());
    let digest = hasher.finalize();
    format!(
        "ip:{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5]
    )
}

/// Truncates `s` to at most `max_bytes` on a UTF-8 character boundary.
fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Bounded in-memory ring buffer storing recent formatted log lines.
pub struct LogRingBuffer {
    capacity: usize,
    lines: Mutex<VecDeque<String>>,
}

impl LogRingBuffer {
    /// Creates a new ring buffer holding at most `capacity` formatted log lines.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            lines: Mutex::new(VecDeque::with_capacity(capacity)),
        }
    }

    /// Appends one formatted line, sanitizing embedded newlines and bounding its length.
    pub fn push(&self, raw: String) {
        if self.capacity == 0 {
            return;
        }
        let cleaned = if raw.contains(['\n', '\r']) {
            raw.replace(['\r', '\n'], " ")
        } else {
            raw
        };
        let bounded = if cleaned.len() > MAX_LOG_LINE_BYTES {
            let prefix = truncate_utf8(&cleaned, MAX_LOG_LINE_BYTES.saturating_sub(3));
            format!("{prefix}...")
        } else {
            cleaned
        };
        let mut guard = self.lines.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= self.capacity {
            guard.pop_front();
        }
        guard.push_back(bounded);
    }

    /// Returns a copy of buffered lines (oldest first).
    pub fn snapshot(&self) -> Vec<String> {
        let guard = self.lines.lock().unwrap_or_else(|e| e.into_inner());
        guard.iter().cloned().collect()
    }

    /// Non-blocking snapshot for panic hooks (avoids deadlocking if panicked inside the lock).
    pub fn snapshot_nonblocking(&self) -> Option<Vec<String>> {
        match self.lines.try_lock() {
            Ok(guard) => Some(guard.iter().cloned().collect()),
            Err(std::sync::TryLockError::Poisoned(e)) => {
                Some(e.into_inner().iter().cloned().collect())
            }
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    /// Current number of buffered lines.
    pub fn len(&self) -> usize {
        self.lines.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Returns `true` when no lines are buffered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Maximum number of lines this ring buffer retains.
    pub fn capacity(&self) -> usize {
        self.capacity
    }
}

/// Process-wide log ring buffer populated by [`log_ring_layer`].
pub fn global_log_buffer() -> Arc<LogRingBuffer> {
    static BUF: OnceLock<Arc<LogRingBuffer>> = OnceLock::new();
    Arc::clone(BUF.get_or_init(|| Arc::new(LogRingBuffer::new(LOG_BUFFER_CAPACITY))))
}

/// A lightweight `tracing_subscriber::Layer` that records formatted log lines into a
/// [`LogRingBuffer`] with bounded memory and minimal overhead.
#[derive(Clone)]
pub struct LogRingLayer {
    buffer: Arc<LogRingBuffer>,
}

impl LogRingLayer {
    /// Creates a layer backed by the global 200-line ring buffer.
    pub fn global() -> Self {
        Self {
            buffer: global_log_buffer(),
        }
    }

    /// Creates a layer backed by a custom ring buffer (useful for isolated tests).
    pub fn with_buffer(buffer: Arc<LogRingBuffer>) -> Self {
        Self { buffer }
    }
}

/// Returns the global [`LogRingLayer`] to attach to the `tracing_subscriber` registry.
pub fn log_ring_layer() -> LogRingLayer {
    LogRingLayer::global()
}

struct LineFieldVisitor {
    message: Option<String>,
    fields: String,
}

impl LineFieldVisitor {
    fn new() -> Self {
        Self {
            message: None,
            fields: String::new(),
        }
    }

    fn push_kv(&mut self, name: &str, val: std::fmt::Arguments<'_>) {
        if !self.fields.is_empty() {
            self.fields.push(' ');
        }
        let _ = write!(&mut self.fields, "{name}={val}");
    }
}

impl tracing::field::Visit for LineFieldVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let mut s = String::new();
            let _ = write!(&mut s, "{value:?}");
            self.message = Some(s);
        } else {
            self.push_kv(field.name(), format_args!("{value:?}"));
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            self.push_kv(field.name(), format_args!("{value}"));
        }
    }

    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        self.push_kv(field.name(), format_args!("{value}"));
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.push_kv(field.name(), format_args!("{value}"));
    }

    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        self.push_kv(field.name(), format_args!("{value}"));
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for LogRingLayer {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let secs = now_unix_secs();
        let (_, _, _, hh, mm, ss) = unix_secs_to_utc(secs);
        let level = match *event.metadata().level() {
            tracing::Level::ERROR => "ERROR",
            tracing::Level::WARN => "WARN ",
            tracing::Level::INFO => "INFO ",
            tracing::Level::DEBUG => "DEBUG",
            tracing::Level::TRACE => "TRACE",
        };
        let target = event.metadata().target();
        let mut visitor = LineFieldVisitor::new();
        event.record(&mut visitor);

        let mut line = String::with_capacity(128);
        let _ = write!(&mut line, "{hh:02}:{mm:02}:{ss:02} {level} {target}:");
        if let Some(msg) = visitor.message {
            line.push(' ');
            line.push_str(&msg);
        }
        if !visitor.fields.is_empty() {
            line.push(' ');
            line.push_str(&visitor.fields);
        }
        self.buffer.push(line);
    }
}

/// Converts Unix timestamp seconds to `(year, month, day, hour, minute, second)` in UTC
/// using Howard Hinnant's civil-from-days algorithm.
pub(crate) fn unix_secs_to_utc(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rem = (secs % 86_400) as u32;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32, hour, minute, second)
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn format_filename_timestamp(secs: u64) -> String {
    let (y, m, d, hh, mm, ss) = unix_secs_to_utc(secs);
    format!("{y:04}{m:02}{d:02}-{hh:02}{mm:02}{ss:02}")
}

fn format_human_timestamp(secs: u64) -> String {
    let (y, m, d, hh, mm, ss) = unix_secs_to_utc(secs);
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02} UTC")
}

fn format_uptime(dur: Duration) -> String {
    let total = dur.as_secs();
    let days = total / 86_400;
    let hours = (total % 86_400) / 3600;
    let mins = (total % 3600) / 60;
    let secs = total % 60;
    if days > 0 {
        format!("{days}d {hours}h {mins}m {secs}s ({total}s)")
    } else {
        format!("{hours}h {mins}m {secs}s ({total}s)")
    }
}

fn short_report_id() -> String {
    let bytes = Uuid::new_v4();
    let b = bytes.as_bytes();
    format!("{:02x}{:02x}{:02x}{:02x}", b[0], b[1], b[2], b[3])
}

// ---------------------------------------------------------------------------
// Sanitization: TOML walk, URL credential redaction, log IP/secret scrubbing
// ---------------------------------------------------------------------------

/// Returns `true` if a TOML key name indicates a secret whose value must be redacted.
pub fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "secret",
        "password",
        "passwd",
        "passphrase",
        "token",
        "key",
        "credential",
        "authorization",
        "cookie",
    ];
    PATTERNS.iter().any(|pat| lower.contains(pat))
}

fn redact_value_in_place(value: &mut toml::Value) {
    match value {
        toml::Value::Table(map) => {
            for (_, v) in map.iter_mut() {
                redact_value_in_place(v);
            }
        }
        toml::Value::Array(items) => {
            for item in items.iter_mut() {
                redact_value_in_place(item);
            }
        }
        _ => {
            *value = toml::Value::String(REDACTED.to_string());
        }
    }
}

/// Recursively walks a parsed TOML value, redacting sensitive keys and URL credentials.
pub fn sanitize_toml_value(value: &mut toml::Value) {
    match value {
        toml::Value::Table(map) => {
            for (k, v) in map.iter_mut() {
                if is_sensitive_key(k) {
                    redact_value_in_place(v);
                } else {
                    sanitize_toml_value(v);
                }
            }
        }
        toml::Value::Array(items) => {
            for item in items.iter_mut() {
                sanitize_toml_value(item);
            }
        }
        toml::Value::String(s) => {
            *s = redact_string_secrets(s);
        }
        _ => {}
    }
}

/// Parses a raw TOML document, walks and sanitizes it, and returns pretty-printed TOML.
pub fn sanitize_toml_str(raw: &str) -> Result<String> {
    let mut val: toml::Value = toml::from_str(raw).context("parsing TOML for sanitization")?;
    sanitize_toml_value(&mut val);
    toml::to_string_pretty(&val).context("serializing sanitized TOML")
}

/// Redacts credentials in URLs (`scheme://user:pass@host`, sensitive query parameters),
/// `Bearer`/`Basic` auth headers, and inline `password=` / `token=` / `secret=` pairs.
pub fn redact_string_secrets(input: &str) -> String {
    let step1 = redact_urls_in_str(input);
    let step2 = redact_auth_schemes(&step1);
    redact_inline_kv_secrets(&step2)
}

/// Redacts `user:pass@` userinfo and sensitive query parameters in any URL within `input`.
pub fn redact_urls_in_str(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(sep_idx) = rest.find("://") {
        // Verify a valid URL scheme immediately precedes `://`.
        let before = &rest[..sep_idx];
        let scheme_start = before
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
            .map(|i| i + 1)
            .unwrap_or(0);
        let scheme = &before[scheme_start..];
        let valid_scheme = !scheme.is_empty()
            && scheme
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic());

        if !valid_scheme {
            out.push_str(&rest[..sep_idx + 3]);
            rest = &rest[sep_idx + 3..];
            continue;
        }

        // Emit everything up through `scheme://`.
        out.push_str(&rest[..sep_idx + 3]);
        let after_scheme = &rest[sep_idx + 3..];

        // Find end of this URL token (whitespace or common delimiters).
        let url_end = after_scheme
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')' | ']' | ',' | ';')
            })
            .unwrap_or(after_scheme.len());
        let url_body = &after_scheme[..url_end];

        // Authority ends at the first `/`, `?`, or `#`.
        let auth_end = url_body.find(['/', '?', '#']).unwrap_or(url_body.len());
        let authority = &url_body[..auth_end];
        let tail = &url_body[auth_end..];

        // In RFC 3986, userinfo ends at the last `@` inside the authority.
        if let Some(at_idx) = authority.rfind('@') {
            out.push_str(REDACTED);
            out.push('@');
            out.push_str(&authority[at_idx + 1..]);
        } else {
            out.push_str(authority);
        }

        // Redact sensitive query parameters if `?` is present in the URL tail.
        if let Some(q_idx) = tail.find('?') {
            out.push_str(&tail[..=q_idx]);
            let after_q = &tail[q_idx + 1..];
            let (query, frag) = match after_q.find('#') {
                Some(h) => (&after_q[..h], &after_q[h..]),
                None => (after_q, ""),
            };
            for (i, pair) in query.split('&').enumerate() {
                if i > 0 {
                    out.push('&');
                }
                if let Some((k, _v)) = pair.split_once('=')
                    && is_sensitive_query_param(k)
                {
                    out.push_str(k);
                    out.push('=');
                    out.push_str(REDACTED);
                } else {
                    out.push_str(pair);
                }
            }
            out.push_str(frag);
        } else {
            out.push_str(tail);
        }

        rest = &after_scheme[url_end..];
    }

    out.push_str(rest);
    out
}

fn is_sensitive_query_param(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "pass" | "pwd" | "auth" | "sig" | "signature"
    ) || is_sensitive_key(&lower)
}

fn redact_auth_schemes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let bytes = input.as_bytes();
    while i < bytes.len() {
        let rem = &input[i..];
        let matched = if rem.len() > 7 && rem[..7].eq_ignore_ascii_case("bearer ") {
            Some(7)
        } else if rem.len() > 6 && rem[..6].eq_ignore_ascii_case("basic ") {
            Some(6)
        } else {
            None
        };
        if let Some(prefix_len) = matched {
            let at_boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            if at_boundary {
                out.push_str(&rem[..prefix_len]);
                let after = &rem[prefix_len..];
                let tok_end = after
                    .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')'))
                    .unwrap_or(after.len());
                if tok_end > 0 {
                    out.push_str(REDACTED);
                    i += prefix_len + tok_end;
                    continue;
                }
            }
        }
        let ch = rem.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_inline_kv_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let bytes = input.as_bytes();
    const KEYS: &[&str] = &[
        "password=",
        "passwd=",
        "passphrase=",
        "pwd=",
        "secret=",
        "token=",
        "api_key=",
        "apikey=",
    ];
    while i < bytes.len() {
        let rem = &input[i..];
        let at_boundary = i == 0
            || matches!(
                bytes[i - 1],
                b' ' | b'\t' | b';' | b'&' | b'?' | b',' | b'(' | b'"' | b'\''
            );
        if at_boundary
            && let Some(&k) = KEYS
                .iter()
                .find(|&&k| rem.len() >= k.len() && rem[..k.len()].eq_ignore_ascii_case(k))
        {
            out.push_str(&rem[..k.len()]);
            let after = &rem[k.len()..];
            let val_end = after
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, ';' | '&' | '"' | '\'' | ')' | ',')
                })
                .unwrap_or(after.len());
            if val_end > 0 {
                out.push_str(REDACTED);
                i += k.len() + val_end;
                continue;
            }
        }
        let ch = rem.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Scrubs URL credentials, auth tokens, and IPv4/IPv6 addresses from a log line.
pub fn scrub_log_line(line: &str) -> String {
    let secrets_scrubbed = redact_string_secrets(line);
    scrub_ips_in_str(&secrets_scrubbed)
}

fn scrub_ips_in_str(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut start = 0;
    for (idx, ch) in input.char_indices() {
        if ch.is_whitespace() {
            if start < idx {
                out.push_str(&scrub_ip_token(&input[start..idx]));
            }
            out.push(ch);
            start = idx + ch.len_utf8();
        }
    }
    if start < input.len() {
        out.push_str(&scrub_ip_token(&input[start..]));
    }
    out
}

fn scrub_ip_token(token: &str) -> String {
    // Handle `key=value` tokens such as `addr=203.0.113.5:51234`.
    if let Some((prefix, val)) = token.split_once('=')
        && !prefix.is_empty()
        && !val.is_empty()
    {
        return format!("{prefix}={}", scrub_ip_token(val));
    }

    // Trim surrounding punctuation (preserving it in the output).
    let lead_len = token
        .find(|c: char| !matches!(c, '(' | '"' | '\'' | '<' | '{'))
        .unwrap_or(token.len());
    let rest = &token[lead_len..];
    let trail_start = rest
        .rfind(|c: char| !matches!(c, ':' | ',' | ';' | ')' | '"' | '\'' | '>' | '}' | '.'))
        .map(|i| i + rest[i..].chars().next().map_or(0, char::len_utf8))
        .unwrap_or(0);
    let lead = &token[..lead_len];
    let core = &rest[..trail_start];
    let trail = &rest[trail_start..];

    if core.is_empty() {
        return token.to_string();
    }

    if let Ok(sa) = core.parse::<SocketAddr>() {
        return format!(
            "{lead}{}:{}{trail}",
            hash_ip(&sa.ip().to_string()),
            sa.port()
        );
    }
    if let Ok(ip) = core.parse::<IpAddr>() {
        return format!("{lead}{}{trail}", hash_ip(&ip.to_string()));
    }
    if let Some(inner) = core.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
        && let Ok(ip6) = inner.parse::<Ipv6Addr>()
    {
        return format!("{lead}[{}]{trail}", hash_ip(&ip6.to_string()));
    }
    token.to_string()
}

/// Converts an in-memory [`Config`] into a sanitized TOML string.
/// Used when `config_path` is unavailable or unreadable on disk, and in tests.
pub fn config_to_sanitized_toml(cfg: &Config) -> String {
    let mut val = config_to_toml_value(cfg);
    sanitize_toml_value(&mut val);
    toml::to_string_pretty(&val)
        .unwrap_or_else(|e| format!("# failed to render sanitized config: {e}\n"))
}

fn str_val(s: impl Into<String>) -> toml::Value {
    toml::Value::String(s.into())
}

fn str_vec(v: &[String]) -> toml::Value {
    toml::Value::Array(v.iter().cloned().map(toml::Value::String).collect())
}

fn config_to_toml_value(cfg: &Config) -> toml::Value {
    let mut root = toml::Table::new();
    root.insert("bind".into(), str_val(&cfg.bind));
    root.insert("motd".into(), str_val(&cfg.motd));
    root.insert(
        "max_players".into(),
        toml::Value::Integer(i64::from(cfg.max_players)),
    );
    root.insert("online_mode".into(), toml::Value::Boolean(cfg.online_mode));
    root.insert(
        "prevent_proxy_connections".into(),
        toml::Value::Boolean(cfg.prevent_proxy_connections),
    );
    root.insert(
        "kick_existing_player".into(),
        toml::Value::Boolean(cfg.kick_existing_player),
    );
    root.insert(
        "compression_threshold".into(),
        toml::Value::Integer(i64::from(cfg.compression_threshold)),
    );
    let fwd = match cfg.forwarding {
        Forwarding::None => "none",
        Forwarding::Legacy => "legacy",
        Forwarding::Modern => "modern",
    };
    root.insert("forwarding".into(), str_val(fwd));
    root.insert("forwarding_secret".into(), str_val(&cfg.forwarding_secret));
    if let Some(fav) = &cfg.favicon {
        root.insert("favicon".into(), str_val(fav));
    }
    let pp = match cfg.ping_passthrough {
        PingPassthrough::Disabled => "disabled",
        PingPassthrough::Description => "description",
        PingPassthrough::All => "all",
    };
    root.insert("ping_passthrough".into(), str_val(pp));
    root.insert(
        "seamless_switch".into(),
        toml::Value::Boolean(cfg.seamless_switch),
    );
    root.insert("try".into(), str_vec(&cfg.try_servers));
    root.insert(
        "proxy_protocol".into(),
        toml::Value::Boolean(cfg.proxy_protocol),
    );
    root.insert(
        "proxy_protocol_trusted".into(),
        str_vec(&cfg.proxy_protocol_trusted),
    );
    root.insert("plugins_dir".into(), str_val(&cfg.plugins_dir));
    root.insert(
        "plugins_auto_reload".into(),
        toml::Value::Boolean(cfg.plugins_auto_reload),
    );
    if let Some(sock) = &cfg.control_socket {
        root.insert("control_socket".into(), str_val(sock));
    }
    root.insert(
        "read_timeout_secs".into(),
        toml::Value::Integer(cfg.read_timeout_secs as i64),
    );
    root.insert(
        "bungee_plugin_channel".into(),
        toml::Value::Boolean(cfg.bungee_plugin_channel),
    );
    root.insert(
        "accept_transfers".into(),
        toml::Value::Boolean(cfg.accept_transfers),
    );

    let mut servers = toml::Table::new();
    for (k, v) in &cfg.servers {
        servers.insert(k.clone(), str_val(v));
    }
    root.insert("servers".into(), toml::Value::Table(servers));

    if !cfg.forced_hosts.is_empty() {
        let mut fh = toml::Table::new();
        for (k, v) in &cfg.forced_hosts {
            fh.insert(k.clone(), str_vec(v));
        }
        root.insert("forced_hosts".into(), toml::Value::Table(fh));
    }

    let mut groups = toml::Table::new();
    let strat = match cfg.groups.strategy {
        crate::balance::Strategy::LeastPlayers => "least-players",
        crate::balance::Strategy::Random => "random",
        crate::balance::Strategy::First => "first",
    };
    groups.insert("strategy".into(), str_val(strat));
    for (k, v) in &cfg.groups.groups {
        groups.insert(k.clone(), str_vec(v));
    }
    root.insert("groups".into(), toml::Value::Table(groups));

    let mut limits = toml::Table::new();
    limits.insert(
        "connections_per_ip_per_sec".into(),
        toml::Value::Integer(i64::from(cfg.limits.connections_per_ip_per_sec)),
    );
    limits.insert(
        "logins_per_ip_per_min".into(),
        toml::Value::Integer(i64::from(cfg.limits.logins_per_ip_per_min)),
    );
    limits.insert(
        "logins_per_sec".into(),
        toml::Value::Integer(i64::from(cfg.limits.logins_per_sec)),
    );
    limits.insert(
        "max_connections_per_ip".into(),
        toml::Value::Integer(i64::from(cfg.limits.max_connections_per_ip)),
    );
    limits.insert(
        "login_timeout_secs".into(),
        toml::Value::Integer(cfg.limits.login_timeout_secs as i64),
    );
    limits.insert("exempt".into(), str_vec(&cfg.limits.exempt));
    root.insert("limits".into(), toml::Value::Table(limits));

    let mut metrics = toml::Table::new();
    metrics.insert("enabled".into(), toml::Value::Boolean(cfg.metrics.enabled));
    metrics.insert("bind".into(), str_val(&cfg.metrics.bind));
    root.insert("metrics".into(), toml::Value::Table(metrics));

    let mut limbo = toml::Table::new();
    limbo.insert("enabled".into(), toml::Value::Boolean(cfg.limbo.enabled));
    limbo.insert("name".into(), str_val(&cfg.limbo.name));
    limbo.insert("fallback".into(), toml::Value::Boolean(cfg.limbo.fallback));
    limbo.insert(
        "join_when_down".into(),
        toml::Value::Boolean(cfg.limbo.join_when_down),
    );
    limbo.insert("probe".into(), toml::Value::Boolean(cfg.limbo.probe));
    limbo.insert("listed".into(), toml::Value::Boolean(cfg.limbo.listed));
    limbo.insert(
        "reconnect".into(),
        toml::Value::Boolean(cfg.limbo.reconnect),
    );
    limbo.insert(
        "reconnect_delay_ms".into(),
        toml::Value::Integer(cfg.limbo.reconnect_delay_ms as i64),
    );
    root.insert("limbo".into(), toml::Value::Table(limbo));

    let mut perms = toml::Table::new();
    perms.insert("storage".into(), str_val(&cfg.permissions.storage));
    perms.insert(
        "table_prefix".into(),
        str_val(&cfg.permissions.table_prefix),
    );
    perms.insert(
        "sync_interval_secs".into(),
        toml::Value::Integer(cfg.permissions.sync_interval_secs as i64),
    );
    root.insert("permissions".into(), toml::Value::Table(perms));

    let mut fg = toml::Table::new();
    fg.insert(
        "enabled".into(),
        toml::Value::Boolean(cfg.floodgate.enabled),
    );
    fg.insert("key_file".into(), str_val(&cfg.floodgate.key_file));
    fg.insert(
        "username_prefix".into(),
        str_val(&cfg.floodgate.username_prefix),
    );
    fg.insert(
        "replace_spaces".into(),
        toml::Value::Boolean(cfg.floodgate.replace_spaces),
    );
    fg.insert(
        "send_floodgate_data".into(),
        toml::Value::Boolean(cfg.floodgate.send_floodgate_data),
    );
    root.insert("floodgate".into(), toml::Value::Table(fg));

    let mut ac = toml::Table::new();
    ac.insert(
        "enabled".into(),
        toml::Value::Boolean(cfg.anticheat.enabled),
    );
    ac.insert("action".into(), str_val(&cfg.anticheat.action));
    ac.insert(
        "setback".into(),
        toml::Value::Boolean(cfg.anticheat.setback),
    );
    ac.insert(
        "vl_kick".into(),
        toml::Value::Integer(i64::from(cfg.anticheat.vl_kick)),
    );
    ac.insert(
        "vl_decay_secs".into(),
        toml::Value::Integer(cfg.anticheat.vl_decay_secs as i64),
    );
    ac.insert(
        "ignore_bedrock".into(),
        toml::Value::Boolean(cfg.anticheat.ignore_bedrock),
    );
    ac.insert("log_file".into(), str_val(&cfg.anticheat.log_file));
    root.insert("anticheat".into(), toml::Value::Table(ac));

    let mut vanish = toml::Table::new();
    vanish.insert("enabled".into(), toml::Value::Boolean(cfg.vanish.enabled));
    vanish.insert(
        "auto_vanish_permission".into(),
        str_val(&cfg.vanish.auto_vanish_permission),
    );
    vanish.insert("storage_file".into(), str_val(&cfg.vanish.storage_file));
    root.insert("vanish".into(), toml::Value::Table(vanish));

    let mut diag = toml::Table::new();
    diag.insert("crash_dir".into(), str_val(&cfg.diagnostics.crash_dir));
    diag.insert(
        "include_player_names".into(),
        toml::Value::Boolean(cfg.diagnostics.include_player_names),
    );
    root.insert("diagnostics".into(), toml::Value::Table(diag));

    toml::Value::Table(root)
}

// ---------------------------------------------------------------------------
// Rate limiter and rotation
// ---------------------------------------------------------------------------

/// Rolling-window rate limiter preventing panic storms from flooding disk.
#[derive(Debug)]
pub struct CrashRateLimiter {
    max_per_window: usize,
    window: Duration,
    timestamps: VecDeque<Instant>,
}

impl CrashRateLimiter {
    pub fn new(max_per_window: usize, window: Duration) -> Self {
        Self {
            max_per_window,
            window,
            timestamps: VecDeque::with_capacity(max_per_window),
        }
    }

    /// Returns `true` and records `now` if another crash report may be written.
    pub fn try_acquire(&mut self, now: Instant) -> bool {
        while let Some(&oldest) = self.timestamps.front() {
            if now.saturating_duration_since(oldest) >= self.window {
                self.timestamps.pop_front();
            } else {
                break;
            }
        }
        if self.timestamps.len() >= self.max_per_window {
            return false;
        }
        self.timestamps.push_back(now);
        true
    }
}

fn is_report_filename(name: &str) -> bool {
    name.ends_with(".txt") && (name.starts_with("crash-") || name.starts_with("report-"))
}

/// Extracts the `YYYYMMDD-HHMMSS` portion from `crash-YYYYMMDD-HHMMSS-...` or
/// `report-YYYYMMDD-HHMMSS-...` so rotation sorts consistently across both prefixes.
fn extract_filename_timestamp_key(name: &str) -> Option<&str> {
    let rest = name
        .strip_prefix("crash-")
        .or_else(|| name.strip_prefix("report-"))?;
    if rest.len() >= 15
        && rest.as_bytes()[8] == b'-'
        && rest.as_bytes()[..8].iter().all(u8::is_ascii_digit)
        && rest.as_bytes()[9..15].iter().all(u8::is_ascii_digit)
    {
        Some(&rest[..15])
    } else {
        None
    }
}

/// Deletes the oldest report files in `dir` so at most `max_files` remain.
/// Returns the number of deleted files.
pub fn prune_old_reports(dir: &Path, max_files: usize) -> Result<usize> {
    let entries = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };

    let mut files: Vec<(String, Option<String>, SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !is_report_filename(&name) {
            continue;
        }
        let ts_key = extract_filename_timestamp_key(&name).map(str::to_string);
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        files.push((name, ts_key, mtime, path));
    }

    if files.len() <= max_files {
        return Ok(0);
    }

    // Oldest first: compare timestamp embedded in filename, then mtime, then filename.
    files.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.0.cmp(&b.0))
    });

    let to_remove = files.len() - max_files;
    let mut removed = 0;
    for (_, _, _, path) in files.into_iter().take(to_remove) {
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

// ---------------------------------------------------------------------------
// Report snapshot, rendering, and writing
// ---------------------------------------------------------------------------

/// Anonymizable snapshot of one connected player for diagnostic reporting.
#[derive(Debug, Clone)]
pub struct PlayerDiag {
    pub name: String,
    pub ip: String,
    pub protocol: i32,
    pub server: String,
}

/// Panic-safe snapshot of live proxy state. Fields that could not be locked without
/// blocking during a panic are `None`.
#[derive(Debug, Clone)]
pub struct ProxyDiagnostics {
    pub config_path: Option<PathBuf>,
    pub data_dir: PathBuf,
    pub cfg: Option<Arc<Config>>,
    pub players: Option<Vec<PlayerDiag>>,
    pub plugins: Option<Vec<(String, String)>>,
    pub limbo_active: Option<bool>,
}

/// Captured details of a panic for crash reports.
#[derive(Debug, Clone)]
pub struct PanicDetails {
    pub message: String,
    pub location: String,
    pub thread: String,
    pub backtrace: String,
}

/// Extracts [`PanicDetails`] from a `std::panic::PanicHookInfo`.
pub fn panic_details_from_hook_info(info: &std::panic::PanicHookInfo<'_>) -> PanicDetails {
    let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".to_string()
    };
    let location = info
        .location()
        .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
        .unwrap_or_else(|| "<unknown>".to_string());
    let thread = std::thread::current()
        .name()
        .unwrap_or("<unnamed>")
        .to_string();
    let backtrace = std::backtrace::Backtrace::force_capture().to_string();
    PanicDetails {
        message,
        location,
        thread,
        backtrace,
    }
}

/// Renders a complete crash or diagnostic report bundle as plain text.
pub fn render_report(
    report_id: &str,
    generated_utc_secs: u64,
    uptime: Duration,
    panic: Option<&PanicDetails>,
    diag: Option<&ProxyDiagnostics>,
    log_lines: Option<&[String]>,
) -> String {
    let mut out = String::with_capacity(4096);

    if panic.is_some() {
        out.push_str("=== Sweep Crash Report ===\n");
    } else {
        out.push_str("=== Sweep Diagnostic Report ===\n");
    }
    let _ = writeln!(out, "Report ID: {report_id}");
    let _ = writeln!(
        out,
        "Generated: {}",
        format_human_timestamp(generated_utc_secs)
    );
    match git_commit() {
        Some(commit) => {
            let _ = writeln!(out, "Sweep Version: {} ({commit})", sweep_version());
        }
        None => {
            let _ = writeln!(out, "Sweep Version: {}", sweep_version());
        }
    }
    if let Some(rustc) = rustc_version() {
        let _ = writeln!(out, "Rust Version: {rustc}");
    }
    let _ = writeln!(
        out,
        "OS / Arch: {} / {}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let _ = writeln!(out, "Uptime: {}", format_uptime(uptime));

    if let Some(p) = panic {
        out.push_str("\n--- Panic ---\n");
        let _ = writeln!(out, "Thread: {}", p.thread);
        let _ = writeln!(out, "Location: {}", p.location);
        let _ = writeln!(out, "Message: {}", scrub_log_line(&p.message));
        out.push_str("Backtrace:\n");
        out.push_str(&p.backtrace);
        if !p.backtrace.ends_with('\n') {
            out.push('\n');
        }
    }

    let include_names = diag
        .and_then(|d| d.cfg.as_deref())
        .is_some_and(|c| c.diagnostics.include_player_names);

    out.push_str("\n--- Players ---\n");
    match diag.and_then(|d| d.players.as_deref()) {
        Some(players) => {
            let _ = writeln!(out, "Online players: {}", players.len());
            let mut by_protocol: BTreeMap<i32, usize> = BTreeMap::new();
            let mut by_server: BTreeMap<&str, usize> = BTreeMap::new();
            for p in players {
                *by_protocol.entry(p.protocol).or_insert(0) += 1;
                let srv = if p.server.is_empty() {
                    "(connecting)"
                } else {
                    p.server.as_str()
                };
                *by_server.entry(srv).or_insert(0) += 1;
            }
            if by_protocol.is_empty() {
                out.push_str("Per-protocol counts: (none)\n");
            } else {
                out.push_str("Per-protocol counts:\n");
                for (proto, count) in by_protocol {
                    let _ = writeln!(out, "  {proto} ({}): {count}", versions::name(proto));
                }
            }
            if !by_server.is_empty() {
                out.push_str("Per-server counts:\n");
                for (srv, count) in by_server {
                    let _ = writeln!(out, "  {srv}: {count}");
                }
            }
            if !players.is_empty() {
                if include_names {
                    out.push_str("Sessions (include_player_names = true):\n");
                    for p in players {
                        let srv = if p.server.is_empty() {
                            "(connecting)"
                        } else {
                            p.server.as_str()
                        };
                        let _ = writeln!(
                            out,
                            "  - {} | {} | protocol {} | server {srv}",
                            p.name,
                            hash_ip(&p.ip),
                            p.protocol
                        );
                    }
                } else {
                    out.push_str("Sessions (anonymized):\n");
                    for p in players {
                        let srv = if p.server.is_empty() {
                            "(connecting)"
                        } else {
                            p.server.as_str()
                        };
                        let _ = writeln!(
                            out,
                            "  - {} | protocol {} | server {srv}",
                            hash_ip(&p.ip),
                            p.protocol
                        );
                    }
                }
            }
        }
        None => {
            out.push_str("(unavailable)\n");
        }
    }

    out.push_str("\n--- Features & Plugins ---\n");
    if let Some(d) = diag {
        if let Some(cfg) = d.cfg.as_deref() {
            let ac = if cfg.anticheat.enabled {
                format!("enabled (action={})", cfg.anticheat.action)
            } else {
                "disabled".to_string()
            };
            let _ = writeln!(out, "anticheat: {ac}");
            let _ = writeln!(
                out,
                "vanish: {}",
                if cfg.vanish.enabled {
                    "enabled"
                } else {
                    "disabled"
                }
            );
            let limbo_state = match (cfg.limbo.enabled, d.limbo_active) {
                (true, _) => "enabled",
                (false, Some(true)) => "active (requested by plugin)",
                (false, _) => "disabled",
            };
            let _ = writeln!(out, "limbo: {limbo_state}");
            let _ = writeln!(
                out,
                "floodgate: {}",
                if cfg.floodgate.enabled {
                    "enabled"
                } else {
                    "disabled"
                }
            );
            let _ = writeln!(
                out,
                "metrics: {}",
                if cfg.metrics.enabled {
                    "enabled"
                } else {
                    "disabled"
                }
            );
            let _ = writeln!(
                out,
                "seamless_switch: {}",
                if cfg.seamless_switch {
                    "enabled"
                } else {
                    "disabled"
                }
            );
            let _ = writeln!(
                out,
                "proxy_protocol: {}",
                if cfg.proxy_protocol {
                    "enabled"
                } else {
                    "disabled"
                }
            );
        } else {
            out.push_str("config features: (unavailable)\n");
        }
        match d.plugins.as_deref() {
            Some(plugins) => {
                let _ = writeln!(out, "plugins ({}):", plugins.len());
                if plugins.is_empty() {
                    out.push_str("  (none)\n");
                } else {
                    for (name, ver) in plugins {
                        if ver.is_empty() {
                            let _ = writeln!(out, "  - {name}");
                        } else {
                            let _ = writeln!(out, "  - {name} {ver}");
                        }
                    }
                }
            }
            None => {
                out.push_str("plugins: (unavailable)\n");
            }
        }
    } else {
        out.push_str("(unavailable)\n");
    }

    let _ = writeln!(
        out,
        "\n--- Recent Logs (last {LOG_BUFFER_CAPACITY} lines) ---"
    );
    match log_lines {
        Some(lines) if !lines.is_empty() => {
            for line in lines {
                let _ = writeln!(out, "{}", scrub_log_line(line));
            }
        }
        Some(_) => out.push_str("(no recent logs captured)\n"),
        None => out.push_str("(unavailable)\n"),
    }

    out.push_str("\n--- Sanitized Config ---\n");
    out.push_str(&render_sanitized_config(diag));
    if !out.ends_with('\n') {
        out.push('\n');
    }

    out
}

fn render_sanitized_config(diag: Option<&ProxyDiagnostics>) -> String {
    let Some(d) = diag else {
        return "(unavailable)\n".to_string();
    };
    if let Some(path) = d.config_path.as_deref()
        && let Ok(raw) = std::fs::read_to_string(path)
    {
        match sanitize_toml_str(&raw) {
            Ok(clean) => return clean,
            Err(_) => {
                if let Some(cfg) = d.cfg.as_deref() {
                    return format!(
                        "# config file could not be parsed as TOML; rendered from in-memory config\n{}",
                        config_to_sanitized_toml(cfg)
                    );
                }
                return "(config file could not be parsed as TOML)\n".to_string();
            }
        }
    }
    if let Some(cfg) = d.cfg.as_deref() {
        return config_to_sanitized_toml(cfg);
    }
    "(unavailable)\n".to_string()
}

/// Writes a rendered report file into `dir` and rotates old reports to keep at most `max_files`.
pub fn write_report_file(
    dir: &Path,
    prefix: &str,
    unix_secs: u64,
    report_id: &str,
    content: &str,
    max_files: usize,
) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("creating crash report directory {}", dir.display()))?;
    let ts = format_filename_timestamp(unix_secs);
    let filename = format!("{prefix}-{ts}-{report_id}.txt");
    let path = dir.join(filename);
    std::fs::write(&path, content).with_context(|| format!("writing report {}", path.display()))?;
    let _ = prune_old_reports(dir, max_files);
    Ok(path)
}

/// Writes an on-demand diagnostic report bundle (no panic section) for `proxy` and returns its path.
pub fn write_diagnostic_report(proxy: &Proxy) -> Result<PathBuf> {
    let diag = proxy.diagnostics_snapshot();
    let dir = match diag.cfg.as_deref() {
        Some(cfg) => resolve_crash_dir(&diag.data_dir, &cfg.diagnostics.crash_dir),
        None => diag.data_dir.join("crash-reports"),
    };
    let uptime = active_uptime();
    let logs = active_log_buffer().snapshot();
    let unix_secs = now_unix_secs();
    let report_id = short_report_id();
    let content = render_report(
        &report_id,
        unix_secs,
        uptime,
        None,
        Some(&diag),
        Some(&logs),
    );
    write_report_file(
        &dir,
        "report",
        unix_secs,
        &report_id,
        &content,
        MAX_REPORT_FILES,
    )
}

/// Handles `/sweep <args>` in-game command (caller checks `sweep.command.report`).
pub fn in_game_sweep_command(proxy: &Proxy, rest: &str) -> Vec<String> {
    let args: Vec<&str> = rest.split_whitespace().collect();
    if args.len() == 1 && args[0].eq_ignore_ascii_case("report") {
        match write_diagnostic_report(proxy) {
            Ok(path) => vec![format!("diagnostic report written to {}", path.display())],
            Err(e) => vec![format!("failed to write diagnostic report: {e:#}")],
        }
    } else {
        vec!["usage: /sweep report".into()]
    }
}

/// Tab completions for `/sweep <subcommand>`.
pub fn sweep_suggestions(args: &[&str]) -> Vec<String> {
    if args.len() == 1 {
        let prefix = args[0].to_ascii_lowercase();
        if "report".starts_with(&prefix) {
            return vec!["report".into()];
        }
    }
    Vec::new()
}

// ---------------------------------------------------------------------------
// Global panic hook wiring
// ---------------------------------------------------------------------------

struct CrashContext {
    proxy: RwLock<Option<Weak<Proxy>>>,
    fallback_dir: PathBuf,
    config_path: Option<PathBuf>,
    started_at: Instant,
    log_buffer: Arc<LogRingBuffer>,
    rate_limiter: Mutex<CrashRateLimiter>,
}

impl CrashContext {
    fn new(
        fallback_dir: PathBuf,
        config_path: Option<PathBuf>,
        log_buffer: Arc<LogRingBuffer>,
    ) -> Self {
        Self {
            proxy: RwLock::new(None),
            fallback_dir,
            config_path,
            started_at: Instant::now(),
            log_buffer,
            rate_limiter: Mutex::new(CrashRateLimiter::new(
                MAX_CRASHES_PER_HOUR,
                CRASH_RATE_WINDOW,
            )),
        }
    }

    fn set_proxy(&self, proxy: &Arc<Proxy>) {
        if let Ok(mut g) = self.proxy.write() {
            *g = Some(Arc::downgrade(proxy));
        }
    }

    fn snapshot_nonblocking(&self) -> (PathBuf, Option<ProxyDiagnostics>) {
        let proxy = self
            .proxy
            .try_read()
            .ok()
            .and_then(|g| g.as_ref().and_then(Weak::upgrade));
        if let Some(proxy) = proxy {
            let diag = proxy.diagnostics_snapshot();
            let dir = match diag.cfg.as_deref() {
                Some(cfg) => resolve_crash_dir(&diag.data_dir, &cfg.diagnostics.crash_dir),
                None => self.fallback_dir.clone(),
            };
            return (dir, Some(diag));
        }
        let diag = self.config_path.as_ref().map(|p| ProxyDiagnostics {
            config_path: Some(p.clone()),
            data_dir: self
                .fallback_dir
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf(),
            cfg: None,
            players: None,
            plugins: None,
            limbo_active: None,
        });
        (self.fallback_dir.clone(), diag)
    }

    fn handle_panic(&self, info: &std::panic::PanicHookInfo<'_>) {
        let now = Instant::now();
        let allowed = match self.rate_limiter.try_lock() {
            Ok(mut limiter) => limiter.try_acquire(now),
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner().try_acquire(now),
            Err(std::sync::TryLockError::WouldBlock) => false,
        };
        if !allowed {
            tracing::error!(
                "panic caught; crash report suppressed by rate limit ({MAX_CRASHES_PER_HOUR}/hour)"
            );
            return;
        }

        let details = panic_details_from_hook_info(info);
        let (dir, diag) = self.snapshot_nonblocking();
        let logs = self.log_buffer.snapshot_nonblocking();
        let unix_secs = now_unix_secs();
        let report_id = short_report_id();
        let content = render_report(
            &report_id,
            unix_secs,
            self.started_at.elapsed(),
            Some(&details),
            diag.as_ref(),
            logs.as_deref(),
        );
        match write_report_file(
            &dir,
            "crash",
            unix_secs,
            &report_id,
            &content,
            MAX_REPORT_FILES,
        ) {
            Ok(path) => {
                tracing::error!("panic caught; crash report written to {}", path.display());
            }
            Err(e) => {
                tracing::error!("panic caught; failed to write crash report: {e:#}");
            }
        }
    }
}

fn active_context_slot() -> &'static RwLock<Option<Arc<CrashContext>>> {
    static CTX: OnceLock<RwLock<Option<Arc<CrashContext>>>> = OnceLock::new();
    CTX.get_or_init(|| RwLock::new(None))
}

fn active_uptime() -> Duration {
    if let Ok(g) = active_context_slot().try_read()
        && let Some(ctx) = g.as_ref()
    {
        return ctx.started_at.elapsed();
    }
    process_start().elapsed()
}

fn active_log_buffer() -> Arc<LogRingBuffer> {
    if let Ok(g) = active_context_slot().try_read()
        && let Some(ctx) = g.as_ref()
    {
        return Arc::clone(&ctx.log_buffer);
    }
    global_log_buffer()
}

thread_local! {
    static IN_PANIC_HOOK: Cell<bool> = const { Cell::new(false) };
}

struct ReentrancyGuard;

impl Drop for ReentrancyGuard {
    fn drop(&mut self) {
        IN_PANIC_HOOK.with(|flag| flag.set(false));
    }
}

fn ensure_panic_hook_installed() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let reentered = IN_PANIC_HOOK.with(|flag| flag.replace(true));
            if !reentered {
                let _guard = ReentrancyGuard;
                let ctx = active_context_slot()
                    .try_read()
                    .ok()
                    .and_then(|g| g.as_ref().cloned());
                if let Some(ctx) = ctx {
                    ctx.handle_panic(info);
                }
            }
            prev(info);
        }));
    });
}

/// Installs the global panic hook at proxy startup with a fallback crash directory.
/// Call [`register_proxy`] once `Proxy` is constructed so crash reports include live state.
pub fn install_panic_hook(fallback_dir: PathBuf, config_path: Option<PathBuf>) {
    let _ = process_start();
    let ctx = Arc::new(CrashContext::new(
        fallback_dir,
        config_path,
        global_log_buffer(),
    ));
    if let Ok(mut g) = active_context_slot().write() {
        *g = Some(ctx);
    }
    ensure_panic_hook_installed();
}

/// Attaches the live [`Proxy`] instance to the installed panic hook context.
pub fn register_proxy(proxy: &Arc<Proxy>) {
    if let Ok(g) = active_context_slot().read()
        && let Some(ctx) = g.as_ref()
    {
        ctx.set_proxy(proxy);
    }
}

/// RAII test helper that installs a scoped panic-hook context pointing at a test [`Proxy`]
/// and restores the previous context on drop.
#[cfg(test)]
pub(crate) struct ScopedPanicHook {
    prev: Option<Arc<CrashContext>>,
}

#[cfg(test)]
impl ScopedPanicHook {
    pub(crate) fn install(
        proxy: &Arc<Proxy>,
        fallback_dir: PathBuf,
        log_buffer: Arc<LogRingBuffer>,
    ) -> Self {
        let ctx = Arc::new(CrashContext::new(fallback_dir, None, log_buffer));
        ctx.set_proxy(proxy);
        ensure_panic_hook_installed();
        let prev = active_context_slot().write().unwrap().replace(ctx);
        Self { prev }
    }
}

#[cfg(test)]
impl Drop for ScopedPanicHook {
    fn drop(&mut self) {
        if let Ok(mut g) = active_context_slot().write() {
            *g = self.prev.take();
        }
    }
}
