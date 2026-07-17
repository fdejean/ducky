//! What the diff viewer is looking at, and what a keypress means to it.
//!
//! Split from the drawing for the same reason [`crate::ui::picker`] is: the
//! interaction is the part worth testing, and a test cannot have a terminal.

use super::model::DiffFile;
use std::collections::BTreeSet;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Pane {
    Tree,
    Diff,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum View {
    Unified,
    Split,
}

/// One row of the file tree, flattened for drawing and for selection.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Row {
    Folder {
        path: String,
        label: String,
        depth: usize,
        collapsed: bool,
    },
    File {
        /// Into [`Diff::files`].
        index: usize,
        label: String,
        depth: usize,
    },
}

pub(crate) struct Diff {
    pub(crate) files: Vec<DiffFile>,
    /// Which row of the tree is selected. Indexes [`Diff::rows`].
    pub(crate) row: usize,
    /// Which hunk of the selected file is selected.
    pub(crate) hunk: usize,
    pub(crate) pane: Pane,
    pub(crate) view: View,
    pub(crate) wrap: bool,
    pub(crate) tree: bool,
    /// Every file as one continuous patch, with no tree and no selection.
    pub(crate) single: bool,
    pub(crate) help: bool,
    /// Folders the user has closed.
    collapsed: BTreeSet<String>,
    /// Files the user has closed.
    folded: BTreeSet<String>,
    pub(crate) scroll: u16,
}

impl Diff {
    pub(crate) fn new(files: Vec<DiffFile>) -> Self {
        Self {
            files,
            row: 0,
            hunk: 0,
            pane: Pane::Diff,
            view: View::Unified,
            wrap: false,
            tree: true,
            single: false,
            help: false,
            collapsed: BTreeSet::new(),
            folded: BTreeSet::new(),
            scroll: 0,
        }
    }

    /// The tree, flattened: a folder for every directory that holds a changed
    /// file, and the files under it. Folders the user closed hide their contents.
    ///
    /// Rebuilt per frame rather than cached. The list is the length of what one
    /// turn touched, and a cache is a second thing to keep true.
    pub(crate) fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut open: Vec<String> = Vec::new();
        for (index, file) in self.files.iter().enumerate() {
            let parts = file.path.split('/').collect::<Vec<_>>();
            let (folders, name) = parts.split_at(parts.len() - 1);

            // Close folders this file is not in, and open the ones it is.
            let shared = open
                .iter()
                .zip(folders.iter())
                .take_while(|(a, b)| a.as_str() == **b)
                .count();
            open.truncate(shared);
            for folder in &folders[shared..] {
                open.push((*folder).to_owned());
                let path = open.join("/");
                let collapsed = self.collapsed.contains(&path);
                // `open` tracks the real tree whatever is closed, but a folder
                // whose *ancestor* is closed is not drawn — closing `src` has to
                // hide `src/ui`, not just the files in it.
                if self.hidden(&folders[..open.len() - 1]) {
                    continue;
                }
                rows.push(Row::Folder {
                    label: (*folder).to_owned(),
                    depth: open.len() - 1,
                    collapsed,
                    path,
                });
            }
            // Inside a closed folder — or any closed ancestor of one.
            if self.hidden(folders) {
                continue;
            }
            rows.push(Row::File {
                index,
                label: name[0].to_owned(),
                depth: folders.len(),
            });
        }
        rows
    }

    fn hidden(&self, folders: &[&str]) -> bool {
        (1..=folders.len()).any(|depth| self.collapsed.contains(&folders[..depth].join("/")))
    }

    /// The file the diff pane is showing, if a file is selected.
    pub(crate) fn selected(&self) -> Option<&DiffFile> {
        match self.rows().get(self.row)? {
            Row::File { index, .. } => self.files.get(*index),
            Row::Folder { .. } => None,
        }
    }

    pub(crate) fn folded(&self, path: &str) -> bool {
        self.folded.contains(path)
    }

    /// Move to the next or previous *file*, stepping over folders.
    ///
    /// `n`/`p` mean files: a folder is scenery, and stopping on one would make
    /// the key mean "sometimes move, sometimes not".
    pub(crate) fn step_file(&mut self, delta: isize) {
        let rows = self.rows();
        let files = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| matches!(row, Row::File { .. }))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        if files.is_empty() {
            return;
        }
        // From a file, move by one and wrap. From a folder, there is no "one
        // along" to count from: go to the nearest file the way the key points.
        let next = match files.iter().position(|index| *index == self.row) {
            Some(current) => (current as isize + delta).rem_euclid(files.len() as isize) as usize,
            None if delta > 0 => files
                .iter()
                .position(|index| *index > self.row)
                .unwrap_or(0),
            None => files
                .iter()
                .rposition(|index| *index < self.row)
                .unwrap_or(files.len() - 1),
        };
        self.row = files[next];
        self.hunk = 0;
        self.scroll = 0;
    }

    /// Move within the tree, folders included: this is the tree's own cursor.
    pub(crate) fn step_row(&mut self, delta: isize) {
        let rows = self.rows().len();
        if rows == 0 {
            return;
        }
        let next = (self.row as isize + delta).clamp(0, rows as isize - 1);
        self.row = next as usize;
        self.hunk = 0;
        self.scroll = 0;
    }

    /// Move to the next or previous hunk, running on into the next file rather
    /// than stopping at its end: `]` means "the next change", and the file it is
    /// in is not something the reader is tracking.
    pub(crate) fn step_hunk(&mut self, delta: isize) {
        let Some(file) = self.selected() else {
            self.step_file(delta);
            return;
        };
        let count = file.hunks.len();
        let next = self.hunk as isize + delta;
        if next >= 0 && (next as usize) < count {
            self.hunk = next as usize;
            return;
        }
        self.step_file(delta);
        // Coming backwards into a file lands on its last hunk, not its first.
        if delta < 0
            && let Some(file) = self.selected()
        {
            self.hunk = file.hunks.len().saturating_sub(1);
        }
    }

    pub(crate) fn toggle_row(&mut self) {
        match self.rows().get(self.row).cloned() {
            Some(Row::Folder { path, .. }) => {
                if !self.collapsed.remove(&path) {
                    self.collapsed.insert(path);
                }
            }
            Some(Row::File { index, .. }) => {
                let path = self.files[index].path.clone();
                if !self.folded.remove(&path) {
                    self.folded.insert(path);
                }
            }
            None => {}
        }
    }

    /// Right on a closed thing opens it; left on an open one closes it. Left on
    /// something already closed goes out to its folder, which is what a tree
    /// does everywhere else.
    pub(crate) fn expand(&mut self, open: bool) {
        match self.rows().get(self.row).cloned() {
            Some(Row::Folder { collapsed, .. }) => {
                if open == collapsed {
                    self.toggle_row();
                } else if !open {
                    self.step_row(-1);
                }
            }
            Some(Row::File { index, .. }) => {
                let path = self.files[index].path.clone();
                if open == self.folded(&path) {
                    self.toggle_row();
                } else if !open {
                    self.step_row(-1);
                }
            }
            None => {}
        }
    }

    pub(crate) fn expand_all(&mut self) {
        self.collapsed.clear();
        self.folded.clear();
    }

    pub(crate) fn toggle_pane(&mut self) {
        self.pane = match self.pane {
            Pane::Tree => Pane::Diff,
            Pane::Diff => Pane::Tree,
        };
    }

    pub(crate) fn toggle_view(&mut self) {
        self.view = match self.view {
            View::Unified => View::Split,
            View::Split => View::Unified,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::event::{FileChange, FileEdit};
    use crate::ui::diff::model::collect;

    fn diff(paths: &[&str]) -> Diff {
        let edits = paths
            .iter()
            .map(|path| FileEdit {
                file: (*path).to_owned(),
                change: FileChange::Patch("@@ -1 +1 @@\n-a\n+b".into()),
            })
            .collect::<Vec<_>>();
        Diff::new(collect(&edits.iter().collect::<Vec<_>>()))
    }

    fn labels(diff: &Diff) -> Vec<String> {
        diff.rows()
            .iter()
            .map(|row| match row {
                Row::Folder {
                    label,
                    depth,
                    collapsed,
                    ..
                } => format!(
                    "{}{} {label}/",
                    "  ".repeat(*depth),
                    if *collapsed { "▸" } else { "▾" }
                ),
                Row::File { label, depth, .. } => format!("{}{label}", "  ".repeat(*depth)),
            })
            .collect()
    }

    #[test]
    fn the_tree_is_the_folders_the_changed_files_are_in() {
        let diff = diff(&["src/ui/mod.rs", "src/ui/diff.rs", "README.md"]);
        assert_eq!(
            labels(&diff),
            [
                "▾ src/",
                "  ▾ ui/",
                "    mod.rs",
                "    diff.rs",
                "README.md"
            ]
        );
    }

    #[test]
    fn a_closed_folder_hides_what_is_under_it() {
        let mut diff = diff(&["src/ui/mod.rs", "README.md"]);
        diff.row = 0; // src/
        diff.toggle_row();
        assert_eq!(
            labels(&diff),
            ["▸ src/", "README.md"],
            "the folder stays, its contents go"
        );
    }

    /// A folder closed above hides a file several levels down, not just its own
    /// children.
    #[test]
    fn closing_a_folder_hides_its_grandchildren() {
        let mut diff = diff(&["a/b/c/deep.rs"]);
        diff.row = 0; // a/
        diff.toggle_row();
        assert_eq!(labels(&diff), ["▸ a/"]);
    }

    /// `n` means "the next file". Stopping on a folder would make it mean
    /// "sometimes the next file, sometimes a heading".
    #[test]
    fn stepping_files_skips_the_folders() {
        let mut diff = diff(&["src/ui/mod.rs", "README.md"]);
        diff.step_file(1);
        assert!(matches!(diff.selected(), Some(file) if file.path == "src/ui/mod.rs"));
        diff.step_file(1);
        assert!(matches!(diff.selected(), Some(file) if file.path == "README.md"));
        diff.step_file(1);
        assert!(
            matches!(diff.selected(), Some(file) if file.path == "src/ui/mod.rs"),
            "and wraps rather than stopping dead at the end"
        );
    }

    /// `]` means "the next change", and which file it is in is not something the
    /// reader is keeping track of.
    #[test]
    fn stepping_hunks_runs_on_into_the_next_file() {
        let edits = [
            FileEdit {
                file: "a.rs".into(),
                change: FileChange::Patch("@@ -1 +1 @@\n-a\n+b\n@@ -9 +9 @@\n-c\n+d".into()),
            },
            FileEdit {
                file: "b.rs".into(),
                change: FileChange::Patch("@@ -1 +1 @@\n-e\n+f".into()),
            },
        ];
        let mut diff = Diff::new(collect(&edits.iter().collect::<Vec<_>>()));
        // Nothing is nested here, so the first row is already the first file.
        assert!(matches!(diff.selected(), Some(file) if file.path == "a.rs"));
        diff.step_hunk(1);
        assert_eq!(diff.hunk, 1, "the file's second hunk");
        diff.step_hunk(1);
        assert!(matches!(diff.selected(), Some(file) if file.path == "b.rs"));
        assert_eq!(diff.hunk, 0, "and the next file's first");
    }

    /// Coming backwards into a file lands on its end, which is where the reader
    /// was heading.
    #[test]
    fn stepping_back_into_a_file_lands_on_its_last_hunk() {
        let edits = [
            FileEdit {
                file: "a.rs".into(),
                change: FileChange::Patch("@@ -1 +1 @@\n-a\n+b\n@@ -9 +9 @@\n-c\n+d".into()),
            },
            FileEdit {
                file: "b.rs".into(),
                change: FileChange::Patch("@@ -1 +1 @@\n-e\n+f".into()),
            },
        ];
        let mut diff = Diff::new(collect(&edits.iter().collect::<Vec<_>>()));
        diff.step_file(1); // on to b.rs
        assert!(matches!(diff.selected(), Some(file) if file.path == "b.rs"));
        diff.step_hunk(-1);
        assert!(matches!(diff.selected(), Some(file) if file.path == "a.rs"));
        assert_eq!(diff.hunk, 1, "its last hunk, not its first");
    }

    #[test]
    fn expand_all_opens_everything_the_user_closed() {
        let mut diff = diff(&["src/ui/mod.rs"]);
        diff.row = 0;
        diff.toggle_row();
        assert_eq!(labels(&diff).len(), 1);
        diff.expand_all();
        assert_eq!(labels(&diff).len(), 3);
    }
}
