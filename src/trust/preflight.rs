//! Working out whether a provider needs the user to vouch for this directory,
//! before a request is spent finding out the hard way.

use crate::provider::ProviderId;
use std::{fmt, path::Path};

/// What a provider does in a directory the user has not vouched for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustNeed {
    /// It will not run at all. Codex refuses a directory git does not track,
    /// because its `workspace-write` edits could not be undone there.
    Refuses,
    /// It runs, but not properly. Vibe ignores `AGENTS.md` in a folder it does
    /// not trust, so the agent silently loses the project's instructions.
    Degrades,
}

/// A provider needs the user to vouch for this directory before it can work.
///
/// Ducky raises this *before* spending a request, because the answer is the
/// user's to give: waiving another tool's safety guard on their behalf, silently,
/// is not Ducky's call. It carries what it needs to ask a question, not a
/// failure to report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustRequest {
    pub provider: ProviderId,
    pub need: TrustNeed,
    pub directory: String,
}

impl TrustRequest {
    /// What the user is agreeing to, and what happens if they decline.
    pub fn body(&self) -> String {
        let consequence = match self.need {
            TrustNeed::Refuses => format!(
                "{} will not edit files here at all, because git does not track this \
                 directory and nothing it changed could be undone.",
                provider_name(self.provider)
            ),
            TrustNeed::Degrades => format!(
                "{} will run, but it ignores this project's AGENTS.md in a folder it does \
                 not trust, so the agent works without your instructions.",
                provider_name(self.provider)
            ),
        };
        format!(
            "{}\n\n  {}\n\nTrusting lets providers work here normally. Their edits still \
             cannot be undone by git, so trust a directory you would not mind an agent \
             changing.",
            consequence, self.directory
        )
    }

    /// What happens now that the user has declined.
    pub fn declined(&self) -> String {
        match self.need {
            TrustNeed::Refuses => format!(
                "{} will not run in this directory.\n\n  {}\n\nSend this task to another \
                 provider with /use claude, run git init to get the safety net back, or \
                 run /trust to change this answer.",
                provider_name(self.provider),
                self.directory
            ),
            TrustNeed::Degrades => format!(
                "{} will run here without this project's AGENTS.md.\n\n  {}\n\nRun /trust \
                 to change this answer.",
                provider_name(self.provider),
                self.directory
            ),
        }
    }
}

impl fmt::Display for TrustRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} needs this directory trusted", self.provider)
    }
}

impl std::error::Error for TrustRequest {}

fn provider_name(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::Claude => "Claude Code",
        ProviderId::Codex => "Codex",
        ProviderId::Gemini => "Gemini",
        ProviderId::Mistral => "Vibe",
    }
}

/// What `provider` needs from the user before it can work properly in `cwd`.
///
/// `None` means it is already fine there and the user is never asked: Codex
/// inside a git repository, Vibe in a folder it already trusts.
pub fn trust_need(provider: ProviderId, cwd: &Path) -> Option<TrustNeed> {
    match provider {
        ProviderId::Codex if !is_version_controlled(cwd) => Some(TrustNeed::Refuses),
        ProviderId::Mistral if !vibe_trusts(cwd) => Some(TrustNeed::Degrades),
        _ => None,
    }
}

/// The request to put to the user, if `provider` has one for `cwd`.
pub fn request(provider: ProviderId, cwd: &Path) -> Option<TrustRequest> {
    trust_need(provider, cwd).map(|need| TrustRequest {
        provider,
        need,
        directory: cwd.display().to_string(),
    })
}

/// Whether `cwd` sits inside a git working tree.
///
/// A worktree and a submodule record `.git` as a file rather than a directory,
/// so this accepts either.
pub fn is_version_controlled(cwd: &Path) -> bool {
    cwd.ancestors().any(|dir| dir.join(".git").exists())
}

/// Whether Vibe already trusts this folder, from its own `trusted_folders.toml`.
///
/// Read only to avoid asking a question Vibe has already asked and had answered.
/// Ducky never writes this file: Vibe's trust is Vibe's to keep.
fn vibe_trusts(cwd: &Path) -> bool {
    let Some(path) = dirs::home_dir().map(|home| home.join(".vibe/trusted_folders.toml")) else {
        return false;
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(folders) = toml::from_str::<VibeTrustedFolders>(&text) else {
        return false;
    };
    folders
        .trusted
        .iter()
        .any(|trusted| cwd.starts_with(trusted))
}

#[derive(serde::Deserialize)]
struct VibeTrustedFolders {
    #[serde(default)]
    trusted: Vec<std::path::PathBuf>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn codex_refuses_a_directory_git_does_not_track() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            trust_need(ProviderId::Codex, dir.path()),
            Some(TrustNeed::Refuses)
        );
    }

    #[test]
    fn a_git_repository_and_its_subdirectories_need_nothing() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(".git")).unwrap();
        let nested = dir.path().join("src/deep");
        fs::create_dir_all(&nested).unwrap();
        assert_eq!(trust_need(ProviderId::Codex, dir.path()), None);
        assert_eq!(trust_need(ProviderId::Codex, &nested), None);
    }

    /// A worktree or submodule records `.git` as a file.
    #[test]
    fn a_git_file_counts_as_version_control() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".git"), "gitdir: /elsewhere").unwrap();
        assert!(is_version_controlled(dir.path()));
    }

    /// Codex refuses outright; Vibe only loses AGENTS.md. Asking the same
    /// question for both is fine, but they must not claim the same consequence.
    #[test]
    fn the_two_providers_state_different_consequences() {
        let dir = tempfile::tempdir().unwrap();
        let codex = request(ProviderId::Codex, dir.path()).expect("codex asks");
        assert_eq!(codex.need, TrustNeed::Refuses);
        assert!(codex.body().contains("will not edit files here"));
        assert!(codex.declined().contains("/use claude"));

        let vibe = request(ProviderId::Mistral, dir.path()).expect("vibe asks");
        assert_eq!(vibe.need, TrustNeed::Degrades);
        assert!(vibe.body().contains("AGENTS.md"));
    }

    #[test]
    fn claude_and_gemini_never_ask() {
        let dir = tempfile::tempdir().unwrap();
        for provider in [ProviderId::Claude, ProviderId::Gemini] {
            assert_eq!(trust_need(provider, dir.path()), None);
            assert_eq!(request(provider, dir.path()), None);
        }
    }
}
