# Sweep

Sweep is a small Minecraft proxy written in Rust, meant to replace Velocity for simple networks.

## Features

- **Minecraft versions:** supports 1.20.2 through 26.3 (protocols 764-777) simultaneously.
- **Server switching:** `/server` lists servers with live online/offline status and clickable names; `/server <name>` moves the player to that server.
- **Seamless switching:** when `seamless_switch = true`, switches between compatible servers without showing a loading screen.
- **Authentication and transport:** Mojang online-mode authentication, zlib compression, encryption, `prevent_proxy_connections`, `kick_existing_player`, and `max_players` enforcement (`sweep.bypass.max_players`).
- **Player-info forwarding:** `modern` (Velocity/Paper), `legacy` (BungeeCord), or `none`, plus the BungeeCord plugin messaging channel.
- **Fallback and server groups:** load-balance across `[groups]` (`least-players`, `random`, `first`); if a backend kicks a player or crashes, Sweep moves them to the next server in `try`.
- **Forced hosts:** routes players to specific servers based on the domain they connected with, including wildcard subdomains (`*.example.com`).
- **Integrated limbo:** built-in virtual void server (`[limbo]`) with automatic backend recovery reconnect (`limbo.reconnect`).
- **Bedrock support:** Geyser + Floodgate authentication (`[floodgate]`) without requiring Floodgate on backend servers.
- **Zero-downtime restart:** `restart` / `/restart` (Unix) transfers 1.20.5+ clients and `exec`s in place without closing the listening port.
- **Operations and observability:** login rate limits (`[limits]`), Prometheus metrics (`/metrics`), `/healthz` and `/readyz` probes, `SIGTERM`/`SIGHUP` signal handling, structured JSON logging (`--log-format json`), headless control socket (`sweep ctl`), and `ping_passthrough` (`disabled | description | all`).
- **Operator console and admin commands:** `/send`, `/glist`, `/alert`, `/kick`, `/reload`, `/perm`, `/plugin`, and `/restart` in game and on the console, with tab completion.
- **Permissions:** LuckPerms-compatible SQL permissions (SQLite or shared MySQL/MariaDB), with `/perm check` and `/perm sync`.
- **WebAssembly plugins (API 1.8):** sandboxed `.wasm` plugins with hot reload (`plugin load/reload/unload`, `plugins_auto_reload`), Rust (`sweep-pdk`) and TypeScript (`@sweep/pdk`) kits, and native unit-testing harnesses.
- **PROXY protocol:** v1 and v2 support with optional `proxy_protocol_trusted` CIDR filtering for running behind TCPShield, HAProxy, nginx, or load balancers.

## License

Sweep is free software licensed under the GNU General Public License, version 3 or later.
