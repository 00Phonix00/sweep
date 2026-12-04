# Anti-VPN Plugin

The `antivpn` example plugin (`plugin-examples/antivpn`) uses Sweep's plugin API 1.3 (`http` requests and `login` holds) to block VPNs, proxies, datacenter/hosting IPs, and optionally restricted countries at login time.

## Features

- **Non-blocking login holds:** on an uncached public IP, `antivpn` responds to `login` with `{"hold": hold_ms}`, starts an asynchronous HTTP lookup (`proxycheck.io` or `ip-api.com`), and completes the login via `login_decision` once the `http_response` event arrives.
- **Fail-open resilience:** network timeouts, HTTP errors, rate limits, and malformed provider payloads allow the player to join and log a warning once per error kind, preventing upstream outages from locking out players.
- **Bounded persistent cache:** stores results per IP in `plugins/antivpn.data.json` (`cache_hours`, `cache_max`) and evicts the oldest entries when full. Cached IPs are decided immediately during `login` with no HTTP hold.
- **Local range and whitelist skips:** immediately allows loopback, private (RFC 1918), link-local, CGNAT (`100.64.0.0/10`), and multicast/unspecified addresses, plus whitelisted player names/UUIDs, IPv4/IPv6 single IPs or CIDRs, and players with `antivpn.bypass`.
- **Country filtering:** optional ISO 3166-1 alpha-2 `allow` or `deny` country lists under `[countries]`.
- **Live staff alerts:** sends a chat alert with the player's name, IP, and reason to online players holding `antivpn.alerts`.
- **Admin commands:** `/antivpn check`, `/antivpn whitelist add|remove`, `/antivpn reload`, and `/antivpn stats` with tab completion.

## Privacy Note

For uncached, non-whitelisted public player IPs, `antivpn` sends the connecting player's IP address to the configured external provider (`proxycheck.io` over HTTPS, or `ip-api.com` over plain HTTP on its free tier). Private/local addresses, bypassed players, and cached IPs do not trigger external requests. Review the selected provider's privacy policy and terms before deploying on a public server.

## Installation

1. Copy `plugin-antivpn.wasm` from the release assets (or build `plugin-examples/antivpn` with `cargo build --release --target wasm32-unknown-unknown` and copy `target/wasm32-unknown-unknown/release/antivpn.wasm`) into Sweep's `plugins/` directory next to `sweep.toml`.
2. Start Sweep. On the first login or `/antivpn` command, Sweep writes the default `plugins/antivpn.toml` if it does not already exist.

## Permissions

| Permission | Purpose |
| --- | --- |
| `antivpn.admin` | Required in-game to run `/antivpn` (the Sweep console always has access). |
| `antivpn.bypass` | Allows a player to bypass all VPN, hosting, and country checks during login. |
| `antivpn.alerts` | Receives chat alerts when `alerts = true` and a joining player is blocked. |

## Commands

- `/antivpn check <ip|player>` — checks an IP address or online player. Uses the cache when fresh; otherwise starts an asynchronous lookup and delivers the result to the player (or logs it to the console) when `http_response` arrives.
- `/antivpn whitelist add <player|ip>` — adds a player name, UUID, single IP, or IPv4/IPv6 CIDR to the dynamic whitelist stored in `plugins/antivpn.data.json`.
- `/antivpn whitelist remove <player|ip>` — removes an entry from the dynamic whitelist.
- `/antivpn reload` — reloads `plugins/antivpn.toml` and clears rate-limited warning state. If the file fails to parse, Sweep logs a warning and keeps the previous configuration.
- `/antivpn stats` — displays checked/blocked totals since startup, current cache count vs `cache_max`, dynamic whitelist size, and active provider.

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
