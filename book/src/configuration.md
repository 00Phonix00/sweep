# Configuration

Sweep reads its configuration from `sweep.toml` (or the file path passed on the command line). If the file does not exist at startup, Sweep writes the default commented template with a fresh random `forwarding_secret`.

All settings except `bind` can be reloaded at runtime with the `reload` console command. Unknown fields in `sweep.toml` are rejected when loading.

## Default Template

```toml
# Sweep proxy configuration

# Address and port players connect to.
bind = "0.0.0.0:25565"

# Server list message. "&" color codes are supported.
motd = "&3A Sweep proxy"
max_players = 500

# Authenticate players with Mojang. Keep this on unless you know what you are doing.
online_mode = true

# Packets at least this many bytes are compressed. -1 disables compression.
compression_threshold = 256

# How player info (UUID, skin, IP) reaches backend servers:
#   "modern" - Paper: config/paper-global.yml -> proxies.velocity.enabled: true, same secret
#   "legacy" - Spigot/Paper: spigot.yml -> settings.bungeecord: true
#   "none"   - backends just see offline-mode players
# Backends must run with online-mode=false in all cases.
forwarding = "modern"
forwarding_secret = "..."

# Switch servers without a loading screen, like a teleport.
# Only works between servers with the same Minecraft version and datapacks; otherwise
# Sweep falls back to the normal switch (with the loading screen) automatically.
seamless_switch = true

# Read the real player IP from a PROXY protocol header (v1 or v2), as sent by
# TCPShield, HAProxy, nginx or cloud load balancers. Only enable this when every
# connection comes through such a proxy: otherwise anyone could fake their IP.
proxy_protocol = false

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

# Optional 64x64 PNG shown in the server list.
# favicon = "server-icon.png"

# Servers tried in order when a player joins or is kicked.
try = ["lobby"]

[servers]
lobby = "127.0.0.1:30066"
survival = "127.0.0.1:30067"

# Send players straight to a server depending on the address they joined with.
# If those servers are down, players go to the `try` list instead.
[forced_hosts]
# "survival.example.com" = ["survival"]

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
# IPs or CIDR ranges that bypass limits (e.g. ["127.0.0.1", "10.0.0.0/8", "::1"]).
exempt = []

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
```

## Top-Level Options

| Option | Default | Description |
| --- | --- | --- |
| `bind` | `"0.0.0.0:25565"` | TCP address and port Sweep listens on. Changing this requires a restart. |
| `motd` | `"&3A Sweep proxy"` | Message of the day shown in the multiplayer server list. Supports `&` color codes. |
| `max_players` | `500` | Maximum player count advertised in the server list status response. |
| `online_mode` | `true` | Authenticate joining players with Mojang. |
| `compression_threshold` | `256` | Compress packets at least this many bytes long. Set to `-1` to disable compression. |
| `forwarding` | `"modern"` | Player-info forwarding mode: `"modern"`, `"legacy"`, or `"none"`. |
| `forwarding_secret` | random 24-char string | Shared HMAC secret used when `forwarding = "modern"`. Must be non-empty for modern forwarding. |
| `seamless_switch` | `true` (if omitted: `false`) | Switch between compatible servers without a loading screen. |
| `proxy_protocol` | `false` | Expect a PROXY protocol v1 or v2 header on every incoming TCP connection. |
| `bungee_plugin_channel` | `true` | Answer the BungeeCord plugin messaging channel, used by server selector and hub plugins on the backends (`Connect`, `PlayerCount`, `GetServers`, ...). |
| `accept_transfers` | `true` | Accept clients transferred from another proxy or a restarting Sweep instance (1.20.5+). |
| `plugins_dir` | `"plugins"` | Directory containing `.wasm` plugin files, resolved relative to `sweep.toml`. |
| `plugins_auto_reload` | `false` | Check `plugins_dir` every 2 seconds and hot-reload changed `.wasm` files (and load new ones). Meant for plugin development. |
| `favicon` | unset | Optional path to a 64x64 PNG file, resolved relative to `sweep.toml`, shown in the server list. |
| `try` | `["lobby"]` | Ordered list of servers tried when a player joins or is kicked from a backend. Must contain at least one known server. |

## `[servers]`

Maps each backend server name to its `"host:port"` address. At least one server must be configured, and every entry must include a valid port.

```toml
[servers]
lobby = "127.0.0.1:30066"
survival = "127.0.0.1:30067"
```

## `[forced_hosts]`

Maps a hostname a player connects with to a list of servers to try before `try`. Hostnames are matched case-insensitively with any trailing dot and Forge/FML markers stripped. Every listed server must exist in `[servers]`.

```toml
[forced_hosts]
"survival.example.com" = ["survival"]
```

## `[groups]`

Defines server groups for load balancing. A group name works anywhere a server name does (`try`, `forced_hosts`, `/server`), and Sweep picks one of its servers that is online.

- `strategy`: `"least-players"` (default), `"random"`, or `"first"`.
- `<group_name> = ["server1", "server2"]`: list of backend servers belonging to the group.

## `[limits]`

Login protection settings. Setting any check to `0` disables that check.

| Option | Default |
| --- | --- |
| `connections_per_ip_per_sec` | `5` |
| `logins_per_ip_per_min` | `10` |
| `logins_per_sec` | `50` |
| `max_connections_per_ip` | `8` |
| `login_timeout_secs` | `30` |
| `exempt` | `[]` |

## `[metrics]`

Exposes Prometheus metrics at `http://<bind>/metrics`. Keep the metrics endpoint private.

| Option | Default | Description |
| --- | --- | --- |
| `enabled` | `false` | Enable the Prometheus metrics HTTP endpoint. |
| `bind` | `"127.0.0.1:9225"` | Address and port for the metrics HTTP listener. |

## `[permissions]`

Configures LuckPerms-compatible SQL permission storage.

| Option | Default | Description |
| --- | --- | --- |
| `storage` | `"sqlite:luckperms-sqlite.db"` | SQLite path (relative to `sweep.toml`, created if missing) or a MySQL/MariaDB URL such as `"mysql://user:password@host:3306/luckperms"`. |
| `table_prefix` | `"luckperms_"` | Table name prefix shared with LuckPerms. |
| `sync_interval_secs` | `30` | Interval in seconds at which Sweep re-reads groups and online players from the database. |

## `[limbo]`

Configures Sweep's built-in virtual limbo (see [Integrated Limbo](./limbo.md)).

| Option | Default | Description |
| --- | --- | --- |
| `enabled` | `false` | Enable the integrated limbo (also activates automatically when any enabled plugin sets `"limbo": true`). |
| `name` | `"limbo"` | Server name used by `/server`, `/send`, and plugins. Must not clash with `[servers]` or `[groups]`. |
| `gamemode` | `"spectator"` | Game mode in limbo: `"spectator"`, `"adventure"`, `"survival"`, or `"creative"`. |
| `x`, `y`, `z` | `0.5`, `100.0`, `0.5` | Spawn coordinates in limbo. |
| `yaw`, `pitch` | `0.0`, `0.0` | Spawn look orientation in limbo. |
| `fallback` | `false` | Move players to limbo instead of disconnecting when kicked or when a backend goes down and no other server is reachable. |
| `join_when_down` | `false` | Send joining players to limbo instead of refusing them when all `try` servers are down. |
| `probe` | `true` | At startup and `reload`, connect to backends as `SweepLimbo` once per missing protocol to capture registries. |
| `listed` | `false` | Show the limbo in `/server` and `/server` tab completion. |

## `[floodgate]`

Configures Bedrock player logins through Geyser with `auth-type: floodgate` (see [Bedrock (Geyser + Floodgate)](./bedrock.md)).

| Option | Default | Description |
| --- | --- | --- |
| `enabled` | `false` | Parse and verify Floodgate handshake tokens. |
| `key_file` | `"key.pem"` | Path to Floodgate's 16-byte AES key, resolved relative to `sweep.toml`. |
| `username_prefix` | `"."` | Prefix prepended to unlinked Bedrock gamertags. |
| `replace_spaces` | `true` | Replace spaces with `_` in derived Bedrock usernames. |
| `send_floodgate_data` | `false` | Re-encrypt and append Floodgate data to backend handshakes (for backends running Floodgate with the same key). |
