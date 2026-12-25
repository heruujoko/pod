#!/usr/bin/env bash
# Test that run-local.sh refuses dependencies on other machines. Starts nothing.
set -euo pipefail

run_local="$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)/run-local.sh"

fail() {
  printf 'FAILED: %s\n' "$1" >&2
  exit 1
}

# Run the check with only the given NAME=value variables that name dependencies.
check() {
  env -u DATABASE_URL -u REDIS_URL "$@" "$run_local" --check 2>&1
}

accepts() {
  local output
  output=$(check "$@") || fail "refused $*: $output"
}

# refuses <NAME=value> [variable the refusal names, if not NAME]
refuses() {
  local value=${1#*=} output
  if output=$(check "$1"); then
    fail "accepted $1"
  fi
  [[ "$output" == *"refusing to run locally: ${2:-${1%%=*}} must"* ]] ||
    fail "wrong error for $1: $output"
  [[ "$output" != *"$value"* && "$output" != *evil* ]] || fail "printed the value of $1"
}

accepts EXTERNAL_BILLING_ENDPOINT=http://localhost:9000
# pod:example:start
# Overridden, not trusted.
accepts EXTERNAL_UPSTREAM_ENDPOINT=http://evil.com
# The port is part of the final URL, so it must not be able to change the host.
refuses UPSTREAM_GRPC_PORT=1@evil.com EXTERNAL_UPSTREAM_ENDPOINT
# pod:example:end

# Removed, so that a run cannot send telemetry to a collector configured in the shell.
for name in OTEL_EXPORTER_OTLP_ENDPOINT OTEL_EXPORTER_OTLP_{TRACES,METRICS}_ENDPOINT; do
  accepts "$name=http://evil.com"
done

refuses EXTERNAL_BILLING_ENDPOINT=http://127.0.0.1.evil.com
refuses EXTERNAL_BILLING_ENDPOINT=http://localhost@evil.com
refuses "EXTERNAL_BILLING_ENDPOINT=http://evil.com/?x=127.0.0.1"
# Attached adapters override these two, so afterwards the guard only sees local values.
if grep -q '^export DATABASE_URL=' "$run_local"; then
  accepts DATABASE_URL=postgres://evil.com/db
  refuses POSTGRES_PORT=1@evil.com DATABASE_URL
else
  refuses "DATABASE_URL=postgres://u@127.0.0.1/db?host=evil.com"
  refuses "DATABASE_URL=postgres://u@127.0.0.1/db?hostaddr=203.0.113.1"
fi
if grep -q '^export REDIS_URL=' "$run_local"; then
  accepts REDIS_URL=redis://evil.com
  refuses REDIS_PORT=1@evil.com REDIS_URL
else
  refuses REDIS_URL=redis://:evil@cache.example.com
fi

echo "run-local.sh refuses remote dependencies."
