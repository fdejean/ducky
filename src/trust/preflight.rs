//! Working out whether a provider needs the user to vouch for this directory,
//! before a request is spent finding out the hard way.

use crate::provider::{ProviderHomes, ProviderId};
use std::{
    fmt,
    path::{Path, PathBuf},
};

/// What a provider does in a directory the user has not vouched for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustNeed {
    /// Ducky asks before opening a workspace or handing it to a native CLI.
    Workspace,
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
        if self.need == TrustNeed::Workspace {
            return format!(
                "Trust files, project instructions, settings, hooks and tools here?\n\n  {}\n\nA session worktree Ducky makes from this directory is covered by this answer. Ducky will confirm the native CLI's workspace trust prompt. The provider may remember consent for this folder or its Git repository, including other worktrees, even with Ducky's checkbox off.\n\nTool permissions and sandbox settings do not change. Only trust code and authors you trust; Git only restores tracked files.",
                self.directory,
            );
        }
        let consequence = match self.need {
            TrustNeed::Workspace => "Ducky and your provider CLIs may read this workspace's files and load its project instructions, settings, hooks and tools. Only trust a workspace whose contents and authors you trust.".to_owned(),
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
            "{}\n\n  {}\n\nTrusting lets providers work here normally. Edits \
             are governed by the selected approval mode. Only trust files you are comfortable \
             letting an agent read, edit and execute; git can only restore files it already tracks.",
            consequence, self.directory
        )
    }

    /// What happens now that the user has declined.
    pub fn declined(&self) -> String {
        match self.need {
            TrustNeed::Workspace => format!(
                "No provider request or native CLI will start here until you trust this workspace.\n\n  {}\n\nUse /trust to change your answer.",
                self.directory
            ),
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

/// A startup question independent of any provider's Git or account state.
pub fn workspace_request(cwd: &Path) -> TrustRequest {
    TrustRequest {
        provider: ProviderId::Claude,
        need: TrustNeed::Workspace,
        directory: cwd.display().to_string(),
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
        ProviderId::Mistral => "Vibe",
        ProviderId::OpenCode => "OpenCode",
        ProviderId::Cursor => "Cursor",
    }
}

/// What `provider` needs from the user before it can work properly in `cwd`.
///
/// `None` means it is already fine there and the user is never asked: Codex
/// inside a git repository, Vibe in a folder it already trusts. Whether Vibe
/// trusts it is read from Vibe's own file, which `homes` says where to find —
/// or says is nowhere, in which case Vibe is taken not to, and asked. See
/// [`ProviderHomes`].
pub fn trust_need(provider: ProviderId, cwd: &Path, homes: &ProviderHomes) -> Option<TrustNeed> {
    match provider {
        ProviderId::Cursor => Some(TrustNeed::Workspace),
        ProviderId::Codex if !is_version_controlled(cwd) => Some(TrustNeed::Refuses),
        ProviderId::Mistral if !vibe_trusts_in(cwd, homes.vibe()) => Some(TrustNeed::Degrades),
        _ => None,
    }
}

/// The request to put to the user, if `provider` has one for `cwd`.
pub fn request(provider: ProviderId, cwd: &Path, homes: &ProviderHomes) -> Option<TrustRequest> {
    trust_need(provider, cwd, homes).map(|need| TrustRequest {
        provider,
        need,
        directory: cwd.display().to_string(),
    })
}

/// Whether `cwd` sits inside a git working tree. An empty `.git` marker is
/// not a repository. Worktrees and submodules point at their metadata through
/// a `gitdir:` file; linked worktrees keep objects in their common directory.
pub fn is_version_controlled(cwd: &Path) -> bool {
    cwd.ancestors()
        .find_map(|dir| {
            let marker = dir.join(".git");
            std::fs::symlink_metadata(&marker).ok()?;
            if marker.is_dir() {
                return Some(valid_git_directory(&marker));
            }
            Some(
                read_git_reference(&marker)
                    .and_then(|text| {
                        text.strip_prefix("gitdir:")
                            .map(str::trim)
                            .filter(|target| !target.is_empty())
                            .map(|target| valid_git_directory(&dir.join(target)))
                    })
                    .unwrap_or(false),
            )
        })
        .unwrap_or(false)
}

fn valid_git_directory(directory: &Path) -> bool {
    directory.join("HEAD").is_file()
        && (directory.join("objects").is_dir()
            || read_git_reference(&directory.join("commondir"))
                .filter(|common| !common.is_empty())
                .is_some_and(|common| directory.join(common).join("objects").is_dir()))
}

fn read_git_reference(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > 16_384 {
        return None;
    }
    std::fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_owned())
}

/// Whether Vibe already trusts this folder, from its own `trusted_folders.toml`
/// under `vibe_home`.
///
/// Read only to avoid asking a question Vibe has already asked and had answered.
/// Ducky never writes this file: Vibe's trust is Vibe's to keep.
fn vibe_trusts_in(cwd: &Path, vibe_home: Option<&Path>) -> bool {
    let Some(path) = vibe_home.map(|home| home.join("trusted_folders.toml")) else {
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
    trusted: Vec<PathBuf>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn codex_refuses_a_directory_git_does_not_track() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            trust_need(ProviderId::Codex, dir.path(), &ProviderHomes::none()),
            Some(TrustNeed::Refuses)
        );
    }

    #[test]
    fn a_git_repository_and_its_subdirectories_need_nothing() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(".git/objects")).unwrap();
        fs::write(dir.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let nested = dir.path().join("src/deep");
        fs::create_dir_all(&nested).unwrap();
        assert_eq!(
            trust_need(ProviderId::Codex, dir.path(), &ProviderHomes::none()),
            None
        );
        assert_eq!(
            trust_need(ProviderId::Codex, &nested, &ProviderHomes::none()),
            None
        );
    }

    /// A worktree or submodule records `.git` as a file.
    #[test]
    fn a_git_file_counts_as_version_control() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("metadata/objects")).unwrap();
        fs::write(dir.path().join("metadata/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(dir.path().join(".git"), "gitdir: metadata\n").unwrap();
        assert!(is_version_controlled(dir.path()));
    }

    #[test]
    fn invalid_markers_do_not_waive_the_provider_guard() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(".git")).unwrap();
        assert!(!is_version_controlled(dir.path()));
        fs::remove_dir(dir.path().join(".git")).unwrap();
        for marker in ["", "not a gitdir", "gitdir: missing", "gitdir:"] {
            fs::write(dir.path().join(".git"), marker).unwrap();
            assert!(!is_version_controlled(dir.path()), "{marker:?}");
        }
    }

    #[test]
    fn a_broken_nested_repository_does_not_inherit_parent_tracking() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(".git/objects")).unwrap();
        fs::write(dir.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let nested = dir.path().join("nested");
        fs::create_dir_all(nested.join(".git")).unwrap();
        assert!(!is_version_controlled(&nested));
    }

    #[test]
    fn linked_worktree_resolves_the_relative_common_directory() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("common/worktrees/linked")).unwrap();
        fs::create_dir_all(dir.path().join("common/objects")).unwrap();
        fs::write(
            dir.path().join("common/worktrees/linked/HEAD"),
            "ref: refs/heads/feature\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("common/worktrees/linked/commondir"),
            "../..\n",
        )
        .unwrap();
        fs::write(dir.path().join(".git"), "gitdir: common/worktrees/linked\n").unwrap();
        assert!(is_version_controlled(dir.path()));
    }

    /// Codex refuses outright; Vibe only loses AGENTS.md. Asking the same
    /// question for both is fine, but they must not claim the same consequence.
    #[test]
    fn the_two_providers_state_different_consequences() {
        let dir = tempfile::tempdir().unwrap();
        let codex =
            request(ProviderId::Codex, dir.path(), &ProviderHomes::none()).expect("codex asks");
        assert_eq!(codex.need, TrustNeed::Refuses);
        assert!(codex.body().contains("will not edit files here"));
        assert!(codex.declined().contains("/use claude"));

        let vibe = TrustRequest {
            provider: ProviderId::Mistral,
            need: TrustNeed::Degrades,
            directory: dir.path().display().to_string(),
        };
        assert_eq!(vibe.need, TrustNeed::Degrades);
        assert!(vibe.body().contains("AGENTS.md"));
    }

    #[test]
    fn cursor_preflight_discloses_workspace_consent_before_headless_trust() {
        let dir = tempfile::tempdir().unwrap();
        let request = request(ProviderId::Cursor, dir.path(), &ProviderHomes::none()).unwrap();
        assert_eq!(request.need, TrustNeed::Workspace);
        assert!(request.body().contains("provider may remember consent"));
        assert!(
            request
                .body()
                .contains("Tool permissions and sandbox settings do not change")
        );
    }

    #[test]
    fn claude_never_asks() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            trust_need(ProviderId::Claude, dir.path(), &ProviderHomes::none()),
            None
        );
        assert_eq!(
            request(ProviderId::Claude, dir.path(), &ProviderHomes::none()),
            None
        );
    }

    /// Where Vibe keeps its trust file is a value, and "nowhere" is a value: an
    /// orchestrator that has not been told reads none of the developer's files,
    /// and Vibe is taken to need asking. Told where, the answer Vibe already has
    /// spares the user the question.
    #[test]
    fn vibe_is_asked_unless_its_own_trust_file_is_found_where_ducky_was_told_to_look() {
        let vibe_home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        assert_eq!(
            trust_need(ProviderId::Mistral, project.path(), &ProviderHomes::none()),
            Some(TrustNeed::Degrades),
            "nowhere to look means nothing Vibe has answered"
        );
        fs::write(
            vibe_home.path().join("trusted_folders.toml"),
            format!(
                "trusted = [{}]\n",
                toml::Value::String(project.path().to_string_lossy().into_owned())
            ),
        )
        .unwrap();
        let homes = ProviderHomes::none().with_vibe(vibe_home.path());
        assert_eq!(
            trust_need(ProviderId::Mistral, project.path(), &homes),
            None,
            "Vibe had already answered, and the user was asked again"
        );
    }

    #[test]
    fn vibe_trusts_in_reads_trusted_folders_from_isolated_vibe_home() {
        let vibe_home = tempfile::tempdir().unwrap();
        let trusted_root = tempfile::tempdir().unwrap();
        let nested = trusted_root.path().join("src/module");
        let untrusted = tempfile::tempdir().unwrap();

        assert!(!vibe_trusts_in(trusted_root.path(), None));
        assert!(!vibe_trusts_in(trusted_root.path(), Some(vibe_home.path())));

        let config = format!(
            "trusted = [{}]\n",
            toml::Value::String(trusted_root.path().to_string_lossy().into_owned())
        );
        fs::write(vibe_home.path().join("trusted_folders.toml"), config).unwrap();

        assert!(vibe_trusts_in(trusted_root.path(), Some(vibe_home.path())));
        assert!(vibe_trusts_in(&nested, Some(vibe_home.path())));
        assert!(!vibe_trusts_in(untrusted.path(), Some(vibe_home.path())));
    }
}
