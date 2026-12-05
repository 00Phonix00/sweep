# npcs

Sweep plugin (API 1.7) for proxy-side NPCs with dynamic holograms, player-tracking heads, click actions, and in-game `/npc` management.

## Features

- **Proxy-side NPCs:** spawns fake player entities directly to clients via Sweep (`npc_create`, `npc_update`, `npc_remove`, `player_position`) without any backend plugin.
- **Dynamic holograms:** refreshes `{players}` and `{status}` placeholders every 5 seconds (`refresh_secs = 5`), calling `npc_update` only when a hologram's rendered text actually changes.
- **Click actions (`npc_click`):** supports `action = "server"` (transfers player to `target`), `action = "message"` (sends formatted chat text with `{player}`), and `action = "command"` (runs a Sweep console command with `"console": true` and `{player}`), with a 1-second per-player click cooldown.
- **Config + persistent in-game edits:** merges `[npc.<id>]` entries from `plugins/npcs.toml` with in-game creations and skin updates stored via `data_set` in `plugins/npcs.data.json`.

## Install

1. Copy `plugin-npcs.wasm` (or build from source below and copy `target/wasm32-unknown-unknown/release/npcs.wasm`) into Sweep's `plugins/` folder next to `sweep.toml`.
2. Start Sweep. On startup or reload (via `enable`), Sweep loads `plugins/npcs.toml` (writing the default configuration below if missing) and spawns all configured/saved NPCs immediately.

> **Note:** Proxy NPCs work on Minecraft 1.20.2–26.1 clients. Minecraft 26.2 clients do not display proxy NPCs yet.

### Build from source

```sh
cargo build --release --target wasm32-unknown-unknown
```

## Commands and Permissions

All `/npc` subcommands require `npcs.admin` in-game (the Sweep console always has access):

- `/npc create <id> <server>` — creates a server-portal NPC at your current position and yaw (via `player_position`) and saves it in `plugins/npcs.data.json`.
- `/npc remove <id>` — removes an NPC (from the proxy and `plugins/npcs.data.json`).
- `/npc list` — lists all active NPCs, their server/world, coordinates, source (`config` or `saved`), and click action.
- `/npc skin <id> <player>` — updates an NPC's skin using `skin_player` and persists the change in `plugins/npcs.data.json`.
- `/npc reload` — reloads `plugins/npcs.toml`, re-merges `plugins/npcs.data.json`, and re-syncs all NPCs.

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
