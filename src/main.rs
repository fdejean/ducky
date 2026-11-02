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
        help = "Approve Ducky's own launch and integration prompts (not a provider's trust question; see --trust)"
    )]
    yes: bool,
    #[arg(
        value_name = "PATH",
        help = "Project directory for the interactive TUI"
    )]
    path: Option<PathBuf>,
    #[arg(
        long,
        value_name = "SESSION_ID",
        conflicts_with = "path",
        help = "Resume a saved Ducky session"
    )]
    resume: Option<String>,
    #[arg(long, help = "Use the original directory for new interactive sessions")]
    no_worktree: bool,
    #[command(subcommand)]
    command: Option<Commands>,
}

impl Cli {
    fn validate_options(&self) -> Result<()> {
        anyhow::ensure!(
            self.command.is_none() || (self.resume.is_none() && !self.no_worktree),
            "--resume and --no-worktree apply only to the interactive TUI"
        );
        Ok(())
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Run one task through the provider workflow.
    Run {
        #[arg(required = true, num_args = 1.., value_name = "TASK")]
        task: Vec<String>,
        #[arg(long)]
        agent: Option<ProviderId>,
        #[arg(long, default_value = ".")]
        cwd: PathBuf,
        /// Vouch for the directory, for a provider that needs it: Codex's
        /// git guard is waived for this run, Vibe is passed --trust, and
        /// Cursor is passed --trust, which Cursor itself remembers.
        #[arg(long)]
        trust: bool,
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
    let cli = Cli::parse();
    cli.validate_options()?;
    let Cli {
        yes,
        path,
        resume,
        no_worktree,
        command,
    } = cli;
    // `config` is the one subcommand that must still work when the config file
    // is missing or unparseable, so it never builds an orchestrator. Every other
    // arm does, which is why this is lazy rather than hoisted.
    let orchestrator = || Orchestrator::new(Config::load()?, yes);
    match command {
        Some(Commands::Config { init }) => {
            let path = if init {
                Config::init()?
            } else {
                Config::path()?
            };
            println!(
                "{}{}",
                if init { "Initialized " } else { "Config: " },
                path.display()
            );
        }
        Some(Commands::Run {
            task,
            agent,
            cwd,
            trust,
        }) => {
            let prompt = task.join(" ");
            anyhow::ensure!(!prompt.trim().is_empty(), "task must not be empty");
            let cwd = project_directory(cwd)?;
            let result = orchestrator()?.run(&prompt, agent, &cwd, trust).await?;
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
            let cwd = project_directory(path.unwrap_or(std::env::current_dir()?))?;
            let receipt = ui::run_with_options(
                &orchestrator()?,
                cwd,
                ui::StartupOptions {
                    resume,
                    worktrees: !no_worktree,
                },
            )
            .await?;
            if let Some(id) = receipt.session_id {
                println!("Resume this session: ducky --resume {id}");
            }
        }
    }
    Ok(())
}

/// Reject a file or missing path before initializing the terminal or providers.
fn project_directory(path: PathBuf) -> Result<PathBuf> {
    use anyhow::Context;
    let canonical = path
        .canonicalize()
        .with_context(|| format!("opening project directory {}", path.display()))?;
    anyhow::ensure!(
        canonical.is_dir(),
        "project path is not a directory: {}",
        path.display()
    );
    Ok(canonical)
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
    use clap::{CommandFactory, error::ErrorKind};

    #[test]
    fn command_graph_and_every_help_surface_are_valid() {
        Cli::command().debug_assert();
        for args in [
            vec!["ducky", "--help"],
            vec!["ducky", "run", "--help"],
            vec!["ducky", "status", "--help"],
            vec!["ducky", "config", "--help"],
            vec!["ducky", "providers", "doctor", "--help"],
        ] {
            let error = Cli::try_parse_from(args)
                .err()
                .expect("help exits through clap");
            assert_eq!(error.kind(), ErrorKind::DisplayHelp);
        }
    }

    #[test]
    fn run_requires_a_task_and_keeps_the_project_path_out_of_its_arguments() {
        assert!(Cli::try_parse_from(["ducky", "run"]).is_err());
        let parsed = Cli::try_parse_from([
            "ducky",
            "run",
            "fix",
            "the",
            "bug",
            "--agent",
            "codex",
            "--cwd",
            "/tmp/project",
        ])
        .unwrap();
        assert!(parsed.path.is_none());
        let Some(Commands::Run {
            task,
            agent,
            cwd,
            trust,
        }) = parsed.command
        else {
            panic!("run was not parsed")
        };
        assert_eq!(task, ["fix", "the", "bug"]);
        assert_eq!(agent, Some(ProviderId::Codex));
        assert_eq!(cwd, PathBuf::from("/tmp/project"));
        assert!(!trust, "trust is never implied");
        let trusted = Cli::try_parse_from(["ducky", "run", "--trust", "fix"]).unwrap();
        assert!(matches!(
            trusted.command,
            Some(Commands::Run { trust: true, .. })
        ));
        assert!(
            Cli::try_parse_from(["ducky", "--trust", "/tmp"]).is_err(),
            "--trust belongs to `run`: the interface asks its own question"
        );
        let interactive = Cli::try_parse_from(["ducky", "/tmp/project"]).unwrap();
        assert_eq!(interactive.path, Some(PathBuf::from("/tmp/project")));
    }

    #[test]
    fn a_project_file_is_rejected_before_the_tui_starts() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let error = project_directory(file.path().to_path_buf()).unwrap_err();
        assert!(error.to_string().contains("not a directory"));
    }

    #[test]
    fn resume_and_worktree_options_apply_only_to_interactive_sessions() {
        let resumed =
            Cli::try_parse_from(["ducky", "--resume", "session-123", "--no-worktree"]).unwrap();
        assert_eq!(resumed.resume.as_deref(), Some("session-123"));
        assert!(resumed.no_worktree);
        assert!(resumed.path.is_none());
        assert!(Cli::try_parse_from(["ducky", "--resume", "session-123", "/tmp"]).is_err());
        assert!(
            Cli::try_parse_from(["ducky", "--resume", "session-123", "status"])
                .unwrap()
                .validate_options()
                .is_err()
        );
        assert!(
            Cli::try_parse_from(["ducky", "--no-worktree", "run", "task"])
                .unwrap()
                .validate_options()
                .is_err()
        );
        assert!(Cli::try_parse_from(["ducky", "--yes", "run", "task"]).is_ok());
        let direct = Cli::try_parse_from(["ducky", "--no-worktree", "/tmp"]).unwrap();
        assert!(direct.no_worktree);
        assert_eq!(direct.path, Some(PathBuf::from("/tmp")));
    }
}
