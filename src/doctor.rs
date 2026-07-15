//! `ducky doctor`: what is wrong with this machine, and what to type to fix it.
//!
//! The report is built from values and rendered to a string. Nothing here runs a
//! process or reaches the network — the caller gathers the facts and hands them
//! over — so every rule below is a unit test rather than a thing you find out on
//! someone else's laptop.
//!
//! The rule the whole design turns on: **a missing provider is not a fault.**
//! Ducky routes across the agent CLIs you have; not having Gemini installed is a
//! statement about your machine, not a defect in it, and a doctor that nags about
//! it teaches you to ignore the doctor. Only things that are *broken* — a CLI too
//! old to drive, a sandbox that cannot start, no agents at all — are counted as
//! issues. Everything else is reported and not counted.

use crate::provider::{
    ProviderId,
    doctor::{Compatibility, ProviderDoctorResult, UpdateStatus},
    sandbox::{self, Health},
};

/// How a check reads at a glance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Working.
    Ok,
    /// Not present, and not required. Never an issue. This is what an uninstalled
    /// provider is, and the reason the summary can be trusted.
    Absent,
    /// Working, but something will bite later.
    Warning,
    /// Broken. Ducky cannot do what it says it does until this is fixed.
    Problem,
}

impl Status {
    /// The bracketed marker, as `flutter doctor` writes it.
    fn marker(self) -> char {
        match self {
            Self::Ok => '✓',
            Self::Absent => '•',
            Self::Warning => '!',
            Self::Problem => '✗',
        }
    }

    /// Whether this is something the user has to do something about. `Absent` is
    /// deliberately not: see the module note.
    fn is_issue(self) -> bool {
        matches!(self, Self::Warning | Self::Problem)
    }
}

/// One line under a check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// Something true about the machine.
    Fact(String),
    /// Something broken.
    Wrong(String),
    /// Something to type. Kept distinct from a fact because a doctor that only
    /// says what is wrong has done half the job.
    Fix(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub title: String,
    pub status: Status,
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub checks: Vec<Check>,
}

impl Report {
    /// The checks the user has to act on.
    pub fn issues(&self) -> usize {
        self.checks
            .iter()
            .filter(|check| check.status.is_issue())
            .count()
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        for check in &self.checks {
            out.push_str(&format!("[{}] {}\n", check.status.marker(), check.title));
            for line in &check.lines {
                match line {
                    Line::Fact(text) => out.push_str(&format!("    • {text}\n")),
                    Line::Wrong(text) => out.push_str(&format!("    ✗ {text}\n")),
                    Line::Fix(text) if text.is_empty() => out.push('\n'),
                    Line::Fix(text) => out.push_str(&format!("      {text}\n")),
                }
            }
            out.push('\n');
        }
        out.push_str(&match self.issues() {
            0 => "• No issues found!".to_owned(),
            1 => "! Doctor found an issue in 1 category.".to_owned(),
            count => format!("! Doctor found issues in {count} categories."),
        });
        out.push('\n');
        out
    }
}

/// Builds the report. Pure: the facts arrive, the verdict leaves.
pub fn report(providers: &[ProviderDoctorResult], sandbox_health: &Health) -> Report {
    let mut checks: Vec<Check> = providers.iter().map(provider_check).collect();

    if let Some(check) = sandbox_check(providers, sandbox_health) {
        checks.push(check);
    }
    if let Some(check) = agents_check(providers) {
        checks.push(check);
    }
    Report { checks }
}

/// A provider CLI: installed and current, installed and too old, or simply not
/// here. Only the middle one is a fault.
fn provider_check(result: &ProviderDoctorResult) -> Check {
    match &result.compatibility {
        Compatibility::NotInstalled => Check {
            title: format!("{} — not installed", result.provider),
            status: Status::Absent,
            lines: vec![
                Line::Fact(
                    "Ducky will not route to it. This is not a problem to fix unless you want it."
                        .to_owned(),
                ),
                Line::Fact(format!("install: {}", install_command(result.provider))),
            ],
        },
        Compatibility::UnreadableVersion => Check {
            title: format!("{} — version unreadable", result.provider),
            status: Status::Warning,
            lines: {
                let mut lines = vec![Line::Wrong(
                    "the CLI is installed but did not report a version Ducky could parse, so its \
                     compatibility is unknown"
                        .to_owned(),
                )];
                lines.extend(result.detail.clone().map(Line::Fact));
                lines.push(Line::Fix(format!(
                    "reinstall or upgrade: {}",
                    install_command(result.provider)
                )));
                lines
            },
        },
        Compatibility::Unsupported { installed, minimum } => Check {
            title: format!("{} — unsupported ({installed})", result.provider),
            status: Status::Problem,
            lines: vec![
                Line::Wrong(format!(
                    "Ducky needs {minimum} or newer to drive this CLI; {installed} is installed"
                )),
                Line::Fix(format!("upgrade: {}", install_command(result.provider))),
            ],
        },
        Compatibility::Supported { installed, .. } => Check {
            title: format!("{} ({installed})", result.provider),
            status: Status::Ok,
            // An available update is worth knowing and is not worth being nagged
            // about: a supported CLI works. It is a fact, not an issue.
            lines: match &result.update {
                UpdateStatus::Available { latest, .. } => vec![
                    Line::Fact(format!("update available: {installed} → {latest}")),
                    Line::Fact(format!("upgrade: {}", install_command(result.provider))),
                ],
                UpdateStatus::CouldNotCheck => {
                    vec![Line::Fact(
                        "could not reach the release registry".to_owned(),
                    )]
                }
                UpdateStatus::Current { .. } | UpdateStatus::NotChecked => Vec::new(),
            },
        },
    }
}

/// The sandbox Codex runs every command inside.
///
/// Asked only when Codex is installed: a machine with no Codex has no Codex
/// sandbox, and inventing a fault for a component nobody is running is exactly
/// the noise this doctor is trying not to make.
fn sandbox_check(providers: &[ProviderDoctorResult], health: &Health) -> Option<Check> {
    if !installed(providers, ProviderId::Codex) {
        return None;
    }
    Some(match health {
        Health::Usable => Check {
            title: "codex sandbox".to_owned(),
            status: Status::Ok,
            lines: vec![Line::Fact(
                "the sandbox starts, so Codex can run commands and edit files".to_owned(),
            )],
        },
        // Not knowing is not the same as being broken, and is not reported as if
        // it were. See [`crate::provider::sandbox::Health::Unknown`].
        Health::Unknown => Check {
            title: "codex sandbox — not tested".to_owned(),
            status: Status::Absent,
            lines: vec![Line::Fact(
                "no bundled sandbox helper was found to test, so nothing is claimed either way"
                    .to_owned(),
            )],
        },
        Health::Unusable { reason } => Check {
            title: "codex sandbox — cannot start".to_owned(),
            status: Status::Problem,
            lines: {
                let mut lines = vec![
                    Line::Wrong(reason.clone()),
                    Line::Fact(
                        "every command Codex runs inside the sandbox fails, including its file \
                         edits — it keeps answering, so this looks like a model that will not \
                         edit rather than a machine that cannot"
                            .to_owned(),
                    ),
                    Line::Fix(String::new()),
                ];
                lines.extend(sandbox::remedy().into_iter().map(Line::Fix));
                lines
            },
        },
    })
}

/// Ducky with no agent CLI is Ducky with nothing to route to. This is the one
/// place an absence *is* a fault — not because any single provider is required,
/// but because at least one of them is.
fn agents_check(providers: &[ProviderDoctorResult]) -> Option<Check> {
    if providers.iter().any(|result| {
        !matches!(
            result.compatibility,
            Compatibility::NotInstalled | Compatibility::Unsupported { .. }
        )
    }) {
        return None;
    }
    Some(Check {
        title: "agents — none usable".to_owned(),
        status: Status::Problem,
        lines: {
            let mut lines = vec![Line::Wrong(
                "Ducky orchestrates agent CLIs and there is no usable one installed, so it has \
                 nothing to route a turn to"
                    .to_owned(),
            )];
            lines.push(Line::Fix("install at least one:".to_owned()));
            lines.extend(
                providers
                    .iter()
                    .map(|result| Line::Fix(format!("  {}", install_command(result.provider)))),
            );
            lines
        },
    })
}

fn installed(providers: &[ProviderDoctorResult], provider: ProviderId) -> bool {
    providers.iter().any(|result| {
        result.provider == provider && !matches!(result.compatibility, Compatibility::NotInstalled)
    })
}

/// How each CLI is installed or upgraded. The same command does both, which is
/// why one function serves both messages.
fn install_command(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::Claude => "npm install -g @anthropic-ai/claude-code",
        ProviderId::Codex => "npm install -g @openai/codex",
        ProviderId::Gemini => "npm install -g @google/gemini-cli",
        ProviderId::Mistral => "pip install --upgrade mistral-vibe",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::doctor::Version;

    fn result(provider: ProviderId, compatibility: Compatibility) -> ProviderDoctorResult {
        ProviderDoctorResult {
            provider,
            compatibility,
            update: UpdateStatus::NotChecked,
            detail: None,
        }
    }
    fn supported(provider: ProviderId) -> ProviderDoctorResult {
        result(
            provider,
            Compatibility::Supported {
                installed: Version::new(1, 0, 0),
                minimum: Version::new(1, 0, 0),
            },
        )
    }

    /// The rule the user asked for, and the one that decides whether this report
    /// is worth reading: an agent you never installed is not a fault in your
    /// machine. A doctor that reports it as one is a doctor you learn to skip.
    #[test]
    fn an_uninstalled_provider_is_reported_and_is_not_counted_as_an_issue() {
        let report = report(
            &[
                supported(ProviderId::Codex),
                result(ProviderId::Gemini, Compatibility::NotInstalled),
            ],
            &Health::Usable,
        );
        let gemini = report
            .checks
            .iter()
            .find(|check| check.title.starts_with("gemini"))
            .expect("gemini is still reported");
        assert_eq!(gemini.status, Status::Absent);
        assert!(
            !gemini
                .lines
                .iter()
                .any(|line| matches!(line, Line::Wrong(_))),
            "nothing about an absent provider is wrong"
        );
        assert_eq!(report.issues(), 0);
        assert!(report.render().contains("No issues found!"));
    }

    #[test]
    fn a_cli_too_old_to_drive_is_a_problem_and_says_what_to_type() {
        let report = report(
            &[
                // Somebody usable, so this is only about the old CLI: alone, an
                // unsupported CLI is also a machine with nothing to route to,
                // which is a second issue and a different rule.
                supported(ProviderId::Claude),
                result(
                    ProviderId::Codex,
                    Compatibility::Unsupported {
                        installed: Version::new(0, 1, 0),
                        minimum: Version::new(0, 2, 0),
                    },
                ),
            ],
            &Health::Unknown,
        );
        let codex = &report.checks[1];
        assert_eq!(codex.status, Status::Problem);
        assert!(codex.lines.contains(&Line::Fix(
            "upgrade: npm install -g @openai/codex".to_owned()
        )));
        assert_eq!(report.issues(), 1);
        assert!(report.render().contains("an issue in 1 category"));
    }

    /// An update is news, not a fault. A supported CLI works, and a doctor that
    /// turns amber every time a release ships is one nobody reads.
    #[test]
    fn an_available_update_is_reported_without_being_an_issue() {
        let mut codex = supported(ProviderId::Codex);
        codex.update = UpdateStatus::Available {
            installed: Version::new(1, 0, 0),
            latest: Version::new(1, 2, 0),
        };
        let report = report(&[codex], &Health::Usable);
        assert_eq!(report.checks[0].status, Status::Ok);
        assert_eq!(report.issues(), 0);
        assert!(report.render().contains("update available: 1.0.0 → 1.2.0"));
    }

    #[test]
    fn a_sandbox_that_cannot_start_is_a_problem_carrying_its_own_remedy() {
        let report = report(
            &[supported(ProviderId::Codex)],
            &Health::Unusable {
                reason: "bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted".to_owned(),
            },
        );
        let sandbox = report
            .checks
            .iter()
            .find(|check| check.title.starts_with("codex sandbox"))
            .expect("the sandbox is checked when codex is installed");
        assert_eq!(sandbox.status, Status::Problem);
        assert!(sandbox.lines.contains(&Line::Wrong(
            "bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted".to_owned()
        )));
        let rendered = report.render();
        assert!(rendered.contains("/etc/apparmor.d/codex-bwrap"));
        assert_eq!(report.issues(), 1);
    }

    /// Codex's sandbox is only Codex's problem. Reporting a broken one on a
    /// machine that does not run Codex would be inventing a fault.
    #[test]
    fn the_sandbox_is_not_checked_on_a_machine_without_codex() {
        let report = report(
            &[
                supported(ProviderId::Claude),
                result(ProviderId::Codex, Compatibility::NotInstalled),
            ],
            &Health::Unusable {
                reason: "bwrap: broken".to_owned(),
            },
        );
        assert!(
            !report
                .checks
                .iter()
                .any(|check| check.title.contains("sandbox"))
        );
        assert_eq!(report.issues(), 0);
    }

    /// No single provider is required, but one of them is. A CLI too old to drive
    /// counts as absent here: it is installed, and Ducky still cannot route a turn
    /// to it.
    #[test]
    fn a_machine_with_no_agent_at_all_is_the_one_absence_that_is_a_fault() {
        let report = report(
            &[
                result(ProviderId::Claude, Compatibility::NotInstalled),
                result(
                    ProviderId::Codex,
                    Compatibility::Unsupported {
                        installed: Version::new(0, 1, 0),
                        minimum: Version::new(0, 2, 0),
                    },
                ),
            ],
            &Health::Unknown,
        );
        let none = report
            .checks
            .iter()
            .find(|check| check.title.starts_with("agents"))
            .expect("no agents is reported");
        assert_eq!(none.status, Status::Problem);
        assert_eq!(
            report.issues(),
            2,
            "the old codex is one issue and having nothing to run is another; \
             the uninstalled claude is neither"
        );
    }

    #[test]
    fn the_report_reads_like_a_doctor() {
        let report = report(
            &[
                supported(ProviderId::Claude),
                result(ProviderId::Gemini, Compatibility::NotInstalled),
            ],
            &Health::Unknown,
        );
        let rendered = report.render();
        assert!(rendered.contains("[✓] claude (1.0.0)"));
        assert!(rendered.contains("[•] gemini — not installed"));
    }
}
