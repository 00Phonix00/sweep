//! Staff tooling for the integrated anti-cheat:
//! - Per-player shared snapshot (`AcSnapshot`) for non-blocking `/ac` commands and plugin ops
//! - Alert rate-limiting, aggregation (`xN`), configurable formatting, hover/click components
//! - Punishment command placeholder expansion
//! - Bounded-channel background JSON-lines file logger (`logs/anticheat.log`)
//! - `/ac` (alias `/anticheat`) command handler and tab completion

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::anticheat::{AntiCheatConfig, KNOWN_CHECKS, is_known_check};
use crate::component::Text;
use crate::messages;
use crate::protocol::Reader;
use crate::session::Proxy;
use crate::versions;

/// Maximum recent flags stored per player for `/ac info`.
pub const MAX_RECENT_FLAGS: usize = 5;

/// Default capacity of the bounded anti-cheat JSONL log channel.
pub const AC_LOG_CHANNEL_CAPACITY: usize = 1024;

const MAX_ALERT_BUCKETS: usize = 64;
const MAX_TOP_PLAYERS: usize = 20;

/// One recent flag recorded for `/ac info`.
#[derive(Debug, Clone)]
pub struct RecentFlag {
    pub check: &'static str,
    pub vl: u32,
    pub detail: String,
    pub at: Instant,
}

/// Lightweight per-player anti-cheat summary published by the session and stored
/// behind `Arc<Mutex<AcSnapshot>>` in `PlayerEntry`.
///
/// The session updates this snapshot whenever flags, VL decays, resets, exemptions, or
/// client brand changes occur (holding only a brief synchronous lock, never across `.await`).
/// Read-only staff commands (`/ac info`, `/ac top`) and plugin ops (`anticheat_info`) read
/// directly from this snapshot without blocking on the session task. Mutations (`reset`,
/// `exempt`) update this snapshot immediately for read consistency and send a `Control`
/// message so the session's `AntiCheatState` applies the authoritative change.
#[derive(Debug, Clone, Default)]
pub struct AcSnapshot {
    pub total_vl: u32,
    pub check_vls: BTreeMap<&'static str, u32>,
    /// Last decay timestamp per check so read-only queries can project decay even while idle.
    pub check_decay_at: BTreeMap<&'static str, Instant>,
    pub recent_flags: VecDeque<RecentFlag>,
    pub exempt_all_until: Option<Instant>,
    pub exempt_checks: BTreeMap<String, Instant>,
    pub brand: Option<String>,
}

impl AcSnapshot {
    /// Syncs per-check VLs, decay timestamps, and total VL from `AntiCheatState`.
    pub fn sync_vls(&mut self, entries: BTreeMap<&'static str, (u32, Instant)>) {
        self.check_vls.clear();
        self.check_decay_at.clear();
        let mut total = 0u32;
        for (k, (vl, ts)) in entries {
            if vl > 0 {
                total = total.saturating_add(vl);
                self.check_vls.insert(k, vl);
                self.check_decay_at.insert(k, ts);
            }
        }
        self.total_vl = total;
    }

    /// Returns a copy of this snapshot with time-based VL decay projected forward to `now`.
    pub fn decayed_at(&self, vl_decay_secs: u64, now: Instant) -> Self {
        let mut out = self.clone();
        if vl_decay_secs == 0 || out.check_vls.is_empty() {
            return out;
        }
        let mut total = 0u32;
        out.check_vls.retain(|&check, vl| {
            if let Some(&last_decay) = self.check_decay_at.get(check) {
                let elapsed = now.saturating_duration_since(last_decay).as_secs();
                let steps = (elapsed / vl_decay_secs).min(u64::from(u32::MAX)) as u32;
                *vl = vl.saturating_sub(steps);
            }
            if *vl > 0 {
                total = total.saturating_add(*vl);
                true
            } else {
                false
            }
        });
        out.total_vl = total;
        out
    }

    /// Appends a recent flag entry, keeping at most [`MAX_RECENT_FLAGS`] entries.
    pub fn push_flag(&mut self, check: &'static str, vl: u32, detail: String, at: Instant) {
        if self.recent_flags.len() >= MAX_RECENT_FLAGS {
            self.recent_flags.pop_front();
        }
        self.recent_flags.push_back(RecentFlag {
            check,
            vl,
            detail,
            at,
        });
    }

    /// Clears VLs for a single check or all checks.
    pub fn reset(&mut self, check: Option<&str>) {
        match check {
            Some(name) => {
                self.check_vls.remove(name);
                self.check_decay_at.remove(name);
                self.total_vl = self
                    .check_vls
                    .values()
                    .fold(0u32, |acc, &v| acc.saturating_add(v));
            }
            None => {
                self.check_vls.clear();
                self.check_decay_at.clear();
                self.total_vl = 0;
                self.recent_flags.clear();
            }
        }
    }

    /// Sets or clears a temporary exemption in the snapshot.
    pub fn set_exempt(&mut self, check: Option<&str>, until: Option<Instant>) {
        match check {
            None => {
                self.exempt_all_until = until;
                if until.is_none() {
                    self.exempt_checks.clear();
                }
            }
            Some(name) => match until {
                Some(deadline) => {
                    if self.exempt_checks.contains_key(name) || self.exempt_checks.len() < 64 {
                        self.exempt_checks.insert(name.to_string(), deadline);
                    }
                }
                None => {
                    self.exempt_checks.remove(name);
                }
            },
        }
    }

    /// Returns `true` if any temporary exemption is active at `now`.
    pub fn has_temp_exemption(&self, now: Instant) -> bool {
        self.exempt_all_until.is_some_and(|t| now < t)
            || self.exempt_checks.values().any(|&t| now < t)
    }
}

/// Information collected about an online player for `/ac info` and `/ac top`.
#[derive(Debug, Clone)]
pub struct PlayerAcSummary {
    pub uuid: Uuid,
    pub name: String,
    pub server: String,
    pub protocol: i32,
    pub ping_ms: Option<u32>,
    pub bedrock: bool,
    pub bypass_perm: bool,
    pub snapshot: AcSnapshot,
}

#[derive(Debug, Clone)]
struct AlertBucket {
    last_sent: Instant,
    suppressed: u32,
}

/// Per-session alert rate-limiter and repeat aggregator.
///
/// Allows at most one alert per check per cooldown window. Repeats suppressed during
/// the cooldown are counted and emitted as `count` (`xN`) on the next allowed alert.
#[derive(Debug, Default)]
pub struct AlertLimiter {
    buckets: HashMap<&'static str, AlertBucket>,
}

impl AlertLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a flag for `check` at `now`.
    ///
    /// Returns `Some(count)` when an alert should be sent (`count == 1` for a normal
    /// alert, `count > 1` when repeats were aggregated since the previous alert), or
    /// `None` when suppressed by the cooldown.
    pub fn record(&mut self, check: &'static str, cooldown: Duration, now: Instant) -> Option<u32> {
        if cooldown.is_zero() {
            return Some(1);
        }
        if let Some(bucket) = self.buckets.get_mut(check) {
            if now.saturating_duration_since(bucket.last_sent) < cooldown {
                bucket.suppressed = bucket.suppressed.saturating_add(1);
                return None;
            }
            let count = bucket.suppressed.saturating_add(1);
            bucket.last_sent = now;
            bucket.suppressed = 0;
            return Some(count);
        }
        if self.buckets.len() < MAX_ALERT_BUCKETS {
            self.buckets.insert(
                check,
                AlertBucket {
                    last_sent: now,
                    suppressed: 0,
                },
            );
        }
        Some(1)
    }
}

/// Context used to render a staff alert component.
pub struct AlertContext<'a> {
    pub player: &'a str,
    pub check: &'a str,
    pub vl: u32,
    pub detail: &'a str,
    pub server: &'a str,
    pub ping_ms: Option<u32>,
    pub protocol: i32,
    pub brand: Option<&'a str>,
    pub bedrock: bool,
    pub count: u32,
}

/// Expands placeholders in `alert_format`.
pub fn format_alert_line(template: &str, ctx: &AlertContext<'_>) -> String {
    let ping_str = ctx
        .ping_ms
        .map_or_else(|| "?".to_string(), |ms| ms.to_string());
    let mut out = template
        .replace("<player>", ctx.player)
        .replace("<check>", ctx.check)
        .replace("<vl>", &ctx.vl.to_string())
        .replace("<detail>", ctx.detail)
        .replace("<server>", ctx.server)
        .replace("<ping>", &ping_str);
    if ctx.count > 1 {
        let tag = format!(" x{}", ctx.count);
        out = out.replace(" <count>", &tag).replace("<count>", &tag);
    } else {
        out = out.replace(" <count>", "").replace("<count>", "");
    }
    out
}

/// Builds a hoverable and clickable staff alert [`Text`] component.
///
/// Hovering shows detail, ping, client brand/version (if known), and server.
/// Clicking runs `/server <server>` when `ctx.server` is non-empty.
pub fn build_alert_text(template: &str, ctx: &AlertContext<'_>) -> Text {
    let line = format_alert_line(template, ctx);
    let version = versions::name(ctx.protocol);
    let client_desc = match (ctx.brand, ctx.bedrock) {
        (Some(b), true) => format!("{b} ({version}, Bedrock)"),
        (Some(b), false) => format!("{b} ({version})"),
        (None, true) => format!("{version} (Bedrock)"),
        (None, false) => version.to_string(),
    };
    let ping_desc = ctx
        .ping_ms
        .map_or_else(|| "unknown".to_string(), |ms| format!("{ms}ms"));
    let server_desc = if ctx.server.is_empty() {
        "(none)"
    } else {
        ctx.server
    };

    let mut hover = format!(
        "&7Detail: &f{}\n&7Server: &b{}\n&7Ping: &f{}\n&7Client: &f{}",
        ctx.detail, server_desc, ping_desc, client_desc
    );
    if ctx.count > 1 {
        hover.push_str(&format!("\n&7Repeats: &ex{}", ctx.count));
    }
    if !ctx.server.is_empty() {
        hover.push_str(&format!("\n&8Click to run /server {}", ctx.server));
    }

    let mut obj = serde_json::Map::new();
    obj.insert("text".into(), serde_json::Value::String(String::new()));
    obj.insert("hover".into(), serde_json::Value::String(hover));
    if !ctx.server.is_empty() {
        obj.insert(
            "click".into(),
            serde_json::json!({
                "action": "run_command",
                "value": format!("/server {}", ctx.server),
            }),
        );
    }
    obj.insert(
        "extra".into(),
        serde_json::Value::Array(vec![serde_json::Value::String(line.clone())]),
    );
    Text::from_component_json(&serde_json::Value::Object(obj))
        .unwrap_or_else(|_| messages::legacy(&line))
}

fn sanitize_cmd_token(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() && !c.is_whitespace())
        .collect()
}

/// Expands placeholders in a `punish_commands` entry in a single pass and strips any leading `/`.
///
/// Only `<player>`, `<uuid>`, `<check>`, `<vl>`, and `<server>` are substituted (never `<detail>`),
/// and substituted values are stripped of whitespace/control characters so they cannot inject
/// extra arguments, commands, or nested placeholders.
pub fn format_punish_command(
    template: &str,
    player: &str,
    uuid: Uuid,
    check: &str,
    vl: u32,
    server: &str,
) -> String {
    let player_clean = sanitize_cmd_token(player);
    let uuid_str = uuid.to_string();
    let check_clean = sanitize_cmd_token(check);
    let vl_str = vl.to_string();
    let server_clean = sanitize_cmd_token(server);

    let mut out = String::with_capacity(template.len() + 32);
    let mut rest = template;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("<player>") {
            out.push_str(&player_clean);
            rest = after;
        } else if let Some(after) = rest.strip_prefix("<uuid>") {
            out.push_str(&uuid_str);
            rest = after;
        } else if let Some(after) = rest.strip_prefix("<check>") {
            out.push_str(&check_clean);
            rest = after;
        } else if let Some(after) = rest.strip_prefix("<vl>") {
            out.push_str(&vl_str);
            rest = after;
        } else if let Some(after) = rest.strip_prefix("<server>") {
            out.push_str(&server_clean);
            rest = after;
        } else if let Some(ch) = rest.chars().next() {
            if !matches!(ch, '\n' | '\r' | '\0') {
                out.push(ch);
            }
            rest = &rest[ch.len_utf8()..];
        }
    }
    let trimmed = out.trim();
    trimmed.strip_prefix('/').unwrap_or(trimmed).to_string()
}

const MAX_CLIENT_BRAND_CHARS: usize = 64;

/// Extracts and sanitizes the client brand string from a raw `minecraft:brand` plugin message payload.
pub fn parse_client_brand(data: &[u8]) -> Option<String> {
    let mut r = Reader::new(data);
    let _channel = r.string(256).ok()?;
    let brand = r.string(256).ok()?;
    let stripped = messages::strip_legacy(&brand);
    let cleaned: String = stripped
        .chars()
        .filter(|&c| !c.is_control() && c != '§' && c != '&')
        .take(MAX_CLIENT_BRAND_CHARS)
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// One JSON-lines record written to `anticheat.log_file`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AcLogEntry {
    pub time: String,
    pub uuid: String,
    pub name: String,
    pub server: String,
    pub check: &'static str,
    pub vl: u32,
    pub detail: String,
    pub ping: Option<u32>,
}

impl AcLogEntry {
    pub fn now(
        uuid: Uuid,
        name: String,
        server: String,
        check: &'static str,
        vl: u32,
        detail: String,
        ping: Option<u32>,
    ) -> Self {
        Self {
            time: format_rfc3339_utc(SystemTime::now()),
            uuid: uuid.to_string(),
            name,
            server,
            check,
            vl,
            detail,
            ping,
        }
    }
}

/// Non-blocking bounded-channel handle to the background anti-cheat JSONL log writer.
pub struct AcLogger {
    tx: mpsc::Sender<(PathBuf, AcLogEntry)>,
    dropped: AtomicU64,
}

impl AcLogger {
    /// Creates a new logger handle and its receiving half for [`spawn_log_writer`].
    pub fn new(capacity: usize) -> (Self, mpsc::Receiver<(PathBuf, AcLogEntry)>) {
        let (tx, rx) = mpsc::channel(capacity.max(1));
        (
            Self {
                tx,
                dropped: AtomicU64::new(0),
            },
            rx,
        )
    }

    /// Enqueues a log record without blocking. Returns `false` and increments the drop
    /// counter if the bounded channel is full or closed.
    pub fn try_log(&self, path: PathBuf, entry: AcLogEntry) -> bool {
        match self.tx.try_send((path, entry)) {
            Ok(()) => true,
            Err(_) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    /// Number of log entries dropped because the channel was full or unavailable.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// Runs the background JSON-lines file writer until all senders are dropped.
pub async fn run_log_writer(mut rx: mpsc::Receiver<(PathBuf, AcLogEntry)>) {
    let mut open_path: Option<PathBuf> = None;
    let mut file: Option<tokio::fs::File> = None;

    while let Some((path, entry)) = rx.recv().await {
        let Ok(mut line) = serde_json::to_string(&entry) else {
            continue;
        };
        line.push('\n');

        let need_open = file.is_none() || open_path.as_ref() != Some(&path);
        if need_open {
            file = None;
            open_path = None;
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
                && let Err(e) = tokio::fs::create_dir_all(parent).await
            {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "failed to create anticheat log directory"
                );
                continue;
            }
            match tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .await
            {
                Ok(f) => {
                    open_path = Some(path.clone());
                    file = Some(f);
                }
                Err(e) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %e,
                        "failed to open anticheat log file"
                    );
                    continue;
                }
            }
        }

        if let Some(f) = file.as_mut() {
            if let Err(e) = f.write_all(line.as_bytes()).await {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "failed to write anticheat log line"
                );
                file = None;
                open_path = None;
            } else {
                let _ = f.flush().await;
            }
        }
    }
}

/// Formats `time` as an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SS.mmmZ`) using std only.
pub fn format_rfc3339_utc(time: SystemTime) -> String {
    let dur = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let days = (total_secs / 86_400) as i64;
    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01 -> (Y, M, D)).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

// ---------------------------------------------------------------- /ac command

/// Runs `/ac <args...>` (args without the leading `ac` / `anticheat`) for console (`caller = None`)
/// or an in-game player (`caller = Some(uuid)`).
pub fn ac_command(proxy: &Proxy, args: &[&str], caller: Option<Uuid>) -> Vec<String> {
    if args.is_empty() || args[0].eq_ignore_ascii_case("help") {
        return ac_usage_lines();
    }
    match args[0].to_ascii_lowercase().as_str() {
        "alerts" => cmd_alerts(proxy, &args[1..], caller),
        "info" => cmd_info(proxy, &args[1..]),
        "reset" => cmd_reset(proxy, &args[1..]),
        "exempt" => cmd_exempt(proxy, &args[1..]),
        "top" => cmd_top(proxy, &args[1..]),
        "checks" => cmd_checks(&proxy.cfg().anticheat, &args[1..]),
        other => vec![format!(
            "Error: unknown subcommand '{other}'. Run 'ac help' for usage."
        )],
    }
}

/// Tab completion for `/ac` and `/anticheat`.
pub fn ac_suggestions(proxy: &Proxy, args: &[&str]) -> Vec<String> {
    let (prefix, prev) = match args.split_last() {
        Some((&last, rest)) => (last, rest),
        None => ("", &[][..]),
    };

    if prev.is_empty() {
        return filter_prefix(
            ["alerts", "checks", "exempt", "help", "info", "reset", "top"],
            prefix,
        );
    }

    match prev[0].to_ascii_lowercase().as_str() {
        "info" if prev.len() == 1 => {
            let names: Vec<String> = proxy.player_list().into_iter().map(|(n, _)| n).collect();
            filter_prefix(names, prefix)
        }
        "reset" => match prev.len() {
            1 => {
                let names: Vec<String> = proxy.player_list().into_iter().map(|(n, _)| n).collect();
                filter_prefix(names, prefix)
            }
            2 => filter_prefix(KNOWN_CHECKS.iter().copied(), prefix),
            _ => Vec::new(),
        },
        "exempt" => match prev.len() {
            1 => {
                let names: Vec<String> = proxy.player_list().into_iter().map(|(n, _)| n).collect();
                filter_prefix(names, prefix)
            }
            2 => filter_prefix(["30", "60", "300", "off"], prefix),
            3 => filter_prefix(KNOWN_CHECKS.iter().copied(), prefix),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn filter_prefix<I, S>(candidates: I, prefix: &str) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let p = prefix.to_ascii_lowercase();
    let mut out: Vec<String> = candidates
        .into_iter()
        .map(|s| s.as_ref().to_string())
        .filter(|s| s.to_ascii_lowercase().starts_with(&p))
        .collect();
    out.sort();
    out.dedup();
    out
}

fn ac_usage_lines() -> Vec<String> {
    vec![
        "Usage:".into(),
        "  ac alerts                              toggle in-game anti-cheat alerts".into(),
        "  ac info <player>                       show player VLs, recent flags, and status".into(),
        "  ac reset <player> [check]              reset player VLs (all or one check)".into(),
        "  ac exempt <player> <seconds|off> [check]  temporarily exempt a player".into(),
        "  ac top                                 list online players sorted by total VL".into(),
        "  ac checks                              show enabled checks and overrides".into(),
    ]
}

fn cmd_alerts(proxy: &Proxy, rest: &[&str], caller: Option<Uuid>) -> Vec<String> {
    if !rest.is_empty() {
        return vec!["Error: usage: ac alerts".into()];
    }
    let Some(uuid) = caller else {
        return vec!["Error: 'ac alerts' can only be used in-game.".into()];
    };
    match proxy.toggle_ac_alerts(uuid) {
        Some(true) => vec!["Anti-cheat alerts enabled.".into()],
        Some(false) => vec!["Anti-cheat alerts disabled.".into()],
        None => vec!["Error: session not found.".into()],
    }
}

fn cmd_info(proxy: &Proxy, rest: &[&str]) -> Vec<String> {
    if rest.len() != 1 {
        return vec!["Error: usage: ac info <player>".into()];
    }
    let Some(summary) = proxy.ac_player_summary(rest[0]) else {
        return vec![format!("Error: player '{}' is not online.", rest[0])];
    };
    format_info_lines(&summary, Instant::now())
}

/// Formats `/ac info <player>` output lines (pure helper for deterministic unit tests).
pub fn format_info_lines(s: &PlayerAcSummary, now: Instant) -> Vec<String> {
    let server = if s.server.is_empty() {
        "(connecting)"
    } else {
        &s.server
    };
    let ping = s
        .ping_ms
        .map_or_else(|| "unknown".to_string(), |ms| format!("{ms}ms"));
    let version = versions::name(s.protocol);
    let brand_part = s
        .snapshot
        .brand
        .as_deref()
        .map_or_else(String::new, |b| format!(", brand: {b}"));
    let bedrock = if s.bedrock { "yes" } else { "no" };

    let mut exempt_parts = Vec::new();
    if s.bypass_perm {
        exempt_parts.push("bypass permission".to_string());
    }
    if let Some(until) = s.snapshot.exempt_all_until
        && until > now
    {
        let rem = until.saturating_duration_since(now).as_secs().max(1);
        exempt_parts.push(format!("all ({rem}s left)"));
    }
    for (chk, &until) in &s.snapshot.exempt_checks {
        if until > now {
            let rem = until.saturating_duration_since(now).as_secs().max(1);
            exempt_parts.push(format!("{chk} ({rem}s left)"));
        }
    }
    let exempt_str = if exempt_parts.is_empty() {
        "no".to_string()
    } else {
        exempt_parts.join(", ")
    };

    let checks_str = if s.snapshot.check_vls.is_empty() {
        "none".to_string()
    } else {
        s.snapshot
            .check_vls
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(", ")
    };

    let mut lines = vec![
        format!("Anti-cheat info for {} ({server}):", s.name),
        format!(
            "  Client: {version} (protocol {}){brand_part}, ping: {ping}, bedrock: {bedrock}",
            s.protocol
        ),
        format!("  Exempt: {exempt_str}"),
        format!(
            "  Total VL: {}  Per-check: {checks_str}",
            s.snapshot.total_vl
        ),
    ];

    if s.snapshot.recent_flags.is_empty() {
        lines.push("  Last flags: none".into());
    } else {
        lines.push(format!("  Last {} flag(s):", s.snapshot.recent_flags.len()));
        for flag in s.snapshot.recent_flags.iter().rev() {
            let age = format_age(now.saturating_duration_since(flag.at));
            lines.push(format!(
                "    - {} VL {} ({age} ago): {}",
                flag.check, flag.vl, flag.detail
            ));
        }
    }
    lines
}

fn format_age(d: Duration) -> String {
    let secs = d.as_secs();
    if secs == 0 {
        format!("{}ms", d.as_millis())
    } else if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m{}s", secs / 60, secs % 60)
    } else {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    }
}

fn cmd_reset(proxy: &Proxy, rest: &[&str]) -> Vec<String> {
    if rest.is_empty() || rest.len() > 2 {
        return vec!["Error: usage: ac reset <player> [check]".into()];
    }
    let player = rest[0];
    let check = rest.get(1).copied();
    if let Some(chk) = check
        && !is_known_check(chk)
    {
        return vec![format!("Error: unknown check '{chk}'.")];
    }
    match proxy.ac_reset(player, check) {
        Some(name) => match check {
            Some(chk) => vec![format!("Reset anti-cheat VL for {name} ({chk}).")],
            None => vec![format!("Reset all anti-cheat VLs for {name}.")],
        },
        None => vec![format!("Error: player '{player}' is not online.")],
    }
}

fn cmd_exempt(proxy: &Proxy, rest: &[&str]) -> Vec<String> {
    if rest.len() < 2 || rest.len() > 3 {
        return vec!["Error: usage: ac exempt <player> <seconds|off> [check]".into()];
    }
    let player = rest[0];
    let duration_arg = rest[1];
    let check = rest.get(2).copied();
    if let Some(chk) = check
        && !is_known_check(chk)
    {
        return vec![format!("Error: unknown check '{chk}'.")];
    }

    let duration = if duration_arg.eq_ignore_ascii_case("off") {
        None
    } else if let Ok(secs) = duration_arg.parse::<u64>() {
        if secs == 0 {
            return vec!["Error: seconds must be greater than 0, or 'off'.".into()];
        }
        Some(Duration::from_secs(secs))
    } else {
        return vec![format!(
            "Error: invalid duration '{duration_arg}' (expected positive seconds or 'off')."
        )];
    };

    match proxy.ac_exempt(player, duration, check) {
        Some(name) => match (duration, check) {
            (Some(d), Some(chk)) => {
                vec![format!("Exempted {name} from {chk} for {}s.", d.as_secs())]
            }
            (Some(d), None) => {
                vec![format!(
                    "Exempted {name} from all checks for {}s.",
                    d.as_secs()
                )]
            }
            (None, Some(chk)) => vec![format!("Removed {chk} exemption for {name}.")],
            (None, None) => vec![format!("Removed all temporary exemptions for {name}.")],
        },
        None => vec![format!("Error: player '{player}' is not online.")],
    }
}

fn cmd_top(proxy: &Proxy, rest: &[&str]) -> Vec<String> {
    if !rest.is_empty() {
        return vec!["Error: usage: ac top".into()];
    }
    let summaries = proxy.ac_all_summaries();
    format_top_lines(summaries)
}

/// Formats `/ac top` output lines (pure helper for unit tests).
pub fn format_top_lines(mut summaries: Vec<PlayerAcSummary>) -> Vec<String> {
    summaries.retain(|s| s.snapshot.total_vl > 0);
    if summaries.is_empty() {
        return vec!["No online players have anti-cheat violations.".into()];
    }
    summaries.sort_by(|a, b| {
        b.snapshot
            .total_vl
            .cmp(&a.snapshot.total_vl)
            .then_with(|| a.name.cmp(&b.name))
    });
    summaries.truncate(MAX_TOP_PLAYERS);
    let mut lines = Vec::with_capacity(summaries.len() + 1);
    lines.push(format!(
        "Top {} player(s) by anti-cheat VL:",
        summaries.len()
    ));
    for (idx, s) in summaries.iter().enumerate() {
        let server = if s.server.is_empty() { "-" } else { &s.server };
        let breakdown: Vec<String> = s
            .snapshot
            .check_vls
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        lines.push(format!(
            "  {}. {} ({server}) - VL {} [{}]",
            idx + 1,
            s.name,
            s.snapshot.total_vl,
            breakdown.join(", ")
        ));
    }
    lines
}

/// Formats `/ac checks` output lines.
pub fn cmd_checks(cfg: &AntiCheatConfig, rest: &[&str]) -> Vec<String> {
    if !rest.is_empty() {
        return vec!["Error: usage: ac checks".into()];
    }
    let mut lines = Vec::with_capacity(KNOWN_CHECKS.len() + 3);
    let punish_mode = if cfg.punish_commands.is_empty() {
        format!("action={}", cfg.action)
    } else {
        format!("punish_commands={}", cfg.punish_commands.len())
    };
    lines.push(format!(
        "Anti-cheat: {} ({punish_mode}, setback={}, vl_kick={}, decay={}s, punish_cooldown={}s, alert_cooldown={}ms)",
        if cfg.enabled { "enabled" } else { "disabled" },
        cfg.setback,
        cfg.vl_kick,
        cfg.vl_decay_secs,
        cfg.punish_cooldown_secs,
        cfg.alert_cooldown_ms
    ));
    for &check in KNOWN_CHECKS {
        let state = match cfg.check_enabled(check) {
            Some(true) => "on ",
            Some(false) => "off",
            None => "n/a",
        };
        let vl_alert = cfg.check_vl_alert(check);
        let vl_setback = cfg.check_vl_setback(check);
        let punish_vl = cfg.check_punish_vl(check);
        let weight = cfg.check_weight(check);
        let override_mark = if cfg.checks.contains_key(check) {
            " *"
        } else {
            ""
        };
        let punish_str = if punish_vl == u32::MAX {
            "punish=alert-only".to_string()
        } else {
            format!("punish>={punish_vl}")
        };
        lines.push(format!(
            "  {check:<18} [{state}] alert>={vl_alert} setback>={vl_setback} {punish_str} weight={weight:.2}{override_mark}"
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anticheat::{AntiCheatState, CheckOverride, MovePacket, ViolationAction};

    fn base_cfg() -> AntiCheatConfig {
        AntiCheatConfig {
            enabled: true,
            action: "kick".into(),
            vl_kick: 10,
            vl_decay_secs: 10,
            punish_cooldown_secs: 30,
            ..Default::default()
        }
    }

    fn bad_pitch() -> MovePacket {
        MovePacket {
            pos: None,
            rot: Some((0.0, 95.0)),
            on_ground: true,
        }
    }

    fn pos_move(x: f64, y: f64, z: f64, on_ground: bool) -> MovePacket {
        MovePacket {
            pos: Some((x, y, z)),
            rot: None,
            on_ground,
        }
    }

    #[test]
    fn per_check_vl_and_independent_decay() {
        let cfg = base_cfg();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let t0 = base + Duration::from_secs(5);

        let unk = crate::anticheat::MoveEnv::unknown();

        // Trigger bad_packets (+5) at t0.
        let v1 = ac.check_move(&cfg, bad_pitch(), &unk, t0).unwrap();
        assert_eq!(v1.check, "bad_packets");
        assert_eq!(v1.vl, 5);
        assert_eq!(ac.check_vl("bad_packets"), 5);
        assert_eq!(ac.vl(), 5);

        // Trigger speed (+2) at t0 + 5s (before bad_packets decays).
        let t1 = t0 + Duration::from_secs(5);
        assert!(
            ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &unk, t1)
                .is_none()
        );
        let v2 = ac
            .check_move(
                &cfg,
                pos_move(2.5, 64.0, 0.0, true),
                &unk,
                t1 + Duration::from_millis(50),
            )
            .unwrap();
        assert_eq!(v2.check, "speed");
        assert_eq!(v2.vl, 2); // Per-check VL, NOT 5 + 2 = 7!
        assert_eq!(ac.check_vl("bad_packets"), 5);
        assert_eq!(ac.check_vl("speed"), 2);
        assert_eq!(ac.vl(), 7);

        // At t0 + 12s: bad_packets has decayed 1 (5 -> 4), speed has only elapsed 7s (still 2).
        let t2 = t0 + Duration::from_secs(12);
        assert!(
            ac.check_move(
                &cfg,
                MovePacket {
                    pos: None,
                    rot: Some((0.0, 0.0)),
                    on_ground: true,
                },
                &unk,
                t2,
            )
            .is_none()
        );
        assert_eq!(ac.check_vl("bad_packets"), 4);
        assert_eq!(ac.check_vl("speed"), 2);
        assert_eq!(ac.vl(), 6);
    }

    #[test]
    fn overrides_weight_vl_alert_vl_setback_punish_vl_and_validation() {
        let mut cfg = base_cfg();
        cfg.checks.insert(
            "speed".into(),
            CheckOverride {
                vl_alert: Some(5),
                vl_setback: Some(5),
                punish_vl: Some(8),
                weight: Some(2.0),
            },
        );
        assert!(cfg.validate().is_ok());

        let unk = crate::anticheat::MoveEnv::unknown();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let mut t = base + Duration::from_secs(5);
        assert!(
            ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &unk, t)
                .is_none()
        );

        // 1st speed flag: base add_vl=2 * weight=2.0 -> 4 (< vl_alert=5, < vl_setback=5, < punish_vl=8).
        t += Duration::from_millis(50);
        let v1 = ac
            .check_move(&cfg, pos_move(2.5, 64.0, 0.0, true), &unk, t)
            .unwrap();
        assert_eq!(v1.vl, 4);
        assert!(!v1.should_alert);
        assert!(v1.setback.is_none());
        assert_eq!(v1.action, ViolationAction::None);

        // 2nd speed flag: 4 + 4 = 8 (>= vl_alert=5, >= punish_vl=8 -> Kick).
        t += Duration::from_millis(50);
        let v2 = ac
            .check_move(&cfg, pos_move(5.0, 64.0, 0.0, true), &unk, t)
            .unwrap();
        assert_eq!(v2.vl, 8);
        assert!(v2.should_alert);
        assert_eq!(v2.action, ViolationAction::Kick);
        assert!(v2.should_kick);

        // Unknown check override fails validation.
        let mut bad_cfg = base_cfg();
        bad_cfg
            .checks
            .insert("nonexistent_check".into(), CheckOverride::default());
        assert!(bad_cfg.validate().is_err());

        // Zero punish_vl or negative/NaN weight fails validation.
        let mut bad_cfg = base_cfg();
        bad_cfg.checks.insert(
            "fly".into(),
            CheckOverride {
                punish_vl: Some(0),
                ..Default::default()
            },
        );
        assert!(bad_cfg.validate().is_err());

        let mut bad_cfg = base_cfg();
        bad_cfg.checks.insert(
            "fly".into(),
            CheckOverride {
                weight: Some(-1.0),
                ..Default::default()
            },
        );
        assert!(bad_cfg.validate().is_err());
    }

    #[test]
    fn punishment_once_per_crossing_resets_after_decay_and_respects_cooldown() {
        let mut cfg = base_cfg();
        cfg.vl_kick = 10;
        cfg.vl_decay_secs = 10;
        cfg.punish_cooldown_secs = 30;
        cfg.punish_commands = vec!["kick <player> <check>".into()];

        let unk = crate::anticheat::MoveEnv::unknown();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let mut t = base + Duration::from_secs(5);

        // Flag 1: VL=5 (<10) -> None
        let v1 = ac.check_move(&cfg, bad_pitch(), &unk, t).unwrap();
        assert_eq!(v1.action, ViolationAction::None);

        // Flag 2: VL=10 (>=10) -> Commands!
        t += Duration::from_millis(50);
        let v2 = ac.check_move(&cfg, bad_pitch(), &unk, t).unwrap();
        assert_eq!(v2.action, ViolationAction::Commands);
        assert!(!v2.should_kick); // punish_commands handles it

        // Flag 3: VL=15 (still above 10, already punished this crossing) -> None!
        t += Duration::from_millis(50);
        let v3 = ac.check_move(&cfg, bad_pitch(), &unk, t).unwrap();
        assert_eq!(v3.action, ViolationAction::None);

        // Wait 60s so VL decays 15 -> 9 (< 10, resets crossing!) AND > 30s cooldown elapsed.
        t += Duration::from_secs(60);
        let v4 = ac.check_move(&cfg, bad_pitch(), &unk, t).unwrap();
        assert_eq!(v4.vl, 14); // 9 + 5
        assert_eq!(v4.action, ViolationAction::Commands);

        // Now test per-player cooldown across a DIFFERENT check within 30s:
        let mut cfg2 = cfg.clone();
        cfg2.checks.insert(
            "clicktp".into(),
            CheckOverride {
                punish_vl: Some(5),
                ..Default::default()
            },
        );
        t += Duration::from_secs(5); // only 5s since last punish (< 30s cooldown)
        assert!(
            ac.check_move(&cfg2, pos_move(0.0, 64.0, 0.0, true), &unk, t)
                .is_none()
        );
        t += Duration::from_millis(50);
        let v5 = ac
            .check_move(&cfg2, pos_move(20.0, 64.0, 0.0, true), &unk, t)
            .unwrap();
        assert_eq!(v5.check, "clicktp");
        assert_eq!(v5.vl, 5);
        assert_eq!(v5.action, ViolationAction::None); // suppressed by 30s player cooldown!

        // After cooldown expires (+30s from last_punish_at), next clicktp triggers punishment.
        t += Duration::from_secs(30);
        let v6 = ac
            .check_move(&cfg2, pos_move(40.0, 64.0, 0.0, true), &unk, t)
            .unwrap();
        assert_eq!(v6.action, ViolationAction::Commands);
    }

    #[test]
    fn temporary_exemptions_global_and_per_check() {
        let cfg = base_cfg();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let t0 = base + Duration::from_secs(5);

        let unk = crate::anticheat::MoveEnv::unknown();
        // Exempt only `bad_packets` for 20s.
        ac.set_exempt(Some("bad_packets"), Some(t0 + Duration::from_secs(20)));
        let v = ac.check_move(&cfg, bad_pitch(), &unk, t0).unwrap();
        assert!(v.exempt);
        assert!(!v.should_alert);
        assert_eq!(v.vl, 0);
        assert_eq!(ac.vl(), 0);

        // Other check (`speed`) is NOT exempt.
        assert!(
            ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &unk, t0)
                .is_none()
        );
        let v_spd = ac
            .check_move(
                &cfg,
                pos_move(2.5, 64.0, 0.0, true),
                &unk,
                t0 + Duration::from_millis(50),
            )
            .unwrap();
        assert!(!v_spd.exempt);
        assert_eq!(v_spd.vl, 2);

        // After 20s expiry, bad_packets flags again.
        let t1 = t0 + Duration::from_secs(21);
        let v_after = ac.check_move(&cfg, bad_pitch(), &unk, t1).unwrap();
        assert!(!v_after.exempt);
        assert_eq!(v_after.vl, 5);

        // Global exemption blocks everything until cleared with None.
        ac.set_exempt(None, Some(t1 + Duration::from_secs(60)));
        let v_glob = ac
            .check_move(&cfg, bad_pitch(), &unk, t1 + Duration::from_secs(1))
            .unwrap();
        assert!(v_glob.exempt);
        ac.set_exempt(None, None);
        let v_cleared = ac
            .check_move(&cfg, bad_pitch(), &unk, t1 + Duration::from_secs(2))
            .unwrap();
        assert!(!v_cleared.exempt);
        assert_eq!(v_cleared.vl, 10);
    }

    #[test]
    fn alert_limiter_aggregates_repeats_and_formats_hover_click() {
        let mut limiter = AlertLimiter::new();
        let base = Instant::now();
        let cd = Duration::from_millis(1000);

        assert_eq!(limiter.record("speed", cd, base), Some(1));
        assert_eq!(
            limiter.record("speed", cd, base + Duration::from_millis(100)),
            None
        );
        assert_eq!(
            limiter.record("speed", cd, base + Duration::from_millis(300)),
            None
        );
        assert_eq!(
            limiter.record("speed", cd, base + Duration::from_millis(600)),
            None
        );
        assert_eq!(
            limiter.record("speed", cd, base + Duration::from_millis(900)),
            None
        );
        // Different check has independent bucket.
        assert_eq!(
            limiter.record("fly", cd, base + Duration::from_millis(500)),
            Some(1)
        );
        // After cooldown: 4 suppressed + 1 current = x5!
        assert_eq!(
            limiter.record("speed", cd, base + Duration::from_millis(1000)),
            Some(5)
        );

        let ctx = AlertContext {
            player: "Steve",
            check: "speed",
            vl: 10,
            detail: "horiz=1.50 max=0.95",
            server: "survival",
            ping_ms: Some(42),
            protocol: versions::p::V1_21_5,
            brand: Some("fabric"),
            bedrock: false,
            count: 5,
        };
        let line = format_alert_line(crate::anticheat::DEFAULT_ALERT_FORMAT, &ctx);
        assert!(line.contains("Steve"));
        assert!(line.contains("speed"));
        assert!(line.contains("VL 10 x5"));

        let text = build_alert_text(crate::anticheat::DEFAULT_ALERT_FORMAT, &ctx);
        let json = text.to_json(versions::p::V1_21_5);
        assert!(json.contains("/server survival"));
        assert!(json.contains("fabric"));
        assert!(json.contains("42ms"));
        assert!(json.contains("horiz=1.50 max=0.95"));

        // Single flag (count == 1) omits x1.
        let ctx1 = AlertContext { count: 1, ..ctx };
        let line1 = format_alert_line(crate::anticheat::DEFAULT_ALERT_FORMAT, &ctx1);
        assert!(line1.contains("(VL 10)"));
        assert!(!line1.contains("x1"));
    }

    #[test]
    fn punish_command_placeholder_expansion() {
        let uuid = Uuid::nil();
        let cmd = format_punish_command(
            "/kick <player> &cUnfair advantage (<check>, VL <vl>, <server>, <uuid>)",
            "Alex",
            uuid,
            "fly",
            15,
            "lobby",
        );
        assert_eq!(
            cmd,
            format!("kick Alex &cUnfair advantage (fly, VL 15, lobby, {uuid})")
        );
    }

    #[test]
    fn format_info_top_and_checks_output() {
        let cfg = base_cfg();
        let lines = cmd_checks(&cfg, &[]);
        assert!(lines[0].contains("Anti-cheat: enabled"));
        assert!(lines.iter().any(|l| l.contains("bad_packets")));
        assert!(lines.iter().any(|l| l.contains("invalid_interact")));

        let now = Instant::now();
        let mut snap = AcSnapshot::default();
        snap.check_vls.insert("speed", 6);
        snap.check_vls.insert("fly", 4);
        snap.total_vl = 10;
        snap.brand = Some("vanilla".into());
        snap.push_flag("speed", 6, "horiz=1.5".into(), now - Duration::from_secs(3));
        snap.exempt_all_until = Some(now + Duration::from_secs(20));

        let summary = PlayerAcSummary {
            uuid: Uuid::nil(),
            name: "Alex".into(),
            server: "lobby".into(),
            protocol: versions::p::V1_21,
            ping_ms: Some(35),
            bedrock: false,
            bypass_perm: false,
            snapshot: snap,
        };
        let info = format_info_lines(&summary, now).join("\n");
        assert!(info.contains("Alex (lobby)"));
        assert!(info.contains("brand: vanilla"));
        assert!(info.contains("ping: 35ms"));
        assert!(info.contains("Total VL: 10"));
        assert!(info.contains("speed=6"));
        assert!(info.contains("all (20s left)"));
        assert!(info.contains("horiz=1.5"));

        let top = format_top_lines(vec![summary]);
        assert!(top[1].contains("1. Alex (lobby) - VL 10"));
    }

    #[tokio::test]
    async fn jsonl_logger_writes_lines_and_counts_drops_when_full() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("nested").join("anticheat.log");

        // 1. Verify drop + count when bounded channel is full (no consumer draining yet).
        let (logger, rx) = AcLogger::new(2);
        let make_entry = |vl: u32| {
            AcLogEntry::now(
                Uuid::nil(),
                "Cheater".into(),
                "lobby".into(),
                "speed",
                vl,
                "horiz=2.0".into(),
                Some(25),
            )
        };
        assert!(logger.try_log(log_path.clone(), make_entry(2)));
        assert!(logger.try_log(log_path.clone(), make_entry(4)));
        assert!(!logger.try_log(log_path.clone(), make_entry(6)));
        assert_eq!(logger.dropped(), 1);

        // 2. Spawn writer, drop logger to flush & close, then verify JSONL output.
        let writer = tokio::spawn(run_log_writer(rx));
        drop(logger);
        writer.await.unwrap();

        let content = std::fs::read_to_string(&log_path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2);
        let parsed: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(parsed["name"], "Cheater");
        assert_eq!(parsed["server"], "lobby");
        assert_eq!(parsed["check"], "speed");
        assert_eq!(parsed["vl"], 2);
        assert_eq!(parsed["detail"], "horiz=2.0");
        assert_eq!(parsed["ping"], 25);
        assert_eq!(parsed["uuid"], Uuid::nil().to_string());
        assert!(parsed["time"].as_str().unwrap().ends_with('Z'));
    }
}
