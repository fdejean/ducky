//! Whether the user lets agents work in this directory.
//!
//! [`TrustStore`] remembers the answer; [`preflight`] works out whether the
//! question needs asking at all, and for which provider.

pub mod native;
pub mod preflight;

use crate::Config;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

/// Whether the user lets agents work in a directory that has no safety net.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Trust {
    Trusted,
    Untrusted,
}

/// Explicit Ducky workspace consent, restricted to one canonical directory.
/// This grants no tool permissions and authorizes no other workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceConsent {
    directory: PathBuf,
}

impl WorkspaceConsent {
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn matches(&self, directory: &Path) -> bool {
        directory.canonicalize().ok().as_deref() == Some(self.directory.as_path())
    }

    /// This consent, as it applies to a session worktree of the directory it
    /// was given for. The caller has established that `directory` is one (see
    /// [`crate::session::Conversation::trust_root`]); this only puts the
    /// worktree's own path on it, which is the path a native CLI is opened in
    /// and the path its workspace guard will name.
    pub fn extended_to(&self, directory: &Path) -> Option<Self> {
        Some(Self {
            directory: directory.canonicalize().ok()?,
        })
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Remembered {
    #[serde(default)]
    trusted: BTreeSet<PathBuf>,
    #[serde(default)]
    untrusted: BTreeSet<PathBuf>,
    /// Consent including the native provider's own workspace prompt/persistence.
    #[serde(default)]
    native_workspaces: BTreeSet<PathBuf>,
}

/// The answers to "do you trust this directory?", remembered across sessions
/// and for this one.
///
/// An answer only reaches the disk when the user ticks "don't ask again": "yes,
/// just this once" must never quietly become "yes, forever". This is the same
/// split Vibe draws between its `trusted_folders.toml` and its `--trust` flag,
/// which trusts a folder "for this invocation only".
#[derive(Debug, Default)]
pub struct TrustStore {
    remembered: Remembered,
    session: BTreeMap<PathBuf, Trust>,
    native_workspaces: BTreeSet<PathBuf>,
    /// Where remembered answers live. `None` keeps them in memory, which is what
    /// a test wants and what a machine with no config directory falls back to.
    path: Option<PathBuf>,
}

impl TrustStore {
    /// Reads the remembered answers. A missing or unreadable file means nothing
    /// has been remembered yet, which is not an error.
    pub fn load() -> Self {
        Self::at(Config::dir().ok().map(|dir| dir.join("trust.toml")))
    }

    fn at(path: Option<PathBuf>) -> Self {
        let remembered = path
            .as_ref()
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            remembered,
            session: BTreeMap::new(),
            native_workspaces: BTreeSet::new(),
            path,
        }
    }

    /// The answer that applies to `cwd`, if the user has given one. A session
    /// answer outranks a remembered one, so `/trust` can override the file
    /// without rewriting it.
    pub fn decision(&self, cwd: &Path) -> Option<Trust> {
        if let Some(trust) = self.session.get(cwd) {
            return Some(*trust);
        }
        if self.remembered.trusted.contains(cwd) {
            return Some(Trust::Trusted);
        }
        if self.remembered.untrusted.contains(cwd) {
            return Some(Trust::Untrusted);
        }
        None
    }

    /// Only an explicit trusted answer can authorize native workspace consent.
    pub fn workspace_consent(&self, cwd: &Path) -> Option<WorkspaceConsent> {
        let directory = cwd.canonicalize().ok()?;
        (self.decision(cwd) == Some(Trust::Trusted)
            && (self.native_workspaces.contains(&directory)
                || self.remembered.native_workspaces.contains(&directory)))
        .then_some(WorkspaceConsent { directory })
    }

    /// Record consent to the disclosed native workspace prompt as well as Ducky.
    /// Older trusted entries alone do not include that broader disclosure.
    pub fn record_workspace(&mut self, cwd: &Path, trust: Trust, remember: bool) -> Result<()> {
        let directory = cwd
            .canonicalize()
            .with_context(|| format!("resolving workspace {}", cwd.display()))?;
        if trust == Trust::Trusted {
            self.native_workspaces.insert(directory.clone());
            if remember {
                self.remembered.native_workspaces.insert(directory);
            }
        } else {
            self.native_workspaces.remove(&directory);
            if remember {
                self.remembered.native_workspaces.remove(&directory);
            }
        }
        self.record(cwd, trust, remember)
    }

    /// Records the user's answer. `remember` is the "don't ask again" checkbox:
    /// without it the answer lives and dies with this session.
    pub fn record(&mut self, cwd: &Path, trust: Trust, remember: bool) -> Result<()> {
        self.session.insert(cwd.to_path_buf(), trust);
        if !remember {
            return Ok(());
        }
        // An answer replaces its opposite rather than joining it, so a directory
        // can never be remembered as both.
        let (add, remove) = match trust {
            Trust::Trusted => (&mut self.remembered.trusted, &mut self.remembered.untrusted),
            Trust::Untrusted => (&mut self.remembered.untrusted, &mut self.remembered.trusted),
        };
        add.insert(cwd.to_path_buf());
        remove.remove(cwd);
        self.save()
    }

    fn save(&self) -> Result<()> {
        let Some(path) = self.path.as_ref() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        fs::write(path, toml::to_string_pretty(&self.remembered)?)
            .with_context(|| format!("remembering this answer in {}", path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> TrustStore {
        TrustStore::default()
    }

    #[test]
    fn an_unanswered_directory_has_no_decision() {
        assert_eq!(store().decision(Path::new("/work")), None);
    }

    /// The checkbox is the only thing that writes to disk. Without it the answer
    /// still applies now, so the user is not asked twice in one session.
    #[test]
    fn an_unremembered_answer_applies_to_this_session_only() {
        let mut store = store();
        store
            .record(Path::new("/work"), Trust::Trusted, false)
            .unwrap();
        assert_eq!(store.decision(Path::new("/work")), Some(Trust::Trusted));
        assert!(store.remembered.trusted.is_empty());
    }

    /// The test above cannot fail on a store whose `path` is `None`, because
    /// `save` returns early there whatever `record` decided — it proves the
    /// bookkeeping and not the rule. "Yes, just this once" is a claim about the
    /// disk, so it takes a real file to refute: the store is given somewhere it
    /// *could* write, and the assertion is that it did not.
    #[test]
    fn an_unremembered_answer_never_reaches_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("trust.toml");

        let mut store = TrustStore::at(Some(file.clone()));
        store
            .record(Path::new("/work"), Trust::Trusted, false)
            .unwrap();

        assert!(
            !file.exists(),
            "an answer given for this session only was written to {}",
            file.display()
        );
        assert_eq!(
            TrustStore::at(Some(file)).decision(Path::new("/work")),
            None,
            "the next session inherited an answer that was never meant to outlive this one"
        );
    }

    #[test]
    fn native_workspace_consent_is_remembered_only_by_the_checkbox() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("trust.toml");
        let mut store = TrustStore::at(Some(file.clone()));
        store
            .record_workspace(temp.path(), Trust::Trusted, false)
            .unwrap();
        assert!(store.workspace_consent(temp.path()).is_some());
        assert!(!file.exists());
        assert!(
            TrustStore::at(Some(file.clone()))
                .workspace_consent(temp.path())
                .is_none()
        );
        store
            .record_workspace(temp.path(), Trust::Trusted, true)
            .unwrap();
        let restored = TrustStore::at(Some(file));
        assert!(restored.workspace_consent(temp.path()).is_some());
        store
            .record_workspace(temp.path(), Trust::Untrusted, false)
            .unwrap();
        assert!(store.workspace_consent(temp.path()).is_none());
    }

    /// "Don't ask again" has to survive the process, which is the whole point of
    /// the checkbox.
    #[test]
    fn a_remembered_answer_outlives_the_session_that_gave_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("trust.toml");

        let mut store = TrustStore::at(Some(file.clone()));
        store
            .record(Path::new("/work"), Trust::Trusted, true)
            .unwrap();

        let reloaded = TrustStore::at(Some(file));
        assert_eq!(reloaded.decision(Path::new("/work")), Some(Trust::Trusted));
    }

    /// Changing a remembered answer must not leave the directory in both lists,
    /// where the read order would decide what the user gets.
    #[test]
    fn a_remembered_answer_replaces_its_opposite() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("trust.toml");

        let mut store = TrustStore::at(Some(file.clone()));
        store
            .record(Path::new("/work"), Trust::Untrusted, true)
            .unwrap();
        store
            .record(Path::new("/work"), Trust::Trusted, true)
            .unwrap();

        let reloaded = TrustStore::at(Some(file));
        assert_eq!(reloaded.decision(Path::new("/work")), Some(Trust::Trusted));
        assert!(reloaded.remembered.untrusted.is_empty());
    }

    #[test]
    fn a_session_answer_outranks_a_remembered_one() {
        let mut store = store();
        store.remembered.untrusted.insert("/work".into());
        store.session.insert("/work".into(), Trust::Trusted);
        assert_eq!(store.decision(Path::new("/work")), Some(Trust::Trusted));
    }

    #[test]
    fn each_directory_is_answered_separately() {
        let mut store = store();
        store
            .record(Path::new("/work"), Trust::Trusted, false)
            .unwrap();
        assert_eq!(store.decision(Path::new("/other")), None);
    }
}
