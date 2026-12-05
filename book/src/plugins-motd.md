# MOTD Plugin

The `motd` example plugin (`plugin-examples/motd`) uses Sweep's plugin API 1.5 (`server_list` event and `proxy_info`) to answer server list pings with rotating or random 2-line MOTDs, customizable hover lines, per-virtual-host overrides, and an optional fake max player count (`online + N`) from `plugins/motd.toml`.

## Features

- **Rotating or random MOTDs:** configure a list of 2-line entries (`motds`) and choose sequential (`mode = "rotate"`) or random (`mode = "random"`) selection.
- **Hover sample lines:** customize the player list hover tooltip (`hover`, up to 20 lines) with `{online}`, `{max}`, and `{host}` placeholders.
- **Per-host overrides:** override `mode`, `motds`, `hover`, or `fake_max_offset` per virtual host under `[hosts."<virtual-host>"]` (matched case-insensitively).
- **Fake max (`online + N`):** when `fake_max_offset` is set, reports `max = online + N` in both the server list player count and `{max}` placeholders.
- **Live reload:** `/motd reload` reloads `plugins/motd.toml` without restarting Sweep.

## Installation

1. Copy `plugin-motd.wasm` from the release assets (or build `plugin-examples/motd` with `cargo build --release --target wasm32-unknown-unknown` and copy `target/wasm32-unknown-unknown/release/motd.wasm`) into Sweep's `plugins/` directory next to `sweep.toml`.
2. Start Sweep. On the first server list ping or `/motd reload`, Sweep writes `plugins/motd.toml` if it does not already exist.

> **Note:** If you also use the `maintenance` plugin, `maintenance` returns its own MOTD and `version_protocol = -1` while maintenance mode is enabled. Because plugins are evaluated in alphabetical order of file name and the first plugin that sets each field wins, name or order your plugins accordingly (or note that `plugin-maintenance.wasm` comes before `plugin-motd.wasm` alphabetically, so maintenance automatically takes precedence when active).

## Commands and Permissions

- `/motd reload` — reloads `plugins/motd.toml` (requires `motd.admin` in-game; the Sweep console always has access).

## Placeholders

- `{online}` — current online player count on Sweep.
- `{max}` — effective max player count (uses `online + fake_max_offset` when configured, otherwise Sweep's `max_players`).
- `{host}` — lowercased virtual host requested by the client.

## Default Configuration (`plugins/motd.toml`)

```toml
# Sweep MOTD plugin configuration (plugins/motd.toml).
# Reload changes in-game or from the console with `/motd reload` (requires `motd.admin`).
#
# Text uses `&` color codes (`&a`, `&b`, `&l`, `&r`, ...).
# Placeholders available in `motds` and `hover`:
#   {online}  Current online player count
#   {max}     Effective max player count (includes `fake_max_offset` when set)
#   {host}    Lowercased virtual host requested by the client

# Selection mode for `motds`: "rotate" (sequential) or "random".
mode = "rotate"

# List of 2-line MOTD entries (each entry's lines are joined with `\n`).
motds = [
  ["&b&lSWEEP NETWORK &8- &71.20.2 - 26.2", "&7Welcome! &f{online}&7/&f{max} &7players online"],
  ["&b&lSWEEP NETWORK &8- &aSurvival &7& &eLobby", "&7Connect via &f{host}"],
]

# Optional player hover sample lines (up to 20 lines; empty `[]` keeps Sweep's default).
hover = [
  "&b&lSweep Network",
  "&7Online: &f{online}&7/&f{max}",
  "&7Host: &f{host}",
]

# Optional fake max player count: when set, reports `max = online + N` (for example `1`
# shows 12/13 when 12 players are online). Comment out or omit to use Sweep's `max_players`.
# fake_max_offset = 1

# Optional per-virtual-host overrides (`[hosts."<virtual-host>"]`, matched case-insensitively).
# Any omitted field inherits from the top-level configuration.
#
# [hosts."play.example.com"]
# mode = "random"
# motds = [
#   ["&a&lPLAY.EXAMPLE.COM", "&7Main survival server &8| &f{online}/{max}"],
# ]
# hover = ["&aMain Realm", "&7Players: &f{online}/{max}"]
# fake_max_offset = 5
```
