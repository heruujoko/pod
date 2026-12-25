---
name: proto-and-attach
description: Covers contracts in proto/, code generation, the JSON format, and attaching PostgreSQL or Redis, with a recipe for a PostgreSQL repository. Use when editing a .proto file, when `proto gen` or `proto check` fails, or when adding a database, cache, query, or migration.
---

# Contracts and attached databases

## Generate code from contracts

- `proto/api/*.proto`: RPCs that this service serves.
- `proto/external/*.proto`: RPCs that this service calls.
- `proto/vendor/`: Google's annotation files. Leave them alone.

```bash
cargo run -p pod-cli -- proto gen     # write crates/service/src/generated/
cargo run -p pod-cli -- proto check   # fail if that code does not match the contracts
```

Both need `protoc` on the `PATH`, or its path in `PROTOC`. Commit the generated files together with the
contract, and never edit them by hand. If a contract is not supported, `gen` names the file, service,
and method, and writes nothing.

After generating, implement the contract with a recipe from
[repo-architecture](../repo-architecture/SKILL.md).

Rules for contracts: proto3 only, one package per file, files directly in `proto/api` or
`proto/external`, and message types only from those two directories. Streaming RPCs are rejected.

## Supported HTTP annotations

| `google.api.http` | Supported |
|---|---|
| Verbs | `get`, `post`, `put`, `patch`, `delete` |
| Path | literal segments, and `{field}` as a whole segment for a string, integer, or bool field |
| `body: "*"` | the JSON body is the whole request message |
| `body: "field"` | the JSON body is that field, which must be a single message |
| no `body` | all fields come from the path and the query |
| `additional_bindings` | more routes for the same RPC; generated clients use only the first binding |

A field that is in neither the path nor the body is a query parameter. It must be a single string,
number, or bool.

Rejected: `custom` verbs, `response_body`, `*` and `**`, templates such as `{name=items/*}`, a segment
that is only partly a parameter, nested fields such as `{item.id}`, the same field twice in a path, the
same verb and path twice, the paths `/healthz` and `/readyz` in `proto/api` (the service serves its
probes there), and repeated, map, message, enum, bytes, or oneof fields in the path or query.

An RPC in `proto/api` may leave out the annotation and is then served over gRPC only. In
`proto/external` the annotation is required.

## The JSON format

Field names are camelCase: `forward_upstream` becomes `forwardUpstream`. Missing fields get their
default value. The HTTP API differs from the official Protobuf JSON format:

- 64-bit integers are JSON numbers, not strings. JavaScript loses precision above 2^53, so use a
  `string` field for large IDs.
- Enums are integers, not names.
- `google.protobuf` types, such as `Timestamp` and `Empty`, are rejected by `proto gen`. Use, for
  example, an `int64` of milliseconds, and an empty message of your own.

`pod-cli smoke` is different: it uses the official format, so it prints 64-bit integers as strings and
enums as names.

## Attach PostgreSQL or Redis

```bash
cargo run -p pod-cli -- attach --list
cargo run -p pod-cli -- attach postgres
cargo run -p pod-cli -- attach redis
scripts/check.sh
```

`attach` adds the dependency, `crates/service/src/persistence/postgres.rs` or `redis.rs`, a required
`DATABASE_URL` or `REDIS_URL` setting, a health check, and a container in the local stack. It inserts at
the `pod:attach:` comments, so keep those. It needs the crates.io index to update `Cargo.lock`.
Attaching again changes nothing, and your edits stay.

How each database affects startup and readiness is described in
[repo-architecture](../repo-architecture/SKILL.md#health).

After `attach postgres`, the test `both_modes_serve_and_stop_on_signals` is ignored by default, because
it starts the real service, which needs a database. To run it, start the database and pass its URL:

```bash
.agi/verification/scripts/stack.sh up -d --wait postgres
DATABASE_URL=postgres://service:local-only@127.0.0.1:5432/service \
  cargo test --locked -p service -- --ignored
.agi/verification/scripts/stack.sh down -v
```

If port 5432 is taken, set `POSTGRES_PORT` for the first command and use that port in the URL.

### In production

- PostgreSQL: add `?sslmode=verify-full` to `DATABASE_URL`. Without it, the connection may silently be
  unencrypted, and the server's certificate is not checked. Add `sslrootcert=<file>` for a private CA.
- Redis: use a `rediss://` URL.
- Each instance opens at most 10 PostgreSQL connections (`MAX_CONNECTIONS` in `postgres.rs`). All
  instances together must stay below the limit of the server.

### Redis connections

Call `Redis::connection()` for each use and do not store the result. After a failed login, only the
readiness check can repair the connection, by replacing it. The service runs that check every 2
seconds, so commands work again within a few seconds after the login is fixed.

## Migrations

Migrations are the files `crates/service/migrations/<number>_<name>.sql`. They are compiled into the
binary and applied at startup, in numeric order.

- Old instances keep running while a new release starts, so each migration must work with the previous
  release too. For example, to drop a column, first release code that does not use it, and drop it in
  the next release.
- Never edit a migration that was applied anywhere, or the service refuses to start. Add a new one.
- All pending migrations together must finish within 60 seconds, or startup fails. This includes
  waiting for another instance that is applying them. Raise `MIGRATION_TIMEOUT` in
  `crates/service/src/persistence/postgres.rs` before adding a slow one.
- Each file runs in a transaction, so a failed one is rolled back. A file that starts with
  `-- no-transaction` is not, and may need a manual repair.

## Recipe: add a PostgreSQL repository

The example continues the recipe
[Add an incoming RPC](../repo-architecture/SKILL.md#recipe-add-an-incoming-rpc), before any outgoing
dependency is added: `Greet` counts visits and welcomes people who return.

1. Run `cargo run -p pod-cli -- attach postgres`.

2. Create `crates/service/migrations/0002_visits.sql`:

   ```sql
   CREATE TABLE visits (
       name TEXT PRIMARY KEY,
       count BIGINT NOT NULL
   );
   ```

3. Declare the port at the end of `crates/service/src/domain/greeting.rs`:

   ```rust
   /// Counts visits, implemented by `persistence::visits`.
   #[async_trait::async_trait]
   pub trait Visits: Send + Sync + 'static {
       /// Record a visit and return the number of visits so far, including this one.
       async fn record(&self, name: &Name) -> Result<i64>;
   }
   ```

4. Implement it. Add `pub mod visits;` to `crates/service/src/persistence/mod.rs` and create
   `crates/service/src/persistence/visits.rs`. Pass values with `bind`, never by building the SQL text.

   ```rust
   use super::postgres::Postgres;
   use crate::domain::greeting::{Name, Visits};
   use pod_core::{AppError, Result};

   pub struct PostgresVisits {
       postgres: Postgres,
   }

   impl PostgresVisits {
       pub fn new(postgres: Postgres) -> Self {
           Self { postgres }
       }
   }

   #[async_trait::async_trait]
   impl Visits for PostgresVisits {
       async fn record(&self, name: &Name) -> Result<i64> {
           sqlx::query_scalar(
               "INSERT INTO visits (name, count) VALUES ($1, 1)
                ON CONFLICT (name) DO UPDATE SET count = visits.count + 1
                RETURNING count",
           )
           .bind(name.as_str())
           .fetch_one(self.postgres.pool())
           .await
           .map_err(AppError::internal)
       }
   }

   #[cfg(test)]
   mod tests {
       use super::*;
       use crate::persistence::postgres::DatabaseUrl;

       #[tokio::test]
       #[ignore = "needs the database in DATABASE_URL"]
       async fn counts_visits_by_name() {
           let url = std::env::var("DATABASE_URL").unwrap();
           let postgres = Postgres::connect(&DatabaseUrl::parse(&url).unwrap())
               .await
               .unwrap();
           sqlx::query("DELETE FROM visits WHERE name = 'counts_visits_by_name'")
               .execute(postgres.pool())
               .await
               .unwrap();
           let visits = PostgresVisits::new(postgres);
           let name = Name::new("counts_visits_by_name").unwrap();
           assert_eq!(visits.record(&name).await.unwrap(), 1);
           assert_eq!(visits.record(&name).await.unwrap(), 2);
       }
   }
   ```

5. Use the port. Replace `crates/service/src/service/greeting.rs`:

   ```rust
   use crate::domain::greeting::{Name, Visits};
   use pod_core::Result;
   use std::sync::Arc;

   pub struct GreetingService {
       visits: Arc<dyn Visits>,
   }

   impl GreetingService {
       pub fn new(visits: Arc<dyn Visits>) -> Self {
           Self { visits }
       }

       pub async fn greet(&self, name: &Name) -> Result<String> {
           let greeting = match self.visits.record(name).await? {
               1 => "Hello",
               _ => "Welcome back",
           };
           Ok(format!("{greeting}, {}!", name.as_str()))
       }
   }

   #[cfg(test)]
   mod tests {
       use super::*;

       struct Count(i64);

       #[async_trait::async_trait]
       impl Visits for Count {
           async fn record(&self, _: &Name) -> Result<i64> {
               Ok(self.0)
           }
       }

       #[tokio::test]
       async fn welcomes_people_back() {
           let name = Name::new("Ada").unwrap();
           for (count, text) in [(1, "Hello, Ada!"), (2, "Welcome back, Ada!")] {
               let service = GreetingService::new(Arc::new(Count(count)));
               assert_eq!(service.greet(&name).await.unwrap(), text);
           }
       }
   }
   ```

   In the controller, call `self.service.greet(&name).await?`.

6. Connect it in `crates/service/src/lib.rs`:
   - import `domain::greeting::Visits` and `persistence::visits::PostgresVisits`
   - in `app`, below the line that connects to PostgreSQL, add
     `let visits = PostgresVisits::new(postgres.clone());`, and pass `Arc::new(visits)` to `app_with`
     after `Arc::new(upstream)`
   - in `app_with`, add the parameter `visits: Arc<dyn Visits>` after `upstream`, and pass it to
     `GreetingService::new(visits)`

7. Repair the tests, which now need a fake for the new port. Add this to
   `crates/service/tests/service/support.rs`, and import `service::domain::greeting::{Name, Visits}`
   there:

   ```rust
   /// Every visit is the first.
   pub struct FirstVisit;

   #[async_trait::async_trait]
   impl Visits for FirstVisit {
       async fn record(&self, _: &Name) -> Result<i64> {
           Ok(1)
       }
   }
   ```

   Pass `Arc::new(FirstVisit)` to every call of `app_with` below `crates/service/tests/`; the compiler
   lists them. `request_logs.rs` is a separate test program, so copy the fake into it.

8. Run `cargo fmt --all`, `scripts/check.sh`, the ignored tests with a database as shown
   [above](#attach-postgresql-or-redis), and `.agi/verification/scripts/verify-e2e.sh`.
