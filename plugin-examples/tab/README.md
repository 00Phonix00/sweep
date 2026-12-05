# tab

Sweep plugin (API 1.5) providing a configurable tab list, header/footer, shared cross-server tab list, player name tags, scoreboard sidebar, boss bars, and stateless frame animations.

## Features

- **Header and footer**: multi-line `&`-colored templates with per-server overrides (`[header_footer.servers.<name>]`).
- **Tab list names and sorting**: custom player display format (`[tablist]`) with per-group (`[tablist.groups.<group>]`) and per-server (`[tablist.servers.<server>]`) overrides, sorted by permission `weight` (higher first on Minecraft 1.21.2+).
- **Shared tab list**: cross-server tab list groups (`global_groups`) so players on grouped servers see each other with skins, measured ping, and formatted names.
- **Name tags**: configurable above-head prefixes, suffixes, and team colors (`[nametags]`) sent as `"*"` defaults via `nametag` (note: takes over the player's client team, overriding backend teams).
- **Sidebar**: optional scoreboard sidebar (`[sidebar]`, up to 15 lines) with `disabled_servers` exclusions.
- **Boss bars**: optional list of boss bars (`[[bossbars]]`) with configurable text, color, style, progress, and optional `servers` filter.
- **Animations**: stateless frame animations (`[animations.<name>]`) usable in any template via `%animation:<name>%`.
- **Live reload**: `/tab reload` re-reads `plugins/tab.toml`, updates `hud_settings`, `global_groups`, and `"*"` template defaults, and re-applies affected per-player overrides in batches without restarting Sweep.

## How Rendering Works

Template rendering happens natively inside **Sweep** rather than inside the WebAssembly plugin. On startup (first player connection) and on `/tab reload`, the plugin sends `hud_settings` (refresh interval, clock format/offset, animations) and `"*"` template defaults to Sweep once, and sends per-player overrides (starting with `reset: true` to drop stale overrides from the previous server) only on `connected` or for affected online players during `/tab reload`. Sweep evaluates all placeholders, clocks, and animations on its own timer and sends packets only when the rendered output changes, keeping plugin fuel usage minimal and scaling cheaply to large player counts.

On `/tab reload`, online players whose `(server, group)` needs overrides are processed in batches of at most 200 players per event (continuing every 100 ms until done) so every plugin call stays well under Sweep's per-call WebAssembly fuel limit.

## Install

1. Copy `plugin-tab.wasm` (or build from source below and copy `target/wasm32-unknown-unknown/release/tab.wasm`) into Sweep's `plugins/` folder next to `sweep.toml`.
2. Start Sweep. On the first player connection (or `/tab reload`), Sweep creates `plugins/tab.toml` with the default configuration below if it does not exist.

### Build from source

```sh
cargo build --release --target wasm32-unknown-unknown
```

## Command and Permission

- `/tab reload` — reloads `plugins/tab.toml`, updates `hud_settings`, shared tab groups, `"*"` defaults, and online player overrides.
- `/tab` — prints usage.
- Permission: `tab.admin` (required for in-game players; the Sweep console always has access).

## Placeholders

All text fields support `&` color codes (`&a`, `&b`, `&l`, `&r`, ...) and the following placeholders (unknown placeholders stay as-is):

| Placeholder | Value |
| --- | --- |
| `%player%` | Player username |
| `%uuid%` | Player UUID |
| `%server%` | Current backend server name |
| `%online%` | Total players online on the proxy |
| `%max%` | Proxy maximum player count |
| `%server_online%` | Players online on the player's current server |
| `%ping%` | Keep-alive ping in ms, or `?` before the first measurement |
| `%ping_colored%` | Ping prefixed with `&a` (<80), `&e` (<150), `&6` (<300), `&c` (>=300), or `?` |
| `%prefix%` | Highest-priority permission prefix (empty if none) |
| `%suffix%` | Highest-priority permission suffix (empty if none) |
| `%group%` | Player's primary permission group |
| `%weight%` | Primary permission group weight (`0` if none) |
| `%time%` | Wall-clock time formatted with `time_format` and `utc_offset_minutes` |
| `%date%` | Calendar date formatted with `date_format` and `utc_offset_minutes` |
| `%animation:<name>%` | Current frame of `[animations.<name>]` |

`time_format` and `date_format` support `%H`, `%M`, `%S`, `%d`, `%m`, `%Y`, and `%%`.

## Default Configuration (`plugins/tab.toml`)

```toml
# Sweep tab plugin configuration (plugins/tab.toml).
# Reload changes in-game or from the console with `/tab reload` (requires `tab.admin`).
#
# Text uses `&` color codes (`&a`, `&b`, `&l`, `&r`, ...).
# Available placeholders:
#   %player%          Player username
#   %uuid%            Player UUID
#   %server%          Current backend server name
#   %online%          Total players online on the proxy
#   %max%             Proxy max players
#   %server_online%   Players online on the player's current server
#   %ping%            Ping in ms, or `?` before the first measurement
#   %ping_colored%    Ping prefixed with &a (<80), &e (<150), &6 (<300), &c (>=300), or `?`
#   %prefix%          Highest-priority permission prefix (empty if none)
#   %suffix%          Highest-priority permission suffix (empty if none)
#   %group%           Primary permission group
#   %weight%          Primary group weight
#   %time%            Formatted wall-clock time (`time_format` + `utc_offset_minutes`)
#   %date%            Formatted calendar date (`date_format` + `utc_offset_minutes`)
#   %animation:<id>%  Current frame of `[animations.<id>]`

# Refresh period in milliseconds (minimum 50).
# Automatically lowered to the smallest `interval_ms` of any animation in use (minimum 50).
refresh_ms = 1000

# Shared tab list server groups. Players on servers in the same group see each other
# in the tab list across server boundaries. `[["*"]]` shares everyone; `[]` disables.
global_groups = [["*"]]

# Timezone offset from UTC in minutes (e.g. 60 for UTC+1, -300 for UTC-5).
utc_offset_minutes = 0
time_format = "%H:%M"
date_format = "%d/%m/%Y"

# Tab list header and footer (lines are joined with `\n`).
[header_footer]
enabled = true
header = [
  "",
  "&b&lSWEEP NETWORK",
  "&7Welcome, &f%player%&7!",
  "",
]
footer = [
  "",
  "&7Server: &e%server% &8| &7Online: &a%online%&7/&a%max%",
  "&7Ping: %ping_colored%ms &8| &7%time%",
  "",
]

# Optional per-server header/footer overrides (omit `header` or `footer` to inherit).
# [header_footer.servers.lobby]
# header = ["", "&b&lLOBBY", ""]
# footer = ["", "&7Players in lobby: &a%server_online%", ""]

# Player display names and sorting in the tab list.
[tablist]
enabled = true
format = "%prefix%%player%%suffix%"
# When true, sends the player's `weight` as tab `order` (higher first, MC 1.21.2+).
sort_by_weight = true

# Optional per-group format overrides (`[tablist.groups.<group>]`).
# [tablist.groups.admin]
# format = "&c[Admin] &f%player%%suffix%"

# Optional per-server format overrides (`[tablist.servers.<server>]`).
# [tablist.servers.lobby]
# format = "&7[L] %prefix%%player%%suffix%"

# Player name tags above heads (takes over the player's client team).
[nametags]
enabled = true
prefix = "%prefix%"
suffix = "%suffix%"
# Optional team color: black, dark_blue, dark_green, dark_aqua, dark_red, dark_purple,
# gold, gray, dark_gray, blue, green, aqua, red, light_purple, yellow, white ("" = none).
color = ""

# Optional scoreboard sidebar (up to 15 lines).
# While enabled, backend sidebars are hidden unless the server is in `disabled_servers`.
[sidebar]
enabled = false
title = "&b&lSWEEP NETWORK"
lines = [
  "&7&m----------------",
  "&fPlayer: &a%player%",
  "&fGroup: &e%group%",
  "&fServer: &b%server%",
  "&fOnline: &a%online%&7/&a%max%",
  "&fPing: %ping_colored%",
  "",
  "&7%date% %time%",
  "&7&m----------------",
]
disabled_servers = []

# Optional boss bars (repeat `[[bossbars]]` to add multiple bars).
# Valid colors: pink, blue, red, green, yellow, purple, white
# Valid styles: progress, notched_6, notched_10, notched_12, notched_20
#
# [[bossbars]]
# id = "welcome"
# text = "&eWelcome to Sweep, &f%player%&e! &7(%online%/%max%)"
# color = "yellow"
# style = "progress"
# progress = 1.0
# servers = [] # empty or omitted = all servers

# Optional stateless frame animations referenced as `%animation:<name>%`.
#
# [animations.title]
# interval_ms = 500
# frames = [
#   "&b&lSWEEP",
#   "&3&lSWEEP",
#   "&f&lSWEEP",
# ]
```
