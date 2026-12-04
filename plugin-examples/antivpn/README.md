# antivpn

Sweep plugin (API 1.3) that blocks VPNs, proxies, datacenter/hosting IPs, and optionally restricted countries during login without stalling Sweep's network threads.

## Features

- **Async login holds:** answers `login` with `{"hold": hold_ms}` on a cache miss, starts an asynchronous HTTP lookup (`proxycheck.io` or `ip-api.com`), and finishes with `login_decision`.
- **Fail-open safety:** network errors, timeouts, rate limits, and malformed responses allow the login and log a warning once per error kind so an upstream outage never locks players out.
- **Persistent bounded cache:** stores lookup results per IP in `plugins/antivpn.data.json` (`cache_hours`, `cache_max`) and evicts the oldest entries when full.
- **Local and bypass skips:** immediately allows loopback, private (RFC 1918), link-local, CGNAT (`100.64.0.0/10`), and multicast/unspecified IPs, as well as whitelisted players/UUIDs, IP/CIDR ranges (IPv4 and IPv6), and holders of `antivpn.bypass`.
- **Country filtering:** optional `allow` or `deny` country code lists (`[countries]`).
- **Staff alerts:** notifies online players holding `antivpn.alerts` when a connection is blocked.
- **Admin commands:** live `/antivpn check`, dynamic `/antivpn whitelist add|remove`, `/antivpn reload`, and `/antivpn stats` with tab completion.

## Privacy Note

When a player connects from a public, non-whitelisted IP that is not already in the local cache, `antivpn` sends that IP address to the configured third-party lookup provider (`proxycheck.io` over HTTPS, or `ip-api.com` over HTTP on its free tier). Local/private ranges, bypassed players, and cached IPs are not sent. Review the chosen provider's privacy policy and terms of service before enabling in production.

## Install

1. Copy `plugin-antivpn.wasm` (or build from source below and copy `target/wasm32-unknown-unknown/release/antivpn.wasm`) into Sweep's `plugins/` folder next to `sweep.toml`.
2. Start Sweep. On the first login or `/antivpn` command, Sweep creates `plugins/antivpn.toml` with the default configuration below if it does not exist.

### Build from source

```sh
cargo build --release --target wasm32-unknown-unknown
```

## Permissions

| Permission | Purpose |
| --- | --- |
| `antivpn.admin` | Required in-game to run `/antivpn` commands (the Sweep console always has access). |
| `antivpn.bypass` | Skips VPN/hosting/country checks for the player during login. |
| `antivpn.alerts` | Receives live chat alerts when `alerts = true` and a player is blocked. |

## Commands

- `/antivpn check <ip|player>` — checks an IP address or online player (uses the cache if fresh, otherwise runs a fresh lookup and sends the result when the response arrives).
- `/antivpn whitelist add <player|ip>` — adds a player name, UUID, single IP, or IPv4/IPv6 CIDR to the persistent dynamic whitelist (`plugins/antivpn.data.json`).
- `/antivpn whitelist remove <player|ip>` — removes an entry from the dynamic whitelist.
- `/antivpn reload` — reloads `plugins/antivpn.toml` and resets rate-limited error warnings.
- `/antivpn stats` — shows checked/blocked counts since startup, cache usage, dynamic whitelist count, and active provider.

## Default Configuration (`plugins/antivpn.toml`)

```toml
# Sweep anti-VPN plugin configuration (plugins/antivpn.toml).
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
```
