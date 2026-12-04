//! Configuration types and embedded default TOML for the `antivpn` plugin.

use serde::Deserialize;

pub const DEFAULT_HOLD_MS: u64 = 4000;
pub const MAX_HOLD_MS: u64 = 10_000;
pub const DEFAULT_CACHE_HOURS: u64 = 24;
pub const DEFAULT_CACHE_MAX: usize = 2000;

const DEFAULT_KICK_MESSAGE: &str = "&cVPNs and proxies are not allowed on this network.";
const DEFAULT_COUNTRY_MESSAGE: &str =
    "&cConnections from your country are not allowed on this network.";

/// Default `plugins/antivpn.toml` written by Sweep on first run.
pub const DEFAULT_CONFIG_TOML: &str = r##"# Sweep anti-VPN plugin configuration (plugins/antivpn.toml).
# Reload changes in-game or from the console with `/antivpn reload` (requires `antivpn.admin`).
#
# Privacy note: uncached public player IPs are sent to the configured lookup provider
# during login checks and `/antivpn check` commands.

# Lookup provider:
# - "proxycheck": uses https://proxycheck.io/v2/<ip>?vpn=1&asn=1 (1,000 free queries/day
#   without an API key, or more with `api_key` set below).
# - "ip-api": uses http://ip-api.com/json/<ip>?fields=status,message,proxy,hosting,countryCode
#   (note: the free tier of ip-api.com is HTTP-only and rate-limited to 45 requests/minute).
provider = "proxycheck"

# Optional API key for proxycheck.io (leave empty for the free tier without a key).
api_key = ""

# Block VPN, Tor, and proxy connections.
block_vpn = true

# Block datacenter / cloud hosting IPs.
block_hosting = true

# Messages shown when a player is denied at login (supports `&` color codes).
kick_message = "&cVPNs and proxies are not allowed on this network."
country_message = "&cConnections from your country are not allowed on this network."

# How long (in milliseconds, max 10000) to hold a login while waiting for a lookup.
# If the provider times out or errors, logins fail open (allowed) so players are not locked out.
hold_ms = 4000

# How long lookup results stay cached in `plugins/antivpn.data.json` (0 disables caching).
cache_hours = 24

# Maximum number of cached IP entries before the oldest entries are evicted.
cache_max = 2000

# Send an alert to online players with the `antivpn.alerts` permission when someone is blocked.
alerts = true

# Optional country filtering using ISO 3166-1 alpha-2 country codes (for example "US", "DE").
# mode = "off" | "allow" | "deny"
[countries]
mode = "off"
list = []

# Static whitelist entries (never checked or blocked).
# Dynamic additions via `/antivpn whitelist add|remove` are stored in `plugins/antivpn.data.json`.
# Players with the `antivpn.bypass` permission also bypass checks automatically.
[whitelist]
players = []
ips = []
"##;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Provider {
    #[default]
    Proxycheck,
    IpApi,
}

impl Provider {
    pub const fn as_str(self) -> &'static str {
        match self {
            Provider::Proxycheck => "proxycheck",
            Provider::IpApi => "ip-api",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CountryMode {
    #[default]
    Off,
    Allow,
    Deny,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CountriesConfig {
    pub mode: CountryMode,
    pub list: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct WhitelistConfig {
    pub players: Vec<String>,
    pub ips: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Config {
    pub provider: Provider,
    pub api_key: String,
    pub block_vpn: bool,
    pub block_hosting: bool,
    pub kick_message: String,
    pub country_message: String,
    pub hold_ms: u64,
    pub cache_hours: u64,
    pub cache_max: usize,
    pub alerts: bool,
    pub countries: CountriesConfig,
    pub whitelist: WhitelistConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            provider: Provider::default(),
            api_key: String::new(),
            block_vpn: true,
            block_hosting: true,
            kick_message: DEFAULT_KICK_MESSAGE.to_owned(),
            country_message: DEFAULT_COUNTRY_MESSAGE.to_owned(),
            hold_ms: DEFAULT_HOLD_MS,
            cache_hours: DEFAULT_CACHE_HOURS,
            cache_max: DEFAULT_CACHE_MAX,
            alerts: true,
            countries: CountriesConfig::default(),
            whitelist: WhitelistConfig::default(),
        }
    }
}

impl Config {
    /// Clamps `hold_ms` to Sweep's allowed `1..=10000` range.
    pub fn clamped_hold_ms(&self) -> u64 {
        self.hold_ms.clamp(1, MAX_HOLD_MS)
    }

    /// Returns an HTTP timeout in milliseconds aligned with `hold_ms` for login checks.
    pub fn login_http_timeout_ms(&self) -> u64 {
        self.clamped_hold_ms().saturating_sub(150).max(500)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_values_match_documented_defaults() {
        let cfg = Config::default();
        assert_eq!(cfg.provider, Provider::Proxycheck);
        assert_eq!(cfg.api_key, "");
        assert!(cfg.block_vpn);
        assert!(cfg.block_hosting);
        assert_eq!(cfg.hold_ms, 4000);
        assert_eq!(cfg.cache_hours, 24);
        assert_eq!(cfg.cache_max, 2000);
        assert!(cfg.alerts);
        assert_eq!(cfg.countries.mode, CountryMode::Off);
        assert!(cfg.countries.list.is_empty());
        assert!(cfg.whitelist.players.is_empty());
        assert!(cfg.whitelist.ips.is_empty());
    }

    #[test]
    fn hold_ms_clamps_within_sweep_limits() {
        assert_eq!(
            Config {
                hold_ms: 0,
                ..Default::default()
            }
            .clamped_hold_ms(),
            1
        );
        assert_eq!(
            Config {
                hold_ms: 25_000,
                ..Default::default()
            }
            .clamped_hold_ms(),
            10_000
        );
        let default_cfg = Config::default();
        assert_eq!(default_cfg.clamped_hold_ms(), 4000);
        assert_eq!(default_cfg.login_http_timeout_ms(), 3850);
    }
}
