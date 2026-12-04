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
