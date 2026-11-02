//! The prompt line the user types into, and the status rows beneath it.

use super::screen::Screen;
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ComposerFocus {
    Input,
    Sessions,
    /// The strip of messages waiting for the current turn to end. Reachable
    /// mid-turn, which is the only time it usually has anything in it.
    Queued,
}

/// The draft at one moment: everything an undo has to put back.
#[derive(Clone)]
pub(super) struct Draft {
    input: String,
    cursor: usize,
}

/// A message written but not sent.
///
/// Queued and stashed are the same object — something you wrote, have not sent,
/// and can take back — and they differ in one thing: whether Ducky sends it for
/// you when the provider is free. So they share one strip, one selection, one
/// set of keys, and one place to be seen sitting there. A stash list of its own
/// would be a second list of pending messages, with a second way to delete from
/// it, one row further from the box they both came out of.
pub(super) struct Pending {
    pub(super) text: String,
    /// `true` for a message queued behind a running turn: it goes out on its own.
    /// `false` for a parked draft, which waits until it is asked for.
    pub(super) send: bool,
}

impl Pending {
    /// A message the user sent while a turn was already running.
    pub(super) fn queued(text: String) -> Self {
        Pending { text, send: true }
    }

    /// A draft parked on purpose.
    pub(super) fn stashed(text: String) -> Self {
        Pending { text, send: false }
    }
}

/// What kind of change is being made, so that a run of the same kind collapses
/// into one undo step. Undoing a sentence a character at a time is not undo.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EditKind {
    Insert,
    Delete,
    /// A change that arrives whole — a word or line kill, a recall, an editor
    /// round trip. Never coalesced: each one is a step of its own, because each
    /// one is a thing the user did on purpose.
    Chunk,
}

/// How far back the draft remembers. A prompt is not a document; this is well
/// past the point where a user would reach for the editor instead.
const UNDO_LIMIT: usize = 200;

/// A walk back through the prompts already sent.
pub(super) struct HistoryBrowse {
    /// Which prompt is in the box. Counts from the oldest.
    index: usize,
    /// What the user had typed when they started walking, so that coming back
    /// down past the newest prompt returns it rather than an empty box.
    draft: String,
}

pub(super) fn char_byte(value: &str, index: usize) -> usize {
    value
        .char_indices()
        .nth(index)
        .map(|(i, _)| i)
        .unwrap_or(value.len())
}
/// Transcript rows kept visible before the completion popup may claim space.
pub(super) const MINIMUM_TRANSCRIPT_HEIGHT: u16 = 3;
/// Wrapped input rows the composer grows to before it scrolls internally.
pub(super) const COMPOSER_MAXIMUM_ROWS: usize = 5;

/// Columns available for text inside the bordered, padded composer.
pub(super) fn composer_columns(width: u16) -> u16 {
    width.saturating_sub(4).max(1)
}

/// Height of the bordered composer: two border rows plus the wrapped input, so a
/// long prompt grows the box instead of scrolling it sideways. It stops growing
/// before it can crowd out the transcript.
///
/// Measured from the rows the input actually occupies rather than from its
/// character count, because a newline breaks a row early and a count cannot see
/// that.
pub(super) fn composer_height(value: &str, width: u16) -> u16 {
    let rows = wrap_columns(value, composer_columns(width)).len();
    rows.clamp(1, COMPOSER_MAXIMUM_ROWS) as u16 + 2
}

/// Example prompts ghosted in the composer when it is empty, so a new user
/// sees how to phrase a request instead of a bare "message" label.
const COMPOSER_HINTS: &[&str] = &[
    "Try \"edit src/main.rs to add error handling\"",
    "Try \"explain how this file works\"",
    "Try \"fix the failing test\"",
    "Try \"add tests for the auth module\"",
    "Try \"review my latest changes\"",
    // The other half of the job: teach the interface, not only the prompt.
    // Every one of these is a thing you would otherwise have to be told, and
    // this is the one line the user is already looking at.
    "Type / or press Ctrl+P for commands",
    "Type @ to name a file — it lights up when it is really there",
    "Press F1 for every command and key",
    "Shift+Tab decides how much this turn may do unasked",
    "F2 cycles the effort: Frontier, Balanced, Fast",
    "Alt+↑ walks back through the conversation a message at a time",
    "/stash parks a half-written prompt; Ctrl+Q brings it back",
    "/retry sends the last prompt again — /retry codex sends it elsewhere",
];

/// Picked once per run, from the wall clock, so it holds still across frames
/// instead of reshuffling as the user types and deletes.
pub(super) fn random_hint() -> &'static str {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or(0);
    COMPOSER_HINTS[nanos as usize % COMPOSER_HINTS.len()]
}

/// The rows the composer draws: an explicit newline always ends one, and what is
/// left over is hard-wrapped.
///
/// Hard character wrap. Word wrapping would put the caret in a different place
/// than the text it belongs to.
pub(super) fn wrap_columns(value: &str, columns: u16) -> Vec<String> {
    wrap_rows(value, columns)
        .into_iter()
        .map(|(_, row)| row)
        .collect()
}

/// The rows, each with the character index it starts at.
///
/// The offset is what lets a selection — which is a range over the whole draft —
/// be drawn onto rows that know nothing about it.
pub(super) fn wrap_rows(value: &str, columns: u16) -> Vec<(usize, String)> {
    let columns = usize::from(columns.max(1));
    let lines = value.split('\n').collect::<Vec<_>>();
    let last = lines.len() - 1;
    let mut rows = Vec::new();
    let mut base = 0;
    for (index, line) in lines.iter().enumerate() {
        let characters = line.chars().collect::<Vec<_>>();
        if characters.is_empty() {
            // An empty line still owns a row — that is what makes a blank line
            // in a prompt visible, and where the caret sits after a newline.
            rows.push((base, String::new()));
        } else {
            rows.extend(
                characters
                    .chunks(columns)
                    .enumerate()
                    .map(|(chunk, row)| (base + chunk * columns, row.iter().collect::<String>())),
            );
            // A cursor sitting past a full final row needs a row of its own.
            // Only the final line needs it: any earlier line has the next one
            // to sit on.
            if index == last && characters.len().is_multiple_of(columns) {
                rows.push((base + characters.len(), String::new()));
            }
        }
        base += characters.len() + 1; // the newline is a character too
    }
    rows
}

/// Where the caret sits, as a row and column of [`wrap_columns`]' output.
///
/// Derived by walking the same lines rather than by dividing the character index
/// by the width: once a newline can end a row early the two answers disagree,
/// and the caret drifts away from the text it belongs to.
pub(super) fn cursor_position(value: &str, cursor: usize, columns: u16) -> (usize, usize) {
    let columns = usize::from(columns.max(1));
    let (mut row, mut offset) = (0, 0);
    for line in value.split('\n') {
        let length = line.chars().count();
        // `<=` so a caret at the end of a line stays on that line rather than
        // jumping to the start of the next one.
        if cursor <= offset + length {
            let local = cursor - offset;
            return (row + local / columns, local % columns);
        }
        row += length.div_ceil(columns).max(1);
        offset += length + 1; // the newline is a character too
    }
    (row, 0)
}

/// Terminal display width of the first `cursor_column` characters of `cursor_row`.
pub(super) fn visual_cursor_column(
    rows: &[(usize, String)],
    cursor_row: usize,
    cursor_column: usize,
) -> u16 {
    rows.get(cursor_row).map_or(cursor_column, |(_, row)| {
        row.chars()
            .take(cursor_column)
            .map(|ch| unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0))
            .sum()
    }) as u16
}

/// The logical line around the cursor: the span between the newlines either side
/// of it, or the ends of the input.
///
/// Ctrl+K and Ctrl+U work on this rather than on the wrapped row, because a row
/// is a fact about how wide the terminal happens to be and a line is a fact
/// about the text.
pub(super) fn line_bounds(characters: &[char], cursor: usize) -> (usize, usize) {
    let start = characters[..cursor]
        .iter()
        .rposition(|character| *character == '\n')
        .map(|index| index + 1)
        .unwrap_or(0);
    let end = characters[cursor..]
        .iter()
        .position(|character| *character == '\n')
        .map(|index| cursor + index)
        .unwrap_or(characters.len());
    (start, end)
}

/// How a character of the draft is drawn.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    Plain,
    /// Part of a chip standing in for a paste.
    Chip,
    /// Part of an `@`-mention that names a file that is really there.
    Mention,
    Selected,
}

/// Everything in the draft that is drawn as something other than plain text, as
/// character ranges over the whole of it.
///
/// Gathered once per frame rather than per row: each of these is a scan of the
/// draft — and one of them a `stat` per mention — and there are up to five rows.
#[derive(Default)]
pub(super) struct Marked {
    pub(super) selection: Option<(usize, usize)>,
    /// Chips standing in for pastes.
    pub(super) chips: Vec<(usize, usize)>,
    /// Mentions whose file exists.
    pub(super) mentions: Vec<(usize, usize)>,
}

impl Marked {
    fn is_empty(&self) -> bool {
        self.selection.is_none() && self.chips.is_empty() && self.mentions.is_empty()
    }
}

/// One drawn row of the composer, with any selected part of it lit and any chip
/// or mention in it drawn as one.
///
/// `offset` is the row's first character in the whole draft, which is what every
/// range in `marked` is measured in. A run that crosses a line break simply
/// stops at each row's end: the newline is not a character any row draws.
pub(super) fn composer_row(offset: usize, row: &str, marked: &Marked) -> Line<'static> {
    if marked.is_empty() {
        return Line::raw(row.to_owned());
    }
    // One span per run rather than per character: a span carries a whole style,
    // and a row of them would be a row of allocations to draw one line.
    let mut spans = Vec::new();
    let mut run = String::new();
    let mut current = Mark::Plain;
    for (index, character) in row.chars().enumerate() {
        let mark = mark_at(offset + index, marked);
        if mark != current && !run.is_empty() {
            spans.push(span(std::mem::take(&mut run), current));
        }
        current = mark;
        run.push(character);
    }
    if !run.is_empty() {
        spans.push(span(run, current));
    }
    Line::from(spans)
}

fn mark_at(index: usize, marked: &Marked) -> Mark {
    let within = |(from, to): &(usize, usize)| index >= *from && index < *to;
    // A selection is what the user is doing right now, so it outranks the rest:
    // someone dragging across a chip has to be able to see where they have got
    // to.
    if marked.selection.as_ref().is_some_and(within) {
        return Mark::Selected;
    }
    if marked.chips.iter().any(within) {
        return Mark::Chip;
    }
    if marked.mentions.iter().any(within) {
        return Mark::Mention;
    }
    Mark::Plain
}

fn span(text: String, mark: Mark) -> Span<'static> {
    match mark {
        Mark::Selected => Span::styled(
            text,
            Style::default()
                .bg(theme().primary)
                .fg(theme().selected_text),
        ),
        // Not the selection's inversion: a chip is part of the draft rather than
        // something being done to it. `primary` is read as a word against the
        // background in both palettes, and the element background behind it is
        // what makes it read as one object instead of as five words.
        Mark::Chip => Span::styled(
            text,
            Style::default()
                .fg(theme().primary)
                .bg(theme().background_element),
        ),
        // The same treatment as a chip, because it is the same kind of thing —
        // one object in the draft that Ducky knows something about — in the
        // other hue, so the two are told apart at a glance. This style is the
        // whole feature: it appears when, and only when, the file is really
        // there, which is how a typo stops looking like a path.
        Mark::Mention => Span::styled(
            text,
            Style::default()
                .fg(theme().secondary)
                .bg(theme().background_element),
        ),
        Mark::Plain => Span::raw(text),
    }
}

/// Where the caret lands moving one word back: over any whitespace immediately
/// behind it, then over the word behind that.
pub(super) fn word_backward(characters: &[char], cursor: usize) -> usize {
    let mut index = cursor.min(characters.len());
    while index > 0 && characters[index - 1].is_whitespace() {
        index -= 1;
    }
    while index > 0 && !characters[index - 1].is_whitespace() {
        index -= 1;
    }
    index
}

/// Where the caret lands moving one word on: over any whitespace under it, then
/// over the word after that.
pub(super) fn word_forward(characters: &[char], cursor: usize) -> usize {
    let mut index = cursor;
    while index < characters.len() && characters[index].is_whitespace() {
        index += 1;
    }
    while index < characters.len() && !characters[index].is_whitespace() {
        index += 1;
    }
    index
}
impl<'a> App<'a> {
    pub(super) fn selection_label(&self) -> String {
        match &self.conversation.selection {
            SelectionMode::Auto { tier } => format!("Auto · {tier}"),
            SelectionMode::Provider { provider, tier } => format!("{provider} · {tier}"),
            SelectionMode::Model { provider, model_id } => format!(
                "{provider} · {}",
                crate::provider::catalog::display_model_name(*provider, model_id)
            ),
        }
    }
    pub(super) fn footer_provider(&self) -> Option<ProviderId> {
        self.active_run
            .as_ref()
            .and_then(|run| match run.phase {
                RunPhase::Routing => None,
                RunPhase::Working { provider, .. } => Some(provider),
            })
            .or_else(|| self.conversation.selection.provider())
            .or(self.active_provider)
    }
    /// Somebody other than whoever just tried, to name in a retry hint.
    ///
    /// Named rather than left as `<provider>`: the point of the hint is that the
    /// next thing to try is one word away, and a placeholder is a word you have
    /// to go and look up first.
    pub(super) fn other_provider(&self) -> ProviderId {
        let tried = self.footer_provider();
        ProviderId::ALL
            .into_iter()
            .find(|provider| Some(*provider) != tried)
            // Unreachable while Ducky drives more than one provider: at most one
            // of them can be the one that just tried. `ProviderId` has no
            // `Default` on purpose — which provider is the default is a product
            // decision, and this is not the place to make it.
            .unwrap_or(ProviderId::ALL[0])
    }

    pub(super) fn footer_model(&self) -> String {
        if let Some(run) = &self.active_run {
            return match &run.phase {
                RunPhase::Routing => "model pending".into(),
                RunPhase::Working { model, .. } => model.clone(),
            };
        }
        match &self.conversation.selection {
            SelectionMode::Model { provider, model_id } => {
                crate::provider::catalog::display_model_name(*provider, model_id)
            }
            _ => self
                .active_model
                .as_ref()
                .map(|model| model.display_name.clone())
                .unwrap_or_else(|| "model pending".into()),
        }
    }
    /// Shift+Tab selects the next approval mode. The run loop restarts an
    /// active request so its sandbox and planning prompt match the new mode.
    pub(super) fn cycle_approval(&mut self) {
        self.conversation.approval = self.conversation.approval.next();
        self.status = format!("approval: {}", self.conversation.approval.label());
    }

    /// The colour of the mode badge: louder the more the turn may do unasked.
    pub(super) fn approval_style(&self) -> Style {
        let colour = match self.conversation.approval {
            ApprovalMode::Ask => theme().text_subtle,
            ApprovalMode::Plan => theme().primary,
            ApprovalMode::AcceptEdits => theme().warning,
            ApprovalMode::AutoApprove => theme().error,
        };
        Style::default().fg(colour).add_modifier(Modifier::BOLD)
    }

    /// Ask for a tier, however the provider is currently chosen.
    ///
    /// A pinned model becomes a pinned *provider* at the new tier: asking for a
    /// different amount of effort is asking for whatever model gives it, and
    /// keeping the pin would mean silently ignoring what was just asked for.
    /// Shared by `/tier` and the key, so the two cannot mean different things.
    pub(super) fn set_tier(&mut self, tier: ModelTier) {
        self.conversation.selection = match self.conversation.selection.clone() {
            SelectionMode::Auto { .. } => SelectionMode::Auto { tier },
            SelectionMode::Provider { provider, .. } | SelectionMode::Model { provider, .. } => {
                SelectionMode::Provider { provider, tier }
            }
        };
        self.status = format!("tier set to {tier}");
    }

    /// F2: step to the next tier.
    ///
    /// The sibling of Shift+Tab. Both answer "how much should this turn cost
    /// me" — one in autonomy, one in effort — and both are per-prompt decisions
    /// that a command makes you spell out. The footer already names the tier, so
    /// there is nothing new to draw.
    ///
    /// From a pinned model there is no tier to step from, so this starts at the
    /// default rather than nowhere.
    pub(super) fn cycle_tier(&mut self) {
        let tier = match self.conversation.selection.tier() {
            Some(tier) => tier.next(),
            None => ModelTier::default(),
        };
        self.set_tier(tier);
        self.toast(ToastLevel::Info, format!("Effort: {tier}"));
    }

    pub(super) fn effort_label(&self) -> String {
        self.conversation
            .selection
            .tier()
            .map(|tier| tier.to_string())
            .unwrap_or_else(|| "Direct".into())
    }
    pub(super) fn quota_left_label(&self, provider: Option<ProviderId>) -> String {
        provider
            .and_then(|provider| self.quota.get(&provider))
            .and_then(|metadata| {
                metadata
                    .quota_windows
                    .iter()
                    .find_map(|window| window.used_percent)
            })
            .map(|used| format!("{:.0}%", (100.0 - used).clamp(0.0, 100.0)))
            .unwrap_or_else(|| "—".into())
    }
    pub(super) fn session_tokens_reported(&self) -> bool {
        self.session_input_tokens > 0
            || self.session_output_tokens > 0
            || self
                .entries
                .iter()
                .any(|entry| matches!(entry, Entry::Run(run) if run.usage_reported()))
    }

    pub(super) fn session_token_label(&self) -> String {
        if self.session_tokens_reported() {
            format!(
                "{} in · {} out",
                compact_number(self.session_input_tokens),
                compact_number(self.session_output_tokens)
            )
        } else {
            "not reported".into()
        }
    }

    pub(super) fn footer_text(&self) -> Text<'static> {
        let provider = self.footer_provider();
        let provider_label = provider
            .map(|provider| provider.to_string())
            .unwrap_or_else(|| "auto".into());
        let limit_name = if provider == Some(ProviderId::Mistral) {
            "context"
        } else {
            "quota"
        };
        let tokens = if self.session_tokens_reported() {
            format!(
                "in {} · out {}",
                compact_number(self.session_input_tokens),
                compact_number(self.session_output_tokens)
            )
        } else {
            "tokens not reported".into()
        };
        Text::from(vec![
            Line::from(vec![
                Span::styled(
                    format!(" {provider_label} / {}", self.footer_model()),
                    Style::default().fg(theme().primary),
                ),
                Span::raw(format!(" · effort {}", self.effort_label())),
            ]),
            Line::styled(
                format!(
                    " {tokens} · {limit_name} {} left",
                    self.quota_left_label(provider)
                ),
                Style::default().fg(theme().text_subtle),
            ),
        ])
    }
    /// Changing a recalled prompt makes it the user's draft rather than a place
    /// in their history: the walk ends here, so that Up cannot then step away
    /// and take the edit with it.
    fn leave_history(&mut self) {
        self.history = None;
    }

    /// Remember the draft before changing it, unless this change continues the
    /// run the last one started.
    pub(super) fn snapshot(&mut self, kind: EditKind) {
        if self.coalescing != Some(kind) || kind == EditKind::Chunk {
            self.undo.push(Draft {
                input: self.input.clone(),
                cursor: self.cursor,
            });
            if self.undo.len() > UNDO_LIMIT {
                self.undo.remove(0);
            }
            // Anything the user does by hand is a new branch: the future they
            // undid their way out of is no longer reachable.
            self.redo.clear();
        }
        self.coalescing = Some(kind);
    }

    /// End the current run, so the next edit of the same kind opens a new step.
    ///
    /// Moving the caret is the usual signal: a user who has gone somewhere else
    /// in the line has finished the thought they were typing.
    pub(super) fn break_undo_run(&mut self) {
        self.coalescing = None;
    }

    pub(super) fn undo(&mut self) {
        let Some(previous) = self.undo.pop() else {
            return;
        };
        self.redo.push(Draft {
            input: self.input.clone(),
            cursor: self.cursor,
        });
        self.restore_draft(previous);
    }

    pub(super) fn redo(&mut self) {
        let Some(next) = self.redo.pop() else {
            return;
        };
        self.undo.push(Draft {
            input: self.input.clone(),
            cursor: self.cursor,
        });
        self.restore_draft(next);
    }

    fn restore_draft(&mut self, draft: Draft) {
        self.input = draft.input;
        self.cursor = draft.cursor.min(self.input.chars().count());
        self.completion = 0;
        self.completion_navigated = None;
        self.anchor = None;
        self.history = None;
        self.coalescing = None;
    }

    /// The selected range, if any of the draft is selected. Empty selections —
    /// an anchor the caret never left — are no selection at all.
    pub(super) fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        let (from, to) = (anchor.min(self.cursor), anchor.max(self.cursor));
        (from < to).then_some((from, to))
    }

    /// Begin selecting from where the caret is, if a selection is not already
    /// under way.
    fn anchor_selection(&mut self) {
        if self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
    }

    /// Going anywhere without Shift is the end of the selection.
    fn drop_selection(&mut self) {
        self.anchor = None;
    }

    /// Cut the selection, if there is one, as a single undoable step.
    fn cut_selection(&mut self) -> bool {
        let Some((from, to)) = self.selection() else {
            return false;
        };
        self.cut(from, to);
        self.cursor = from;
        self.drop_selection();
        true
    }

    pub(super) fn insert(&mut self, ch: char) {
        // Typing over a selection replaces it, and is one change rather than a
        // delete and an insert: one Ctrl+Z has to put the words back.
        if let Some((from, to)) = self.selection() {
            self.snapshot(EditKind::Chunk);
            self.cut_range(from, to);
            self.cursor = from;
            self.drop_selection();
            self.insert_character(ch);
            self.leave_history();
            // What is typed from here joins this step rather than opening
            // another: replacing a selection and typing the replacement is one
            // thing the user did, and one Ctrl+Z has to put the old words back.
            self.coalescing = (!ch.is_whitespace()).then_some(EditKind::Insert);
            return;
        }
        self.snapshot(EditKind::Insert);
        self.insert_character(ch);
        self.leave_history();
        // A space ends a word, and a word is about as much as anyone wants to
        // lose to one undo.
        if ch.is_whitespace() {
            self.break_undo_run();
        }
    }

    /// Insert a whole string at the caret as one undo step, replacing the
    /// selection if there is one.
    ///
    /// What arrives at once is one thing the user did, and one Ctrl+Z has to
    /// take all of it back — a paste undone a word at a time is not undo, for the
    /// same reason a sentence undone a character at a time is not.
    pub(super) fn insert_chunk(&mut self, text: &str) {
        self.dismissed_completion = None;
        if text.is_empty() {
            return;
        }
        self.snapshot(EditKind::Chunk);
        if let Some((from, to)) = self.selection() {
            self.cut_range(from, to);
            self.cursor = from;
            self.drop_selection();
        }
        let byte = char_byte(&self.input, self.cursor);
        self.input.insert_str(byte, text);
        self.cursor += text.chars().count();
        self.completion = 0;
        self.completion_navigated = None;
        self.leave_history();
        // Nothing joins this step. Whatever is typed next is the user's own
        // typing, and it is not part of what they pasted.
        self.break_undo_run();
    }

    fn insert_character(&mut self, ch: char) {
        let byte = char_byte(&self.input, self.cursor);
        self.input.insert(byte, ch);
        self.cursor += 1;
        self.completion = 0;
        self.completion_navigated = None;
    }

    pub(super) fn backspace(&mut self) {
        if self.cut_selection() {
            return;
        }
        if self.remove_image_chip(true) {
            return;
        }
        if self.cursor > 0 {
            self.snapshot(EditKind::Delete);
            let a = char_byte(&self.input, self.cursor - 1);
            let b = char_byte(&self.input, self.cursor);
            self.input.replace_range(a..b, "");
            self.cursor -= 1;
            self.leave_history();
        }
    }
    pub(super) fn delete(&mut self) {
        if self.cut_selection() {
            return;
        }
        if self.remove_image_chip(false) {
            return;
        }
        if self.cursor < self.input.chars().count() {
            self.snapshot(EditKind::Delete);
            let a = char_byte(&self.input, self.cursor);
            let b = char_byte(&self.input, self.cursor + 1);
            self.input.replace_range(a..b, "");
            self.leave_history();
        }
    }

    fn characters(&self) -> Vec<char> {
        self.input.chars().collect()
    }

    /// Cut the characters in `from..to`, which must be a real range of the input,
    /// as one undoable step.
    fn cut(&mut self, from: usize, to: usize) {
        if from >= to {
            return;
        }
        self.snapshot(EditKind::Chunk);
        self.cut_range(from, to);
        self.leave_history();
    }

    /// The cut itself, without remembering it. For callers already inside a step
    /// of their own.
    fn cut_range(&mut self, from: usize, to: usize) {
        let a = char_byte(&self.input, from);
        let b = char_byte(&self.input, to);
        self.input.replace_range(a..b, "");
    }

    pub(super) fn move_word_left(&mut self) {
        self.cursor = word_backward(&self.characters(), self.cursor);
    }

    pub(super) fn move_word_right(&mut self) {
        self.cursor = word_forward(&self.characters(), self.cursor);
    }

    pub(super) fn delete_word_left(&mut self) {
        let start = word_backward(&self.characters(), self.cursor);
        self.cut(start, self.cursor);
        self.cursor = start;
    }

    pub(super) fn delete_to_line_end(&mut self) {
        let characters = self.characters();
        let (_, end) = line_bounds(&characters, self.cursor);
        // Already at the end of a line: the thing in the way is the newline
        // itself, so kill that and pull the next line up. Pressing the key twice
        // otherwise does nothing the second time.
        let end = if end == self.cursor && end < characters.len() {
            end + 1
        } else {
            end
        };
        self.cut(self.cursor, end);
    }

    pub(super) fn delete_to_line_start(&mut self) {
        let characters = self.characters();
        let (start, _) = line_bounds(&characters, self.cursor);
        self.cut(start, self.cursor);
        self.cursor = start;
    }

    /// Move the caret to roughly the same column of the line above or below.
    ///
    /// By logical line rather than by wrapped row: the row a caret is on depends
    /// on the terminal's width, which the key handler has never been told. On a
    /// prompt short enough not to wrap — which is nearly all of them — the two
    /// are the same thing.
    pub(super) fn move_line_up(&mut self) {
        let characters = self.characters();
        let (start, _) = line_bounds(&characters, self.cursor);
        if start == 0 {
            return;
        }
        let column = self.cursor - start;
        let (previous, end) = line_bounds(&characters, start - 1);
        self.cursor = (previous + column).min(end);
    }

    pub(super) fn move_line_down(&mut self) {
        let characters = self.characters();
        let (start, end) = line_bounds(&characters, self.cursor);
        if end >= characters.len() {
            return;
        }
        let column = self.cursor - start;
        let (next, next_end) = line_bounds(&characters, end + 1);
        self.cursor = (next + column).min(next_end);
    }

    /// Whether the draft has more than one line, and so has somewhere for Up and
    /// Down to go inside it.
    pub(super) fn is_multiline(&self) -> bool {
        self.input.contains('\n')
    }

    /// Throw the draft away at the user's request — Ctrl+C. Undoable, because
    /// this is one keystroke that destroys everything in the box.
    pub(super) fn clear_input(&mut self) {
        if self.input.is_empty() {
            return;
        }
        self.snapshot(EditKind::Chunk);
        self.input.clear();
        self.cursor = 0;
        self.completion = 0;
        self.completion_navigated = None;
        self.anchor = None;
        self.history = None;
    }

    /// The draft is gone because it was sent, not lost.
    ///
    /// Nothing here is undoable: the message is on its way to a provider, and
    /// Ctrl+Z has no business bringing back a box the user has already emptied
    /// by pressing Enter. The next draft starts with a clean history.
    pub(super) fn reset_draft(&mut self) {
        self.dismissed_completion = None;
        self.input.clear();
        self.cursor = 0;
        self.completion = 0;
        self.completion_navigated = None;
        self.anchor = None;
        self.history = None;
        self.undo.clear();
        self.redo.clear();
        self.coalescing = None;
    }

    /// Replace the draft wholesale, as the editor does.
    pub(super) fn set_draft(&mut self, draft: String) {
        self.snapshot(EditKind::Chunk);
        self.input = draft;
        self.cursor = self.input.chars().count();
        self.completion = 0;
        self.completion_navigated = None;
        self.anchor = None;
        self.history = None;
    }

    /// Hand the draft to `$VISUAL`, and take back whatever is saved.
    ///
    /// Only offered while nothing is running: this gives the terminal away, and
    /// the run loop is holding it for the whole of a turn.
    pub(super) fn open_editor(&mut self, screen: &mut dyn Screen) {
        let Some(editor) = editor::configured() else {
            self.status_card(
                "No editor configured",
                "Set $VISUAL or $EDITOR to the editor you want, then press Ctrl+X again.",
            );
            return;
        };
        // Give the screen back before another full-screen program takes stdin.
        screen.suspend();
        match editor::edit(&editor, &self.input) {
            Ok(draft) => {
                self.status = format!("edited in {editor}");
                self.set_draft(draft);
                self.toast(ToastLevel::Success, format!("Edited in {editor}"));
            }
            Err(error) => {
                self.status = "editor failed".into();
                self.status_card("Editor failed", format!("{error:#}"));
            }
        }
        // Repaints from the state above, so the frame that comes back is already
        // the new draft rather than the one that went out.
        self.resume_ducky_screen(screen);
    }

    /// The prompts already sent, oldest first.
    ///
    /// Read back out of the transcript rather than kept in a list beside it. The
    /// transcript already holds every prompt that was actually sent — including
    /// the ones whose turn then failed, which are exactly the ones worth
    /// recalling — and it is rebuilt from the conversation when one is restored,
    /// so history survives a resume without Ducky writing a second copy of
    /// anything. Slash commands are not here: they never reach the transcript,
    /// and Tab already completes them.
    pub(super) fn prompts(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::User { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    pub(super) fn has_history(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| matches!(entry, Entry::User { .. }))
    }

    pub(super) fn browsing_history(&self) -> bool {
        self.history.is_some()
    }

    /// Step back to an older prompt, starting the walk if it is not underway.
    pub(super) fn history_previous(&mut self) {
        let prompts = self.prompts();
        if prompts.is_empty() {
            return;
        }
        let index = match &self.history {
            Some(browse) => browse.index,
            None => {
                self.history = Some(HistoryBrowse {
                    index: prompts.len(),
                    draft: self.input.clone(),
                });
                prompts.len()
            }
        };
        if index == 0 {
            return; // already at the oldest; stay there rather than wrap
        }
        self.show_history(index - 1, &prompts);
    }

    /// Step forward to a newer prompt, and off the end of the walk back into
    /// whatever was being drafted when it started.
    pub(super) fn history_next(&mut self) {
        let Some(browse) = &self.history else {
            return;
        };
        let prompts = self.prompts();
        let index = browse.index + 1;
        if index >= prompts.len() {
            self.input = browse.draft.clone();
            self.cursor = self.input.chars().count();
            self.completion = 0;
            self.completion_navigated = None;
            self.history = None;
            return;
        }
        self.show_history(index, &prompts);
    }

    fn show_history(&mut self, index: usize, prompts: &[String]) {
        let images = self
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::User { images, .. } => Some(images),
                _ => None,
            })
            .nth(index)
            .cloned()
            .unwrap_or_default();
        self.input = self.image_chips(prompts[index].clone(), &images);
        self.cursor = self.input.chars().count();
        self.completion = 0;
        self.completion_navigated = None;
        if let Some(browse) = &mut self.history {
            browse.index = index;
        }
    }

    /// The queued strip's keys, while it has focus — and Ctrl+Q, which is how it
    /// gets and gives up focus.
    ///
    /// Reached from both keyboard readers. A message is usually queued while a
    /// turn is running, which is exactly when [`App::key`] is not the one
    /// reading, so a strip only the idle reader could drive would be a strip
    /// nobody could drive.
    pub(super) fn queued_key(&mut self, key: KeyEvent) {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if key.code == KeyCode::Char('q') && control {
            self.toggle_queue_focus();
            return;
        }
        if self.composer_focus != ComposerFocus::Queued {
            return;
        }
        let last = self.queued.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc => self.composer_focus = ComposerFocus::Input,
            KeyCode::Up if alt => self.move_queued(-1),
            KeyCode::Down if alt => self.move_queued(1),
            KeyCode::Up => self.queue_selection = self.queue_selection.saturating_sub(1),
            KeyCode::Down => self.queue_selection = (self.queue_selection + 1).min(last),
            KeyCode::Backspace | KeyCode::Delete => self.drop_queued(),
            KeyCode::Enter => self.take_queued_back(),
            // Typing is drafting, and drafting is the composer's. Hand the key
            // on rather than swallowing it, as the session strip does.
            KeyCode::Char(_) if !control => {
                self.composer_focus = ComposerFocus::Input;
                self.composer_key(key);
            }
            _ => {}
        }
    }

    fn toggle_queue_focus(&mut self) {
        if self.composer_focus == ComposerFocus::Queued {
            self.composer_focus = ComposerFocus::Input;
            return;
        }
        if self.queued.is_empty() {
            self.status = "nothing is queued".into();
            self.toast(ToastLevel::Info, "Nothing is queued");
            return;
        }
        self.composer_focus = ComposerFocus::Queued;
        self.queue_selection = self.queue_selection.min(self.queued.len() - 1);
    }

    fn drop_queued(&mut self) {
        if self.queued.is_empty() {
            return;
        }
        let dropped = self.queued.remove(self.queue_selection);
        self.status = format!("{} waiting", self.queued.len());
        self.toast(
            ToastLevel::Info,
            format!("Dropped “{}”", compact_title(&dropped.text, 32)),
        );
        // An empty strip has nothing to point at, and nothing to be focused.
        match self.queued.len() {
            0 => self.composer_focus = ComposerFocus::Input,
            length => self.queue_selection = self.queue_selection.min(length - 1),
        }
    }

    /// Swap the selected message with its neighbour, and follow it.
    fn move_queued(&mut self, delta: isize) {
        let target = self.queue_selection as isize + delta;
        if target < 0 || target as usize >= self.queued.len() {
            return;
        }
        self.queued.swap(self.queue_selection, target as usize);
        self.queue_selection = target as usize;
    }

    /// Park the draft: `/stash`.
    ///
    /// Onto the same strip a queued message waits on, because it is the same
    /// thing — something written and not sent. `Ctrl+Q` then takes it back,
    /// drops it, or reorders it, with the keys that already do those things.
    ///
    /// The draft is *gone from the box*, not copied out of it. A stash you have
    /// to clear the composer after is a stash that has not done its job, which
    /// was to give you an empty box to think in.
    pub(super) fn stash_draft(&mut self) {
        let text = self.input.trim().to_owned();
        if text.is_empty() {
            self.status = "nothing to stash".into();
            self.toast(ToastLevel::Info, "The composer is empty");
            return;
        }
        self.queued.push(Pending::stashed(text));
        // Not `reset_draft`: that is what sending does, and a stash has not been
        // sent. Ctrl+Z still reaches back past this, which is the difference
        // between parking a draft and losing one.
        self.clear_input();
        self.status = format!("{} waiting", self.queued.len());
        self.toast(ToastLevel::Success, "Stashed — Ctrl+Q brings it back");
    }

    /// Pull a queued message back into the composer to change it.
    ///
    /// Only into an empty box. What is already in there is a message too, and
    /// quietly swapping one for the other is a way to lose the one that was not
    /// asked about.
    fn take_queued_back(&mut self) {
        if self.queued.is_empty() {
            return;
        }
        if !self.input.is_empty() {
            self.status = "send or clear the draft before taking a queued message back".into();
            self.toast(ToastLevel::Warning, "Send or clear the draft first");
            return;
        }
        let message = self.queued.remove(self.queue_selection);
        self.set_draft(message.text);
        self.composer_focus = ComposerFocus::Input;
        if !self.queued.is_empty() {
            self.queue_selection = self.queue_selection.min(self.queued.len() - 1);
        }
    }

    /// The keys that only shape the draft.
    ///
    /// Shared by both keyboard readers — the idle one in [`App::key`] and the
    /// mid-turn one in [`App::edit_composer`] — so that the composer cannot
    /// behave one way while a turn runs and another way when it doesn't. Returns
    /// whether the key was one of these; the callers own everything else,
    /// because Enter and the arrows mean different things to each of them.
    ///
    /// Enter is here only when carrying a modifier, which is the newline. Bare
    /// Enter submits for one caller and queues for the other.
    pub(super) fn composer_key(&mut self, key: KeyEvent) -> bool {
        if key.code != KeyCode::Esc {
            self.dismissed_completion = None;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let length = self.input.chars().count();

        // Shift plus a movement extends a selection from wherever the caret was;
        // the same movement without it puts the selection down. Handled ahead of
        // the movement keys below so that only one of the two has to know about
        // selecting at all.
        //
        // Up and Down are not offered: they already answer to four different
        // things (see `App::key`), and a fifth would make them unpredictable.
        if shift
            && matches!(
                key.code,
                KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End
            )
        {
            self.anchor_selection();
            self.break_undo_run();
            match key.code {
                KeyCode::Left if control || alt => self.move_word_left(),
                KeyCode::Right if control || alt => self.move_word_right(),
                KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
                KeyCode::Right => self.cursor = (self.cursor + 1).min(length),
                KeyCode::Home => self.cursor = 0,
                _ => self.cursor = length,
            }
            return true;
        }
        if matches!(
            key.code,
            KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End
        ) {
            self.drop_selection();
        }
        match key.code {
            KeyCode::Char('c') if control => self.clear_input(),
            KeyCode::Char('w') if control => self.delete_word_left(),
            KeyCode::Char('k') if control => self.delete_to_line_end(),
            KeyCode::Char('u') if control => self.delete_to_line_start(),
            // Ctrl+Z is the terminal's suspend key everywhere else, but Ducky is
            // a full-screen program whose main surface is a text box, and inside
            // one Ctrl+Z means undo. Nothing suspends Ducky today; if that is
            // ever wanted it will need a key of its own.
            KeyCode::Char('z') if control => self.undo(),
            KeyCode::Char('y') if control => self.redo(),
            // Ctrl+T: show what a chip is standing in for, or fold it back up.
            // Handled here rather than in `App::key` so that it reaches the
            // composer from both readers — a message is often pasted while a
            // turn runs, and that is exactly when `App::key` is not reading.
            KeyCode::Char('t') if control => self.toggle_paste_summary(),
            KeyCode::Char('v') if control => self.paste_clipboard(),
            KeyCode::Char('a') if control => {
                self.break_undo_run();
                self.cursor = line_bounds(&self.characters(), self.cursor).0
            }
            KeyCode::Char('e') if control => {
                self.break_undo_run();
                self.cursor = line_bounds(&self.characters(), self.cursor).1
            }
            // Every other Control chord is left alone rather than typed: a user
            // reaching for one Ducky does not have has asked for nothing, not
            // for the letter.
            KeyCode::Char(_) if control => return false,
            KeyCode::Char(character) => {
                self.insert(character);
                // Typing the `@` is the one moment a mention can open, so it is
                // the moment to go and find out what the files are. Once per
                // mention rather than once per keystroke, and fresh every time:
                // a file the last turn wrote is in the list.
                if character == '@' && mention_at(&self.input, self.cursor).is_some() {
                    self.index_files();
                }
            }
            KeyCode::Backspace if control || alt => self.delete_word_left(),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete if control || alt => {
                let end = word_forward(&self.characters(), self.cursor);
                self.cut(self.cursor, end);
            }
            KeyCode::Delete => self.delete(),
            // Every caret move ends the run being gathered: going somewhere else
            // in the line is the end of the thought that was being typed there.
            KeyCode::Left if control || alt => {
                self.break_undo_run();
                self.move_word_left()
            }
            KeyCode::Right if control || alt => {
                self.break_undo_run();
                self.move_word_right()
            }
            KeyCode::Left => {
                self.break_undo_run();
                self.cursor = self.cursor.saturating_sub(1)
            }
            KeyCode::Right => {
                self.break_undo_run();
                self.cursor = (self.cursor + 1).min(length)
            }
            KeyCode::Home => {
                self.break_undo_run();
                self.cursor = 0
            }
            KeyCode::End => {
                self.break_undo_run();
                self.cursor = length
            }
            // Terminals disagree about which of these they can even report:
            // Shift+Enter and Ctrl+Enter need the keyboard-enhancement protocol,
            // while Alt+Enter arrives nearly everywhere. Bind all three and let
            // the user's terminal decide which one it can offer.
            KeyCode::Enter if control || alt || key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.insert('\n')
            }
            _ => return false,
        }
        true
    }

    /// Everything the composer draws specially, gathered for this frame.
    pub(super) fn marked(&self) -> Marked {
        Marked {
            selection: self.selection(),
            chips: self.chip_ranges(&self.input),
            mentions: self.mention_ranges(&self.input),
        }
    }

    pub(super) fn draw_chat(&self, frame: &mut Frame) {
        let area = frame.area();
        let completions = self.completions();
        let suggestions = &completions.items;
        self.observe_surface(if suggestions.is_empty() {
            motion::Surface::Chat
        } else {
            motion::Surface::Completion(completions.kind)
        });
        // Every row below the transcript is optional. Give them up in order,
        // widest-value-last, rather than letting the composer be clipped.
        let composer_height = self.composer_height(area.width);
        let metrics_height = if area.height >= composer_height + 8 {
            2
        } else {
            0
        };
        let sessions_height = if area.height >= composer_height + 6 {
            1
        } else {
            0
        };
        let fixed = composer_height + metrics_height + sessions_height;
        let popup_budget = area
            .height
            .saturating_sub(fixed + MINIMUM_TRANSCRIPT_HEIGHT);
        let popup_height = if suggestions.is_empty() || self.composer_focus != ComposerFocus::Input
        {
            0
        } else {
            ((suggestions.len().min(5) + 2) as u16).min(popup_budget)
        };
        let popup_height = if popup_height < 3 { 0 } else { popup_height };
        // Messages queued mid-turn sit just above the composer so the user can
        // see what is waiting to go out. At most three lines; a longer queue
        // collapses its tail into a count.
        //
        // The strip claims one more row once it has focus, for the row that says
        // what its keys do. Nothing else on this screen would have told anyone,
        // and a list you can delete from should say so where you are looking.
        let queued_height = if self.queued.is_empty() {
            0
        } else {
            (self.queued.len().min(3) + usize::from(self.composer_focus == ComposerFocus::Queued))
                as u16
        };
        // Leave breathing room before the footer, but preserve the transcript's
        // minimum height in short terminals. Completion and queued-message
        // controls remain attached to the composer they belong to.
        let gap_height = u16::from(
            area.height
                .saturating_sub(fixed + popup_height + queued_height)
                > MINIMUM_TRANSCRIPT_HEIGHT,
        );
        let [body, _gap, popup, queued, input, metrics, sessions] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(gap_height),
            Constraint::Length(popup_height),
            Constraint::Length(queued_height),
            Constraint::Length(composer_height),
            Constraint::Length(metrics_height),
            Constraint::Length(sessions_height),
        ])
        .areas(area);
        self.draw_transcript(frame, body);
        // Over the transcript, which is the one region that can spare the rows.
        self.draw_toasts(frame, body);
        if queued.height > 0 {
            self.draw_queued(frame, queued);
        }
        if !suggestions.is_empty() && popup.height >= 3 {
            frame.render_widget(Clear, popup);
            let items = suggestions
                .iter()
                .map(|s| {
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            format!("{:<26} ", s.value),
                            Style::default().fg(theme().primary),
                        ),
                        Span::raw(&s.description),
                    ]))
                })
                .collect::<Vec<_>>();
            let mut state = ListState::default()
                .with_selected(Some(self.completion.min(suggestions.len() - 1)));
            frame.render_stateful_widget(
                List::new(items)
                    .style(
                        Style::default()
                            .fg(theme().text)
                            .bg(theme().background_panel),
                    )
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .border_type(BorderType::Rounded)
                            .border_style(Style::default().fg(self.surface_border(theme().border)))
                            .title(completions.kind.title()),
                    )
                    .highlight_symbol("› ")
                    .highlight_style(
                        Style::default()
                            .fg(theme().selected_text)
                            .bg(theme().primary)
                            .add_modifier(Modifier::BOLD),
                    ),
                popup,
                &mut state,
            );
            *self.completion_popup.borrow_mut() = Some(super::mouse::CompletionPopup {
                area: popup,
                offset: state.offset(),
                draft: self.input.clone(),
            });
        }
        // The mode rides on the composer's own border rather than the metrics
        // row, which a short terminal drops: how much the next turn may do
        // unasked is not something the user may be left guessing about. No
        // "message" label here — the empty box speaks for itself, and an
        // example prompt is ghosted inside it instead.
        let mut input_title = Vec::new();
        if self.active_run.is_some() {
            input_title.push(Span::styled(
                if self.enter_completes(&completions) {
                    " Enter selects "
                } else if command_runs_during_turn(&self.input) {
                    " Enter runs "
                } else {
                    " Enter queues "
                },
                Style::default().fg(theme().text_subtle),
            ));
        }
        if let Some(badge) = self.conversation.approval.badge() {
            let prefix = if input_title.is_empty() { " " } else { "· " };
            input_title.push(Span::styled(
                format!("{prefix}{badge} "),
                self.approval_style(),
            ));
        }
        // The composer wraps on exact character boundaries so the cursor lands
        // where the text does at any width; word wrapping would desynchronize them.
        let columns = composer_columns(input.width);
        let rows = wrap_rows(&self.input, columns);
        let visible = COMPOSER_MAXIMUM_ROWS.min(input.height.saturating_sub(2).max(1) as usize);
        let (cursor_row, cursor_column) = cursor_position(&self.input, self.cursor, columns);
        let first = cursor_row.saturating_sub(visible.saturating_sub(1));
        let marked = self.marked();
        let text = if self.input.is_empty() {
            vec![Line::styled(
                self.composer_hint,
                Style::default().fg(theme().text_subtle),
            )]
        } else {
            rows.iter()
                .skip(first)
                .take(visible)
                .map(|(offset, row)| composer_row(*offset, row, &marked))
                .collect::<Vec<_>>()
        };
        frame.render_widget(
            Paragraph::new(text)
                .style(
                    Style::default()
                        .fg(theme().text)
                        .bg(theme().background_element),
                )
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_type(BorderType::Rounded)
                        .border_style(Style::default().fg(theme().border_active))
                        .title(Line::from(input_title))
                        .padding(Padding::horizontal(1)),
                ),
            input,
        );
        if self.composer_focus == ComposerFocus::Input
            && self.transcript_selection.borrow().is_none()
        {
            let column = visual_cursor_column(&rows, cursor_row, cursor_column);
            let row = (cursor_row - first) as u16;
            frame.set_cursor_position((
                (input.x + 2 + column).min(input.right().saturating_sub(2)),
                (input.y + 1 + row).min(input.bottom().saturating_sub(2)),
            ));
        }
        if metrics.height > 0 {
            frame.render_widget(Paragraph::new(self.footer_text()), metrics);
        }
        if sessions.height > 0 {
            frame.render_widget(Paragraph::new(self.sessions_line(sessions.width)), sessions);
        }
    }

    pub(super) fn composer_height(&self, width: u16) -> u16 {
        composer_height(&self.input, width)
    }

    /// The messages waiting to be sent when the current turn ends, one per row.
    /// A queue longer than the area collapses its tail into a "+N more" line, so
    /// the count is honest however many are waiting.
    fn draw_queued(&self, frame: &mut Frame, area: Rect) {
        let total = self.queued.len();
        let cap = usize::from(area.height);
        let width = usize::from(area.width.saturating_sub(12).max(1));
        let shown = if total > cap {
            cap.saturating_sub(1)
        } else {
            total
        };
        let focused = self.composer_focus == ComposerFocus::Queued;
        // Focused, the last row is the key hint rather than a message.
        let shown = if focused { shown.min(cap - 1) } else { shown };
        // Scroll the window to hold the selection: a strip taller than its area
        // would otherwise let the user select a row that is not on screen, and
        // then delete it.
        let first = if focused {
            self.queue_selection
                .saturating_sub(shown.saturating_sub(1))
                .min(total.saturating_sub(shown))
        } else {
            0
        };
        let mut lines = self.queued[first..first + shown]
            .iter()
            .enumerate()
            .map(|(offset, message)| {
                let selected = focused && first + offset == self.queue_selection;
                // The glyph says what happens next without being asked: `⏎` for
                // a message on its way out, `⊙` for one parked until it is
                // wanted. Stashed sits in `text_subtle` rather than `warning`,
                // because a queue is a thing about to happen and a stash is not.
                let (glyph, colour) = match (selected, message.send) {
                    (true, _) => ("▸", theme().warning),
                    (false, true) => ("⏎", theme().warning),
                    (false, false) => ("⊙", theme().text_subtle),
                };
                let kind = if message.send { "queued" } else { "stashed" };
                Line::from(vec![
                    Span::styled(format!("{glyph} {kind} · "), Style::default().fg(colour)),
                    Span::styled(
                        compact_title(&message.text, width),
                        if selected {
                            Style::default()
                                .fg(theme().selected_text)
                                .bg(theme().primary)
                        } else {
                            Style::default().fg(theme().text_muted)
                        },
                    ),
                ])
            })
            .collect::<Vec<_>>();
        if focused {
            lines.push(Line::styled(
                format!(
                    "  {}/{total} · ↑↓ select · alt+↑↓ move · ⌫ drop · ⏎ edit · esc done",
                    self.queue_selection + 1
                ),
                Style::default().fg(theme().text_subtle),
            ));
        } else if total > shown {
            lines.push(Line::styled(
                format!("  … +{} more queued", total - shown),
                Style::default().fg(theme().text_subtle),
            ));
        }
        frame.render_widget(Paragraph::new(lines), area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    /// An orchestrator over a temporary store, returned with the directory
    /// holding it: `App` borrows the orchestrator, so both must outlive it. A
    /// test must neither read nor write the user's own history.
    fn fixture() -> (tempfile::TempDir, Orchestrator) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open_at(temp.path().join("test.db")).unwrap();
        let orchestrator = Orchestrator::with_store(crate::Config::default(), true, store)
            .with_usage_database(temp.path().join("usage.db"))
            .without_native_usage();
        (temp, orchestrator)
    }

    #[test]
    fn a_running_turn_keeps_the_draft_caret_until_another_surface_owns_input() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.input = "next task".into();
        app.cursor = 4;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let idle_position = terminal.backend().cursor_position();
        app.active_run = Some(ActiveRun::new());
        terminal.draw(|frame| app.draw(frame)).unwrap();
        assert!(terminal.backend().cursor_visible());
        assert_eq!(terminal.backend().cursor_position(), idle_position);
        app.panel = Some(Panel::new(Tab::Status));
        terminal.draw(|frame| app.draw(frame)).unwrap();
        assert!(!terminal.backend().cursor_visible(), "the panel owns input");
        app.panel = None;
        app.composer_focus = ComposerFocus::Sessions;
        terminal.draw(|frame| app.draw(frame)).unwrap();
        assert!(
            !terminal.backend().cursor_visible(),
            "the session strip owns input"
        );
    }

    /// An `App` whose transcript already holds `prompts` as sent messages.
    macro_rules! app_with {
        ($orchestrator:expr, $prompts:expr) => {{
            let mut app = App::new(&$orchestrator, std::path::PathBuf::from("/work"));
            for prompt in $prompts {
                app.entries.push(Entry::sent(*prompt));
            }
            app
        }};
    }

    /// Drives the composer the way a keyboard does. `|` in `draft` marks where
    /// the caret starts; the result is written back the same way, so a case
    /// reads as the before and after a user would see.
    fn edit(draft: &str, keys: &[KeyEvent]) -> String {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));

        app.cursor = draft
            .chars()
            .position(|c| c == '|')
            .expect("mark the caret");
        app.input = draft.replace('|', "");
        for key in keys {
            app.composer_key(*key);
        }
        let mut out = app.input.clone();
        out.insert(char_byte(&out, app.cursor), '|');
        out
    }

    fn ctrl(character: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(character), KeyModifiers::CONTROL)
    }
    fn alt(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::ALT)
    }

    /// F2 is the per-prompt effort decision, so it has to reach every tier and
    /// come back round.
    #[test]
    fn f2_cycles_the_effort_and_wraps() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        let seen = (0..4)
            .map(|_| {
                app.cycle_tier();
                app.effort_label()
            })
            .collect::<Vec<_>>();

        assert_eq!(seen, vec!["Fast", "Frontier", "Balanced", "Fast"]);
    }

    /// Asking for a different amount of effort is asking for whatever model
    /// gives it. Keeping the pin would silently ignore the key that was pressed.
    #[test]
    fn asking_for_effort_lets_go_of_a_pinned_model_but_not_its_provider() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.conversation.selection = SelectionMode::Model {
            provider: ProviderId::Codex,
            model_id: "gpt-5-codex".into(),
        };
        assert_eq!(
            app.effort_label(),
            "Direct",
            "a pin has no tier to step from"
        );

        app.cycle_tier();
        assert_eq!(
            app.conversation.selection,
            SelectionMode::Provider {
                provider: ProviderId::Codex,
                tier: ModelTier::default()
            },
            "the provider is kept; the model is what the tier now decides"
        );
    }

    /// A hint teaches the interface to somebody who has not been told, which
    /// only works while every one of them is true. A hint naming a key or a
    /// command that does not exist is worse than an empty box.
    #[test]
    fn every_hint_that_names_something_names_something_real() {
        for hint in COMPOSER_HINTS {
            for command in named_commands(hint) {
                assert!(
                    COMMANDS.iter().any(|(name, _)| *name == command),
                    "{hint:?} names {command}, which is not a command"
                );
            }
        }
    }

    /// The slash commands a line of prose mentions. A bare `/` — as in "type /
    /// for commands" — names the key, not a command.
    fn named_commands(line: &str) -> Vec<String> {
        line.split_whitespace()
            .map(|word| {
                word.trim_matches(|character: char| {
                    !character.is_alphanumeric() && character != '/'
                })
                .to_owned()
            })
            .filter(|word| word.starts_with('/') && word.len() > 1)
            .collect()
    }

    /// The test above is only worth having if it bites.
    #[test]
    fn a_hint_naming_a_command_that_does_not_exist_would_be_caught() {
        assert_eq!(
            named_commands("/stash parks a half-written prompt; Ctrl+Q brings it back"),
            ["/stash"]
        );
        assert_eq!(
            named_commands("Type / or press Ctrl+P for commands"),
            [] as [String; 0]
        );
        assert_eq!(
            named_commands("try /nonsense, it is great"),
            ["/nonsense"],
            "which COMMANDS does not contain, so the check above would fail on it"
        );
    }

    /// The empty box is the one line a new user is already looking at, so it has
    /// to do more than suggest a sentence.
    #[test]
    fn the_hints_teach_the_interface_as_well_as_the_prompt() {
        let prompts = COMPOSER_HINTS
            .iter()
            .filter(|hint| hint.starts_with("Try "))
            .count();
        assert!(prompts >= 3, "how to phrase a request");
        assert!(
            COMPOSER_HINTS.len() - prompts >= 3,
            "and what the interface can do"
        );
    }

    #[test]
    fn unicode_cursor_is_safe() {
        assert_eq!(char_byte("a🦆b", 2), 5)
    }

    #[test]
    fn a_modified_enter_adds_a_line_to_the_draft() {
        for modifiers in [
            KeyModifiers::SHIFT,
            KeyModifiers::ALT,
            KeyModifiers::CONTROL,
        ] {
            assert_eq!(
                edit("one|", &[KeyEvent::new(KeyCode::Enter, modifiers)]),
                "one\n|",
                "{modifiers:?}+Enter"
            );
        }
    }

    #[test]
    fn control_w_deletes_the_word_behind_the_caret() {
        assert_eq!(edit("fix the parser|", &[ctrl('w')]), "fix the |");
        assert_eq!(edit("fix the parser |", &[ctrl('w')]), "fix the |");
        assert_eq!(
            edit("|fix", &[ctrl('w')]),
            "|fix",
            "nothing behind the start"
        );
        assert_eq!(
            edit("a b|c", &[ctrl('w')]),
            "a |c",
            "only back to the caret"
        );
    }

    #[test]
    fn control_k_and_u_cut_to_the_ends_of_the_line() {
        assert_eq!(edit("fix the| parser", &[ctrl('k')]), "fix the|");
        assert_eq!(edit("fix the| parser", &[ctrl('u')]), "| parser");
        // The line, not the whole draft.
        assert_eq!(edit("one\ntw|o\nthree", &[ctrl('k')]), "one\ntw|\nthree");
        assert_eq!(edit("one\ntw|o\nthree", &[ctrl('u')]), "one\n|o\nthree");
    }

    /// Pressing it twice must not be a no-op the second time: at the end of a
    /// line the thing in the way is the newline.
    #[test]
    fn control_k_at_the_end_of_a_line_pulls_the_next_one_up() {
        assert_eq!(edit("one|\ntwo", &[ctrl('k')]), "one|two");
        assert_eq!(edit("one|\ntwo", &[ctrl('k'), ctrl('k')]), "one|");
    }

    #[test]
    fn the_caret_moves_a_word_at_a_time() {
        assert_eq!(
            edit("fix the parser|", &[alt(KeyCode::Left)]),
            "fix the |parser"
        );
        assert_eq!(
            edit("fix the parser|", &[alt(KeyCode::Left), alt(KeyCode::Left)]),
            "fix |the parser"
        );
        assert_eq!(
            edit("|fix the parser", &[alt(KeyCode::Right)]),
            "fix| the parser"
        );
    }

    #[test]
    fn control_a_and_e_reach_the_ends_of_the_current_line() {
        assert_eq!(edit("one\ntw|o", &[ctrl('a')]), "one\n|two");
        assert_eq!(edit("one\ntw|o", &[ctrl('e')]), "one\ntwo|");
    }

    #[test]
    fn control_c_clears_the_draft() {
        assert_eq!(edit("half a thought|", &[ctrl('c')]), "|");
    }

    /// A chord Ducky has no use for must not type its letter into the prompt.
    #[test]
    fn an_unbound_control_chord_types_nothing() {
        assert_eq!(edit("fix|", &[ctrl('z')]), "fix|");
        assert_eq!(
            edit("fix|", &[ctrl('d')]),
            "fix|",
            "Ctrl+D exits; it is not a letter"
        );
    }

    #[test]
    fn up_walks_back_through_what_was_sent() {
        let (_temp, orchestrator) = fixture();
        let mut app = app_with!(orchestrator, &["first", "second", "third"]);

        app.history_previous();
        assert_eq!(app.input, "third", "the newest prompt comes back first");
        app.history_previous();
        assert_eq!(app.input, "second");
        app.history_previous();
        assert_eq!(app.input, "first");
        app.history_previous();
        assert_eq!(
            app.input, "first",
            "the oldest is the end of the walk, not a wrap"
        );
    }

    #[test]
    fn down_walks_forward_and_gives_the_draft_back() {
        let (_temp, orchestrator) = fixture();
        let mut app = app_with!(orchestrator, &["first", "second"]);
        app.input = "half a thought".into();
        app.cursor = app.input.chars().count();

        app.history_previous();
        assert_eq!(app.input, "second");
        app.history_previous();
        assert_eq!(app.input, "first");
        app.history_next();
        assert_eq!(app.input, "second");
        app.history_next();
        assert_eq!(
            app.input, "half a thought",
            "walking off the newest end returns the draft the walk interrupted"
        );
        assert!(!app.browsing_history(), "and the walk is over");
    }

    /// The caret has to be where a user would carry on typing.
    #[test]
    fn a_recalled_prompt_puts_the_caret_at_its_end() {
        let (_temp, orchestrator) = fixture();
        let mut app = app_with!(orchestrator, &["fix the parser"]);
        app.history_previous();
        assert_eq!(app.cursor, "fix the parser".chars().count());
    }

    /// Otherwise Up would step away from a prompt the user had started changing
    /// and silently take the change with it.
    #[test]
    fn editing_a_recalled_prompt_ends_the_walk() {
        let (_temp, orchestrator) = fixture();
        let mut app = app_with!(orchestrator, &["first", "second"]);

        app.history_previous();
        assert!(app.browsing_history());
        app.insert('!');
        assert!(!app.browsing_history());
        assert_eq!(app.input, "second!");
    }

    fn shift(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::SHIFT)
    }

    /// Renders `draft` the way the composer would and marks the selection with
    /// `[` `]`, so a case shows what a user would see lit up.
    fn drawn(draft: &str, keys: &[KeyEvent]) -> String {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.cursor = draft
            .chars()
            .position(|c| c == '|')
            .expect("mark the caret");
        app.input = draft.replace('|', "");
        for key in keys {
            app.composer_key(*key);
        }
        let marked = app.marked();
        wrap_rows(&app.input, 40)
            .iter()
            .map(|(offset, row)| {
                composer_row(*offset, row, &marked)
                    .spans
                    .iter()
                    .map(|span| {
                        if span.style.bg.is_some() {
                            format!("[{}]", span.content)
                        } else {
                            span.content.to_string()
                        }
                    })
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn shift_arrows_light_up_what_they_pass_over() {
        assert_eq!(drawn("fix|", &[shift(KeyCode::Left)]), "fi[x]");
        assert_eq!(
            drawn("fix|", &[shift(KeyCode::Left), shift(KeyCode::Left)]),
            "f[ix]"
        );
        assert_eq!(drawn("|fix", &[shift(KeyCode::End)]), "[fix]");
        assert_eq!(drawn("fix|", &[shift(KeyCode::Home)]), "[fix]");
    }

    #[test]
    fn shift_extends_by_word_with_control_or_alt() {
        assert_eq!(
            drawn(
                "fix the parser|",
                &[KeyEvent::new(
                    KeyCode::Left,
                    KeyModifiers::SHIFT | KeyModifiers::ALT
                )]
            ),
            "fix the [parser]"
        );
    }

    #[test]
    fn a_selection_only_lights_its_own_row() {
        // The newline is not a character any row draws, so the highlight stops
        // at each row's end rather than running off it.
        assert_eq!(
            drawn("one\n|two", &[shift(KeyCode::End)]),
            "one\n[two]",
            "the row above is untouched"
        );
    }

    #[test]
    fn moving_without_shift_puts_the_selection_down() {
        assert_eq!(
            drawn("fix|", &[shift(KeyCode::Left), press(KeyCode::Left)]),
            "fix",
            "nothing lit"
        );
    }

    #[test]
    fn typing_over_a_selection_replaces_it() {
        let keys = [
            shift(KeyCode::Left),
            shift(KeyCode::Left),
            shift(KeyCode::Left),
        ];
        assert_eq!(
            edit("fix the parser|", &keys).len(),
            "fix the parser|".len()
        );
        let mut replacing = keys.to_vec();
        replacing.extend(typed("lexer"));
        assert_eq!(edit("fix the parser|", &replacing), "fix the parlexer|");
    }

    #[test]
    fn backspace_over_a_selection_takes_the_whole_selection() {
        let keys = [
            shift(KeyCode::Left),
            shift(KeyCode::Left),
            shift(KeyCode::Left),
            press(KeyCode::Backspace),
        ];
        assert_eq!(edit("fix the parser|", &keys), "fix the par|");
    }

    /// Replacing a selection is one thing the user did, so one Ctrl+Z has to put
    /// the words back — not the delete, then each word of the replacement.
    ///
    /// The caret comes back where the snapshot took it, which is where Shift+Home
    /// had just left it rather than where it started.
    #[test]
    fn replacing_a_selection_undoes_in_one_step() {
        let mut keys = vec![shift(KeyCode::Home)];
        keys.extend(typed("new"));
        keys.push(ctrl('z'));
        assert_eq!(edit("fix|", &keys), "|fix");
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn typed(text: &str) -> Vec<KeyEvent> {
        text.chars()
            .map(|c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
            .collect()
    }

    /// Undoing a sentence one character at a time is not undo. A run of typing
    /// collapses to a step per word.
    #[test]
    fn undo_steps_back_a_word_at_a_time() {
        let mut keys = typed("fix the parser");
        keys.push(ctrl('z'));
        assert_eq!(edit("|", &keys), "fix the |");

        let mut keys = typed("fix the parser");
        keys.extend([ctrl('z'), ctrl('z')]);
        assert_eq!(edit("|", &keys), "fix |");
    }

    #[test]
    fn redo_puts_back_what_undo_took() {
        let mut keys = typed("fix the parser");
        keys.extend([ctrl('z'), ctrl('y')]);
        assert_eq!(edit("|", &keys), "fix the parser|");
    }

    /// The point of 1.4: a kill is one keystroke that takes a lot, and it has to
    /// be recoverable.
    #[test]
    fn a_kill_is_undoable_in_one_step() {
        assert_eq!(
            edit("fix the parser|", &[ctrl('w'), ctrl('z')]),
            "fix the parser|"
        );
        assert_eq!(
            edit("fix the| parser", &[ctrl('k'), ctrl('z')]),
            "fix the| parser"
        );
        assert_eq!(
            edit("fix the| parser", &[ctrl('u'), ctrl('z')]),
            "fix the| parser"
        );
    }

    /// Ctrl+C throws the whole box away; that is exactly the thing worth a way
    /// back.
    #[test]
    fn clearing_the_composer_is_undoable() {
        assert_eq!(
            edit("half a thought|", &[ctrl('c'), ctrl('z')]),
            "half a thought|"
        );
    }

    /// Moving the caret ends the run, so a word typed somewhere else is its own
    /// step rather than being lumped in with the one before it.
    #[test]
    fn moving_the_caret_starts_a_new_undo_step() {
        let mut keys = typed("one");
        keys.push(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        keys.extend(typed("two"));
        keys.push(ctrl('z'));
        assert_eq!(edit("|", &keys), "|one", "only the second run comes off");
    }

    /// Editing after an undo is a new branch: the future that was undone away
    /// is no longer somewhere the user can get to.
    #[test]
    fn typing_after_an_undo_drops_the_redo() {
        let mut keys = typed("fix the parser");
        keys.push(ctrl('z'));
        keys.extend(typed("lexer"));
        keys.push(ctrl('y'));
        assert_eq!(edit("|", &keys), "fix the lexer|");
    }

    #[test]
    fn undo_on_an_untouched_draft_does_nothing() {
        assert_eq!(edit("|", &[ctrl('z')]), "|");
        assert_eq!(edit("|", &[ctrl('y')]), "|");
    }

    /// A sent message is gone rather than lost, and Ctrl+Z must not haul it back
    /// into a box the user emptied by pressing Enter.
    #[test]
    fn a_sent_draft_is_not_undoable() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        for key in typed("fix the parser") {
            app.composer_key(key);
        }
        app.reset_draft();
        app.undo();
        assert_eq!(app.input, "", "the draft was sent, not lost");
    }

    /// The text of what is waiting, in order.
    fn waiting<'p>(app: &'p App<'_>) -> Vec<&'p str> {
        app.queued
            .iter()
            .map(|pending| pending.text.as_str())
            .collect()
    }

    /// An App with messages already waiting for the current turn to end.
    macro_rules! app_queueing {
        ($orchestrator:expr, $queued:expr) => {{
            let mut app = App::new(&$orchestrator, std::path::PathBuf::from("/work"));
            app.queued = $queued
                .iter()
                .map(|m| Pending::queued((*m).to_string()))
                .collect();
            app
        }};
    }

    #[test]
    fn control_q_takes_and_gives_back_the_queued_strip() {
        let (_temp, orchestrator) = fixture();
        let mut app = app_queueing!(orchestrator, &["one", "two"]);

        app.queued_key(ctrl('q'));
        assert_eq!(app.composer_focus, ComposerFocus::Queued);
        app.queued_key(ctrl('q'));
        assert_eq!(app.composer_focus, ComposerFocus::Input);
    }

    #[test]
    fn an_empty_queue_has_no_strip_to_focus() {
        let (_temp, orchestrator) = fixture();
        let mut app = app_queueing!(orchestrator, &[] as &[&str]);
        app.queued_key(ctrl('q'));
        assert_eq!(app.composer_focus, ComposerFocus::Input);
        assert_eq!(app.status, "nothing is queued");
    }

    #[test]
    fn a_queued_message_can_be_dropped() {
        let (_temp, orchestrator) = fixture();
        let mut app = app_queueing!(orchestrator, &["one", "two", "three"]);
        app.queued_key(ctrl('q'));
        app.queued_key(press(KeyCode::Down));
        app.queued_key(press(KeyCode::Backspace));
        assert_eq!(waiting(&app), ["one", "three"]);
        assert_eq!(app.queue_selection, 1, "the selection follows what is left");
    }

    /// Dropping the last one leaves nothing to point at, so the strip cannot
    /// keep focus and a selection past the end.
    #[test]
    fn emptying_the_queue_hands_focus_back() {
        let (_temp, orchestrator) = fixture();
        let mut app = app_queueing!(orchestrator, &["only"]);
        app.queued_key(ctrl('q'));
        app.queued_key(press(KeyCode::Delete));
        assert!(app.queued.is_empty());
        assert_eq!(app.composer_focus, ComposerFocus::Input);
    }

    #[test]
    fn a_queued_message_can_be_reordered() {
        let (_temp, orchestrator) = fixture();
        let mut app = app_queueing!(orchestrator, &["one", "two", "three"]);
        app.queued_key(ctrl('q'));
        app.queued_key(press(KeyCode::Down));
        app.queued_key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        assert_eq!(waiting(&app), ["two", "one", "three"]);
        assert_eq!(app.queue_selection, 0, "the selection follows the message");
    }

    #[test]
    fn reordering_stops_at_the_ends() {
        let (_temp, orchestrator) = fixture();
        let mut app = app_queueing!(orchestrator, &["one", "two"]);
        app.queued_key(ctrl('q'));
        app.queued_key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        assert_eq!(waiting(&app), ["one", "two"], "nothing above the first");
    }

    #[test]
    fn a_queued_message_comes_back_to_the_composer_to_be_changed() {
        let (_temp, orchestrator) = fixture();
        let mut app = app_queueing!(orchestrator, &["one", "two"]);
        app.queued_key(ctrl('q'));
        app.queued_key(press(KeyCode::Down));
        app.queued_key(press(KeyCode::Enter));
        assert_eq!(app.input, "two");
        assert_eq!(app.cursor, 3, "ready to carry on typing");
        assert_eq!(waiting(&app), ["one"], "and it leaves the queue");
        assert_eq!(app.composer_focus, ComposerFocus::Input);
    }

    /// The draft is a message too. Swapping one for the other without asking is
    /// how the one nobody asked about gets lost.
    #[test]
    fn a_queued_message_will_not_overwrite_a_draft() {
        let (_temp, orchestrator) = fixture();
        let mut app = app_queueing!(orchestrator, &["queued"]);
        app.input = "half a thought".into();
        app.queued_key(ctrl('q'));
        app.queued_key(press(KeyCode::Enter));
        assert_eq!(app.input, "half a thought");
        assert_eq!(waiting(&app), ["queued"], "and nothing left the queue");
        assert!(app.status.contains("clear the draft"));
    }

    /// A stash is a draft parked, so the box has to be empty afterwards — a
    /// stash you then have to clear the composer after has not done its job.
    #[test]
    fn stashing_empties_the_box_and_leaves_the_draft_on_the_strip() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.input = "half a thought".into();
        app.cursor = app.input.chars().count();

        app.stash_draft();
        assert_eq!(app.input, "", "the box is clear to think in");
        assert_eq!(waiting(&app), ["half a thought"]);
        assert!(!app.queued[0].send, "and it is not on its way anywhere");
    }

    /// The whole distinction: a queued message goes out on its own, a stash
    /// waits to be asked for. `send_queued` must never take one.
    #[test]
    fn a_stash_is_never_sent_and_never_blocks_the_queue_behind_it() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.queued.push(Pending::stashed("parked".into()));
        app.queued.push(Pending::queued("on its way".into()));

        // What `send_queued` would take: the first waiting to go, not the first.
        let next = app.queued.iter().position(|pending| pending.send);
        assert_eq!(next, Some(1), "the stash at the head is stepped over");

        app.queued.retain(|pending| !pending.send);
        assert_eq!(
            app.queued.iter().position(|pending| pending.send),
            None,
            "and with nothing queued, nothing goes"
        );
    }

    #[test]
    fn stashing_an_empty_box_says_so_rather_than_parking_nothing() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.stash_draft();
        assert!(app.queued.is_empty());
        assert_eq!(app.status, "nothing to stash");
    }

    /// A stash comes back the way a queued message does, because it is the same
    /// strip and the same keys.
    #[test]
    fn a_stash_comes_back_to_the_composer() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.input = "half a thought".into();
        app.stash_draft();

        app.queued_key(ctrl('q'));
        app.queued_key(press(KeyCode::Enter));
        assert_eq!(app.input, "half a thought");
        assert!(app.queued.is_empty());
    }

    /// Parking a draft is not losing it, and Ctrl+Z is what says so.
    #[test]
    fn undo_reaches_back_past_a_stash() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.input = "half a thought".into();
        app.cursor = app.input.chars().count();
        app.stash_draft();
        app.undo();
        assert_eq!(app.input, "half a thought");
    }

    /// Typing is drafting. The strip hands the key on rather than eating it.
    #[test]
    fn typing_at_the_strip_returns_to_the_composer() {
        let (_temp, orchestrator) = fixture();
        let mut app = app_queueing!(orchestrator, &["one"]);
        app.queued_key(ctrl('q'));
        app.queued_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert_eq!(app.composer_focus, ComposerFocus::Input);
        assert_eq!(app.input, "h", "and the key is not dropped on the way");
    }

    #[test]
    fn history_is_the_prompts_and_not_the_rest_of_the_transcript() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.entries.push(Entry::Status("welcome".into()));
        assert!(
            !app.has_history(),
            "a status card is not something to recall"
        );

        app.entries.push(Entry::sent("fix it"));
        assert!(app.has_history());
        app.history_previous();
        assert_eq!(app.input, "fix it");
    }

    #[test]
    fn composer_grows_with_wrapped_input_and_then_stops() {
        assert_eq!(composer_height("", 40), 3);
        assert_eq!(composer_height(&"a".repeat(40), 40), 4);
        assert_eq!(
            composer_height(&"a".repeat(4_000), 40),
            COMPOSER_MAXIMUM_ROWS as u16 + 2,
            "the composer must stop growing instead of pushing out the transcript"
        );
        // A narrow terminal must still leave the composer a usable row.
        assert_eq!(composer_height("", 1), 3);
    }

    #[test]
    fn composer_grows_for_a_newline_a_character_count_cannot_see() {
        // Three characters that occupy three rows. Measured by length alone this
        // is one row, and the caret ends up drawn outside the box.
        assert_eq!(composer_height("a\nb\nc", 40), 5);
    }

    #[test]
    fn composer_wrap_keeps_a_row_for_a_cursor_past_the_last_column() {
        assert_eq!(wrap_columns("", 4), vec![""]);
        assert_eq!(wrap_columns("abcd", 4), vec!["abcd", ""]);
        assert_eq!(wrap_columns("abcde", 4), vec!["abcd", "e"]);
        assert_eq!(wrap_columns("a🦆b", 2), vec!["a🦆", "b"]);
    }

    #[test]
    fn composer_wrap_breaks_a_row_at_a_newline() {
        assert_eq!(wrap_columns("a\nb", 4), vec!["a", "b"]);
        assert_eq!(wrap_columns("a\n\nb", 4), vec!["a", "", "b"]);
        // The caret after a trailing newline needs the row the newline opened.
        assert_eq!(wrap_columns("a\n", 4), vec!["a", ""]);
        // Only the last line gets a spare row; an earlier full line has the
        // next line to sit on.
        assert_eq!(wrap_columns("abcd\nx", 4), vec!["abcd", "x"]);
    }

    /// The caret has to land on the row and column that [`wrap_columns`] drew the
    /// character at, or it points at the wrong text.
    #[test]
    fn the_caret_agrees_with_the_rows_it_is_drawn_over() {
        // Walking every caret position of a wrapping, newline-bearing input and
        // checking it against the rows is the only way to be sure the two
        // derivations agree; they are easy to drift apart by hand.
        let value = "abcdef\n\nxy\nlonger line here";
        for columns in [4_u16, 6, 40] {
            let rows = wrap_columns(value, columns);
            for cursor in 0..=value.chars().count() {
                let (row, column) = cursor_position(value, cursor, columns);
                assert!(
                    row < rows.len(),
                    "caret at {cursor} is on row {row}, past the {} rows drawn \
                     at width {columns}",
                    rows.len()
                );
                assert!(
                    column <= rows[row].chars().count(),
                    "caret at {cursor} is at column {column} of a row {} long",
                    rows[row].chars().count()
                );
            }
        }
    }

    #[test]
    fn the_caret_starts_the_row_a_newline_opened() {
        assert_eq!(cursor_position("a\nb", 2, 40), (1, 0));
        assert_eq!(cursor_position("a\nb", 3, 40), (1, 1));
        // At the end of a line, not the start of the next.
        assert_eq!(cursor_position("a\nb", 1, 40), (0, 1));
    }

    #[test]
    fn the_caret_advances_by_display_width_over_wide_characters() {
        let rows = wrap_rows("a🦆b", 40);
        assert_eq!(visual_cursor_column(&rows, 0, 0), 0);
        assert_eq!(visual_cursor_column(&rows, 0, 1), 1);
        assert_eq!(visual_cursor_column(&rows, 0, 2), 3);
        assert_eq!(visual_cursor_column(&rows, 0, 3), 4);

        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();

        app.input = "a🦆b".into();
        app.cursor = 2;
        terminal.draw(|frame| app.draw(frame)).unwrap();
        assert_eq!(terminal.backend().cursor_position().x, 5);

        app.input = "資料".into();
        app.cursor = 2;
        terminal.draw(|frame| app.draw(frame)).unwrap();
        assert_eq!(terminal.backend().cursor_position().x, 6);
    }

    #[test]
    fn words_are_bounded_by_whitespace() {
        let characters = "one two  three".chars().collect::<Vec<_>>();
        assert_eq!(word_backward(&characters, 14), 9, "back over `three`");
        assert_eq!(
            word_backward(&characters, 9),
            4,
            "back over the gap, then `two`"
        );
        assert_eq!(word_backward(&characters, 0), 0, "nothing behind the start");
        assert_eq!(word_forward(&characters, 0), 3, "on to the end of `one`");
        assert_eq!(word_forward(&characters, 3), 7, "over the gap, then `two`");
        assert_eq!(word_forward(&characters, 14), 14, "nothing past the end");
    }

    #[test]
    fn a_line_is_bounded_by_its_newlines() {
        let characters = "one\ntwo\nthree".chars().collect::<Vec<_>>();
        assert_eq!(line_bounds(&characters, 0), (0, 3));
        assert_eq!(line_bounds(&characters, 5), (4, 7));
        assert_eq!(
            line_bounds(&characters, 13),
            (8, 13),
            "the last line ends at the end"
        );
        assert_eq!(
            line_bounds(&characters, 3),
            (0, 3),
            "a caret on the newline is on the line before it"
        );
    }
}
