# Configuration

Sweep reads its configuration from `sweep.toml` (or the file path passed on the command line). If the file does not exist at startup, Sweep writes the default commented template with a fresh random `forwarding_secret`.

All settings except `bind` can be reloaded at runtime with the `reload` console command, `/reload` in game (`sweep.command.reload`), or by sending `SIGHUP` on Unix. Unknown fields in `sweep.toml` are rejected when loading. Validate a config file without starting Sweep using `sweep --check [path]`.

## Default Template

```toml
# Sweep proxy configuration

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
forwarding_secret = "..."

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
reach = true
max_reach = 3.4
killaura = true
hitboxes = true
```

## Top-Level Options

| Option | Default | Description |
| --- | --- | --- |
| `bind` | `"0.0.0.0:25565"` | TCP address and port Sweep listens on. Changing this requires a restart. |
| `motd` | `"&3A Sweep proxy"` | Message of the day shown in the multiplayer server list. Supports `&` color codes. |
| `max_players` | `500` | Maximum concurrent players enforced during login and advertised in the server list (`0` or negative disables enforcement). Players holding `sweep.bypass.max_players` can join even when full. |
| `online_mode` | `true` | Authenticate joining players with Mojang. |
| `prevent_proxy_connections` | `false` | Pass the client's IP to Mojang's `hasJoined` session check (`&ip=...`) so Mojang rejects VPNs/proxies whose IP does not match the client's login IP. |
| `kick_existing_player` | `false` | When `true`, a duplicate login kicks the existing online session instead of rejecting the new connection. |
| `compression_threshold` | `256` | Compress packets at least this many bytes long. Set to `-1` to disable compression. |
| `forwarding` | `"modern"` | Player-info forwarding mode: `"modern"`, `"legacy"`, or `"none"`. |
| `forwarding_secret` | random 24-char string | Shared HMAC secret used when `forwarding = "modern"`. Must be non-empty for modern forwarding. |
| `seamless_switch` | `true` (if omitted: `false`) | Switch between compatible servers without a loading screen. |
| `proxy_protocol` | `false` | Parse a PROXY protocol v1 or v2 header on incoming TCP connections (all connections when `proxy_protocol_trusted` is empty, or only trusted peers when non-empty). |
| `proxy_protocol_trusted` | `[]` | List of IPs or CIDR ranges (e.g. `["127.0.0.1", "10.0.0.0/8"]`) allowed to send PROXY protocol headers when `proxy_protocol = true`. Connections from other peers are treated as plain TCP. |
| `bungee_plugin_channel` | `true` | Answer the BungeeCord plugin messaging channel, used by server selector and hub plugins on the backends (`Connect`, `PlayerCount`, `GetServers`, ...). |
| `accept_transfers` | `true` | Accept clients transferred from another proxy or a restarting Sweep instance (1.20.5+). |
| `plugins_dir` | `"plugins"` | Directory containing `.wasm` plugin files, resolved relative to `sweep.toml`. |
| `plugins_auto_reload` | `false` | Check `plugins_dir` every 2 seconds and hot-reload changed `.wasm` files (and load new ones). Meant for plugin development. |
| `read_timeout_secs` | `30` | Idle read timeout in seconds for active Play connections (`0` disables). |
| `control_socket` | unset | Optional Unix domain socket path (resolved relative to `sweep.toml`) for headless local control via `sweep ctl <command>` (Unix only). |
| `favicon` | unset | Optional path to a 64x64 PNG file, resolved relative to `sweep.toml`, shown in the server list. |
| `ping_passthrough` | `"disabled"` | Pass through backend server list ping metadata (respecting `forced_hosts` then `try`): `"disabled"` (Sweep's own config), `"description"` (backend MOTD), or `"all"` (description, favicon, players/sample, and version). Falls back to Sweep's config if the target backend is offline. |
| `try` | `["lobby"]` | Ordered list of servers tried when a player joins or is kicked from a backend. Must contain at least one known server. |

## `[servers]`

Maps each backend server name to its `"host:port"` address. At least one server must be configured, and every entry must include a valid port.

```toml
[servers]
lobby = "127.0.0.1:30066"
survival = "127.0.0.1:30067"
```

## `[forced_hosts]`

Maps a hostname a player connects with to a list of servers to try before `try`. Hostnames are matched case-insensitively with any trailing dot and Forge/FML markers stripped. Wildcard subdomains such as `"*.example.com"` are supported (exact matches win, followed by the most specific wildcard). Every listed server must exist in `[servers]` or `[groups]`.

```toml
[forced_hosts]
"survival.example.com" = ["survival"]
"*.example.com" = ["lobby"]
```

## `[groups]`

Defines server groups for load balancing. A group name works anywhere a server name does (`try`, `forced_hosts`, `/server`), and Sweep picks one of its servers that is online.

- `strategy`: `"least-players"` (default), `"random"`, or `"first"`.
- `<group_name> = ["server1", "server2"]`: list of backend servers belonging to the group.

## `[limits]`

Login protection and per-connection resource limits. Setting any check to `0` disables that check.

| Option | Default | Description |
| --- | --- | --- |
| `connections_per_ip_per_sec` | `5` | New TCP connections allowed per IP per second (burst `2x`). |
| `logins_per_ip_per_min` | `10` | Login attempts allowed per IP per minute. |
| `logins_per_sec` | `50` | Global login attempts per second across all IPs. |
| `max_connections_per_ip` | `8` | Maximum concurrent open connections per IP (or IPv6 `/64`). |
| `login_timeout_secs` | `30` | Maximum seconds allowed to finish handshake and login (covers slowloris and partial frames). |
| `client_send_buffer_bytes` | `8388608` (8 MiB) | Maximum queued outbound bytes per client (and per backend) before disconnecting a stalled peer whose TCP window is full. |
| `exempt` | `[]` | IPs or CIDR ranges bypassing connection and login rate limits. |

## `[timeouts]`

Backend connection, configuration, and play idle timeouts in milliseconds. Setting an option to `0` disables that timeout.

| Option | Default | Description |
| --- | --- | --- |
| `backend_login_ms` | `10000` | Maximum time in milliseconds for backend TCP connect, login handshake, and configuration completion before failing over to the next `try` server or limbo. |
| `backend_idle_ms` | `30000` | Maximum silence in milliseconds from a backend during Play (no packets or keep-alives) before treating it as crashed and running fallback/limbo reconnect logic. |

## `[metrics]`

Exposes Prometheus metrics at `http://<bind>/metrics` as well as health check probes at `/healthz` and `/readyz` (returning `200 OK` with `ok`). Keep the metrics endpoint private.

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
| `reconnect` | `true` | Automatically move players who fell back to limbo (via `fallback` or `join_when_down`) back to a backend when one recovers. |
| `reconnect_delay_ms` | `250` | Delay in milliseconds between reconnecting players when a backend comes back online, staggering join load. |

## `[floodgate]`

Configures Bedrock player logins through Geyser with `auth-type: floodgate` (see [Bedrock (Geyser + Floodgate)](./bedrock.md)).

| Option | Default | Description |
| --- | --- | --- |
| `enabled` | `false` | Parse and verify Floodgate handshake tokens. |
| `key_file` | `"key.pem"` | Path to Floodgate's 16-byte AES key, resolved relative to `sweep.toml`. |
| `username_prefix` | `"."` | Prefix prepended to unlinked Bedrock gamertags. |
| `replace_spaces` | `true` | Replace spaces with `_` in derived Bedrock usernames. |
| `send_floodgate_data` | `false` | Re-encrypt and append Floodgate data to backend handshakes (for backends running Floodgate with the same key). |

## `[anticheat]`

Configures Sweep's integrated, lightweight proxy-level anti-cheat (see [Anti-Cheat](./anticheat.md) for check details, per-check overrides, staff commands, and plugin hooks). Hot-reloadable with `/reload` or `SIGHUP`. When disabled (or for players holding `bypass_permission`, or Bedrock players when `ignore_bedrock = true`), packets stay on the zero-copy raw passthrough path.

| Option | Default | Description |
| --- | --- | --- |
| `enabled` | `false` | Enable proxy-level anti-cheat checks. |
| `action` | `"alert"` | Fallback punishment when `punish_commands` is empty and a check reaches `punish_vl`: `"alert"` (log and notify staff only) or `"kick"` (disconnect with `kick_message`). |
| `setback` | `true` | Rubberband players back to their last valid position via a synthesized `play_cb_position` packet and drop cheated movement packets on movement violations. |
| `kick_message` | `"&cKicked for unfair advantage (<check>)"` | Disconnect message used when `action = "kick"` and `punish_commands` is empty. Supports `&` color codes and `<check>`. |
| `vl_kick` | `15` | Default per-check violation level threshold before punishing. |
| `vl_decay_secs` | `60` | Seconds between decaying 1 violation level per check (`0` disables decay). |
| `punish_commands` | `[]` | Proxy console command lines executed when a check crosses `punish_vl` (placeholders: `<player>`, `<uuid>`, `<check>`, `<vl>`, `<server>`). |
| `punish_cooldown_secs` | `30` | Minimum seconds between punishments for the same player (`0` disables cooldown). |
| `alert_cooldown_ms` | `1000` | Minimum milliseconds between alerts for the same player and check (`0` disables rate limit). Repeats are aggregated as `xN`. |
| `alert_format` | `"&8[&cAC&8] &e<player> &7flagged &c<check> &8(VL <vl><count>) &7<detail>"` | Staff alert format string (placeholders: `<player>`, `<check>`, `<vl>`, `<detail>`, `<server>`, `<ping>`, `<count>`). |
| `log_file` | `"logs/anticheat.log"` | JSON-lines flag log path relative to `sweep.toml` (`""` disables file logging). |
| `checks.<check>` | unset | Per-check override table with optional `vl_alert` (default `1`), `vl_setback` (default `0`), `punish_vl` (default `vl_kick`), and `weight` (default `1.0`). |
| `ignore_bedrock` | `true` | Skip checks for Bedrock (Floodgate) players to avoid Geyser false positives. |
| `bypass_permission` | `"sweep.anticheat.bypass"` | Permission node that exempts a player from all anti-cheat checks. |
| `alert_permission` | `"sweep.anticheat.alerts"` | Permission node required to receive in-game anti-cheat alert messages. |
| `bad_packets` | `true` | Flag impossible pitch (`\|pitch\| > 90`), `NaN`/infinite values, and out-of-bounds coordinates (`> 3e7`). |
| `fly` | `true` | Flag vertical gravity prediction violations, hovering, climbing, anti-kick bobbing, and ground-spoofed climbs outside creative/spectator mode, flight abilities, or grace. |
| `nofall` | `true` | Flag spoofed `on_ground = true` while falling, including off-`1/64`-grid ground spoofing. |
| `speed` | `true` | Flag single-tick horizontal speed spikes, sustained high speed, and mid-air horizontal air-drag violations (`bhop`/`strafe`) outside grace. |
| `max_horizontal_speed` | `0.95` | Single-tick horizontal speed limit in blocks per movement packet. |
| `click_tp` | `true` | Flag sudden client-side teleports exceeding `max_teleport_distance` without a server teleport. |
| `max_teleport_distance` | `4.0` | Maximum 3D distance (blocks) allowed in a single movement packet outside grace. |
| `blink` | `true` | Flag Blink (withholding movement packets for `>= 600ms` then bursting position updates). |
| `timer` | `true` | Flag Timer hacks and Blink packet flushes using a Grim-style 50ms balance clock with `TimerLimit` drift clamping. |
| `max_packets_per_sec` | `26` | Legacy config option retained for backward compatibility. |
| `high_jump` | `true` | Flag impossible jump takeoff velocity (`dy > 0.65`) or mid-air height exceeding Jump Boost II (`> 2.65` blocks) outside grace/flight. |
| `step` | `true` | Flag instant ground-to-ground vertical steps exceeding vanilla step height (`> 0.62` blocks) outside grace/flight. |
| `spider` | `true` | Flag sustained straight-up wall climbing faster than vanilla ladders/vines outside grace/flight. |
| `reach` | `true` | Drop and flag melee attacks exceeding `max_reach` blocks across lag-compensated entity positions (creative mode exempt). |
| `max_reach` | `3.4` | Maximum allowed eye-to-hitbox melee attack reach in blocks. |
| `killaura` | `true` | Drop and flag multi-target aura (`>= 3` distinct entities attacked within `100ms`) and back-attacks clearly behind the player's look direction. |
| `hitboxes` | `true` | Drop and flag melee attacks whose look ray misses the target entity's generously expanded hitbox across recent positions. |

## `[vanish]`

Integrated proxy-level `/vanish` (see [Vanish](./vanish.md)). When nobody is vanished, packet filtering has zero cost.

| Key | Default | Description |
| --- | --- | --- |
| `enabled` | `true` | Enable or disable `/vanish` and vanish filtering. |
| `auto_vanish_permission` | `"sweep.vanish.auto"` | Permission that automatically vanishes players on join (`""` disables). |
| `actionbar` | `"&7You are vanished"` | Action bar reminder sent every 2 seconds while vanished (`""` disables). |
| `storage_file` | `"vanish.json"` | JSON file relative to `sweep.toml` storing persisted vanished UUIDs (`""` disables disk persistence). |

## `[plugins]`

Controls runtime isolation and queueing for WebAssembly plugins (each plugin executes on its own OS thread off the Tokio network workers):

| Key | Default | Description |
| --- | --- | --- |
| `event_timeout_ms` | `500` | Wall-clock timeout in milliseconds for awaited plugin events and inter-plugin `call` requests (must be `> 0`). Updates live on `reload`. |
| `queue_capacity` | `4096` | Bounded event queue capacity per plugin worker thread (must be `> 0`). When full, notifications are dropped and awaited events return no response (`sweep_plugin_events_dropped_total`). |
