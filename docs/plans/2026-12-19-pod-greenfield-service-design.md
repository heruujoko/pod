# `pod` — Greenfield Rust Backend Service Template Design

Date: 2026-12-19
Status: Approved

## 1. Purpose & Design Goals

`pod` is a standalone, clone-per-service Rust backend template designed as a reusable greenfield foundation for microservices.

Core criteria:
- **Minimal Rust web + RPC stack**: `axum` (HTTP/REST) + `tonic` (gRPC) on `tokio` and `tower`, giving Echo/Express-level ergonomics with Rust type safety.
- **Strict layered architecture**: clear separation across `transport`, `controllers`, `service`, `domain`, `externals`, and optional `persistence`. Core logic lives in `controllers` and `service`.
- **Proto-first incoming & outgoing contracts**: `.proto` files annotated with `google.api.http` are the single source of truth. An internal CLI (`pod-cli`) generates readable, checked-in Rust code for both HTTP and gRPC servers (incoming) and dual HTTP + gRPC clients (outgoing).
- **Unified metadata & standardized logging**: a single `RequestMeta` object (`request_id`, `traceparent`/`trace_id`, `caller_service`, optional `actor`, extensible `baggage`) flows from ingress through `controllers`, `service`, structured JSON logs, and outgoing `externals` calls automatically.
- **On-demand persistence attachment**: services start dependency-free; `pod-cli attach postgres` / `pod-cli attach redis` scaffolds adapters, Cargo dependencies, wiring, and local Docker Compose entries when needed.
- **Container-first deployment**: multi-stage `Dockerfile` out of the box.
- **AI-agent friendly & hyperlocal verifiable**: ships with `AGENTS.md`, default local `.agents/skills/`, and `.agi/verification/` (ephemeral Docker Compose + fail-closed localhost scripts) so every service can be verified end-to-end without touching STG/PROD.

---

## 2. Workspace Layout & Layer Architecture

### 2.1 Cargo Workspace Structure

```text
pod/
├── Cargo.toml                     # Workspace root (shared dependency versions)
├── Dockerfile                     # Multi-stage production container (cargo-chef + distroless/slim)
├── .dockerignore
├── AGENTS.md                      # Default AI agent guide (architecture, commands, rules)
├── docs/
│   └── plans/                     # Design docs & implementation plans
├── .agents/
│   └── skills/
│       ├── repo-architecture/     # Structure, layer boundaries, "where does X go?"
│       │   └── SKILL.md
│       ├── proto-and-attach/      # Proto conventions, pod-cli gen/check, persistence attach
│       │   └── SKILL.md
│       └── local-e2e-verification/# Fail-closed hyperlocal verification workflow
│           └── SKILL.md
├── .agi/
│   └── verification/
│       ├── docker-compose.yml     # Local-only (127.0.0.1) stack (mock upstream + attached DB/cache)
│       └── scripts/
│           ├── run-local.sh       # Fail-closed local runner locked to 127.0.0.1
│           └── verify-e2e.sh      # Automated HTTP + gRPC + request-id propagation E2E check
├── proto/
│   ├── vendor/
│   │   └── google/api/            # Vendored annotations.proto & http.proto (100% offline)
│   │       ├── annotations.proto
│   │       └── http.proto
│   ├── api/                       # Incoming service contracts (reference: echo.proto)
│   │   └── echo.proto
│   └── external/                  # Outgoing service contracts (reference: upstream.proto)
│       └── upstream.proto
└── crates/
    ├── pod-core/                  # Shared runtime primitives (RequestMeta, AppError, logging, layers)
    ├── pod-cli/                   # Internal CLI: `proto gen|check`, `attach`, `init`, `smoke`
    └── service/                   # Deployable service binary
        ├── Cargo.toml
        └── src/
            ├── main.rs            # Entrypoint, config, DI wiring, dual server + graceful shutdown
            ├── lib.rs             # Library root (exposes app builder for integration tests)
            ├── config.rs          # Typed environment config with validation
            ├── generated/         # Checked-in output of `pod-cli proto gen` (DO NOT HAND-EDIT)
            │   ├── mod.rs
            │   ├── api/
            │   └── external/
            ├── transport/         # Axum HTTP + Tonic gRPC server assembly, health/ready, middleware
            ├── controllers/       # Implements generated Controller traits; validation & DTO mapping
            ├── service/           # Core business logic & use-case orchestration
            ├── domain/            # Pure domain entities, value objects, invariants, port traits
            ├── externals/         # Thin outgoing adapters wrapping generated dual gRPC/HTTP clients
            └── persistence/       # Empty stub by default; populated via `pod-cli attach`
```

### 2.2 Request Flow & Dependency Rules

```text
HTTP (Axum :8080) ──┐
                    ├─▶ transport (RequestMeta + tracing span)
gRPC (Tonic :50051)─┘        │
                             ▼
                     generated/api (HTTP router / gRPC adapter)
                             │
                             ▼
                        controllers (validate, proto ↔ domain)
                             │
                             ▼
                          service (core business rules & orchestration)
                           ╱   ╲
                          ▼     ▼
                     domain    externals / persistence
                   (pure core) (implement domain/client traits)
```

Strict dependency rules:
1. `transport` depends on `generated`, `controllers`, and `pod-core`.
2. `controllers` depend on `generated` (proto DTOs + controller traits), `service`, `domain`, and `pod-core`.
3. `service` depends on `domain` and `pod-core` — it calls `externals` and `persistence` only through traits, keeping unit tests fast and isolated with in-memory fakes.
4. `domain` has zero dependencies on `axum`, `tonic`, `reqwest`, `sqlx`, or `redis`.
5. `externals` and `persistence` implement traits consumed by `service` and depend on `generated/external` or client libraries + `pod-core`.

### 2.3 Dual-Port Runtime Model

- **HTTP server (`axum`)** listens on `HTTP_ADDR` (default `0.0.0.0:8080`), serving generated REST routes plus `/healthz` (liveness) and `/readyz` (readiness, checking attached persistence health hooks).
- **gRPC server (`tonic`)** listens on `GRPC_ADDR` (default `0.0.0.0:50051`), serving generated gRPC services plus `tonic-health` (`grpc.health.v1.Health`) and `tonic-reflection` (for local `grpcurl`/tooling inspection).
- Both servers run concurrently inside a single Tokio runtime and share one cancellation token triggered by `SIGINT`/`SIGTERM` for graceful draining.

---

## 3. Proto Contract & `pod-cli` Codegen Pipeline

### 3.1 Single Source of Truth

Every incoming API lives in `proto/api/<name>.proto` and every outgoing service dependency lives in `proto/external/<name>.proto`. Both use standard `google.api.http` annotations via the vendored `proto/vendor/google/api/{annotations,http}.proto` files so code generation requires **only `protoc`** (zero network/BSR dependency).

Example contract (`proto/api/echo.proto`):
```protobuf
syntax = "proto3";
package pod.api.echo.v1;

import "google/api/annotations.proto";

service EchoService {
  rpc Echo(EchoRequest) returns (EchoResponse) {
    option (google.api.http) = {
      post: "/v1/echo"
      body: "*"
      additional_bindings {
        get: "/v1/echo/{message}"
      }
    };
  }
}
```

### 3.2 How `pod-cli proto gen` Works

Instead of hiding generated files inside Cargo's `OUT_DIR` via `build.rs`, `pod-cli` writes **clean, formatted, checked-in Rust files** into `crates/service/src/generated/`. This makes AI-agent navigation, code search, code review, and IDE jump-to-definition direct and transparent.

Pipeline:
1. **Compile descriptors**: runs `protoc --include_imports --descriptor_set_out=<tmp>` over `proto/api/*.proto` and `proto/external/*.proto` (including `proto/vendor`).
2. **Generate Protobuf types & Tonic stubs**: uses `prost-build` / `tonic-build` with `#[derive(serde::Serialize, serde::Deserialize)]` and `#[serde(default, rename_all = "camelCase")]` so messages serialize cleanly over both Protobuf (gRPC) and JSON (HTTP).
3. **Inspect `FileDescriptorSet` + `google.api.http` extension (field `72295728`)**:
   - **Incoming (`proto/api/*.proto`)** generates:
     - `<Service>Controller` trait:
       ```rust
       #[async_trait::async_trait]
       pub trait EchoServiceController: Send + Sync + 'static {
           async fn echo(&self, meta: RequestMeta, req: EchoRequest) -> Result<EchoResponse, AppError>;
       }
       ```
     - `<Service>GrpcServer<C>`: Tonic bridge that extracts `RequestMeta` from `tonic::Request`, invokes `controller.<method>(meta, req)`, and maps `AppError` → `tonic::Status` while echoing `x-request-id`.
     - `<Service>HttpRouter`: `pub fn router<C: EchoServiceController>(controller: Arc<C>) -> axum::Router` generating Axum routes from every `google.api.http` binding.
   - **Outgoing (`proto/external/*.proto`)** generates:
     - `<Service>Client` trait:
       ```rust
       #[async_trait::async_trait]
       pub trait UpstreamServiceClient: Send + Sync + 'static {
           async fn ping(&self, meta: &RequestMeta, req: PingRequest) -> Result<PingResponse, AppError>;
       }
       ```
     - `<Service>GrpcClient`: Tonic client adapter that injects `RequestMeta` headers, applies request timeouts, and maps `tonic::Status` → `AppError`.
     - `<Service>HttpClient`: `reqwest` client adapter using `google.api.http` templates, injecting the exact same `RequestMeta` headers, and mapping HTTP/network errors → `AppError`.
     - `<Service>TransportClient`: config-driven wrapper selecting `Grpc` or `Http` transport behind the single `<Service>Client` trait.
4. **Emit deterministic files** with a `// @generated by pod-cli. DO NOT EDIT.` header and update `crates/service/src/generated/mod.rs`.

### 3.3 Supported `google.api.http` Subset (v1)

- Verbs: `get`, `post`, `put`, `patch`, `delete`.
- Path templates: `{field}` binding top-level scalar fields (`string`, integers, `bool`).
- Query parameters: unbound scalar fields on `GET`/`DELETE` (or when `body` is omitted) extracted via Axum `Query` (and encoded via query params in generated HTTP clients).
- Body mapping: `body: "*"` binds full JSON body to the request message; `body: "<field>"` binds JSON body to that nested message field; omitted `body` uses path/query only.
- `additional_bindings`: emits an Axum route per binding pointing to the same controller method; outgoing HTTP clients use the primary binding.
- Unsupported patterns (e.g., streaming RPCs or wildcard `**` path captures in v1) fail loudly at `pod-cli proto gen` time with an actionable diagnostic rather than silently generating broken code.

### 3.4 Freshness & Drift Protection

- `pod-cli proto check` runs codegen into a temporary directory and diffs against `crates/service/src/generated/`, exiting non-zero if any `.proto` edit was not regenerated. Wired into unit/CI checks and local verification.

---

## 4. Unified Metadata (`RequestMeta`), Logging & Error Handling

### 4.1 `RequestMeta` Schema (`crates/pod-core/src/meta.rs`)

```rust
#[derive(Clone, Debug)]
pub struct RequestMeta {
    pub request_id: String,                    // Generated UUIDv7 if missing; always echoed back
    pub trace_id: String,                      // Extracted from `traceparent` or generated
    pub traceparent: Option<String>,           // Raw W3C traceparent for downstream propagation
    pub caller_service: Option<String>,        // Incoming `x-caller-service`
    pub actor: Option<Actor>,                  // Optional authenticated/gateway identity
    pub baggage: BTreeMap<String, String>,     // Extensible service-specific metadata
    pub transport: TransportKind,              // Http | Grpc (observability only, not forwarded)
}

#[derive(Clone, Debug)]
pub struct Actor {
    pub user_id: String,
    pub tenant_id: Option<String>,
    pub roles: Vec<String>,
}
```

### 4.2 Wire Propagation Contract (HTTP & gRPC)

Both HTTP headers and gRPC metadata use identical lowercase ASCII keys:

| Header / Metadata Key | Direction | Behavior |
|---|---|---|
| `x-request-id` | In / Out / Response | Preserved if valid ASCII (≤128 chars); generated as UUIDv7 if absent; always echoed in response headers/metadata and forwarded on outgoing calls. |
| `traceparent` | In / Out | Parsed for `trace_id` when valid W3C format (`00-<32hex>-<16hex>-<2hex>`); forwarded on outgoing calls. |
| `x-caller-service` | In / Out | Read into `meta.caller_service` on ingress; overwritten with *this* service's `SERVICE_NAME` on outgoing external calls. |
| `x-actor-id` | In / Out | Populates `meta.actor.user_id` (trusted internal/gateway boundary or auth middleware). |
| `x-tenant-id` | In / Out | Populates `meta.actor.tenant_id`. |
| `x-actor-roles` | In / Out | Comma-separated roles into `meta.actor.roles`. |
| `x-baggage-<key>` | In / Out | Populates/forwards `meta.baggage` (sanitized keys, max 16 entries, max 256 bytes/value). |

`pod-core` provides both:
- **Ingress middleware** (Tower layer for Axum + Tonic interceptor/layer) that extracts `RequestMeta`, attaches it to request extensions, opens a `tracing` span, and echoes `x-request-id` on every response (including errors).
- **Egress injection helpers** called automatically by every generated `GrpcClient` and `HttpClient`, so developers cannot forget to propagate `x-request-id` or `traceparent` across services.

### 4.3 Standardized Structured Logging (`crates/pod-core/src/logging.rs`)

- Built on `tracing` + `tracing-subscriber` (`env-filter` + JSON formatter).
- Configurable via `LOG_LEVEL` (default `info`) and `LOG_FORMAT` (`json` default for containers, `pretty` optional for local dev).
- Every incoming HTTP or gRPC request creates a root span carrying: `service`, `transport`, `request_id`, `trace_id`, `caller_service`, `actor_id`, `operation`, and latency/status on completion.
- All downstream logs in `controllers`, `service`, `externals`, and `persistence` automatically inherit these span fields.
- **Secret safety**: auth headers (`authorization`, `cookie`, `x-api-key`) and credentials are never included in `RequestMeta` or logged.

### 4.4 Unified Error Handling (`crates/pod-core/src/error.rs`)

`AppError` is the single error type returned by `domain`, `service`, `externals`, `persistence`, and `controllers`:

| `AppError` Variant | HTTP Status | gRPC `tonic::Code` | Client-Visible Message |
|---|---|---|---|
| `InvalidArgument` | `400 Bad Request` | `InvalidArgument` | Safe validation message + optional field details |
| `Unauthenticated` | `401 Unauthorized` | `Unauthenticated` | Safe auth message |
| `PermissionDenied` | `403 Forbidden` | `PermissionDenied` | Safe permission message |
| `NotFound` | `404 Not Found` | `NotFound` | Safe not-found message |
| `AlreadyExists` / `Conflict` | `409 Conflict` | `AlreadyExists` / `Aborted` | Safe conflict message |
| `RateLimited` | `429 Too Many Requests` | `ResourceExhausted` | Safe rate-limit message |
| `UpstreamUnavailable` | `502 Bad Gateway` | `Unavailable` | Generic upstream error (raw cause logged only) |
| `Timeout` | `504 Gateway Timeout` | `DeadlineExceeded` | Generic timeout message |
| `Internal` | `500 Internal Server Error` | `Internal` | `"internal server error"` (raw cause logged only) |

HTTP error envelope:
```json
{
  "error": {
    "code": "INVALID_ARGUMENT",
    "message": "message must not be empty",
    "request_id": "0194...",
    "details": []
  }
}
```
Internal causes (`#[source]`) are recorded in structured logs under the active request span and never exposed to external callers.

---

## 5. Optional Persistence (`pod-cli attach`) & Outgoing `externals`

### 5.1 CLI-Scaffolded Persistence Attachment

A fresh `pod` service compiles and runs with **zero persistence dependencies**. When a service needs PostgreSQL or Redis, the developer (or AI agent) runs:

```bash
cargo run -p pod-cli -- attach postgres
cargo run -p pod-cli -- attach redis
cargo run -p pod-cli -- attach --list   # inspect attached adapters
```

Design principles for `pod-cli attach`:
- **Idempotent**: re-running an already-attached adapter succeeds cleanly without duplicating lines or clobbering user edits.
- **Explicit marker anchors**: template files contain well-defined comment markers (e.g. `// pod:attach:deps`, `// pod:attach:config`, `// pod:attach:state`, `# pod:attach:compose-services`, `# pod:attach:local-env`) so `pod-cli` inserts code deterministically and predictably.
- **What `attach postgres` scaffolds**:
  1. Adds `sqlx` (`runtime-tokio`, `postgres`, `migrate`, `uuid`, `chrono`) to `crates/service/Cargo.toml`.
  2. Creates `crates/service/src/persistence/postgres.rs` (typed pool setup, `ping()` readiness check, migration runner hook) and `migrations/0001_init.sql`.
  3. Wires `DATABASE_URL` into `config.rs`, `AppState`, and `/readyz`.
  4. Adds a `postgres:16-alpine` service bound to `127.0.0.1:5432` in `.agi/verification/docker-compose.yml` and adds `DATABASE_URL=postgres://...127.0.0.1:5432/...` + fail-closed localhost assertion to `.agi/verification/scripts/run-local.sh`.
- **What `attach redis` scaffolds**:
  1. Adds `redis` (`tokio-comp`, `connection-manager`) to `crates/service/Cargo.toml`.
  2. Creates `crates/service/src/persistence/redis.rs` (connection manager wrapper, `ping()` readiness check, traced helpers).
  3. Wires `REDIS_URL` into `config.rs`, `AppState`, and `/readyz`.
  4. Adds a `redis:7-alpine` service bound to `127.0.0.1:6379` in `.agi/verification/docker-compose.yml` and adds `REDIS_URL=redis://127.0.0.1:6379` + fail-closed localhost assertion to `.agi/verification/scripts/run-local.sh`.

### 5.2 Outgoing `externals/` Pattern

- Each external dependency is defined in `proto/external/<name>.proto` and generated into `crates/service/src/generated/external/<name>.rs`.
- `crates/service/src/externals/<name>.rs` wraps the generated `<Service>TransportClient` behind a domain-facing trait (or re-exports the generated trait), configured via env vars:
  - `EXTERNAL_<NAME>_TRANSPORT=grpc|http`
  - `EXTERNAL_<NAME>_ENDPOINT=http://127.0.0.1:...`
  - `EXTERNAL_<NAME>_TIMEOUT_MS=3000`
- Every call takes `&RequestMeta`, ensuring `x-request-id`, `traceparent`, `x-caller-service`, `actor`, and `baggage` automatically cross service boundaries over either HTTP or gRPC.

### 5.3 Service Renaming (`pod-cli init`)

After cloning `pod` for a new microservice, running:
```bash
cargo run -p pod-cli -- init billing-service
```
updates the default `SERVICE_NAME`, binary/image metadata, and placeholder docs cleanly.

---

## 6. Containerization, Hyperlocal Verification & AI-Agent Ergonomics

### 6.1 Default Container Deployment (`Dockerfile`)

Multi-stage production `Dockerfile`:
1. **`chef` / `planner` stage** (`rust:1-bookworm` + `cargo-chef`): computes dependency recipe (`recipe.json`) so Docker caches compiled crates across source edits.
2. **`builder` stage**: compiles dependencies, then builds `crates/service` in `--release` mode.
3. **`runtime` stage** (`debian:bookworm-slim` with `ca-certificates` or `gcr.io/distroless/cc-debian12`): copies only the compiled binary, runs as a non-root user (`appuser`), exposes `8080` (HTTP) and `50051` (gRPC), and starts with JSON structured logs to `stdout`.

### 6.2 Reference Starter Loop (Proves Everything End-to-End)

Out of the box, `pod` ships a minimal working vertical slice:
- `proto/api/echo.proto` (`EchoService::Echo` on `POST /v1/echo` and `GET /v1/echo/{message}`)
- `proto/external/upstream.proto` (`UpstreamService::Inspect` on `POST /v1/upstream/inspect`)
- When `Echo` is called with `forward_upstream = true`, `EchoService` calls `UpstreamService` through `externals/` (over either HTTP or gRPC depending on config) and returns the echoed `request_id`, `trace_id`, and `caller_service` observed by the upstream!
- A built-in `--mode mock-upstream` flag on the service binary (or lightweight compose service using the same binary) serves `UpstreamService` over both HTTP and gRPC locally — proving **true cross-service `x-request-id` and `RequestMeta` propagation** in Docker Compose with zero STG dependencies.

### 6.3 Hyperlocal Verification (`.agi/verification/`)

Modeled directly on the fail-closed `.agi/verification/` pattern:
- **`.agi/verification/docker-compose.yml`**:
  - Runs the local `mock-upstream` container (HTTP + gRPC, bound to `127.0.0.1`) and any attached persistence containers (`postgres`, `redis`, all bound strictly to `127.0.0.1`).
  - Supports running the main service either in Docker Compose (full containerized verification) or natively on host via `run-local.sh`.
- **`.agi/verification/scripts/run-local.sh`**:
  - Unconditionally overrides all external endpoints and attached persistence URLs to `127.0.0.1`.
  - Contains explicit **fail-closed guards** that abort immediately if any `DATABASE_URL`, `REDIS_URL`, or `EXTERNAL_*_ENDPOINT` does not point to `127.0.0.1` or `localhost`.
- **`.agi/verification/scripts/verify-e2e.sh`**:
  1. Checks Docker availability and local port availability.
  2. Boots `.agi/verification/docker-compose.yml` (`up -d`).
  3. Verifies `/healthz` and `/readyz` return `200`.
  4. Exercises incoming HTTP (`POST /v1/echo` and `GET /v1/echo/{message}`) and incoming gRPC (via `pod-cli smoke`, so verification does not even require `grpcurl` installed!) with a custom `x-request-id` and `x-baggage-env=local`.
  5. Confirms `x-request-id` is echoed in responses, propagated to `mock-upstream` over **both** `http` and `grpc` external transports, and present in structured JSON logs.
  6. Tears down cleanly (`docker compose -f .agi/verification/docker-compose.yml down -v`).

### 6.4 Testing Pyramid

| Layer | Mechanism | What It Verifies |
|---|---|---|
| **Unit tests** | `cargo test` in `pod-core` and `service` | `RequestMeta` parsing/sanitization, `AppError` status mapping, `domain` invariants, `service` logic with in-memory fakes. |
| **Transport contract tests** | In-process Axum (`tower::ServiceExt::oneshot`) + loopback Tonic gRPC | HTTP & gRPC produce identical controller outputs, `x-request-id` generation/echo, error envelope format, health endpoints. |
| **CLI & codegen tests** | `cargo test -p pod-cli` + `pod-cli proto check` | `google.api.http` codegen output, drift detection, `attach postgres` / `attach redis` idempotency and compilation in temp workspace. |
| **Hyperlocal E2E** | `.agi/verification/scripts/verify-e2e.sh` | Real containers, real network hops (HTTP & gRPC), cross-service metadata propagation, container build/run health. |

### 6.5 AI-Agent Ergonomics (`AGENTS.md` + Default Local Skills)

- **`AGENTS.md`** (repo root):
  - Concise architecture map & layer dependency rules.
  - Exact commands (`pod-cli proto gen`, `pod-cli proto check`, `pod-cli attach`, `cargo test`, `verify-e2e.sh`, `docker build`).
  - "Where to put new code" table (incoming RPC, business rule, domain model, outgoing call, persistence query).
  - Hard guardrails: never hand-edit `crates/service/src/generated/`, never run verification against non-localhost endpoints, never log secrets.
- **Default local skills (`.agents/skills/`)**:
  1. `repo-architecture/SKILL.md` — maps crate/module boundaries, request lifecycle, and step-by-step recipe for adding a new endpoint or external integration.
  2. `proto-and-attach/SKILL.md` — documents supported `google.api.http` annotations, `pod-cli proto gen|check`, and attaching `postgres`/`redis` safely.
  3. `local-e2e-verification/SKILL.md` — step-by-step fail-closed hyperlocal verification runbook (mirroring the `hkdev/backend` workflow: host checks, compose up, HTTP/gRPC/metadata verification, clean teardown).

---

## 7. Non-Goals (YAGNI for v1)

- No full OpenAPI/Swagger generator yet (can be added as a `pod-cli openapi` subcommand later from the same `FileDescriptorSet`).
- No gRPC client/server streaming HTTP transcoding in v1 (unary RPCs first; streaming fails explicitly in `pod-cli proto gen`).
- No built-in auth provider (Firebase/OIDC/JWT) — `RequestMeta.actor` provides the clean hook so each service plugs in its own auth middleware.
- No distributed OpenTelemetry collector bundled in default Compose — W3C `traceparent` is propagated and logged out of the box, making an OTLP exporter a drop-in addition later.
