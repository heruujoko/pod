#!/usr/bin/env bash
# Build the image and verify the service in real containers.
# With the example, it does so over both transports to the mock upstream. pod:example:line
#
# Needs Docker on this machine, and the free ports on 127.0.0.1 that are listed below, which can be
# changed through the variables of the same name.
# Removes the containers, network, and image tag that it created on any exit.
set -euo pipefail

CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.."
source .agi/verification/scripts/local-docker.sh

# A Homebrew cargo ignores rust-toolchain.toml, so prefer the one managed by rustup.
if [[ -d "${HOME:-}/.cargo/bin" ]]; then
  export PATH="$HOME/.cargo/bin:$PATH"
fi

export HTTP_PORT="${HTTP_PORT:-8080}" GRPC_PORT="${GRPC_PORT:-50051}"
ports=(HTTP_PORT GRPC_PORT)
# pod:example:start
export UPSTREAM_HTTP_PORT="${UPSTREAM_HTTP_PORT:-8081}" UPSTREAM_GRPC_PORT="${UPSTREAM_GRPC_PORT:-50052}"
ports+=(UPSTREAM_HTTP_PORT UPSTREAM_GRPC_PORT)
# pod:example:end
# pod:attach:e2e-ports

# Unique, so that teardown cannot touch another run or another service made from this template.
nonce=$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n') || { echo "failed to generate project name" >&2; exit 1; }
[[ "$nonce" =~ ^[0-9a-f]{32}$ ]] || { echo "invalid project name entropy" >&2; exit 1; }
project="pod-service-e2e-$$-$nonce"
export IMAGE="$project:local"

STOP_TIMEOUT=10  # After this many seconds, `docker stop` kills the container.
STOP_LIMIT=5     # An idle service must stop within this many seconds.

created=false
current="starting"
stage="" # Precedes the names of the checks.

compose() {
  docker compose --project-name "$project" --file .agi/verification/docker-compose.yml \
    --profile service "$@"
}

teardown() {
  compose down --volumes --remove-orphans --timeout 5 || return
  if docker image inspect "$IMAGE" >/dev/null 2>&1; then
    docker image rm "$IMAGE" >/dev/null
  fi
}

finish() {
  local status=$?
  trap - EXIT
  trap '' INT TERM HUP
  set +e
  if [[ $status -ne 0 ]]; then
    printf '\nFAILED: %s\n' "$current" >&2
  fi
  if "$created"; then
    if [[ $status -ne 0 ]]; then
      printf '\n==> Container logs\n' >&2
      compose logs --no-color >&2
    fi
    printf '\n==> Tearing down %s\n' "$project"
    # In its own process group, so that another Ctrl-C does not interrupt it.
    set -m
    teardown &
    if ! wait $!; then
      echo "Teardown failed. Look for leftovers with: docker ps -a --filter name=$project" >&2
      [[ $status -ne 0 ]] || status=1
    fi
  fi
  exit "$status"
}
trap finish EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# Name the check that follows, for the output and for the failure message.
check() {
  current="$stage$1"
  printf '  - %s\n' "$current"
}

fail() {
  printf '%s\n' "$1" >&2
  exit 1
}

# contains <text> <expected part>
contains() {
  [[ "$1" == *"$2"* ]] || fail "expected to find: $2
in: $1"
}

# wait_until <seconds> <command...>
wait_until() {
  local deadline=$((SECONDS + $1))
  shift
  until "$@"; do
    [[ $SECONDS -lt $deadline ]] || fail "timed out"
    sleep 0.2
  done
}

port_is_taken() {
  (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null
}

# request <expected status> <curl arguments...>: print the response headers and body.
request() {
  local expected=$1 response
  shift
  # -q ignores ~/.curlrc, which could add a proxy or headers.
  response=$(curl -q --silent --show-error --include --noproxy '*' --max-time 10 "$@") || fail "curl request failed"
  [[ "${response%%$'\r'*}" == *" $expected"* ]] || fail "expected status $expected, but got: $response"
  printf '%s\n' "$response"
}

is_live() {
  local state
  state=$(docker inspect --format '{{.State.Status}}' "$container") || fail "docker inspect failed"
  [[ "$state" == running ]] || fail "the service container is $state"
  curl -q --silent --fail --noproxy '*' --max-time 2 "$base/healthz" >/dev/null 2>&1
}

# Whether gRPC health reports SERVING. The request is an empty message, and the response has the field
# `status = 1`, each after five bytes that hold a flag and the length.
grpc_is_serving() {
  local response
  response=$(printf '\0\0\0\0\0' | curl -q --silent --noproxy '*' --max-time 2 --http2-prior-knowledge \
    -H 'content-type: application/grpc' -H 'te: trailers' --data-binary @- \
    "http://127.0.0.1:$GRPC_PORT/grpc.health.v1.Health/Check" | od -An -tx1 | tr -d ' \n')
  [[ "$response" == 00000000020801 ]]
}

# pod:example:start
smoke() {
  cargo run --quiet --locked -p pod-cli -- smoke --endpoint "http://127.0.0.1:$GRPC_PORT" \
    --method pod.api.echo.v1.EchoService/Echo --timeout-ms 10000 "$@"
}

# has_logged <compose service> <request ID> <inbound transport>
has_logged() {
  local logs line
  logs=$(compose logs --no-color --no-log-prefix "$1") || fail "compose logs failed"
  while IFS= read -r line; do
    if [[ "$line" == '{'*'}' && "$line" == *'"message":"request completed"'* &&
      "$line" == *"\"request_id\":\"$2\""* && "$line" == *"\"transport\":\"$3\""* ]]; then
      return
    fi
  done <<<"$logs"
  return 1
}

# Check what the mock upstream observed, as reported in a response body, and both services' logs.
# verify_propagation <response> <request ID> <inbound transport of the service>
verify_propagation() {
  contains "$1" '"message":"hi"'
  contains "$1" "\"requestId\":\"$2\""
  # Only the upstream sees the service as its caller.
  contains "$1" '"callerService":"service"'
  wait_until 10 has_logged service "$2" "$3"
  wait_until 10 has_logged mock-upstream "$2" "$upstream_log_name"
}

# Check the Echo API, which calls the mock upstream.
verify_echo() {
  local response id

  check "POST /v1/echo propagates x-request-id"
  id="$project-$UPSTREAM_TRANSPORT-post"
  response=$(request 200 "$base/v1/echo" -H "x-request-id: $id" -H 'x-baggage-env: local' \
    -H 'content-type: application/json' --data '{"message":"hi","forwardUpstream":true}') || fail "POST request failed"
  contains "$response" "x-request-id: $id"
  verify_propagation "$response" "$id" Http

  check "GET /v1/echo/{message} propagates x-request-id"
  id="$project-$UPSTREAM_TRANSPORT-get"
  response=$(request 200 "$base/v1/echo/hi?forwardUpstream=true" -H "x-request-id: $id" \
    -H 'x-baggage-env: local') || fail "request failed"
  contains "$response" "x-request-id: $id"
  verify_propagation "$response" "$id" Http

  check "gRPC Echo propagates x-request-id"
  id="$project-$UPSTREAM_TRANSPORT-rpc"
  response=$(smoke --json '{"message":"hi","forwardUpstream":true}' -H "x-request-id: $id" \
    -H 'x-baggage-env: local') || fail "request failed"
  contains "$response" "\"x-request-id\":\"$id\""
  verify_propagation "$response" "$id" Grpc

  check "an invalid request returns the error envelope"
  id="$project-$UPSTREAM_TRANSPORT-error"
  response=$(request 400 "$base/v1/echo" -H "x-request-id: $id" \
    -H 'content-type: application/json' --data '{"message":""}') || fail "invalid request check failed"
  contains "$response" '{"error":{'
  contains "$response" '"code":"INVALID_ARGUMENT"'
  contains "$response" "\"request_id\":\"$id\""
  if response=$(smoke --json '{"message":""}' 2>&1); then
    fail "gRPC accepted an invalid request: $response"
  fi
  contains "$response" 'gRPC error InvalidArgument'
}
# pod:example:end

verify_service() {
  local base="http://127.0.0.1:$HTTP_PORT" container owner started elapsed exit_code

  printf '\n==> Verifying the service\n'

  check "the containers start"
  compose up --detach --no-build
  container=$(compose ps --quiet service) || fail "compose ps failed"
  [[ -n "$container" ]] || fail "compose ps returned no service container"

  check "GET /healthz and /readyz return 200"
  wait_until 30 is_live
  request 200 "$base/healthz" >/dev/null
  request 200 "$base/readyz" >/dev/null

  check "gRPC health reports SERVING"
  wait_until 10 grpc_is_serving

  # Check your own API here, as you would call it.
  verify_echo # pod:example:line

  check "the service does not run as root"
  # Asks the kernel, because the image has no shell and its configuration is only a claim.
  owner=$(docker top "$container" -eo uid,pid | awk 'NR == 2 { print $1 }') || fail "docker top failed"
  [[ "$owner" =~ ^[0-9]+$ && "$owner" -ne 0 ]] || fail "it runs as user ID '$owner'"

  check "docker stop ends the service cleanly"
  started=$SECONDS
  docker stop --time "$STOP_TIMEOUT" "$container" >/dev/null
  elapsed=$((SECONDS - started))
  exit_code=$(docker inspect --format '{{.State.ExitCode}}' "$container") || fail "docker inspect failed"
  [[ "$exit_code" == 0 ]] || fail "it exited with status $exit_code"
  [[ $elapsed -lt $STOP_LIMIT ]] || fail "it took $elapsed seconds"
}

printf '==> Preparing\n'

check "Docker is local and available"
use_local_docker || fail "no local Docker daemon"
docker info >/dev/null || fail "Docker is not running"
docker compose version >/dev/null

check "the ports are free"
for name in "${ports[@]}"; do
  port=${!name}
  [[ "$port" =~ ^[0-9]+$ ]] || fail "$name must be a port number"
  if port_is_taken "$port"; then
    fail "port $port is in use; stop its owner yourself, or set $name to a free port"
  fi
done

# pod:example:start
check "pod-cli builds"
cargo build --quiet --locked -p pod-cli
# pod:example:end

check "the image builds"
created=true
docker build --tag "$IMAGE" .
image_size=$(docker image inspect --format '{{.Size}}' "$IMAGE" |
  awk '{ printf "%.1f MB", $1 / 1000000 }') || fail "image inspect failed"
printf 'Image size: %s\n' "$image_size"

# pod:example:start
export UPSTREAM_TRANSPORT=http UPSTREAM_CONTAINER_PORT=8080
upstream_log_name=Http stage="[http] "
verify_service

# The run that follows is over gRPC.
export UPSTREAM_TRANSPORT=grpc UPSTREAM_CONTAINER_PORT=50051
upstream_log_name=Grpc stage="[grpc] "
# pod:example:end
verify_service

printf '\nAll end-to-end checks passed in %s seconds.\n' "$SECONDS"
