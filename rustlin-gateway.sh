#!/usr/bin/env bash
# Build and manage the rustlin Axum gateway container.
#
#   ~/rustlin-gateway.sh            # build if needed, (re)start on :8787
#   ~/rustlin-gateway.sh build      # build the gateway only
#   ~/rustlin-gateway.sh restart
#   ~/rustlin-gateway.sh stop
#   ~/rustlin-gateway.sh status
#   ~/rustlin-gateway.sh logs
set -euo pipefail

REPO="$(cd "$(dirname "$(readlink -f "$0")")" && pwd)"
IMAGE="${RIG_IMAGE:-rig-env:1.97.1}"
NAME="${RUSTLIN_GATEWAY_NAME:-rustlin-gateway}"
PORT="${RUSTLIN_GATEWAY_PORT:-8787}"
MODEL="${RIG_MODEL:-openai/RadixArk/Qwen4-35B-A3B-NVFP4}"
BASE_URL="${RIG_BASE_URL:-http://47.120.70.16:6024/v1}"
API_KEY="${RIG_API_KEY:-sk-local-qwen4-placeholder}"
CONCURRENCY="${RUSTLIN_MAX_CONCURRENCY:-8}"
TOOLS="${RUSTLIN_RIG_TOOLS-read,edit,write,shell}"
AGENT_BIN="${RUSTLIN_RIG_BIN:-/righome/bin/good}"
PER_USER="${RUSTLIN_MAX_PER_USER:-1}"
USERS_DIR="${RUSTLIN_USERS_DIR:-/righome/users}"
SETTINGS_TEMPLATE="${RUSTLIN_SETTINGS_TEMPLATE:-/righome/settings.toml}"
SKILLS_TEMPLATE="${RUSTLIN_SKILLS_TEMPLATE:-/righome/skills}"
UID_BASE="${RUSTLIN_UID_BASE:-20001}"
MAX_USERS="${RUSTLIN_MAX_USERS:-4096}"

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
    build
    docker rm -f "$NAME" >/dev/null 2>&1 || true
    docker run -d --name "$NAME" --restart unless-stopped \
      -p "$PORT:8787" \
      -v "$REPO:/rig" \
      -v rigtarget:/rig/target \
      -v rigregistry:/usr/local/cargo/registry \
      -v righome:/righome \
      -w /rig \
      -e RIG_HOME=/righome \
      -e RIG_SOURCE=/rig \
      -e RUSTUP_TOOLCHAIN=1.97.1-x86_64-unknown-linux-gnu \
      -e OPENAI_API_KEY="$API_KEY" \
      -e OPENAI_BASE_URL="$BASE_URL" \
      -e RUSTLIN_RIG_BIN="$AGENT_BIN" \
      -e RUSTLIN_RIG_MODEL="$MODEL" \
      -e RUSTLIN_RIG_TOOLS="$TOOLS" \
      -e RUSTLIN_MAX_CONCURRENCY="$CONCURRENCY" \
      -e RUSTLIN_MAX_PER_USER="$PER_USER" \
      -e RUSTLIN_USERS_DIR="$USERS_DIR" \
      -e RUSTLIN_SETTINGS_TEMPLATE="$SETTINGS_TEMPLATE" \
      -e RUSTLIN_SKILLS_TEMPLATE="$SKILLS_TEMPLATE" \
      -e RUSTLIN_UID_BASE="$UID_BASE" \
      -e RUSTLIN_MAX_USERS="$MAX_USERS" \
      -e RUSTLIN_GATEWAY_ADDR=0.0.0.0:8787 \
      "$IMAGE" \
      /rig/target/debug/rustlin-gateway >/dev/null
    echo "rustlin-gateway started on port $PORT (container $NAME)"
    ;;
  stop)
    docker stop "$NAME"
    ;;
  restart)
    docker restart "$NAME"
    ;;
  status)
    docker ps -a --filter "name=$NAME" --format 'table {{.Names}}\t{{.Status}}\t{{.Ports}}'
    ;;
  logs)
    docker logs --tail 100 "$NAME"
    ;;
  *)
    echo "usage: $0 [start|build|stop|restart|status|logs]" >&2
    exit 2
    ;;
esac
