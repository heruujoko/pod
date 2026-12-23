use anyhow::Result;
use clap::{Parser, Subcommand};
use pod_cli::{local_env, proto, smoke, workspace_root};

/// Maintenance commands for a pod service.
#[derive(Parser)]
#[command(name = "pod-cli")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Generate service code from the contracts in `proto/`.
    #[command(subcommand)]
    Proto(ProtoCommand),
    /// Call one unary RPC described in `proto/` and print the response as JSON.
    Smoke(smoke::Args),
    /// Fail if a DATABASE_URL, REDIS_URL, or EXTERNAL_*_ENDPOINT variable points to another machine.
    CheckLocalEnv,
}

#[derive(Subcommand)]
enum ProtoCommand {
    /// Regenerate `crates/service/src/generated`.
    Gen,
    /// Fail if the generated code does not match the contracts. Changes nothing.
    Check,
}

fn main() -> Result<()> {
    let root = || workspace_root(&std::env::current_dir()?);
    match Cli::parse().command {
        Command::Proto(ProtoCommand::Gen) => proto::generate(&root()?),
        Command::Proto(ProtoCommand::Check) => proto::check(&root()?),
        Command::Smoke(args) => smoke::run(&root()?, &args),
        Command::CheckLocalEnv => local_env::check(std::env::vars_os()),
    }
}
