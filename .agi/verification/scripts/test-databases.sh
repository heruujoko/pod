#!/usr/bin/env bash
# Run ignored service tests against attached databases in an isolated local Compose project.
# Removes its containers, network, and volumes on exit. Set POSTGRES_PORT or REDIS_PORT if needed.
set -euo pipefail

CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.."
source .agi/verification/scripts/local-docker.sh
if [[ -d "${HOME:-}/.cargo/bin" ]]; then
  export PATH="$HOME/.cargo/bin:$PATH"
fi

services=() ports=()
if grep -q '^[[:space:]]*# pod:attached:postgres[[:space:]]*$' crates/service/Cargo.toml; then
  services+=(postgres) ports+=(POSTGRES_PORT)
fi
if grep -q '^[[:space:]]*# pod:attached:redis[[:space:]]*$' crates/service/Cargo.toml; then
  services+=(redis) ports+=(REDIS_PORT)
fi
if [[ ${#services[@]} -eq 0 ]]; then
  echo "No databases attached; skipping database tests."
  exit 0
fi
export POSTGRES_PORT="${POSTGRES_PORT:-5432}" REDIS_PORT="${REDIS_PORT:-6379}"
use_local_docker
for name in "${ports[@]}"; do
  port=${!name}
  [[ "$port" =~ ^[0-9]{1,5}$ ]] && (( 10#$port >= 1 && 10#$port <= 65535 )) || { echo "$name must be a valid port number" >&2; exit 1; }
  if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
    echo "port $port is in use; set $name to a free port" >&2
    exit 1
  fi
done
nonce=$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n')
[[ "$nonce" =~ ^[0-9a-f]{32}$ ]] || { echo "failed to generate project name" >&2; exit 1; }
project="pod-db-$$-$nonce"
compose() {
  docker compose --project-name "$project" --file .agi/verification/docker-compose.yml "$@"
}
finish() {
  local status=$?
  trap - EXIT
  trap '' INT TERM HUP
  set +e
  echo "Tearing down $project"
  set -m
  compose down --volumes --remove-orphans --timeout 5 &
  if ! wait $!; then
    echo "Teardown failed for $project" >&2
    [[ $status -ne 0 ]] || status=1
  fi
  exit "$status"
}
trap finish EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
compose up --detach --wait "${services[@]}"
export DATABASE_URL="postgres://service:local-only@127.0.0.1:$POSTGRES_PORT/service"
export REDIS_URL="redis://127.0.0.1:$REDIS_PORT"
cargo test --locked -p service -- --ignored
