# Operations

## PROXY Protocol

Enable `proxy_protocol = true` in `sweep.toml` when Sweep sits behind TCPShield, HAProxy, nginx, or another load balancer that prepends a PROXY protocol header.

- Sweep supports both PROXY protocol **v1** (text) and **v2** (binary), extracting the client's IPv4 or IPv6 source address and port.
- Only enable `proxy_protocol = true` when every connection to Sweep's `bind` port arrives through your trusted upstream proxy. If untrusted clients can reach Sweep directly, they can spoof their IP address with a crafted header, and plain Minecraft handshakes without a PROXY header will be rejected.

## Forced Hosts

Use `[forced_hosts]` to route players to specific servers based on the hostname they used to connect:

```toml
[forced_hosts]
"survival.example.com" = ["survival"]
```

- Hostnames are matched case-insensitively, ignoring any trailing dot and Forge/FML markers.
- Sweep tries the servers listed for the matched host in order; if none can be reached, it falls back to `try`.

## Backend Status

Sweep pings every configured backend server every 10 seconds in the background (with a 3-second timeout) using the standard Minecraft server list ping:

- Servers known to be offline are greyed out and unclickable in `/server`, marked offline in `/server` tab completion and in the console `servers` command, and tried last when players join or fall back.
- Transitions between online and offline are logged by Sweep.

## Metrics

Sweep includes a `[metrics]` section in `sweep.toml` for Prometheus metrics at `http://<bind>/metrics`:

```toml
[metrics]
enabled = false
bind = "127.0.0.1:9225"
```

Keep the metrics bind address private (for example bound to `127.0.0.1` or an internal network interface).

## Running as a Service (`systemd`)

When standard input reaches EOF, Sweep continues running normally without an interactive console. Sending `SIGINT` triggers a clean shutdown (kicking connected players with a shutdown message before exiting).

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
StandardInput=null
KillSignal=SIGINT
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
