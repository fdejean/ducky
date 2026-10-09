//! Forward explicit workspace consent to native CLIs without changing tool approval.

use super::WorkspaceConsent;
use crate::provider::ProviderId;
use std::path::Path;

/// Provider-supported invocation overrides. Claude has no trust-only flag.
pub fn args(provider: ProviderId, consent: &WorkspaceConsent) -> Vec<String> {
    match provider {
        ProviderId::Claude | ProviderId::OpenCode | ProviderId::Cursor => Vec::new(),
        ProviderId::Codex => vec![
            "-c".into(),
            format!(
                "projects.{}.trust_level=\"trusted\"",
                toml::Value::String(consent.directory().to_string_lossy().into_owned())
            ),
        ],
        ProviderId::Mistral => vec!["--trust".into()],
    }
}

/// Recognize only Claude's installed startup workspace guard, never a tool
/// permission or model question. The caller supplies visible text from its VT
/// parser, invokes this only during startup, and sends the response at most once.
pub fn response(consent: &WorkspaceConsent, cwd: &Path, visible: &str) -> Option<&'static [u8]> {
    if !consent.matches(cwd)
        || !visible.contains("Accessing workspace:")
        || !visible.contains("Is this a project you created or one you trust?")
        || !visible.contains("Yes, I trust this folder")
        || !visible.contains("Enter to confirm")
    {
        return None;
    }
    // Installed 2.1.294 presents unnumbered No (focused), then Yes. Require
    // that exact initial selection; changed layouts stay manual.
    let no = visible.find("❯ No, exit")?;
    let yes = visible.find("Yes, I trust this folder")?;
    if no >= yes {
        return None;
    }
    let directory = consent.directory().to_str()?;
    // Require the actual workspace as a whole path, never a prefix of another
    // directory. Long/wrapped or changed dialogs fall back to manual consent.
    let has_directory = visible.lines().any(|line| {
        let line = line.trim().trim_matches('│').trim();
        line == directory
            || line
                .strip_prefix("Accessing workspace:")
                .is_some_and(|path| path.trim() == directory)
    });
    has_directory.then_some(b"\x1b[B\r")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trust::{Trust, TrustStore};

    #[test]
    fn consent_needs_the_new_disclosure_and_never_covers_another_directory() {
        let temp = tempfile::tempdir().unwrap();
        let child = temp.path().join("child");
        std::fs::create_dir(&child).unwrap();
        let mut store = TrustStore::default();
        store.record(temp.path(), Trust::Trusted, false).unwrap();
        assert!(store.workspace_consent(temp.path()).is_none());
        store
            .record_workspace(temp.path(), Trust::Trusted, false)
            .unwrap();
        let consent = store.workspace_consent(temp.path()).unwrap();
        let guard = format!(
            "Accessing workspace:\n{}\nQuick safety check: Is this a project you created or one you trust?\n❯ No, exit\n  Yes, I trust this folder\nEnter to confirm · Esc to cancel",
            temp.path().display()
        );
        assert_eq!(
            response(&consent, temp.path(), &guard),
            Some(b"\x1b[B\r".as_slice())
        );
        assert!(response(&consent, &child, &guard).is_none());
        assert!(
            response(
                &consent,
                temp.path(),
                &guard.replace("❯ No, exit", "1. No, exit")
            )
            .is_none()
        );
        assert!(
            response(
                &consent,
                temp.path(),
                &guard.replace(
                    &temp.path().display().to_string(),
                    &child.display().to_string()
                )
            )
            .is_none()
        );
        assert!(response(&consent, temp.path(), "Do you want to run Bash?").is_none());
        assert!(
            response(
                &consent,
                temp.path(),
                &guard.replace("Yes, I trust this folder", "Yes, bypass permissions")
            )
            .is_none()
        );
        assert!(args(ProviderId::Claude, &consent).is_empty());
        assert_eq!(args(ProviderId::Mistral, &consent), vec!["--trust"]);
        let overrides = args(ProviderId::Codex, &consent);
        let value: toml::Table = toml::from_str(&overrides[1]).unwrap();
        assert_eq!(
            value["projects"][temp.path().to_str().unwrap()]["trust_level"].as_str(),
            Some("trusted")
        );
    }
}
