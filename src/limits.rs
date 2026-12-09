//! Login protection: limits connections and logins per IP and overall, so a bot flood
//! can't exhaust the proxy or hammer Mojang's session server.
//!
//! # Integration Guide
//!
//! Construct a shared [`Limiter`] once at startup from [`LimitsConfig`] (it is cheaply
//! cloneable and `Send + Sync`) and wire it into the connection lifecycle:
//!
//! 1. **Config reload**: call [`Limiter::set_config`] whenever `sweep.toml` is reloaded.
//! 2. **TCP accept** (after resolving any PROXY protocol header to get the real client
//!    [`IpAddr`]): call [`Limiter::on_connect`].
//!    - On `Ok(guard)`, keep the [`ConnGuard`] alive for the lifetime of the session so
//!      open-connection slots are freed automatically on drop.
//!    - On `Err(rej)`, log `{rej}` and close the socket silently without sending packets.
//! 3. **Handshake / login timeout**: bound the handshake + Mojang login phase with
//!    [`Limiter::login_timeout`] (treat `Duration::ZERO` as disabled).
//! 4. **Login start** (when a client's handshake requests the Login state): call
//!    [`Limiter::on_login`].
//!    - On `Err(rej)`, log `{rej}`, send a Login Disconnect packet with
//!      `rej.message()`, and close the connection.
//! 5. **Periodic cleanup**: spawn a background task that calls [`Limiter::cleanup`]
//!    every ~60 seconds so idle IP entries are evicted from memory.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Deserialize;

/// Maximum number of IP entries retained in the limiter table at once.
const MAX_ENTRIES: usize = 100_000;

/// Idle duration after which an IP entry with zero open connections is forgotten
/// by [`Limiter::cleanup`]. Because per-second buckets refill in 2 seconds and
/// per-minute buckets refill in 60 seconds, forgetting entries idle for 5 minutes
/// loses no active rate-limit state.
const IDLE_TTL: Duration = Duration::from_secs(300);

/// Fixed-point scale: 1 token = `60 * 10^9` units.
///
/// Using `60_000_000_000` units per token allows exact integer nanosecond refills
/// for both per-second (`* 60 * rate`) and per-minute (`* rate`) limits without
/// floating-point rounding drift.
const TOKEN_SCALE: u128 = 60_000_000_000;

/// Disconnect message sent to clients rejected during login.
const LOGIN_REJECT_MESSAGE: &str = "You are connecting too fast. Try again in a moment.";

/// `[limits]` in sweep.toml.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct LimitsConfig {
    /// New connections (any kind, including server list pings) one IP may open per
    /// second, averaged over a short burst window. 0 disables the check.
    pub connections_per_ip_per_sec: u32,
    /// Login attempts one IP may make per minute. 0 disables the check.
    pub logins_per_ip_per_min: u32,
    /// Login attempts per second across all IPs (protects Mojang auth). 0 disables.
    pub logins_per_sec: u32,
    /// Open connections one IP may hold at once (players and pings). 0 disables.
    pub max_connections_per_ip: u32,
    /// Seconds a client may take to finish the handshake and login before it is dropped.
    pub login_timeout_secs: u64,
    /// Maximum queued outbound bytes per client (and per backend) before disconnecting
    /// a stalled peer. 0 disables the cap.
    pub client_send_buffer_bytes: usize,
    /// IP addresses or CIDR ranges (e.g. `"127.0.0.1"`, `"10.0.0.0/8"`, `"::1"`,
    /// `"2001:db8::/32"`) that bypass all rate and connection limits.
    pub exempt: Vec<String>,
}

/// Default per-connection outbound send buffer limit (8 MiB).
pub const DEFAULT_CLIENT_SEND_BUFFER_BYTES: usize = 8 * 1024 * 1024;

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            connections_per_ip_per_sec: 5,
            logins_per_ip_per_min: 10,
            logins_per_sec: 50,
            max_connections_per_ip: 8,
            login_timeout_secs: 30,
            client_send_buffer_bytes: DEFAULT_CLIENT_SEND_BUFFER_BYTES,
            exempt: Vec::new(),
        }
    }
}

/// Reason a connection or login attempt was rejected by [`Limiter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rejection {
    ip: IpAddr,
    kind: RejectionKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RejectionKind {
    TooManyOpenConnections,
    ConnectionRateIp,
    LoginRateIp,
    LoginRateGlobal,
}

impl Rejection {
    /// Whether this rejection occurred during the login phase (as opposed to initial
    /// TCP accept).
    ///
    /// Callers should close non-login rejections silently without sending packets,
    /// and send a Login Disconnect containing [`Rejection::message`] for login rejections.
    pub fn is_login(&self) -> bool {
        matches!(
            self.kind,
            RejectionKind::LoginRateIp | RejectionKind::LoginRateGlobal
        )
    }

    /// Player-facing disconnect text for rejected login attempts.
    pub fn message(&self) -> &'static str {
        LOGIN_REJECT_MESSAGE
    }
}

impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            RejectionKind::TooManyOpenConnections => {
                write!(f, "too many connections from {}", self.ip)
            }
            RejectionKind::ConnectionRateIp => {
                write!(f, "connection rate limit exceeded for {}", self.ip)
            }
            RejectionKind::LoginRateIp => {
                write!(f, "login rate limit exceeded for {}", self.ip)
            }
            RejectionKind::LoginRateGlobal => {
                write!(f, "global login rate limit exceeded (from {})", self.ip)
            }
        }
    }
}

impl std::error::Error for Rejection {}

/// Guard holding one open-connection slot for an IP address.
///
/// Dropping the guard decrements the active connection count for that IP (or IPv6
/// `/64` prefix). Exempt connections still receive a `ConnGuard`, whose drop is a
/// no-op.
#[derive(Debug)]
pub struct ConnGuard {
    inner: Option<(Arc<Inner>, IpKey)>,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        if let Some((inner, key)) = self.inner.take() {
            let mut state = inner.lock_state();
            if let Some(entry) = state.entries.get_mut(&key) {
                entry.open_conns = entry.open_conns.saturating_sub(1);
            }
        }
    }
}

/// Shared, thread-safe connection and login rate limiter.
///
/// Cloning a `Limiter` produces another handle to the same underlying state.
///
/// # Grouping and Burst Behavior
///
/// - **IPv4** addresses are tracked individually.
/// - **IPv6** addresses are grouped by `/64` prefix because residential and cloud
///   hosts are typically allocated an entire `/64` subnet and can rotate host bits
///   at will. IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) are canonicalized to
///   IPv4 so dual-stack listeners do not lump all IPv4 clients into one `/64`.
/// - **Per-second token buckets** (`connections_per_ip_per_sec` and `logins_per_sec`)
///   allow a burst of `rate * 2` tokens (2 seconds of capacity) to absorb normal
///   multi-ping bursts and reconnect spikes without false positives.
/// - **Per-minute token bucket** (`logins_per_ip_per_min`) allows a burst of `rate`
///   tokens (1 minute of capacity) so players behind a shared NAT can log in together.
#[derive(Clone, Debug)]
pub struct Limiter {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    state: Mutex<State>,
}

impl Inner {
    fn lock_state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Debug)]
struct State {
    cfg: LimitsConfig,
    exempt: Vec<Cidr>,
    max_entries: usize,
    next_seq: u64,
    entries: HashMap<IpKey, IpEntry>,
    /// Maps monotonic access sequence -> IpKey so oldest-first eviction is O(log N).
    order: BTreeMap<u64, IpKey>,
    global_login_bucket: Option<TokenBucket>,
}

#[derive(Debug)]
struct IpEntry {
    seq: u64,
    last_seen: Instant,
    open_conns: u32,
    conn_bucket: Option<TokenBucket>,
    login_bucket: Option<TokenBucket>,
}

#[derive(Clone, Copy, Debug)]
struct TokenBucket {
    units: u128,
    last_refill: Instant,
}

impl TokenBucket {
    fn new(cap_tokens: u32, now: Instant) -> Self {
        Self {
            units: u128::from(cap_tokens) * TOKEN_SCALE,
            last_refill: now,
        }
    }

    fn refill(&mut self, units_per_ns: u128, cap_tokens: u32, now: Instant) {
        let cap_units = u128::from(cap_tokens) * TOKEN_SCALE;
        if now > self.last_refill {
            let elapsed_ns = now.duration_since(self.last_refill).as_nanos();
            let added = elapsed_ns.saturating_mul(units_per_ns);
            self.units = self.units.saturating_add(added).min(cap_units);
            self.last_refill = now;
        } else {
            self.units = self.units.min(cap_units);
        }
    }

    fn has_token(&self) -> bool {
        self.units >= TOKEN_SCALE
    }

    fn consume_token(&mut self) {
        self.units = self.units.saturating_sub(TOKEN_SCALE);
    }
}

/// Rate-limit lookup key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum IpKey {
    V4(Ipv4Addr),
    /// Upper 64 bits of an IPv6 address (a `/64` prefix).
    V6Prefix(u64),
}

impl IpKey {
    fn from_ip(ip: IpAddr) -> Self {
        match canonicalize_ip(ip) {
            IpAddr::V4(v4) => Self::V4(v4),
            IpAddr::V6(v6) => Self::V6Prefix((u128::from(v6) >> 64) as u64),
        }
    }
}

fn canonicalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
    }
}

/// An IP address or CIDR range (IPv4 or IPv6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cidr {
    V4 { net: u32, mask: u32 },
    V6 { net: u128, mask: u128 },
}

impl Cidr {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if let Some((addr_str, prefix_str)) = s.split_once('/') {
            let ip: IpAddr = addr_str
                .parse()
                .map_err(|_| format!("invalid IP address '{addr_str}'"))?;
            if !prefix_str.bytes().all(|b| b.is_ascii_digit()) || prefix_str.is_empty() {
                return Err(format!("invalid CIDR prefix '{prefix_str}'"));
            }
            let prefix: u8 = prefix_str
                .parse()
                .map_err(|_| format!("invalid CIDR prefix '{prefix_str}'"))?;
            match ip {
                IpAddr::V4(v4) => {
                    if prefix > 32 {
                        return Err(format!("IPv4 prefix /{prefix} exceeds 32"));
                    }
                    let mask = if prefix == 0 {
                        0
                    } else {
                        u32::MAX << (32 - prefix)
                    };
                    Ok(Self::V4 {
                        net: u32::from(v4) & mask,
                        mask,
                    })
                }
                IpAddr::V6(v6) => {
                    if prefix > 128 {
                        return Err(format!("IPv6 prefix /{prefix} exceeds 128"));
                    }
                    let mask = if prefix == 0 {
                        0
                    } else {
                        u128::MAX << (128 - prefix)
                    };
                    Ok(Self::V6 {
                        net: u128::from(v6) & mask,
                        mask,
                    })
                }
            }
        } else {
            let ip: IpAddr = s.parse().map_err(|_| format!("invalid IP address '{s}'"))?;
            Ok(match canonicalize_ip(ip) {
                IpAddr::V4(v4) => Self::V4 {
                    net: u32::from(v4),
                    mask: u32::MAX,
                },
                IpAddr::V6(v6) => Self::V6 {
                    net: u128::from(v6),
                    mask: u128::MAX,
                },
            })
        }
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (*self, ip) {
            (Self::V4 { net, mask }, IpAddr::V4(v4)) => (u32::from(v4) & mask) == net,
            (Self::V6 { net, mask }, IpAddr::V6(v6)) => (u128::from(v6) & mask) == net,
            _ => false,
        }
    }

    /// Returns `true` if `ip` (or its IPv4-mapped canonical form) falls inside this CIDR.
    pub fn matches(&self, ip: IpAddr) -> bool {
        self.contains(ip) || self.contains(canonicalize_ip(ip))
    }
}

fn parse_exempt_list(raw: &[String]) -> Vec<Cidr> {
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        match Cidr::parse(entry) {
            Ok(cidr) => out.push(cidr),
            Err(err) => tracing::warn!("ignoring invalid limits.exempt entry '{entry}': {err}"),
        }
    }
    out
}

impl Limiter {
    /// Creates a new [`Limiter`] configured from `cfg`.
    pub fn new(cfg: &LimitsConfig) -> Self {
        Self::with_max_entries(cfg, MAX_ENTRIES)
    }

    fn with_max_entries(cfg: &LimitsConfig, max_entries: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    cfg: cfg.clone(),
                    exempt: parse_exempt_list(&cfg.exempt),
                    max_entries: max_entries.max(1),
                    next_seq: 0,
                    entries: HashMap::new(),
                    order: BTreeMap::new(),
                    global_login_bucket: None,
                }),
            }),
        }
    }

    /// Replaces the active configuration (for live reload).
    ///
    /// Existing open-connection counts and token buckets are preserved where the
    /// corresponding limit remains enabled; newly disabled buckets are cleared.
    pub fn set_config(&self, cfg: &LimitsConfig) {
        let exempt = parse_exempt_list(&cfg.exempt);
        let mut state = self.inner.lock_state();
        state.cfg = cfg.clone();
        state.exempt = exempt;

        if cfg.logins_per_sec == 0 {
            state.global_login_bucket = None;
        }
        let clear_conn = cfg.connections_per_ip_per_sec == 0;
        let clear_login = cfg.logins_per_ip_per_min == 0;
        if clear_conn || clear_login {
            for entry in state.entries.values_mut() {
                if clear_conn {
                    entry.conn_bucket = None;
                }
                if clear_login {
                    entry.login_bucket = None;
                }
            }
        }
    }

    /// Checks connection-level limits when a TCP connection is accepted.
    ///
    /// Enforces `max_connections_per_ip` and `connections_per_ip_per_sec` (using a
    /// token bucket with burst capacity `rate * 2`). On success, increments the open
    /// connection count and returns a [`ConnGuard`] that decrements it on drop.
    pub fn on_connect(&self, ip: IpAddr, now: Instant) -> Result<ConnGuard, Rejection> {
        let mut state = self.inner.lock_state();
        if state.is_exempt(ip) {
            return Ok(ConnGuard { inner: None });
        }

        let key = IpKey::from_ip(ip);
        let max_conns = state.cfg.max_connections_per_ip;
        let conn_rate = state.cfg.connections_per_ip_per_sec;

        let entry = state.touch_entry(key, now);

        if max_conns > 0 && entry.open_conns >= max_conns {
            return Err(Rejection {
                ip,
                kind: RejectionKind::TooManyOpenConnections,
            });
        }

        if conn_rate > 0 {
            let cap = conn_rate.saturating_mul(2);
            let bucket = entry
                .conn_bucket
                .get_or_insert_with(|| TokenBucket::new(cap, now));
            bucket.refill(u128::from(conn_rate) * 60, cap, now);
            if !bucket.has_token() {
                return Err(Rejection {
                    ip,
                    kind: RejectionKind::ConnectionRateIp,
                });
            }
            bucket.consume_token();
        } else {
            entry.conn_bucket = None;
        }

        entry.open_conns = entry.open_conns.saturating_add(1);
        Ok(ConnGuard {
            inner: Some((Arc::clone(&self.inner), key)),
        })
    }

    /// Checks login-level limits when a connection enters the Minecraft Login state.
    ///
    /// Enforces `logins_per_ip_per_min` (token bucket with burst capacity `rate`) and
    /// `logins_per_sec` (global token bucket with burst capacity `rate * 2`). Both
    /// checks are evaluated before either bucket consumes a token so one abusive IP
    /// cannot exhaust the global Mojang auth budget.
    pub fn on_login(&self, ip: IpAddr, now: Instant) -> Result<(), Rejection> {
        let mut state = self.inner.lock_state();
        if state.is_exempt(ip) {
            return Ok(());
        }

        let ip_rate = state.cfg.logins_per_ip_per_min;
        let global_rate = state.cfg.logins_per_sec;
        if ip_rate == 0 && global_rate == 0 {
            return Ok(());
        }

        let key = IpKey::from_ip(ip);

        // Refill and verify the per-IP bucket first without consuming yet.
        if ip_rate > 0 {
            let entry = state.touch_entry(key, now);
            let bucket = entry
                .login_bucket
                .get_or_insert_with(|| TokenBucket::new(ip_rate, now));
            bucket.refill(u128::from(ip_rate), ip_rate, now);
            if !bucket.has_token() {
                return Err(Rejection {
                    ip,
                    kind: RejectionKind::LoginRateIp,
                });
            }
        }

        // Refill and verify the global bucket next without consuming yet.
        if global_rate > 0 {
            let cap = global_rate.saturating_mul(2);
            let global = state
                .global_login_bucket
                .get_or_insert_with(|| TokenBucket::new(cap, now));
            global.refill(u128::from(global_rate) * 60, cap, now);
            if !global.has_token() {
                return Err(Rejection {
                    ip,
                    kind: RejectionKind::LoginRateGlobal,
                });
            }
        }

        // Both checks passed: commit token consumption.
        if ip_rate > 0
            && let Some(entry) = state.entries.get_mut(&key)
            && let Some(bucket) = entry.login_bucket.as_mut()
        {
            bucket.consume_token();
        }
        if global_rate > 0
            && let Some(global) = state.global_login_bucket.as_mut()
        {
            global.consume_token();
        }

        Ok(())
    }

    /// Returns the configured handshake-and-login timeout.
    pub fn login_timeout(&self) -> Duration {
        let state = self.inner.lock_state();
        Duration::from_secs(state.cfg.login_timeout_secs)
    }

    /// Removes IP entries that have zero open connections and have been idle for
    /// at least [`IDLE_TTL`]. Intended to be called periodically (e.g. every minute).
    pub fn cleanup(&self, now: Instant) {
        let mut guard = self.inner.lock_state();
        let state = &mut *guard;
        let order = &mut state.order;
        state.entries.retain(|_, entry| {
            let keep =
                entry.open_conns > 0 || now.saturating_duration_since(entry.last_seen) < IDLE_TTL;
            if !keep {
                order.remove(&entry.seq);
            }
            keep
        });
    }
}

impl State {
    fn is_exempt(&self, ip: IpAddr) -> bool {
        self.exempt.iter().any(|cidr| cidr.matches(ip))
    }

    fn next_seq(&mut self) -> u64 {
        self.next_seq += 1;
        self.next_seq
    }

    fn touch_entry(&mut self, key: IpKey, now: Instant) -> &mut IpEntry {
        if let Some(existing) = self.entries.get(&key) {
            let old_seq = existing.seq;
            self.order.remove(&old_seq);
            let new_seq = self.next_seq();
            self.order.insert(new_seq, key);
            let entry = self.entries.get_mut(&key).expect("entry must exist");
            entry.seq = new_seq;
            if now > entry.last_seen {
                entry.last_seen = now;
            }
            return entry;
        }

        if self.entries.len() >= self.max_entries {
            self.evict_oldest();
        }

        let seq = self.next_seq();
        self.order.insert(seq, key);
        self.entries.entry(key).or_insert(IpEntry {
            seq,
            last_seen: now,
            open_conns: 0,
            conn_bucket: None,
            login_bucket: None,
        })
    }

    fn evict_oldest(&mut self) {
        // Prefer evicting an idle entry (open_conns == 0) so active connections
        // cannot be forgotten during a flood of single-shot IPs.
        let candidate = self
            .order
            .iter()
            .find(|(_, key)| {
                self.entries
                    .get(key)
                    .is_some_and(|entry| entry.open_conns == 0)
            })
            .map(|(&seq, &key)| (seq, key))
            .or_else(|| self.order.first_key_value().map(|(&seq, &key)| (seq, key)));

        if let Some((seq, key)) = candidate {
            self.order.remove(&seq);
            self.entries.remove(&key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    fn disabled_cfg() -> LimitsConfig {
        LimitsConfig {
            connections_per_ip_per_sec: 0,
            logins_per_ip_per_min: 0,
            logins_per_sec: 0,
            max_connections_per_ip: 0,
            login_timeout_secs: 30,
            client_send_buffer_bytes: DEFAULT_CLIENT_SEND_BUFFER_BYTES,
            exempt: Vec::new(),
        }
    }

    #[test]
    fn send_and_sync_bounds() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Limiter>();
        assert_send_sync::<ConnGuard>();
        assert_send_sync::<Rejection>();
    }

    #[test]
    fn connection_rate_trips_and_recovers() {
        let mut cfg = disabled_cfg();
        cfg.connections_per_ip_per_sec = 5; // burst = 10
        let limiter = Limiter::new(&cfg);
        let t0 = Instant::now();
        let ip = v4(198, 51, 100, 1);

        // 10 burst connections succeed; drop guards immediately so open_conns stays 0.
        for _ in 0..10 {
            limiter.on_connect(ip, t0).unwrap();
        }

        // 11th at t0 fails.
        let err = limiter.on_connect(ip, t0).unwrap_err();
        assert!(!err.is_login());
        assert!(err.to_string().contains("198.51.100.1"));

        // 199ms is just under 1 token (1 token / 200ms at 5/sec).
        assert!(
            limiter
                .on_connect(ip, t0 + Duration::from_millis(199))
                .is_err()
        );

        // At 200ms exactly, 1 token has refilled.
        limiter
            .on_connect(ip, t0 + Duration::from_millis(200))
            .unwrap();
        assert!(
            limiter
                .on_connect(ip, t0 + Duration::from_millis(200))
                .is_err()
        );

        // Full 2-second idle refills the entire burst of 10.
        let t_later = t0 + Duration::from_secs(3);
        for _ in 0..10 {
            limiter.on_connect(ip, t_later).unwrap();
        }
    }

    #[test]
    fn max_connections_trips_and_guard_drop_frees_slot() {
        let mut cfg = disabled_cfg();
        cfg.max_connections_per_ip = 2;
        let limiter = Limiter::new(&cfg);
        let t0 = Instant::now();
        let ip = v4(1, 2, 3, 4);

        let g1 = limiter.on_connect(ip, t0).unwrap();
        let g2 = limiter.on_connect(ip, t0).unwrap();

        let err = limiter.on_connect(ip, t0).unwrap_err();
        assert!(!err.is_login());
        assert_eq!(err.to_string(), "too many connections from 1.2.3.4");

        // Another IP is unaffected.
        let _other = limiter.on_connect(v4(1, 2, 3, 5), t0).unwrap();

        // Dropping one guard frees one slot.
        drop(g1);
        let _g3 = limiter.on_connect(ip, t0).unwrap();
        assert!(limiter.on_connect(ip, t0).is_err());
        drop(g2);
    }

    #[test]
    fn login_per_ip_per_min_trips_and_recovers() {
        let mut cfg = disabled_cfg();
        cfg.logins_per_ip_per_min = 10; // burst = 10, 1 token every 6s
        let limiter = Limiter::new(&cfg);
        let t0 = Instant::now();
        let ip = v4(203, 0, 113, 9);

        for _ in 0..10 {
            limiter.on_login(ip, t0).unwrap();
        }

        let err = limiter.on_login(ip, t0).unwrap_err();
        assert!(err.is_login());
        assert_eq!(
            err.message(),
            "You are connecting too fast. Try again in a moment."
        );

        // 5s is not enough for 1 token (needs 6s).
        assert!(limiter.on_login(ip, t0 + Duration::from_secs(5)).is_err());

        // At 6s exactly, 1 token refills.
        limiter.on_login(ip, t0 + Duration::from_secs(6)).unwrap();
        assert!(limiter.on_login(ip, t0 + Duration::from_secs(6)).is_err());

        // Different IP still has full quota.
        limiter.on_login(v4(203, 0, 113, 10), t0).unwrap();
    }

    #[test]
    fn global_login_rate_trips_and_recovers_without_draining_from_ip_limited() {
        let mut cfg = disabled_cfg();
        cfg.logins_per_ip_per_min = 2;
        cfg.logins_per_sec = 2; // burst = 4
        let limiter = Limiter::new(&cfg);
        let t0 = Instant::now();

        // Exhaust IP 1's per-IP quota (2 tokens), using 2 of 4 global tokens.
        limiter.on_login(v4(10, 0, 0, 1), t0).unwrap();
        limiter.on_login(v4(10, 0, 0, 1), t0).unwrap();

        // Further attempts from IP 1 fail on per-IP limit and must NOT drain global tokens.
        for _ in 0..10 {
            assert!(limiter.on_login(v4(10, 0, 0, 1), t0).is_err());
        }

        // Remaining 2 global tokens are still available to IPs 2 and 3.
        limiter.on_login(v4(10, 0, 0, 2), t0).unwrap();
        limiter.on_login(v4(10, 0, 0, 3), t0).unwrap();

        // 5th global login at t0 fails.
        let err = limiter.on_login(v4(10, 0, 0, 4), t0).unwrap_err();
        assert!(err.is_login());
        assert!(err.to_string().contains("global login rate limit"));

        // 500ms at 2/sec refills 1 global token.
        limiter
            .on_login(v4(10, 0, 0, 4), t0 + Duration::from_millis(500))
            .unwrap();
    }

    #[test]
    fn ipv6_grouped_by_slash_64_and_v4_mapped_canonicalized() {
        let mut cfg = disabled_cfg();
        cfg.max_connections_per_ip = 2;
        let limiter = Limiter::new(&cfg);
        let t0 = Instant::now();

        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:ffff::42".parse().unwrap();
        let different_64: IpAddr = "2001:db8:1:3::1".parse().unwrap();

        let _ga = limiter.on_connect(a, t0).unwrap();
        let _gb = limiter.on_connect(b, t0).unwrap();
        // Same /64 as `a` and `b`, so 3rd connection is rejected.
        assert!(limiter.on_connect(a, t0).is_err());
        // Different /64 succeeds.
        let _gc = limiter.on_connect(different_64, t0).unwrap();

        // IPv4-mapped IPv6 addresses map to distinct IPv4 keys rather than sharing a /64.
        let m1: IpAddr = "::ffff:192.0.2.1".parse().unwrap();
        let m2: IpAddr = "::ffff:192.0.2.2".parse().unwrap();
        let _g1 = limiter.on_connect(m1, t0).unwrap();
        let _g2 = limiter.on_connect(m1, t0).unwrap();
        assert!(
            limiter
                .on_connect("192.0.2.1".parse().unwrap(), t0)
                .is_err()
        );
        let _g3 = limiter.on_connect(m2, t0).unwrap();
    }

    #[test]
    fn loopback_limited_by_default_unless_exempt() {
        let mut cfg = disabled_cfg();
        cfg.max_connections_per_ip = 1;
        let limiter = Limiter::new(&cfg);
        let t0 = Instant::now();

        let _g = limiter.on_connect(v4(127, 0, 0, 1), t0).unwrap();
        assert!(limiter.on_connect(v4(127, 0, 0, 1), t0).is_err());
    }

    #[test]
    fn exempt_ips_and_cidrs_bypass_all_checks() {
        let cfg = LimitsConfig {
            connections_per_ip_per_sec: 1,
            logins_per_ip_per_min: 1,
            logins_per_sec: 1,
            max_connections_per_ip: 1,
            login_timeout_secs: 15,
            client_send_buffer_bytes: DEFAULT_CLIENT_SEND_BUFFER_BYTES,
            exempt: vec![
                "127.0.0.1".into(),
                "10.0.0.0/8".into(),
                "::1".into(),
                "2001:db8::/32".into(),
            ],
        };
        let limiter = Limiter::new(&cfg);
        let t0 = Instant::now();

        let exempt_ips: [IpAddr; 5] = [
            "127.0.0.1".parse().unwrap(),
            "10.42.99.7".parse().unwrap(),
            "::1".parse().unwrap(),
            "2001:db8:abcd::1".parse().unwrap(),
            "::ffff:127.0.0.1".parse().unwrap(),
        ];

        let mut guards = Vec::new();
        for ip in exempt_ips {
            for _ in 0..20 {
                guards.push(limiter.on_connect(ip, t0).unwrap());
                limiter.on_login(ip, t0).unwrap();
            }
        }

        // Non-exempt IP is still limited.
        let outsider = v4(192, 0, 2, 55);
        let _g = limiter.on_connect(outsider, t0).unwrap();
        assert!(limiter.on_connect(outsider, t0).is_err());
    }

    #[test]
    fn zero_disables_each_limit() {
        let cfg = disabled_cfg();
        let limiter = Limiter::new(&cfg);
        let t0 = Instant::now();
        let ip = v4(192, 0, 2, 1);

        let mut guards = Vec::new();
        for _ in 0..100 {
            guards.push(limiter.on_connect(ip, t0).unwrap());
            limiter.on_login(ip, t0).unwrap();
        }
    }

    #[test]
    fn set_config_takes_effect_immediately() {
        let mut cfg = disabled_cfg();
        cfg.max_connections_per_ip = 5;
        cfg.login_timeout_secs = 30;
        let limiter = Limiter::new(&cfg);
        let t0 = Instant::now();
        let ip = v4(198, 51, 100, 77);

        assert_eq!(limiter.login_timeout(), Duration::from_secs(30));

        let g1 = limiter.on_connect(ip, t0).unwrap();
        let g2 = limiter.on_connect(ip, t0).unwrap();

        // Tighten limit to 2 and add 10.0.0.0/8 exemption + new timeout.
        cfg.max_connections_per_ip = 2;
        cfg.login_timeout_secs = 12;
        cfg.exempt = vec!["10.0.0.0/8".into()];
        limiter.set_config(&cfg);

        assert_eq!(limiter.login_timeout(), Duration::from_secs(12));
        // Existing 2 open connections now hit the tightened limit.
        assert!(limiter.on_connect(ip, t0).is_err());
        drop(g1);
        let _g3 = limiter.on_connect(ip, t0).unwrap();
        drop(g2);

        // Newly exempted IP bypasses.
        let exempt = v4(10, 1, 2, 3);
        let _e1 = limiter.on_connect(exempt, t0).unwrap();
        let _e2 = limiter.on_connect(exempt, t0).unwrap();
        let _e3 = limiter.on_connect(exempt, t0).unwrap();

        // Disabling limits via set_config lifts the block.
        cfg.max_connections_per_ip = 0;
        limiter.set_config(&cfg);
        let _g4 = limiter.on_connect(ip, t0).unwrap();
    }

    #[test]
    fn cleanup_forgets_idle_but_keeps_active_connections() {
        let mut cfg = disabled_cfg();
        cfg.connections_per_ip_per_sec = 1; // burst = 2
        let limiter = Limiter::new(&cfg);
        let t0 = Instant::now();

        let idle_ip = v4(198, 51, 100, 10);
        let active_ip = v4(198, 51, 100, 11);

        // Exhaust idle_ip's tokens and drop its guards.
        limiter.on_connect(idle_ip, t0).unwrap();
        limiter.on_connect(idle_ip, t0).unwrap();

        // Keep an open guard for active_ip.
        let _active_guard = limiter.on_connect(active_ip, t0).unwrap();

        // Before IDLE_TTL, both entries remain.
        limiter.cleanup(t0 + Duration::from_secs(60));
        assert_eq!(limiter.inner.lock_state().entries.len(), 2);

        // Past IDLE_TTL, idle_ip is evicted while active_ip stays.
        limiter.cleanup(t0 + IDLE_TTL + Duration::from_secs(1));
        let state = limiter.inner.lock_state();
        assert_eq!(state.entries.len(), 1);
        assert!(state.entries.contains_key(&IpKey::from_ip(active_ip)));
        assert!(!state.entries.contains_key(&IpKey::from_ip(idle_ip)));
    }

    #[test]
    fn table_cap_evicts_oldest_idle_entries() {
        let mut cfg = disabled_cfg();
        cfg.max_connections_per_ip = 2;
        let limiter = Limiter::with_max_entries(&cfg, 3);
        let t0 = Instant::now();

        let ip1 = v4(192, 0, 2, 1);
        let ip2 = v4(192, 0, 2, 2);
        let ip3 = v4(192, 0, 2, 3);
        let ip4 = v4(192, 0, 2, 4);

        // ip1 holds an active connection; ip2 and ip3 are idle.
        let _g1 = limiter.on_connect(ip1, t0).unwrap();
        limiter
            .on_connect(ip2, t0 + Duration::from_millis(1))
            .unwrap();
        limiter
            .on_connect(ip3, t0 + Duration::from_millis(2))
            .unwrap();

        // Touch ip2 again so ip3 becomes older than ip2.
        limiter
            .on_connect(ip2, t0 + Duration::from_millis(3))
            .unwrap();

        // Adding ip4 at capacity must evict ip3 (oldest idle), keeping active ip1 and newer ip2.
        limiter
            .on_connect(ip4, t0 + Duration::from_millis(4))
            .unwrap();

        let state = limiter.inner.lock_state();
        assert_eq!(state.entries.len(), 3);
        assert_eq!(state.order.len(), 3);
        assert!(state.entries.contains_key(&IpKey::from_ip(ip1)));
        assert!(state.entries.contains_key(&IpKey::from_ip(ip2)));
        assert!(!state.entries.contains_key(&IpKey::from_ip(ip3)));
        assert!(state.entries.contains_key(&IpKey::from_ip(ip4)));
    }

    #[test]
    fn limits_config_deserializes_with_and_without_exempt() {
        let without_exempt: LimitsConfig = toml::from_str(
            r#"
            connections_per_ip_per_sec = 7
            logins_per_ip_per_min = 12
            logins_per_sec = 40
            max_connections_per_ip = 6
            login_timeout_secs = 20
            "#,
        )
        .unwrap();
        assert!(without_exempt.exempt.is_empty());
        assert_eq!(without_exempt.connections_per_ip_per_sec, 7);

        let with_exempt: LimitsConfig = toml::from_str(
            r#"
            exempt = ["127.0.0.1", "10.0.0.0/8", "::1", "2001:db8::/32"]
            "#,
        )
        .unwrap();
        assert_eq!(with_exempt.exempt.len(), 4);
        assert_eq!(with_exempt.connections_per_ip_per_sec, 5);
    }

    #[test]
    fn invalid_exempt_entries_are_ignored_and_prefix_zero_works() {
        let cfg = LimitsConfig {
            max_connections_per_ip: 1,
            exempt: vec![
                "not-an-ip".into(),
                "192.0.2.1/33".into(),
                "0.0.0.0/0".into(),
            ],
            ..disabled_cfg()
        };
        let limiter = Limiter::new(&cfg);
        let t0 = Instant::now();
        // 0.0.0.0/0 exempts all IPv4 addresses without shift overflow.
        let _g1 = limiter.on_connect(v4(8, 8, 8, 8), t0).unwrap();
        let _g2 = limiter.on_connect(v4(8, 8, 8, 8), t0).unwrap();
        // IPv6 is not matched by 0.0.0.0/0.
        let _g3 = limiter
            .on_connect("2001:db8::1".parse().unwrap(), t0)
            .unwrap();
        assert!(
            limiter
                .on_connect("2001:db8::2".parse().unwrap(), t0)
                .is_err()
        );
    }
}
