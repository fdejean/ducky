//! Handing the draft to the user's own editor and taking it back.
//!
//! The escape hatch for everything the composer is not. Ducky's prompt box has
//! word movement and line kills; it does not have your keybindings, your syntax
//! highlighting, or your muscle memory, and it should not try to grow them.
//!
//! Unix only, like the rest of Ducky (see the `nix` dependency).

use anyhow::{Context, Result, bail};
use std::{
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
};

/// The editor the user has asked for, if they have asked for one.
///
/// `$VISUAL` before `$EDITOR`: the convention is that `$EDITOR` may be a line
/// editor for a dumb terminal, and `$VISUAL` is the full-screen one. Ducky is
/// already a full-screen program, so it wants the second.
pub(super) fn configured() -> Option<String> {
    chosen(|variable| std::env::var(variable).ok())
}

/// Split from [`configured`] so the choice can be tested without setting a real
/// environment variable: doing that races every other thread in the test binary
/// that reads one — which is why it is `unsafe` — and `temp_dir` below reads
/// `TMPDIR`.
fn chosen(lookup: impl Fn(&str) -> Option<String>) -> Option<String> {
    ["VISUAL", "EDITOR"].into_iter().find_map(|variable| {
        let value = lookup(variable)?.trim().to_owned();
        (!value.is_empty()).then_some(value)
    })
}

/// Write `draft` to a file, run `editor` on it, and return what came back.
///
/// The caller must have given the terminal back first: this hands stdin and
/// stdout to another full-screen program.
pub(super) fn edit(editor: &str, draft: &str) -> Result<String> {
    let path = scratch_path();
    write_private(&path, draft)
        .with_context(|| format!("preparing {} for the editor", path.display()))?;
    let status = run(editor, &path);
    let edited = fs::read_to_string(&path);
    // Best-effort: the draft is already read, and a leftover file in the temp
    // directory is not worth failing an edit over.
    let _ = fs::remove_file(&path);

    match status? {
        status if !status.success() => bail!(
            "{editor} exited with {}; the draft is unchanged",
            status
                .code()
                .map_or_else(|| "a signal".to_owned(), |code| code.to_string())
        ),
        // An editor that saves adds a trailing newline; the composer would draw
        // it as an empty last row, which is not what the user typed.
        _ => Ok(edited
            .context("reading the draft back")?
            .trim_end()
            .to_owned()),
    }
}

fn scratch_path() -> PathBuf {
    // A name nobody can guess, so that nobody can plant a symlink at it first.
    std::env::temp_dir().join(format!("ducky-prompt-{}.md", uuid::Uuid::new_v4()))
}

/// Create the file readable only by its owner, and only if it does not already
/// exist.
///
/// A prompt is the user's writing and may be about anything; on a shared box the
/// temp directory is not the place to leave it world-readable. `create_new` is
/// what makes the mode meaningful — setting permissions after the fact leaves a
/// window where the file exists and anyone can open it.
fn write_private(path: &Path, draft: &str) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(draft.as_bytes())?;
    file.flush()?;
    Ok(())
}

/// Run the editor through a shell, so that a `$VISUAL` carrying flags —
/// `code -w`, `emacsclient -c` — works as written.
///
/// The path goes in as an argument rather than being pasted into the command
/// string: a directory with a quote or a space in it must not be able to change
/// what runs.
fn run(editor: &str, path: &Path) -> Result<std::process::ExitStatus> {
    Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$@\""))
        .arg("sh") // $0, so the path lands in $@ rather than being eaten
        .arg(path)
        .status()
        .with_context(|| format!("running {editor}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The round trip, with a stand-in editor that a test can be sure of.
    #[test]
    fn what_the_editor_saves_is_what_comes_back() {
        let edited = edit("sed -i '1s/.*/rewritten/'", "original").unwrap();
        assert_eq!(edited, "rewritten");
    }

    #[test]
    fn the_draft_reaches_the_editor() {
        // `true` leaves the file alone, so this is what Ducky wrote.
        assert_eq!(edit("true", "fix the parser").unwrap(), "fix the parser");
    }

    /// Editors add a trailing newline on save; the composer would draw it as an
    /// empty row the user never typed.
    #[test]
    fn a_saved_trailing_newline_is_not_carried_back() {
        assert_eq!(edit("printf '\\n' >>", "one").unwrap(), "one");
    }

    /// An editor the user quit with an error has not agreed to anything, and its
    /// file is not a draft to adopt.
    #[test]
    fn a_failed_editor_is_an_error_rather_than_an_empty_draft() {
        let error = edit("false", "keep me").unwrap_err().to_string();
        assert!(error.contains("exited with 1"), "{error}");
    }

    /// The prompt may be about anything, and the temp directory is shared.
    #[test]
    fn the_scratch_file_is_private_to_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        let path = scratch_path();
        write_private(&path, "secret").unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        fs::remove_file(&path).unwrap();
        assert_eq!(mode, 0o600, "mode was {mode:o}");
    }

    #[test]
    fn an_existing_file_is_never_written_through() {
        let path = scratch_path();
        write_private(&path, "first").unwrap();
        let second = write_private(&path, "second");
        fs::remove_file(&path).unwrap();
        assert!(second.is_err(), "create_new must refuse an existing path");
    }

    /// `$VISUAL` wins because `$EDITOR` is allowed to be a line editor, and
    /// Ducky is asking for the full-screen one.
    #[test]
    fn visual_is_preferred_and_a_blank_is_not_a_choice() {
        fn with(visual: Option<&str>, editor: Option<&str>) -> Option<String> {
            chosen(|variable| match variable {
                "VISUAL" => visual.map(str::to_owned),
                "EDITOR" => editor.map(str::to_owned),
                _ => None,
            })
        }
        assert_eq!(with(Some("hx"), Some("vim")).as_deref(), Some("hx"));
        assert_eq!(with(None, Some("vim")).as_deref(), Some("vim"));
        assert_eq!(
            with(Some("  "), Some("vim")).as_deref(),
            Some("vim"),
            "a variable set to whitespace is unset, not an editor called ' '"
        );
        assert_eq!(with(None, None), None);
    }
}
