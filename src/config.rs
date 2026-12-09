use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use base64::Engine;
use rand::{Rng, distributions::Alphanumeric};
use serde::Deserialize;

pub use crate::anticheat::AntiCheatConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PingPassthrough {
    /// Answer server list pings using Sweep's own MOTD, favicon, and player count.
    #[default]
    Disabled,
    /// Pass through the target backend's description/MOTD (falling back to Sweep's config if offline).
    Description,
    /// Pass through the target backend's description, favicon, players, and version metadata.
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Forwarding {
    /// Backends see the proxy's address and offline-mode UUIDs.
    None,
    /// BungeeCord-style forwarding through the handshake (spigot.yml `bungeecord: true`).
    Legacy,
    /// Velocity "modern" forwarding, HMAC-signed (Paper `proxies.velocity`).
    Modern,
}

/// `[timeouts]` in sweep.toml.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct TimeoutsConfig {
    /// Timeout in milliseconds for backend TCP connect, login handshake, and
    /// configuration completion (0 disables).
    pub backend_login_ms: u64,
    /// Timeout in milliseconds of backend silence during Play before treating the
    /// backend as crashed and falling back (0 disables).
    pub backend_idle_ms: u64,
}

impl Default for TimeoutsConfig {
    fn default() -> Self {
        Self {
            backend_login_ms: 10_000,
            backend_idle_ms: 30_000,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub bind: String,
    pub motd: String,
    pub max_players: i32,
    pub online_mode: bool,
    /// Pass the player's IP to Mojang's session server (`&ip=...`) to block VPNs/proxies.
    #[serde(default)]
    pub prevent_proxy_connections: bool,
    /// Kick the existing online session on duplicate login instead of rejecting the new connection.
    #[serde(default)]
    pub kick_existing_player: bool,
    pub compression_threshold: i32,
    pub forwarding: Forwarding,
    #[serde(default)]
    pub forwarding_secret: String,
    #[serde(default)]
    pub favicon: Option<String>,
    /// Pass through backend server list ping metadata ("disabled", "description", or "all").
    #[serde(default)]
    pub ping_passthrough: PingPassthrough,
    /// Switch servers without the "Reconfiguring"/loading screens when possible.
    #[serde(default)]
    pub seamless_switch: bool,
    /// Servers tried in order on join and when a player is kicked.
    #[serde(rename = "try")]
    pub try_servers: Vec<String>,
    /// name -> "host:port"
    pub servers: BTreeMap<String, String>,
    /// Joining address (lowercase) -> servers to try first.
    #[serde(default)]
    pub forced_hosts: BTreeMap<String, Vec<String>>,
    /// Expect a PROXY protocol (v1/v2) header on every connection (or only from `proxy_protocol_trusted`).
    #[serde(default)]
    pub proxy_protocol: bool,
    /// IPs or CIDR ranges trusted to send PROXY protocol headers when `proxy_protocol = true`.
    /// When empty, every connection is expected to send a PROXY protocol header.
    #[serde(default)]
    pub proxy_protocol_trusted: Vec<String>,
    /// Parsed `proxy_protocol_trusted` entries, populated during `prepare`.
    #[serde(skip)]
    pub proxy_protocol_trusted_cidrs: Vec<crate::limits::Cidr>,
    /// Permissions storage (LuckPerms-compatible).
    #[serde(default)]
    pub permissions: crate::perms::PermissionsConfig,
    /// Folder with `.wasm` plugins, relative to the config file.
    #[serde(default = "default_plugins_dir")]
    pub plugins_dir: String,
    /// Watch `plugins_dir` every 2 seconds and hot-reload changed or newly added `.wasm` files.
    #[serde(default)]
    pub plugins_auto_reload: bool,
    /// Plugin runtime execution settings (`[plugins]`).
    #[serde(default)]
    pub plugins: crate::plugins::PluginsConfig,
    /// Optional Unix domain socket path for headless local control (`sweep ctl`).
    #[serde(default)]
    pub control_socket: Option<String>,
    /// Idle read timeout in seconds for active Play connections (0 disables).
    #[serde(default = "default_read_timeout_secs")]
    pub read_timeout_secs: u64,
    /// Answer the BungeeCord plugin messaging channel for backend plugins.
    #[serde(default = "yes")]
    pub bungee_plugin_channel: bool,
    /// Accept clients transferred from another proxy or a restarting Sweep instance (1.20.5+).
    #[serde(default = "yes")]
    pub accept_transfers: bool,
    /// Login protection.
    #[serde(default)]
    pub limits: crate::limits::LimitsConfig,
    /// Backend connection and idle timeouts.
    #[serde(default)]
    pub timeouts: TimeoutsConfig,
    /// Server groups for load balancing.
    #[serde(default)]
    pub groups: crate::balance::GroupsConfig,
    /// Prometheus metrics.
    #[serde(default)]
    pub metrics: crate::metrics::MetricsConfig,
    /// Integrated proxy limbo.
    #[serde(default)]
    pub limbo: crate::limbo::LimboConfig,
    /// Bedrock players via Geyser + Floodgate.
    #[serde(default)]
    pub floodgate: crate::floodgate::FloodgateConfig,
    /// Integrated proxy-level anti-cheat.
    #[serde(default)]
    pub anticheat: AntiCheatConfig,
    /// Integrated proxy-level `/vanish`.
    #[serde(default)]
    pub vanish: crate::vanish::VanishConfig,
    /// Crash reports and diagnostic bundles.
    #[serde(default)]
    pub diagnostics: crate::crash::DiagnosticsConfig,
    /// The favicon as a data URL, read from `favicon` when loading.
    #[serde(skip)]
    pub favicon_data: Option<String>,
}

fn yes() -> bool {
    true
}

fn default_plugins_dir() -> String {
    "plugins".into()
}

fn default_read_timeout_secs() -> u64 {
    30
}

fn template() -> String {
    let secret: String = rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(24)
        .map(char::from)
        .collect();
    format!(
        r#"# Sweep proxy configuration

# Address and port players connect to.
bind = "0.0.0.0:25565"

# Server list message. "&" color codes are supported.
motd = "&3A Sweep proxy"
# Maximum number of concurrent players (0 or negative disables enforcement).
# Players with `sweep.bypass.max_players` can join even when full.
max_players = 500

# Authenticate players with Mojang. Keep this on unless you know what you are doing.
online_mode = true
# Ask Mojang's session server to reject players whose IP does not match their login IP.
prevent_proxy_connections = false
# When true, a duplicate login kicks the existing online session instead of rejecting the new one.
kick_existing_player = false

# Packets at least this many bytes are compressed. -1 disables compression.
compression_threshold = 256

# How player info (UUID, skin, IP) reaches backend servers:
#   "modern" - Paper: config/paper-global.yml -> proxies.velocity.enabled: true, same secret
#   "legacy" - Spigot/Paper: spigot.yml -> settings.bungeecord: true
#   "none"   - backends just see offline-mode players
# Backends must run with online-mode=false in all cases.
forwarding = "modern"
forwarding_secret = "{secret}"

# Switch servers without a loading screen, like a teleport.
# Only works between servers with the same Minecraft version and datapacks; otherwise
# Sweep falls back to the normal switch (with the loading screen) automatically.
seamless_switch = true

# Read the real player IP from a PROXY protocol header (v1 or v2), as sent by
# TCPShield, HAProxy, nginx or cloud load balancers. When `proxy_protocol_trusted`
# is empty, every connection must send a PROXY header; when non-empty, only
# connections from matching IPs/CIDRs are parsed for PROXY headers while others
# (e.g. local Geyser) connect as plain TCP.
proxy_protocol = false
proxy_protocol_trusted = []

# Answer the BungeeCord plugin messaging channel, used by server selector and hub
# plugins on the backends (Connect, PlayerCount, GetServers, ...).
bungee_plugin_channel = true

# Accept clients transferred from another proxy or a restarting Sweep instance (1.20.5+).
accept_transfers = true

# Folder with .wasm plugins (see docs/plugins.md), relative to this file.
plugins_dir = "plugins"

# Watch the plugins folder every 2 seconds and reload changed or new .wasm files
# automatically (useful during plugin development).
plugins_auto_reload = false

# Idle read timeout in seconds for active Play connections (0 disables).
read_timeout_secs = 30

# Optional Unix domain socket for headless local control (`sweep ctl <command>`).
# control_socket = "sweep.sock"

# Optional 64x64 PNG shown in the server list.
# favicon = "server-icon.png"

# Pass through backend server list ping metadata (respecting forced_hosts -> try):
#   "disabled"    - use Sweep's own motd, favicon and player counts (default)
#   "description" - pass through the target backend's MOTD/description
#   "all"         - pass through description, favicon, players/sample and version
ping_passthrough = "disabled"

# Servers tried in order when a player joins or is kicked.
try = ["lobby"]

[servers]
lobby = "127.0.0.1:30066"
survival = "127.0.0.1:30067"

# Send players straight to a server depending on the address they joined with.
# Wildcard subdomains like "*.example.com" are supported (exact matches win).
# If those servers are down, players go to the `try` list instead.
[forced_hosts]
# "survival.example.com" = ["survival"]
# "*.example.com" = ["lobby"]

# Server groups: a group name works anywhere a server name does (try, forced_hosts,
# /server), and Sweep picks one of its servers that is online.
# strategy: "least-players" (default), "random" or "first".
[groups]
strategy = "least-players"
# lobbies = ["lobby", "lobby2"]

# Login protection. 0 disables a check.
[limits]
connections_per_ip_per_sec = 5
logins_per_ip_per_min = 10
logins_per_sec = 50
max_connections_per_ip = 8
login_timeout_secs = 30
# Max queued outbound bytes per client (and per backend) before disconnecting a stalled peer (0 disables).
client_send_buffer_bytes = 8388608
# IPs or CIDR ranges that bypass limits (e.g. ["127.0.0.1", "10.0.0.0/8", "::1"]).
exempt = []

# Backend connection and idle timeouts in milliseconds (0 disables).
[timeouts]
backend_login_ms = 10000
backend_idle_ms = 30000

# Prometheus metrics at http://<bind>/metrics. Keep it private.
[metrics]
enabled = false
bind = "127.0.0.1:9225"

# Integrated virtual limbo (no backend needed once a protocol's registries are captured).
[limbo]
enabled = false
name = "limbo"
gamemode = "spectator"
x = 0.5
y = 100.0
z = 0.5
yaw = 0.0
pitch = 0.0
fallback = false
join_when_down = false
probe = true
listed = false
reconnect = true
reconnect_delay_ms = 250

# Permissions are stored in LuckPerms' database format. Point this at the same
# database as LuckPerms on your backends to share ranks across the whole network.
[permissions]
storage = "sqlite:luckperms-sqlite.db"     # or "mysql://user:password@host:3306/luckperms"
table_prefix = "luckperms_"
sync_interval_secs = 30

# Bedrock players connecting through Geyser with auth-type: floodgate.
[floodgate]
enabled = false
key_file = "key.pem"
username_prefix = "."
replace_spaces = true
send_floodgate_data = false

# Integrated lightweight proxy-level anti-cheat.
[anticheat]
enabled = false
action = "alert"
setback = true
kick_message = "&cKicked for unfair advantage (<check>)"
vl_kick = 15
vl_decay_secs = 60
punish_commands = []
punish_cooldown_secs = 30
alert_cooldown_ms = 1000
alert_format = "&8[&cAC&8] &e<player> &7flagged &c<check> &8(VL <vl><count>) &7<detail>"
log_file = "logs/anticheat.log"
ignore_bedrock = true
bypass_permission = "sweep.anticheat.bypass"
alert_permission = "sweep.anticheat.alerts"
bad_packets = true
fly = true
nofall = true
speed = true
max_horizontal_speed = 0.95
click_tp = true
max_teleport_distance = 4.0
blink = true
timer = true
max_packets_per_sec = 26
high_jump = true
step = true
spider = true
phase = true
velocity = true
reach = true
max_reach = 3.4
killaura = true
hitboxes = true
world_tracking = true
badpackets_slot = true
badpackets_action = true
invalid_interact = true
inventory = true
aim = true
autoclicker = true
max_cps = 20
noswing = true
multi_interact = true
elytra = true
vehicle = true
fastbreak = true
nuker = true
block_reach = true
wallinteract = true
fastplace = true
scaffold = true
# Optional per-check overrides:
# [anticheat.checks.speed]
# vl_alert = 2
# vl_setback = 2
# punish_vl = 20
# weight = 1.0

# Integrated proxy-level /vanish (hides vanished players from viewers lacking sweep.vanish.see).
[vanish]
enabled = true
auto_vanish_permission = "sweep.vanish.auto"
actionbar = "&7You are vanished"
storage_file = "vanish.json"

# Crash reports and on-demand diagnostic bundles (`report` / `/sweep report`).
[diagnostics]
crash_dir = "crash-reports"
include_player_names = false

# WebAssembly plugin runtime isolation and queue settings.
[plugins]
event_timeout_ms = 500
queue_capacity = 4096
"#
    )
}

impl Config {
    /// Loads the config, writing the default one first if the file does not exist.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        if !path.exists() {
            std::fs::write(path, template())
                .with_context(|| format!("writing {}", path.display()))?;
            tracing::info!("created default config at {}", path.display());
        }
        Self::load(path)
    }

    /// Reads, checks and prepares the config (also used at startup).
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut cfg: Config =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        cfg.prepare(path.parent().unwrap_or(Path::new(".")))?;
        Ok(cfg)
    }

    /// Reads, checks and prepares the config for live reload, keeping `old_floodgate_key`
    /// and logging an error if reloading the Floodgate key fails.
    pub fn load_for_reload(
        path: &Path,
        old_floodgate_key: Option<&crate::floodgate::FloodgateKey>,
    ) -> Result<(Self, Vec<String>)> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut cfg: Config =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        let dir = path.parent().unwrap_or(Path::new("."));
        let mut warnings = Vec::new();
        if cfg.floodgate.enabled {
            match crate::floodgate::load_key(dir, &cfg.floodgate.key_file) {
                Ok(key) => cfg.floodgate.key = Some(key),
                Err(e) => {
                    if let Some(old) = old_floodgate_key {
                        tracing::error!("floodgate key reload failed, keeping previous key: {e:#}");
                        warnings.push(
                            "floodgate key reload failed, keeping previous key (see log)".into(),
                        );
                        cfg.floodgate.key = Some(old.clone());
                    } else {
                        return Err(e);
                    }
                }
            }
        }
        cfg.prepare_common(dir)?;
        Ok((cfg, warnings))
    }

    /// Validates the config, normalizes forced hosts, loads the Floodgate key and reads the
    /// favicon (relative paths are resolved against `dir`).
    pub fn prepare(&mut self, dir: &Path) -> Result<()> {
        if self.floodgate.enabled {
            if self.floodgate.key.is_none() {
                self.floodgate.key =
                    Some(crate::floodgate::load_key(dir, &self.floodgate.key_file)?);
            }
        } else {
            self.floodgate.key = None;
        }
        self.prepare_common(dir)
    }

    fn prepare_common(&mut self, dir: &Path) -> Result<()> {
        self.validate()?;
        self.proxy_protocol_trusted_cidrs = self
            .proxy_protocol_trusted
            .iter()
            .map(|entry| {
                crate::limits::Cidr::parse(entry).map_err(|err| {
                    anyhow::anyhow!("invalid proxy_protocol_trusted entry '{entry}': {err}")
                })
            })
            .collect::<Result<Vec<_>>>()?;
        self.forced_hosts = std::mem::take(&mut self.forced_hosts)
            .into_iter()
            .map(|(host, servers)| (normalize_host(&host), servers))
            .collect();
        self.favicon_data = match &self.favicon {
            Some(file) => {
                let path = dir.join(file);
                let png = std::fs::read(&path)
                    .with_context(|| format!("reading favicon {}", path.display()))?;
                Some(format!(
                    "data:image/png;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(png)
                ))
            }
            None => None,
        };
        Ok(())
    }

    /// Returns `true` if a connection from `peer_ip` should be parsed for a PROXY protocol header.
    pub fn expects_proxy_protocol(&self, peer_ip: std::net::IpAddr) -> bool {
        if !self.proxy_protocol {
            return false;
        }
        if self.proxy_protocol_trusted.is_empty() {
            return true;
        }
        if !self.proxy_protocol_trusted_cidrs.is_empty() {
            return self
                .proxy_protocol_trusted_cidrs
                .iter()
                .any(|cidr| cidr.matches(peer_ip));
        }
        self.proxy_protocol_trusted
            .iter()
            .filter_map(|entry| crate::limits::Cidr::parse(entry).ok())
            .any(|cidr| cidr.matches(peer_ip))
    }

    /// Matching forced-host server list for `host` (exact match takes precedence over
    /// wildcard subdomains like `*.example.com`, case-insensitive).
    pub fn forced_host_servers(&self, host: &str) -> Option<&[String]> {
        let normalized = normalize_host(host);
        if let Some(servers) = self.forced_hosts.get(&normalized) {
            return Some(servers.as_slice());
        }
        let mut rest = normalized.as_str();
        while let Some((label, parent)) = rest.split_once('.') {
            if label.is_empty() || parent.is_empty() {
                break;
            }
            let pattern = format!("*.{parent}");
            if let Some(servers) = self.forced_hosts.get(&pattern) {
                return Some(servers.as_slice());
            }
            rest = parent;
        }
        None
    }

    /// Servers to try for a player who joined with `host`: its forced hosts, then `try`.
    pub fn servers_for(&self, host: &str) -> Vec<String> {
        let mut list = self
            .forced_host_servers(host)
            .map(<[String]>::to_vec)
            .unwrap_or_default();
        for name in &self.try_servers {
            if !list.contains(name) {
                list.push(name.clone());
            }
        }
        list
    }

    /// Returns `true` if `name` is a configured server or group.
    pub fn has_target(&self, name: &str) -> bool {
        self.servers.contains_key(name) || crate::balance::is_group(&self.groups, name)
    }

    fn validate(&self) -> Result<()> {
        if self.servers.is_empty() {
            bail!("no servers configured");
        }
        crate::balance::validate(&self.groups, &self.servers)?;
        if self.try_servers.is_empty() {
            bail!("`try` must list at least one server");
        }
        for name in &self.try_servers {
            if !self.has_target(name) {
                bail!("`try` lists unknown server '{name}'");
            }
        }
        for (name, addr) in &self.servers {
            if addr
                .rsplit_once(':')
                .and_then(|(_, p)| p.parse::<u16>().ok())
                .is_none()
            {
                bail!("server '{name}' address '{addr}' must be host:port");
            }
        }
        for (host, names) in &self.forced_hosts {
            if names.is_empty() {
                bail!("forced host '{host}' lists no servers");
            }
            for name in names {
                if !self.has_target(name) {
                    bail!("forced host '{host}' lists unknown server '{name}'");
                }
            }
        }
        for entry in &self.proxy_protocol_trusted {
            if let Err(err) = crate::limits::Cidr::parse(entry) {
                bail!("invalid proxy_protocol_trusted entry '{entry}': {err}");
            }
        }
        if self.forwarding == Forwarding::Modern && self.forwarding_secret.is_empty() {
            bail!("modern forwarding needs a forwarding_secret");
        }
        if self.limbo.name.is_empty() {
            bail!("limbo.name must not be empty");
        }
        if self.servers.contains_key(&self.limbo.name) {
            bail!(
                "limbo.name '{}' clashes with a configured server",
                self.limbo.name
            );
        }
        if crate::balance::is_group(&self.groups, &self.limbo.name) {
            bail!(
                "limbo.name '{}' clashes with a configured group",
                self.limbo.name
            );
        }
        if !self.limbo.x.is_finite()
            || !self.limbo.y.is_finite()
            || !self.limbo.z.is_finite()
            || !self.limbo.yaw.is_finite()
            || !self.limbo.pitch.is_finite()
        {
            bail!("limbo coordinates and orientation must be finite numbers");
        }
        if self.diagnostics.crash_dir.trim().is_empty() {
            bail!("diagnostics.crash_dir must not be empty");
        }
        self.anticheat.validate()?;
        if self.plugins.event_timeout_ms == 0 {
            bail!("plugins.event_timeout_ms must be greater than 0");
        }
        if self.plugins.queue_capacity == 0 {
            bail!("plugins.queue_capacity must be greater than 0");
        }
        Ok(())
    }

    pub fn motd_text(&self) -> String {
        self.motd.replace('&', "§")
    }
}

/// The address a client joined with, as used for forced hosts: without Forge/FML
/// markers (everything after a NUL), the trailing dot of a FQDN, or upper case.
pub fn normalize_host(raw: &str) -> String {
    let host = raw.split('\0').next().unwrap_or_default();
    host.trim_end_matches('.').to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_parses() {
        let cfg: Config = toml::from_str(&template()).unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.forwarding, Forwarding::Modern);
        assert_eq!(cfg.servers.len(), 2);
        assert!(cfg.forced_hosts.is_empty());
        assert!(!cfg.proxy_protocol);
        assert!(cfg.proxy_protocol_trusted.is_empty());
        assert!(!cfg.prevent_proxy_connections);
        assert!(!cfg.kick_existing_player);
        assert!(cfg.accept_transfers);
        assert_eq!(cfg.ping_passthrough, PingPassthrough::Disabled);
        assert_eq!(cfg.timeouts.backend_login_ms, 10_000);
        assert_eq!(cfg.timeouts.backend_idle_ms, 30_000);
        assert_eq!(cfg.limits.client_send_buffer_bytes, 8 * 1024 * 1024);
    }

    #[test]
    fn hosts_are_normalized() {
        assert_eq!(
            normalize_host("Survival.Example.com."),
            "survival.example.com"
        );
        assert_eq!(
            normalize_host("play.example.com\0FML3\0"),
            "play.example.com"
        );
    }

    #[test]
    fn forced_hosts_come_before_try() {
        let mut cfg: Config = toml::from_str(&template()).unwrap();
        cfg.forced_hosts
            .insert("SURVIVAL.example.com".into(), vec!["survival".into()]);
        cfg.prepare(Path::new(".")).unwrap();
        assert_eq!(
            cfg.servers_for("survival.example.com"),
            ["survival", "lobby"]
        );
        assert_eq!(cfg.servers_for("other.example.com"), ["lobby"]);
        cfg.forced_hosts.insert("x".into(), vec!["nope".into()]);
        assert!(cfg.prepare(Path::new(".")).is_err());
    }

    #[test]
    fn wildcard_forced_hosts_matching() {
        let mut cfg: Config = toml::from_str(&template()).unwrap();
        cfg.servers.insert("vip".into(), "127.0.0.1:30068".into());
        cfg.servers.insert("eu".into(), "127.0.0.1:30069".into());
        cfg.forced_hosts
            .insert("*.Example.COM.".into(), vec!["survival".into()]);
        cfg.forced_hosts
            .insert("*.eu.example.com".into(), vec!["eu".into()]);
        cfg.forced_hosts
            .insert("VIP.example.com".into(), vec!["vip".into()]);
        cfg.prepare(Path::new(".")).unwrap();

        // Exact match takes precedence over wildcard (case-insensitive).
        assert_eq!(cfg.servers_for("vip.example.com"), ["vip", "lobby"]);
        assert_eq!(cfg.servers_for("VIP.EXAMPLE.COM."), ["vip", "lobby"]);

        // Single-level and multi-level subdomains match wildcard.
        assert_eq!(cfg.servers_for("play.example.com"), ["survival", "lobby"]);
        assert_eq!(cfg.servers_for("PLAY.EXAMPLE.COM"), ["survival", "lobby"]);
        assert_eq!(cfg.servers_for("a.b.example.com"), ["survival", "lobby"]);

        // More specific wildcard wins over broader wildcard.
        assert_eq!(cfg.servers_for("s1.eu.example.com"), ["eu", "lobby"]);

        // Apex domain, suffix-only, and empty label do not match `*.example.com`.
        assert_eq!(cfg.servers_for("example.com"), ["lobby"]);
        assert_eq!(cfg.servers_for("notexample.com"), ["lobby"]);
        assert_eq!(cfg.servers_for(".example.com"), ["lobby"]);
    }

    #[test]
    fn proxy_protocol_trusted_matching_and_validation() {
        let mut cfg: Config = toml::from_str(&template()).unwrap();
        let loopback: std::net::IpAddr = "127.0.0.1".parse().unwrap();
        let trusted_ip: std::net::IpAddr = "10.20.30.40".parse().unwrap();
        let mapped_trusted: std::net::IpAddr = "::ffff:10.20.30.40".parse().unwrap();
        let v6_trusted: std::net::IpAddr = "2001:db8::42".parse().unwrap();

        // Disabled globally.
        assert!(!cfg.expects_proxy_protocol(loopback));
        assert!(!cfg.expects_proxy_protocol(trusted_ip));

        // Enabled with empty trusted list => all peers expected to send PROXY header.
        cfg.proxy_protocol = true;
        cfg.prepare(Path::new(".")).unwrap();
        assert!(cfg.expects_proxy_protocol(loopback));
        assert!(cfg.expects_proxy_protocol(trusted_ip));

        // Enabled with trusted CIDRs => only matching peers parsed for PROXY header.
        cfg.proxy_protocol_trusted = vec!["10.0.0.0/8".into(), "2001:db8::/32".into()];
        cfg.prepare(Path::new(".")).unwrap();
        assert!(!cfg.expects_proxy_protocol(loopback));
        assert!(cfg.expects_proxy_protocol(trusted_ip));
        assert!(cfg.expects_proxy_protocol(mapped_trusted));
        assert!(cfg.expects_proxy_protocol(v6_trusted));

        // Invalid CIDR entry fails config validation.
        cfg.proxy_protocol_trusted = vec!["not-a-cidr/99".into()];
        assert!(cfg.prepare(Path::new(".")).is_err());
    }

    #[test]
    fn ping_passthrough_and_limbo_reconnect_parse() {
        let base = template();
        let cfg: Config = toml::from_str(&base).unwrap();
        assert_eq!(cfg.ping_passthrough, PingPassthrough::Disabled);
        assert!(cfg.limbo.reconnect);
        assert_eq!(cfg.limbo.reconnect_delay_ms, 250);

        let desc_toml = base.replace(
            r#"ping_passthrough = "disabled""#,
            r#"ping_passthrough = "description""#,
        );
        let cfg: Config = toml::from_str(&desc_toml).unwrap();
        assert_eq!(cfg.ping_passthrough, PingPassthrough::Description);

        let all_toml = base
            .replace(
                r#"ping_passthrough = "disabled""#,
                r#"ping_passthrough = "all""#,
            )
            .replace("reconnect = true", "reconnect = false")
            .replace("reconnect_delay_ms = 250", "reconnect_delay_ms = 500");
        let cfg: Config = toml::from_str(&all_toml).unwrap();
        assert_eq!(cfg.ping_passthrough, PingPassthrough::All);
        assert!(!cfg.limbo.reconnect);
        assert_eq!(cfg.limbo.reconnect_delay_ms, 500);

        let bad_toml = base.replace(
            r#"ping_passthrough = "disabled""#,
            r#"ping_passthrough = "invalid""#,
        );
        assert!(toml::from_str::<Config>(&bad_toml).is_err());
    }
}
