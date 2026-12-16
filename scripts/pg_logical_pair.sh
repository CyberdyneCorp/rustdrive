#!/usr/bin/env bash
# Starts a publisher and a subscriber PostgreSQL server with logical replication settings for
# crates/adapters/postgres/tests/logical_facts.rs (phase 9, task 1.1, decision L19) and
# crates/adapters/postgres/tests/logical_move.rs (tasks 2.1-2.4). With PG_LOGICAL_REPLICA_PORT set,
# `up` also starts a third server, the same but with wal_level = replica, the source of the
# online-move fallback test (task 9.4, crates/bin/rustdrive/tests/tenant_move_online.rs), and
# `env` adds its variables; `down` removes it either way.
#
#   scripts/pg_logical_pair.sh up                 start both servers (and the replica-level one when
#                                                 PG_LOGICAL_REPLICA_PORT is set) and wait until they
#                                                 accept connections
#   scripts/pg_logical_pair.sh down               stop the servers and remove their data
#   scripts/pg_logical_pair.sh publisher stop     stop the publisher, keeping its data (the tests' control hook)
#   scripts/pg_logical_pair.sh publisher start    start it again and wait until it accepts connections
#   scripts/pg_logical_pair.sh subscriber stop|start   the same for the subscriber
#   scripts/pg_logical_pair.sh publisher|subscriber crash   an immediate shutdown (crash recovery at the next start)
#   scripts/pg_logical_pair.sh env [--export]     print the tests' variables, as KEY=VALUE lines for
#                                                 $GITHUB_ENV or, with --export, as shell export lines
#
# PG_LOGICAL_MODE selects how the servers run:
# - docker (default, CI): two containers of PG_LOGICAL_IMAGE on the network rustdrive-logical,
#   published on 127.0.0.1:PG_LOGICAL_PUBLISHER_PORT (25461) and :PG_LOGICAL_SUBSCRIBER_PORT (25462)
#   (the replica-level server, rustdrive-logical-replica, on :PG_LOGICAL_REPLICA_PORT).
#   PG_LOGICAL_NAME (rustdrive-logical) names the network and starts the containers' names, so that
#   two checkouts on one machine do not share servers.
#   The subscriber reaches the publisher by its container name. (Service containers cannot pass
#   server arguments, hence a script.)
# - native: two clusters under PG_LOGICAL_DIR (required) built with initdb and run with pg_ctl
#   from PG_BIN (default: from PATH), on PG_LOGICAL_PUBLISHER_PORT (15551) and
#   PG_LOGICAL_SUBSCRIBER_PORT (15552) (and PG_LOGICAL_REPLICA_PORT), trust authentication on
#   127.0.0.1 only, no Unix socket.
# Both servers log in as the superuser rustdrive (password rustdrive).
set -euo pipefail

MODE=${PG_LOGICAL_MODE:-docker}
IMAGE=${PG_LOGICAL_IMAGE:-postgres:17-alpine@sha256:f9cf3e1f0066f0eb0c48707d864f0ac5941e9ff454a072077d97a4d278d07d73}
NAME=${PG_LOGICAL_NAME:-rustdrive-logical}
NETWORK=$NAME
PUBLISHER=$NAME-publisher
SUBSCRIBER=$NAME-subscriber
REPLICA=$NAME-replica
case $MODE in
  docker) default_pub_port=25461 default_sub_port=25462 ;;
  native) default_pub_port=15551 default_sub_port=15552 ;;
  *) echo "PG_LOGICAL_MODE must be docker or native, not $MODE" >&2; exit 2 ;;
esac
PUB_PORT=${PG_LOGICAL_PUBLISHER_PORT:-$default_pub_port}
SUB_PORT=${PG_LOGICAL_SUBSCRIBER_PORT:-$default_sub_port}
# No default: the replica-level server only runs when asked for.
REPLICA_PORT=${PG_LOGICAL_REPLICA_PORT:-}
SELF=$(cd "$(dirname "$0")" && pwd)/$(basename "$0")

# Server settings of decision L19, but wal_level, which is logical on the publisher and the
# subscriber and replica on the replica-level server. max_slot_wal_keep_size (1GB) is set with
# ALTER SYSTEM instead, because a command-line setting would override the facts test's ALTER
# SYSTEM, which lowers it briefly.
SETTINGS=(
  -c max_replication_slots=16
  -c max_wal_senders=16
  -c max_logical_replication_workers=8
)

bin() { if [ -n "${PG_BIN:-}" ]; then echo "$PG_BIN/$1"; else echo "$1"; fi; }

native_dir() { echo "${PG_LOGICAL_DIR:?PG_LOGICAL_DIR must name a scratch directory in native mode}/$1"; }

wait_ready() { # <name> <port>
  for _ in $(seq 90); do
    if [ "$MODE" = docker ]; then
      docker exec "$1" pg_isready -q -h 127.0.0.1 -U rustdrive && return 0
    else
      "$(bin pg_isready)" -q -h 127.0.0.1 -p "$2" -U rustdrive && return 0
    fi
    sleep 1
  done
  echo "$1 did not accept connections" >&2
  return 1
}

docker_up() { # <name> <port> <wal_level>
  docker run -d --name "$1" --network "$NETWORK" -p "127.0.0.1:$2:5432" \
    -e POSTGRES_USER=rustdrive -e POSTGRES_PASSWORD=rustdrive -e POSTGRES_DB=rustdrive \
    "$IMAGE" postgres -c "wal_level=$3" "${SETTINGS[@]}" >/dev/null
}

native_up() { # <name> <port> <wal_level>
  local dir setting
  dir=$(native_dir "$1")
  if [ ! -d "$dir" ]; then
    "$(bin initdb)" -D "$dir" -U rustdrive --auth=trust --no-instructions >/dev/null
    # In the configuration file, so that `publisher start` needs no options.
    {
      echo "port = $2"
      echo "listen_addresses = '127.0.0.1'"
      echo "unix_socket_directories = ''"
      echo "wal_level = '$3'"
      for setting in "${SETTINGS[@]}"; do
        [ "$setting" = -c ] || echo "${setting%%=*} = '${setting#*=}'"
      done
    } >>"$dir/postgresql.conf"
  fi
  "$(bin pg_ctl)" -D "$dir" -l "$dir.log" -w start >/dev/null
  "$(bin psql)" -q -h 127.0.0.1 -p "$2" -U rustdrive -d postgres -tAc \
    "SELECT 1 FROM pg_database WHERE datname = 'rustdrive'" | grep -q 1 ||
    "$(bin createdb)" -h 127.0.0.1 -p "$2" -U rustdrive rustdrive
}

keep_wal() { # <name> <port>
  local sql
  for sql in "ALTER SYSTEM SET max_slot_wal_keep_size = '1GB'" "SELECT pg_reload_conf()"; do
    if [ "$MODE" = docker ]; then
      docker exec -e PGPASSWORD=rustdrive "$1" psql -q -h 127.0.0.1 -U rustdrive -d rustdrive -tAc "$sql" >/dev/null
    else
      "$(bin psql)" -q -h 127.0.0.1 -p "$2" -U rustdrive -d rustdrive -tAc "$sql" >/dev/null
    fi
  done
}

up() {
  if [ "$MODE" = docker ]; then
    docker network inspect "$NETWORK" >/dev/null 2>&1 || docker network create "$NETWORK" >/dev/null
    docker_up "$PUBLISHER" "$PUB_PORT" logical
    docker_up "$SUBSCRIBER" "$SUB_PORT" logical
    [ -z "$REPLICA_PORT" ] || docker_up "$REPLICA" "$REPLICA_PORT" replica
  else
    native_up publisher "$PUB_PORT" logical
    native_up subscriber "$SUB_PORT" logical
    [ -z "$REPLICA_PORT" ] || native_up replica "$REPLICA_PORT" replica
  fi
  wait_ready "$PUBLISHER" "$PUB_PORT"
  wait_ready "$SUBSCRIBER" "$SUB_PORT"
  keep_wal "$PUBLISHER" "$PUB_PORT"
  keep_wal "$SUBSCRIBER" "$SUB_PORT"
  if [ -n "$REPLICA_PORT" ]; then
    wait_ready "$REPLICA" "$REPLICA_PORT"
    # Every online prerequisite of a source but wal_level holds there.
    keep_wal "$REPLICA" "$REPLICA_PORT"
  fi
}

down() {
  if [ "$MODE" = docker ]; then
    docker rm -f "$PUBLISHER" "$SUBSCRIBER" "$REPLICA" >/dev/null 2>&1 || true
    docker network rm "$NETWORK" >/dev/null 2>&1 || true
    return
  fi
  local name dir
  for name in publisher subscriber replica; do
    dir=$(native_dir "$name")
    if [ -d "$dir" ]; then
      "$(bin pg_ctl)" -D "$dir" -m fast -w stop >/dev/null 2>&1 || true
      rm -rf "${dir:?}" "${dir:?}.log"
    fi
  done
}

server() { # publisher|subscriber stop|start
  local name=$1 container port
  if [ "$name" = publisher ]; then container=$PUBLISHER port=$PUB_PORT
  else container=$SUBSCRIBER port=$SUB_PORT; fi
  case "${2:-}" in
    stop)
      if [ "$MODE" = docker ]; then docker stop "$container" >/dev/null
      else "$(bin pg_ctl)" -D "$(native_dir "$name")" -m fast -w stop >/dev/null; fi ;;
    crash)
      # An immediate shutdown: no checkpoint, crash recovery at the next start.
      if [ "$MODE" = docker ]; then docker kill --signal QUIT "$container" >/dev/null && docker wait "$container" >/dev/null
      else "$(bin pg_ctl)" -D "$(native_dir "$name")" -m immediate -w stop >/dev/null; fi ;;
    start)
      if [ "$MODE" = docker ]; then docker start "$container" >/dev/null
      else "$(bin pg_ctl)" -D "$(native_dir "$name")" -l "$(native_dir "$name").log" -w start >/dev/null; fi
      wait_ready "$container" "$port" ;;
    *) echo "usage: $0 $name stop|crash|start" >&2; exit 2 ;;
  esac
}

print_env() { # [--export]
  local conninfo ctl
  if [ "$MODE" = docker ]; then
    conninfo="host=$PUBLISHER port=5432 user=rustdrive password=rustdrive"
  else
    conninfo="host=127.0.0.1 port=$PUB_PORT user=rustdrive"
  fi
  ctl="env PG_LOGICAL_MODE=$MODE PG_LOGICAL_NAME=$NAME PG_LOGICAL_PUBLISHER_PORT=$PUB_PORT PG_LOGICAL_SUBSCRIBER_PORT=$SUB_PORT"
  [ "$MODE" = native ] && ctl+=" PG_LOGICAL_DIR=$PG_LOGICAL_DIR"
  [ -n "${PG_BIN:-}" ] && ctl+=" PG_BIN=$PG_BIN"
  ctl+=" $SELF"
  local vars=(
    "RUSTDRIVE_LOGICAL_PUBLISHER_URL=postgres://rustdrive:rustdrive@127.0.0.1:$PUB_PORT/rustdrive"
    "RUSTDRIVE_LOGICAL_SUBSCRIBER_URL=postgres://rustdrive:rustdrive@127.0.0.1:$SUB_PORT/rustdrive"
    "RUSTDRIVE_LOGICAL_PUBLISHER_CONNINFO=$conninfo"
    "RUSTDRIVE_LOGICAL_PUBLISHER_CTL=$ctl publisher"
    "RUSTDRIVE_LOGICAL_SUBSCRIBER_CTL=$ctl subscriber"
  )
  if [ -n "$REPLICA_PORT" ]; then
    vars+=("RUSTDRIVE_LOGICAL_REPLICA_URL=postgres://rustdrive:rustdrive@127.0.0.1:$REPLICA_PORT/rustdrive")
    if [ "$MODE" = docker ]; then
      vars+=("RUSTDRIVE_LOGICAL_REPLICA_CONNINFO=host=$REPLICA port=5432 user=rustdrive password=rustdrive")
    else
      vars+=("RUSTDRIVE_LOGICAL_REPLICA_CONNINFO=host=127.0.0.1 port=$REPLICA_PORT user=rustdrive")
    fi
  fi
  local var
  for var in "${vars[@]}"; do
    if [ "${1:-}" = --export ]; then printf 'export %s=%q\n' "${var%%=*}" "${var#*=}"
    else echo "$var"; fi
  done
}

case "${1:-}" in
  up) up ;;
  down) down ;;
  publisher|subscriber) server "$1" "${2:-}" ;;
  env) print_env "${2:-}" ;;
  *) echo "usage: $0 up|down|publisher|subscriber stop|crash|start|env [--export]" >&2; exit 2 ;;
esac
