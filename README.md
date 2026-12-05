# Sweep

A small Minecraft proxy written in Rust, meant to replace Velocity for simple networks.

**Documentation:** [00phonix00.github.io/sweep](https://00phonix00.github.io/sweep/)

- **Versions:** Minecraft 1.20.2 – 26.2 (protocols 764–776), all at once.
- **`/server`** lists servers with live online/offline status; **`/server <name>`** moves the player to that server, with tab completion and clickable server names.
- **Seamless switching** (`seamless_switch = true`): changes server with no loading screen at all, like a teleport.
- **Mojang authentication** (online mode), compression, encryption, `prevent_proxy_connections`, `kick_existing_player`, and `max_players` enforcement (`sweep.bypass.max_players`).
- **Player-info forwarding:** `modern` (Velocity/Paper), `legacy` (BungeeCord), or `none`, plus the **BungeeCord plugin messaging channel**.
- **Fallback & server groups:** load-balance across server groups (`least-players`, `random`, `first`); if a backend kicks a player or crashes, Sweep moves them to the next server in `try`.
- **Forced hosts:** route players by connection domain, including wildcard subdomains (`*.example.com`).
- **Integrated limbo:** built-in virtual void server (`[limbo]`) with automatic backend recovery reconnect (`limbo.reconnect`).
- **Bedrock support:** Geyser + Floodgate authentication (`[floodgate]`) without requiring Floodgate on backends.
- **Zero-downtime restart:** `restart` / `/restart` (Unix) transfers 1.20.5+ clients and `exec`s in place without closing the listening socket.
- **Operations & observability:** login rate limits (`[limits]`), Prometheus metrics (`/metrics`), `/healthz` & `/readyz` probes, `SIGTERM`/`SIGHUP` signal handling, structured JSON logging (`--log-format json`), headless control socket (`sweep ctl`), and `ping_passthrough` (`disabled | description | all`).
- **Admin commands:** `/send`, `/glist`, `/alert`, `/kick`, `/reload`, `/perm`, `/plugin`, and `/restart` in game and on the console.
- **Permissions:** LuckPerms-compatible SQL permissions (SQLite or shared MySQL/MariaDB), with `/perm check` and `/perm sync`.
- **WebAssembly plugins (API 1.8):** sandboxed `.wasm` plugins with hot reload (`plugin load/reload/unload`, `plugins_auto_reload`), Rust (`pdk/`) and TypeScript (`pdk-ts/`) PDKs, and native unit-testing harnesses.
- **PROXY protocol** (v1 and v2) with optional `proxy_protocol_trusted` CIDR filtering for running behind TCPShield, HAProxy, nginx, or load balancers.

## Download

Prebuilt binaries for Linux (`x86_64`, `aarch64`), macOS (Apple Silicon), and Windows (`x86_64`) are on the [GitHub Releases](https://github.com/00Phonix00/sweep/releases) page.

On Linux and macOS, make the downloaded binary executable first:

```bash
chmod +x ./sweep-*                 # use the downloaded filename
```

On macOS, Gatekeeper may block an unsigned binary until you clear its quarantine attribute:

```bash
xattr -d com.apple.quarantine sweep-macos-aarch64
```

### Docker

Multi-arch images (`linux/amd64`, `linux/arm64`) are published to GitHub Container Registry:

```bash
docker run -d --name sweep \
  -p 25565:25565 \
  -v ./sweep-data:/data \
  ghcr.io/00phonix00/sweep:latest
```

### Pterodactyl

A ready-to-import Pterodactyl `PTDL_v2` egg is included at [`deploy/pterodactyl/egg-sweep.json`](deploy/pterodactyl/egg-sweep.json) ([raw download](https://raw.githubusercontent.com/00Phonix00/sweep/main/deploy/pterodactyl/egg-sweep.json)). In Pterodactyl Admin → **Nests** → choose a nest (e.g. *Minecraft*) → **Import Egg**, upload `egg-sweep.json`, and create a server. The installer automatically downloads the matching `x86_64` or `aarch64` release binary, verifies its SHA-256 checksum, creates a starter `sweep.toml` bound to Pterodactyl's allocated port, and supports `VERSION`, `CONFIG_FILE`, `LOG_LEVEL`, `LOG_FORMAT`, and `AUTO_UPDATE`.

## Run

```bash
./sweep-linux-x86_64              # a downloaded binary, or build from source:
cargo build --release
./target/release/sweep            # uses ./sweep.toml, creating it on first run
./target/release/sweep my.toml    # or a custom path
./target/release/sweep --check    # validate sweep.toml and exit
./target/release/sweep --log-format json
./target/release/sweep ctl list   # run a command over control_socket
```

CLI options: `-h`/`--help`, `-V`/`--version`, `--check [CONFIG_PATH]`, `--log-format <text|json>` (or `SWEEP_LOG_FORMAT`), and `sweep ctl [--socket <PATH> | --config <PATH>] <COMMAND...>`. Set `RUST_LOG=debug` for more detailed logs.

## Configure

The first time Sweep runs, it writes a commented `sweep.toml` with a random forwarding secret:

```toml
bind = "0.0.0.0:25565"
motd = "&3A Sweep proxy"
max_players = 500
online_mode = true
prevent_proxy_connections = false
kick_existing_player = false
compression_threshold = 256
forwarding = "modern"
forwarding_secret = "..."
seamless_switch = true
proxy_protocol = false
proxy_protocol_trusted = []
ping_passthrough = "disabled"
read_timeout_secs = 30
try = ["lobby"]

[servers]
lobby = "127.0.0.1:30066"
survival = "127.0.0.1:30067"

[forced_hosts]
"survival.example.com" = ["survival"]
"*.example.com" = ["lobby"]
```

- **`[forced_hosts]`** maps the address a player joined with (case-insensitive; wildcard subdomains like `*.example.com` supported, with exact matches winning) to a list of servers to try first. If none of them can be reached, Sweep falls back to `try`.
- **`proxy_protocol = true`** reads the client's real IP from a PROXY protocol v1 or v2 header. Leave `proxy_protocol_trusted` empty when every connection arrives through your upstream proxy, or list trusted IPs/CIDRs so direct local connections (e.g. Geyser) can still connect as plain TCP.
- Additional sections cover `[groups]`, `[limits]`, `[metrics]`, `[limbo]`, `[permissions]`, and `[floodgate]` — see the [Configuration](https://00phonix00.github.io/sweep/configuration.html) chapter.

Backend servers must have `online-mode=false` in `server.properties`. Then turn on forwarding on each backend:

- **modern** (recommended, Paper): in `config/paper-global.yml`, set `proxies.velocity.enabled: true`, `online-mode: true`, and `secret:` to the same value as `forwarding_secret`.
- **legacy**: in `spigot.yml`, set `settings.bungeecord: true`.

## Console

Sweep reads commands from stdin while running (if stdin hits EOF, Sweep keeps running without a console; for headless deployments, configure `control_socket` and use `sweep ctl <command>`):

| Command | Description |
| --- | --- |
| `help` | Show the list of commands |
| `list` | List online players, grouped by server |
| `servers` | Show backend servers and their status |
| `send <player\|all> <server>` | Move a player (or everyone) to a server |
| `kick <player> [reason]` | Disconnect a player |
| `alert <message>` | Broadcast a message to all players |
| `perm ...` | Manage users, groups, and permissions (see [docs/permissions.md](docs/permissions.md)) |
| `plugin <list\|load\|reload\|unload>` | Hot-load, reload, or unload plugins without restarting |
| `plugins` | List loaded plugins |
| `<plugin command>` | Run any command registered by a loaded plugin |
| `reload` | Reload `sweep.toml` |
| `restart` | Zero-downtime restart without dropping 1.20.5+ clients (Unix) |
| `stop` | Shut down the proxy |

`reload` (or sending `SIGHUP` on Unix) applies every setting except `bind`. Pressing `Ctrl-C` (`SIGINT`) or sending `SIGTERM` shuts Sweep down cleanly, kicking connected players with a shutdown message before exiting.

## Permissions

Sweep reads and writes LuckPerms' SQL format (SQLite by default, or MySQL/MariaDB shared with LuckPerms on backend Paper servers). Use `/perm` in game or `perm` in the console to manage users, groups, inheritance, wildcards, server-scoped permissions, temporary nodes, permission checks (`/perm user <player> permission check`), and manual sync (`/perm sync`). See [docs/permissions.md](docs/permissions.md).

## Plugins

Drop compiled WebAssembly plugins into `plugins/*.wasm` next to `sweep.toml`. Plugins run in a [wasmi](https://github.com/wasmi-labs/wasmi) sandbox with memory and fuel limits and communicate through a small JSON ABI (API **1.8**). Plugins can be loaded, reloaded, and unloaded live with `plugin load|reload|unload` or automatically watched with `plugins_auto_reload = true`.

- **Rust PDK:** `pdk/` (`sweep-pdk`, including `sweep_pdk::testing::MockHost` for native `cargo test` unit tests) and examples in `plugin-examples/`.
- **TypeScript (AssemblyScript) PDK:** `pdk-ts/` (`@sweep/pdk`, including `@sweep/pdk/testing` and `hello`/`hub`/`motd` examples).
- **Full ABI contract:** [docs/plugins.md](docs/plugins.md).

## Backend status

Sweep pings every configured backend every 10 s in the background using the standard Minecraft server list ping. Servers known to be offline are greyed out (and unclickable) in `/server`, marked offline in `/server` tab completion and the console `servers` command, and tried last when players join or fall back.

## How it works

Sweep parses only the packets it needs: handshake, login, a few configuration and play packets, and chat commands. It relays everything else unchanged. Switching servers uses the configuration phase added in 1.20.2: Sweep logs into the new backend first, then sends the client *Start Configuration*. Once the client acknowledges, Sweep replays its settings and brand to the new backend and relays from there. Because the new backend sends a fresh world, no dimension tricks are needed.

With `seamless_switch`, Sweep runs the new backend's configuration phase itself, without the client. It compares the registries, tags and feature flags against what the client already has, ignoring the order Paper happens to send them in. If they match and the new server spawns the player in the same dimension, the client keeps its world, and Sweep:

- unloads the old server's chunks and entities, and removes its effects, scoreboards, tab entries, boss bars and title;
- applies what the new server's join packet says (game mode, view distance, ...) without sending that packet, which is what would trigger the terrain screen;
- swaps the player's entity id in every packet that carries entity ids, because each server gives the player a different id and the client keeps its original one.

If anything differs (another version or datapack), or the new server asks for something the player must answer (resource pack, dialog, code of conduct), Sweep falls back to the normal switch automatically. A switch to a different dimension shows the terrain screen, as a portal would.

The per-version packet layouts for this come from [minecraft-data](https://github.com/PrismarineJS/minecraft-data): `tools/gen_packets.py` generates `src/packets.rs` from it and checks every layout it relies on. Screen-free switching covers 1.20.2-26.1; 26.2 isn't in minecraft-data yet, so it gets the normal switch.

All packet ids are in `src/versions.rs`. Supporting a new Minecraft version usually takes just one more column there.

## Limitations

- Clients older than 1.20.2 are refused, because server switching on those versions works in a completely different way.
- Screen-free switching was tested on 1.21.11; the other versions use generated packet tables and are untested.

## License

Sweep is free software: you can redistribute it and/or modify it under the terms of the
GNU General Public License as published by the Free Software Foundation, either version 3
of the License, or (at your option) any later version. See [LICENSE](LICENSE).
