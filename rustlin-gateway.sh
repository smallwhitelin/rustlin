#!/usr/bin/env bash
# Build and manage the rustlin gateway, Redis and PostgreSQL with Docker Compose.
#
#   ~/rustlin-gateway.sh start     # build gateway, then start/update all 3 services and wait for healthy
#   ~/rustlin-gateway.sh build     # build the gateway binary only (target/debug/rustlin-gateway)
#   ~/rustlin-gateway.sh stop      # stop the three containers (volumes and data are kept)
#   ~/rustlin-gateway.sh restart   # restart the gateway container without changing its environment
#   ~/rustlin-gateway.sh status    # compose ps
#   ~/rustlin-gateway.sh logs      # last 100 log lines from the three services
#   ~/rustlin-gateway.sh down      # stop and remove the three containers; named volumes are kept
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
COMPOSE=(docker compose --project-directory "$REPO" -f "$COMPOSE_FILE")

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

cmd="${1:-start}"
case "$cmd" in
  build)
    build
    ;;
  start)
    require_env
    build
    "${COMPOSE[@]}" config --quiet
    if docker container inspect "$NAME" >/dev/null 2>&1; then
      project="$(docker inspect -f '{{ index .Config.Labels "com.docker.compose.project" }}' "$NAME" 2>/dev/null || true)"
      if [[ "$project" != "rustlin" ]]; then
        echo "rustlin-gateway.sh: replacing legacy container $NAME with the Compose service ..." >&2
        docker rm -f "$NAME" >/dev/null
      fi
    fi
    "${COMPOSE[@]}" up -d --wait --wait-timeout 180
    # `compose up` keeps an already-running gateway even when only the binary
    # under the bind mount changed. Restart it so the freshly built binary is
    # the process that is actually serving.
    "${COMPOSE[@]}" restart rustlin-gateway >/dev/null
    healthy=0
    for _ in $(seq 1 40); do
      state="$(docker inspect -f '{{.State.Health.Status}}' "$NAME" 2>/dev/null || true)"
      if [[ "$state" == "healthy" ]]; then
        healthy=1
        break
      fi
      sleep 2
    done
    if [[ "$healthy" -ne 1 ]]; then
      echo "rustlin-gateway.sh: gateway did not become healthy after restart" >&2
      "${COMPOSE[@]}" logs --tail 50 rustlin-gateway >&2
      exit 1
    fi
    echo "rustlin gateway stack is healthy; gateway listens on port ${RUSTLIN_GATEWAY_PORT:-8787}"
    ;;
  stop)
    require_env
    "${COMPOSE[@]}" stop
    ;;
  restart)
    require_env
    "${COMPOSE[@]}" restart rustlin-gateway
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
    echo "usage: $0 [start|build|stop|restart|status|logs|down]" >&2
    exit 2
    ;;
esac
