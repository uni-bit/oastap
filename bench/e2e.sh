#!/usr/bin/env bash
# End-to-end loopback latency benchmark comparing direct upstream vs `specwatch proxy`.
# Requires: `cargo` (gnu target recommended), `curl`, `python3`, and `oha` with `--worker-threads`.
set -euo pipefail

DURATION="${DURATION:-30s}"
CONCURRENCY="${CONCURRENCY:-64}"
RATE="${RATE:-10000}"
ROUNDS="${ROUNDS:-3}"
WARMUP="${WARMUP:-2s}"
OHA_THREADS="${OHA_THREADS:-2}"
STRICT="${STRICT:-0}"
UPSTREAM_ADDR="${UPSTREAM_ADDR:-127.0.0.1:18080}"
SPEC="${SPEC:-examples/drift-demo/openapi.yaml}"

for tool in cargo curl oha python3; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "error: '$tool' not found in PATH" >&2
    exit 1
  fi
done
if [[ ! "$ROUNDS" =~ ^[1-9][0-9]*$ || ! "$RATE" =~ ^[1-9][0-9]*$ || ! "$STRICT" =~ ^[01]$ ]]; then
  echo "error: RATE and ROUNDS must be positive integers; STRICT must be 0 or 1" >&2
  exit 1
fi

echo "==> Building release binaries (specwatch + drift-demo upstream)"
cargo build --release --locked --bin specwatch --bin specwatch-drift-demo

RUN_DIR="$(mktemp -d)"
READY_FILE="${RUN_DIR}/ready"
BIN_DIR="${CARGO_TARGET_DIR:-target}/release"
cleanup() {
  [[ -n "${PROXY_PID:-}" ]] && kill "$PROXY_PID" 2>/dev/null || true
  [[ -n "${UPSTREAM_PID:-}" ]] && kill "$UPSTREAM_PID" 2>/dev/null || true
  [[ -n "${PROXY_PID:-}" ]] && wait "$PROXY_PID" 2>/dev/null || true
  [[ -n "${UPSTREAM_PID:-}" ]] && wait "$UPSTREAM_PID" 2>/dev/null || true
  rm -rf -- "$RUN_DIR"
}
trap cleanup EXIT

if curl --noproxy '*' --max-time 1 -sS "http://${UPSTREAM_ADDR}/v1/pets/1" >/dev/null 2>&1; then
  echo "error: upstream address is already serving HTTP: $UPSTREAM_ADDR" >&2
  exit 1
fi
echo "==> Starting upstream on http://${UPSTREAM_ADDR}"
DEMO_LISTEN="$UPSTREAM_ADDR" "$BIN_DIR/specwatch-drift-demo" &
UPSTREAM_PID=$!
for _ in $(seq 1 50); do
  if curl --noproxy '*' --max-time 1 -fsS "http://${UPSTREAM_ADDR}/v1/pets/1" >/dev/null 2>&1; then break; fi
  if ! kill -0 "$UPSTREAM_PID" 2>/dev/null; then
    echo "error: demo upstream exited before becoming ready" >&2
    exit 1
  fi
  sleep 0.1
done
curl --noproxy '*' --max-time 1 -fsS "http://${UPSTREAM_ADDR}/v1/pets/1" >/dev/null

echo "==> Starting specwatch proxy"
"$BIN_DIR/specwatch" proxy \
  --spec "$SPEC" \
  --upstream "http://${UPSTREAM_ADDR}" \
  --listen 127.0.0.1:0 \
  --ready-file "$READY_FILE" \
  --live off \
  --fail-on never \
  --format json >"$RUN_DIR/proxy-report.json" &
PROXY_PID=$!

for _ in $(seq 1 50); do
  [[ -s "$READY_FILE" ]] && break
  if ! kill -0 "$PROXY_PID" 2>/dev/null; then
    echo "error: specwatch proxy exited before becoming ready" >&2
    exit 1
  fi
  sleep 0.1
done
if [[ ! -s "$READY_FILE" ]]; then
  echo "error: specwatch proxy did not become ready" >&2
  exit 1
fi
PROXY_URL="$(cat "$READY_FILE")"

echo "==> Fixed rate: $RATE req/s, $CONCURRENCY connections, $DURATION × $ROUNDS pairs"
oha --version
if [[ "$(uname -s)" == Linux && -r /sys/fs/cgroup/cpu.max ]]; then
  echo "==> CPU quota/period: $(cat /sys/fs/cgroup/cpu.max)"
fi
run_load() {
  oha -z "$1" -q "$RATE" -c "$CONCURRENCY" --worker-threads "$OHA_THREADS" \
    --http-version 1.1 --latency-correction --wait-ongoing-requests-after-deadline \
    -t 3s --no-tui --output-format json "$2/v1/pets/1"
}

run_load "$WARMUP" "http://$UPSTREAM_ADDR" >/dev/null
run_load "$WARMUP" "$PROXY_URL" >/dev/null
for ((i = 1; i <= ROUNDS; i++)); do
  echo "==> Measuring pair $i/$ROUNDS"
  if ((i % 2 == 1)); then
    run_load "$DURATION" "http://$UPSTREAM_ADDR" >"$RUN_DIR/direct-$i.json"
    run_load "$DURATION" "$PROXY_URL" >"$RUN_DIR/proxy-$i.json"
  else
    run_load "$DURATION" "$PROXY_URL" >"$RUN_DIR/proxy-$i.json"
    run_load "$DURATION" "http://$UPSTREAM_ADDR" >"$RUN_DIR/direct-$i.json"
  fi
done
kill -TERM "$PROXY_PID"
wait "$PROXY_PID"
unset PROXY_PID
python3 - "$RUN_DIR" "$RATE" "$ROUNDS" "$STRICT" <<'PY'
import json
import math
from pathlib import Path
from statistics import median
import sys

run_dir, rate, rounds, strict = Path(sys.argv[1]), *map(int, sys.argv[2:])

def read(name):
    return json.loads((run_dir / f"{name}.json").read_text())

def result(name):
    output = read(name)
    p99 = output["latencyPercentiles"]["p99"] * 1000
    ok_rps = output["statusCodeDistribution"].get("200", 0) / output["summary"]["total"]
    errors = sum(output["errorDistribution"].values())
    non_200 = sum(n for code, n in output["statusCodeDistribution"].items() if code != "200")
    return p99, ok_rps, errors + non_200

deltas = []
valid = True
for index in range(1, rounds + 1):
    direct, direct_rate, direct_errors = result(f"direct-{index}")
    proxy, proxy_rate, proxy_errors = result(f"proxy-{index}")
    delta = proxy - direct
    deltas.append(delta)
    valid &= (
        math.isfinite(delta)
        and min(direct_rate, proxy_rate) >= rate * 0.99
        and direct_errors + proxy_errors == 0
    )
    print(
        f"Pair {index}: p99 {direct:.3f} ms direct, {proxy:.3f} ms proxied, {delta:+.3f} ms delta; "
        f"HTTP 200 req/s {direct_rate:.0f}/{proxy_rate:.0f}; errors {direct_errors}/{proxy_errors}"
    )

summary = read("proxy-report")["input"]
checked = summary["exchanges_checked"]
total = summary["exchanges_total"]
dropped = summary["dropped"]
skipped = summary["exchanges_skipped"]
truncated = summary["truncated_bodies"]
print(f"Proxy including warmup: checked={checked}, total={total}, dropped={dropped}, skipped={skipped}, truncated={truncated}")
valid &= checked > 0 and checked == total and dropped == 0 and skipped == 0 and truncated == 0
paired_median = median(deltas)
print(f"Median paired p99 delta: {paired_median:+.3f} ms")
if not valid:
    sys.exit("Invalid comparison: rate below 99% of target, HTTP errors, or incomplete verification")
if rate != 10000:
    print("Diagnostic only: the latency target applies at 10,000 req/s")
    if strict:
        sys.exit("STRICT=1 requires RATE=10000")
else:
    print("All pairs meet +1 ms target" if max(deltas) < 1 else "At least one pair missed +1 ms target")
    if strict and max(deltas) >= 1:
        sys.exit(1)
PY
