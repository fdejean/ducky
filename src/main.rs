//! The `ducky` binary: the TUI, plus the scripted subcommands around it.

use anyhow::Result;
use clap::{Parser, Subcommand};
use ducky_cli::{Config, Orchestrator, ProviderId, doctor, provider::sandbox, ui};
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
    /// What is wrong with this machine, and what to type to fix it.
    Doctor,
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
        // `providers doctor` came first and is left working: it is in Ducky's own
        // messages, and breaking the command a message tells you to run is a poor
        // way to introduce a shorter one.
        Some(Commands::Doctor)
        | Some(Commands::Providers {
            command: ProviderCommands::Doctor,
        }) => show_doctor(&orchestrator()?).await,
        None => {
            let cwd = path.unwrap_or(std::env::current_dir()?).canonicalize()?;
            ui::run(&orchestrator()?, cwd).await?;
        }
    }
    Ok(())
}

/// Gathers what the doctor judges, and prints its judgement.
///
/// The two facts come from different places on purpose. Versions are looked up
/// offline-safe by [`ducky_cli::provider::doctor`], which starts no process; the
/// sandbox can only be established by running one, which is why the probe lives
/// apart from it. [`ducky_cli::doctor`] then decides what any of it means, and it
/// decides that from values alone.
async fn show_doctor(orchestrator: &Orchestrator) {
    let providers = orchestrator.doctor().await.providers;
    let sandbox = sandbox::codex_health().await;
    print!("{}", doctor::report(&providers, sandbox).render());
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

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn command_definitions_are_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn run_help_is_displayed_without_panicking() {
        let Err(error) = Cli::try_parse_from(["ducky", "run", "--help"]) else {
            panic!("help should exit before running a task");
        };
        assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
    }

    #[test]
    fn run_accepts_a_multiword_task_and_its_own_directory() {
        let cli = Cli::try_parse_from([
            "ducky", "--yes", "run", "fix", "the", "parser", "--cwd", "/project",
        ])
        .unwrap();
        assert!(cli.yes);
        assert_eq!(cli.path, None);
        let Some(Commands::Run { task, cwd, agent }) = cli.command else {
            panic!("expected run");
        };
        assert_eq!(task, ["fix", "the", "parser"]);
        assert_eq!(cwd, PathBuf::from("/project"));
        assert_eq!(agent, None);
    }

    #[test]
    fn interactive_directory_remains_a_positional_argument() {
        let cli = Cli::try_parse_from(["ducky", "/project"]).unwrap();
        assert_eq!(cli.path, Some(PathBuf::from("/project")));
        assert!(cli.command.is_none());
    }
}
