//! Records the README demo: Ducky's real interface, driven through the test
//! harness with scripted providers, dumped as coloured frames.
//!
//! Nothing here touches a real CLI, a token, or the network. It is not built
//! with the crate: see the README beside it for how to run it.
//!
//!   record <out.json>          the story in the GIF
//!   record <out.json> panel    the providers panel, for the still

use crossterm::event::KeyCode;
use ducky_cli::agent::event::{AgentPath, FileChange, FileEdit, RunEvent, ToolOutcome};
use ducky_cli::provider::metadata::ModelIdentity;
use ducky_cli::provider::{AgentAdapter, EventSink, QuotaKnowledge, RunRequest};
use ducky_cli::ui::harness::{Fixture, Harness};
use ducky_cli::usage::UsageSample;
use ducky_cli::usage::quota::{ProviderMetadata, QuotaSource, QuotaWindow};
use ducky_cli::{AgentEvent, AgentOutput, ProviderId, ProviderStatus};
use ratatui::style::{Color, Modifier};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

enum Outcome {
    Answered,
    Exhausted(&'static str),
}

struct Turn {
    steps: Vec<(u64, RunEvent)>,
    outcome: Outcome,
    /// Input and output tokens the provider's own log reports for the turn.
    spent: (u64, u64),
}

struct DemoProvider {
    id: ProviderId,
    turns: Mutex<VecDeque<Turn>>,
}

impl DemoProvider {
    fn new(id: ProviderId, turns: Vec<Turn>) -> Arc<Self> {
        Arc::new(Self {
            id,
            turns: Mutex::new(turns.into()),
        })
    }
}

#[async_trait::async_trait]
impl AgentAdapter for DemoProvider {
    fn id(&self) -> ProviderId {
        self.id
    }

    async fn status(&self) -> ProviderStatus {
        ProviderStatus {
            id: self.id,
            enabled: true,
            installed: true,
            version: Some("1.0.0".into()),
            quota: QuotaKnowledge::Unknown,
            cooldown_until: None,
            last_error: None,
        }
    }

    async fn execute(
        &self,
        _request: RunRequest<'_>,
        events: Option<EventSink>,
    ) -> anyhow::Result<AgentOutput> {
        let turn = self.turns.lock().unwrap().pop_front();
        let Some(turn) = turn else {
            anyhow::bail!("the demo has no more turns for {}", self.id);
        };
        let mut said = String::new();
        let steps = turn.steps;
        for (wait, event) in steps {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            if let RunEvent::Text { chunk, .. } = &event {
                said.push_str(chunk);
            }
            if let Some(events) = &events {
                let _ = events.send(event);
            }
        }
        Ok(match turn.outcome {
            Outcome::Answered => AgentOutput {
                provider: self.id,
                events: vec![
                    AgentEvent::Text(said),
                    AgentEvent::Json(serde_json::json!({
                        "type": "result",
                        "usage": {
                            "input_tokens": turn.spent.0,
                            "output_tokens": turn.spent.1,
                        },
                    })),
                ],
                success: true,
                exit_code: Some(0),
            },
            Outcome::Exhausted(reason) => AgentOutput {
                provider: self.id,
                events: vec![AgentEvent::Stderr(reason.into())],
                success: false,
                exit_code: Some(1),
            },
        })
    }
}

fn root() -> AgentPath {
    AgentPath::root()
}

fn started(session: &str, id: &str, name: &str) -> RunEvent {
    RunEvent::Started {
        session_id: Some(session.into()),
        model: Some(ModelIdentity {
            id: id.into(),
            display_name: name.into(),
        }),
    }
}

fn tool(call: &str, name: &str, summary: &str) -> RunEvent {
    RunEvent::ToolStarted {
        path: root(),
        call: call.into(),
        name: name.into(),
        summary: summary.into(),
    }
}

fn done(call: &str) -> RunEvent {
    RunEvent::ToolFinished {
        path: root(),
        call: call.into(),
        outcome: ToolOutcome::Ok,
    }
}

fn usage(input: u64, output: u64) -> RunEvent {
    RunEvent::Usage {
        path: root(),
        sample: UsageSample {
            input_tokens: input,
            output_tokens: output,
            cache_tokens: 0,
            cost_usd: 0.0,
            reset_at: None,
            limit_status: None,
        },
    }
}

/// Prose, a few words at a time, the way a provider streams it.
fn say(steps: &mut Vec<(u64, RunEvent)>, first: u64, pace: u64, text: &str) {
    let mut wait = first;
    let mut chunk = String::new();
    let mut words = 0;
    for piece in text.split_inclusive([' ', '\n']) {
        chunk.push_str(piece);
        words += 1;
        if words == 3 {
            steps.push((
                wait,
                RunEvent::Text {
                    path: root(),
                    chunk: std::mem::take(&mut chunk),
                },
            ));
            wait = pace;
            words = 0;
        }
    }
    if !chunk.is_empty() {
        steps.push((
            wait,
            RunEvent::Text {
                path: root(),
                chunk,
            },
        ));
    }
}

fn window(label: &str, used: f64, minutes: u64) -> QuotaWindow {
    QuotaWindow {
        label: label.into(),
        used_percent: Some(used),
        window_minutes: Some(minutes),
        resets_at: None,
        source: QuotaSource::ProviderReported,
    }
}

// ---------------------------------------------------------------- recording

#[derive(Default)]
struct Tape {
    /// Milliseconds on the demo's own clock.
    clock: u64,
    frames: Vec<serde_json::Value>,
    marks: Vec<serde_json::Value>,
}

fn colour(colour: Color) -> Option<String> {
    match colour {
        Color::Rgb(r, g, b) => Some(format!("#{r:02x}{g:02x}{b:02x}")),
        Color::Reset => None,
        other => Some(format!("{other:?}")),
    }
}

fn encode(captured: &ducky_cli::ui::screen::Captured) -> serde_json::Value {
    let buffer = &captured.buffer;
    let width = buffer.area.width as usize;
    let rows: Vec<serde_json::Value> = buffer
        .content
        .chunks(width)
        .map(|row| {
            // Runs of cells that share a style, as [text, fg, bg, flags].
            let mut runs: Vec<serde_json::Value> = Vec::new();
            let mut current: Option<(Vec<String>, Option<String>, Option<String>, u8)> = None;
            for cell in row {
                let flags = u8::from(cell.modifier.contains(Modifier::BOLD))
                    | u8::from(cell.modifier.contains(Modifier::DIM)) << 1
                    | u8::from(cell.modifier.contains(Modifier::ITALIC)) << 2
                    | u8::from(cell.modifier.contains(Modifier::UNDERLINED)) << 3
                    | u8::from(cell.modifier.contains(Modifier::REVERSED)) << 4;
                let style = (colour(cell.fg), colour(cell.bg), flags);
                match &mut current {
                    Some((cells, fg, bg, f))
                        if (&*fg, &*bg, *f) == (&style.0, &style.1, style.2) =>
                    {
                        cells.push(cell.symbol().to_string());
                    }
                    _ => {
                        if let Some((cells, fg, bg, f)) = current.take() {
                            runs.push(serde_json::json!([cells, fg, bg, f]));
                        }
                        current =
                            Some((vec![cell.symbol().to_string()], style.0, style.1, style.2));
                    }
                }
            }
            if let Some((cells, fg, bg, f)) = current.take() {
                runs.push(serde_json::json!([cells, fg, bg, f]));
            }
            serde_json::Value::Array(runs)
        })
        .collect();
    serde_json::json!({ "cursor": captured.cursor, "rows": rows })
}

impl Tape {
    fn mark(&mut self, name: &str) {
        self.marks
            .push(serde_json::json!({ "t": self.clock, "name": name }));
    }

    /// The last frame painted, shown `hold` ms after the one before it.
    fn still(&mut self, ducky: &mut Harness<'_>, hold: u64) {
        let captured = ducky.take_captured();
        if let Some(last) = captured.last() {
            self.clock += hold;
            let mut frame = encode(last);
            frame["t"] = self.clock.into();
            self.frames.push(frame);
        }
    }

    /// Every frame painted since `since`, on the time it was really painted.
    fn live(&mut self, ducky: &mut Harness<'_>, since: Instant) {
        let base = self.clock;
        for captured in ducky.take_captured() {
            let at = base + captured.at.saturating_duration_since(since).as_millis() as u64;
            let mut frame = encode(&captured);
            frame["t"] = at.into();
            self.clock = self.clock.max(at);
            self.frames.push(frame);
        }
    }

    async fn typed(&mut self, ducky: &mut Harness<'_>, text: &str) {
        for (index, character) in text.chars().enumerate() {
            ducky.press(KeyCode::Char(character)).await;
            // A keyboard, not a metronome.
            let hold = 24 + ((index * 37) % 5) as u64 * 8 + if character == ' ' { 22 } else { 0 };
            self.still(ducky, hold);
        }
    }

    async fn idle(&mut self, ducky: &mut Harness<'_>, total: u64) {
        let since = Instant::now();
        let mut elapsed = 0;
        ducky.take_captured();
        while elapsed < total {
            tokio::time::sleep(Duration::from_millis(50)).await;
            elapsed += 50;
            ducky.finish_refresh().await;
            ducky.draw();
        }
        self.live(ducky, since);
    }

    async fn enter(&mut self, ducky: &mut Harness<'_>) {
        ducky.take_captured();
        let since = Instant::now();
        ducky.press(KeyCode::Enter).await;
        self.live(ducky, since);
    }
}

#[tokio::main]
async fn main() {
    let width: u16 = std::env::var("DEMO_W")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(84);
    let height: u16 = std::env::var("DEMO_H")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(25);
    let out = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "frames.json".into());
    let panel_only = std::env::args().nth(2).as_deref() == Some("panel");
    let claude_used = if panel_only {
        (62.0, 41.0)
    } else {
        (91.0, 61.0)
    };

    // --- claude: answers the first turn, runs out of quota on the second.
    let mut first = vec![
        (320, started("9f2c41d0", "sonnet", "Claude Sonnet")),
        (220, tool("t1", "Read", "tests/retry.rs")),
        (380, done("t1")),
        (110, tool("t2", "Grep", "backoff")),
        (340, done("t2")),
    ];
    say(
        &mut first,
        240,
        55,
        "It races the real clock.\n\n\
         - `retry_with_backoff` really sleeps between attempts\n\
         - under load, attempt 3 lands after the 250ms deadline\n\
         - inject a `Clock` and the test is deterministic",
    );
    first.push((60, usage(18_420, 356)));
    first.push((
        40,
        RunEvent::Finished {
            success: true,
            exit_code: Some(0),
        },
    ));

    let second = vec![
        (380, started("9f2c41d0", "sonnet", "Claude Sonnet")),
        (260, tool("t3", "Read", "src/retry.rs")),
        (460, done("t3")),
        (
            420,
            RunEvent::Finished {
                success: false,
                exit_code: Some(1),
            },
        ),
    ];

    let claude = DemoProvider::new(
        ProviderId::Claude,
        vec![
            Turn {
                steps: first,
                outcome: Outcome::Answered,
                spent: (18_420, 356),
            },
            Turn {
                steps: second,
                outcome: Outcome::Exhausted(
                    "Claude usage limit reached. Your limit will reset in 2 hours.",
                ),
                spent: (0, 0),
            },
        ],
    );

    // --- codex: takes the conversation over.
    let source_patch = "--- a/src/retry.rs\n+++ b/src/retry.rs\n@@ -12,7 +12,11 @@\n\
        -pub async fn retry_with_backoff<F>(op: F) -> Result<()> {\n\
        +pub async fn retry_with_backoff<F, C>(op: F, clock: &C) -> Result<()>\n\
        +where\n+    C: Clock,\n+{\n\
        -        tokio::time::sleep(delay).await;\n\
        +        clock.sleep(delay).await;\n";
    let test_patch = "--- a/tests/retry.rs\n+++ b/tests/retry.rs\n@@ -40,0 +41,9 @@\n\
        +#[tokio::test]\n+async fn retries_stop_at_the_deadline() {\n\
        +    let clock = FakeClock::new();\n\
        +    let attempts = run_until_deadline(&clock).await;\n\
        +    assert_eq!(attempts, 3);\n+    assert_eq!(clock.slept(), ms(250));\n+}\n\
        -    sleep(ms(260)).await;\n";
    let edited = |file: &str, patch: &str| RunEvent::FileEdited {
        path: root(),
        edit: FileEdit {
            file: file.into(),
            change: FileChange::Patch(patch.into()),
        },
    };
    let mut rescue = vec![
        (420, started("0199a3e7", "gpt-6.1-sol", "GPT-6.1 Sol")),
        (240, tool("c1", "edit", "src/retry.rs")),
        (480, edited("src/retry.rs", source_patch)),
        (40, done("c1")),
        (140, tool("c2", "edit", "tests/retry.rs")),
        (440, edited("tests/retry.rs", test_patch)),
        (40, done("c2")),
        (140, tool("c3", "bash", "cargo test retry")),
        (820, done("c3")),
    ];
    say(
        &mut rescue,
        240,
        55,
        "Picked up where Claude left off.\n\n\
         - `retry_with_backoff` now takes a `Clock`\n\
         - `retries_stop_at_the_deadline` drives a fake one\n\
         - 14 tests pass",
    );
    rescue.push((60, usage(21_050, 512)));
    rescue.push((
        40,
        RunEvent::Finished {
            success: true,
            exit_code: Some(0),
        },
    ));
    let codex = DemoProvider::new(
        ProviderId::Codex,
        vec![Turn {
            steps: rescue,
            outcome: Outcome::Answered,
            spent: (21_050, 512),
        }],
    );
    let vibe = DemoProvider::new(ProviderId::Mistral, vec![]);

    let fixture = Fixture::new()
        .with_adapter(ProviderId::Claude, claude)
        .with_adapter(ProviderId::Codex, codex)
        .with_adapter(ProviderId::Mistral, vibe)
        .with_directory_trust(ducky_cli::trust::Trust::Trusted)
        .with_quota(
            ProviderId::Claude,
            ProviderMetadata {
                model: None,
                quota_windows: vec![
                    window("five hour", claude_used.0, 300),
                    window("weekly", claude_used.1, 10_080),
                ],
            },
        )
        .with_quota(
            ProviderId::Codex,
            ProviderMetadata {
                model: None,
                quota_windows: vec![
                    window("five hour", 18.0, 300),
                    window("weekly", 34.0, 10_080),
                ],
            },
        );

    let mut ducky = fixture.harness_sized(width, height);
    let mut tape = Tape::default();

    ducky.startup_refresh();
    if panel_only {
        tape.idle(&mut ducky, 400).await;
        tape.typed(&mut ducky, "/usage").await;
        tape.enter(&mut ducky).await;
        tape.idle(&mut ducky, 200).await;
        ducky.press(KeyCode::Left).await;
        tape.still(&mut ducky, 60);
        tape.idle(&mut ducky, 300).await;
        tape.mark("providers");
    } else {
        tape.mark("welcome");
        tape.idle(&mut ducky, 1100).await;

        tape.mark("ask");
        tape.typed(&mut ducky, "why is the retry test flaky?").await;
        tape.clock += 280;
        tape.mark("turn1");
        tape.enter(&mut ducky).await;
        tape.mark("answered1");
        tape.idle(&mut ducky, 1000).await;

        tape.mark("ask2");
        tape.typed(&mut ducky, "fix it and add a regression test")
            .await;
        tape.clock += 280;
        tape.mark("turn2");
        tape.enter(&mut ducky).await;
        tape.mark("answered2");
        tape.idle(&mut ducky, 2600).await;
        tape.mark("end");
    }

    if std::env::var("DEMO_TEXT").is_ok() {
        for (index, frame) in ducky.frames().iter().enumerate() {
            println!("===== frame {index} =====\n{frame}");
        }
    }

    let tape = serde_json::json!({
        "width": width,
        "height": height,
        "frames": tape.frames,
        "marks": tape.marks,
    });
    std::fs::write(&out, serde_json::to_string(&tape).unwrap()).unwrap();
    eprintln!("wrote {out}");
}
