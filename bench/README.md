# Sweep Benchmarks

This directory documents both:

1. **Self-contained Rust microbenchmarks** ([`../benches/codec_packets.rs`](../benches/codec_packets.rs)) — zero external servers or JVMs required; measures Sweep's `codec`, `packets`, and `seamless` hot paths directly.
2. **Live-Paper Sweep vs. Velocity harness** (below) — compares resident memory (RSS) and CPU usage under identical multi-bot workloads against live Minecraft backends.

---

## Self-Contained Microbenchmarks (`codec` & `packets`)

`benches/codec_packets.rs` is a standalone, dependency-free Cargo benchmark (`harness = false`) covering Sweep's per-packet hot paths:

- **AES-128 CFB8 encrypt & decrypt throughput** (`src/codec.rs`, 64 B / 1 KiB / 16 KiB buffers)
- **Compressed packet relay vs. `RawPacket` passthrough** (`src/codec.rs`, 4 KiB & 32 KiB chunk payloads over local loopback TCP with compression threshold 256)
- **`cb_map_chunk` header peek vs. full zlib decode** (`RawPacket::peek_payload::<8>()` vs. `RawPacket::decode()`)
- **Entity-ID layout lookup & packet rewriting** (`src/packets.rs` + `src/seamless.rs`: `LayoutTable::get`, `VarInt0` hit/miss, `Destroy`, `Damage`, `Passengers`, `IntInt`)

### Running the Microbenchmarks

```bash
# Full release-mode microbenchmark suite
cargo bench --bench codec_packets

# Quick smoke run (reduced iteration counts)
cargo bench --bench codec_packets -- --smoke

# Filter to a subset by benchmark name substring
cargo bench --bench codec_packets -- --filter cfb8
cargo bench --bench codec_packets -- --filter relay
cargo bench --bench codec_packets -- --filter entity_rewrite
```

---

## Live-Paper Sweep vs. Velocity Benchmark Harness

This directory contains the benchmark configuration and runner for comparing **Sweep** and **Velocity** on resident memory (RSS) and CPU usage under identical bot workloads.

## Contents

- [sweep.toml](file:///Users/mac/Documents/Sweep/bench/sweep.toml) — Sweep benchmark config (`127.0.0.1:25600`, `online_mode = false`, modern forwarding, `seamless_switch = true`, per-IP rate limits disabled).
- [run.sh](file:///Users/mac/Documents/Sweep/bench/run.sh) — Cross-platform (macOS + Linux) harness that launches a proxy (or attaches to a PID), runs the bot swarm, samples `ps -o rss=,%cpu= -p PID` every second, writes `bench/results/<name>-<date>.csv`, and prints a summary.
- [../examples/swarm.rs](file:///Users/mac/Documents/Sweep/examples/swarm.rs) — Lightweight 1.21.11 (protocol 774, offline mode) multi-bot load generator (`Bot0001`...).

## 1. Build Sweep and the Swarm Generator

```bash
cargo build --release
cargo build --release --example swarm
```

## 2. Backend Setup (Shared by Both Proxies)

Run two Minecraft 1.21.11 backend servers locally on the same machine or LAN:

- `lobby`: `127.0.0.1:30066`
- `survival`: `127.0.0.1:30067`

On both backends:

1. In `server.properties`:
   ```properties
   online-mode=false
   ```
2. In `config/paper-global.yml` (Paper) so both proxies use identical modern forwarding:
   ```yaml
   proxies:
     velocity:
       enabled: true
       online-mode: false
       secret: "bench-forwarding-secret"
   ```

Restart or reset both backends between runs so idle world entities/chunks start in the same state.

## 3. Velocity Setup

Download `velocity-3.x.x-all.jar` yourself from PaperMC and place it in `bench/velocity/`:

```text
bench/
  velocity/
    velocity.jar
    velocity.toml
    forwarding.secret
```

Create `bench/velocity/forwarding.secret` with the exact same secret as `bench/sweep.toml`:

```text
bench-forwarding-secret
```

Create `bench/velocity/velocity.toml` matching `bench/sweep.toml`:

```toml
config-version = "2.7"
bind = "127.0.0.1:25600"
motd = "Velocity benchmark"
show-max-players = 5000
online-mode = false
force-key-authentication = false
prevent-client-proxy-connections = false
player-info-forwarding-mode = "modern"
forwarding-secret-file = "forwarding.secret"
announce-forge = false
kick-existing-players = false
ping-passthrough = "DISABLED"
sample-players-in-ping = false

[servers]
lobby = "127.0.0.1:30066"
survival = "127.0.0.1:30067"
try = ["lobby"]

[forced-hosts]

[advanced]
compression-threshold = 256
compression-level = -1
login-ratelimit = 0
connection-timeout = 5000
read-timeout = 30000
haproxy-protocol = false
tcp-fast-open = false
bungee-plugin-message-channel = true
show-ping-requests = false
failover-on-unexpected-disconnect = true
announce-proxy-commands = true
log-command-executions = false
log-player-connections = false
```

## 4. Fair Comparison Guidelines

To compare Sweep and Velocity fairly:

1. **Same backends and settings**: Both proxies connect to the same two backends at `127.0.0.1:30066` and `127.0.0.1:30067`, with `online-mode = false`, `compression-threshold = 256`, modern forwarding (`bench-forwarding-secret`), and rate limiting disabled.
2. **Same bot workload**: Use the exact same `--bots`, `--ramp`, `--duration`, `--switch`, and `--switch-every` flags across every proxy configuration.
3. **Warmup**:
   - Run one throwaway warmup pass before recording numbers (especially important for Velocity so the JVM JIT compiles hot Netty/packet paths before measurement). Example:
     ```bash
     bench/run.sh --cwd bench/velocity \
       --proxy "java -Xms512M -Xmx512M -jar velocity.jar" \
       --name warmup --bots 50 --ramp 25 --duration 30
     ```
   - Or attach `--pid` to an already-warmed Velocity process after running a 30 s warmup swarm against it.
4. **Velocity JVM configurations to test**:
   - **Default JVM flags**: `java -jar velocity.jar` (shows out-of-the-box ergonomics, where the JVM often reserves a large default heap based on host RAM).
   - **Tuned `-Xms`/`-Xmx` flags**: `java -Xms512M -Xmx512M -XX:+UseG1GC -XX:G1HeapRegionSize=4M -XX:+UnlockExperimentalVMOptions -XX:+ParallelRefProcEnabled -XX:+AlwaysPreTouch -jar velocity.jar` (caps heap size and pre-touches memory for predictable GC pauses and RSS). You can also test `-Xms256M -Xmx256M` for small bot counts.
5. **Sweep switching modes**: `bench/sweep.toml` defaults to `seamless_switch = true`. When comparing server-switch CPU/latency, note whether Sweep ran with `seamless_switch = true` (no client reconfiguration) or `seamless_switch = false` (full reconfiguration matching Velocity).
6. **OS `ps` behavior**: `ps -o rss=,%cpu=` reports resident memory in KiB on both macOS and Linux. On macOS, `%cpu` is a recent-window decaying average; on Linux (`procps`), `%cpu` is process-lifetime CPU time divided by elapsed time. Always compare runs measured on the same OS.

## 5. Running Benchmarks

### Steady-state + switching workload (example: 200 bots, 25/s ramp, 120 s, `/server` every 30 s)

**Sweep:**

```bash
bench/run.sh \
  --proxy "target/release/sweep bench/sweep.toml" \
  --name sweep \
  --bots 200 --ramp 25 --duration 120 \
  --switch lobby,survival --switch-every 30
```

**Velocity (default JVM flags):**

```bash
bench/run.sh \
  --cwd bench/velocity \
  --proxy "java -jar velocity.jar" \
  --name velocity-default \
  --bots 200 --ramp 25 --duration 120 \
  --switch lobby,survival --switch-every 30
```

**Velocity (tuned `-Xms512M -Xmx512M`):**

```bash
bench/run.sh \
  --cwd bench/velocity \
  --proxy "java -Xms512M -Xmx512M -XX:+UseG1GC -XX:G1HeapRegionSize=4M -XX:+UnlockExperimentalVMOptions -XX:+ParallelRefProcEnabled -XX:+AlwaysPreTouch -jar velocity.jar" \
  --name velocity-tuned-512m \
  --bots 200 --ramp 25 --duration 120 \
  --switch lobby,survival --switch-every 30
```

**Attach to an already-running proxy PID (useful after manual JVM warmup):**

```bash
bench/run.sh --pid 12345 --name velocity-warm \
  --bots 200 --ramp 25 --duration 120 \
  --switch lobby,survival --switch-every 30
```

**Run `swarm` directly without `run.sh`:**

```bash
target/release/examples/swarm 127.0.0.1:25600 200 \
  --ramp 25 --duration 120 --switch lobby,survival --switch-every 30
```

## 6. Results Table Template

Copy and fill in one table per bot count / workload:

- **Host / OS**: `<CPU, RAM, OS>`
- **Backends**: `<e.g. Paper 1.21.11 x2 on localhost>`
- **Workload**: `<N bots, ramp R/s, duration Ds, switch every Ss>`

| Proxy / Variant | Peak RSS (MiB) | Avg RSS After Ramp (MiB) | Avg CPU (%) | p95 CPU (%) | Avg Join (ms) | Switches Done | Failed |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Sweep (`seamless_switch = true`) | | | | | | | |
| Sweep (`seamless_switch = false`) | | | | | | | |
| Velocity (default JVM) | | | | | | | |
| Velocity (`-Xms512M -Xmx512M`, warmed) | | | | | | | |
