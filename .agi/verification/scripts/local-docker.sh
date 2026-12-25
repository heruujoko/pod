# Sourced by the scripts that use Docker, from the root of the repository.

# Fail unless Docker commands go to a daemon on this machine, and make sure that they still do later.
# Never prints the endpoint, which may hold credentials.
use_local_docker() {
  local context endpoint
  # Docker, Compose, and the builder would send their own telemetry to a collector configured in the shell.
  unset {DOCKER_CLI_,}OTEL_EXPORTER_OTLP_ENDPOINT OTEL_EXPORTER_OTLP_{TRACES,METRICS}_ENDPOINT
  # Docker resolves DOCKER_HOST, DOCKER_CONTEXT, and the selected context, in that order. If DOCKER_HOST
  # is set, the context is `default`, and has that endpoint.
  if ! context=$(docker context show 2>/dev/null) || [[ -z "$context" ]] ||
    ! endpoint=$(docker context inspect --format '{{.Endpoints.docker.Host}}' "$context" 2>/dev/null); then
    echo "refusing to use Docker: cannot determine which daemon it uses" >&2
    return 1
  fi
  if [[ "$endpoint" != unix://* ]]; then
    echo "refusing to use Docker: its daemon must be on this machine, behind a unix:// socket;" \
      "check DOCKER_HOST, DOCKER_CONTEXT, and \`docker context ls\`" >&2
    return 1
  fi
  # Selecting another context meanwhile then has no effect.
  export DOCKER_CONTEXT="$context"
  # The builder selected with `docker buildx use` may be remote, whereas the one that has the name of the
  # context is the daemon itself. Some versions of Compose ignore BUILDX_BUILDER, so also use a separate
  # configuration, in which no builder is selected.
  export BUILDX_BUILDER="$context" BUILDX_CONFIG="$PWD/target/buildx"
}
