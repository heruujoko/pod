#!/usr/bin/env bash
# Run the service natively against the local stack, which stack.sh starts.
#
#   run-local.sh           run the service until Ctrl-C
#   run-local.sh --check   only check that every dependency is local, and start nothing
#
# Ports: HTTP_PORT (8080), GRPC_PORT (50051).
# pod:example:start
# Of the mock upstream: UPSTREAM_HTTP_PORT (8081), UPSTREAM_GRPC_PORT (50052). UPSTREAM_TRANSPORT
# selects grpc (default) or http.
# pod:example:end
set -euo pipefail

CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.."

# A Homebrew cargo ignores rust-toolchain.toml, so prefer the one managed by rustup.
if [[ -d "${HOME:-}/.cargo/bin" ]]; then
  export PATH="$HOME/.cargo/bin:$PATH"
fi

case "$#:${1:-}" in
  0:) check_only=false ;;
  1:--check) check_only=true ;;
  *)
    echo "usage: run-local.sh [--check]" >&2
    exit 2
    ;;
esac

export HTTP_ADDR="127.0.0.1:${HTTP_PORT:-8080}"
export GRPC_ADDR="127.0.0.1:${GRPC_PORT:-50051}"
export SHUTDOWN_DELAY_MS="${SHUTDOWN_DELAY_MS-0}"
export LOG_FORMAT="${LOG_FORMAT:-pretty}"
# A proxy would receive the calls meant for this machine.
export NO_PROXY="127.0.0.1,localhost,::1" no_proxy="127.0.0.1,localhost,::1"

# A collector configured in the shell may be shared.
unset OTEL_EXPORTER_OTLP_ENDPOINT OTEL_EXPORTER_OTLP_{TRACES,METRICS}_ENDPOINT

# Always override the endpoints: values inherited from the shell may point to a shared environment.
# pod:example:start
export EXTERNAL_UPSTREAM_TRANSPORT="${UPSTREAM_TRANSPORT:-grpc}"
if [[ "$EXTERNAL_UPSTREAM_TRANSPORT" == http ]]; then
  export EXTERNAL_UPSTREAM_ENDPOINT="http://127.0.0.1:${UPSTREAM_HTTP_PORT:-8081}"
else
  export EXTERNAL_UPSTREAM_ENDPOINT="http://127.0.0.1:${UPSTREAM_GRPC_PORT:-50052}"
fi
# pod:example:end
# pod:attach:local-env

# Keep this last: it must see the environment that the service gets. Both run through `cargo run`,
# so variables from Cargo's configuration are covered too.
cargo run --quiet --locked -p pod-cli -- check-local-env

if "$check_only"; then
  echo "All dependencies are local."
  exit
fi
exec cargo run --locked -p service
