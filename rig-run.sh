#!/usr/bin/env bash
# Run the rig coding agent in Docker with the qwen4 SGLang endpoint.
#
#   ~/rig-docker.sh -p "your task"          # headless: answer one prompt and exit
#   ~/rig-docker.sh -p --json "your task"   # JSON lines
#   ~/rig-docker.sh                         # interactive session
#   ~/rig-docker.sh -r <session>            # any other rig args pass through
#
# Defaults to the model openai/RadixArk/Qwen4-35B-A3B-NVFP4 unless -m/--model
# is given on the command line. See README-DOCKER.md.
set -euo pipefail

REPO="$(cd "$(dirname "$(readlink -f "$0")")" && pwd)"
IMAGE="${RIG_IMAGE:-rig-env:1.97.1}"
MODEL="${RIG_MODEL:-openai/RadixArk/Qwen4-35B-A3B-NVFP4}"
BASE_URL="${RIG_BASE_URL:-http://47.120.70.16:6024/v1}"
API_KEY="${RIG_API_KEY:-sk-local-qwen4-placeholder}"

# Keep stdin attached only on a terminal; when stdin is a pipe, rig -p would
# wait for EOF. Without -i docker runs the container with stdin closed.
tty_flags=()
if [ -t 0 ] && [ -t 1 ]; then tty_flags=(-it); fi

# Don't add the default model if the caller passed one.
has_model=0
for a in "$@"; do
  case "$a" in
    -m|--model|-m=*|--model=*) has_model=1 ;;
  esac
done
model_args=()
if [ "$has_model" -eq 0 ]; then model_args=(-m "$MODEL"); fi

if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
  echo "rig-run.sh: image $IMAGE not found, building it from $REPO/Dockerfile ..." >&2
  docker build -q -t "$IMAGE" -f "$REPO/Dockerfile" "$REPO" >/dev/null
fi

exec docker run --rm "${tty_flags[@]}" \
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
  "$IMAGE" \
  /rig/target/debug/rig "${model_args[@]}" "$@"
