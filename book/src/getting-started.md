# Getting Started

## Download or Build

Prebuilt binaries for Linux (`x86_64`, `aarch64`), macOS (Apple Silicon), and Windows (`x86_64`) are published on the [GitHub Releases](https://github.com/00Phonix00/sweep/releases) page.

On Linux and macOS, mark the downloaded binary as executable:

```sh
chmod +x ./sweep-*
```

On macOS, Gatekeeper may block an unsigned binary until you clear its quarantine attribute:

```sh
xattr -d com.apple.quarantine sweep-macos-aarch64
```

To build from source instead:

```sh
cargo build --release
```

The compiled binary is written to `target/release/sweep`.

### Docker

Multi-architecture container images (`linux/amd64` and `linux/arm64`) are published to GitHub Container Registry:

```sh
docker run -d --name sweep \
  -p 25565:25565 \
  -v ./sweep-data:/data \
  ghcr.io/00phonix00/sweep:latest
```

## First Run

Run Sweep with no arguments to use `./sweep.toml`, or pass a custom config path:

```sh
./sweep
# or
./sweep path/to/sweep.toml
```

Useful CLI options:

- `-h`, `--help` — show usage and exit.
- `-V`, `--version` — print the Sweep version and exit.
- `--check [CONFIG_PATH]` — validate `sweep.toml` (or the given path) and exit without starting (`0` on success, `1` on config error).
- `--log-format <text|json>` — switch log output between human-readable text (default) and structured JSON (also configurable via `SWEEP_LOG_FORMAT=json`).
- `sweep ctl [--socket <PATH> | --config <PATH>] <COMMAND...>` — send a console command to a running Sweep instance over its Unix `control_socket`.

On the first run, if the config file does not exist yet, Sweep creates a commented `sweep.toml` with a randomly generated 24-character `forwarding_secret` and starts listening on `0.0.0.0:25565`.

Set `RUST_LOG=debug` in the environment if you need more detailed logs (the default log level is `info`).

## Connecting Backend Servers

Every backend server behind Sweep must disable Mojang authentication in its `server.properties`:

```properties
online-mode=false
```

Then configure player-info forwarding on each backend to match `forwarding` in `sweep.toml`.

### Modern Forwarding (Paper, Recommended)

Keep `forwarding = "modern"` in `sweep.toml` and copy the generated `forwarding_secret`. On each Paper backend, edit `config/paper-global.yml`:

```yaml
proxies:
  velocity:
    enabled: true
    online-mode: true
    secret: "<same forwarding_secret as sweep.toml>"
```

Set `online-mode` in `config/paper-global.yml` to match `online_mode` in `sweep.toml`.

### Legacy Forwarding (Spigot / Paper)

Set `forwarding = "legacy"` in `sweep.toml`. On each backend, edit `spigot.yml`:

```yaml
settings:
  bungeecord: true
```

### No Forwarding

If you set `forwarding = "none"`, backends receive offline-mode UUIDs and see the proxy's address instead of the player's real IP.
