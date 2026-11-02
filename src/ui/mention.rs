//! `@`-mentions: naming a file in the prompt, and knowing it is really there.
//!
//! Two things happen here. The first is completion: `@` opens a fuzzy search
//! over the repository's files, and picking one writes a real path into the
//! draft. The second is the part that earns it — a mention is only *drawn* as a
//! mention when the file it names exists, so a typo stops looking like a path
//! before the prompt is sent. Today that mistake costs a whole turn to find out
//! about, because the agent is the one who discovers the file isn't there.
//!
//! A resolved mention is ordinary text in the draft, exactly as a paste chip is
//! (see [`super::paste`]) — the caret, selection, undo and wrapping need to know
//! nothing about it, and nothing has to be expanded on the way out. The path
//! *is* the context: every provider Ducky drives can read a file it is given the
//! name of, and inlining the bytes here would only duplicate, less well, what
//! their own read tools already do.

use super::*;
use std::{
    collections::VecDeque,
    path::Path,
    process::{Command, Stdio},
};

/// How many paths the index holds. A monorepo is allowed to be enormous; the
/// composer's memory is not.
const INDEX_LIMIT: usize = 20_000;

/// How many matches the popup offers. It shows five and scrolls; past this many
/// the ranking has stopped meaning anything anyway.
const MATCH_LIMIT: usize = 50;

/// Directories a walk skips when there is no `.gitignore` to go on. Not a
/// complete list and cannot be — it is the fallback for a directory git does not
/// track, where the alternative is walking a `node_modules` for a minute.
const SKIPPED: &[&str] = &[
    "target",
    "node_modules",
    "vendor",
    "dist",
    "build",
    "__pycache__",
    "venv",
];

/// The `@`-token the caret sits at the end of: where it starts, and what has
/// been typed into it so far.
///
/// The `@` has to open a word. `flocoding@proton.me` is an address and
/// `user@host` is a login — neither is a file, and a composer that popped a file
/// list into the middle of one would be wrong more often than it was right.
///
/// The caret has to be at the token's end, which is where someone completing a
/// path actually is. Completing from the middle raises a question with no good
/// answer — whether the tail is part of the query or part of the result — and
/// every answer to it surprises somebody.
pub(super) fn mention_at(input: &str, cursor: usize) -> Option<(usize, String)> {
    let characters = input.chars().collect::<Vec<_>>();
    if cursor > characters.len() {
        return None;
    }
    // The first character after the whitespace behind the caret. If that is not
    // the `@`, the caret is not in a mention — which is also what rules out the
    // address and the login, since neither has whitespace in front of its `@`.
    let start = characters[..cursor]
        .iter()
        .rposition(|character| character.is_whitespace())
        .map_or(0, |index| index + 1);
    if characters.get(start) != Some(&'@') {
        return None;
    }
    if characters.get(cursor).is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    Some((start, characters[start + 1..cursor].iter().collect()))
}

/// The files of the directory the session is working in, relative to it.
pub(super) fn index(cwd: &Path) -> Vec<String> {
    tracked(cwd).unwrap_or_else(|| walk(cwd))
}

/// What git already knows: everything tracked, plus everything untracked that
/// `.gitignore` does not exclude.
///
/// Asking git rather than walking ourselves is not a shortcut. It is the only
/// way to get `.gitignore` right without reimplementing it, and the set it
/// returns — tracked, plus new files not ignored — is what a person means when
/// they say "the files in this repo". `git ls-files` prints paths relative to
/// the directory it runs in, which is the directory the mention is relative to.
fn tracked(cwd: &Path) -> Option<Vec<String>> {
    let output = Command::new("git")
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .current_dir(cwd)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    // NUL-separated: a path may contain anything but a NUL, and git quotes the
    // exotic ones when it is not asked for `-z`.
    Some(
        String::from_utf8_lossy(&output.stdout)
            .split('\0')
            .filter(|path| !path.is_empty())
            .take(INDEX_LIMIT)
            .map(str::to_owned)
            .collect(),
    )
}

/// A bounded walk, for a directory git does not track.
///
/// Breadth-first, so that when the cap is hit what survives is the shallow files
/// — which are the ones somebody is most likely to be reaching for.
fn walk(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut queue = VecDeque::from([root.to_path_buf()]);
    while let Some(directory) = queue.pop_front() {
        if found.len() >= INDEX_LIMIT {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue; // unreadable is not fatal: it is one directory, not the walk
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with('.') || SKIPPED.contains(&name) {
                continue;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => queue.push_back(path),
                Ok(kind) if kind.is_file() => {
                    if let Some(relative) = path.strip_prefix(root).ok().and_then(Path::to_str) {
                        found.push(relative.to_owned());
                    }
                }
                _ => {}
            }
        }
    }
    found
}

/// How well `path` answers `query`, or `None` if it does not answer it at all.
///
/// A subsequence match — the query's characters in order, gaps allowed, which is
/// what lets `srmn` find `src/main.rs`. The score is what makes the ranking
/// useful, and it rewards the four things that separate the path someone meant
/// from the twenty others that merely contain the same letters: characters that
/// land in the file's own name rather than its directory, characters that run
/// together, characters that start a word, and short paths over long ones.
///
/// Greedy and leftmost, so it can be wrong where a later match would have scored
/// better. Being right costs a full alignment over every path on every
/// keystroke; this is a completion list, and it is re-sorted the moment the next
/// character narrows it.
pub(super) fn score(query: &str, path: &str) -> Option<i32> {
    let needle = query.to_lowercase().chars().collect::<Vec<_>>();
    let haystack = path.to_lowercase().chars().collect::<Vec<_>>();
    // Where the file's own name starts. Everything before it is a directory,
    // and people type the name far more often than the path to it.
    let name = haystack
        .iter()
        .rposition(|character| *character == '/')
        .map_or(0, |slash| slash + 1);
    let mut score = 0;
    let mut from = 0;
    let mut previous: Option<usize> = None;
    for character in needle {
        let at = haystack[from..]
            .iter()
            .position(|candidate| *candidate == character)?
            + from;
        score += 1;
        if at >= name {
            score += 4;
        }
        match previous {
            Some(last) if at == last + 1 => score += 8,
            // A gap is the query wandering. Capped: the difference between
            // skipping four characters and forty says nothing more.
            Some(last) => score -= (at - last - 1).min(4) as i32,
            None => {}
        }
        if at == 0 || matches!(haystack.get(at - 1), Some('/' | '_' | '-' | '.')) {
            score += 6;
        }
        previous = Some(at);
        from = at + 1;
    }
    // Among paths that match equally well, the shorter one is nearly always the
    // one meant. This also gives an empty query — a bare `@` — a useful order to
    // open in, since every path matches it with a score of zero.
    Some(score - haystack.len() as i32 / 8)
}

/// The best matches for `query`, best first.
pub(super) fn matches(paths: &[String], query: &str) -> Vec<String> {
    let mut ranked = paths
        .iter()
        .filter_map(|path| score(query, path).map(|score| (score, path)))
        .collect::<Vec<_>>();
    // By score, then by path, so that equal scores order predictably rather than
    // by however the index happened to be built.
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    ranked
        .into_iter()
        .take(MATCH_LIMIT)
        .map(|(_, path)| path.clone())
        .collect()
}

impl<'a> App<'a> {
    /// Rebuild the file index, which is what a mention is completed against.
    ///
    /// Called when the `@` is typed, so the list is always as fresh as the
    /// moment it was asked for — a file written by the last turn is in it. This
    /// shells out to git and blocks the frame to do it; that is affordable at
    /// once per mention and would not be at once per keystroke, which is the
    /// reason the index exists at all rather than the search going to disk.
    pub(super) fn index_files(&mut self) {
        self.files = index(&self.cwd);
    }

    /// The files matching the mention being typed, as completions.
    pub(super) fn mention_suggestions(&self, start: usize, query: &str) -> Completions {
        Completions {
            kind: Completing::Files,
            // The whole token, `@` and all: what replaces it is a whole mention.
            span: (start, self.cursor),
            items: matches(&self.files, query)
                .into_iter()
                .map(|path| Suggestion {
                    description: description(&self.cwd, &path),
                    value: format!("@{path}"),
                })
                .collect(),
        }
    }

    /// Whether the mention being typed already names a file that exists.
    ///
    /// The counterpart of [`App::is_complete_command`], and the rule is the
    /// same: something typed in full is finished, and Enter sends it rather
    /// than completing it into something else. Without this, someone who typed
    /// a whole path and pressed Enter would have it silently swapped for
    /// whatever the fuzzy search happened to rank first.
    ///
    /// The user can already see the answer. A mention that resolves is drawn as
    /// one, so the style says what Enter is about to do.
    pub(super) fn mention_completed(&self) -> bool {
        mention_at(&self.input, self.cursor)
            .is_some_and(|(_, query)| !query.is_empty() && self.cwd.join(&query).exists())
    }

    /// The `@`-mentions in `text` that name a file that is really there.
    ///
    /// Checked against the filesystem rather than against the index, because the
    /// index answers a different question — "what could be completed" — and it
    /// is only built when an `@` is typed. A path that arrived by paste, by
    /// recall, or from the editor has never been near it, and a file created
    /// since would be missing from it. A `stat` per mention per redraw is
    /// cheaper than either mistake.
    pub(super) fn mention_ranges(&self, text: &str) -> Vec<(usize, usize)> {
        let characters = text.chars().collect::<Vec<_>>();
        let mut ranges = Vec::new();
        let mut index = 0;
        while index < characters.len() {
            let opens =
                characters[index] == '@' && (index == 0 || characters[index - 1].is_whitespace());
            if !opens {
                index += 1;
                continue;
            }
            let end = characters[index..]
                .iter()
                .position(|character| character.is_whitespace())
                .map_or(characters.len(), |offset| index + offset);
            let path = characters[index + 1..end].iter().collect::<String>();
            if !path.is_empty() && self.cwd.join(&path).exists() {
                ranges.push((index, end));
            }
            index = end.max(index + 1);
        }
        ranges
    }
}

/// What a path is, in the one line the popup has for it: the directory it sits
/// in, since the name is already the thing being matched and repeating it here
/// would spend the row saying nothing.
fn description(cwd: &Path, path: &str) -> String {
    if cwd.join(path).is_dir() {
        return "directory".into();
    }
    match path.rfind('/') {
        Some(slash) => format!("in {}", &path[..slash]),
        None => "here".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn fixture() -> (tempfile::TempDir, Orchestrator) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open_at(temp.path().join("test.db")).unwrap();
        let orchestrator = Orchestrator::with_store(crate::Config::default(), true, store)
            .with_usage_database(temp.path().join("usage.db"))
            .without_native_usage();
        (temp, orchestrator)
    }

    /// A draft with `|` where the caret is, as the composer's own tests write it.
    fn at(draft: &str) -> Option<(usize, String)> {
        let cursor = draft
            .chars()
            .position(|c| c == '|')
            .expect("mark the caret");
        mention_at(&draft.replace('|', ""), cursor)
    }

    #[test]
    fn an_at_sign_opening_a_word_starts_a_mention() {
        assert_eq!(at("@|"), Some((0, String::new())));
        assert_eq!(at("@src/ma|"), Some((0, "src/ma".into())));
        assert_eq!(at("edit @src/ma|"), Some((5, "src/ma".into())));
        assert_eq!(at("edit\n@ma|"), Some((5, "ma".into())));
    }

    /// The mistake that would make the feature a nuisance: every address in
    /// every prompt popping a file list.
    #[test]
    fn an_at_sign_inside_a_word_is_not_a_mention() {
        assert!(at("flocoding@proton.me|").is_none());
        assert!(at("user@host|").is_none());
        assert!(at("deploy to root@server|").is_none());
    }

    #[test]
    fn a_mention_completes_only_from_its_end() {
        assert!(at("@src|/main.rs").is_none(), "the caret is mid-path");
        assert_eq!(
            at("@src/main.rs| and fix it"),
            Some((0, "src/main.rs".into())),
            "the end of the token is the end, whatever follows it"
        );
    }

    #[test]
    fn ordinary_prose_is_not_a_mention() {
        assert!(at("fix the parser|").is_none());
        assert!(at("|").is_none());
        assert!(at("/model|").is_none(), "a command is the other popup");
    }

    /// The point of fuzzy matching: initials find the file.
    #[test]
    fn a_query_finds_the_path_it_abbreviates() {
        let paths = vec!["src/main.rs".to_string(), "docs/user-stories.md".into()];
        assert_eq!(matches(&paths, "srmn"), vec!["src/main.rs"]);
        assert_eq!(matches(&paths, "us"), vec!["docs/user-stories.md"]);
    }

    #[test]
    fn a_query_that_matches_nothing_offers_nothing() {
        let paths = vec!["src/main.rs".to_string()];
        assert!(matches(&paths, "zzz").is_empty());
    }

    /// Typing the file's name has to find the file with that name, not the one
    /// that merely contains the letters somewhere.
    #[test]
    fn the_files_own_name_beats_its_directory() {
        let paths = vec!["main/src/other.rs".to_string(), "src/main.rs".into()];
        assert_eq!(matches(&paths, "main")[0], "src/main.rs");
    }

    #[test]
    fn a_shorter_path_wins_a_tie() {
        let paths = vec![
            "a/very/deep/nested/place/config.rs".to_string(),
            "config.rs".into(),
        ];
        assert_eq!(matches(&paths, "config")[0], "config.rs");
    }

    /// A bare `@` has to open on something, or the popup teaches nobody that it
    /// is there.
    #[test]
    fn an_empty_query_offers_every_file() {
        let paths = vec!["src/main.rs".to_string(), "README.md".into()];
        assert_eq!(matches(&paths, "").len(), 2);
    }

    #[test]
    fn the_walk_finds_files_and_skips_the_noise() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join("src/main.rs"), "").unwrap();
        std::fs::write(root.join("README.md"), "").unwrap();
        std::fs::write(root.join("target/debug/huge"), "").unwrap();
        std::fs::write(root.join(".git/config"), "").unwrap();

        let mut found = walk(root);
        found.sort();
        assert_eq!(found, vec!["README.md", "src/main.rs"]);
    }

    /// The whole point of styling a mention: a path that is not there does not
    /// get to look like one.
    #[test]
    fn only_a_file_that_exists_is_drawn_as_a_mention() {
        let (_temp, orchestrator) = fixture();
        let work = tempfile::tempdir().unwrap();
        std::fs::write(work.path().join("real.rs"), "").unwrap();
        let app = App::new(&orchestrator, work.path().to_path_buf());

        assert_eq!(app.mention_ranges("fix @real.rs now"), vec![(4, 12)]);
        assert!(
            app.mention_ranges("fix @typo.rs now").is_empty(),
            "a path that is not there is prose, and the user can see it is"
        );
        assert!(
            app.mention_ranges("mail flocoding@proton.me").is_empty(),
            "and an address is never a file"
        );
    }

    /// An `App` working in a directory holding `paths`, indexed and ready to
    /// complete against.
    fn work(paths: &[&str]) -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        for path in paths {
            let file = temp.path().join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        temp
    }

    /// The whole reason the popup had to learn about spans: a mention lives in
    /// the middle of a sentence, and the sentence has to survive it.
    #[test]
    fn completing_a_mention_leaves_the_rest_of_the_sentence_alone() {
        let (_temp, orchestrator) = fixture();
        let work = work(&["src/main.rs"]);
        let mut app = App::new(&orchestrator, work.path().to_path_buf());
        app.index_files();

        app.input = "edit @srmn and fix it".into();
        app.cursor = "edit @srmn".chars().count();
        let completions = app.completions();
        assert_eq!(completions.items[0].value, "@src/main.rs");

        app.apply_completion(&completions);
        assert_eq!(
            app.input, "edit @src/main.rs and fix it",
            "the space that was already there is not doubled"
        );
        assert_eq!(app.cursor, "edit @src/main.rs".chars().count());
    }

    #[test]
    fn completing_a_mention_at_the_end_types_the_space_too() {
        let (_temp, orchestrator) = fixture();
        let work = work(&["src/main.rs"]);
        let mut app = App::new(&orchestrator, work.path().to_path_buf());
        app.index_files();

        app.input = "edit @srmn".into();
        app.cursor = app.input.chars().count();
        let completions = app.completions();
        app.apply_completion(&completions);
        assert_eq!(app.input, "edit @src/main.rs ");
        assert_eq!(app.cursor, app.input.chars().count());
    }

    /// Taking a completion is one thing the user did.
    #[test]
    fn one_undo_takes_a_completion_back() {
        let (_temp, orchestrator) = fixture();
        let work = work(&["src/main.rs"]);
        let mut app = App::new(&orchestrator, work.path().to_path_buf());
        app.index_files();

        app.input = "edit @srmn".into();
        app.cursor = app.input.chars().count();
        let completions = app.completions();
        app.apply_completion(&completions);
        app.undo();
        assert_eq!(app.input, "edit @srmn");
    }

    /// The prompt travels as text, so a mention has to be a path the provider
    /// can actually open — not a placeholder needing expansion on the way out.
    #[test]
    fn a_completed_mention_is_a_real_path() {
        let (_temp, orchestrator) = fixture();
        let work = work(&["src/main.rs"]);
        let mut app = App::new(&orchestrator, work.path().to_path_buf());
        app.index_files();

        app.input = "@srmn".into();
        app.cursor = app.input.chars().count();
        let completions = app.completions();
        app.apply_completion(&completions);

        assert_eq!(app.expand_pastes(&app.input), "@src/main.rs ");
        assert!(work.path().join("src/main.rs").exists());
        assert_eq!(
            app.mention_ranges(&app.input),
            vec![(0, 12)],
            "and it is drawn as one, because it is really there"
        );
    }

    /// Enter must never swap a path the user typed in full for whatever the
    /// search ranked first.
    #[test]
    fn enter_sends_a_path_already_typed_in_full_and_completes_a_partial_one() {
        let (_temp, orchestrator) = fixture();
        let work = work(&["src/main.rs"]);
        let mut app = App::new(&orchestrator, work.path().to_path_buf());
        app.index_files();

        app.input = "edit @src/main.rs".into();
        app.cursor = app.input.chars().count();
        assert!(app.mention_completed());
        assert!(
            !app.enter_completes(&app.completions()),
            "the path is finished, so Enter sends"
        );

        app.input = "edit @srmn".into();
        app.cursor = app.input.chars().count();
        assert!(!app.mention_completed());
        assert!(
            app.enter_completes(&app.completions()),
            "a partial path is being picked from the list, so Enter picks"
        );
    }

    #[test]
    fn a_mention_is_found_at_either_end_of_the_draft() {
        let (_temp, orchestrator) = fixture();
        let work = tempfile::tempdir().unwrap();
        std::fs::write(work.path().join("real.rs"), "").unwrap();
        let app = App::new(&orchestrator, work.path().to_path_buf());

        assert_eq!(app.mention_ranges("@real.rs"), vec![(0, 8)]);
        assert_eq!(app.mention_ranges("fix @real.rs"), vec![(4, 12)]);
        assert_eq!(
            app.mention_ranges("@real.rs and @real.rs"),
            vec![(0, 8), (13, 21)]
        );
    }
}
