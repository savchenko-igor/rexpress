#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: scripts/bench.sh [options]

Load test for an example app, examples/basic unless -a names another: builds
it in release mode, starts the server, loads it with oha, stops the server,
then prints every oha report and a summary table. With no options it prints
this help.

Options:
  -s, --server-cpus LIST  CPUs for the server, passed to taskset -c as is:
                          0-7, 1,2,3 or 0-3,8-11; "all" = no pinning.   [0-7]
                          The server starts one worker per CPU in LIST.
  -c, --client-cpus LIST  CPUs for oha, same format.                     [8-19]
  -n, --requests N        send N requests in each run instead of running
                          for a fixed time: 1000, 100000, 1000000 (or 10k, 1m)
  -z, --duration TIME     how long each run lasts: 10s, 1m.              [10s]
  -q, --rate N            hold the load at N requests per second (over all
                          connections). Without it oha sends requests as fast
                          as the server answers them.
  -p, --conns LIST        connection counts, one keep-alive run for each:
                          "100 250 500" or 100,250,500. The example server
                          accepts at most 1000 connections.              [100,250,500]
  -k, --no-keepalive N    connections for one extra run that opens a new
                          connection for every request; 0 = skip it.     [100]
  -a, --app NAME          the example to load: basic, or handler-threads,
                          whose handlers wait 5 ms on a database.        [basic]
  -e, --endpoint PATH     path to request.  [/api/status, or /users/1 for handler-threads]
  -t, --handler-threads N for -a handler-threads: run handlers on N handler
                          threads; 0 = on the workers' event loops.      [128]
  -h, --help              print this help

Options also take the form --option=value. -n and -z exclude each other.

Examples:
  scripts/bench.sh -z 10s
      all defaults: server on CPUs 0-7 (8 workers), oha on CPUs 8-19,
      10 seconds per run

  scripts/bench.sh -s 0-3 -c 4-19 -z 10s
      server on 4 CPUs (4 workers), oha on the rest

  scripts/bench.sh -s 1,2,3 -n 1000000
      server on CPUs 1, 2 and 3; one million requests in each run

  scripts/bench.sh -n 1000 -p 10 -k 0
      quick check: 1000 requests over 10 connections, no run without keep-alive

  scripts/bench.sh -q 100000 -z 30s -p 200 -k 0
      hold 100 000 requests per second for 30 seconds and watch the latency

  scripts/bench.sh -q 1000 -n 10000 -p 10
      gentle load: 10 000 requests at 1000 requests per second

  scripts/bench.sh -s all -c all -z 10s
      no pinning: the server (one worker per CPU) and oha share all CPUs

  scripts/bench.sh -e /api/users -n 1m
      load another endpoint

  scripts/bench.sh -a handler-threads -p 100 -k 0
      handlers that wait 5 ms on a database, on 128 handler threads

  scripts/bench.sh -a handler-threads -t 0 -p 100 -k 0
      the same handlers on the workers' event loops, to compare
EOF
}

die() {
  echo "bench.sh: $*" >&2
  exit 1
}

if [[ $# -eq 0 ]]; then
  usage
  exit 0
fi

SERVER_CPUS=0-7
CLIENT_CPUS=8-19
REQUESTS=
DURATION=
RATE=
CONNS="100 250 500"
NO_KEEPALIVE_C=100
APP=basic
ENDPOINT=
HANDLER_THREADS=

while [[ $# -gt 0 ]]; do
  case $1 in
    -h | --help) usage; exit 0 ;;
    --*=*) set -- "${1%%=*}" "${1#*=}" "${@:2}"; continue ;;
    -s | --server-cpus) var=SERVER_CPUS ;;
    -c | --client-cpus) var=CLIENT_CPUS ;;
    -n | --requests) var=REQUESTS ;;
    -z | --duration) var=DURATION ;;
    -q | --rate) var=RATE ;;
    -p | --conns) var=CONNS ;;
    -k | --no-keepalive) var=NO_KEEPALIVE_C ;;
    -a | --app) var=APP ;;
    -e | --endpoint) var=ENDPOINT ;;
    -t | --handler-threads) var=HANDLER_THREADS ;;
    *) die "unknown option '$1' (see --help)" ;;
  esac
  [[ $# -ge 2 ]] || die "$1 needs a value (see --help)"
  printf -v "$var" '%s' "$2"
  shift 2
done

is_count() { [[ $1 =~ ^[1-9][0-9]*$ ]]; }

check_cpus() {
  local option=$1 list=$2
  if [[ -n $list ]] && ! taskset -c "$list" true 2>/dev/null; then
    die "$option: taskset does not accept '$list' (CPUs on this machine: $(lscpu | sed -n 's/^On-line CPU(s) list: *//p'))"
  fi
}

[[ $SERVER_CPUS == all ]] && SERVER_CPUS=
[[ $CLIENT_CPUS == all ]] && CLIENT_CPUS=
check_cpus --server-cpus "$SERVER_CPUS"
check_cpus --client-cpus "$CLIENT_CPUS"

if [[ -n $REQUESTS && -n $DURATION ]]; then
  die "give either --requests or --duration, not both"
fi
if [[ -n $REQUESTS && ! $REQUESTS =~ ^[1-9][0-9]*[km]?$ ]]; then
  die "--requests: expected a number such as 1000, 100000 or 1m, got '$REQUESTS'"
fi
if [[ -n $RATE ]] && ! is_count "$RATE"; then
  die "--rate: expected requests per second such as 1000 or 100000, got '$RATE'"
fi
read -ra CONN_LIST <<<"${CONNS//,/ }"
[[ ${#CONN_LIST[@]} -gt 0 ]] || die "--conns: give at least one connection count"
for c in "${CONN_LIST[@]}"; do
  is_count "$c" || die "--conns: '$c' is not a positive whole number"
done
[[ $NO_KEEPALIVE_C =~ ^[0-9]+$ ]] || die "--no-keepalive: expected a number (0 = skip), got '$NO_KEEPALIVE_C'"
case $APP in
  basic) PORT=7878 DEFAULT_ENDPOINT=/api/status ;;
  handler-threads) PORT=7884 DEFAULT_ENDPOINT=/users/1 ;;
  *) die "--app: expected basic or handler-threads, got '$APP'" ;;
esac
ENDPOINT=${ENDPOINT:-$DEFAULT_ENDPOINT}
[[ $ENDPOINT == /* ]] || die "--endpoint must start with /, got '$ENDPOINT'"
SERVER_ARGS=()
if [[ -n $HANDLER_THREADS ]]; then
  [[ $APP == handler-threads ]] || die "--handler-threads works with --app handler-threads"
  [[ $HANDLER_THREADS =~ ^[0-9]+$ ]] || die "--handler-threads: expected a number (0 = on the event loops), got '$HANDLER_THREADS'"
  SERVER_ARGS=(--handler-threads "$HANDLER_THREADS")
fi

LOAD_ARGS=()
if [[ -n $REQUESTS ]]; then
  LOAD_ARGS+=(-n "$REQUESTS")
  RUN_DESC="$REQUESTS requests per run"
else
  DURATION=${DURATION:-10s}
  LOAD_ARGS+=(-z "$DURATION")
  RUN_DESC="$DURATION per run"
fi
if [[ -n $RATE ]]; then
  LOAD_ARGS+=(-q "$RATE")
  RUN_DESC+=", at most $RATE req/s"
else
  RUN_DESC+=", no rate limit"
fi

cd "$(dirname "$0")/.."

HOST=127.0.0.1
URL="http://$HOST:$PORT$ENDPOINT"
BIN=${CARGO_TARGET_DIR:-target}/release/$APP

OHA=$(command -v oha || true)
if [[ -z $OHA && -x $HOME/.cargo/bin/oha ]]; then
  OHA=$HOME/.cargo/bin/oha
fi
[[ -n $OHA ]] || die "oha not found: install it with 'cargo install oha' or 'sudo pacman -S oha'"

port_open() { (exec 3<>"/dev/tcp/$HOST/$PORT") 2>/dev/null; }

pin() {
  local cpus=$1
  shift
  if [[ -n $cpus ]]; then taskset -c "$cpus" "$@"; else "$@"; fi
}

if port_open; then
  die "something is already listening on $HOST:$PORT, stop it first"
fi

echo "==> building examples/$APP (release)"
cargo build --release --quiet -p "$APP"

WORK=$(mktemp -d)
SERVER_LOG=$WORK/server.log
SERVER_PID=

stop_server() {
  if [[ -n $SERVER_PID ]] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill -TERM "$SERVER_PID"
    wait "$SERVER_PID" 2>/dev/null || true
  fi
  SERVER_PID=
}
trap 'stop_server; rm -rf "$WORK"' EXIT

echo "==> starting server (CPUs: ${SERVER_CPUS:-all})"
SERVER_CMD=("$BIN" "${SERVER_ARGS[@]}")
if [[ -n $SERVER_CPUS ]]; then
  SERVER_CMD=(taskset -c "$SERVER_CPUS" "$BIN" "${SERVER_ARGS[@]}")
fi
"${SERVER_CMD[@]}" >"$SERVER_LOG" 2>&1 &
SERVER_PID=$!

for _ in $(seq 100); do
  port_open && break
  if ! kill -0 "$SERVER_PID" 2>/dev/null; then
    cat "$SERVER_LOG" >&2
    die "server exited during startup"
  fi
  sleep 0.1
done
port_open || die "server did not open $HOST:$PORT within 10s"
sed 's/^/    /' "$SERVER_LOG"

echo
echo "CPU:     $(lscpu | sed -n 's/^Model name: *//p')"
echo "server:  CPUs ${SERVER_CPUS:-all}"
echo "oha:     CPUs ${CLIENT_CPUS:-all}, $("$OHA" --version)"
echo "url:     $URL"
echo "load:    $RUN_DESC"

echo
echo "==> warmup (2s)"
pin "$CLIENT_CPUS" "$OHA" --no-tui -z 2s -c 100 "$URL" >/dev/null

SUMMARY=()
RUN_N=0

summarize() {
  awk -v label="$1" -v c="$2" '
    /Success rate:/ && sr == ""   { sr = $3 }
    /Total:/ && total == ""       { total = $2 " " $3 }
    /Requests\/sec:/ && rps == "" { rps = $2 }
    /Average:/ && avg == ""       { avg = $2 " " $3 }
    /Slowest:/ && slow == ""      { slow = $2 " " $3 }
    /99\.00% in/ && p99 == ""     { p99 = $3 " " $4 }
    END { printf "%-14s %6s %12.0f %15s %12s %12s %12s %9s\n", label, c, rps, total, avg, p99, slow, sr }
  ' "$3"
}

run() {
  local label=$1 c=$2
  shift 2
  RUN_N=$((RUN_N + 1))
  local out=$WORK/run$RUN_N.txt
  echo
  echo "==> run $RUN_N: $label, $c connections, $RUN_DESC"
  pin "$CLIENT_CPUS" "$OHA" --no-tui "${LOAD_ARGS[@]}" -c "$c" "$@" "$URL" | tee "$out"
  SUMMARY+=("$(summarize "$label" "$c" "$out")")
}

for c in "${CONN_LIST[@]}"; do
  run "keep-alive" "$c"
done
if [[ $NO_KEEPALIVE_C -gt 0 ]]; then
  run "no keep-alive" "$NO_KEEPALIVE_C" --disable-keepalive
fi

echo
echo "==> stopping server"
stop_server
sed 's/^/    /' "$SERVER_LOG"

echo
echo "==> summary ($APP${SERVER_ARGS[*]:+ ${SERVER_ARGS[*]}}, server CPUs: ${SERVER_CPUS:-all}, oha CPUs: ${CLIENT_CPUS:-all}, $RUN_DESC)"
printf "%-14s %6s %12s %15s %12s %12s %12s %9s\n" "mode" "conns" "req/s" "total time" "average" "p99" "slowest" "success"
printf "%s\n" "${SUMMARY[@]}"
if [[ -z $REQUESTS ]]; then
  echo
  echo "\"aborted due to deadline\" in the reports are requests still in flight when"
  echo "the run time ran out, not server errors."
fi
