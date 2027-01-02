#!/usr/bin/env bash
# Manage a rustlin deployment spread across several Docker Compose projects
# and hosts. Run on the controller host from the repository checkout.
#
#   cp cluster.env.example cluster.env
#   cp cluster.nodes.example cluster.nodes
#   edit both files
#   sudo ./rustlin-cluster.sh bootstrap-nfs   # once, on the infra host
#   ./rustlin-cluster.sh check
#   ./rustlin-cluster.sh up
#   ./rustlin-cluster.sh status
#   ./rustlin-cluster.sh scale N              # gateway replicas per host
#   ./rustlin-cluster.sh add-node user@host ADDRESS
#   ./rustlin-cluster.sh down
#
# Roles: infra (PostgreSQL + Redis), gateway (replicas + per-host Caddy) and
# edge (public Caddy). All roles may live on one host or be split across
# hosts. Every host needs Docker + the Compose plugin, this repository at the
# same absolute path, and the rig-env image (or Dockerfile build support).
# The gateway and edge proxies use the caddy:2.8-alpine image, pulled on first
# use if it is missing. Remote hosts are driven through non-interactive SSH.
set -euo pipefail

ROOT="$(cd "$(dirname "$(readlink -f "$0")")" && pwd)"
BASE_ENV="$ROOT/.env"
CLUSTER_CONFIG="${RUSTLIN_CLUSTER_CONFIG:-$ROOT/cluster.env}"
NODES_FILE="${RUSTLIN_CLUSTER_NODES_FILE:-$ROOT/cluster.nodes}"

fail() {
  echo "rustlin-cluster.sh: $*" >&2
  exit 1
}

usage() {
  cat >&2 <<'EOF'
usage: rustlin-cluster.sh COMMAND

  bootstrap-nfs              create and export the shared NFS directory (infra host, root)
  check                      validate config, SSH access and Compose interpolation
  up [infra|gateway|edge]    start all roles, or only the named roles
  status                     show this cluster's containers on every host
  scale N                    set gateway replicas per gateway host (1..64)
  add-node SSH_TARGET ADDR   append a gateway host to cluster.nodes
  stop                       stop this cluster's containers without removing them
  down                       remove this cluster's containers and networks (volumes stay)

Configuration is read from .env, cluster.env and cluster.nodes, in that order.
See cluster.env.example and README-DOCKER.md for the host requirements.
EOF
  exit 2
}

[[ -f "$BASE_ENV" ]] || fail "$BASE_ENV not found; copy .env.example to .env and set its secrets"
[[ -f "$CLUSTER_CONFIG" ]] || fail "$CLUSTER_CONFIG not found; copy cluster.env.example to cluster.env"
[[ -f "$NODES_FILE" ]] || fail "$NODES_FILE not found; copy cluster.nodes.example to cluster.nodes"
[[ -f "$ROOT/compose.cluster.yaml" ]] || fail "$ROOT/compose.cluster.yaml not found"

# shellcheck disable=SC1090
set -a
. "$BASE_ENV"
. "$CLUSTER_CONFIG"
set +a

PREFIX="${RUSTLIN_CLUSTER_PREFIX:-rustlin}"
DATA_PREFIX="${RUSTLIN_CLUSTER_DATA_PREFIX:-$PREFIX}"
INFRA_HOST="${RUSTLIN_CLUSTER_INFRA_HOST:-local}"
EDGE_HOST="${RUSTLIN_CLUSTER_EDGE_HOST:-local}"
INFRA_ADDRESS="${RUSTLIN_CLUSTER_INFRA_ADDRESS:-}"
INFRA_BIND="${RUSTLIN_CLUSTER_INFRA_BIND:-$INFRA_ADDRESS}"
POSTGRES_PORT="${RUSTLIN_CLUSTER_POSTGRES_PORT:-5432}"
REDIS_PORT="${RUSTLIN_CLUSTER_REDIS_PORT:-6379}"
NFS_ADDRESS="${RUSTLIN_CLUSTER_NFS_ADDRESS:-$INFRA_ADDRESS}"
NFS_EXPORT="${RUSTLIN_CLUSTER_NFS_EXPORT:-/srv/rustlin/righome}"
NFS_VERSION="${RUSTLIN_CLUSTER_NFS_VERSION:-4}"
NODE_PORT="${RUSTLIN_CLUSTER_NODE_PORT:-8788}"
EDGE_PORT="${RUSTLIN_CLUSTER_EDGE_PORT:-${RUSTLIN_GATEWAY_PORT:-8787}}"
EDGE_BIND="${RUSTLIN_CLUSTER_EDGE_BIND:-0.0.0.0}"
REPLICAS="${RUSTLIN_GATEWAY_REPLICAS:-2}"
REPO_DIR="${RUSTLIN_CLUSTER_REPO_DIR:-$ROOT}"
STATE_DIR="${RUSTLIN_CLUSTER_STATE_DIR:-$ROOT/.cluster}"
IMAGE="${RIG_IMAGE:-rig-env:1.97.1}"
CADDY_IMAGE="${RUSTLIN_CLUSTER_CADDY_IMAGE:-caddy:2.8-alpine}"
CADDY_PULL_FROM="${RUSTLIN_CLUSTER_CADDY_PULL_FROM:-}"
CADDY_DIR="$STATE_DIR/caddy"
INFRA_PROJECT="${PREFIX}-infra"
EDGE_PROJECT="${PREFIX}-edge"

NODE_TARGETS=()
NODE_ADDRESSES=()
UPSTREAMS=""

SSH_CMD=(ssh -o BatchMode=yes -o ConnectTimeout=10 -o ServerAliveInterval=15 -o StrictHostKeyChecking=accept-new)
if [[ -n "${RUSTLIN_CLUSTER_SSH_PORT:-}" ]]; then
  SSH_CMD+=(-p "$RUSTLIN_CLUSTER_SSH_PORT")
fi
if [[ -n "${RUSTLIN_CLUSTER_SSH_KEY:-}" ]]; then
  SSH_CMD+=(-i "$RUSTLIN_CLUSTER_SSH_KEY")
fi

quote() {
  printf '%q' "$1"
}

valid_port() {
  [[ "$1" =~ ^[1-9][0-9]{0,4}$ ]] && (( 10#$1 >= 1 && 10#$1 <= 65535 ))
}

valid_positive() {
  [[ "$1" =~ ^[1-9][0-9]*$ ]]
}

valid_address() {
  [[ "$1" =~ ^[A-Za-z0-9_.-]+$ ]]
}

valid_target() {
  [[ "$1" == "local" || "$1" =~ ^[A-Za-z0-9_.@-]+$ ]]
}

load_nodes() {
  NODE_TARGETS=()
  NODE_ADDRESSES=()
  local line target address extra number=0 i
  while IFS= read -r line || [[ -n "$line" ]]; do
    number=$((number + 1))
    line="${line%%#*}"
    read -r target address extra <<<"$line" || true
    [[ -n "${target:-}${address:-}${extra:-}" ]] || continue
    if [[ -z "${target:-}" || -z "${address:-}" || -n "${extra:-}" ]]; then
      fail "$NODES_FILE:$number: expected exactly: <ssh-target|local> <address>"
    fi
    valid_target "$target" || fail "$NODES_FILE:$number: invalid SSH target '$target'"
    valid_address "$address" || fail "$NODES_FILE:$number: address must be an IPv4 address or hostname (got '$address')"
    if (( ${#NODE_TARGETS[@]} > 0 )); then
      for i in "${!NODE_TARGETS[@]}"; do
        [[ "${NODE_TARGETS[$i]}" != "$target" ]] || fail "gateway host '$target' is listed more than once in $NODES_FILE"
        [[ "${NODE_ADDRESSES[$i]}" != "$address" ]] || fail "gateway address '$address' is listed more than once in $NODES_FILE"
      done
    fi
    NODE_TARGETS+=("$target")
    NODE_ADDRESSES+=("$address")
  done < "$NODES_FILE"
  (( ${#NODE_TARGETS[@]} > 0 )) || fail "$NODES_FILE must contain at least one gateway host"
  UPSTREAMS=""
  for i in "${!NODE_ADDRESSES[@]}"; do
    UPSTREAMS+="${UPSTREAMS:+,}${NODE_ADDRESSES[$i]}:${NODE_PORT}"
  done
}

validate_config() {
  [[ -n "${POSTGRES_PASSWORD:-}" ]] || fail "POSTGRES_PASSWORD is missing in .env"
  [[ -n "${REDIS_PASSWORD:-}" ]] || fail "REDIS_PASSWORD is missing in .env"
  [[ "$PREFIX" =~ ^[a-z0-9][a-z0-9_-]*$ ]] || fail "RUSTLIN_CLUSTER_PREFIX must match [a-z0-9][a-z0-9_-]*"
  [[ "$DATA_PREFIX" =~ ^[a-z0-9][a-z0-9_-]*$ ]] || fail "RUSTLIN_CLUSTER_DATA_PREFIX must match [a-z0-9][a-z0-9_-]*"
  valid_positive "$REPLICAS" && (( REPLICAS <= 64 )) || fail "RUSTLIN_GATEWAY_REPLICAS must be an integer from 1 to 64"
  valid_port "$POSTGRES_PORT" || fail "invalid RUSTLIN_CLUSTER_POSTGRES_PORT '$POSTGRES_PORT'"
  valid_port "$REDIS_PORT" || fail "invalid RUSTLIN_CLUSTER_REDIS_PORT '$REDIS_PORT'"
  valid_port "$NODE_PORT" || fail "invalid RUSTLIN_CLUSTER_NODE_PORT '$NODE_PORT'"
  valid_port "$EDGE_PORT" || fail "invalid RUSTLIN_CLUSTER_EDGE_PORT '$EDGE_PORT'"
  [[ "$NFS_VERSION" =~ ^[34]$ ]] || fail "RUSTLIN_CLUSTER_NFS_VERSION must be 3 or 4"
  valid_target "$INFRA_HOST" || fail "invalid RUSTLIN_CLUSTER_INFRA_HOST '$INFRA_HOST'"
  valid_target "$EDGE_HOST" || fail "invalid RUSTLIN_CLUSTER_EDGE_HOST '$EDGE_HOST'"
  valid_address "$INFRA_ADDRESS" || fail "RUSTLIN_CLUSTER_INFRA_ADDRESS is required (IPv4 or hostname)"
  valid_address "$INFRA_BIND" || fail "RUSTLIN_CLUSTER_INFRA_BIND must bind the private infra address"
  valid_address "$NFS_ADDRESS" || fail "RUSTLIN_CLUSTER_NFS_ADDRESS is required (IPv4 or hostname)"
  valid_address "$EDGE_BIND" || fail "invalid RUSTLIN_CLUSTER_EDGE_BIND '$EDGE_BIND'"
  [[ "$NFS_EXPORT" == /* && "$NFS_EXPORT" != "/" && "$NFS_EXPORT" =~ ^[A-Za-z0-9_./-]+$ ]] || fail "RUSTLIN_CLUSTER_NFS_EXPORT must be an absolute path without spaces"
  [[ "$REPO_DIR" == /* && "$REPO_DIR" != *[[:space:]]* ]] || fail "RUSTLIN_CLUSTER_REPO_DIR must be an absolute path without spaces"
  [[ "$STATE_DIR" == /* && "$STATE_DIR" != *[[:space:]]* ]] || fail "RUSTLIN_CLUSTER_STATE_DIR must be an absolute path without spaces"
  [[ -n "$CADDY_IMAGE" && "$CADDY_IMAGE" != *[[:space:]]* ]] || fail "RUSTLIN_CLUSTER_CADDY_IMAGE must be a single image reference"
  [[ -z "$CADDY_PULL_FROM" || "$CADDY_PULL_FROM" != *[[:space:]]* ]] || fail "RUSTLIN_CLUSTER_CADDY_PULL_FROM must be a single image reference"
  load_nodes
}

run_on() {
  local host="$1"
  shift
  local command="$*"
  if [[ "$host" == "local" ]]; then
    bash -c "$command"
  else
    # run_on commands never read stdin. Keep them from draining a caller's
    # stdin when this script is itself driven through a pipe or `bash -s`.
    "${SSH_CMD[@]}" -n "$host" "$command"
  fi
}

bind_for_host() {
  local host="$1" i
  for i in "${!NODE_TARGETS[@]}"; do
    if [[ "${NODE_TARGETS[$i]}" == "$host" ]]; then
      printf '%s' "${NODE_ADDRESSES[$i]}"
      return 0
    fi
  done
  printf '%s' "0.0.0.0"
}

node_project() {
  local index="$1"
  printf '%s-node-%s' "$PREFIX" "$((index + 1))"
}

node_caddyfile_for_bind() {
  local node_bind="$1" i
  for i in "${!NODE_ADDRESSES[@]}"; do
    if [[ "${NODE_ADDRESSES[$i]}" == "$node_bind" ]]; then
      printf 'node-%s.Caddyfile' "$((i + 1))"
      return 0
    fi
  done
  printf '%s' "node-1.Caddyfile"
}

edge_caddy_upstreams() {
  local i result=""
  for i in "${!NODE_ADDRESSES[@]}"; do
    result+="${result:+ }${NODE_ADDRESSES[$i]}:${NODE_PORT}"
  done
  printf '%s' "$result"
}

node_upstreams_from_ips() {
  local ips="$1" ip result=""
  for ip in $ips; do
    result+="${result:+ }${ip}:8787"
  done
  printf '%s' "$result"
}

# One Caddyfile shape is used at both layers: edge balances gateway hosts,
# and each node balances the gateway replicas on its own Docker network.
render_caddyfile() {
  local upstreams="$1"
  cat <<EOF
# Generated by rustlin-cluster.sh. Do not edit: the controller rewrites it.
{
    auto_https off
}

:8787 {
    reverse_proxy $upstreams {
        lb_policy least_conn
        lb_try_duration 3s
        lb_try_interval 250ms
        health_uri /healthz
        health_interval 1s
        health_timeout 1s
        health_fails 1
        flush_interval -1
        transport http {
            dial_timeout 500ms
        }
    }
}
EOF
}

write_caddyfile_on() {
  local host="$1" name="$2" content="$3"
  local target="$CADDY_DIR/$name" tmp="$CADDY_DIR/.$name.tmp"
  local q_target q_tmp q_dir
  q_target="$(quote "$target")"
  q_tmp="$(quote "$tmp")"
  q_dir="$(quote "$CADDY_DIR")"
  if [[ "$host" == "local" ]]; then
    mkdir -p "$CADDY_DIR"
    (umask 022; printf '%s\n' "$content" > "$tmp")
    chmod 644 "$tmp"
    mv -f "$tmp" "$target"
  else
    # This command reads the Caddyfile from stdin, so call ssh directly rather
    # than through run_on (which uses -n).
    printf '%s\n' "$content" | "${SSH_CMD[@]}" "$host" \
      "umask 022; mkdir -p $q_dir && cat > $q_tmp && chmod 644 $q_tmp && mv -f $q_tmp $q_target"
  fi
}

validate_caddyfile_on() {
  local host="$1" name="$2"
  local q_mount q_image q_config
  q_mount="$(quote "$CADDY_DIR:/etc/caddy:ro")"
  q_image="$(quote "$CADDY_IMAGE")"
  q_config="$(quote "/etc/caddy/$name")"
  run_on "$host" \
    "docker run --rm --pull never --network none -v $q_mount $q_image caddy validate --config $q_config --adapter caddyfile >/dev/null"
}

ensure_caddy_image() {
  local host="$1" q_image q_source
  q_image="$(quote "$CADDY_IMAGE")"
  if run_on "$host" "docker image inspect $q_image >/dev/null 2>&1"; then
    return 0
  fi
  echo "  pulling Caddy image $CADDY_IMAGE on $host ..."
  if run_on "$host" "docker pull $q_image"; then
    return 0
  fi
  if [[ -n "$CADDY_PULL_FROM" ]]; then
    q_source="$(quote "$CADDY_PULL_FROM")"
    echo "  primary pull failed; trying $CADDY_PULL_FROM and tagging it as $CADDY_IMAGE ..."
    run_on "$host" "docker pull $q_source && docker tag $q_source $q_image" \
      || fail "could not pull $CADDY_IMAGE (or its RUSTLIN_CLUSTER_CADDY_PULL_FROM mirror) on $host"
    return 0
  fi
  fail "could not pull $CADDY_IMAGE on $host; pull it there first or set RUSTLIN_CLUSTER_CADDY_PULL_FROM to a reachable mirror image"
}

gateway_replica_addresses() {
  local host="$1" project="$2"
  local ids raw ip result="" count=0
  ids="$(gateway_replica_ids "$host" "$project")"
  [[ -n "$ids" ]] || fail "$host/$project: no running gateway replicas"
  # docker inspect accepts several container IDs; keep them all in one shell
  # command (newlines from the ID list would otherwise start a new command).
  ids="${ids//$'\n'/ }"
  raw="$(run_on "$host" "docker inspect -f '{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}' $ids")" \
    || fail "$host/$project: could not inspect gateway replica addresses"
  while IFS= read -r ip; do
    [[ -n "$ip" ]] || continue
    [[ "$ip" =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]] || fail "$host/$project: invalid gateway replica address '$ip'"
    case " $result " in
      *" $ip "*) continue ;;
    esac
    result+="${result:+ }$ip"
    count=$((count + 1))
  done <<<"$raw"
  [[ "$count" -eq "$REPLICAS" ]] \
    || fail "$host/$project: expected $REPLICAS distinct gateway address(es), found $count"
  printf '%s' "$result"
}

# Print the variables Compose and the gateway containers need. The base .env
# supplies secrets; the cluster topology and per-host listen address override
# the corresponding values. No secret is passed on a command line.
runtime_env_for_host() {
  local node_bind="$1" line
  while IFS= read -r line || [[ -n "$line" ]]; do
    case "$line" in
      RUSTLIN_CLUSTER_*=*|RUSTLIN_GATEWAY_REPLICAS=*) continue ;;
    esac
    printf '%s\n' "$line"
  done < "$BASE_ENV"
  printf '\n# Generated by rustlin-cluster.sh -- do not edit this file.\n'
  printf 'RUSTLIN_CLUSTER_PREFIX=%s\n' "$PREFIX"
  printf 'RUSTLIN_CLUSTER_DATA_PREFIX=%s\n' "$DATA_PREFIX"
  printf 'RUSTLIN_CLUSTER_REPO_DIR=%s\n' "$REPO_DIR"
  printf 'RUSTLIN_CLUSTER_INFRA_ADDRESS=%s\n' "$INFRA_ADDRESS"
  printf 'RUSTLIN_CLUSTER_INFRA_BIND=%s\n' "$INFRA_BIND"
  printf 'RUSTLIN_CLUSTER_POSTGRES_PORT=%s\n' "$POSTGRES_PORT"
  printf 'RUSTLIN_CLUSTER_REDIS_PORT=%s\n' "$REDIS_PORT"
  printf 'RUSTLIN_CLUSTER_NFS_ADDRESS=%s\n' "$NFS_ADDRESS"
  printf 'RUSTLIN_CLUSTER_NFS_EXPORT=%s\n' "$NFS_EXPORT"
  printf 'RUSTLIN_CLUSTER_NFS_VERSION=%s\n' "$NFS_VERSION"
  printf 'RUSTLIN_CLUSTER_NODE_BIND=%s\n' "$node_bind"
  printf 'RUSTLIN_CLUSTER_NODE_PORT=%s\n' "$NODE_PORT"
  printf 'RUSTLIN_CLUSTER_EDGE_BIND=%s\n' "$EDGE_BIND"
  printf 'RUSTLIN_CLUSTER_EDGE_PORT=%s\n' "$EDGE_PORT"
  printf 'RUSTLIN_CLUSTER_PROXY_UPSTREAMS=%s\n' "$UPSTREAMS"
  printf 'RUSTLIN_GATEWAY_REPLICAS=%s\n' "$REPLICAS"
  printf 'RUSTLIN_CLUSTER_CADDY_IMAGE=%s\n' "$CADDY_IMAGE"
  printf 'RUSTLIN_CLUSTER_CADDY_DIR=%s\n' "$CADDY_DIR"
  printf 'RUSTLIN_CLUSTER_NODE_CADDY_FILE=%s\n' "$(node_caddyfile_for_bind "$node_bind")"
}

install_runtime_env() {
  local host="$1" node_bind="$2"
  local state_q tmp_q target_q caddy_q
  if [[ "$host" == "local" ]]; then
    mkdir -p "$STATE_DIR" "$CADDY_DIR"
    chmod 700 "$STATE_DIR"
    chmod 755 "$CADDY_DIR"
    (umask 077; runtime_env_for_host "$node_bind" > "$STATE_DIR/runtime.env.tmp")
    chmod 600 "$STATE_DIR/runtime.env.tmp"
    mv -f "$STATE_DIR/runtime.env.tmp" "$STATE_DIR/runtime.env"
  else
    state_q="$(quote "$STATE_DIR")"
    caddy_q="$(quote "$CADDY_DIR")"
    tmp_q="$(quote "$STATE_DIR/runtime.env.tmp")"
    target_q="$(quote "$STATE_DIR/runtime.env")"
    runtime_env_for_host "$node_bind" | "${SSH_CMD[@]}" "$host" \
      "umask 077; mkdir -p $state_q $caddy_q && chmod 700 $state_q && chmod 755 $caddy_q && cat > $tmp_q && chmod 600 $tmp_q && mv -f $tmp_q $target_q"
  fi
}

compose_on() {
  local host="$1" project="$2" profile="$3"
  shift 3
  local q_repo q_env q_file q_project q_profile
  q_repo="$(quote "$REPO_DIR")"
  q_env="$(quote "$STATE_DIR/runtime.env")"
  q_file="$(quote "$REPO_DIR/compose.cluster.yaml")"
  q_project="$(quote "$project")"
  q_profile="$(quote "$profile")"
  run_on "$host" \
    "cd $q_repo && docker compose --project-directory $q_repo --env-file $q_env -f $q_file -p $q_project --profile $q_profile $*"
}

reload_caddy_on() {
  local host="$1" project="$2" service="$3" name="$4"
  compose_on "$host" "$project" gateway exec -T "$service" \
    caddy reload --config "/etc/caddy/$name" --adapter caddyfile
}

build_on() {
  local host="$1" q_repo q_image q_script
  q_repo="$(quote "$REPO_DIR")"
  q_image="$(quote "$IMAGE")"
  q_script="$(quote "$REPO_DIR/rustlin-gateway.sh")"
  echo "  building gateway + proxy binaries on $host"
  run_on "$host" "cd $q_repo && RIG_IMAGE=$q_image bash $q_script build"
}

ensure_infra_volumes() {
  local host="$1" volume
  for volume in "${DATA_PREFIX}-postgres-data" "${DATA_PREFIX}-redis-data"; do
    run_on "$host" "docker volume inspect $(quote "$volume") >/dev/null 2>&1 || docker volume create $(quote "$volume") >/dev/null"
  done
}

gateway_replica_ids() {
  local host="$1" project="$2"
  run_on "$host" "docker ps --filter label=com.docker.compose.project=$project --filter label=com.docker.compose.service=rustlin-gateway --format '{{.ID}}'"
}

wait_for_gateway_replicas() {
  local host="$1" project="$2" expected="$3"
  local attempt ids count id state all_healthy
  for attempt in $(seq 1 60); do
    ids="$(gateway_replica_ids "$host" "$project" 2>/dev/null || true)"
    count="$(printf '%s\n' "$ids" | awk 'NF { n += 1 } END { print n + 0 }')"
    if [[ "$count" == "$expected" ]]; then
      all_healthy=1
      while IFS= read -r id; do
        [[ -n "$id" ]] || continue
        state="$(run_on "$host" "docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}' $id" 2>/dev/null || true)"
        [[ "$state" == "healthy" ]] || all_healthy=0
      done <<<"$ids"
      if [[ "$all_healthy" -eq 1 ]]; then
        return 0
      fi
    fi
    sleep 2
  done
  fail "$host/$project did not reach $expected healthy gateway replica(s)"
}

set_cluster_value() {
  local key="$1" value="$2" tmp line found=0
  tmp="$(mktemp "$CLUSTER_CONFIG.tmp.XXXXXX")"
  while IFS= read -r line || [[ -n "$line" ]]; do
    if [[ "$line" == "$key="* ]]; then
      printf '%s=%s\n' "$key" "$value"
      found=1
    else
      printf '%s\n' "$line"
    fi
  done < "$CLUSTER_CONFIG" > "$tmp"
  if [[ "$found" -eq 0 ]]; then
    printf '%s=%s\n' "$key" "$value" >> "$tmp"
  fi
  chmod 644 "$tmp"
  mv -f "$tmp" "$CLUSTER_CONFIG"
  export "$key=$value"
}

cmd_check() {
  validate_config
  echo "rustlin cluster configuration"
  echo "  compose prefix : $PREFIX (data volumes: $DATA_PREFIX)"
  echo "  infra          : $INFRA_HOST   $INFRA_ADDRESS (PostgreSQL $POSTGRES_PORT, Redis $REDIS_PORT)"
  echo "  edge           : $EDGE_HOST   $EDGE_BIND:$EDGE_PORT"
  echo "  proxy upstreams: $UPSTREAMS"
  echo "  proxy image    : $CADDY_IMAGE (Caddy HTTP, least_conn per request)"
  echo "  NFS            : $NFS_ADDRESS:$NFS_EXPORT (v$NFS_VERSION)"
  local i
  for i in "${!NODE_TARGETS[@]}"; do
    echo "  gateway node $((i + 1)): ${NODE_TARGETS[$i]}   ${NODE_ADDRESSES[$i]}:$NODE_PORT   $REPLICAS replica(s)"
  done

  local -A checked=()
  local host
  for host in "$INFRA_HOST" "$EDGE_HOST" "${NODE_TARGETS[@]}"; do
    [[ -n "${checked[$host]:-}" ]] && continue
    checked[$host]=1
    echo "  checking $host"
    run_on "$host" "docker version >/dev/null && docker compose version >/dev/null && test -f $(quote "$REPO_DIR/compose.cluster.yaml")" \
      || fail "$host: Docker/Compose or $REPO_DIR/compose.cluster.yaml is unavailable"
  done

  install_runtime_env "$INFRA_HOST" "$(bind_for_host "$INFRA_HOST")"
  compose_on "$INFRA_HOST" "$INFRA_PROJECT" infra config --quiet
  for i in "${!NODE_TARGETS[@]}"; do
    host="${NODE_TARGETS[$i]}"
    install_runtime_env "$host" "${NODE_ADDRESSES[$i]}"
    compose_on "$host" "$(node_project "$i")" gateway config --quiet
  done
  install_runtime_env "$EDGE_HOST" "$(bind_for_host "$EDGE_HOST")"
  compose_on "$EDGE_HOST" "$EDGE_PROJECT" edge config --quiet
  echo "check passed"
}

cmd_up() {
  local want_infra=0 want_gateway=0 want_edge=0 role i host project
  local node_addresses upstreams caddyfile node_file edge_upstreams
  if (( $# == 0 )); then
    want_infra=1
    want_gateway=1
    want_edge=1
  else
    for role in "$@"; do
      case "$role" in
        infra) want_infra=1 ;;
        gateway) want_gateway=1 ;;
        edge) want_edge=1 ;;
        *) fail "up accepts only: infra, gateway, edge" ;;
      esac
    done
  fi
  validate_config

  if (( want_infra == 1 )); then
    host="$INFRA_HOST"
    echo "starting PostgreSQL and Redis on $host ..."
    ensure_infra_volumes "$host"
    install_runtime_env "$host" "$(bind_for_host "$host")"
    compose_on "$host" "$INFRA_PROJECT" infra up -d --wait --wait-timeout 300
  fi
  if (( want_gateway == 1 )); then
    for i in "${!NODE_TARGETS[@]}"; do
      host="${NODE_TARGETS[$i]}"
      project="$(node_project "$i")"
      echo "starting gateway node $((i + 1)) on $host (${NODE_ADDRESSES[$i]}) ..."
      install_runtime_env "$host" "${NODE_ADDRESSES[$i]}"
      build_on "$host"
      ensure_caddy_image "$host"
      compose_on "$host" "$project" gateway up -d --wait --wait-timeout 300 --force-recreate rustlin-gateway
      wait_for_gateway_replicas "$host" "$project" "$REPLICAS"
      node_addresses="$(gateway_replica_addresses "$host" "$project")"
      upstreams="$(node_upstreams_from_ips "$node_addresses")"
      caddyfile="$(render_caddyfile "$upstreams")"
      node_file="node-$((i + 1)).Caddyfile"
      write_caddyfile_on "$host" "$node_file" "$caddyfile"
      validate_caddyfile_on "$host" "$node_file"
      compose_on "$host" "$project" gateway up -d --wait --wait-timeout 300 --force-recreate rustlin-node-proxy
    done
  fi
  if (( want_edge == 1 )); then
    host="$EDGE_HOST"
    echo "starting edge Caddy proxy on $host ($EDGE_BIND:$EDGE_PORT -> $UPSTREAMS) ..."
    install_runtime_env "$host" "$(bind_for_host "$host")"
    ensure_caddy_image "$host"
    edge_upstreams="$(edge_caddy_upstreams)"
    caddyfile="$(render_caddyfile "$edge_upstreams")"
    write_caddyfile_on "$host" "edge.Caddyfile" "$caddyfile"
    validate_caddyfile_on "$host" "edge.Caddyfile"
    compose_on "$host" "$EDGE_PROJECT" edge up -d --wait --wait-timeout 300 --force-recreate rustlin-proxy
  fi
  echo "rustlin cluster is up; public endpoint: $EDGE_BIND:$EDGE_PORT; gateway nodes: ${#NODE_TARGETS[@]}, replicas per node: $REPLICAS"
}

cmd_scale() {
  (( $# == 1 )) || usage
  local target="$1" i host project
  local node_addresses upstreams caddyfile node_file
  valid_positive "$target" && (( target <= 64 )) || fail "scale expects an integer from 1 to 64"
  validate_config
  set_cluster_value RUSTLIN_GATEWAY_REPLICAS "$target"
  REPLICAS="$target"
  for i in "${!NODE_TARGETS[@]}"; do
    host="${NODE_TARGETS[$i]}"
    project="$(node_project "$i")"
    echo "scaling gateway node $((i + 1)) on $host to $REPLICAS replica(s) ..."
    install_runtime_env "$host" "${NODE_ADDRESSES[$i]}"
    ensure_caddy_image "$host"
    compose_on "$host" "$project" gateway up -d --wait --wait-timeout 300 rustlin-gateway
    wait_for_gateway_replicas "$host" "$project" "$REPLICAS"
    node_addresses="$(gateway_replica_addresses "$host" "$project")"
    upstreams="$(node_upstreams_from_ips "$node_addresses")"
    caddyfile="$(render_caddyfile "$upstreams")"
    node_file="node-$((i + 1)).Caddyfile"
    write_caddyfile_on "$host" "$node_file" "$caddyfile"
    validate_caddyfile_on "$host" "$node_file"
    compose_on "$host" "$project" gateway up -d --wait --wait-timeout 300 rustlin-node-proxy
    reload_caddy_on "$host" "$project" rustlin-node-proxy "$node_file"
    echo "  node Caddy reloaded: $upstreams"
  done
  echo "gateway replicas per host: $REPLICAS; total capacity: $((REPLICAS * ${#NODE_TARGETS[@]})) replica(s)"
}

cmd_status() {
  validate_config
  local i host project
  echo "== $INFRA_HOST / $INFRA_PROJECT =="
  run_on "$INFRA_HOST" "docker ps -a --filter label=com.docker.compose.project=$INFRA_PROJECT --format 'table {{.Names}}\t{{.Status}}\t{{.Ports}}'" || true
  for i in "${!NODE_TARGETS[@]}"; do
    host="${NODE_TARGETS[$i]}"
    project="$(node_project "$i")"
    echo "== $host / $project =="
    run_on "$host" "docker ps -a --filter label=com.docker.compose.project=$project --format 'table {{.Names}}\t{{.Status}}\t{{.Ports}}'" || true
  done
  echo "== $EDGE_HOST / $EDGE_PROJECT =="
  run_on "$EDGE_HOST" "docker ps -a --filter label=com.docker.compose.project=$EDGE_PROJECT --format 'table {{.Names}}\t{{.Status}}\t{{.Ports}}'" || true
}

cmd_stop() {
  validate_config
  local i host
  host="$EDGE_HOST"
  install_runtime_env "$host" "$(bind_for_host "$host")"
  compose_on "$host" "$EDGE_PROJECT" edge stop
  for i in "${!NODE_TARGETS[@]}"; do
    host="${NODE_TARGETS[$i]}"
    install_runtime_env "$host" "${NODE_ADDRESSES[$i]}"
    compose_on "$host" "$(node_project "$i")" gateway stop
  done
  host="$INFRA_HOST"
  install_runtime_env "$host" "$(bind_for_host "$host")"
  compose_on "$host" "$INFRA_PROJECT" infra stop
  echo "rustlin cluster stopped; data volumes were kept"
}

cmd_down() {
  validate_config
  local i host
  host="$EDGE_HOST"
  install_runtime_env "$host" "$(bind_for_host "$host")"
  compose_on "$host" "$EDGE_PROJECT" edge down --remove-orphans
  for i in "${!NODE_TARGETS[@]}"; do
    host="${NODE_TARGETS[$i]}"
    install_runtime_env "$host" "${NODE_ADDRESSES[$i]}"
    compose_on "$host" "$(node_project "$i")" gateway down --remove-orphans
  done
  host="$INFRA_HOST"
  install_runtime_env "$host" "$(bind_for_host "$host")"
  compose_on "$host" "$INFRA_PROJECT" infra down --remove-orphans
  echo "rustlin cluster containers removed; named and NFS volumes were kept"
}

cmd_add_node() {
  (( $# == 2 )) || usage
  local target="$1" address="$2" i
  valid_target "$target" || fail "invalid SSH target '$target'"
  valid_address "$address" || fail "invalid gateway address '$address'"
  validate_config
  for i in "${!NODE_TARGETS[@]}"; do
    [[ "${NODE_TARGETS[$i]}" != "$target" ]] || fail "gateway host '$target' is already in $NODES_FILE"
    [[ "${NODE_ADDRESSES[$i]}" != "$address" ]] || fail "gateway address '$address' is already in $NODES_FILE"
  done
  printf '\n%s %s\n' "$target" "$address" >> "$NODES_FILE"
  echo "added gateway host $target ($address) to $NODES_FILE"
  echo "Next: install/pull this repository at $REPO_DIR on $target, allow SSH key access, run bootstrap-nfs on the infra host, then: $0 up"
}

cmd_bootstrap_nfs() {
  local i client options entry exports_file original tmp
  validate_config
  [[ "$INFRA_HOST" == "local" ]] || fail "bootstrap-nfs must run on the infra host (RUSTLIN_CLUSTER_INFRA_HOST is '$INFRA_HOST')"
  (( EUID == 0 )) || fail "bootstrap-nfs needs root; run: sudo $0 bootstrap-nfs"
  local command
  for command in exportfs systemctl rsync; do
    command -v "$command" >/dev/null 2>&1 || fail "$command not found; install nfs-kernel-server and rsync on the infra host"
  done
  install -d -m 0755 "$NFS_EXPORT"
  if [[ -n "${RUSTLIN_CLUSTER_NFS_SEED_FROM:-}" && -d "$RUSTLIN_CLUSTER_NFS_SEED_FROM" ]]; then
    if [[ -z "$(ls -A "$NFS_EXPORT")" ]]; then
      echo "seeding $NFS_EXPORT from $RUSTLIN_CLUSTER_NFS_SEED_FROM ..."
      rsync -a --numeric-ids "$RUSTLIN_CLUSTER_NFS_SEED_FROM/" "$NFS_EXPORT/"
    else
      echo "NFS export $NFS_EXPORT is not empty; seed copy skipped"
    fi
  fi
  [[ -f "$NFS_EXPORT/bin/good" ]] || fail "$NFS_EXPORT/bin/good missing; set RUSTLIN_CLUSTER_NFS_SEED_FROM to an existing righome volume before the first bootstrap"

  options="rw,sync,no_subtree_check,no_root_squash"
  entry="$NFS_EXPORT"
  for i in "${!NODE_ADDRESSES[@]}"; do
    client="${NODE_ADDRESSES[$i]}"
    entry+=" ${client}(${options})"
  done
  if [[ -n "${RUSTLIN_CLUSTER_NFS_ALLOW:-}" ]]; then
    entry+=" ${RUSTLIN_CLUSTER_NFS_ALLOW}"
  fi

  exports_file="/etc/exports"
  original="/etc/exports.rustlin-cluster.orig"
  if [[ ! -f "$original" && -f "$exports_file" ]]; then
    cp -a "$exports_file" "$original"
  fi
  tmp="$(mktemp /tmp/rustlin-cluster-exports.XXXXXX)"
  awk '
    $0 == "# BEGIN rustlin-cluster managed exports" { skip = 1; next }
    $0 == "# END rustlin-cluster managed exports" { skip = 0; next }
    !skip { print }
  ' "$exports_file" > "$tmp"
  {
    echo "# BEGIN rustlin-cluster managed exports"
    echo "$entry"
    echo "# END rustlin-cluster managed exports"
  } >> "$tmp"
  install -m 0644 "$tmp" "$exports_file"
  rm -f "$tmp"
  systemctl enable --now nfs-server >/dev/null
  exportfs -ra
  systemctl is-active --quiet nfs-server || fail "nfs-server is not active"
  exportfs -v | grep -F "$NFS_EXPORT" >/dev/null || fail "NFS export did not appear in exportfs -v"
  echo "NFS export ready: $entry"
  echo "Allow NFS (TCP/UDP 111, 2049, and mountd) from gateway hosts only in the host firewall."
}

command="${1:-}"
[[ -n "$command" ]] || usage
shift
case "$command" in
  bootstrap-nfs) cmd_bootstrap_nfs "$@" ;;
  check) cmd_check "$@" ;;
  up|start) cmd_up "$@" ;;
  status) cmd_status "$@" ;;
  scale) cmd_scale "$@" ;;
  add-node) cmd_add_node "$@" ;;
  stop) cmd_stop "$@" ;;
  down) cmd_down "$@" ;;
  help|-h|--help) usage ;;
  *) usage ;;
esac
