#!/usr/bin/env bash
# One-click rebuild after editing the rig source, then run rig in Docker.
#
#   ~/rig-rebuild.sh -p "your task"     # rebuild, then run headless
#   ~/rig-rebuild.sh                    # rebuild, then run interactively
#
# Steps: docker build (cached) -> cargo build -p rig -> rig build -> rig-run.sh "$@"
# See README-DOCKER.md.
set -euo pipefail

REPO="$(cd "$(dirname "$(readlink -f "$0")")" && pwd)"
IMAGE="${RIG_IMAGE:-rig-env:1.97.1}"

echo "==> [1/3] docker build $IMAGE"
docker build -q -t "$IMAGE" -f "$REPO/Dockerfile" "$REPO" >/dev/null

mounts=(
  -v "$REPO:/rig"
  -v rigtarget:/rig/target
  -v rigregistry:/usr/local/cargo/registry
  -v righome:/righome
  -w /rig
  -e RIG_HOME=/righome
  -e RIG_SOURCE=/rig
)

echo "==> [2/3] cargo build -p rig (launcher)"
docker run --rm "${mounts[@]}" "$IMAGE" cargo build -p rig

echo "==> [3/3] rig build (agent)"
docker run --rm "${mounts[@]}" "$IMAGE" /rig/target/debug/rig build

echo "==> running rig ..."
exec "$REPO/rig-run.sh" "$@"
