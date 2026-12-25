#!/usr/bin/env bash
# Run `docker compose` on the local stack of this checkout.
#
#   stack.sh up -d --build --wait   start what run-local.sh needs
#   stack.sh down -v                remove it, including its data
#
# `stack.sh --profile service ...` includes the service itself. The ports are those of run-local.sh.
# So is UPSTREAM_TRANSPORT. pod:example:line
set -euo pipefail

CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.."
source .agi/verification/scripts/local-docker.sh

# Differs between checkouts, so that `down -v` in one cannot remove the data of another. Not the `pwd`
# of Bash, which on macOS keeps the letter case in which the path was typed.
checkout=$(env pwd -P)
hash=$(printf '%s' "$checkout" | cksum | cut -d ' ' -f 1)
[[ "$hash" =~ ^[0-9]+$ ]] || { echo "cannot derive the project name" >&2; exit 1; }
project="pod-service-local-$hash"

# pod:example:start
# The port of the mock upstream inside the network of the stack.
export UPSTREAM_TRANSPORT="${UPSTREAM_TRANSPORT:-grpc}"
case "$UPSTREAM_TRANSPORT" in
  http) export UPSTREAM_CONTAINER_PORT=8080 ;;
  grpc) export UPSTREAM_CONTAINER_PORT=50051 ;;
  *) echo "UPSTREAM_TRANSPORT must be grpc or http" >&2; exit 1 ;;
esac
# pod:example:end

use_local_docker
exec docker compose --project-name "$project" --file .agi/verification/docker-compose.yml "$@"
