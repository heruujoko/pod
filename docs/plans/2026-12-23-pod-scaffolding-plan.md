# `pod` Scaffolding — Implementation Plan

Date: 2026-12-23
Design: `docs/plans/2026-12-19-pod-greenfield-service-design.md` (approved; authoritative unless amended in section 2)
Branch: `feat/pod-scaffold`

## 1. Task contract

**Output:** a compiling, tested, containerized service template that implements design sections 2–6.
**Out of scope:** design section 7 non-goals, CI workflow files, pushing, publishing or deploying anything.

| # | Acceptance criterion | Verification |
|---|---|---|
| A1 | Workspace builds without warnings and all tests pass | `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked` |
| A2 | Codegen is deterministic and drift is detected | `pod-cli proto check` exits 0; editing a proto makes it exit non-zero |
| A3 | Unsupported proto patterns fail at generation, naming file/service/method | `pod-cli` tests |
| A4 | HTTP and gRPC return equivalent results, errors, and `x-request-id` | service contract tests |
| A5 | `RequestMeta` reaches the upstream over both HTTP and gRPC transports | loopback contract tests and `verify-e2e.sh` |
| A6 | `attach postgres`, `attach redis`, and both in either order are idempotent and compile | temp-workspace tests, including an `#[ignore]`d compile test run explicitly |
| A7 | `init billing-service` renames cleanly, and `attach` still works afterwards | temp-workspace test |
| A8 | Image builds, runs as non-root, and passes E2E | `docker build`, `verify-e2e.sh` |
| A9 | `run-local.sh` refuses non-loopback endpoints | script run with hostile env values |

**Done:** every row is verified by main (not just reported by a delegate), the diff is reviewed, and work is committed locally in atomic commits. Stop before push/PR.

## 2. Amendments to the design

Gaps found while planning. Each keeps the design's intent.

1. **Toolchain is pinned to Rust 1.90** (`rust-toolchain.toml`, workspace `rust-version = "1.89"`, Docker `rust:1.90-bookworm`). The locked `uuid` requires 1.89. A Homebrew `cargo` ignores `rust-toolchain.toml`; `rust-version` makes that fail with a clear message instead of an obscure compile error.
2. **Ingress synthesizes a `traceparent` when it is absent or invalid**, using the generated `trace_id`. The design forwards only a raw incoming value, so a trace started at this service would get a different `trace_id` on every hop.
3. **`pod-cli` must not depend on the `service` crate.** Otherwise broken or missing generated code prevents building the tool that regenerates it. `smoke` therefore calls gRPC dynamically from descriptors (`prost-reflect`) and works for any unary RPC.
4. **Serde attributes differ by type.** `#[serde(default)]` is invalid on enums, so it goes on messages only; oneofs and enums get derives and renaming.
5. **JSON is not full ProtoJSON in v1.** 64-bit integers are JSON numbers and enums are integers. `google.protobuf.*` well-known types have no serde support, so generation rejects them. Document this in the proto skill.
6. **Every HTTP failure uses the error envelope**, including malformed JSON, bad path/query values, unknown routes, and wrong methods. Axum's default plain-text rejections must not leak through.
7. **Upstream error mapping:** `InvalidArgument`, `NotFound`, `AlreadyExists`/`Conflict`, `RateLimited`, and `Timeout` keep their variant. Everything else, including upstream 401/403 (our credentials failed, not the caller's), becomes `UpstreamUnavailable`. Callers get a fixed message for each kind, without the upstream's message or details.
8. **Actor headers are trusted input.** `x-actor-*` and `x-tenant-id` are spoofable unless a gateway strips them. State this in `AGENTS.md` and in `meta.rs`. No `x-actor-id` means `actor` is `None`.
9. **`init` renames the binary, image, default `SERVICE_NAME`, and docs.** The crate stays `crates/service`, so paths, `-p service`, and attach anchors remain valid.
10. **Generated files are formatted by `prettyplease`** and excluded from `cargo fmt` with `#[rustfmt::skip]` on the module, so formatter versions cannot cause drift.
11. **Text written by an upstream is not logged.** Design 4.4 logs the raw cause, but an upstream's message, details, metadata, or body may contain credentials, which design 4.3 forbids in logs. Logs keep the HTTP status or gRPC code and the causes that arise in this service, such as a refused connection. The cost: the upstream's own words are only in its own logs.
12. **The manual stack runs through `stack.sh`**, not `docker compose` directly as in design 6.3. It gives each checkout its own project name, so `down -v` cannot delete another checkout's data, and it refuses a Docker daemon on another machine, as `verify-e2e.sh` does.
13. **`/healthz` and `/readyz` are reserved.** Generation rejects contracts in `proto/api/` that bind them.

## 3. Phases

Phases run sequentially on the shared checkout. Each is delegated, then verified, reviewed, and committed by main before the next starts. Tests are written first.

**Verification is shifted left** (2026-12-23). The container build and E2E run arrive with the first working service instead of last:
- `scripts/check.sh` is the single local gate (format, clippy, tests, `proto check`). Every implementer and main run the same script.
- `verify-e2e.sh` must pass at the end of Phases 2, 3, and 4, not only the last.
- Each phase gets an independent review before it is committed.

### Phase 1 — Workspace, `pod-core`, codegen
**Files:** `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.gitignore`, `proto/**`, `crates/pod-core/**`, `crates/pod-cli/**` (`proto gen|check`), `crates/service/{Cargo.toml,src/lib.rs,src/generated/**}`
**Action:**
- `pod-core`: `RequestMeta` with extraction and injection over `http::HeaderMap` and tonic `MetadataMap`; limits from design 4.2; `AppError` with HTTP and gRPC mappings and the error envelope; logging init; one Tower layer, parameterized by `TransportKind`, that serves both Axum and Tonic (extensions, root span, `x-request-id` echo, completion log with latency and status, reading `grpc-status` from headers or trailers); a `HealthCheck` trait for readiness.
- Protos: vendored `google/api`, `echo.proto`, `upstream.proto` (design 6.2). `EchoResponse` carries the metadata the upstream observed.
- `pod-cli proto gen|check`: design 3.2–3.4. Resolve the workspace root independently of the current directory. `check` also reports extra and missing files. `gen` writes nothing if any contract is invalid.
- Reject: streaming, `**`/`*`/nested path templates, path fields that are missing or non-scalar, `body` naming a non-message field, unbound non-scalar query fields, duplicate verb+path routes, `custom` verbs, `response_body`, well-known types.
**Verify:** A1, A2, A3.

### Phase 2 — Service vertical slice, container, E2E
**2a Service. Files:** `scripts/check.sh`, `crates/service/**` except `src/generated/**`
**Action:** config, transport, controllers, service, domain, externals, empty persistence stub, `--mode mock-upstream`. Dependency rules from design 2.2 are strict: `domain` has no transport imports and `service` reaches externals only through domain port traits. Both servers bind before either reports ready, share one cancellation token, and if either server fails the process exits non-zero. Draining has a deadline.
**Tests:** service logic with fakes; HTTP `oneshot`; loopback gRPC; parity; the A5 matrix (HTTP/gRPC ingress × HTTP/gRPC egress); envelope for each rejection in amendment 6; `/readyz` returning 503 on a failing check; graceful shutdown.
**Verify:** A1, A4, A5.

**2b Container and E2E. Files:** `crates/pod-cli/**` (`smoke`), `Dockerfile`, `.dockerignore`, `.agi/verification/**`
**Action:** design 6.1 and 6.3 plus amendment 3. `run-local.sh` checks the parsed host, so `http://127.0.0.1.evil.com`, `http://localhost@evil.com`, and a Postgres `?host=` override are all refused. `verify-e2e.sh` runs both external transports, uses its own Compose project name, tears down through a trap on any exit, and prints container logs on failure.
**Verify:** A8, A9.

### Phase 3 — `attach`, `init`
**Files:** `crates/pod-cli/**`, attach anchors in `crates/service/**`, `Cargo.toml`, and `.agi/verification/**`
**Action:** design 5.1 and 5.3 plus amendment 9. Compute every edit in memory and validate all anchors before writing, so a missing anchor changes nothing.
**Verify:** A6, A7, and `verify-e2e.sh` both on the plain template and in a temp copy with Postgres and Redis attached.

### Phase 4 — Agent docs and final verification
**Files:** `AGENTS.md`, `.agents/skills/*/SKILL.md`, `README.md`
**Action:** design 6.5. Docs describe only commands that exist.
**Verify:** every documented command executed once, then A1–A9 again on the final commit.

## 4. Risks

- **Disk:** about 13 GB is free. Use one shared `target/`, set `debug = "line-tables-only"` for dev, and share the target directory with the attach compile test. Do not prune Docker data; it belongs to other projects.
- **Codegen is the hardest part.** Phase 1 must compile the generated code inside `service`, not only compare text.
- **Ports:** 8080, 50051, 5432, and 6379 may be used by other projects. Scripts detect a conflict and stop; they never kill the owner.
