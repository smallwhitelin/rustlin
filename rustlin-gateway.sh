#!/usr/bin/env bash
# Build and manage the rustlin gateways, Redis, PostgreSQL, and load balancer.
#
#   ~/rustlin-gateway.sh start       # build, start/update the stack, wait until healthy
#   ~/rustlin-gateway.sh build       # build the gateway and proxy binaries only
#   ~/rustlin-gateway.sh scale N     # set the number of gateway replicas (persists in .env)
#   ~/rustlin-gateway.sh stop        # stop the containers (volumes and data are kept)
#   ~/rustlin-gateway.sh restart     # restart gateway replicas and the proxy
#   ~/rustlin-gateway.sh status      # compose ps
#   ~/rustlin-gateway.sh logs        # last 100 log lines from the stack
#   ~/rustlin-gateway.sh down        # stop and remove the containers; named volumes are kept
set -euo pipefail

REPO="$(cd "$(dirname "$(readlink -f "$0")")" && pwd)"
ENV_FILE="$REPO/.env"
COMPOSE_FILE="$REPO/compose.yaml"

# Values in .env are simple KEY=VALUE lines (generated passwords are hex).
# Exporting them makes the build step and `docker compose` agree on RIG_IMAGE etc.
if [[ -f "$ENV_FILE" ]]; then
  set -a
  # shellcheck disable=SC1090
  . "$ENV_FILE"
  set +a
fi

IMAGE="${RIG_IMAGE:-rig-env:1.97.1}"
NAME="${RUSTLIN_GATEWAY_NAME:-rustlin-gateway}"
REPLICAS="${RUSTLIN_GATEWAY_REPLICAS:-2}"
COMPOSE=(docker compose --project-directory "$REPO" -f "$COMPOSE_FILE")

usage() {
  echo "usage: $0 [start|build|scale N|stop|restart|status|logs|down]" >&2
  exit 2
}

require_env() {
  if [[ ! -f "$ENV_FILE" ]]; then
    echo "rustlin-gateway.sh: $ENV_FILE not found." >&2
    echo "  cp $REPO/.env.example $REPO/.env" >&2
    echo "  then set POSTGRES_PASSWORD and REDIS_PASSWORD (e.g. openssl rand -hex 32), chmod 600 .env" >&2
    exit 1
  fi
  if [[ -z "${POSTGRES_PASSWORD:-}" || -z "${REDIS_PASSWORD:-}" ]]; then
    echo "rustlin-gateway.sh: POSTGRES_PASSWORD and REDIS_PASSWORD must be set in $ENV_FILE" >&2
    exit 1
  fi
  if ! [[ "$REPLICAS" =~ ^[1-9][0-9]*$ ]]; then
    echo "rustlin-gateway.sh: RUSTLIN_GATEWAY_REPLICAS must be a positive integer (got '$REPLICAS')" >&2
    exit 1
  fi
}

if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
  echo "rustlin-gateway.sh: image $IMAGE not found, building it from $REPO/Dockerfile ..." >&2
  docker build -q -t "$IMAGE" -f "$REPO/Dockerfile" "$REPO" >/dev/null
fi

build() {
  docker run --rm \
    -v "$REPO:/rig" \
    -v rigtarget:/rig/target \
    -v rigregistry:/usr/local/cargo/registry \
    -w /rig \
    -e RUSTUP_TOOLCHAIN=1.97.1-x86_64-unknown-linux-gnu \
    "$IMAGE" cargo build -p rustlin-gateway
}

# Replace a line in .env without exposing its other values elsewhere. The
# temporary file is created with the same owner and 0600 permissions as .env.
set_env_value() {
  local key="$1" value="$2" tmp found=0 line
  tmp="$(mktemp "${ENV_FILE}.tmp.XXXXXX")"
  chmod 600 "$tmp"
  while IFS= read -r line || [[ -n "$line" ]]; do
    if [[ "$line" == "$key="* ]]; then
      printf '%s=%s\n' "$key" "$value" >> "$tmp"
      found=1
    else
      printf '%s\n' "$line" >> "$tmp"
    fi
  done < "$ENV_FILE"
  if [[ "$found" -eq 0 ]]; then
    printf '%s=%s\n' "$key" "$value" >> "$tmp"
  fi
  mv "$tmp" "$ENV_FILE"
  chmod 600 "$ENV_FILE"
  export "$key=$value"
}

ids_for() {
  "${COMPOSE[@]}" ps --all --quiet "$1" 2>/dev/null || true
}

# Wait for every container of a Compose service to report healthy. The gateway
# is a numbered replica set, so there is deliberately no single container name.
wait_healthy_service() {
  local service="$1" id state all_healthy count attempt
  for attempt in $(seq 1 90); do
    all_healthy=1
    count=0
    while IFS= read -r id; do
      [[ -n "$id" ]] || continue
      count=$((count + 1))
      state="$(docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}' "$id" 2>/dev/null || true)"
      if [[ "$state" != "healthy" ]]; then
        all_healthy=0
      fi
    done < <(ids_for "$service")
    if [[ "$count" -gt 0 && "$all_healthy" -eq 1 ]]; then
      if [[ "$service" != "rustlin-gateway" || "$count" -eq "$REPLICAS" ]]; then
        return 0
      fi
    fi
    sleep 2
  done
  return 1
}

wait_stack() {
  local service
  for service in rustlin-gateway rustlin-proxy; do
    if ! wait_healthy_service "$service"; then
      echo "rustlin-gateway.sh: $service did not become healthy" >&2
      "${COMPOSE[@]}" ps >&2 || true
      "${COMPOSE[@]}" logs --tail 50 "$service" >&2 || true
      exit 1
    fi
  done
}

apply_stack() {
  "${COMPOSE[@]}" config --quiet

  # Before replication the gateway was a single container named
  # $NAME. Compose now creates numbered replica containers; remove that old
  # container (it is ours; the label check avoids touching an unrelated one).
  if docker container inspect "$NAME" >/dev/null 2>&1; then
    local service
    service="$(docker inspect -f '{{ index .Config.Labels "com.docker.compose.service" }}' "$NAME" 2>/dev/null || true)"
    if [[ "$service" == "rustlin-gateway" || -z "$service" ]]; then
      echo "rustlin-gateway.sh: replacing single-container gateway $NAME with replicated service ..." >&2
      docker rm -f "$NAME" >/dev/null
    fi
  fi

  "${COMPOSE[@]}" up -d --wait --wait-timeout 300
  # `compose up` keeps an already-running container even when only the binary
  # under the bind mount changed. Restart both processes so the freshly built
  # binaries are actually serving.
  "${COMPOSE[@]}" restart rustlin-gateway rustlin-proxy >/dev/null
  wait_stack
  echo "rustlin gateway stack is healthy: ${REPLICAS} gateway replica(s) behind the proxy on port ${RUSTLIN_GATEWAY_PORT:-8787}"
}

cmd="${1:-start}"
case "$cmd" in
  build)
    build
    ;;
  start)
    require_env
    build
    apply_stack
    ;;
  scale)
    require_env
    target="${2:-}"
    if ! [[ "$target" =~ ^[1-9][0-9]*$ ]] || (( target > 64 )); then
      echo "rustlin-gateway.sh: scale expects an integer from 1 to 64" >&2
      usage
    fi
    set_env_value RUSTLIN_GATEWAY_REPLICAS "$target"
    REPLICAS="$target"
    build
    apply_stack
    ;;
  stop)
    require_env
    "${COMPOSE[@]}" stop
    ;;
  restart)
    require_env
    "${COMPOSE[@]}" restart rustlin-gateway rustlin-proxy >/dev/null
    wait_stack
    echo "rustlin gateway stack is healthy"
    ;;
  status)
    require_env
    "${COMPOSE[@]}" ps
    ;;
  logs)
    require_env
    "${COMPOSE[@]}" logs --tail 100
    ;;
  down)
    require_env
    "${COMPOSE[@]}" down
    ;;
  *)
    usage
    ;;
esac
