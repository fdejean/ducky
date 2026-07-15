//! The conversation as it is drawn: entries, agents, and their sub-agents.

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
    User(String),
    Status(String),
    /// Boxed: a run carries a whole agent tree, and most entries are a line of
    /// text.
    Run(Box<AgentRun>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScrollState {
    Follow,
    Manual { lines_from_bottom: u16 },
}

/// One provider run: who answered, what they said, and what they delegated.
pub(super) fn draw_run(run: &AgentRun, details: bool, spinner: &str, out: &mut Text<'static>) {
    let color = match run.role {
        RunRole::Primary => Color::Cyan,
        RunRole::Reviewer => Color::Magenta,
    };
    let model = run
        .root
        .model
        .as_ref()
        .map(|model| model.display_name.clone());
    // A restored turn carries no model: the provider's store does not record
    // which one wrote it, so the label says nothing rather than guessing.
    let label = [
        Some(run.role.title().to_owned()),
        Some(run.provider.to_string()),
        model,
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let mut header = vec![Span::styled(
        label,
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    )];
    if run.state == State::Running {
        header.push(Span::styled(
            format!("  {spinner} thinking"),
            Style::default().fg(Color::DarkGray),
        ));
    }
    out.push_line(Line::from(header));

    draw_nodes(&run.root, 0, details, spinner, out);

    if run.state != State::Running {
        let usage = run.usage();
        let elapsed = run.root.elapsed();
        // A run restored from a provider's history was not timed here and
        // cost nothing here. Reporting "answered in 0ms" would be a lie.
        if elapsed.is_zero() && usage.output_tokens == 0 {
            return;
        }
        let mut footer = format!("  ↳ answered in {}", format_elapsed(elapsed));
        if usage.output_tokens > 0 {
            footer.push_str(&format!(
                " · {} in · {} out",
                compact_number(usage.input_tokens + usage.cache_tokens),
                compact_number(usage.output_tokens)
            ));
        }
        if run.state == State::Failed {
            footer.push_str(" · stopped");
        }
        out.push_line(Line::styled(footer, Style::default().fg(Color::DarkGray)));
    }
}

/// Fold the thinking an agent narrated before it acted into one toggle.
///
/// Reasoning, and the prose an agent says on its way to doing something, are
/// noise once the action has happened: `▸ thinking` stands in for the lot, and
/// `/details` expands it. The buffer is drained so the next span of thinking —
/// after the next action — gets its own toggle.
fn draw_thinking(buffer: &mut String, pad: &str, details: bool, out: &mut Text<'static>) {
    let thinking = std::mem::take(buffer);
    if thinking.trim().is_empty() {
        return;
    }
    if !details {
        out.push_line(Line::styled(
            format!("{pad}▸ thinking"),
            Style::default().fg(Color::DarkGray),
        ));
        return;
    }
    out.push_line(Line::styled(
        format!("{pad}▾ thinking"),
        Style::default()
            .fg(Color::DarkGray)
            .add_modifier(Modifier::BOLD),
    ));
    for line in thinking.lines() {
        out.push_line(Line::styled(
            format!("{pad}  {line}"),
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::ITALIC),
        ));
    }
}

/// What an agent did, in order. Sub-agents nest; everything else is a line.
pub(super) fn draw_nodes(
    agent: &Agent,
    depth: usize,
    details: bool,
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
                for line in markdown::markdown_lines(text) {
                    let mut spans = vec![Span::raw(pad.clone())];
                    spans.extend(line.spans);
                    out.push_line(Line::from(spans));
                }
            }
            // Handled above by the fold; a non-folding reasoning node cannot
            // occur, but the match must be total.
            Node::Reasoning(_) => {}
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
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Some(answer) => ("·", answer.clone(), Style::default().fg(Color::DarkGray)),
                };
                out.push_line(Line::styled(
                    format!("{pad}{glyph} {title} · {answer}"),
                    style,
                ));
            }
            Node::Tool(tool) => {
                let (glyph, color) = match tool.outcome {
                    None => (spinner, Color::Yellow),
                    Some(ToolOutcome::Ok) => ("✓", Color::Green),
                    Some(ToolOutcome::Failed) => ("✗", Color::Red),
                };
                out.push_line(Line::from(vec![
                    Span::styled(format!("{pad}{glyph} "), Style::default().fg(color)),
                    Span::styled(tool.name.clone(), Style::default().fg(Color::Blue)),
                    Span::styled(
                        format!("  {}", compact_title(&tool.summary, 60)),
                        Style::default().fg(Color::DarkGray),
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
    details: bool,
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

    if agent.collapsed {
        out.push_line(Line::from(vec![
            Span::styled(
                format!("{pad}▸ {title}"),
                Style::default()
                    .fg(Color::Blue)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {summary}"), Style::default().fg(Color::DarkGray)),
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
                .fg(Color::Blue)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("· {state} ─"), Style::default().fg(Color::DarkGray)),
    ]));

    // The gutter has to sit under the card's own corner, so the agent's insides
    // are laid out relative to the card and the gutter supplies the indent.
    let mut body = Text::default();
    draw_nodes(agent, 0, details, spinner, &mut body);
    for line in body.lines {
        let mut spans = vec![Span::styled(
            format!("{pad}│"),
            Style::default().fg(Color::Blue),
        )];
        spans.extend(line.spans);
        out.push_line(Line::from(spans));
    }

    out.push_line(Line::styled(
        format!("{pad}└─ {summary}"),
        Style::default().fg(Color::DarkGray),
    ));
}
impl<'a> App<'a> {
    /// The transcript follows the bottom of the conversation, so it shows the
    /// latest lines whatever height it is given.
    pub(super) fn draw_transcript(&self, frame: &mut Frame, area: Rect) {
        let area = area.inner(Margin {
            horizontal: 1,
            vertical: 0,
        });
        let transcript = Paragraph::new(self.transcript()).wrap(Wrap { trim: false });
        let maximum_scroll = wrapped_height(&transcript, area.width).saturating_sub(area.height);
        let scroll_offset = self.scroll.offset(maximum_scroll);
        frame.render_widget(transcript.scroll((scroll_offset, 0)), area);
    }

    pub(super) fn transcript(&self) -> Text<'static> {
        let mut transcript = Text::default();
        for entry in &self.entries {
            match entry {
                Entry::Status(text) => {
                    let mut lines = text.lines();
                    let title = lines.next().unwrap_or("Status");
                    transcript.push_line(Line::styled(
                        format!("┌─ {title} ─"),
                        Style::default().fg(Color::Yellow),
                    ));
                    for line in lines {
                        transcript.push_line(Line::styled(
                            format!("│ {line}"),
                            Style::default().fg(Color::DarkGray),
                        ))
                    }
                    transcript.push_line(Line::styled(
                        "└────────",
                        Style::default().fg(Color::Yellow),
                    ));
                }
                Entry::User(text) => {
                    transcript.push_line(Line::styled(
                        "you",
                        Style::default()
                            .fg(Color::Green)
                            .add_modifier(Modifier::BOLD),
                    ));
                    for line in text.lines() {
                        transcript.push_line(Line::raw(line.to_owned()));
                    }
                }
                Entry::Run(run) => draw_run(run, self.details, self.spinner(), &mut transcript),
            }
            transcript.push_line("");
        }
        // Once a provider is running, the run draws its own live header and
        // spinner in the transcript above, so there is nothing to add here.
        // Routing happens before any run exists, and is the one moment Ducky has
        // to speak for itself.
        if let Some(run) = &self.active_run
            && run.phase == RunPhase::Routing
        {
            transcript.push_line(Line::styled(
                "ducky",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ));
            transcript.push_line(Line::from(vec![
                Span::styled(
                    format!("{} ", self.spinner()),
                    Style::default().fg(Color::Cyan),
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
                Style::default().fg(Color::DarkGray),
            ));
            transcript.push_line("");
        }
        transcript
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn welcome_introduces_ducky_and_keeps_command_help() {
        assert!(WELCOME.contains(">(o )___"));
        assert!(WELCOME.contains("Type / to browse commands."));
    }

    fn rendered(run: &AgentRun, details: bool) -> String {
        let mut text = Text::default();
        draw_run(run, details, "⠋", &mut text);
        text.lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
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
        let text = rendered(&run, false);

        assert!(text.contains("primary · claude"), "{text}");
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
        let text = rendered(&claude_run(), false);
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
        let text = rendered(&claude_run(), false);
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
        let text = rendered(&claude_run(), true);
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
        assert!(!rendered(&run, false).contains("The user wants me to list"));
        assert!(rendered(&run, true).contains("The user wants me to list"));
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
        assert!(rendered(&run, false).contains("approval · waiting on you"));

        run.answer_interaction(&InteractionId("q1".into()), "you approved this".into());
        let text = rendered(&run, false);
        assert!(text.contains("approval · you approved this"), "{text}");
        assert!(!text.contains("waiting on you"), "{text}");
    }

    /// A run read back from a provider's history was not timed or paid for here.
    #[test]
    fn a_restored_turn_claims_neither_a_duration_nor_a_model() {
        let run = AgentRun::restored(ProviderId::Claude, "an older answer".into());
        let text = rendered(&run, false);
        assert!(text.contains("an older answer"));
        assert!(!text.contains("answered in"), "{text}");
        assert_eq!(text.lines().next(), Some("primary · claude"), "{text}");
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
        let offset = ScrollState::Follow
            .offset(wrapped_height(&paragraph, area.width).saturating_sub(area.height));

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
        let offset = ScrollState::Follow
            .offset(wrapped_height(&paragraph, area.width).saturating_sub(area.height));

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

    #[test]
    fn follow_scroll_tracks_bottom_and_manual_scroll_returns_to_follow() {
        assert_eq!(ScrollState::Follow.offset(40), 40);
        let manual = ScrollState::Follow.up(12);
        assert_eq!(manual.offset(40), 28);
        assert_eq!(manual.down(12), ScrollState::Follow);
    }
}
