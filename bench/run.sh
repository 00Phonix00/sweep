#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/.." && pwd)
RESULTS_DIR="$SCRIPT_DIR/results"

PROXY_CMD=""
PROXY_CWD=""
ATTACH_PID=""
RUN_NAME=""
ADDR="127.0.0.1:25600"
BOTS=100
RAMP=25
DURATION=60
SWITCH_SERVERS=""
SWITCH_EVERY=""
WARMUP=""
SWARM_BIN="$REPO_ROOT/target/release/examples/swarm"

usage() {
    cat <<'EOF'
Usage: bench/run.sh (--proxy "<cmd>" | --pid <pid>) [options]

Proxy selection (one required):
  --proxy "<cmd>"       Start proxy command in the background and monitor its PID
  --pid <pid>           Attach to an already-running proxy PID (not stopped on exit)
  --cwd <dir>           Working directory for --proxy (e.g. bench/velocity)

Workload options:
  --addr <host:port>    Proxy address for swarm (default: 127.0.0.1:25600)
  --bots <N>            Number of bots (default: 100)
  --ramp <per_sec>      Bot spawn rate per second; 0 spawns all at once (default: 25)
  --duration <secs>     Run duration in seconds (default: 60)
  --switch <a,b>        Alternate /server between two servers
  --switch-every <secs> Seconds between /server switches per bot
  --warmup <secs>       Seconds to wait after proxy is ready (default: 1 for --proxy, 0 for --pid)

Output / binary options:
  --name <name>         Result file prefix (default: derived from proxy command or PID)
  --swarm-bin <path>    Path to swarm binary (default: target/release/examples/swarm)
  -h, --help            Show this help
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --proxy)
            PROXY_CMD=${2:?missing value for --proxy}
            shift 2
            ;;
        --cwd)
            PROXY_CWD=${2:?missing value for --cwd}
            shift 2
            ;;
        --pid)
            ATTACH_PID=${2:?missing value for --pid}
            shift 2
            ;;
        --name)
            RUN_NAME=${2:?missing value for --name}
            shift 2
            ;;
        --addr)
            ADDR=${2:?missing value for --addr}
            shift 2
            ;;
        --bots)
            BOTS=${2:?missing value for --bots}
            shift 2
            ;;
        --ramp)
            RAMP=${2:?missing value for --ramp}
            shift 2
            ;;
        --duration)
            DURATION=${2:?missing value for --duration}
            shift 2
            ;;
        --switch)
            SWITCH_SERVERS=${2:?missing value for --switch}
            shift 2
            ;;
        --switch-every)
            SWITCH_EVERY=${2:?missing value for --switch-every}
            shift 2
            ;;
        --warmup)
            WARMUP=${2:?missing value for --warmup}
            shift 2
            ;;
        --swarm-bin)
            SWARM_BIN=${2:?missing value for --swarm-bin}
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "error: unknown option: $1" >&2
            usage >&2
            exit 1
            ;;
    esac
done

if [ -n "$PROXY_CMD" ] && [ -n "$ATTACH_PID" ]; then
    echo "error: --proxy and --pid are mutually exclusive" >&2
    exit 1
fi
if [ -z "$PROXY_CMD" ] && [ -z "$ATTACH_PID" ]; then
    echo "error: specify either --proxy or --pid" >&2
    usage >&2
    exit 1
fi
if [ -n "$SWITCH_EVERY" ] && [ -z "$SWITCH_SERVERS" ]; then
    echo "error: --switch-every requires --switch <server_a,server_b>" >&2
    exit 1
fi

if [ -z "$WARMUP" ]; then
    if [ -n "$PROXY_CMD" ]; then
        WARMUP=1
    else
        WARMUP=0
    fi
fi

if [ ! -x "$SWARM_BIN" ]; then
    if [ "$SWARM_BIN" = "$REPO_ROOT/target/release/examples/swarm" ]; then
        echo "Building release swarm binary..."
        (cd "$REPO_ROOT" && cargo build --release --example swarm)
    else
        echo "error: swarm binary not found or not executable: $SWARM_BIN" >&2
        exit 1
    fi
fi

mkdir -p "$RESULTS_DIR"

derive_name() {
    if [ -n "$ATTACH_PID" ]; then
        comm=$(ps -o comm= -p "$ATTACH_PID" 2>/dev/null || true)
        comm=$(basename "${comm:-pid-$ATTACH_PID}")
        printf '%s' "$comm" | tr -cs 'A-Za-z0-9._-' '-' | sed 's/^-//;s/-$//'
        return
    fi
    case "$PROXY_CMD" in
        *velocity*) printf 'velocity' ;;
        *sweep*) printf 'sweep' ;;
        *)
            first=${PROXY_CMD%% *}
            first=$(basename "$first")
            printf '%s' "$first" | tr -cs 'A-Za-z0-9._-' '-' | sed 's/^-//;s/-$//'
            ;;
    esac
}

if [ -z "$RUN_NAME" ]; then
    RUN_NAME=$(derive_name)
    if [ -z "$RUN_NAME" ]; then
        RUN_NAME="proxy"
    fi
fi

DATE_STAMP=$(date +%Y%m%d-%H%M%S)
CSV_PATH="$RESULTS_DIR/${RUN_NAME}-${DATE_STAMP}.csv"
PROXY_LOG="$RESULTS_DIR/${RUN_NAME}-${DATE_STAMP}.proxy.log"
SWARM_LOG="$RESULTS_DIR/${RUN_NAME}-${DATE_STAMP}.swarm.log"
CPU_TMP=$(mktemp "${TMPDIR:-/tmp}/sweep-bench-cpu.XXXXXX")

PROXY_PID=""
OWNED_PROXY=0
SWARM_PID=""

cleanup() {
    rm -f "$CPU_TMP"
    if [ -n "$SWARM_PID" ] && kill -0 "$SWARM_PID" 2>/dev/null; then
        kill "$SWARM_PID" 2>/dev/null || true
        wait "$SWARM_PID" 2>/dev/null || true
    fi
    if [ "$OWNED_PROXY" -eq 1 ] && [ -n "$PROXY_PID" ] && kill -0 "$PROXY_PID" 2>/dev/null; then
        kill "$PROXY_PID" 2>/dev/null || true
        waited=0
        while kill -0 "$PROXY_PID" 2>/dev/null && [ "$waited" -lt 25 ]; do
            sleep 0.2
            waited=$((waited + 1))
        done
        if kill -0 "$PROXY_PID" 2>/dev/null; then
            kill -9 "$PROXY_PID" 2>/dev/null || true
        fi
        wait "$PROXY_PID" 2>/dev/null || true
    fi
}
trap cleanup EXIT INT TERM

launch_proxy() {
    cwd_prefix=""
    if [ -n "$PROXY_CWD" ]; then
        cwd_prefix="cd $(printf '%q' "$PROXY_CWD") && "
    fi
    case "$PROXY_CMD" in
        *'&&'*|*'||'*|*';'*|*'|'*)
            bash -c "${cwd_prefix}${PROXY_CMD}" </dev/null >"$PROXY_LOG" 2>&1 &
            ;;
        *=*)
            first=${PROXY_CMD%% *}
            if [ "${first#*=}" != "$first" ]; then
                bash -c "${cwd_prefix}exec env $PROXY_CMD" </dev/null >"$PROXY_LOG" 2>&1 &
            else
                bash -c "${cwd_prefix}exec $PROXY_CMD" </dev/null >"$PROXY_LOG" 2>&1 &
            fi
            ;;
        *)
            bash -c "${cwd_prefix}exec $PROXY_CMD" </dev/null >"$PROXY_LOG" 2>&1 &
            ;;
    esac
    PROXY_PID=$!
    OWNED_PROXY=1
}

wait_for_proxy() {
    host=${ADDR%:*}
    port=${ADDR##*:}
    if command -v nc >/dev/null 2>&1; then
        tries=0
        while [ "$tries" -lt 75 ]; do
            if ! kill -0 "$PROXY_PID" 2>/dev/null; then
                echo "error: proxy exited before becoming ready (see $PROXY_LOG):" >&2
                tail -n 30 "$PROXY_LOG" >&2 || true
                exit 1
            fi
            if nc -z "$host" "$port" >/dev/null 2>&1; then
                return 0
            fi
            sleep 0.2
            tries=$((tries + 1))
        done
        echo "error: timed out waiting for proxy on $ADDR (see $PROXY_LOG)" >&2
        exit 1
    else
        sleep 2
        if ! kill -0 "$PROXY_PID" 2>/dev/null; then
            echo "error: proxy exited before becoming ready (see $PROXY_LOG):" >&2
            tail -n 30 "$PROXY_LOG" >&2 || true
            exit 1
        fi
    fi
}

if [ -n "$PROXY_CMD" ]; then
    echo "Starting proxy: $PROXY_CMD"
    launch_proxy
    wait_for_proxy
    echo "Proxy PID: $PROXY_PID (log: $PROXY_LOG)"
else
    PROXY_PID=$ATTACH_PID
    if ! ps -p "$PROXY_PID" >/dev/null 2>&1; then
        echo "error: PID $PROXY_PID is not running" >&2
        exit 1
    fi
    echo "Attached to proxy PID: $PROXY_PID"
fi

if [ "$WARMUP" -gt 0 ] 2>/dev/null; then
    echo "Warmup: ${WARMUP}s..."
    sleep "$WARMUP"
fi

SWARM_ARGS=("$ADDR" "$BOTS" "--duration" "$DURATION")
if [ "$RAMP" != "0" ]; then
    SWARM_ARGS+=("--ramp" "$RAMP")
fi
if [ -n "$SWITCH_SERVERS" ]; then
    SWARM_ARGS+=("--switch" "$SWITCH_SERVERS")
    if [ -n "$SWITCH_EVERY" ]; then
        SWARM_ARGS+=("--switch-every" "$SWITCH_EVERY")
    fi
fi

printf 'timestamp,elapsed_s,rss_kb,rss_mb,cpu_pct\n' >"$CSV_PATH"
: >"$SWARM_LOG"

echo "Running swarm: $SWARM_BIN ${SWARM_ARGS[*]}"
"$SWARM_BIN" "${SWARM_ARGS[@]}" >"$SWARM_LOG" 2>&1 &
SWARM_PID=$!

elapsed=0
seen_lines=0
proxy_died=0

while kill -0 "$SWARM_PID" 2>/dev/null; do
    if ! ps_out=$(ps -o rss=,%cpu= -p "$PROXY_PID" 2>/dev/null); then
        proxy_died=1
        echo "error: proxy PID $PROXY_PID exited during benchmark" >&2
        break
    fi
    parsed=$(printf '%s\n' "$ps_out" | awk 'NF >= 2 { printf "%d %.1f", $1, $2; exit }')
    if [ -n "$parsed" ]; then
        rss_kb=${parsed%% *}
        cpu_pct=${parsed#* }
        rss_mb=$(awk -v k="$rss_kb" 'BEGIN { printf "%.2f", k / 1024.0 }')
        ts=$(date +%Y-%m-%dT%H:%M:%S)
        printf '%s,%d,%d,%s,%s\n' "$ts" "$elapsed" "$rss_kb" "$rss_mb" "$cpu_pct" >>"$CSV_PATH"
    fi

    new_count=$(awk 'END { print NR }' "$SWARM_LOG")
    if [ "$new_count" -gt "$seen_lines" ]; then
        awk -v prev="$seen_lines" 'NR > prev { print }' "$SWARM_LOG"
        seen_lines=$new_count
    fi

    sleep 1
    elapsed=$((elapsed + 1))
done

swarm_rc=0
if [ "$proxy_died" -eq 1 ]; then
    kill "$SWARM_PID" 2>/dev/null || true
    wait "$SWARM_PID" 2>/dev/null || true
    swarm_rc=1
else
    wait "$SWARM_PID" || swarm_rc=$?
fi
SWARM_PID=""

new_count=$(awk 'END { print NR }' "$SWARM_LOG")
if [ "$new_count" -gt "$seen_lines" ]; then
    awk -v prev="$seen_lines" 'NR > prev { print }' "$SWARM_LOG"
fi

ramp_secs=$(awk -v bots="$BOTS" -v ramp="$RAMP" 'BEGIN {
    if (ramp <= 0) {
        print 0;
    } else {
        v = bots / ramp;
        c = int(v);
        if (v > c) c += 1;
        print c;
    }
}')

samples=$(awk -F',' 'NR > 1 { n++ } END { print n + 0 }' "$CSV_PATH")
if [ "$samples" -eq 0 ]; then
    echo "error: no ps samples collected in $CSV_PATH" >&2
    exit 1
fi

awk -F',' 'NR > 1 { print $5 }' "$CSV_PATH" | sort -n >"$CPU_TMP"
p95_cpu=$(awk -v n="$samples" '
    BEGIN {
        idx = int((95 * n + 99) / 100);
        if (idx < 1) idx = 1;
        if (idx > n) idx = n;
    }
    NR == idx { printf "%.1f", $1; exit }
' "$CPU_TMP")

summary_line=$(awk -F',' -v ramp_s="$ramp_secs" '
NR > 1 {
    elapsed = $2 + 0;
    rss = $3 + 0;
    cpu = $5 + 0;
    if (rss > peak_rss) peak_rss = rss;
    all_rss_sum += rss;
    all_n++;
    cpu_sum += cpu;
    if (elapsed >= ramp_s) {
        post_rss_sum += rss;
        post_n++;
    }
}
END {
    if (post_n > 0) {
        avg_rss = post_rss_sum / post_n;
        note = "after ramp";
    } else {
        avg_rss = all_rss_sum / all_n;
        note = "all samples";
    }
    avg_cpu = cpu_sum / all_n;
    printf "%.1f|%d|%.1f|%d|%.1f|%s",
        peak_rss / 1024.0, peak_rss,
        avg_rss / 1024.0, int(avg_rss + 0.5),
        avg_cpu, note;
}
' "$CSV_PATH")

IFS='|' read -r peak_mb peak_kb avg_rss_mb avg_rss_kb avg_cpu rss_note <<EOF
$summary_line
EOF

echo ""
echo "=== Benchmark Summary ($RUN_NAME) ==="
echo "Samples:            $samples (ramp cutoff: ${ramp_secs}s)"
echo "Peak RSS:           ${peak_mb} MiB (${peak_kb} KiB)"
echo "Avg RSS ($rss_note): ${avg_rss_mb} MiB (${avg_rss_kb} KiB)"
echo "Avg CPU%:           ${avg_cpu}%"
echo "p95 CPU%:           ${p95_cpu}%"
echo "CSV:                $CSV_PATH"
echo "Swarm log:          $SWARM_LOG"
if [ "$OWNED_PROXY" -eq 1 ]; then
    echo "Proxy log:          $PROXY_LOG"
fi

exit "$swarm_rc"
