#!/usr/bin/env bash
# Run `docker compose` on the local stack of this checkout.
#
#   stack.sh up -d --build --wait   start what run-local.sh needs
#   stack.sh down -v                remove it, including its data
#
# `stack.sh --profile service ...` includes the service itself. The ports, and UPSTREAM_TRANSPORT, are
# those of run-local.sh.
set -euo pipefail

CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.."
source .agi/verification/scripts/local-docker.sh

# Differs between checkouts, so that `down -v` in one cannot remove the data of another. Not the `pwd`
# of Bash, which on macOS keeps the letter case in which the path was typed.
checkout=$(env pwd -P)
hash=$(printf '%s' "$checkout" | cksum | cut -d ' ' -f 1)
[[ "$hash" =~ ^[0-9]+$ ]] || { echo "cannot derive the project name" >&2; exit 1; }
project="pod-service-local-$hash"

# The port of the mock upstream inside the network of the stack.
if [[ "${UPSTREAM_TRANSPORT:-grpc}" == http ]]; then
  export UPSTREAM_CONTAINER_PORT=8080
else
  export UPSTREAM_CONTAINER_PORT=50051
fi

use_local_docker
exec docker compose --project-name "$project" --file .agi/verification/docker-compose.yml "$@"
