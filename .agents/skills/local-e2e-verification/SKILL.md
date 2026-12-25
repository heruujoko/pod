---
name: local-e2e-verification
description: Runs and debugs the service on this machine only, natively or in containers. Use when starting the service locally, calling its API, running or debugging verify-e2e.sh, resolving a port conflict, or before reporting a change as verified.
---

# Local verification

Verify only against this machine, and only through the scripts below. They replace the addresses of all
dependencies with local ones. `run-local.sh` also refuses to start if a `DATABASE_URL`, `REDIS_URL`, or
`EXTERNAL_*_ENDPOINT` variable points to another machine, and the scripts that use Docker refuse a
daemon on another machine. Do not work around a refusal.

| Command | What it checks | Needs |
|---|---|---|
| `scripts/check.sh` | format, lints, tests, generated code, the refusals of the other scripts | `protoc` |
| `.agi/verification/scripts/test-databases.sh` | ignored service tests against attached databases | Docker, free database ports |
| `.agi/verification/scripts/verify-e2e.sh` | the image in real containers, over both transports | `protoc`, Docker, free ports |
| `.agi/verification/scripts/stack.sh` | nothing; runs `docker compose` with the given arguments | Docker, free ports |
| `.agi/verification/scripts/run-local.sh` | nothing; runs the service for you to try | `protoc` only for `pod-cli smoke` |

Run `scripts/check.sh` after every change. Also run `verify-e2e.sh` after changing the transport,
settings, dependencies, migrations, `Dockerfile`, or anything in `.agi/verification/`.

## Run the service

`stack.sh` gives each checkout its own containers and volumes. Do not call `docker compose` directly,
because it would share them between checkouts.

1. Start the dependencies: the mock upstream and any attached databases. The first run builds the
   image, which takes several minutes.

   ```bash
   .agi/verification/scripts/stack.sh up -d --build --wait
   ```

2. Start the service. It runs until Ctrl-C.

   ```bash
   .agi/verification/scripts/run-local.sh
   ```

3. Call it from another terminal, over HTTP and gRPC:

   ```bash
   curl -i http://127.0.0.1:8080/readyz
   curl -i http://127.0.0.1:8080/v1/echo -H 'content-type: application/json' \
     -H 'x-request-id: try-1' --data '{"message":"hi","forwardUpstream":true}'
   cargo run -p pod-cli -- smoke --endpoint http://127.0.0.1:50051 \
     --method pod.api.echo.v1.EchoService/Echo --json '{"message":"hi"}' -H 'x-request-id: try-2'
   ```

   `smoke` calls any unary RPC in `proto/`, and prints the response and its metadata.

4. Stop the dependencies and delete their data:

   ```bash
   .agi/verification/scripts/stack.sh down -v
   ```

Without Docker, replace step 1 with this command in its own terminal. Attached databases still need
Docker.

```bash
HTTP_ADDR=127.0.0.1:8081 GRPC_ADDR=127.0.0.1:50052 cargo run -p service -- --mode mock-upstream
```

To let the service call the upstream over HTTP instead of gRPC, set `UPSTREAM_TRANSPORT=http` for
`run-local.sh`, or for `stack.sh` if the service runs in a container. To see more logs from
`run-local.sh`, set `LOG_LEVEL=debug`, or `LOG_LEVEL=info,service=debug` for only those of the `service`
crate.

## Ports

| Variable | Default | Used by |
|---|---|---|
| `HTTP_PORT` | 8080 | the service |
| `GRPC_PORT` | 50051 | the service |
| `UPSTREAM_HTTP_PORT` | 8081 | the mock upstream |
| `UPSTREAM_GRPC_PORT` | 50052 | the mock upstream |
| `POSTGRES_PORT` | 5432 | PostgreSQL, if attached |
| `REDIS_PORT` | 6379 | Redis, if attached |

If a port is taken, choose another one. Never stop the program that uses it. All three scripts read
these variables, so export them in every terminal that you use:

```bash
export HTTP_PORT=18080 GRPC_PORT=15051
.agi/verification/scripts/verify-e2e.sh
```

## Run the end-to-end check

```bash
.agi/verification/scripts/verify-e2e.sh
```

It builds the image and starts it with a mock upstream, once for each transport between them. It checks
the probes, HTTP and gRPC calls, that `x-request-id` reaches the upstream and both logs, the error
format, that the process is not root, and a clean stop. On any exit it removes the containers,
volumes, and image that it created. It can run while the stack from the previous section is up only if
you choose other ports.

It knows only the Echo API. When you replace Echo with your own API, replace those calls too.

## Debug a failure

`verify-e2e.sh` prints `FAILED:` with the name of the check, followed by the container logs. Then it
removes the containers, so to look at a problem more closely, reproduce it with
[the steps above](#run-the-service). To run the service itself in a container as well:

```bash
.agi/verification/scripts/stack.sh --profile service up -d --build
.agi/verification/scripts/stack.sh logs service
.agi/verification/scripts/stack.sh --profile service down -v
```

- **There is no shell in the image**, so `docker exec` with `sh` fails. Use the logs, the HTTP and gRPC
  ports, and `docker inspect`.
- **Follow one request:** take `request_id` from the error response or the `x-request-id` header.
  Find its `request error` line in this service's log and read `causes`. If the only cause is an
  upstream status, the upstream usually answered: search its log for the same request ID to find its
  reason. If there is a local cause, such as `Connection refused` or a timeout, it may never have
  received the call. Over gRPC, a status such as `Unavailable` can appear next to a local cause, and
  then does not mean that the upstream answered. Upstream errors, including 400, 404, 409, and 429,
  reach the caller with a generic message; their causes are only in the log.
- **A container exits at once:** its last log line names each invalid or missing setting. With
  PostgreSQL attached, it can also be a failed connection or migration.
- **`/readyz` returns 503:** the response names the failed check, and the log has the cause. See
  [Health](../repo-architecture/SKILL.md#health).
- **`docker build` fails, but `scripts/check.sh` passes:** `.dockerignore` sends only `Cargo.toml`,
  `Cargo.lock`, and `crates/` to the build, without Markdown and hidden files.

## Slow tests of the template tools

Some tests of `attach` compile whole copies of this repository. They are ignored by default. Run them
after changing `crates/pod-cli/templates/` or `attach`:

```bash
cargo test --locked -p pod-cli --test scaffold -- --ignored
```

They need the crates.io index, and do nothing in a service that already has an adapter. They keep their
build output in `target/scaffold`, which takes several gigabytes and can be deleted at any time.
