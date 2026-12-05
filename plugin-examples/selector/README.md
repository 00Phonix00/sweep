# selector

Sweep plugin (API 1.5) providing a configurable `/servers` (`/menu`) GUI server selector (with optional custom `head` textures), live player count and status refresh, click sound feedback, and configurable welcome titles and action bars on connect.

## Features

- **Server selector GUI (`/servers`, alias `/menu`):** opens a chest menu configured in `plugins/selector.toml` with live `{players}` counts and `{status}` labels from Sweep's `servers` op, and optional custom `head` textures per server entry.
- **Current server indicator:** highlights the server the player is already connected to with enchantment glow and `&aYou are here` lore, and plays `entity.villager.no` when clicked.
- **Click to switch:** clicking another server plays `ui.button.click`, transfers the player with `send`, and closes the menu cleanly.
- **Live refresh:** while at least one player has the selector open, refreshes all open menus every 2 seconds via `gui_set` (and cancels the timer automatically once all menus close or players disconnect).
- **Welcome title & actionbar:** shows a configurable `&b{server}` title with `&7Welcome!` subtitle and an action bar message on `connected` (each independently toggleable).
- **Live reload:** `/servers reload` (or `/menu reload`) reloads `plugins/selector.toml` without restarting Sweep.

## Install

1. Copy `plugin-selector.wasm` (or build from source below and copy `target/wasm32-unknown-unknown/release/selector.wasm`) into Sweep's `plugins/` folder next to `sweep.toml`.
2. Start Sweep. On the first player connection or `/servers` command, Sweep writes `plugins/selector.toml` with the default configuration below if it does not already exist.

### Build from source

```sh
cargo build --release --target wasm32-unknown-unknown
```

## Commands and Permissions

- `/servers` (alias `/menu`) — opens the server selector menu. Requires no permission by default (`permission = ""` in `plugins/selector.toml`).
- `/servers reload` (or `/menu reload`) — reloads `plugins/selector.toml` (requires `selector.admin` in-game; the Sweep console always has access).

## Default Configuration (`plugins/selector.toml`)

```toml
# Sweep server selector plugin configuration (plugins/selector.toml).
# Reload changes in-game or from the console with `/servers reload` (requires `selector.admin`).
#
# Text uses `&` color codes (`&a`, `&b`, `&l`, `&r`, ...).
# Server item name and lore placeholders:
#   {server}   Server name (the key under `[servers.<name>]`)
#   {players}  Current player count on the server (from Sweep's `servers` op)
#   {status}   Online/offline status text (`status_online`, `status_offline`, `status_unknown`)

# Optional permission required to run `/servers` or `/menu` (empty = anyone can open).
permission = ""

# Menu window title and row count (1..=6).
title = "&8Servers"
rows = 3

# How often (in milliseconds, minimum 50) to refresh open menus via `gui_set`.
refresh_ms = 2000

# Status labels substituted for `{status}`.
status_online = "&aOnline"
status_offline = "&cOffline"
status_unknown = "&7Checking..."

# Extra styling applied to the server the player is already on.
current_server_lore = "&aYou are here"
current_server_glow = true

# Sounds played when clicking server entries (leave empty "" to disable).
click_sound = "ui.button.click"
already_here_sound = "entity.villager.no"

# Welcome title and actionbar shown on `connected`.
# Supported placeholders: `{server}`, `{player}` (plus Sweep's `%server%`, `%player%`, ...).
[welcome]
title_enabled = true
title = "&b{server}"
subtitle = "&7Welcome!"
fade_in = 10
stay = 70
fade_out = 20
actionbar_enabled = true
actionbar = "&7Connected to &b{server} &8| &7Use &e/servers &7to switch"

# Server entries shown in `/servers` (`[servers.<server_name>]`).
# Optional `head = "<base64 textures>"` turns the entry into a custom `player_head` icon.
[servers.lobby]
slot = 11
item = "minecraft:compass"
# head = "<base64 textures value>"
name = "&b&lLobby"
lore = [
  "&7Main hub server",
  "",
  "&7Players: &f{players}",
  "&7Status: {status}",
]

[servers.survival]
slot = 15
item = "minecraft:grass_block"
name = "&a&lSurvival"
lore = [
  "&7Classic survival world",
  "",
  "&7Players: &f{players}",
  "&7Status: {status}",
]
```
