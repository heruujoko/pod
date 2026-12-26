# pod-service

A backend service in Rust that serves the same API over HTTP and gRPC. It is built from the `pod`
template: you create a repository from the template for each service, and rename it.
The template contains an example API, Echo, which you replace with your own. <!-- pod:example:line -->

- The API is defined by Protobuf contracts in `proto/`. The code for both transports is generated from
  them and checked in.
- Request IDs, trace IDs, and caller services are logged; request and trace context are passed to
  other services. Identity headers are ignored until you add authentication.
- PostgreSQL and Redis can be added with one command each.
- Everything can be verified on your own machine, without a shared environment.

## Prerequisites

- **Rust through [rustup](https://rustup.rs).** The version, 1.90, is pinned in `rust-toolchain.toml`,
  and rustup installs it on first use.
- **`protoc`**, the Protobuf compiler. On macOS: `brew install protobuf`. On Debian or Ubuntu:
  `apt install protobuf-compiler`.
- **Docker** with Compose, running on this machine, for the local stack and the end-to-end check.

If Rust is also installed through Homebrew, its `cargo` may come first on the `PATH`. That one ignores
`rust-toolchain.toml`, and builds may fail with `requires rustc 1.89`. Put rustup's first:

```bash
export PATH="$HOME/.cargo/bin:$PATH"
```

The scripts in this repository do this themselves.

## Start a new service from the template

Do this once. If the title above is already the name of your service, it is done.

Create a repository with **Use this template** on GitHub, or use the command below. Do not fork:
GitHub does not allow a fork of your own repository in the same account.

```bash
gh repo create billing-service --template heruujoko/pod --private --clone
cd billing-service
cargo run -p pod-cli -- init billing-service
scripts/check.sh
git add . && git commit -m "Initialize service"
```

`init` renames the binary, the image, the default `SERVICE_NAME`, the local Compose project, and these
documents. The crate stays `crates/service`.

<!-- pod:example:start -->
### Remove the example

Echo and its mock upstream are a complete example: contracts, all layers, tests, and end-to-end checks.
The recipes refer to them, so keep them until you have added your first RPC. Then commit everything, and
remove them:

```bash
cargo run -p pod-cli -- remove-example
scripts/check.sh
git add . && git commit -m "Remove the example"
```

The command deletes the files of the example and what the `pod:example:` comments mark in others, so do
not put your own code there. It works before or after `attach`. It changes nothing if one of these files
has uncommitted changes, or if a marked place is missing.
<!-- pod:example:end -->

## Take later fixes from the template

A service made from the template has no common history with it, so merging does not work. Template
versions are tags such as `v0.1.0`; the version in `crates/pod-core/Cargo.toml` records the version
the service started from. Commit your work, fetch the template tags under a separate prefix, and apply the
changes between two versions. Take all of them: `crates/service` must match the API of `pod-core`.

```bash
git fetch --no-tags https://github.com/heruujoko/pod.git 'refs/tags/*:refs/template/*'
git diff refs/template/v0.1.0 refs/template/v0.2.0 | git apply --3way
cargo run -p pod-cli -- proto gen
cargo check --workspace
scripts/check.sh
```

Replace the example versions with yours. Resolve any conflicts before `proto gen`, and keep the name of
your service. If `Cargo.lock` has conflicts, run `git checkout --theirs Cargo.lock`; cargo then adds the
crates that only your service uses. This undoes your own updates of dependencies, so compare the versions
with `git diff HEAD -- Cargo.lock`, and repeat those updates with `cargo update`. Commit everything together.

If `git apply` reports that a file `does not exist in index`, it has changed nothing. For a file that you
deleted, add `-- . ':!<path>'` to `git diff`, with one `':!<path>'` for each, and repeat the command.

## Run and verify it

Start the dependencies, and then the service, which runs until Ctrl-C. A service without dependencies
does not need the first command, which then fails with `no service selected`.
With the example, it builds an image, which takes several minutes the first time. <!-- pod:example:line -->

```bash
.agi/verification/scripts/stack.sh up -d --build --wait
.agi/verification/scripts/run-local.sh
```

Call it from another terminal:

```bash
curl http://127.0.0.1:8080/readyz
```

<!-- pod:example:start -->
The example answers with the message and the metadata that its upstream received:

```bash
curl http://127.0.0.1:8080/v1/echo -H 'content-type: application/json' \
  --data '{"message":"hi","forwardUpstream":true}'
```
<!-- pod:example:end -->

Then press Ctrl-C, stop the dependencies, and run the end-to-end check, which uses the same ports:

```bash
.agi/verification/scripts/stack.sh down -v
.agi/verification/scripts/verify-e2e.sh
```

If a port is taken, see [Ports](.agents/skills/local-e2e-verification/SKILL.md#ports).

Next, [add your own RPC](.agents/skills/repo-architecture/SKILL.md#recipe-add-an-incoming-rpc).

## Commands

GitHub Actions runs three workflows on pull requests and pushes to `master`. Test runs the local checks,
the ignored compile tests of `pod-cli`, the tests against attached databases, and the container
end-to-end check in parallel.
In the template repository, it also runs the end-to-end check without the example. <!-- pod:example:line -->
Build compiles the workspace in release mode and builds the container image, without publishing it.
Dependencies checks the crates for known vulnerabilities and unwanted licences, also once a week, and
Dependabot proposes updates; see [AGENTS.md](AGENTS.md#dependencies).
Release runs on version tags; see [Release](#release).

| Command | Purpose |
|---|---|
| `scripts/check.sh` | check format, lints, tests, and generated code; run it before every commit |
| `cargo run -p pod-cli -- proto gen` | generate code after changing a contract |
| `cargo run -p pod-cli -- proto check` | fail if the generated code is stale |
| `cargo run -p pod-cli -- attach postgres` | [add PostgreSQL](.agents/skills/proto-and-attach/SKILL.md#attach-postgresql-or-redis) |
| `cargo run -p pod-cli -- attach redis` | add Redis |
| `cargo run -p pod-cli -- attach --list` | show what is attached |
| `cargo run -p pod-cli -- init <name>` | rename the service |
| `cargo run -p pod-cli -- remove-example` | [remove the Echo example](#remove-the-example) <!-- pod:example:line --> |
| `cargo run -p pod-cli -- smoke --help` | show how to call a gRPC method from the command line |
| `.agi/verification/scripts/stack.sh <arguments>` | run `docker compose` on the local stack of this checkout |
| `.agi/verification/scripts/run-local.sh` | run the service against the local stack |
| `.agi/verification/scripts/test-databases.sh` | run ignored tests against attached databases |
| `.agi/verification/scripts/verify-e2e.sh` | test the image in containers |
| `docker build -t pod-service:local .` | build only the image |

## Release

To publish the image of a service, push a tag with a [semantic version](https://semver.org), without build
metadata such as `+build1`:

```bash
git tag v1.2.3
git push origin v1.2.3
```

GitHub Actions runs the tests on the tagged commit, and then publishes the image for linux/amd64 as
`ghcr.io/<owner>/<repository>`, in lower case, with the tags `1.2.3`, `1.2`, and `latest`. A pre-release
such as `v1.2.3-rc.1` gets only the tag `1.2.3-rc.1`. `latest` is the version that was published last,
even if it is not the highest. In the template repository, tags publish nothing.

The image appears under **Packages** on the page of the repository. A new package can be private even if
the repository is public; its settings control who can pull it.

Tags can move, so deploy the digest, which the summary of the workflow run shows:

```bash
docker pull ghcr.io/<owner>/<repository>@sha256:<digest>
```

## Settings

The service reads its settings from environment variables. The table at the top of
[`crates/service/src/config.rs`](crates/service/src/config.rs) lists them, including those of attached
databases. At startup, the service reports all missing and invalid ones together. Two more control the
logs:

| Variable | Default | Values |
|---|---|---|
| `LOG_LEVEL` | `info` | `off`, `error`, `warn`, `info`, `debug`, `trace`; or with levels for single modules, such as `info,service=debug` |
| `LOG_FORMAT` | `json` | `json`, `pretty` |

A plain `debug` or `trace` applies only to the crates `service` and `pod_core`: libraries stay at `info`,
because they log what peers send, which may contain secrets, unless you name them, as in `info,h2=debug`.

Each log line has `service`, the `SERVICE_NAME`, and the lines of a request have its `request_id`, which
upstreams receive. Together, they let you follow a request across services in one log store.

Before you deploy, read about [caller identity](AGENTS.md#caller-identity),
[health and startup](.agents/skills/repo-architecture/SKILL.md#health),
[encrypted database connections](.agents/skills/proto-and-attach/SKILL.md#in-production), and
[migrations](.agents/skills/proto-and-attach/SKILL.md#migrations).

### Metrics and traces

Set `OTEL_EXPORTER_OTLP_ENDPOINT` to the URL of an OpenTelemetry collector that accepts OTLP over gRPC, such
as `http://collector:4317`, to export:

- the histograms `http.server.request.duration`, `rpc.server.call.duration`, and, for calls to upstreams
  over either transport, `rpc.client.call.duration`. They have the route or method and the status, so they
  also give the number of requests and errors. Like `latency_ms` in the log, the duration of an HTTP request
  ends with the response headers, so a response that your handler streams is measured only until then.
- a span for each request, except probes and reflection, and one for each call to an upstream. A trace
  continues that of the caller, and is left out if the caller did not sample it.

`service.name` is `SERVICE_NAME`. The exporter also reads the standard `OTEL_EXPORTER_OTLP_HEADERS`, for
example for a token. Other endpoint variables have no effect. If the collector fails, the service only logs
a warning. Without the setting, nothing is exported, but trace IDs are still logged and passed on.
`run-local.sh` never exports anything.

## Layout

| Path | Contents |
|---|---|
| `proto/` | the contracts |
| `crates/service/` | the service |
| `crates/pod-core/` | shared runtime code |
| `crates/pod-cli/` | the tools |
| `.agi/verification/` | the local stack and its scripts |
| `docs/plans/` | the design of the template and its history |

[AGENTS.md](AGENTS.md) describes the architecture and its rules, for people as well as AI agents.

## Licence

MIT. See [LICENSE](LICENSE).
