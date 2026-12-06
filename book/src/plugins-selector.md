# Selector Plugin

The `selector` example plugin (`plugin-examples/selector`) uses Sweep's plugin API 1.5 (`gui_open`, `gui_set`, `gui_close`, `title`, `actionbar`, `sound`, `gui_click`, and `gui_close`) to provide a `/servers` (`/menu`) server selector GUI (including optional custom player head icons) and configurable welcome titles and action bars.

## Features

- **Server selector GUI (`/servers`, alias `/menu`):** opens a chest menu built from `plugins/selector.toml` with live `{players}` counts and `{status}` labels populated from Sweep's `servers` operation, plus optional base64 `head` textures per server entry.
- **Current server highlight:** marks the entry for the server the player is currently connected to with enchantment glow and `&aYou are here` lore, and plays `entity.villager.no` if clicked.
- **Click to switch:** clicking any other server plays `ui.button.click`, transfers the player using `send`, and closes the menu.
- **Live refresh:** refreshes open menus every 2 seconds via `gui_set` while at least one menu is open, and tracks `gui_close` and `disconnect` events so the refresh timer stops automatically when no menus remain open.
- **Welcome title and action bar:** displays a `&b{server}` title with `&7Welcome!` subtitle and an action bar message on `connected` (both configurable and independently toggleable).
- **Live reload:** `/servers reload` (or `/menu reload`) reloads `plugins/selector.toml` without restarting Sweep.

## Installation

1. Copy `plugin-selector.wasm` from the release assets (or build `plugin-examples/selector` with `cargo build --release --target wasm32-unknown-unknown` and copy `target/wasm32-unknown-unknown/release/selector.wasm`) into Sweep's `plugins/` directory next to `sweep.toml`.
2. Start Sweep. On the first player connection or `/servers` command, Sweep writes the default `plugins/selector.toml` if it does not already exist.

> **Note:** GUI menus require Minecraft 1.20.2–26.1 clients. Minecraft 26.2–26.3 clients are not supported for GUI menus yet.

## Commands and Permissions

- `/servers` (alias `/menu`) — opens the server selector menu. No permission is required by default (`permission = ""` in `plugins/selector.toml`).
- `/servers reload` (or `/menu reload`) — reloads `plugins/selector.toml` and closes any open selector menus so layout changes apply cleanly. Requires `selector.admin` in-game (the Sweep console always has access).

## Placeholders

- **Server item `name` and `lore`:** `{server}` (entry key under `[servers.<name>]`), `{players}` (online player count on that server), `{status}` (`status_online`, `status_offline`, or `status_unknown`), plus `&` color codes.
- **Welcome `title`, `subtitle`, and `actionbar`:** `{server}`, `{player}`, plus `&` color codes and Sweep's HUD placeholders.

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
