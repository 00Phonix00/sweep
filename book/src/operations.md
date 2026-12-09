# Operations

## PROXY Protocol

Enable `proxy_protocol = true` in `sweep.toml` when Sweep sits behind TCPShield, HAProxy, nginx, or another load balancer that prepends a PROXY protocol header.

- Sweep supports both PROXY protocol **v1** (text) and **v2** (binary), extracting the client's IPv4 or IPv6 source address and port.
- When `proxy_protocol_trusted` is empty (the default), every connection to Sweep's `bind` port must carry a PROXY header. Only use that mode when untrusted clients cannot reach Sweep directly.
- When `proxy_protocol_trusted` lists specific IPs or CIDR ranges (for example `["127.0.0.1", "10.0.0.0/8"]`), Sweep parses PROXY headers **only** from matching peers while allowing other peers (such as a local Geyser instance) to connect as plain TCP.

## Forced Hosts

Use `[forced_hosts]` to route players to specific servers based on the hostname they used to connect:

```toml
[forced_hosts]
"survival.example.com" = ["survival"]
"*.example.com" = ["lobby"]
```

- Hostnames are matched case-insensitively, ignoring any trailing dot and Forge/FML markers.
- Wildcard subdomains like `"*.example.com"` are supported; exact matches take precedence, followed by the most specific matching wildcard.
- Sweep tries the servers (or server groups) listed for the matched host in order; if none can be reached, it falls back to `try`.

## Backend Status

Sweep pings every configured backend server every 10 seconds in the background (with a 3-second timeout) using the standard Minecraft server list ping:

- Servers known to be offline are greyed out and unclickable in `/server`, marked offline in `/server` tab completion and in the console `servers` command, and tried last when players join or fall back.
- Transitions between online and offline are logged by Sweep.

## Metrics and Health Probes

Sweep includes a `[metrics]` section in `sweep.toml` that serves Prometheus metrics and HTTP health probes:

```toml
[metrics]
enabled = false
bind = "127.0.0.1:9225"
```

- `GET /metrics` — Prometheus text exposition format (`text/plain; version=0.0.4`), including connection/login counters, per-server player gauges, anti-cheat counters, plugin failure counters, and `sweep_disconnects_total{reason}` tracking timeouts and disconnect causes (such as `login_timeout`, `backend_login_timeout`, `backend_config_timeout`, `backend_idle_timeout`, `client_read_timeout`, `client_send_buffer_exceeded`, `backend_send_buffer_exceeded`, `protocol_error`, `client_protocol_error`, `backend_protocol_error`).
- `GET /healthz` and `GET /readyz` — lightweight liveness/readiness probes returning `200 OK` with `ok\n` (useful for Kubernetes, Docker, and load balancers).

Keep the metrics bind address private (for example bound to `127.0.0.1` or an internal network interface).

## Signals, Timeouts, and Logging

- **Signals (Unix):** `SIGINT` (`Ctrl-C`) and `SIGTERM` trigger a graceful shutdown (kicking connected players with a shutdown message before exiting). `SIGHUP` reloads `sweep.toml` in place, matching the `reload` command.
- **Play and backend timeouts:** `read_timeout_secs` (default `30`, `0` disables) closes stalled client Play connections. `[timeouts] backend_login_ms` (default `10000`) bounds backend TCP connect, login handshake, and configuration completion before falling back to the next `try` server or limbo. `[timeouts] backend_idle_ms` (default `30000`) detects silent/hung backends during Play and triggers normal fallback/limbo recovery.
- **Bounded outbound buffers:** `[limits] client_send_buffer_bytes` (default `8388608`, 8 MiB) caps queued outbound data per client and per backend so a peer that stops reading (full TCP window) is disconnected promptly without growing memory or blocking other players.
- **Structured JSON logging:** pass `--log-format json` on the CLI or set `SWEEP_LOG_FORMAT=json` in the environment to emit newline-delimited JSON logs for log aggregators (Loki, Datadog, CloudWatch, etc.).
- **Config validation:** run `sweep --check [path/to/sweep.toml]` in CI or before reloading to verify syntax and values without starting the proxy.

## Runtime Kill Switches (`feature`)

Operators can disable or re-enable major subsystems at runtime without restarting the proxy or editing `sweep.toml`, via either the interactive console or `sweep ctl`:

```sh
sweep ctl feature status
sweep ctl feature disable anticheat
sweep ctl feature disable vanish
sweep ctl feature disable plugins
sweep ctl feature disable limbo
sweep ctl feature enable anticheat
```

- Subsystems: `anticheat`, `vanish`, `plugins`, `limbo`.
- Each switch flips an atomic flag checked directly at the subsystem's entry points, so disabling takes effect immediately for active sessions (returning packet handling to the zero-copy passthrough path where applicable).
- Runtime kill switches stay in effect across `reload` / `SIGHUP` until explicitly re-enabled with `feature enable <name>` or the proxy restarts.

## Headless Control Socket (`sweep ctl`)

When running without an interactive stdin console (under `systemd`, Docker, or Kubernetes), set `control_socket` in `sweep.toml` (Unix only):

```toml
control_socket = "sweep.sock"
```

Relative paths are resolved against `sweep.toml`'s directory. Send any console command to the running proxy with `sweep ctl`:

```sh
sweep ctl list
sweep ctl reload
sweep ctl plugin reload all
sweep ctl --socket /opt/sweep/sweep.sock servers
sweep ctl --config /opt/sweep/sweep.toml perm sync
sweep ctl report
```

## Crash Reports and Diagnostic Bundles

Sweep installs a panic hook at startup that automatically writes a crash report bundle when a panic occurs on any thread or Tokio task, while keeping per-session panics contained so other connected players are not disconnected.

- **Automatic crash reports:** written to `<crash_dir>/crash-YYYYMMDD-HHMMSS-<id>.txt`, followed by a single log line pointing to the created file.
- **On-demand diagnostic reports:** run `report` in the console, `sweep ctl report`, or `/sweep report` in game (requires `sweep.command.report`) to generate `<crash_dir>/report-YYYYMMDD-HHMMSS-<id>.txt` without a panic section for non-crash bug reports.
- **Contents:** Sweep version (and git commit if built from git), Rust compiler version, OS/arch, uptime, panic message/location/thread/backtrace (for crashes), online player count and per-protocol/per-server counts, enabled features and loaded plugins (`name` + `version`), the last 200 log lines from an in-memory ring buffer, and a sanitized copy of `sweep.toml`.
- **Automatic sanitization:** keys containing `secret`, `password`, `passwd`, `passphrase`, `token`, `key`, `credential`, `authorization`, or `cookie` are redacted, URL credentials (`user:pass@` and sensitive query parameters) are scrubbed, player IPs are replaced with salted SHA-256 hash prefixes (`ip:<hash>`), and player names are omitted by default.
- **Rate limiting and rotation:** automatic crash reports are limited to at most 10 files per rolling hour, and `crash_dir` retains at most 50 report files (oldest deleted first).

Configure the report directory and privacy behavior in `sweep.toml`:

```toml
[diagnostics]
crash_dir = "crash-reports"
include_player_names = false
```

Relative `crash_dir` paths are resolved against `sweep.toml`'s directory.

## Running in Docker

Multi-arch images (`linux/amd64`, `linux/arm64`) are published to `ghcr.io/00phonix00/sweep`:

```sh
docker run -d --name sweep \
  -p 25565:25565 \
  -e SWEEP_LOG_FORMAT=json \
  -v ./sweep-data:/data \
  ghcr.io/00phonix00/sweep:latest
```

`docker stop` sends `SIGTERM`, which Sweep handles cleanly.

## Running on Pterodactyl

A production Pterodactyl `PTDL_v2` egg is provided at [`deploy/pterodactyl/egg-sweep.json`](https://github.com/00Phonix00/sweep/blob/main/deploy/pterodactyl/egg-sweep.json) ([direct download](https://raw.githubusercontent.com/00Phonix00/sweep/main/deploy/pterodactyl/egg-sweep.json)).

1. Download `egg-sweep.json` from the link above.
2. In the Pterodactyl Admin panel, open **Nests**, select a nest (such as *Minecraft*), click **Import Egg**, and upload `egg-sweep.json`.
3. Create a server using the **Sweep** egg (`ghcr.io/parkervcp/yolks:debian`, supports `x86_64` and `aarch64`).

The install script automatically fetches the matching Linux binary from GitHub Releases, verifies it against `SHA256SUMS`, creates `plugins/`, and generates a starter `sweep.toml` bound to `0.0.0.0:${SERVER_PORT}` (and syncs `bind` to the allocated port on startup). Configurable egg variables:

- `VERSION` (`latest`, or a release tag such as `v0.4.0`)
- `CONFIG_FILE` (`sweep.toml`)
- `LOG_LEVEL` (`sweep=info`, passed via `RUST_LOG`)
- `LOG_FORMAT` (`text` or `json`, passed via `SWEEP_LOG_FORMAT`)
- `AUTO_UPDATE` (`0` or `1`; when `1`, re-downloads `VERSION` on server start)

## Running as a Service (`systemd`)

When standard input reaches EOF, Sweep continues running normally without an interactive console. `SIGTERM` (systemd's default stop signal) and `SIGINT` both trigger a clean shutdown, and `SIGHUP` reloads `sweep.toml`.

Example `/etc/systemd/system/sweep.service`:

```ini
[Unit]
Description=Sweep Minecraft Proxy
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=sweep
Group=sweep
WorkingDirectory=/opt/sweep
ExecStart=/opt/sweep/sweep /opt/sweep/sweep.toml
ExecReload=/bin/kill -HUP $MAINPID
StandardInput=null
Restart=on-failure
RestartSec=5

[Install]
WantedBy=multi-user.target
```

Enable and start the service:

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now sweep
```

View logs with `journalctl -u sweep -f`.

## Zero-downtime restart and upgrades

On Linux and macOS (Unix), the `restart` console command (and `/restart` in game with `sweep.command.restart`) restarts Sweep in place without closing the listening port or dropping 1.20.5+ players:

1. **Stop accepting and drain:** Sweep stops calling `accept` on the listening socket, leaving the socket open (with a kernel backlog of 1024) so new TCP connections queue in the OS backlog instead of failing.
2. **Transfer 1.20.5+ players:** For every player currently in Play on Minecraft **1.20.5+** (protocol 766+) with a current server, Sweep stores a `sweep:resume` cookie containing a signed payload (`HMAC-SHA256`, 60-second expiry, player UUID, and current server name) and sends a `Transfer` packet pointing back to the host and port the client originally connected with (falling back to Sweep's `bind` address).
3. **Disconnect other clients:** Clients older than 1.20.5, as well as connections still in login, configuration, or switching states, are disconnected with `"The proxy is restarting. Please reconnect in a few seconds."`.
4. **Wait up to 5 s and `exec`:** Sweep waits until all active connections close or 5 seconds elapse, then clears `FD_CLOEXEC` on the listening socket, passes `SWEEP_LISTEN_FD` and the signing key (`SWEEP_RESUME_KEY`) in the environment, and `exec`s the binary path resolved from `argv[0]` at startup with the original command-line arguments. Because `exec` keeps the same listening socket and PID, `systemd` and container runtimes do not see the process exit. To upgrade Sweep in place, replace the binary file on disk first and then run `restart`.
5. **Resume:** The new Sweep process adopts the inherited listening socket and signing key. When transferred clients reconnect (handshake intent `3`), Sweep verifies their `sweep:resume` cookie and routes them straight back to the same backend server (if it still exists in `[servers]`, skipping `try`; `choose_server` plugin events still run with it as the proposed server). If `exec` fails, Sweep logs an error and resumes accepting connections.

**What players see:**
- **1.20.5+ players in play:** brief client transfer/connecting screen, then back on the same backend server automatically.
- **Older clients (< 1.20.5) or mid-login/switch:** disconnected with `"The proxy is restarting. Please reconnect in a few seconds."` and must reconnect manually.

**Limits:**
- **Unix only:** only supported on Linux and macOS (on Windows, `restart` prints `"restart is only supported on Linux and macOS"` and does nothing).
- **Client version:** clients older than 1.20.5 cannot be transferred.
- **`accept_transfers` must be `true`:** if `accept_transfers = false` in `sweep.toml`, incoming transfer handshakes are refused with `"Transfers are not accepted on this proxy"`.
- **In-memory state restarts:** plugins are loaded fresh (firing `enable` with `"startup"`), and in-memory proxy state—such as HUD/tab overrides, open proxy menus, limbo sessions, plugin timers, and plugin variables—is reset. Persisted state (`data_*` files, plugin configs, the permissions database, and captured limbo registries) is kept.
