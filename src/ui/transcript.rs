//! The conversation as it is drawn: entries, agents, and their sub-agents.

use super::logo::provider_logo;
use super::*;
/// Ducky's small hello before the first prompt. It lives in the transcript,
/// rather than becoming a persistent header, so the conversation keeps the
/// screen to itself once work begins.
pub(super) const WELCOME: &str =
    "Quack! Ducky is ready.\n\n  _\n>(o )___\n ( ._> /\n  `---'  Type / to browse commands.";

/// One block of the transcript.
///
/// An agent run is kept as the tree the provider narrated, not as text, so the
/// renderer can nest a sub-agent under the tool call that spawned it and keep
/// updating it while it runs. Ducky's reviewer is a `Run` like any other.
pub(super) enum Entry {
    /// A prompt that was sent, and when. `at` is `None` for one read back from a
    /// record that did not say — see [`crate::session::Turn::at`].
    User {
        text: String,
        images: Vec<crate::provider::ImageAttachment>,
        at: Option<DateTime<Utc>>,
        /// Which turn of the conversation this prompt started, once one was
        /// recorded for it.
        ///
        /// `None` while the turn is still running, and `None` for ever if it
        /// failed or was cancelled — those leave a prompt in the transcript with
        /// no turn behind it, which is exactly right (it was asked) and exactly
        /// why the two cannot be matched up by counting. `/fork` needs to know
        /// which turn a prompt is, and this is the only place that knows.
        turn: Option<usize>,
    },
    Status(String),
    /// Boxed: a run carries a whole agent tree, and most entries are a line of
    /// text.
    Run(Box<AgentRun>),
}

impl Entry {
    /// A prompt sent right now, whose turn has not happened yet.
    pub(super) fn sent(text: impl Into<String>) -> Self {
        Entry::User {
            text: text.into(),
            images: Vec::new(),
            at: Some(Utc::now()),
            turn: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScrollState {
    Follow,
    Manual { line: usize, wrapped: u16 },
}

/// What the transcript unfolds.
///
/// Three things fold by default, and each is here for the same reason: it is
/// noise in the common case and the only thing that matters in the rare one.
/// They are separate switches because the rare cases have nothing to do with
/// each other — reading an agent's reasoning, debugging a transport, and reading
/// a long snippet are three different jobs, and one switch over all three serves
/// none of them.
///
/// `/details` was that one switch. It called itself "raw provider events" and
/// governed only the thinking: the protocol lines every provider reports were
/// collected into `AgentRun::notes` and drawn nowhere at all.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Details {
    /// The reasoning, and the narration an agent produced on its way to acting.
    pub(super) thinking: bool,
    /// What the provider said that was about the transport rather than the task.
    pub(super) protocol: bool,
    /// A fenced code block long enough to bury the conversation around it.
    pub(super) code: bool,
}

impl Details {
    /// Whether anything folded is being shown.
    pub(super) fn any(self) -> bool {
        self.thinking || self.protocol || self.code
    }

    /// The state a bare `/details` moves to: all of it, or none of it.
    pub(super) fn toggled(self) -> Self {
        let on = !self.any();
        Details {
            thinking: on,
            protocol: on,
            code: on,
        }
    }

    /// What is shown, named. Built from the fields rather than written out, so a
    /// fourth switch cannot leave a stale sentence behind.
    pub(super) fn label(self) -> String {
        let shown = [
            (self.thinking, "thinking"),
            (self.protocol, "protocol"),
            (self.code, "code"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect::<Vec<_>>();
        match shown.split_last() {
            None => "all folded".into(),
            Some((last, [])) => format!("{last} shown"),
            Some((last, rest)) => format!("{} and {last} shown", rest.join(", ")),
        }
    }
}

/// How big a change is, in the terms the provider gave it.
///
/// Counted from what was reported rather than from the file on disk: Ducky is
/// saying what the provider said it did, and the two can differ — an edit that
/// failed to apply is still an edit the provider announced.
fn edit_scale(change: &FileChange) -> String {
    match change {
        FileChange::Patch(diff) => {
            let (added, removed) = patch_counts(diff);
            format!("+{added} -{removed}")
        }
        FileChange::Replacement { before, after } => {
            format!("+{} -{}", after.lines().count(), before.lines().count())
        }
        FileChange::Written(contents) => format!("+{}", contents.lines().count()),
        FileChange::Deleted => "removed".into(),
    }
}

/// Added and removed lines in a unified diff. `+++`/`---` are the file headers,
/// not content, and are not counted.
fn patch_counts(diff: &str) -> (usize, usize) {
    diff.lines().fold((0, 0), |(added, removed), line| {
        if line.starts_with("+++") || line.starts_with("---") {
            (added, removed)
        } else if line.starts_with('+') {
            (added + 1, removed)
        } else if line.starts_with('-') {
            (added, removed + 1)
        } else {
            (added, removed)
        }
    })
}

/// The time on a message's header, when there is one to show and the user has
/// asked for it.
///
/// Beside the label rather than aligned to the right margin. The transcript is
/// built without knowing how wide it will be drawn — it is the same text `/copy`
/// hands to the clipboard — and a column padded to a guess is a column that
/// breaks at every other width.
fn moment(at: Option<DateTime<Utc>>) -> Option<Span<'static>> {
    at.map(|at| {
        Span::styled(
            format!("  {}", format_moment(at)),
            Style::default().fg(theme().text_subtle),
        )
    })
}

/// The words beside the provider logo. A reviewer is named, because that is the
/// case the role exists for. OpenCode has no logo file, so its name stands in.
fn answer_caption(run: &AgentRun, logo: bool) -> String {
    let role = match run.role {
        RunRole::Primary => None,
        RunRole::Reviewer => Some("reviewer".to_owned()),
    };
    let provider = (!logo).then(|| provider_title(run.provider).to_owned());
    let model = run
        .root
        .model
        .as_ref()
        .map(|model| model.display_name.clone());
    [role, provider, model]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// One provider run: who answered, what they said, and what they delegated.
pub(super) fn draw_run(
    run: &AgentRun,
    details: Details,
    timestamps: bool,
    spinner: &str,
    out: &mut Text<'static>,
) {
    // "primary" is the answering agent, as opposed to a reviewer. It is the
    // usual case, so the header does not say it. The provider is its logo from
    // `assets/providers`, not its name; the model name is what the provider
    // reported, and a restored turn has none to invent.
    let logo = provider_logo(run.provider);
    let caption = answer_caption(run, logo.is_some());
    let color = match run.role {
        RunRole::Primary => provider_color(run.provider),
        RunRole::Reviewer => theme().accent,
    };
    let rows = logo.as_ref().map(|rows| rows.len()).unwrap_or(1).max(1);
    // The mark is one row, so the model name sits on that same line.
    let caption_row = rows / 2;
    for index in 0..rows {
        let mut header = Vec::new();
        if let Some(row) = logo.as_ref().and_then(|rows| rows.get(index)) {
            header.extend(row.spans.clone());
            header.push(Span::raw(" "));
        }
        if index == caption_row {
            if !caption.is_empty() {
                header.push(Span::styled(
                    caption.clone(),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ));
            }
            if run.state == State::Running {
                header.push(Span::styled(
                    format!("  {spinner} thinking"),
                    Style::default().fg(theme().text_subtle),
                ));
            }
            // A run always knows when it started — the tree records it and the
            // store keeps it — so a restored answer can say when it was given
            // even where the prompt above it cannot.
            header.extend(moment(timestamps.then_some(run.root.started_at)));
        }
        if header.is_empty() {
            header.push(Span::raw(""));
        }
        out.push_line(Line::from(header));
    }

    draw_nodes(&run.root, 0, details, spinner, out);
    draw_protocol(run, details, out);

    if run.state != State::Running {
        let usage = run.usage();
        let elapsed = run.root.elapsed();
        // A run restored from a provider's history was not timed here and
        // cost nothing here. Reporting "answered in 0ms" would be a lie.
        if elapsed.is_zero() && usage.output_tokens == 0 {
            return;
        }
        let mut footer = format!("  ↳ answered in {}", format_elapsed(elapsed));
        if run.usage_reported() {
            footer.push_str(&format!(
                " · {} in · {} out",
                compact_number(usage.input_tokens + usage.cache_tokens),
                compact_number(usage.output_tokens)
            ));
        }
        if run.state == State::Failed {
            footer.push_str(" · stopped");
        }
        out.push_line(Line::styled(
            footer,
            Style::default().fg(theme().text_subtle),
        ));
    }
}

/// What the provider said that was about the transport rather than the task.
///
/// These arrive as `RunEvent::Note` from every transcode and have been collected
/// into `AgentRun::notes` — and drawn nowhere — since the field was added. This
/// is the half of `/details` that was missing: the command described itself as
/// toggling "raw provider events" while showing none.
///
/// Folded like the thinking is, and for the same reason: it is here for the one
/// session in fifty where a transport is misbehaving, and it is noise in the
/// other forty-nine.
fn draw_protocol(run: &AgentRun, details: Details, out: &mut Text<'static>) {
    if run.notes.is_empty() {
        return;
    }
    if !details.protocol {
        out.push_line(Line::styled(
            format!("  ▸ {} protocol", run.notes.len()),
            Style::default().fg(theme().text_subtle),
        ));
        return;
    }
    out.push_line(Line::styled(
        format!("  ▾ {} protocol", run.notes.len()),
        Style::default()
            .fg(theme().text_subtle)
            .add_modifier(Modifier::BOLD),
    ));
    for note in &run.notes {
        for line in note.lines() {
            out.push_line(Line::styled(
                format!("    {line}"),
                Style::default().fg(theme().text_subtle),
            ));
        }
    }
}

/// Fold the thinking an agent narrated before it acted into one toggle.
///
/// Reasoning, and the prose an agent says on its way to doing something, are
/// noise once the action has happened: `▸ thinking` stands in for the lot, and
/// `/details` expands it. The buffer is drained so the next span of thinking —
/// after the next action — gets its own toggle.
fn draw_thinking(buffer: &mut String, pad: &str, details: Details, out: &mut Text<'static>) {
    let thinking = std::mem::take(buffer);
    if thinking.trim().is_empty() {
        return;
    }
    if !details.thinking {
        out.push_line(Line::styled(
            format!("{pad}▸ thinking"),
            Style::default().fg(theme().text_subtle),
        ));
        return;
    }
    out.push_line(Line::styled(
        format!("{pad}▾ thinking"),
        Style::default()
            .fg(theme().text_subtle)
            .add_modifier(Modifier::BOLD),
    ));
    for line in thinking.lines() {
        out.push_line(Line::styled(
            format!("{pad}  {line}"),
            Style::default()
                .fg(theme().text_subtle)
                .add_modifier(Modifier::ITALIC),
        ));
    }
}

/// What an agent did, in order. Sub-agents nest; everything else is a line.
pub(super) fn draw_nodes(
    agent: &Agent,
    depth: usize,
    details: Details,
    spinner: &str,
    out: &mut Text<'static>,
) {
    let pad = "  ".repeat(depth + 1);
    // Where the agent last *did* something. Prose after it is the answer and
    // stays; prose before it was thinking-out-loud and folds away.
    let last_action = agent
        .nodes
        .iter()
        .rposition(|node| matches!(node, Node::Tool(_) | Node::Agent(_) | Node::Interaction(_)));
    let mut thinking = String::new();
    for (index, node) in agent.nodes.iter().enumerate() {
        // Reasoning is always thinking; narration is thinking only while there
        // is still an action ahead of it.
        let folds = match node {
            Node::Reasoning(_) => true,
            Node::Text(_) => last_action.is_some_and(|last| index < last),
            _ => false,
        };
        if let (true, Node::Reasoning(text) | Node::Text(text)) = (folds, node) {
            if !thinking.is_empty() {
                thinking.push('\n');
            }
            thinking.push_str(text);
            continue;
        }
        // Any real content flushes the thinking that led up to it.
        draw_thinking(&mut thinking, &pad, details, out);
        match node {
            Node::Text(text) => {
                // The answer is prose the user reads: render its markdown so
                // `code`, **bold**, *italic*, headings and bullets land as style
                // rather than as literal punctuation.
                for line in markdown::markdown_lines(text, details.code) {
                    let mut spans = vec![Span::raw(pad.clone())];
                    spans.extend(line.spans);
                    out.push_line(Line::from(spans));
                }
            }
            // Handled above by the fold; a non-folding reasoning node cannot
            // occur, but the match must be total.
            Node::Reasoning(_) => {}
            // One line in the transcript, because the transcript is the
            // narrative: the change itself is the diff viewer's to show.
            Node::Edit(edit) => {
                out.push_line(Line::from(vec![
                    Span::raw(pad.clone()),
                    Span::styled("± ", Style::default().fg(theme().warning)),
                    Span::styled(edit.file.clone(), Style::default().fg(theme().text_muted)),
                    Span::styled(
                        format!("  {}", edit_scale(&edit.change)),
                        Style::default().fg(theme().text_subtle),
                    ),
                ]));
            }
            Node::Interaction(interaction) => {
                let title = match &interaction.request.kind {
                    crate::agent::interaction::InteractionKind::Questions { .. } => "question",
                    crate::agent::interaction::InteractionKind::Approval { .. } => "approval",
                    crate::agent::interaction::InteractionKind::PlanReview { .. } => "plan review",
                };
                // An answered question is history, and history is not urgent. It
                // stays in the transcript — the decision is part of what happened
                // — but it stops shouting, and it stops claiming to be waiting.
                let (glyph, answer, style) = match &interaction.answer {
                    None => (
                        "…",
                        "waiting on you".to_owned(),
                        Style::default()
                            .fg(theme().warning)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Some(answer) => (
                        "·",
                        answer.clone(),
                        Style::default().fg(theme().text_subtle),
                    ),
                };
                out.push_line(Line::styled(
                    format!("{pad}{glyph} {title} · {answer}"),
                    style,
                ));
            }
            Node::Tool(tool) => {
                let (glyph, color) = match tool.outcome {
                    None => (spinner, theme().warning),
                    Some(ToolOutcome::Ok) => ("✓", theme().success),
                    Some(ToolOutcome::Failed) => ("✗", theme().error),
                };
                out.push_line(Line::from(vec![
                    Span::styled(format!("{pad}{glyph} "), Style::default().fg(color)),
                    Span::styled(tool.name.clone(), Style::default().fg(theme().info)),
                    Span::styled(
                        format!("  {}", compact_title(&tool.summary, 60)),
                        Style::default().fg(theme().text_subtle),
                    ),
                ]));
            }
            Node::Agent(child) => draw_agent(child, depth, details, spinner, out),
        }
    }
    // Reasoning that trails the last action never met a flushing node above.
    draw_thinking(&mut thinking, &pad, details, out);
}

/// A sub-agent, drawn inside the caller's narrative where it was spawned.
///
/// It keeps Ducky's existing card gutter, so a delegated task reads as part
/// of the conversation rather than as a foreign panel. While it works, it is
/// open and streaming; once it reports back it folds down to one line, since
/// what matters then is the caller's answer.
pub(super) fn draw_agent(
    agent: &Agent,
    depth: usize,
    details: Details,
    spinner: &str,
    out: &mut Text<'static>,
) {
    let pad = "  ".repeat(depth + 1);
    let title = [
        agent.kind.clone(),
        Some(agent.label.clone()),
        agent.model.as_ref().map(|model| model.display_name.clone()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");

    let mut summary = Vec::new();
    let tools = agent
        .nodes
        .iter()
        .filter(|node| matches!(node, Node::Tool(_)))
        .count();
    if tools > 0 {
        summary.push(format!("{tools} tool{}", if tools == 1 { "" } else { "s" }));
    }
    if agent.usage.output_tokens > 0 {
        summary.push(format!("{} out", compact_number(agent.usage.output_tokens)));
    }
    summary.push(format_elapsed(agent.elapsed()));
    let summary = summary.join(" · ");

    if agent.collapsed && !details.thinking {
        out.push_line(Line::from(vec![
            Span::styled(
                format!("{pad}▸ {title}"),
                Style::default()
                    .fg(theme().info)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  {summary}"),
                Style::default().fg(theme().text_subtle),
            ),
        ]));
        return;
    }

    let state = match agent.state {
        State::Running => format!("{spinner} running"),
        State::Done => "done".into(),
        State::Failed => "stopped".into(),
    };
    out.push_line(Line::from(vec![
        Span::styled(
            format!("{pad}┌─ {title} "),
            Style::default()
                .fg(theme().info)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("· {state} ─"),
            Style::default().fg(theme().text_subtle),
        ),
    ]));

    // The gutter has to sit under the card's own corner, so the agent's insides
    // are laid out relative to the card and the gutter supplies the indent.
    let mut body = Text::default();
    draw_nodes(agent, 0, details, spinner, &mut body);
    for line in body.lines {
        let mut spans = vec![Span::styled(
            format!("{pad}│"),
            Style::default().fg(theme().info),
        )];
        spans.extend(line.spans);
        out.push_line(Line::from(spans));
    }

    out.push_line(Line::styled(
        format!("{pad}└─ {summary}"),
        Style::default().fg(theme().text_subtle),
    ));
}
/// Stretch a status card's top or bottom rule to the transcript width.
///
/// The rule is stored short — `┌─ Title ─` and `└────────` — because the card
/// is built before anyone knows the terminal. Drawn that way, the footer is a
/// stub under a longer title and the card never closes. Fitting it here keeps
/// the stored text stable and gives the screen one rule of the width it has.
fn fit_status_rule(line: &str, width: u16) -> String {
    let width = usize::from(width.max(1));
    let Some(title) = line.strip_prefix("┌─ ") else {
        return format!("└{}", "─".repeat(width.saturating_sub(1)));
    };
    let title = title.trim_end_matches(['─', ' ']);
    let prefix = if title.is_empty() {
        "┌".to_owned()
    } else {
        format!("┌─ {title} ")
    };
    let prefix_width = prefix.chars().count();
    if prefix_width >= width {
        let keep = width.saturating_sub(1);
        let mut clipped: String = prefix.chars().take(keep).collect();
        clipped.push('…');
        return clipped;
    }
    format!("{prefix}{}", "─".repeat(width - prefix_width))
}

/// Wrap before adding the card's gutter, so every visual row owns its border.
fn status_rows(text: &str, width: u16) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut columns = 0;
    for character in text.chars() {
        let character_width = Span::raw(character.to_string()).width();
        if columns + character_width > usize::from(width) && !row.is_empty() {
            rows.push(std::mem::take(&mut row));
            columns = 0;
        }
        row.push(character);
        columns += character_width;
    }
    rows.push(row);
    rows
}

impl<'a> App<'a> {
    /// The transcript follows the bottom of the conversation, so it shows the
    /// latest lines whatever height it is given.
    pub(super) fn draw_transcript(&self, frame: &mut Frame, outer: Rect) {
        let area = outer.inner(Margin {
            horizontal: 1,
            vertical: 0,
        });
        // Everything the keys need to know about the shape of this, which only
        // the draw is ever told. See `Measured`.
        let blocks = self.transcript_blocks();
        let mut anchors = Vec::with_capacity(blocks.len() + 1);
        let mut line_anchors = Vec::new();
        let mut row: u16 = 0;
        let mut transcript = Text::default();
        for (index, block) in blocks.into_iter().enumerate() {
            anchors.push(row);
            let status = matches!(self.entries.get(index), Some(Entry::Status(_)));
            for line in block.lines {
                // One anchor per original line, independent of terminal width.
                // Card continuation rows belong to that same logical line.
                line_anchors.push(row);
                let rows = if status {
                    let content = line
                        .spans
                        .iter()
                        .map(|span| span.content.as_ref())
                        .collect::<String>();
                    if content.starts_with('┌') || content.starts_with('└') {
                        let style = line
                            .spans
                            .first()
                            .map(|span| line.style.patch(span.style))
                            .unwrap_or(line.style);
                        Some(vec![Line::styled(
                            fit_status_rule(&content, area.width),
                            style,
                        )])
                    } else {
                        content.strip_prefix("│ ").map(|body| {
                            status_rows(body, area.width.saturating_sub(2).max(1))
                                .into_iter()
                                .map(|body| {
                                    Line::styled(
                                        format!("│ {body}"),
                                        Style::default().fg(theme().text_subtle),
                                    )
                                })
                                .collect::<Vec<_>>()
                        })
                    }
                } else {
                    // The width is only known here. Reflow before the paragraph
                    // wraps, or the next row starts at the left edge.
                    Some(reflow_line(line.clone(), area.width))
                };
                for line in rows.unwrap_or_else(|| vec![line]) {
                    row = row.saturating_add(wrapped_height(
                        &Paragraph::new(line.clone()).wrap(Wrap { trim: false }),
                        area.width,
                    ));
                    transcript.push_line(line);
                }
            }
        }
        anchors.push(row);
        *self.measured.borrow_mut() = Measured {
            height: area.height,
            anchors,
            line_anchors,
        };

        let transcript = Paragraph::new(transcript).wrap(Wrap { trim: false });
        let height = wrapped_height(&transcript, area.width);
        let scroll_offset = self.measured.borrow().offset(self.scroll);
        frame.render_widget(transcript.scroll((scroll_offset, 0)), area);
        self.draw_text_selection(frame, area);
        self.draw_scrollbar(frame, outer, height, scroll_offset);
        self.draw_focus_mark(frame, outer, area, scroll_offset);
    }

    /// A bar down the margin beside the message a jump landed on.
    ///
    /// In the margin rather than in the text, so that marking a message does not
    /// move it: a highlight that reflows the thing it points at is a highlight
    /// that has to be read twice. The message is already at the top of the
    /// screen — the mark is there to say which of what follows is it, and where
    /// it ends.
    fn draw_focus_mark(&self, frame: &mut Frame, outer: Rect, area: Rect, offset: u16) {
        let Some(focused) = self.focused else {
            return;
        };
        let measured = self.measured.borrow();
        let (Some(top), Some(bottom)) = (
            measured.anchors.get(focused).copied(),
            measured.anchors.get(focused + 1).copied(),
        ) else {
            return;
        };
        let buffer = frame.buffer_mut();
        for content_row in top..bottom {
            // The row this lands on, once the transcript has been scrolled.
            let Some(screen) = content_row.checked_sub(offset) else {
                continue; // scrolled off the top
            };
            if screen >= area.height {
                break; // and everything after this is off the bottom
            }
            if let Some(cell) = buffer.cell_mut((outer.x, area.y + screen)) {
                cell.set_symbol("▌")
                    .set_style(Style::default().fg(theme().primary));
            }
        }
    }

    /// How far through a long conversation you are, in the column the transcript
    /// already leaves empty on its right.
    ///
    /// Drawn only when there is something to scroll, and so not given a key to
    /// toggle it. A gutter that appears exactly when it has something to say is
    /// already doing what a toggle would be for, and the toggle would be one
    /// more key to learn, document, and remember the state of — for one column.
    fn draw_scrollbar(&self, frame: &mut Frame, outer: Rect, height: u16, offset: u16) {
        if height <= outer.height || outer.height < 2 {
            return;
        }
        let gutter = Rect {
            x: outer.right().saturating_sub(1),
            y: outer.y,
            width: 1,
            height: outer.height,
        };
        let mut state = ScrollbarState::new(height as usize)
            .position(offset as usize)
            .viewport_content_length(outer.height as usize);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                // No arrows: they are two more rows of chrome that say what the
                // track already says, and nothing can click them.
                .begin_symbol(None)
                .end_symbol(None)
                // A light track rather than the default double rule, which is
                // louder than the conversation it sits beside.
                .track_symbol(Some("│"))
                .thumb_symbol("█")
                .track_style(Style::default().fg(theme().border_subtle))
                .thumb_style(Style::default().fg(theme().text_subtle)),
            gutter,
            &mut state,
        );
    }

    /// The transcript, joined up: what is drawn, and what `/copy` offers.
    pub(super) fn transcript(&self) -> Text<'static> {
        let mut transcript = Text::default();
        for block in self.transcript_blocks() {
            transcript.lines.extend(block.lines);
        }
        transcript
    }

    /// The transcript as one block of text per entry, in order.
    ///
    /// Kept apart rather than built as one wall because a block is the message
    /// unit the transcript never had: its height is what says where the next one
    /// starts on screen, and that is exactly what a jump to a message needs.
    /// Ratatui wraps each line on its own, so the blocks' heights sum to the
    /// whole — which is what makes measuring them one at a time honest.
    fn transcript_blocks(&self) -> Vec<Text<'static>> {
        let mut blocks = Vec::with_capacity(self.entries.len() + 1);
        for entry in &self.entries {
            let mut block = Text::default();
            self.draw_entry(entry, &mut block);
            block.push_line("");
            blocks.push(block);
        }
        if let Some(block) = self.routing_block() {
            blocks.push(block);
        }
        blocks
    }

    pub(super) fn draw_entry(&self, entry: &Entry, transcript: &mut Text<'static>) {
        match entry {
            Entry::Status(text) => {
                if text == WELCOME {
                    transcript.push_line(Line::styled(
                        "┌─ Quack! Ducky is ready. ─",
                        Style::default().fg(theme().warning),
                    ));
                    for line in self.startup_duck() {
                        transcript.push_line(Line::styled(
                            format!("│ {line}"),
                            Style::default().fg(theme().text_subtle),
                        ));
                    }
                    transcript.push_line(Line::styled(
                        "│ Type / to browse commands.",
                        Style::default().fg(theme().text_subtle),
                    ));
                    transcript.push_line(Line::styled(
                        "└────────",
                        Style::default().fg(theme().warning),
                    ));
                    return;
                }
                let mut lines = text.lines();
                let title = lines.next().unwrap_or("Status");
                transcript.push_line(Line::styled(
                    format!("┌─ {title} ─"),
                    Style::default().fg(theme().warning),
                ));
                for line in lines {
                    transcript.push_line(Line::styled(
                        format!("│ {line}"),
                        Style::default().fg(theme().text_subtle),
                    ));
                }
                transcript.push_line(Line::styled(
                    "└────────",
                    Style::default().fg(theme().warning),
                ));
            }
            Entry::User { text, at, turn, .. } => {
                let mut header = vec![Span::styled(
                    "you",
                    Style::default()
                        .fg(theme().success)
                        .add_modifier(Modifier::BOLD),
                )];
                // A turn whose file changes are currently taken back. Said on
                // the prompt because that is the thing `/rewind` acts on, and
                // said at all because a conversation you can read but whose
                // files no longer match it is a conversation that lies.
                if turn.is_some_and(|turn| {
                    self.conversation
                        .turns
                        .get(turn)
                        .is_some_and(|turn| turn.reverted)
                }) {
                    header.push(Span::styled(
                        "  ⟲ rewound",
                        Style::default().fg(theme().warning),
                    ));
                }
                header.extend(moment(self.timestamps.then_some(*at).flatten()));
                transcript.push_line(Line::from(header));
                for line in text.lines() {
                    transcript.push_line(Line::raw(line.to_owned()));
                }
            }
            Entry::Run(run) => draw_run(
                run,
                self.details,
                self.timestamps,
                self.spinner(),
                transcript,
            ),
        }
    }

    /// Once a provider is running, the run draws its own live header and spinner
    /// in the transcript above, so there is nothing to add here. Routing happens
    /// before any run exists, and is the one moment Ducky has to speak for
    /// itself.
    fn routing_block(&self) -> Option<Text<'static>> {
        let run = self.active_run.as_ref()?;
        if run.phase != RunPhase::Routing {
            return None;
        }
        let mut transcript = Text::default();
        {
            transcript.push_line(Line::styled(
                "ducky",
                Style::default()
                    .fg(theme().primary)
                    .add_modifier(Modifier::BOLD),
            ));
            transcript.push_line(Line::from(vec![
                Span::styled(
                    format!("{} ", self.spinner()),
                    Style::default().fg(theme().primary),
                ),
                Span::styled(
                    "Paddling through providers and choosing a model",
                    Style::default().add_modifier(Modifier::BOLD),
                ),
            ]));
            transcript.push_line(Line::styled(
                format!(
                    "  {} · Esc to cancel",
                    format_elapsed(run.started_at.elapsed())
                ),
                Style::default().fg(theme().text_subtle),
            ));
            transcript.push_line("");
        }
        Some(transcript)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An orchestrator over a temporary store, returned with the directory
    /// holding it: `App` borrows the orchestrator, so both must outlive it.
    fn fixture() -> (tempfile::TempDir, Orchestrator) {
        let temp = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open_at(temp.path().join("test.db")).unwrap();
        let orchestrator = Orchestrator::with_store(crate::Config::default(), true, store)
            .with_usage_database(temp.path().join("usage.db"))
            .without_native_usage();
        (temp, orchestrator)
    }

    /// An `App` holding `messages` prompts, already drawn once so the geometry
    /// the jump keys need has been measured. `App` borrows the orchestrator, so
    /// this is a macro rather than a function.
    macro_rules! drawn_app {
        ($orchestrator:expr, $messages:expr, $width:expr, $height:expr) => {{
            let mut app = App::new(&$orchestrator, std::path::PathBuf::from("/work"));
            for index in 0..$messages {
                app.entries.push(Entry::sent(format!("message {index}")));
            }
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new($width, $height))
                    .unwrap();
            terminal
                .draw(|frame| app.draw_transcript(frame, Rect::new(0, 0, $width, $height)))
                .unwrap();
            (app, terminal)
        }};
    }

    #[test]
    fn welcome_introduces_ducky_and_keeps_command_help() {
        assert!(WELCOME.contains(">(o )___"));
        assert!(WELCOME.contains("Type / to browse commands."));
    }

    #[test]
    fn startup_duck_bobs_then_settles_or_stays_still() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        let resting = app.startup_duck();

        app.startup_started_at = Instant::now() - Duration::from_millis(150);
        assert_ne!(
            app.startup_duck(),
            resting,
            "the welcome duck has a second frame"
        );

        app.animations = false;
        assert_eq!(
            app.startup_duck(),
            resting,
            "motion off keeps the resting pose"
        );
    }

    /// Nothing but the conversation, which is what a session shows by default.
    const PLAIN: Details = Details {
        thinking: false,
        protocol: false,
        code: false,
    };
    /// With an agent's reasoning expanded, which is what the old single switch
    /// actually did.
    const THINKING: Details = Details {
        thinking: true,
        protocol: false,
        code: false,
    };

    /// A cell of the provider mark. The terminal paints the SVG there.
    fn logo_row(line: &str) -> bool {
        line.contains('\u{10EEEE}')
    }

    /// Drawn text as the plain lines it would put on screen, with the styling
    /// dropped.
    fn transcript_lines(text: &Text<'static>) -> Vec<String> {
        text.lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    }

    fn rendered(run: &AgentRun, details: Details) -> String {
        let mut text = Text::default();
        draw_run(run, details, false, "⠋", &mut text);
        transcript_lines(&text).join("\n")
    }

    fn claude_run() -> AgentRun {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Claude, None);
        for event in crate::transcode::transcode_all(
            ProviderId::Claude,
            include_str!("../../tests/fixtures/streams/claude_subagent.jsonl"),
        ) {
            run.apply(event);
        }
        run
    }

    /// The point of all of this: a sub-agent is drawn as its own thing, inside
    /// the primary's answer, and its tool calls are visible as its own.
    #[test]
    fn a_subagent_is_drawn_nested_under_the_primary_that_spawned_it() {
        let mut run = claude_run();
        // Expand it: a finished sub-agent collapses, and its insides are what is
        // under test here.
        if let Some(Node::Agent(agent)) = run
            .root
            .nodes
            .iter_mut()
            .find(|node| matches!(node, Node::Agent(_)))
        {
            agent.collapsed = false;
        }
        let text = rendered(&run, PLAIN);

        assert!(
            !text.contains("primary · claude"),
            "the answering agent is the usual case, and the provider is its logo: {text}"
        );
        assert_eq!(
            text.lines().filter(|line| logo_row(line)).count(),
            1,
            "the claude mark is one line: {text}"
        );
        let card = text
            .lines()
            .find(|line| line.contains("┌─ Explore · Find functions in src/"))
            .expect("the sub-agent gets its own card");

        // The gutter has to hang under the card's corner, or the sub-agent's
        // work reads as if the primary had done it.
        let indent = card.len() - card.trim_start().len();
        let inside = text
            .lines()
            .filter(|line| line.contains("✓"))
            .collect::<Vec<_>>();
        assert_eq!(inside.len(), 3, "its three tool calls: {text}");
        assert!(
            inside
                .iter()
                .all(|line| line.starts_with(&format!("{}│", " ".repeat(indent)))),
            "each is drawn inside the gutter, aligned under the card: {text}"
        );
        assert!(
            text.contains("The Explore agent found three functions"),
            "the primary's own answer is still its own: {text}"
        );
    }

    /// A finished sub-agent folds to one line, so a run with several of them
    /// stays readable.
    #[test]
    fn a_finished_subagent_renders_as_a_single_summary_line() {
        let text = rendered(&claude_run(), PLAIN);
        let summary = text
            .lines()
            .find(|line| line.contains("▸ Explore"))
            .expect("the collapsed sub-agent: {text}");
        assert!(summary.contains("3 tools"), "{summary}");
        assert!(!text.contains("┌─ Explore"), "it is not also expanded");
    }

    /// Narration an agent says on its way to acting folds into a `thinking`
    /// toggle; the answer it lands on afterwards stays plain.
    #[test]
    fn narration_before_an_action_folds_into_a_thinking_toggle() {
        let text = rendered(&claude_run(), PLAIN);
        assert!(text.contains("▸ thinking"), "{text}");
        assert!(
            !text.contains("I'll launch an Explore agent"),
            "the preamble folded away: {text}"
        );
        assert!(
            text.contains("The Explore agent found three functions"),
            "the trailing answer is not thinking: {text}"
        );
    }

    /// `/details` opens the toggle back up to the prose it stood in for.
    #[test]
    fn details_expands_the_thinking_toggle() {
        let text = rendered(&claude_run(), THINKING);
        assert!(text.contains("▾ thinking"), "{text}");
        assert!(text.contains("I'll launch an Explore agent"), "{text}");
    }

    /// Thinking is hidden until asked for. It used to be dumped into the answer.
    #[test]
    fn reasoning_appears_only_under_details() {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Mistral, None);
        for event in crate::transcode::transcode_all(
            ProviderId::Mistral,
            include_str!("../../tests/fixtures/streams/vibe_tool.jsonl"),
        ) {
            run.apply(event);
        }
        assert!(!rendered(&run, PLAIN).contains("The user wants me to list"));
        assert!(rendered(&run, THINKING).contains("The user wants me to list"));
    }

    /// Every transcode reports `RunEvent::Note`, and every one of them was
    /// collected into `notes` and drawn nowhere, while `/details` described
    /// itself as toggling "raw provider events".
    #[test]
    fn the_protocol_lines_a_provider_reports_are_shown_under_their_own_switch() {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Codex, None);
        run.apply(RunEvent::Note("session configured: gpt-5-codex".into()));
        run.apply(RunEvent::Note("token count: 1200".into()));

        let folded = rendered(&run, PLAIN);
        assert!(
            folded.contains("▸ 2 protocol"),
            "folded, and counted, so it is known to be there: {folded}"
        );
        assert!(!folded.contains("token count"), "{folded}");

        let shown = rendered(
            &run,
            Details {
                thinking: false,
                protocol: true,
                code: false,
            },
        );
        assert!(shown.contains("session configured: gpt-5-codex"), "{shown}");
        assert!(shown.contains("token count: 1200"), "{shown}");
    }

    /// The halves are independent, which is the whole point of splitting them:
    /// reading an agent's reasoning and debugging a transport are different jobs.
    #[test]
    fn thinking_and_protocol_are_separate_switches() {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Codex, None);
        run.apply(RunEvent::Note("a protocol line".into()));

        let thinking_only = rendered(&run, THINKING);
        assert!(
            !thinking_only.contains("a protocol line"),
            "thinking does not drag the protocol in with it: {thinking_only}"
        );

        assert_eq!(
            Details::default().toggled(),
            Details {
                thinking: true,
                protocol: true,
                code: true
            },
            "a bare /details with nothing shown turns everything on"
        );
        assert_eq!(
            THINKING.toggled(),
            Details::default(),
            "and with anything shown, turns everything off"
        );
    }

    /// The case timestamps exist for is coming back to a conversation later, so
    /// a time that could be any day is the wrong answer rather than a short one.
    #[test]
    fn a_moment_says_the_day_too_once_it_is_not_today() {
        use chrono::TimeZone;
        let today = Utc::now();
        assert_eq!(format_moment(today).len(), 5, "just the clock: 14:32");

        let old = Utc.with_ymd_and_hms(2024, 3, 9, 14, 32, 0).unwrap();
        let shown = format_moment(old);
        assert!(
            shown.contains("Mar") && shown.contains("9"),
            "an older message says which day it was: {shown}"
        );
    }

    /// A prompt read back from a record that never said when it was sent does
    /// not get to claim a time — the same rule the model and the duration follow.
    #[test]
    fn a_message_shows_a_time_only_when_one_is_known() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.timestamps = true;
        app.entries.push(Entry::sent("asked just now"));
        app.entries.push(Entry::User {
            text: "restored from a store that did not say".into(),
            images: Vec::new(),
            at: None,
            turn: None,
        });

        let mut live = Text::default();
        app.draw_entry(&app.entries[1], &mut live);
        let live = transcript_lines(&live);
        assert!(
            live[0].starts_with("you  ") && live[0].len() > 5,
            "a prompt sent here says when: {live:?}"
        );

        let mut restored = Text::default();
        app.draw_entry(&app.entries[2], &mut restored);
        assert_eq!(
            transcript_lines(&restored)[0],
            "you",
            "and one whose time was never recorded says nothing"
        );
    }

    #[test]
    fn timestamps_are_off_until_they_are_asked_for() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.entries.push(Entry::sent("asked just now"));

        let mut text = Text::default();
        app.draw_entry(&app.entries[1], &mut text);
        assert_eq!(
            transcript_lines(&text)[0],
            "you",
            "the time is what you want on your way back, not while you are here"
        );
    }

    /// The screenshot that started this: `… approval · waiting on you` sitting in
    /// the middle of a transcript, above the command it had already approved and
    /// the twenty things the agent went on to do afterwards.
    #[test]
    fn an_answered_question_reads_as_a_decision_rather_than_a_demand() {
        use crate::agent::event::AgentPath;
        use crate::agent::interaction::{InteractionId, InteractionKind, InteractionRequest};

        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Codex, None);
        run.apply(RunEvent::InteractionRequested {
            path: AgentPath::root(),
            request: InteractionRequest {
                id: InteractionId("q1".into()),
                kind: InteractionKind::Approval {
                    title: "Approve command?".into(),
                    detail: "rm -f doomed.txt".into(),
                    allow_session: true,
                },
            },
        });
        assert!(rendered(&run, PLAIN).contains("approval · waiting on you"));

        run.answer_interaction(&InteractionId("q1".into()), "you approved this".into());
        let text = rendered(&run, PLAIN);
        assert!(text.contains("approval · you approved this"), "{text}");
        assert!(!text.contains("waiting on you"), "{text}");
    }

    /// The mark and the model name share a line. A taller mark pushes the name
    /// off the row the eye reads as the header.
    #[test]
    fn the_model_name_sits_on_the_logo_line() {
        let run = AgentRun::new(
            RunRole::Primary,
            ProviderId::Claude,
            Some(crate::provider::metadata::ModelIdentity {
                id: "claude-sonnet-5.5".into(),
                display_name: "Claude Sonnet 5.5".into(),
            }),
        );
        let text = rendered(&run, PLAIN);
        let header = text.lines().next().expect("a header");
        assert!(logo_row(header), "{text}");
        assert!(
            header.contains("Claude Sonnet 5.5"),
            "the name stays on the mark's line: {text}"
        );
        assert_eq!(
            text.lines().filter(|line| logo_row(line)).count(),
            1,
            "{text}"
        );
    }

    /// A run read back from a provider's history was not timed or paid for here.
    #[test]
    fn a_restored_turn_claims_neither_a_duration_nor_a_model() {
        let run = AgentRun::restored(ProviderId::Claude, "an older answer".into());
        let text = rendered(&run, PLAIN);
        assert!(text.contains("an older answer"));
        assert!(!text.contains("answered in"), "{text}");
        assert_eq!(
            text.lines().filter(|line| logo_row(line)).count(),
            1,
            "a restored turn still carries the provider mark, on one line: {text}"
        );
        assert!(
            !text
                .lines()
                .any(|line| line.contains("primary") || line.contains("claude")),
            "and names neither the role nor the provider: {text}"
        );
    }

    /// Follow means the *last* line is on screen. This is the whole of Ducky's
    /// auto-scroll: `wrapped_height` measures the transcript the way the
    /// paragraph will wrap it, and `Follow` asks for exactly that much offset.
    /// If the measurement and the rendering ever disagree, the newest line falls
    /// off the bottom and the transcript looks frozen while it streams.
    #[test]
    fn a_transcript_taller_than_its_area_follows_its_last_line() {
        let lines = (0..100)
            .map(|index| Line::raw(format!("line {index}")))
            .collect::<Vec<_>>();
        let paragraph = Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false });
        let area = Rect::new(0, 0, 20, 10);
        let offset = wrapped_height(&paragraph, area.width).saturating_sub(area.height);

        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 10)).unwrap();
        terminal
            .draw(|frame| frame.render_widget(paragraph.scroll((offset, 0)), area))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let bottom = (0..20)
            .map(|x| buffer.cell((x, 9)).unwrap().symbol())
            .collect::<String>();
        assert_eq!(bottom.trim(), "line 99", "the newest line is on screen");
    }

    /// A line that wraps takes more than one row, and the measurement has to know
    /// that or Follow stops short of the bottom by exactly the overflow.
    #[test]
    fn following_accounts_for_lines_that_wrap() {
        let lines = (0..20)
            .map(|index| Line::raw(format!("line {index} is far too long for this narrow area")))
            .collect::<Vec<_>>();
        let paragraph = Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false });
        let area = Rect::new(0, 0, 20, 10);
        let offset = wrapped_height(&paragraph, area.width).saturating_sub(area.height);

        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 10)).unwrap();
        terminal
            .draw(|frame| frame.render_widget(paragraph.scroll((offset, 0)), area))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let bottom = (0..20)
            .map(|x| buffer.cell((x, 9)).unwrap().symbol())
            .collect::<String>();
        assert_eq!(bottom.trim(), "area", "the tail of the newest line");
    }

    /// The answer in the screenshot: a bullet wrapped by the paragraph widget
    /// used to start the next row at the left edge, so the rest of the item
    /// read as a new paragraph. The continuation belongs under the text.
    #[test]
    fn a_wrapped_answer_keeps_its_bullet_indent_on_screen() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Claude, None);
        run.apply(RunEvent::Text {
            path: crate::agent::event::AgentPath::root(),
            chunk: "- Client: alpha beta gamma delta\n".into(),
        });
        app.entries.push(Entry::Run(Box::new(run)));

        let width = 24;
        let height = 16;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| app.draw_transcript(frame, Rect::new(0, 0, width, height)))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let rows: Vec<String> = (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer.cell((x, y)).unwrap().symbol())
                    .collect()
            })
            .collect();
        let bullet = rows
            .iter()
            .position(|row| row.contains('•'))
            .expect("the answer draws a bullet");
        let marker = rows[bullet].chars().position(|ch| ch == '•').unwrap();
        let text_column = marker + 2;
        let continued = rows[bullet + 1]
            .chars()
            .position(|ch| !ch.is_whitespace())
            .expect("the item continues on the next row");
        assert_eq!(
            continued, text_column,
            "the wrap stays under the words, not at the left edge: {rows:?}"
        );
    }

    /// An `App` whose transcript holds `messages` sent prompts, drawn into a
    /// `width`×`height` terminal. Returns the drawn buffer's rightmost column,
    /// which is where the scrollbar's gutter is.
    fn gutter(messages: usize, width: u16, height: u16) -> String {
        let (_temp, orchestrator) = fixture();
        let (_app, terminal) = drawn_app!(orchestrator, messages, width, height);
        let buffer = terminal.backend().buffer().clone();
        (0..height)
            .map(|y| buffer.cell((width - 1, y)).unwrap().symbol())
            .collect()
    }

    /// The gutter is the whole signal that there is more above, so it has to
    /// appear exactly when there is — and never when there isn't, or it stops
    /// being a signal and becomes furniture.
    #[test]
    fn a_transcript_that_overflows_gets_a_scrollbar_and_one_that_fits_does_not() {
        let long = gutter(40, 30, 10);
        assert!(
            long.contains('█'),
            "a transcript past its area draws a thumb, found {long:?}"
        );
        assert!(long.contains('│'), "and a track behind it");

        // Nothing but the welcome, in a terminal with room to spare for it.
        let short = gutter(0, 30, 24);
        assert_eq!(
            short.trim(),
            "",
            "a conversation that fits has nothing to say about scrolling"
        );
    }

    /// The measurement the whole of §3.1 rests on: each entry's block has to
    /// start where the one before it ended, and the last anchor has to be the
    /// transcript's real height — or every jump lands somewhere else.
    #[test]
    fn every_entry_is_anchored_and_the_anchors_sum_to_the_whole() {
        let (_temp, orchestrator) = fixture();
        let (app, _terminal) = drawn_app!(orchestrator, 5, 40, 10);

        let measured = app.measured.borrow();
        assert_eq!(
            measured.anchors.len(),
            app.entries.len() + 1,
            "one anchor per entry, plus the total on the end"
        );
        assert!(
            measured.anchors.windows(2).all(|pair| pair[0] < pair[1]),
            "every block occupies rows: {:?}",
            measured.anchors
        );

        let whole = Paragraph::new(app.transcript()).wrap(Wrap { trim: false });
        assert_eq!(
            measured.rows(),
            wrapped_height(&whole, 38),
            "the blocks measured apart sum to the transcript measured whole"
        );
    }

    /// Walking back has to reach every message and stop at the oldest.
    #[test]
    fn alt_up_walks_back_through_messages_and_stops_at_the_oldest() {
        let (_temp, orchestrator) = fixture();
        let (mut app, _terminal) = drawn_app!(orchestrator, 4, 40, 10);
        // Entry 0 is the welcome card; the messages are 1..=4.
        assert_eq!(app.messages(), vec![1, 2, 3, 4]);

        app.focus_previous_message();
        assert_eq!(
            app.focused,
            Some(3),
            "the newest is already on screen, so the first step back skips it"
        );
        app.focus_previous_message();
        assert_eq!(app.focused, Some(2));
        app.focus_previous_message();
        assert_eq!(app.focused, Some(1));
        app.focus_previous_message();
        assert_eq!(app.focused, Some(1), "the oldest is the end, not a wrap");
    }

    #[test]
    fn alt_down_walks_forward_and_off_the_end_back_into_following() {
        let (_temp, orchestrator) = fixture();
        let (mut app, _terminal) = drawn_app!(orchestrator, 4, 40, 10);

        app.focus_next_message();
        assert_eq!(app.focused, None, "forward from nowhere is not a walk");

        // The messages are entries 1..=4.
        app.show_message(2);
        app.focus_next_message();
        assert_eq!(app.focused, Some(3));
        app.focus_next_message();
        assert_eq!(app.focused, Some(4), "the newest is still a message");
        app.focus_next_message();
        assert_eq!(
            app.focused, None,
            "past the newest is the live conversation"
        );
        assert_eq!(app.scroll, ScrollState::Follow);
    }

    /// The mark describes a message. Scrolling away from it makes it a lie.
    #[test]
    fn scrolling_by_hand_puts_the_mark_down() {
        let (_temp, orchestrator) = fixture();
        let (mut app, _terminal) = drawn_app!(orchestrator, 20, 40, 10);

        app.show_message(2);
        assert_eq!(app.focused, Some(2));
        app.scroll_by_hand(app.scroll_up(1));
        assert_eq!(app.focused, None);
    }

    /// Ducky's own status cards are not conversation, and a walk that stopped at
    /// the welcome would be a walk through Ducky talking to itself.
    #[test]
    fn a_walk_does_not_stop_at_ducky_talking_about_itself() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.entries.push(Entry::sent("ask"));
        app.entries.push(Entry::Status("Routing policy\n…".into()));
        app.entries.push(Entry::sent("ask again"));

        // 0 is the welcome, 2 is the routing card: neither is a message.
        assert_eq!(app.messages(), vec![1, 3]);
    }

    /// A jump puts the message at the top of the screen, and the mark says which
    /// of what follows it is.
    #[test]
    fn the_focused_message_is_marked_down_its_margin() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        for index in 0..12 {
            app.entries.push(Entry::sent(format!("message {index}")));
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 10)).unwrap();
        terminal
            .draw(|frame| app.draw_transcript(frame, Rect::new(0, 0, 30, 10)))
            .unwrap();
        app.show_message(5);
        terminal
            .draw(|frame| app.draw_transcript(frame, Rect::new(0, 0, 30, 10)))
            .unwrap();

        let buffer = terminal.backend().buffer().clone();
        let margin = (0..10)
            .map(|y| buffer.cell((0, y)).unwrap().symbol())
            .collect::<String>();
        assert_eq!(
            margin, "▌▌▌       ",
            "the message is at the top, and the mark spans exactly it"
        );
    }

    /// A tab bar with four Duckies in it has to say which is which, and which is
    /// still working.
    #[test]
    fn the_window_is_named_after_the_project_and_says_when_it_is_busy() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work/ducky"));
        assert_eq!(app.window_title(), "ducky · ducky");

        app.active_run = Some(ActiveRun::new());
        assert_eq!(
            app.window_title(),
            "● ducky",
            "busy, and not yet routed to anyone"
        );

        app.active_provider = Some(ProviderId::Codex);
        assert_eq!(app.window_title(), "● ducky · codex");
    }

    /// The escape only goes out when the answer changes: a frame is drawn for
    /// every keystroke, and the title is the same for nearly all of them.
    #[test]
    fn the_title_is_only_sent_when_it_changes() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work/ducky"));
        assert_eq!(app.title, "", "nothing has been sent yet");

        app.refresh_title();
        assert_eq!(app.title, "ducky · ducky");

        app.active_run = Some(ActiveRun::new());
        app.refresh_title();
        assert_eq!(app.title, "● ducky", "and again once it is not");
    }

    /// Off, nothing moves — but "this is running" is still true and still says
    /// so. What is dropped is the movement, not the meaning.
    #[test]
    fn animations_off_holds_the_spinner_still_without_hiding_it() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.active_run = Some(ActiveRun::new());

        app.animations = false;
        let still = app.spinner();
        assert!(
            !still.is_empty(),
            "a running agent still says it is running"
        );
        assert_eq!(app.spinner(), still, "and it says it the same way twice");
        assert_eq!(
            app.repaint_every(),
            10,
            "and the frame is not redrawn for it"
        );

        app.animations = true;
        assert_eq!(
            app.repaint_every(),
            1,
            "on, every tick redraws so the spinner and the clocks move"
        );
    }

    /// The transcript's height is only known to the draw, and a half-page key is
    /// useless without it.
    #[test]
    fn drawing_records_the_height_a_page_key_needs() {
        let temp = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open_at(temp.path().join("t.db")).unwrap();
        let orchestrator = Orchestrator::with_store(crate::Config::default(), true, store)
            .with_usage_database(temp.path().join("usage.db"))
            .without_native_usage();
        let app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        assert_eq!(app.half_page(), 1, "never zero, however short the terminal");

        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 20)).unwrap();
        terminal
            .draw(|frame| app.draw_transcript(frame, Rect::new(0, 0, 30, 20)))
            .unwrap();
        assert_eq!(app.half_page(), 10, "half of the rows the transcript had");
    }

    #[test]
    fn a_status_card_rule_spans_the_row_it_is_drawn_on() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.entries = vec![Entry::Status("Routing policy\nStrategy  smart".into())];
        for width in [40_u16, 80] {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 12)).unwrap();
            terminal
                .draw(|frame| app.draw_transcript(frame, Rect::new(0, 0, width, 12)))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let rows = (0..12)
                .map(|y| {
                    (0..width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                        .trim()
                        .to_owned()
                })
                .filter(|row| !row.is_empty())
                .collect::<Vec<_>>();
            let inner = usize::from(width.saturating_sub(2));
            assert!(
                rows[0].starts_with("┌─ Routing policy ") && rows[0].ends_with('─'),
                "the title stays on the rule: {}",
                rows[0]
            );
            assert_eq!(rows[0].chars().count(), inner, "the top rule fills the row");
            assert!(
                rows.last().unwrap().starts_with('└')
                    && rows.last().unwrap().chars().count() == inner,
                "the card closes across the same row: {:?}",
                rows.last()
            );
        }
    }

    #[test]
    fn every_wrapped_status_row_keeps_its_border_and_exports_the_original_text() {
        let (_temp, orchestrator) = fixture();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        let path = format!("/home/developer/{}/project", "資料folder/".repeat(12));
        app.entries = vec![Entry::Status(format!("Session worktree\nWorktree: {path}"))];
        let export = |app: &App| {
            app.transcript()
                .lines
                .iter()
                .map(|line| {
                    line.spans
                        .iter()
                        .map(|span| span.content.as_ref())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let exported = export(&app);
        for width in [24, 80, 120] {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 80)).unwrap();
            terminal
                .draw(|frame| app.draw_transcript(frame, Rect::new(0, 0, width, 80)))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let rows = (0..80)
                .map(|y| {
                    (0..width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .filter(|row| !row.trim().is_empty())
                .collect::<Vec<_>>();
            assert!(rows.len() > 3);
            for row in &rows[1..rows.len() - 1] {
                assert!(
                    row.trim_start().starts_with("│ "),
                    "missing gutter at {width} columns: {row}"
                );
            }
            assert_eq!(export(&app), exported);
            assert!(exported.contains(&path));
        }
    }

    #[test]
    fn resizing_and_appending_output_preserve_the_visible_message() {
        let (_temp, orchestrator) = fixture();
        let (mut app, mut terminal) = drawn_app!(orchestrator, 30, 80, 10);
        app.entries[2] = Entry::Status(format!("Worktree\n/home/{}", "long-directory/".repeat(20)));
        app.entries[10] =
            Entry::sent("ANCHOR-MESSAGE this text wraps when resized to a narrow terminal");
        terminal
            .draw(|frame| app.draw_transcript(frame, Rect::new(0, 0, 80, 10)))
            .unwrap();
        app.show_message(10);
        terminal
            .draw(|frame| app.draw_transcript(frame, Rect::new(0, 0, 80, 10)))
            .unwrap();
        let read = |terminal: &ratatui::Terminal<ratatui::backend::TestBackend>| {
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        assert!(read(&terminal).contains("ANCHOR-MESSAGE"));
        app.entries.push(Entry::sent(
            (0..100)
                .map(|n| format!("streamed line {n}\n"))
                .collect::<String>(),
        ));
        let mut resized =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(24, 10)).unwrap();
        resized
            .draw(|frame| app.draw_transcript(frame, Rect::new(0, 0, 24, 10)))
            .unwrap();
        let frame = read(&resized);
        assert!(
            frame.contains("ANCHOR-MESSAGE"),
            "reading anchor moved on resize/append: {frame}"
        );
        assert!(!frame.contains("streamed line"), "{frame}");
    }

    #[test]
    fn manual_scroll_anchors_a_logical_line_as_the_transcript_grows_and_wraps() {
        let measured = Measured {
            height: 10,
            anchors: vec![0, 40],
            line_anchors: (0..40).collect(),
        };
        let manual = measured.anchor(28);
        assert_eq!(measured.offset(manual), 28);
        let grown = Measured {
            height: 10,
            anchors: vec![0, 120],
            line_anchors: (0..60).map(|n| n * 2).collect(),
        };
        assert_eq!(grown.offset(manual), 56);
        assert_eq!(grown.offset(ScrollState::Follow), 110);
    }
}
