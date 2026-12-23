use anyhow::Result;
use clap::{Parser, Subcommand};
use pod_cli::{proto, workspace_root};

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
}

#[derive(Subcommand)]
enum ProtoCommand {
    /// Regenerate `crates/service/src/generated`.
    Gen,
    /// Fail if the generated code does not match the contracts. Changes nothing.
    Check,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let root = workspace_root(&std::env::current_dir()?)?;
    match cli.command {
        Command::Proto(ProtoCommand::Gen) => proto::generate(&root),
        Command::Proto(ProtoCommand::Check) => proto::check(&root),
    }
}
