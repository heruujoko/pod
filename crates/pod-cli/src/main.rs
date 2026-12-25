use anyhow::Result;
use clap::{Parser, Subcommand};
use pod_cli::{attach, example, init, local_env, proto, smoke, workspace_root};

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
    /// Name the service: its binary, image, Compose project, and default SERVICE_NAME.
    Init {
        /// Such as billing-service.
        name: String,
    },
    /// Remove the Echo example of the template, with its mock upstream and its tests.
    RemoveExample,
    /// Add a database or cache to the service, its configuration, and the local stack.
    Attach {
        #[arg(value_enum, required_unless_present = "list")]
        adapter: Option<attach::Adapter>,
        /// Only show which adapters are attached.
        #[arg(long, conflicts_with = "adapter")]
        list: bool,
    },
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
        Command::Init { name } => init::init(&root()?, &name),
        Command::RemoveExample => example::remove(&root()?),
        Command::Attach { adapter, .. } => match adapter {
            Some(adapter) => attach::attach(&root()?, adapter),
            None => attach::list(&root()?),
        },
        Command::Smoke(args) => smoke::run(&root()?, &args),
        Command::CheckLocalEnv => local_env::check(std::env::vars_os()),
    }
}
