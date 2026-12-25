#!/usr/bin/env bash
# Test the Docker guards and how stack.sh calls Compose. Uses a fake `docker`, and starts nothing.
set -euo pipefail

scripts="$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
temp=$(mktemp -d)
trap 'rm -rf "$temp"' EXIT

fail() {
  printf 'FAILED: %s\n' "$1" >&2
  exit 1
}

mkdir "$temp/bin"
cat >"$temp/bin/docker" <<'STUB'
#!/usr/bin/env bash
echo "telemetry=${DOCKER_CLI_OTEL_EXPORTER_OTLP_ENDPOINT-}${OTEL_EXPORTER_OTLP_ENDPOINT-}${OTEL_EXPORTER_OTLP_TRACES_ENDPOINT-}${OTEL_EXPORTER_OTLP_METRICS_ENDPOINT-}." >>"$FAKE_CALLS"
case "$1 ${2:-}" in
  "context show") echo chosen ;;
  "context inspect")
    [[ "$*" == *" chosen" && "$FAKE_ENDPOINT" != unknown ]] || { echo "evil error" >&2; exit 1; }
    echo "$FAKE_ENDPOINT"
    ;;
  *)
    echo "context=$DOCKER_CONTEXT builder=$BUILDX_BUILDER,${BUILDX_CONFIG##*/target/} $*" >>"$FAKE_LOG"
    ;;
esac
# pod:example:start
[[ "$1" == context ]] ||
  echo "transport=${UPSTREAM_TRANSPORT:-} port=${UPSTREAM_CONTAINER_PORT:-}." >>"$FAKE_LOG"
# pod:example:end
STUB
chmod +x "$temp/bin/docker"
export FAKE_LOG="$temp/log" FAKE_CALLS="$temp/calls"

# with_docker <endpoint> <command...>
with_docker() {
  local endpoint=$1
  shift
  : >"$FAKE_LOG"
  : >"$FAKE_CALLS"
  # HOME, because verify-e2e.sh prefers the programs in ~/.cargo/bin.
  env HOME="$temp" PATH="$temp/bin:$PATH" FAKE_ENDPOINT="$endpoint" "$@" 2>&1
}

for endpoint in tcp://evil:2375 ssh://user@evil http://evil npipe:////./pipe/evil unknown ""; do
  for command in "stack.sh up" verify-e2e.sh; do
    # Unquoted to split the arguments.
    if output=$(cd "$scripts" && with_docker "$endpoint" ./$command); then
      fail "$command accepted the endpoint '$endpoint'"
    fi
    [[ "$output" == *"refusing to use Docker"* ]] || fail "wrong error for '$endpoint': $output"
    [[ "$output" != *evil* ]] || fail "$command printed the endpoint '$endpoint'"
    [[ ! -s "$FAKE_LOG" ]] || fail "$command used Docker: $(cat "$FAKE_LOG")"
  done
done

# The database script must skip Docker without adapters and refuse a remote daemon otherwise.
mkdir -p "$temp/db/.agi/verification" "$temp/db/crates/service"
cp -R "$scripts" "$temp/db/.agi/verification/scripts"
: >"$temp/db/crates/service/Cargo.toml"
with_docker tcp://evil:2375 "$temp/db/.agi/verification/scripts/test-databases.sh" || fail "unattached script failed"
[[ ! -s "$FAKE_CALLS" ]] || fail "unattached script used Docker"
for adapter in postgres redis; do
  for padding in plain padded; do
    if [[ "$padding" == padded ]]; then
      printf ' \t# pod:attached:%s \t\n' "$adapter" >"$temp/db/crates/service/Cargo.toml"
    else
      printf '# pod:attached:%s\n' "$adapter" >"$temp/db/crates/service/Cargo.toml"
    fi
    if output=$(with_docker tcp://evil:2375 "$temp/db/.agi/verification/scripts/test-databases.sh"); then
      fail "$padding $adapter accepted a remote Docker daemon"
    fi
    [[ "$output" == *"refusing to use Docker"* && "$output" != *evil* ]] || fail "wrong remote Docker error: $output"
    [[ ! -s "$FAKE_LOG" ]] || fail "$adapter used remote Docker"
  done
done

# compose_call <checkout> [NAME=value...]: print how `stack.sh down -v` calls Docker.
compose_call() {
  local checkout=$1
  shift
  with_docker unix:///run/docker.sock "$@" "$checkout/.agi/verification/scripts/stack.sh" down -v ||
    fail "stack.sh failed"
  cat "$FAKE_LOG"
}

# expect <text> <pattern>
expect() {
  # Unquoted to match as a pattern.
  [[ "$1" == $2 ]] || fail "expected: $2
in: $1"
}

root="$scripts/../../.."
call=$(compose_call "$root")
expect "${call%%$'\n'*}" "context=chosen builder=chosen,buildx compose --project-name *-local-[0-9]* --file .agi/verification/docker-compose.yml down -v"
# pod:example:start
expect "$call" "*transport=grpc port=50051."
expect "$(compose_call "$root" UPSTREAM_TRANSPORT=http UPSTREAM_CONTAINER_PORT=1)" "*transport=http port=8080."
expect "$(compose_call "$root" UPSTREAM_TRANSPORT=grpc UPSTREAM_CONTAINER_PORT=1)" "*transport=grpc port=50051."
if output=$(with_docker unix:///run/docker.sock UPSTREAM_TRANSPORT=invalid "$root/.agi/verification/scripts/stack.sh" up); then
  fail "invalid transport accepted"
fi
[[ "$output" == *"UPSTREAM_TRANSPORT"* ]] || fail "missing invalid transport error"
[[ ! -s "$FAKE_LOG" ]] || fail "invalid transport used Docker"
# pod:example:end
expect "$(compose_call "$root" BUILDX_BUILDER=remote BUILDX_CONFIG=/remote)" "* builder=chosen,buildx *"

# Docker's own programs would use a collector configured in the shell, too.
for name in {DOCKER_CLI_,}OTEL_EXPORTER_OTLP_ENDPOINT OTEL_EXPORTER_OTLP_{TRACES,METRICS}_ENDPOINT; do
  compose_call "$root" "$name=http://evil" >/dev/null
  # Every call counts, including those that look up the context.
  expect "$(sort -u "$FAKE_CALLS")" "telemetry=."
done

# The project name belongs to the checkout, however its path is written.
ln -s "$(cd "$root" && pwd)" "$temp/link"
[[ "$(compose_call "$temp/link")" == "$call" ]] || fail "a symlink to the checkout changes the project name"
mkdir -p "$temp/copy/.agi/verification"
cp -R "$scripts" "$temp/copy/.agi/verification/scripts"
[[ "$(compose_call "$temp/copy")" != "$call" ]] || fail "two checkouts share a project name"

echo "The scripts refuse remote Docker daemons, and each checkout has its own stack."
