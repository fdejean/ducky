//! The `ducky` binary: the TUI, plus the scripted subcommands around it.

use anyhow::Result;
use clap::{Parser, Subcommand};
use ducky_cli::{Config, Orchestrator, ProviderId, ui};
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
    let Cli { yes, path, command } = Cli::parse();
    // `config` is the one subcommand that must still work when the config file
    // is missing or unparseable, so it never builds an orchestrator. Every other
    // arm does, which is why this is lazy rather than hoisted.
    let orchestrator = || Orchestrator::new(Config::load()?, yes);
    match command {
        Some(Commands::Config { init }) => {
            let path = Config::init()?;
            println!(
                "{}{}",
                if init { "Initialized " } else { "Config: " },
                path.display()
            );
        }
        Some(Commands::Run { task, agent, cwd }) => {
            let result = orchestrator()?.run(&task.join(" "), agent, &cwd).await?;
            println!(
                "\nSession: {}\nLead: {}\nIntegrated: {}",
                result.session_id, result.decision.lead, result.integrated
            );
            if let Some(path) = result.worktree {
                println!("Worktree: {}", path.display());
            }
        }
        Some(Commands::Status) => show_status(&orchestrator()?, true).await?,
        Some(Commands::Providers {
            command: ProviderCommands::Doctor,
        }) => show_doctor(&orchestrator()?).await,
        None => {
            let cwd = path.unwrap_or(std::env::current_dir()?).canonicalize()?;
            ui::run(&orchestrator()?, cwd).await?;
        }
    }
    Ok(())
}

async fn show_doctor(orchestrator: &Orchestrator) {
    let report = orchestrator.doctor().await;
    println!("Ducky provider compatibility");
    for result in report.providers {
        println!("\n{}", result.provider);
        println!("  installed: {}", result.installed_text());
        println!("  compatibility: {}", result.compatibility);
        println!("  update: {}", result.update);
        if let Some(detail) = result.detail {
            println!("  detail: {detail}");
        }
    }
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
        for session in orchestrator.recent_sessions()? {
            // Not `&id[..8]`: that indexes bytes, so a short or non-ASCII id
            // read back from the ledger would panic the whole status command.
            let short: String = session.id.chars().take(8).collect();
            println!(
                "{short:8}  {:<8} {:<9} {}",
                session.provider, session.status, session.created_at
            );
        }
    }
    Ok(())
}
