# Tab Plugin

The `tab` example plugin (`plugin-examples/tab`) uses Sweep's plugin API 1.5 to manage the tab list, header and footer, shared cross-server tab list, player name tags, scoreboard sidebar, boss bars, and text animations from a single TOML configuration file.

## Features

- **Header and footer:** multi-line `&`-colored templates with optional per-server overrides (`[header_footer.servers.<name>]`).
- **Tab list names and sorting:** custom player display formatting (`[tablist]`) with per-group (`[tablist.groups.<group>]`) and per-server (`[tablist.servers.<server>]`) overrides, plus `weight`-based tab ordering on Minecraft 1.21.2+.
- **Shared tab list:** cross-server server groups (`global_groups`) so players on different backends see each other in the tab list with skins, measured ping, and formatted names.
- **Name tags:** configurable above-head `prefix`, `suffix`, and team `color` defaults (`[nametags]`) sent with the `nametag` op as `"*"` defaults. Note that proxy name tags take over the player's scoreboard team on the client, overriding backend teams for that player.
- **Sidebar:** optional scoreboard sidebar (`[sidebar]`, up to 15 lines) with `disabled_servers` exclusions.
- **Boss bars:** optional list of boss bars (`[[bossbars]]`) with configurable text, color, style, progress, and server filters.
- **Animations:** stateless frame animations (`[animations.<name>]`) referenced with `%animation:<name>%`.
- **Live reload:** `/tab reload` reloads `plugins/tab.toml`, updates `hud_settings`, shared groups, and `"*"` template defaults, and re-applies affected online player overrides in batches without restarting Sweep.

## How Rendering Works

All placeholder expansion, wall-clock formatting, and frame animations happen natively inside **Sweep** (not in the WebAssembly plugin), making HUD updates cheap even with hundreds of players online:

1. On the first player connection (and on `/tab reload`), the plugin sends `hud_settings`, `tab_global`, and `"*"` template defaults (`header`, `footer`, `display`, `order = "%weight%"`, `[nametags]`, non-filtered boss bars, and the sidebar).
2. On every `connected` event (join or server switch), the plugin sends per-player overrides only where the configuration requires them (`[header_footer.servers.<server>]`, `[tablist.groups.<group>]`, `[tablist.servers.<server>]`, `sidebar.disabled_servers`, and `[[bossbars]]` with a `servers` filter), starting with `reset: true` so stale overrides from the previous server are dropped.
3. On `/tab reload`, overrides for already-online players whose `(server, group)` is affected are re-applied in batches of at most 200 players per event (continuing every 100 ms on a timer) so every plugin call stays well under Sweep's per-call WebAssembly fuel limit.

## Installation

1. Copy `plugin-tab.wasm` from the release assets (or build `plugin-examples/tab` with `cargo build --release --target wasm32-unknown-unknown` and copy `target/wasm32-unknown-unknown/release/tab.wasm`) into Sweep's `plugins/` directory next to `sweep.toml`.
2. Start Sweep. On the first player connection (or `/tab reload`), Sweep writes the default `plugins/tab.toml` if it does not already exist.

## Commands and Permissions

- `/tab reload` reloads `plugins/tab.toml`, re-applies `hud_settings`, `global_groups`, and `"*"` defaults, and re-applies affected online player overrides. If the file has a syntax or type error, Sweep logs a warning and keeps the previous configuration.
- `/tab` displays command usage.
- Permission: `tab.admin` (checked for in-game players; the Sweep console can always run `/tab`).

## Placeholders

All text templates support `&` color codes and the following placeholders. Unknown placeholders are kept verbatim.

| Placeholder | Meaning |
| --- | --- |
| `%player%` | Player username |
| `%uuid%` | Player UUID |
| `%server%` | Current backend server name |
| `%online%` | Total players online on the proxy |
| `%max%` | Proxy `max_players` limit |
| `%server_online%` | Players online on the player's current backend server |
| `%ping%` | Keep-alive ping in milliseconds, or `?` before the first measurement |
| `%ping_colored%` | Ping prefixed with `&a` (<80), `&e` (<150), `&6` (<300), `&c` (>=300), or `?` |
| `%prefix%` | Highest-priority permission prefix (empty if unset) |
| `%suffix%` | Highest-priority permission suffix (empty if unset) |
| `%group%` | Player's primary permission group |
| `%weight%` | Primary permission group weight (`0` if unset) |
| `%time%` | Wall-clock time formatted with `time_format` and `utc_offset_minutes` |
| `%date%` | Calendar date formatted with `date_format` and `utc_offset_minutes` |
| `%animation:<name>%` | Current frame of `[animations.<name>]` |

`time_format` and `date_format` support `%H` (hour), `%M` (minute), `%S` (second), `%d` (day), `%m` (month), `%Y` (four-digit year), and `%%`.

## Override Precedence and Refresh Timing

- **Header/footer:** for a player on `<server>`, `[header_footer.servers.<server>]` overrides `header` and/or `footer` if specified; omitted fields inherit from `[header_footer]`. Setting `enabled = false` on a server clears the plugin header and footer on that server.
- **Tab list format:** group overrides (`[tablist.groups.<group>]`) take precedence over server overrides (`[tablist.servers.<server>]`), which take precedence over `[tablist].format`.
- **Refresh interval:** Sweep renders all templates natively on its own timer with period `refresh_ms` (default `1000`, minimum `50`), automatically lowered to the smallest `interval_ms` of any animation in use (minimum `50`). Sweep diffs every rendered HUD field per player and only sends packets to clients when values change.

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
