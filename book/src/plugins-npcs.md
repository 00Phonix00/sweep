# NPCs Plugin

The `npcs` example plugin (`plugin-examples/npcs`) uses Sweep's plugin API 1.6 (`npc_create`, `npc_update`, `npc_remove`, `player_position`, and `npc_click`) to spawn proxy-side NPCs with dynamic server holograms, player-tracking heads, click actions, and in-game `/npc` management.

## Features

- **Proxy-side NPCs:** spawns fake player entities directly to clients without requiring any backend plugin; backend servers never see the entities or receive clicks on them.
- **Dynamic holograms:** refreshes `{players}` and `{status}` placeholders every 5 seconds (`refresh_secs = 5`), calling `npc_update` only when a hologram's rendered lines change.
- **Click actions:** supports transferring players to a backend server (`action = "server"`), sending chat messages (`action = "message"`), or running Sweep console commands (`action = "command"`, using `"console": true` in the manifest and `{player}`), with a 1-second per-player click cooldown.
- **Config + persistent in-game storage:** loads `[npc.<id>]` entries from `plugins/npcs.toml` and merges them with in-game `/npc create` and `/npc skin` changes stored via `data_set` in `plugins/npcs.data.json`.
- **Per-viewer look-at & skins:** NPCs track each nearby player's head within 8 blocks independently and support both signed `skin` properties (`value` + `signature`) and `skin_player` lookups from Mojang.

## Installation

1. Copy `plugin-npcs.wasm` from the release assets (or build `plugin-examples/npcs` with `cargo build --release --target wasm32-unknown-unknown` and copy `target/wasm32-unknown-unknown/release/npcs.wasm`) into Sweep's `plugins/` directory next to `sweep.toml`.
2. Start Sweep. On the first player connection or `/npc` command, Sweep writes `plugins/npcs.toml` if it does not already exist.

> **Note:** Proxy NPCs work on Minecraft 1.20.2–26.1 clients. Minecraft 26.2–26.3 clients are not supported for proxy NPCs yet.

## Commands and Permissions

All `/npc` commands require `npcs.admin` in-game (the Sweep console always has access):

- `/npc create <id> <server>` — creates a server-portal NPC at your current position and yaw (`player_position`), facing your direction, and saves it in `plugins/npcs.data.json`.
- `/npc remove <id>` — removes an NPC from the proxy and `plugins/npcs.data.json`.
- `/npc list` — lists active NPCs, their server/world, coordinates, source (`config` or `saved`), and click action.
- `/npc skin <id> <player>` — updates an NPC's skin via `skin_player` and persists the change in `plugins/npcs.data.json`.
- `/npc reload` — reloads `plugins/npcs.toml`, re-merges `plugins/npcs.data.json`, and re-syncs all NPCs.

## Placeholders and Actions

- **Holograms:** up to 8 lines using `&` color codes (no `\n` inside a line). `{players}` and `{status}` resolve against the NPC's `target` server (falling back to the NPC's `server` if `target` is unset).
- **`action = "server"` + `target = "<server>"`:** transfers the clicking player to `target`.
- **`action = "message"` + `text = "..."`:** sends a chat message (`&` color codes and `{player}`) to the clicking player.
- **`action = "command"` + `command = "..."`:** executes a Sweep console command (`{player}` replaced with the clicking player's name).

## Default Configuration (`plugins/npcs.toml`)

```toml
# Sweep NPCs plugin configuration (plugins/npcs.toml).
# Reload changes in-game or from the console with `/npc reload` (requires `npcs.admin`).
#
# In-game `/npc create` and `/npc skin` changes are persisted in `plugins/npcs.data.json`
# and merged on top of the `[npc.<id>]` entries below.
#
# Hologram lines support `&` color codes (up to 8 lines, no `\n` inside a line) and:
#   {players}  Online player count on the NPC's `target` server
#   {status}   Online/offline status label (`status_online`, `status_offline`, `status_unknown`)
#
# Actions on click:
#   action = "server"   + target = "survival"   Sends the player to that backend server
#   action = "message"  + text = "..."          Sends a chat message to the player (`{player}`)
#   action = "command"  + command = "..."       Runs a Sweep console command (`{player}`)

# Per-player click cooldown in milliseconds (0 disables).
click_cooldown_ms = 1000

# How often (in seconds, minimum 1) to refresh dynamic `{players}` / `{status}` holograms.
refresh_secs = 5

# Status labels substituted for `{status}` in holograms.
status_online = "&aOnline"
status_offline = "&cOffline"
status_unknown = "&7Checking..."

# Example server-portal NPC in the `lobby` overworld:
[npc.survival]
server = "lobby"
world = "minecraft:overworld"
x = 0.5
y = 65.0
z = 3.5
yaw = 180.0
pitch = 0.0
skin_player = "Notch"
# Or provide a signed Mojang texture property directly:
# skin = { value = "...", signature = "..." }
hologram = [
  "&a&lSurvival",
  "&7Players: &f{players}",
  "&7Status: {status}",
  "&eClick to play!",
]
look_at_players = true
action = "server"
target = "survival"
```
