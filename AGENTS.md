# Guide for agents

A Rust service with HTTP (axum) and gRPC (tonic) APIs that are generated from Protobuf contracts.
[README.md](README.md) explains the setup.

## Hard rules

- Never edit `crates/service/src/generated/` by hand. Change `proto/` and run `proto gen`.
- Verify only against localhost, through `.agi/verification/scripts/run-local.sh` and
  `.agi/verification/scripts/verify-e2e.sh`. Never point them at a shared environment.
- Never log secrets or put them in errors. That includes tokens, passwords, and the values of
  `DATABASE_URL`, `REDIS_URL`, `EXTERNAL_*_ENDPOINT`, and `OTEL_EXPORTER_OTLP_*`. The same applies to
  metrics and traces.
- Run `scripts/check.sh` before you finish, and fix what it reports. Do not weaken a check.
- Never stop containers or programs that you did not start, even if they use a port you need. Choose
  [other ports](.agents/skills/local-e2e-verification/SKILL.md#ports).

## Commands

Run them from the repository root.

| Command | Purpose |
|---|---|
| `scripts/check.sh` | format, lints, tests, and freshness of the generated code |
| `cargo test --locked -p service` | only the tests of the service |
| `cargo run -p pod-cli -- proto gen` | regenerate the code after changing `proto/` |
| `cargo run -p pod-cli -- proto check` | fail if the generated code is stale |
| `cargo run -p pod-cli -- attach postgres` | add PostgreSQL; `attach redis` adds Redis, `attach --list` shows both |
| `cargo run -p pod-cli -- remove-example` | remove the Echo example of the template <!-- pod:example:line --> |
| `.agi/verification/scripts/stack.sh up -d --build --wait` | start the local stack; `stack.sh down -v` removes it |
| `.agi/verification/scripts/run-local.sh` | run the service against the local stack |
| `.agi/verification/scripts/test-databases.sh` | test attached databases in isolated containers |
| `.agi/verification/scripts/verify-e2e.sh` | build the image and test it in containers |

GitHub Actions runs three workflows on pull requests and on pushes to `master`. Test runs
`scripts/check.sh`, the ignored compile tests of `pod-cli`, `test-databases.sh`, and `verify-e2e.sh`.
In the template repository, it also runs `verify-e2e.sh` without the example. <!-- pod:example:line -->
Build compiles the workspace in release mode and builds the container image, without publishing it.
Dependencies [checks the crates](#dependencies), also once a week.
Release runs Test on version tags such as `v1.2.3`, and then [publishes the image](README.md#release).
In the template repository, it does nothing.

If cargo reports that a package `requires rustc 1.89` or newer, a Homebrew cargo is first on the `PATH`.
Run `export PATH="$HOME/.cargo/bin:$PATH"`.

## Dependencies

Dependabot proposes updates every week. `cargo deny check` reports crates with known vulnerabilities,
licences that `deny.toml` does not allow, wildcard versions, and sources other than crates.io. It is not
part of `scripts/check.sh`, because it needs the network and a tool of its own:

```bash
rustup run --install 1.95 cargo install --locked cargo-deny@0.22.3 # Needs a newer Rust than the service.
cargo deny --locked check
```

If a crate has a vulnerability, update it with `cargo update -p <crate>`. Only if there is no fix, and the
vulnerability does not affect the service, add it to `ignore` in `deny.toml`, with the reason and a date for
checking again. From that date on, the check fails again:

```toml
ignore = [
    { id = "RUSTSEC-0000-0000", reason = "why it does not affect the service", expiry = "2027-03-01" },
]
```

## Map

| Path | Contents |
|---|---|
| `proto/api/`, `proto/external/` | contracts that this service serves, and that it calls |
| `crates/service/` | the service |
| `crates/pod-core/` | shared runtime: request metadata, errors, logging, telemetry, client and server helpers |
| `crates/pod-cli/` | the tools: code generation, `attach`, `init`, `smoke` |
| `.agi/verification/` | the local stack and its scripts |
| `docs/plans/` | history of the design; where it differs from the code, the code is right |

A request passes through these modules of `crates/service/src/`:

```text
transport -> generated/api -> controllers -> service -> domain (types and port traits)
                                                           ^
                                          externals, persistence (implement the ports)
```

- `domain` uses only `pod-core` and general-purpose crates. It must not use the other modules, axum,
  tonic, reqwest, sqlx, or redis.
- `service` uses `domain` and `pod-core`. It reaches other systems only through the port traits.
- `controllers` translate between generated types and domain types. They contain no business rules.
- `externals` and `persistence` implement the port traits. Only `lib.rs` connects them to `service`.

`crates/service/tests/dependency_rules.rs` checks the first two rules.

## Where new code goes

Paths are below `crates/service/`, except for `proto/`.

| What | Where |
|---|---|
| Incoming RPC | contract in `proto/api/`, implementation in `src/controllers/`, wiring in `src/lib.rs` |
| Business rule | `src/service/` |
| Domain type or its validation | `src/domain/` |
| Outgoing call | contract in `proto/external/`, port trait in `src/domain/`, adapter in `src/externals/` |
| Persistence query | port trait in `src/domain/`, implementation in `src/persistence/` |
| Migration | next number in `migrations/`, after `attach postgres` |
| Setting | `src/config.rs` |

## Skills

Read the matching one before you start; they contain complete recipes.

- [repo-architecture](.agents/skills/repo-architecture/SKILL.md): layers, health, adding an incoming
  RPC or an outgoing dependency.
- [proto-and-attach](.agents/skills/proto-and-attach/SKILL.md): supported annotations, the JSON format,
  attaching databases, migrations, adding a repository.
- [local-e2e-verification](.agents/skills/local-e2e-verification/SKILL.md): running, calling, and
  debugging the service locally.

## Caller identity

The service authenticates nobody and ignores `x-actor-id`, `x-actor-roles`, and `x-tenant-id`
headers and gRPC metadata. `RequestMeta::actor` is `None` until your own code sets it. To add an
identity, authenticate in middleware that runs inside `RequestLayer` and set the actor on the
`RequestMeta` in the request extensions. Generated clients then forward it to upstreams as those
headers; other services made from this template ignore them too. `x-caller-service` is not proof
of identity.

## Upstream errors

For a failed upstream call, the `request error` log line has the request ID, the called method in the
field `upstream`, the upstream status if there is one, and any local causes, such as a refused
connection. The caller gets a generic message.
Upstream messages, bodies, details, and metadata may contain secrets: never add that text to errors or
logs. To find the upstream's reason, search its own logs for the request ID.
