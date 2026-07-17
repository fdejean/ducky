//! One shape for changes that arrived in several.
//!
//! The providers do not describe an edit the same way, and they are not equally
//! informative — see [`FileChange`]. This is where that difference is resolved
//! into something a viewer can draw, and the resolution is deliberately lossy in
//! one direction only: what a provider did not say is left unsaid rather than
//! invented.
//!
//! In particular, a [`FileChange::Replacement`] — Claude's `Edit`, and all it
//! reports — carries no line numbers. Its hunk is drawn without them rather than
//! with numbers guessed from re-reading the file, because a wrong line number is
//! read as a fact and a missing one is read as a gap.

use crate::agent::event::{FileChange, FileEdit};

/// What one line of a hunk is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LineKind {
    Added,
    Removed,
    Context,
}

/// One line of a change, as it will be drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffLine {
    pub(crate) kind: LineKind,
    pub(crate) text: String,
    /// Where this line sits in the file, when that is known.
    ///
    /// `None` for a provider that reported a fragment without saying where it
    /// landed. Nothing downstream may fill this in.
    pub(crate) old: Option<usize>,
    pub(crate) new: Option<usize>,
}

/// A run of changed lines, with whatever context came with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hunk {
    /// The `@@ … @@` header a unified diff came with, if it came with one.
    pub(crate) header: Option<String>,
    pub(crate) lines: Vec<DiffLine>,
}

impl Hunk {
    pub(crate) fn added(&self) -> usize {
        self.count(LineKind::Added)
    }

    pub(crate) fn removed(&self) -> usize {
        self.count(LineKind::Removed)
    }

    fn count(&self, kind: LineKind) -> usize {
        self.lines.iter().filter(|line| line.kind == kind).count()
    }
}

/// Every change to one file, in the order the provider made them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffFile {
    pub(crate) path: String,
    pub(crate) hunks: Vec<Hunk>,
    /// Whether the whole file went.
    pub(crate) deleted: bool,
    /// Whether Ducky knows where these lines sit in the file.
    ///
    /// False for a provider that reports fragments. The viewer says so rather
    /// than drawing a gutter of numbers it made up.
    pub(crate) positioned: bool,
}

impl DiffFile {
    pub(crate) fn added(&self) -> usize {
        self.hunks.iter().map(Hunk::added).sum()
    }

    pub(crate) fn removed(&self) -> usize {
        self.hunks.iter().map(Hunk::removed).sum()
    }
}

/// A hunk as two columns: what was there, and what is there now.
///
/// Context sits on both sides. A run of removals is paired with the run of
/// additions that follows it, line for line, and the shorter side is padded with
/// nothing — which is what makes the two columns line up, and what makes a pure
/// insertion read as an insertion rather than as a replacement of the line that
/// happened to be next to it.
pub(crate) fn split_rows(hunk: &Hunk) -> Vec<(Option<&DiffLine>, Option<&DiffLine>)> {
    let mut rows = Vec::new();
    let mut index = 0;
    while index < hunk.lines.len() {
        if hunk.lines[index].kind == LineKind::Context {
            rows.push((Some(&hunk.lines[index]), Some(&hunk.lines[index])));
            index += 1;
            continue;
        }
        let removed_at = index;
        while index < hunk.lines.len() && hunk.lines[index].kind == LineKind::Removed {
            index += 1;
        }
        let added_at = index;
        while index < hunk.lines.len() && hunk.lines[index].kind == LineKind::Added {
            index += 1;
        }
        let removed = &hunk.lines[removed_at..added_at];
        let added = &hunk.lines[added_at..index];
        for row in 0..removed.len().max(added.len()) {
            rows.push((removed.get(row), added.get(row)));
        }
    }
    rows
}

/// Collect a turn's edits into one file list.
///
/// Edits to the same file fold together in the order they happened, because that
/// is the order they were applied: two `Edit`s to one file are two hunks of one
/// file, not two files.
pub(crate) fn collect(edits: &[&FileEdit]) -> Vec<DiffFile> {
    let mut files: Vec<DiffFile> = Vec::new();
    for edit in edits {
        let hunks = hunks_of(&edit.change);
        let deleted = matches!(edit.change, FileChange::Deleted);
        let positioned = matches!(edit.change, FileChange::Patch(_));
        match files.iter_mut().find(|file| file.path == edit.file) {
            Some(file) => {
                file.hunks.extend(hunks);
                file.deleted = deleted;
                // One unpositioned change is enough to make the file's gutter a
                // lie, so the file is only positioned if every change was.
                file.positioned &= positioned;
            }
            None => files.push(DiffFile {
                path: edit.file.clone(),
                hunks,
                deleted,
                positioned,
            }),
        }
    }
    files
}

fn hunks_of(change: &FileChange) -> Vec<Hunk> {
    match change {
        FileChange::Patch(diff) => parse_unified(diff),
        FileChange::Replacement { before, after } => vec![replacement_hunk(before, after)],
        FileChange::Written(contents) => vec![Hunk {
            header: None,
            lines: contents
                .lines()
                .enumerate()
                .map(|(index, text)| DiffLine {
                    kind: LineKind::Added,
                    text: text.to_owned(),
                    old: None,
                    new: Some(index + 1),
                })
                .collect(),
        }],
        FileChange::Deleted => Vec::new(),
    }
}

/// A fragment swapped for another, with no idea where either sat.
fn replacement_hunk(before: &str, after: &str) -> Hunk {
    let line = |kind: LineKind| {
        move |text: &str| DiffLine {
            kind,
            text: text.to_owned(),
            old: None,
            new: None,
        }
    };
    let mut lines: Vec<DiffLine> = Vec::new();
    if !before.is_empty() {
        lines.extend(before.lines().map(line(LineKind::Removed)));
    }
    if !after.is_empty() {
        lines.extend(after.lines().map(line(LineKind::Added)));
    }
    Hunk {
        header: None,
        lines,
    }
}

/// Parse a unified diff into hunks.
///
/// Only what Codex sends: `@@` headers, `+`, `-`, and a leading space for
/// context. Anything before the first `@@` is the file header and is dropped —
/// the path is already known, and repeating it inside the diff is noise.
fn parse_unified(diff: &str) -> Vec<Hunk> {
    let mut hunks: Vec<Hunk> = Vec::new();
    let (mut old, mut new) = (0usize, 0usize);
    for line in diff.lines() {
        if line.starts_with("@@") {
            let (from, to) = hunk_start(line);
            old = from;
            new = to;
            hunks.push(Hunk {
                header: Some(line.to_owned()),
                lines: Vec::new(),
            });
            continue;
        }
        // A `+++`/`---` header, or anything before the first hunk.
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        let Some(hunk) = hunks.last_mut() else {
            continue;
        };
        let (kind, text) = match line.split_at_checked(1) {
            Some(("+", rest)) => (LineKind::Added, rest),
            Some(("-", rest)) => (LineKind::Removed, rest),
            Some((" ", rest)) => (LineKind::Context, rest),
            // A bare empty line inside a hunk is a context line whose single
            // space the sender trimmed. Treating it as unknown would drop it.
            _ if line.is_empty() => (LineKind::Context, ""),
            _ => continue,
        };
        let (at_old, at_new) = match kind {
            LineKind::Added => {
                new += 1;
                (None, Some(new))
            }
            LineKind::Removed => {
                old += 1;
                (Some(old), None)
            }
            LineKind::Context => {
                old += 1;
                new += 1;
                (Some(old), Some(new))
            }
        };
        hunk.lines.push(DiffLine {
            kind,
            text: text.to_owned(),
            old: at_old,
            new: at_new,
        });
    }
    hunks
}

/// The two starting line numbers in `@@ -12,7 +12,9 @@`.
///
/// A header Ducky cannot read starts the hunk at line 1 rather than dropping it:
/// the lines are the point, and a wrong gutter beats a missing hunk.
fn hunk_start(header: &str) -> (usize, usize) {
    let number = |part: &str| {
        part.trim_start_matches(['-', '+'])
            .split(',')
            .next()
            .and_then(|value| value.parse::<usize>().ok())
    };
    let mut parts = header.split_whitespace().skip(1);
    let old = parts.next().and_then(number).unwrap_or(1);
    let new = parts.next().and_then(number).unwrap_or(1);
    // The numbers name the first line, and the walk counts before it reports.
    (old.saturating_sub(1), new.saturating_sub(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(file: &str, change: FileChange) -> FileEdit {
        FileEdit {
            file: file.to_owned(),
            change,
        }
    }

    #[test]
    fn a_unified_diff_becomes_hunks_that_know_their_lines() {
        let diff = "--- a/src/main.rs\n+++ b/src/main.rs\n\
                    @@ -10,3 +10,4 @@\n context\n-gone\n+new\n+also\n more\n";
        let hunks = parse_unified(diff);
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].header.as_deref(), Some("@@ -10,3 +10,4 @@"));
        assert_eq!(
            hunks[0]
                .lines
                .iter()
                .map(|line| (line.kind, line.text.as_str(), line.old, line.new))
                .collect::<Vec<_>>(),
            [
                (LineKind::Context, "context", Some(10), Some(10)),
                (LineKind::Removed, "gone", Some(11), None),
                (LineKind::Added, "new", None, Some(11)),
                (LineKind::Added, "also", None, Some(12)),
                (LineKind::Context, "more", Some(12), Some(13)),
            ]
        );
    }

    #[test]
    fn several_hunks_each_start_where_their_header_says() {
        let diff = "@@ -1,2 +1,2 @@\n-a\n+b\n@@ -50,2 +50,2 @@\n-c\n+d\n";
        let hunks = parse_unified(diff);
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].lines[0].old, Some(1));
        assert_eq!(hunks[1].lines[0].old, Some(50));
    }

    /// The file header names a path already known, and counting its `---`/`+++`
    /// as content would report two changed lines that do not exist.
    #[test]
    fn the_file_header_is_not_content() {
        let diff = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n";
        let hunks = parse_unified(diff);
        assert_eq!(hunks[0].added(), 1);
        assert_eq!(hunks[0].removed(), 1);
    }

    /// Claude reports a fragment and nothing about where it sits. The hunk has
    /// no gutter, and nothing downstream may invent one.
    #[test]
    fn a_replacement_has_no_line_numbers_because_claude_gave_none() {
        let files = collect(&[&edit(
            "src/main.rs",
            FileChange::Replacement {
                before: "fn old() {}".into(),
                after: "fn new() {}".into(),
            },
        )]);
        assert_eq!(files.len(), 1);
        assert!(!files[0].positioned, "and the viewer has to say so");
        let lines = &files[0].hunks[0].lines;
        assert_eq!(lines[0].kind, LineKind::Removed);
        assert_eq!(lines[1].kind, LineKind::Added);
        assert!(
            lines
                .iter()
                .all(|line| line.old.is_none() && line.new.is_none()),
            "no position was reported, so none is shown"
        );
    }

    #[test]
    fn an_insertion_reports_only_what_it_added() {
        let files = collect(&[&edit(
            "src/main.rs",
            FileChange::Replacement {
                before: String::new(),
                after: "added".into(),
            },
        )]);
        assert_eq!(files[0].added(), 1);
        assert_eq!(files[0].removed(), 0);
    }

    #[test]
    fn a_written_file_is_all_additions() {
        let files = collect(&[&edit(
            "new.rs",
            FileChange::Written("one\ntwo\nthree".into()),
        )]);
        assert_eq!(files[0].added(), 3);
        assert_eq!(files[0].removed(), 0);
        assert_eq!(files[0].hunks[0].lines[2].new, Some(3));
    }

    /// Two edits to one file are two hunks of one file. Listing the file twice
    /// would make a turn look like it touched more than it did.
    #[test]
    fn edits_to_one_file_fold_into_one_file() {
        let files = collect(&[
            &edit(
                "src/main.rs",
                FileChange::Replacement {
                    before: "a".into(),
                    after: "b".into(),
                },
            ),
            &edit(
                "src/main.rs",
                FileChange::Replacement {
                    before: "c".into(),
                    after: "d".into(),
                },
            ),
            &edit(
                "src/lib.rs",
                FileChange::Replacement {
                    before: "e".into(),
                    after: "f".into(),
                },
            ),
        ]);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].hunks.len(), 2, "both edits, in order");
        assert_eq!(files[0].added(), 2);
    }

    /// One fragment among real patches makes the file's gutter untrustworthy, so
    /// the whole file loses it rather than numbering some lines and not others.
    #[test]
    fn a_file_is_positioned_only_if_every_change_to_it_was() {
        let files = collect(&[
            &edit(
                "src/main.rs",
                FileChange::Patch("@@ -1 +1 @@\n-a\n+b".into()),
            ),
            &edit(
                "src/main.rs",
                FileChange::Replacement {
                    before: "c".into(),
                    after: "d".into(),
                },
            ),
        ]);
        assert!(!files[0].positioned);
    }

    fn split_shape(diff: &str) -> Vec<(Option<&'static str>, Option<&'static str>)> {
        // Leaked so the shape can be compared as plain strings; a test's memory
        // is the test binary's.
        let hunks = Box::leak(Box::new(parse_unified(diff)));
        split_rows(&hunks[0])
            .into_iter()
            .map(|(old, new)| {
                (
                    old.map(|line| line.text.as_str()),
                    new.map(|line| line.text.as_str()),
                )
            })
            .collect()
    }

    /// A replaced line sits opposite the line that replaced it.
    #[test]
    fn side_by_side_pairs_a_removal_with_its_replacement() {
        assert_eq!(
            split_shape("@@ -1,3 +1,3 @@\n before\n-old\n+new\n after\n"),
            [
                (Some("before"), Some("before")),
                (Some("old"), Some("new")),
                (Some("after"), Some("after")),
            ]
        );
    }

    /// An insertion has nothing on the left. Pairing it with whatever line came
    /// next would draw a replacement that never happened.
    #[test]
    fn side_by_side_leaves_the_old_side_empty_for_an_insertion() {
        assert_eq!(
            split_shape("@@ -1,1 +1,3 @@\n kept\n+one\n+two\n"),
            [
                (Some("kept"), Some("kept")),
                (None, Some("one")),
                (None, Some("two")),
            ]
        );
    }

    #[test]
    fn side_by_side_leaves_the_new_side_empty_for_a_deletion() {
        assert_eq!(
            split_shape("@@ -1,3 +1,1 @@\n kept\n-gone\n-also\n"),
            [
                (Some("kept"), Some("kept")),
                (Some("gone"), None),
                (Some("also"), None),
            ]
        );
    }

    /// Uneven runs still line up: three lines became one, and the two the change
    /// dropped have nothing opposite them.
    #[test]
    fn side_by_side_pads_the_shorter_run() {
        assert_eq!(
            split_shape("@@ -1,3 +1,1 @@\n-a\n-b\n-c\n+one\n"),
            [
                (Some("a"), Some("one")),
                (Some("b"), None),
                (Some("c"), None),
            ]
        );
    }

    #[test]
    fn a_deleted_file_says_so_and_has_nothing_to_show() {
        let files = collect(&[&edit("gone.rs", FileChange::Deleted)]);
        assert!(files[0].deleted);
        assert!(files[0].hunks.is_empty());
    }
}
