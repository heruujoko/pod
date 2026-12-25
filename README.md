# pod-service

A backend service in Rust that serves the same API over HTTP and gRPC. It is built from the `pod`
template: you clone the repository once per service, rename it, and replace the example API, Echo, with
your own.

- The API is defined by Protobuf contracts in `proto/`. The code for both transports is generated from
  them and checked in.
- The request ID, trace, caller, and user of each request are logged and passed on to other services.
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

Do this once. If the title above is already the name of your service, skip the second command.

```bash
git clone git@github.com:heruujoko/pod.git billing-service && cd billing-service
cargo run -p pod-cli -- init billing-service
scripts/check.sh
```

`init` renames the binary, the image, the default `SERVICE_NAME`, the local Compose project, and these
documents. The crate stays `crates/service`. Afterwards, point `origin` to the repository of your
service:

```bash
git remote set-url origin <URL of your repository>
```

## Run and verify it

Start the dependencies, and then the service, which runs until Ctrl-C. The first command builds an
image, which takes several minutes the first time.

```bash
.agi/verification/scripts/stack.sh up -d --build --wait
.agi/verification/scripts/run-local.sh
```

Call it from another terminal:

```bash
curl http://127.0.0.1:8080/v1/echo -H 'content-type: application/json' \
  --data '{"message":"hi","forwardUpstream":true}'
```

The answer contains the message and the metadata that the upstream received. Then press Ctrl-C, stop
the dependencies, and run the end-to-end check, which uses the same ports:

```bash
.agi/verification/scripts/stack.sh down -v
.agi/verification/scripts/verify-e2e.sh
```

If a port is taken, see [Ports](.agents/skills/local-e2e-verification/SKILL.md#ports).

Next, [add your own RPC](.agents/skills/repo-architecture/SKILL.md#recipe-add-an-incoming-rpc).

## Commands

GitHub Actions runs two workflows on pull requests and pushes to `master`. Test runs the local checks,
the ignored attach compile tests, and the container end-to-end check in parallel. Build compiles the
workspace in release mode and builds the container image, without publishing it.

| Command | Purpose |
|---|---|
| `scripts/check.sh` | check format, lints, tests, and generated code; run it before every commit |
| `cargo run -p pod-cli -- proto gen` | generate code after changing a contract |
| `cargo run -p pod-cli -- proto check` | fail if the generated code is stale |
| `cargo run -p pod-cli -- attach postgres` | [add PostgreSQL](.agents/skills/proto-and-attach/SKILL.md#attach-postgresql-or-redis) |
| `cargo run -p pod-cli -- attach redis` | add Redis |
| `cargo run -p pod-cli -- attach --list` | show what is attached |
| `cargo run -p pod-cli -- init <name>` | rename the service |
| `cargo run -p pod-cli -- smoke --help` | show how to call a gRPC method from the command line |
| `.agi/verification/scripts/stack.sh <arguments>` | run `docker compose` on the local stack of this checkout |
| `.agi/verification/scripts/run-local.sh` | run the service against the local stack |
| `.agi/verification/scripts/verify-e2e.sh` | test the image in containers |
| `docker build -t pod-service:local .` | build only the image |

## Settings

The service reads its settings from environment variables. The table at the top of
[`crates/service/src/config.rs`](crates/service/src/config.rs) lists them, including those of attached
databases. At startup, the service reports all missing and invalid ones together. Two more control the
logs:

| Variable | Default | Values |
|---|---|---|
| `LOG_LEVEL` | `info` | `off`, `error`, `warn`, `info`, `debug`, `trace`; or with levels for single modules, such as `info,service=debug` |
| `LOG_FORMAT` | `json` | `json`, `pretty` |

Before you deploy, read about [trusted headers](AGENTS.md#trusted-headers),
[health and startup](.agents/skills/repo-architecture/SKILL.md#health),
[encrypted database connections](.agents/skills/proto-and-attach/SKILL.md#in-production), and
[migrations](.agents/skills/proto-and-attach/SKILL.md#migrations).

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
