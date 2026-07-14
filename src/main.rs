use anyhow::Result;
use clap::{Parser, Subcommand};
use ducky_cli::{Config, Orchestrator, ProviderId, tui};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "ducky",
    version,
    about = "One CLI for subscription-backed coding agents"
)]
struct Cli {
    #[arg(
        long,
        global = true,
        help = "Approve Ducky launch and integration prompts"
    )]
    yes: bool,
    #[arg(
        value_name = "PATH",
        global = true,
        help = "Project directory for the interactive TUI"
    )]
    path: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    Run {
        task: Vec<String>,
        #[arg(long)]
        agent: Option<ProviderId>,
        #[arg(long, default_value = ".")]
        cwd: PathBuf,
    },
    Status,
    Providers {
        #[command(subcommand)]
        command: ProviderCommands,
    },
    Config {
        #[arg(long)]
        init: bool,
    },
}

#[derive(Subcommand)]
enum ProviderCommands {
    Doctor,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(Commands::Config { init }) = &cli.command {
        let path = Config::init()?;
        println!(
            "{}{}",
            if *init { "Initialized " } else { "Config: " },
            path.display()
        );
        return Ok(());
    }
    let orchestrator = Orchestrator::new(Config::load()?, cli.yes)?;
    match cli.command {
        Some(Commands::Run { task, agent, cwd }) => {
            let result = orchestrator.run(&task.join(" "), agent, &cwd).await?;
            println!(
                "\nSession: {}\nLead: {}\nIntegrated: {}",
                result.session_id, result.decision.lead, result.integrated
            );
            if let Some(path) = result.worktree {
                println!("Worktree: {}", path.display());
            }
        }
        Some(Commands::Status) => show_status(&orchestrator, true).await?,
        Some(Commands::Providers {
            command: ProviderCommands::Doctor,
        }) => show_status(&orchestrator, false).await?,
        None => {
            let cwd = cli
                .path
                .unwrap_or(std::env::current_dir()?)
                .canonicalize()?;
            tui::run(&orchestrator, cwd).await?;
        }
        Some(Commands::Config { .. }) => unreachable!(),
    }
    Ok(())
}

async fn show_status(orchestrator: &Orchestrator, sessions: bool) -> Result<()> {
    for status in orchestrator.statuses().await.values() {
        println!(
            "{:<8} {:<13} {}",
            status.id,
            if status.available() {
                "available"
            } else if status.installed {
                "unavailable"
            } else {
                "not installed"
            },
            status.version.as_deref().unwrap_or("")
        );
    }
    if sessions {
        println!("\nRecent sessions:");
        for (id, lead, status, created) in orchestrator.recent_sessions()? {
            println!("{}  {:<8} {:<9} {}", &id[..8], lead, status, created);
        }
    }
    Ok(())
}
