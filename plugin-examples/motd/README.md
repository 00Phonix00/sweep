# motd

Sweep plugin (API 1.5) providing rotating or random 2-line MOTDs, customizable player hover lines, per-virtual-host overrides, and an optional fake max player count (`online + N`).

## Features

- **Rotating or random MOTDs:** configure a list of 2-line MOTD entries (`motds`) and switch between sequential (`mode = "rotate"`) or random (`mode = "random"`) selection.
- **Hover lines:** customize the player list hover tooltip (`hover`, up to 20 lines) with `{online}`, `{max}`, and `{host}` placeholders.
- **Per-host overrides:** tailor `mode`, `motds`, `hover`, and `fake_max_offset` per virtual host under `[hosts."<virtual-host>"]` (matched case-insensitively).
- **Fake max (`online + N`):** set `fake_max_offset = N` to advertise `max = online + N` in both the player counter and `{max}` placeholders.
- **Live reload:** `/motd reload` reloads `plugins/motd.toml` without restarting Sweep.

## Install

1. Copy `plugin-motd.wasm` (or build from source below and copy `target/wasm32-unknown-unknown/release/motd.wasm`) into Sweep's `plugins/` folder next to `sweep.toml`.
2. Start Sweep. On the first server list ping or `/motd reload`, Sweep writes `plugins/motd.toml` with the default configuration below if it does not already exist.

### Build from source

```sh
cargo build --release --target wasm32-unknown-unknown
```

## Command and Permission

- `/motd reload` — reloads `plugins/motd.toml` (requires `motd.admin` in-game; the Sweep console always has access).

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
