//! `attach`: add a database or cache adapter to the service at the `pod:attach:*` comments.

use crate::edits::{Edits, Side};
use anyhow::{ensure, Context, Result};
use std::{env, fs, path::Path, process::Command};

const MANIFEST: &str = "crates/service/Cargo.toml";
const CONFIG: &str = "crates/service/src/config.rs";
const LIB: &str = "crates/service/src/lib.rs";
const BINARY_TEST: &str = "crates/service/tests/binary.rs";
const COMPOSE: &str = ".agi/verification/docker-compose.yml";

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Adapter {
    Postgres,
    Redis,
}

/// What an adapter adds to the service.
struct Scaffold {
    /// The crate that must not be a dependency yet.
    dependency: &'static str,
    /// On which side of the anchors to insert. It differs between the adapters, so that the result
    /// does not depend on the order in which they are attached.
    side: Side,
    /// Paths and contents of new files.
    files: &'static [(&'static str, &'static str)],
    /// Paths, anchors without `pod:attach:`, and the lines to insert there.
    inserts: &'static [(&'static str, &'static str, &'static str)],
}

const POSTGRES: Scaffold = Scaffold {
    dependency: "sqlx",
    side: Side::Above,
    files: &[
        (
            "crates/service/src/persistence/postgres.rs",
            include_str!("../templates/postgres/postgres.rs"),
        ),
        (
            "crates/service/migrations/0001_init.sql",
            include_str!("../templates/postgres/0001_init.sql"),
        ),
        (
            "crates/service/build.rs",
            include_str!("../templates/postgres/build.rs"),
        ),
    ],
    inserts: &[
        (
            "crates/service/src/persistence/mod.rs",
            "modules",
            "pub mod postgres;\n",
        ),
        (
            CONFIG,
            "config-docs",
            "//! | `DATABASE_URL` | required; use `sslmode=verify-full` outside a private network |\n",
        ),
        (
            CONFIG,
            "config-imports",
            "use crate::persistence::postgres::DatabaseUrl;\n",
        ),
        (
            CONFIG,
            "config-fields",
            "    pub database_url: DatabaseUrl,\n",
        ),
        (
            CONFIG,
            "config-read",
            r#"        let database_url = reader.read(
            "DATABASE_URL",
            None,
            DatabaseUrl::EXPECTED,
            DatabaseUrl::parse,
        );
"#,
        ),
        (
            CONFIG,
            "config-values",
            "                database_url: database_url?,\n",
        ),
        (
            CONFIG,
            "config-test-env",
            r#"        ("DATABASE_URL", "postgres://user@127.0.0.1/service"),
"#,
        ),
        (
            LIB,
            "connect",
            "    let postgres = persistence::postgres::Postgres::connect(&config.database_url).await?;\n",
        ),
        (LIB, "checks", "        Arc::new(postgres),\n"),
        (
            BINARY_TEST,
            "binary-test-needs",
            r#"#[ignore = "needs the database in DATABASE_URL"]
"#,
        ),
        (
            BINARY_TEST,
            "binary-test-env",
            r#"                ("DATABASE_URL", &std::env::var("DATABASE_URL").unwrap()),
"#,
        ),
        (
            COMPOSE,
            "compose-depends-on",
            "      postgres:
        condition: service_healthy
",
        ),
        (
            COMPOSE,
            "compose-env",
            "      DATABASE_URL: postgres://service:local-only@postgres:5432/service
",
        ),
        (
            COMPOSE,
            "compose-services",
            r#"  postgres:
    image: postgres:16-alpine
    environment:
      POSTGRES_USER: service
      POSTGRES_PASSWORD: local-only
    ports:
      - "127.0.0.1:${POSTGRES_PORT:-5432}:5432"
    healthcheck:
      # Over TCP, on which the temporary server that initializes the database does not listen.
      test: ["CMD", "pg_isready", "--host", "127.0.0.1", "--username", "service"]
      interval: 1s
      timeout: 3s
      retries: 60

"#,
        ),
        (
            ".agi/verification/scripts/run-local.sh",
            "local-env",
            r#"export DATABASE_URL="postgres://service:local-only@127.0.0.1:${POSTGRES_PORT:-5432}/service"
"#,
        ),
        (
            ".agi/verification/scripts/verify-e2e.sh",
            "e2e-ports",
            r#"export POSTGRES_PORT="${POSTGRES_PORT:-5432}"
ports+=(POSTGRES_PORT)
"#,
        ),
        (
            MANIFEST,
            "deps",
            r#"# pod:attached:postgres
sqlx = { version = "0.8", default-features = false, features = [
    "chrono",
    "macros",
    "migrate",
    "postgres",
    "runtime-tokio",
    "tls-rustls-ring-native-roots",
    "uuid",
] }
"#,
        ),
    ],
};

const REDIS: Scaffold = Scaffold {
    dependency: "redis",
    side: Side::Below,
    files: &[(
        "crates/service/src/persistence/redis.rs",
        include_str!("../templates/redis/redis.rs"),
    )],
    inserts: &[
        (
            "crates/service/src/persistence/mod.rs",
            "modules",
            "pub mod redis;\n",
        ),
        (
            CONFIG,
            "config-docs",
            "//! | `REDIS_URL` | required; use `rediss://` outside a private network |\n",
        ),
        (
            CONFIG,
            "config-imports",
            "use crate::persistence::redis::RedisUrl;\n",
        ),
        (CONFIG, "config-fields", "    pub redis_url: RedisUrl,\n"),
        (
            CONFIG,
            "config-read",
            r#"        let redis_url = reader.read("REDIS_URL", None, RedisUrl::EXPECTED, RedisUrl::parse);
"#,
        ),
        (
            CONFIG,
            "config-values",
            "                redis_url: redis_url?,\n",
        ),
        (
            CONFIG,
            "config-test-env",
            r#"        ("REDIS_URL", "redis://127.0.0.1"),
"#,
        ),
        (
            LIB,
            "connect",
            "    let redis = persistence::redis::Redis::new(&config.redis_url)?;\n",
        ),
        (LIB, "checks", "        Arc::new(redis),\n"),
        (
            BINARY_TEST,
            "binary-test-env",
            r#"                // Nothing listens there. The service starts without Redis, but is not ready.
                ("REDIS_URL", "redis://127.0.0.1:1"),
"#,
        ),
        (
            COMPOSE,
            "compose-depends-on",
            "      redis:
        condition: service_healthy
",
        ),
        (
            COMPOSE,
            "compose-env",
            "      REDIS_URL: redis://redis:6379\n",
        ),
        (
            COMPOSE,
            "compose-services",
            r#"
  redis:
    image: redis:7-alpine
    ports:
      - "127.0.0.1:${REDIS_PORT:-6379}:6379"
    healthcheck:
      test: ["CMD", "redis-cli", "ping"]
      interval: 1s
      timeout: 3s
      retries: 60
"#,
        ),
        (
            ".agi/verification/scripts/run-local.sh",
            "local-env",
            r#"export REDIS_URL="redis://127.0.0.1:${REDIS_PORT:-6379}"
"#,
        ),
        (
            ".agi/verification/scripts/verify-e2e.sh",
            "e2e-ports",
            r#"export REDIS_PORT="${REDIS_PORT:-6379}"
ports+=(REDIS_PORT)
"#,
        ),
        (
            MANIFEST,
            "deps",
            r#"# pod:attached:redis
redis = { version = "1", default-features = false, features = [
    "connection-manager",
    "tokio-comp",
    "tokio-rustls-comp",
] }
"#,
        ),
    ],
};

impl Adapter {
    fn name(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Redis => "redis",
        }
    }

    fn scaffold(self) -> &'static Scaffold {
        match self {
            Self::Postgres => &POSTGRES,
            Self::Redis => &REDIS,
        }
    }

    /// Only this comment counts, so that the rest can be edited freely afterwards.
    fn is_attached(self, manifest: &str) -> bool {
        let marker = format!("# pod:attached:{}", self.name());
        manifest.lines().any(|line| line.trim() == marker)
    }
}

pub fn list(root: &Path) -> Result<()> {
    let manifest = read(root, MANIFEST)?;
    for adapter in [Adapter::Postgres, Adapter::Redis] {
        let state = if adapter.is_attached(&manifest) {
            "attached"
        } else {
            "not attached"
        };
        println!("{:<9} {state}", adapter.name());
    }
    Ok(())
}

pub fn attach(root: &Path, adapter: Adapter) -> Result<()> {
    let name = adapter.name();
    let scaffold = adapter.scaffold();
    let manifest = read(root, MANIFEST)?;
    let parsed: toml::Value = toml::from_str(&manifest).context("invalid service manifest")?;
    if adapter.is_attached(&manifest) {
        println!("{name} is already attached");
    } else {
        let dependency = scaffold.dependency;
        ensure!(
            !depends_on(&parsed, dependency),
            "{MANIFEST} already depends on {dependency}, but not through `attach {name}`; \
             remove that dependency first"
        );
        let mut edits = Edits::new(root);
        for (path, contents) in scaffold.files {
            edits.create(path, contents)?;
        }
        // The manifest comes last, because its marker means that everything else is in place.
        for (path, anchor, text) in scaffold.inserts {
            edits.insert(path, &format!("pod:attach:{anchor}"), scaffold.side, text)?;
        }
        let _: toml::Value =
            toml::from_str(edits.contents(MANIFEST)?).context("invalid edited service manifest")?;
        for path in edits.apply()? {
            println!("wrote {path}");
        }
    }
    // Separate, so that running the command again completes an update that failed.
    let lock = read(root, "Cargo.lock").unwrap_or_default();
    if !is_locked(&lock, scaffold.dependency) {
        update_lock(root).with_context(|| {
            format!(
                "{name} is attached, but Cargo.lock is not up to date; once the crates.io index is \
                 reachable, run `cargo run -p pod-cli -- attach {name}` again"
            )
        })?;
        println!("updated Cargo.lock");
    }
    println!("Run scripts/check.sh to verify the attached code.");
    Ok(())
}

fn read(root: &Path, path: &str) -> Result<String> {
    fs::read_to_string(root.join(path)).with_context(|| format!("cannot read {path}"))
}

/// Whether the manifest names the crate in any of TOML's usual spellings of a dependency.
fn depends_on(manifest: &toml::Value, dependency: &str) -> bool {
    fn dependencies(table: &toml::Value, dependency: &str) -> bool {
        ["dependencies", "dev-dependencies", "build-dependencies"]
            .iter()
            .filter_map(|name| table.get(*name).and_then(toml::Value::as_table))
            .any(|entries| {
                entries.iter().any(|(name, value)| {
                    name == dependency
                        || value.get("package").and_then(toml::Value::as_str) == Some(dependency)
                })
            })
    }
    dependencies(manifest, dependency)
        || manifest
            .get("target")
            .and_then(toml::Value::as_table)
            .is_some_and(|targets| {
                targets
                    .values()
                    .any(|target| dependencies(target, dependency))
            })
}

/// Whether Cargo.lock records the crate as a dependency of the service.
fn is_locked(lock: &str, dependency: &str) -> bool {
    lock.split("[[package]]")
        .filter(|package| package.contains("\nname = \"service\"\n"))
        .any(|package| {
            package.lines().any(|line| {
                let entry = line.trim().trim_matches(['"', ',']);
                entry.split(' ').next() == Some(dependency)
            })
        })
}

/// Add the new crates to Cargo.lock without updating any other.
fn update_lock(root: &Path) -> Result<()> {
    // Set by `cargo run`, and thus the toolchain of the workspace.
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .args(["update", "--workspace", "--quiet"])
        // Select versions that support the `rust-version` of the workspace.
        .env("CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS", "fallback")
        .current_dir(root)
        .status()
        .context("cannot run cargo")?;
    ensure!(status.success(), "`cargo update --workspace` failed");
    Ok(())
}
