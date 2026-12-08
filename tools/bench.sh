#!/usr/bin/env bash
#
# Tidegate's benchmark, end to end, in containers on this machine (docs/benchmarks.md):
#
#   tools/bench.sh up      build the images; start Postgres, held to 2 CPUs and
#                          2 GiB; migrate; seed ORGS organizations with HISTORY reservations;
#                          start REPLICAS servers, each held to one CPU
#   tools/bench.sh run     for each latency in DELAYS (milliseconds added to every round trip
#                          to Postgres), each scenario in SCENARIOS, at each concurrency in
#                          CONCURRENCIES (or the scenario's own, as `saas:16,64`): drive the
#                          servers for SECONDS_EACH and record the result
#   tools/bench.sh servers rebuild the binaries, migrate, and restart the servers, keeping the
#                          database
#   tools/bench.sh down    stop and remove everything, the database included
#
# Results go to RESULTS (default target/bench), one JSON line per run in results.jsonl, with the
# plan the seed wrote and the tables' sizes. Every variable has a default; see below.

set -euo pipefail
cd "$(dirname "$0")/.."

ORGS=${ORGS:-200}
HISTORY=${HISTORY:-1500000}
REPLICAS=${REPLICAS:-2}
# Same zone as the database, and across zones (docs/benchmarks.md).
DELAYS=${DELAYS:-1 2.5}
# How long each commit waits for its WAL to be written, in microseconds: about a millisecond
# models cloud/RDS volume write latency, where a local disk takes a tenth of that. Postgres's
# commit_delay adds it to every commit that writes.
COMMIT_US=${COMMIT_US:-1000}
SCENARIOS=${SCENARIOS:-idle health:16,256 meters:16,64 budget:16,64 budgets:16,64 spend-month:1,4 reserve-settle:1,16,64,256 reserve-hot:1,16,64 saas:16,64,256}
CONCURRENCIES=${CONCURRENCIES:-1 16 64 256}
SECONDS_EACH=${SECONDS_EACH:-20}
WARMUP=${WARMUP:-5}
SKEW=${SKEW:-1.0}
# The reconciling job's passes over the busiest organizations' budgets are put off for the run:
# one over a month of a busy organization's reservations takes seconds (docs/benchmarks.md), and
# would land at random in the runs it overlapped. Every other budget is passed over as deployed.
QUIET_JOB=${QUIET_JOB:-30}
RESULTS=${RESULTS:-target/bench}

prefix=tidegate-bench
network=$prefix
postgres=$prefix-postgres
database_url=postgres://tidegate:tidegate@$postgres:5432/tidegate
bins=$prefix-bins

say() { printf '\n== %s\n' "$*" >&2; }

# Runs a command in a fresh container on the benchmark's network, with the results mounted.
in_container() {
  docker run --rm --network "$network" --cgroupns host -v "$PWD/$RESULTS:/results" "$@"
}

# The cpu.stat of a container's cgroup, as the benchmark's container sees it.
cpu_stat() {
  echo "/sys/fs/cgroup/docker/$(docker inspect -f '{{.Id}}' "$1")/cpu.stat"
}

# Adds `$1` milliseconds to every packet Postgres sends, so every round trip to it takes that much
# longer, as one to RDS from another zone does.
set_delay() {
  docker exec "$postgres" tc qdisc del dev eth0 root 2>/dev/null || true
  if [ "$1" != 0 ]; then
    docker exec "$postgres" tc qdisc add dev eth0 root netem delay "${1}ms"
  fi
}

up() {
  mkdir -p "$RESULTS"
  say "building images"
  docker build -q -f tools/bench/Dockerfile --target bins -t "$bins" . >/dev/null
  docker build -q -f tools/bench/Dockerfile --target postgres -t "$prefix-postgres" . >/dev/null
  docker network create "$network" >/dev/null 2>&1 || true

  say "starting Postgres: 2 CPUs, 2 GiB (db.t4g.small-sized)"
  docker run -d --name "$postgres" --network "$network" --cpus 2 --memory 2g --shm-size 1g \
    --cap-add NET_ADMIN \
    -e POSTGRES_USER=tidegate -e POSTGRES_PASSWORD=tidegate -e POSTGRES_DB=tidegate \
    "$prefix-postgres" \
    -c shared_buffers=410MB -c effective_cache_size=820MB -c max_connections=181 \
    -c work_mem=4MB -c shared_preload_libraries=pg_stat_statements -c track_io_timing=on \
    -c pg_stat_statements.track_planning=on \
    -c commit_delay="$COMMIT_US" -c commit_siblings=0 \
    >/dev/null
  until docker exec "$postgres" pg_isready -U tidegate -d tidegate -q 2>/dev/null; do sleep 1; done
  sleep 2

  say "migrating"
  in_container -e "DATABASE_URL=$database_url" "$bins" tidegate migrate

  say "seeding $ORGS organizations and $HISTORY reservations"
  in_container "$bins" tidegate-bench seed --database-url "$database_url" \
    --orgs "$ORGS" --history "$HISTORY" --skew "$SKEW" --out /results/plan.json
  docker exec "$postgres" psql -U tidegate -d tidegate -c 'VACUUM ANALYZE' >/dev/null
  docker exec "$postgres" psql -U tidegate -d tidegate --csv -c "
    SELECT relname, n_live_tup AS rows,
           pg_total_relation_size(relid) AS bytes,
           pg_size_pretty(pg_total_relation_size(relid)) AS size
    FROM pg_stat_user_tables ORDER BY bytes DESC" | tee "$RESULTS/tables.csv"

  servers
}

# (Re)starts REPLICAS servers, each held to one CPU, with the default pool of 10
# connections, and waits until each is ready.
servers() {
  # Built from this checkout, and the database migrated to it, so a change is measured without
  # seeding again.
  docker build -q -f tools/bench/Dockerfile --target bins -t "$bins" . >/dev/null
  # Stopped, not killed: a server killed mid-query leaves its backend writing to a socket no one
  # reads, holding its snapshot, so vacuum can't prune the spend rows every run rewrites. Any
  # backend left over is ended all the same.
  local old
  old=$(docker ps -aq --filter "name=$prefix-server-")
  if [ -n "$old" ]; then
    docker stop -t 10 $old >/dev/null
    docker rm $old >/dev/null
  fi
  docker exec "$postgres" psql -U tidegate -d tidegate -qAt -c \
    "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
     WHERE application_name LIKE 'tidegate-%'" >/dev/null
  in_container -e "DATABASE_URL=$database_url" "$bins" tidegate migrate >/dev/null
  for i in $(seq 1 "$REPLICAS"); do
    docker run -d --name "$prefix-server-$i" --network "$network" --cpus 1 \
      -e "DATABASE_URL=$database_url" -e PUBLIC_ORIGIN=http://localhost:8080 \
      -e GOOGLE_CLIENT_ID=bench.apps.googleusercontent.com -e GOOGLE_CLIENT_SECRET=bench \
      -e SHUTDOWN_DRAIN_MS=0 \
      "$bins" tidegate serve >/dev/null
    until docker exec "$prefix-server-$i" tidegate check-ready >/dev/null 2>&1; do sleep 1; done
  done
  say "$REPLICAS replicas ready; results in $RESULTS"
}

run() {
  local targets=() cpus=(--cpu "postgres=$(cpu_stat "$postgres")")
  for i in $(seq 1 "$REPLICAS"); do
    targets+=(--target "http://$prefix-server-$i:8080")
    cpus+=(--cpu "server-$i=$(cpu_stat "$prefix-server-$i")")
  done
  if [ "$QUIET_JOB" -gt 0 ]; then
    local busiest
    busiest=$(jq -r ".orgs[:$QUIET_JOB][].id" "$RESULTS/plan.json" | sed "s/.*/'&'/" | paste -sd, -)
    docker exec "$postgres" psql -U tidegate -d tidegate -qAt -c \
      "UPDATE budgets SET reconcile_due = false, reconciled_at = 32503680000000
       WHERE tenant_id IN ($busiest)" >/dev/null
  fi
  for delay in $DELAYS; do
    set_delay "$delay"
    for entry in $SCENARIOS; do
      local scenario=${entry%%:*} concurrencies=$CONCURRENCIES
      [ "$entry" != "$scenario" ] && concurrencies=${entry#*:} && concurrencies=${concurrencies//,/ }
      [ "$scenario" = idle ] && concurrencies=1
      for concurrency in $concurrencies; do
        say "$scenario, $concurrency callers, +${delay} ms a round trip"
        in_container "$bins" tidegate-bench run --plan /results/plan.json "${targets[@]}" \
          "${cpus[@]}" --database-url "$database_url" --scenario "$scenario" \
          --concurrency "$concurrency" --seconds "$SECONDS_EACH" --warmup "$WARMUP" \
          --skew "$SKEW" --label "delay_ms=$delay commit_us=$COMMIT_US replicas=$REPLICAS skew=$SKEW" \
          --out /results/results.jsonl
      done
    done
  done
  set_delay 0
}

down() {
  docker rm -f "$postgres" $(docker ps -aq --filter "name=$prefix-server-") >/dev/null 2>&1 || true
  docker network rm "$network" >/dev/null 2>&1 || true
}

case ${1:-} in
  up) up ;;
  servers)
    docker build -q -f tools/bench/Dockerfile --target bins -t "$bins" . >/dev/null
    servers
    ;;
  run) run ;;
  down) down ;;
  *) sed -n '3,15p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
