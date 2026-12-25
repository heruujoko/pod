#!/usr/bin/env bash
# Test that stack.sh and verify-e2e.sh refuse a Docker daemon on another machine, and how stack.sh calls
# Compose. Uses a fake `docker`, and starts nothing.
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
case "$1 ${2:-}" in
  "context show") echo chosen ;;
  "context inspect")
    [[ "$*" == *" chosen" && "$FAKE_ENDPOINT" != unknown ]] || { echo "evil error" >&2; exit 1; }
    echo "$FAKE_ENDPOINT"
    ;;
  *) echo "context=$DOCKER_CONTEXT builder=$BUILDX_BUILDER,${BUILDX_CONFIG##*/target/} transport=${UPSTREAM_TRANSPORT:-} port=${UPSTREAM_CONTAINER_PORT:-} $*" >>"$FAKE_LOG" ;;
esac
STUB
chmod +x "$temp/bin/docker"
export FAKE_LOG="$temp/log"

# with_docker <endpoint> <command...>
with_docker() {
  local endpoint=$1
  shift
  : >"$FAKE_LOG"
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
grpc=$(compose_call "$root")
expect "$grpc" "context=chosen builder=chosen,buildx transport=grpc port=50051 compose --project-name *-local-[0-9]* --file .agi/verification/docker-compose.yml down -v"
expect "$(compose_call "$root" UPSTREAM_TRANSPORT=http UPSTREAM_CONTAINER_PORT=1)" "* transport=http port=8080 *"
expect "$(compose_call "$root" UPSTREAM_TRANSPORT=grpc UPSTREAM_CONTAINER_PORT=1)" "* transport=grpc port=50051 *"
if output=$(with_docker unix:///run/docker.sock UPSTREAM_TRANSPORT=invalid "$root/.agi/verification/scripts/stack.sh" up); then
  fail "invalid transport accepted"
fi
[[ "$output" == *"UPSTREAM_TRANSPORT"* ]] || fail "missing invalid transport error"
[[ ! -s "$FAKE_LOG" ]] || fail "invalid transport used Docker"
expect "$(compose_call "$root" BUILDX_BUILDER=remote BUILDX_CONFIG=/remote)" "* builder=chosen,buildx *"

# The project name belongs to the checkout, however its path is written.
ln -s "$(cd "$root" && pwd)" "$temp/link"
[[ "$(compose_call "$temp/link")" == "$grpc" ]] || fail "a symlink to the checkout changes the project name"
mkdir -p "$temp/copy/.agi/verification"
cp -R "$scripts" "$temp/copy/.agi/verification/scripts"
[[ "$(compose_call "$temp/copy")" != "$grpc" ]] || fail "two checkouts share a project name"

echo "The scripts refuse remote Docker daemons, and each checkout has its own stack."
