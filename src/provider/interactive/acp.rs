//! Asking an agent something over the Agent Client Protocol.
//!
//! ACP <https://agentclientprotocol.com> is a standard, not one vendor's idea,
//! so this is an ACP *client* rather than a Vibe transport that happens to use
//! JSON-RPC. Vibe, OpenCode, and Cursor are bound to it.
//!
//! The shape of a turn: `initialize`, `session/new`, then `session/prompt`,
//! which does not return until the agent has finished. While it runs, the agent
//! sends `session/update` notifications (the narration) and may send
//! `session/request_permission` requests — the questions this module exists for.
//!
//! **Vibe ships ACP as a separate binary, `vibe-acp`.** `vibe acp` is not a
//! subcommand: it is taken as a prompt and opens the interactive TUI, which once
//! led to "Vibe has no ACP" being recorded here as fact. It has.

use crate::{
    agent::interaction::{
        ApprovalDecision, InteractionId, InteractionKind, InteractionRequest, InteractionResponse,
    },
    provider::{
        AgentEvent, AgentOutput, EventSink, InteractionReceiver, ProviderId, RunRequest,
        approval::{ApprovalMode, vibe_agent},
        interactive::{InteractiveTransport, ask, emit, finish, process::Process},
    },
    transcode::{self, Transcoder},
};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, BufReader, Lines},
    process::{ChildStdin, ChildStdout},
};

/// Vibe, over ACP.
pub struct Vibe;

#[async_trait]
impl InteractiveTransport for Vibe {
    async fn run_turn(
        &self,
        command: &str,
        request: RunRequest<'_>,
        events: Option<EventSink>,
        interactions: InteractionReceiver,
    ) -> Result<AgentOutput> {
        run_turn(
            &acp_command(command),
            ProviderId::Mistral,
            request,
            events,
            Some(interactions),
        )
        .await
    }
}

/// OpenCode v2, over its standard ACP command.
pub struct OpenCode;

#[async_trait]
impl InteractiveTransport for OpenCode {
    async fn run_turn(
        &self,
        command: &str,
        request: RunRequest<'_>,
        events: Option<EventSink>,
        interactions: InteractionReceiver,
    ) -> Result<AgentOutput> {
        run_turn(
            command,
            ProviderId::OpenCode,
            request,
            events,
            Some(interactions),
        )
        .await
    }
}

/// Cursor Agent, over its ACP command.
pub struct Cursor;

#[async_trait]
impl InteractiveTransport for Cursor {
    async fn run_turn(
        &self,
        command: &str,
        request: RunRequest<'_>,
        events: Option<EventSink>,
        interactions: InteractionReceiver,
    ) -> Result<AgentOutput> {
        run_turn(
            command,
            ProviderId::Cursor,
            request,
            events,
            Some(interactions),
        )
        .await
    }
}

/// Vibe's ACP entry point, derived from its configured command.
///
/// The package installs `vibe` and `vibe-acp` side by side, so a configured
/// `/opt/x/vibe` implies `/opt/x/vibe-acp`. This is a guess about someone else's
/// packaging, so it is one line and it is here rather than scattered.
fn acp_command(command: &str) -> String {
    format!("{command}-acp")
}

/// How this turn gets a session to run in.
#[derive(Debug, PartialEq, Eq)]
enum SessionCall<'a> {
    /// Continue the conversation the agent already holds.
    Load(&'a str),
    /// Nothing to continue: begin one.
    New,
    /// There is a conversation to continue and the agent cannot continue it.
    Unsupported,
}

/// Whether the agent said it can load a session it is given the id of.
/// Loading is optional in ACP, so silence means no.
fn loads_sessions(handshake: &Value) -> bool {
    handshake
        .pointer("/agentCapabilities/loadSession")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Ducky sends only the new message when it asks for a resume, because it has
/// already decided the agent's own session holds every earlier turn (see
/// [`crate::session::Conversation::continue_with`]). So an agent that answered
/// by starting a fresh session would answer with no memory of the conversation
/// it is supposedly continuing, and nothing in the turn would say so.
///
/// An agent that cannot load a session is therefore refused rather than
/// humoured: a turn that fails is visible, and a turn that quietly forgot
/// everything is not.
fn session_call(resume: Option<&str>, loads_sessions: bool) -> SessionCall<'_> {
    match resume {
        Some(session_id) if loads_sessions => SessionCall::Load(session_id),
        Some(_) => SessionCall::Unsupported,
        None => SessionCall::New,
    }
}

/// Which session mode the turn should run under, given what the agent offers.
///
/// ACP lets an agent publish the modes it has (`availableModes`), and Vibe's are
/// its approval agents under their own names — the very names
/// [`vibe_agent`] already spells for the command line.
///
/// The three answers are kept apart because they are three different situations.
/// An agent that publishes no modes at all cannot be steered, and refusing every
/// such agent would leave this transport able to talk only to Vibe; that one is
/// let through. An agent that publishes modes but not *this* one is a different
/// matter: the turn would run under some other autonomy while the composer went
/// on showing the mode the user chose, and a badge that lies about what a turn
/// may do is worse than no badge at all.
#[derive(Debug, PartialEq, Eq)]
enum ModeCall<'a> {
    /// Ask the agent to switch to this mode before prompting it.
    Set(&'a str),
    /// The agent publishes no modes; there is nothing to set.
    Unsupported,
    /// The agent publishes modes and this is not one of them.
    Missing(&'a str),
}

/// The ids an agent said it has, in the answer to `session/new` or `session/load`.
fn available_modes(session: &Value) -> Vec<&str> {
    session
        .pointer("/modes/availableModes")
        .and_then(Value::as_array)
        .map(|modes| {
            modes
                .iter()
                .filter_map(|mode| mode.get("id").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default()
}

fn mode_call(mode: ApprovalMode, available: &[&str]) -> ModeCall<'static> {
    let wanted = vibe_agent(mode);
    if available.is_empty() {
        return ModeCall::Unsupported;
    }
    if available.contains(&wanted) {
        ModeCall::Set(wanted)
    } else if mode == ApprovalMode::Ask && available.contains(&"default") {
        // Vibe renamed its approval agent from `default` to `ask`. Prefer
        // the current name, while old ACP agents advertise the legacy id.
        ModeCall::Set("default")
    } else {
        ModeCall::Missing(wanted)
    }
}

/// A live ACP connection: the child, its pipes, and the JSON-RPC id counter.
pub(super) struct Session {
    process: Process,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    next_id: i64,
    startup_usage: Option<Value>,
    usage_prelude: Vec<Value>,
}

impl Session {
    async fn spawn(command: &str, provider: ProviderId, request: &RunRequest<'_>) -> Result<Self> {
        let mut process = Process::command(command);
        process
            .current_dir(request.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        match provider {
            ProviderId::Mistral => {
                // Vibe 2.26 hides Plan from the unified picker, while still
                // supporting an explicitly selected native Plan agent. Pin it
                // at process startup so it remains the active advertised mode
                // for both new and restored sessions; set_mode still verifies
                // the requested mode below. Other modes are chosen from the
                // advertised list so older Vibe's `default` Ask alias works.
                // No user configuration is written.
                if request.approval == ApprovalMode::Plan {
                    process.env("VIBE_DEFAULT_AGENT", vibe_agent(request.approval));
                }
                if let Some(model) = request.model {
                    process.env("VIBE_ACTIVE_MODEL", model);
                }
                if request.trusted {
                    process.arg("--trust");
                }
            }
            ProviderId::OpenCode => {
                process.arg("acp");
                // v2 ACP owns a private server that inherits this invocation's
                // environment; it never reconfigures the background service.
                process.env(
                    "OPENCODE_CONFIG_CONTENT",
                    crate::provider::approval::opencode_config(
                        request.approval,
                        std::env::var("OPENCODE_CONFIG_CONTENT").ok().as_deref(),
                    )?,
                );
            }
            ProviderId::Cursor => {
                process.arg("acp");
            }
            ProviderId::Claude | ProviderId::Codex => {}
        }
        let mut child = process
            .spawn()
            .with_context(|| format!("launching `{command}` for {provider} ACP"))?;
        let stdin = child.stdin.take().context("acp stdin")?;
        let stdout = child.stdout.take().context("acp stdout")?;
        Ok(Self {
            process: Process::new(child),
            stdin,
            lines: BufReader::new(stdout).lines(),
            next_id: 0,
            startup_usage: None,
            usage_prelude: Vec::new(),
        })
    }

    pub(super) async fn send(&mut self, message: &Value) -> Result<()> {
        self.process.send(&mut self.stdin, message).await
    }

    /// A request and its response, ignoring anything that arrives meanwhile.
    /// Used for the handshake, and for loading a session — which the agent
    /// answers only after replaying the whole conversation at us, none of which
    /// is news to Ducky.
    ///
    /// A *request* from the agent is not ignored: the agent would wait for an
    /// answer, this call would wait for its reply behind it, and the turn would
    /// hang before it started. Nobody can be asked anything during setup — the
    /// mailbox is not in play yet — so it is answered with an error, which is
    /// "not now" in the protocol's own words and never an approval.
    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        while let Some(line) = self.lines.next_line().await? {
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("method").is_some()
                && let Some(request_id) = value.get("id")
            {
                let refusal = json!({
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "error": {"code": -32601, "message": "ducky does not service requests while the session is being set up"}
                });
                self.send(&refusal).await?;
                continue;
            }
            if value.get("id").and_then(Value::as_i64) != Some(id) {
                // Retain only the latest counter baseline, never replayed prose.
                if value.get("method").and_then(Value::as_str) == Some("session/update")
                    && value
                        .pointer("/params/update/sessionUpdate")
                        .and_then(Value::as_str)
                        == Some("usage_update")
                {
                    self.startup_usage = Some(value);
                }
                continue;
            }
            if let Some(error) = value.get("error") {
                bail!("{method} failed: {error}");
            }
            return value
                .get("result")
                .cloned()
                .with_context(|| format!("{method} returned no result"));
        }
        Err(self.process.closed(&format!("a reply to {method}")).await)
    }
}

#[cfg(test)]
#[test]
fn image_prompt_encodes_acp_image_blocks() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("image.png");
    std::fs::write(&path, crate::provider::test_image()).unwrap();
    let images = [crate::provider::ImageAttachment {
        path,
        media_type: "image/png".into(),
    }];
    let content = image_prompt(&RunRequest::new("describe", temp.path()).images(&images)).unwrap();
    assert_eq!(
        content[1],
        json!({"type":"image", "mimeType":"image/png", "data":base64::Engine::encode(&base64::engine::general_purpose::STANDARD, crate::provider::test_image())})
    );
}

fn image_prompt(request: &RunRequest<'_>) -> Result<Vec<Value>> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut blocks = vec![json!({"type":"text", "text":request.full_prompt()})];
    for image in request.images {
        blocks.push(json!({"type":"image", "mimeType":image.media_type, "data":STANDARD.encode(image.bytes()?)}));
    }
    Ok(blocks)
}

/// Runs one turn over ACP, answering every permission request along the way.
pub async fn run_turn(
    command: &str,
    provider: ProviderId,
    request: RunRequest<'_>,
    events: Option<EventSink>,
    interactions: Option<InteractionReceiver>,
) -> Result<AgentOutput> {
    let content = image_prompt(&request)?;
    let mut session = Session::spawn(command, provider, &request).await?;

    let handshake = session
        .call(
            "initialize",
            json!({
                "protocolVersion": 1,
                // Not optional, whatever the schema says. Vibe forwards these to
                // Mistral's API as request metadata, and the API rejects an empty
                // client name outright — every prompt fails with "metadata value
                // cannot be empty" while the handshake itself looks fine.
                "clientInfo": {"name": "ducky", "version": env!("CARGO_PKG_VERSION")},
                // Ducky does not lend the agent its own filesystem access: the
                // agent already has the directory, and the user vouched for that
                // directory and not for Ducky acting as its proxy.
                "clientCapabilities": {
                    "fs": {"readTextFile": false, "writeTextFile": false},
                    "subagents": provider == ProviderId::Cursor,
                    "_meta": {"opencode/child-session-updates": provider == ProviderId::OpenCode, "subagents": provider == ProviderId::Cursor}
                }
            }),
        )
        .await?;

    anyhow::ensure!(
        request.images.is_empty()
            || handshake
                .pointer("/agentCapabilities/promptCapabilities/image")
                .and_then(Value::as_bool)
                == Some(true),
        "This provider CLI does not advertise image input support; update it or choose Claude or Codex"
    );

    let (session_id, mut opened) = match session_call(request.resume, loads_sessions(&handshake)) {
        SessionCall::Load(session_id) => {
            // The agent replays the conversation as notifications before it
            // answers this call. They are the history Ducky already has on
            // screen, and `call` drops anything that is not the reply.
            let loaded = session
                .call(
                    "session/load",
                    json!({
                        "sessionId": session_id,
                        "cwd": request.cwd.to_string_lossy(),
                        "mcpServers": [],
                    }),
                )
                .await?;
            (session_id.to_owned(), loaded)
        }
        SessionCall::New => {
            let new_session = session
                .call(
                    "session/new",
                    json!({"cwd": request.cwd.to_string_lossy(), "mcpServers": []}),
                )
                .await?;
            let id = new_session
                .get("sessionId")
                .and_then(Value::as_str)
                .context("the ACP agent started no session")?
                .to_owned();
            (id, new_session)
        }
        SessionCall::Unsupported => {
            bail!("{provider} cannot continue this conversation: it does not load sessions")
        }
    };

    // `session/load` answers with the session's modes and model but not with its
    // id — the client just supplied it — so Ducky puts back the one it asked for.
    // With it the two paths hand the transcoder the same shape, and a resumed
    // turn names its session in the transcript exactly as a fresh one does.
    if let Some(result) = opened.as_object_mut() {
        result
            .entry("sessionId")
            .or_insert_with(|| Value::String(session_id.clone()));
    }
    let modes = available_modes(&opened);

    // The turn's autonomy. Until this was sent, the mode the user cycled with
    // Shift+Tab reached every provider *except* this one: the command-line
    // `--agent` that carries it is built for the one-shot path, and an ACP agent
    // is spawned with no arguments at all. Vibe fell back to its own
    // `default_agent` for every turn, so "auto approve" on the composer sat over
    // a turn that still stopped to ask, and "ask each time" over one that might
    // not have.
    if matches!(provider, ProviderId::OpenCode | ProviderId::Cursor) {
        let mode = if request.approval == ApprovalMode::Plan {
            "plan"
        } else if provider == ProviderId::Cursor {
            "agent"
        } else {
            "build"
        };
        select_config(
            &mut session,
            &session_id,
            &mut opened,
            "mode",
            mode,
            provider,
        )
        .await?;
    } else {
        match mode_call(request.approval, &modes) {
            ModeCall::Set(mode_id) => {
                session
                    .call(
                        "session/set_mode",
                        json!({"sessionId": session_id, "modeId": mode_id}),
                    )
                    .await?;
            }
            ModeCall::Unsupported => {}
            ModeCall::Missing(mode_id) => bail!(
                "{provider} has no “{mode_id}” mode, so this turn cannot run under {}. Choose another mode with Shift+Tab.",
                request.approval.label()
            ),
        }
    }

    // The requested model outranks a saved session's default. Check advertised
    // values and explicitly select it before any prompt is sent.
    if let Some(model) = request.model {
        if provider == ProviderId::Cursor {
            // Cursor advertises parameterized canonical IDs beside CLI aliases.
            // Resolve only exact names; unknown locks must never fall back.
            let selected = config_option(&opened, "model")
                .and_then(|option| option.get("options"))
                .and_then(Value::as_array)
                .and_then(|options| {
                    options.iter().find(|option| {
                        option.get("value").and_then(Value::as_str) == Some(model)
                            || option.get("name").and_then(Value::as_str) == Some(model)
                    })
                })
                .and_then(|option| option.get("value"))
                .and_then(Value::as_str)
                .unwrap_or(model)
                .to_owned();
            select_config(
                &mut session,
                &session_id,
                &mut opened,
                "model",
                &selected,
                provider,
            )
            .await?;
        } else if provider == ProviderId::OpenCode {
            let (model, effort) = model
                .split_once('#')
                .map_or((model, None), |(base, effort)| (base, Some(effort)));
            select_config(
                &mut session,
                &session_id,
                &mut opened,
                "model",
                model,
                provider,
            )
            .await?;
            if let Some(effort) = effort {
                select_config(
                    &mut session,
                    &session_id,
                    &mut opened,
                    "effort",
                    effort,
                    provider,
                )
                .await?;
            }
        } else if config_option(&opened, "model").is_some() {
            select_config(
                &mut session,
                &session_id,
                &mut opened,
                "model",
                model,
                provider,
            )
            .await?;
        }
    }

    // The session's own reply is the only place its id and its model are said, so
    // it goes through the transcoder like any other line: that is what names the
    // run in the transcript and gives the session strip something to resume.
    let mut transcoder = transcode::acp();
    emit(
        transcoder.as_mut(),
        &json!({"jsonrpc": "2.0", "result": opened}).to_string(),
        &events,
    );

    let mut usage_prelude = Vec::new();
    if provider == ProviderId::Mistral {
        // Vibe's unified backend restores cumulative token counters. Preserve
        // the load boundary and startup usage for both streaming and replay.
        // These local request records deliberately contain no prompt text.
        if request.resume.is_some() {
            usage_prelude.push(json!({"jsonrpc":"2.0", "method":"session/load", "params":{"sessionId":session_id}}));
            if session
                .startup_usage
                .as_ref()
                .and_then(|value| value.pointer("/params/update/_meta"))
                .is_none()
                && let Some(home) = request.provider_home
            {
                session.startup_usage =
                    persisted_vibe_baseline_in(&session_id, &home.join("logs/session"));
            }
        }
        if let Some(baseline) = session.startup_usage.take() {
            usage_prelude.push(baseline);
        }
        usage_prelude.push(
            json!({"jsonrpc":"2.0", "method":"session/prompt", "params":{"sessionId":session_id}}),
        );
        for value in &usage_prelude {
            emit(transcoder.as_mut(), &value.to_string(), &events);
        }
    }

    session.usage_prelude = usage_prelude;
    session.next_id += 1;
    let turn = session.next_id;
    session
        .send(&json!({
            "jsonrpc": "2.0",
            "id": turn,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": content
            }
        }))
        .await?;

    pump(
        &mut session,
        transcoder.as_mut(),
        (provider, request.approval),
        turn,
        &session_id,
        events,
        interactions,
    )
    .await
}

fn config_option<'a>(opened: &'a Value, id: &str) -> Option<&'a Value> {
    opened
        .get("configOptions")?
        .as_array()?
        .iter()
        .find(|option| option.get("id").and_then(Value::as_str) == Some(id))
}

fn offers(option: &Value, value: &str) -> bool {
    option
        .get("options")
        .and_then(Value::as_array)
        .is_some_and(|options| {
            options
                .iter()
                .any(|option| option.get("value").and_then(Value::as_str) == Some(value))
        })
}

async fn select_config(
    session: &mut Session,
    session_id: &str,
    opened: &mut Value,
    id: &str,
    value: &str,
    provider: ProviderId,
) -> Result<()> {
    let offered = config_option(opened, id).is_some_and(|option| offers(option, value));
    anyhow::ensure!(
        offered,
        "{provider} does not advertise the selected {id} “{value}”. Choose an available value; this turn was not sent."
    );
    let configured = session
        .call(
            "session/set_config_option",
            json!({"sessionId": session_id, "configId": id, "value": value}),
        )
        .await?;
    let options = configured
        .get("configOptions")
        .context("ACP configuration reply omitted configOptions")?;
    opened["configOptions"] = options.clone();
    anyhow::ensure!(
        config_option(opened, id)
            .and_then(|option| option.get("currentValue"))
            .and_then(Value::as_str)
            == Some(value),
        "{provider} did not confirm the requested {id} “{value}”; this turn was not sent."
    );
    Ok(())
}

/// Vibe < 2.26 omits `_meta` token counters on its `usage_update` notifications
/// while still reporting cumulative session totals in `result.usage`. When a
/// session is resumed, read its persisted `meta.json` baseline so the resumed
/// turn's final counters subtract prior spend instead of dropping or doubling it.
///
/// `save_dir` is Vibe's `logs/session`, reached through
/// [`RunRequest::provider_home`] — a request not told where Vibe lives reads
/// nothing, which is what keeps a test out of the developer's own sessions.
fn persisted_vibe_baseline_in(session_id: &str, save_dir: &std::path::Path) -> Option<Value> {
    if session_id.is_empty()
        || session_id.len() > 128
        || !session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return None;
    }
    let short = &session_id[..session_id.len().min(8)];
    let candidates = std::iter::once(save_dir.join("unified").join(session_id)).chain(
        std::fs::read_dir(save_dir)
            .ok()?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with(short))
            }),
    );
    for directory in candidates {
        let Ok(raw) = std::fs::read_to_string(directory.join("meta.json")) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if meta.get("session_id").and_then(Value::as_str) != Some(session_id) {
            continue;
        }
        let stats = meta.get("stats")?;
        let prompt = stats.get("session_prompt_tokens")?.as_u64()?;
        let completion = stats.get("session_completion_tokens")?.as_u64()?;
        let cached = stats
            .get("session_cached_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        return Some(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "usage_update",
                    "_meta": {
                        "promptTokens": prompt,
                        "completionTokens": completion,
                        "cachedTokens": cached,
                    }
                }
            }
        }));
    }
    None
}

/// The turn itself: narration out, permission requests in, until `session/prompt`
/// returns.
async fn pump(
    session: &mut Session,
    transcoder: &mut dyn Transcoder,
    policy: (ProviderId, ApprovalMode),
    turn: i64,
    session_id: &str,
    events: Option<EventSink>,
    interactions: Option<InteractionReceiver>,
) -> Result<AgentOutput> {
    let (provider, approval) = policy;
    let mut log: Vec<AgentEvent> = std::mem::take(&mut session.usage_prelude)
        .into_iter()
        .map(AgentEvent::Json)
        .collect();
    let mut success = false;
    let mut completed = false;

    while let Some(line) = session.lines.next_line().await? {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };

        // A request from the agent: it has a method and an id, and the turn is
        // blocked until it is answered.
        if value.get("method").is_some() && value.get("id").is_some() {
            answer(session, &value, &events, &interactions, provider, approval).await?;
            continue;
        }

        if value.get("id").and_then(Value::as_i64) == Some(turn) {
            completed = value.get("result").is_some() || value.get("error").is_some();
            success = value.get("result").is_some()
                && value.pointer("/result/stopReason").and_then(Value::as_str) != Some("cancelled");
            if value.pointer("/result/stopReason").and_then(Value::as_str) == Some("cancelled") {
                log.push(AgentEvent::Stderr(
                    "The provider cancelled this turn before completing it.".into(),
                ));
            }
            if let Some(error) = value.get("error") {
                success = false;
                log.push(AgentEvent::Stderr(error.to_string()));
            }
            // Transcode the final usage too. The ACP parser reconciles Vibe's
            // cumulative reply with counters already streamed during this turn.
            emit(transcoder, &line, &events);
            log.push(AgentEvent::Json(value));
            break;
        }

        emit(transcoder, &line, &events);
        log.push(AgentEvent::Json(value));
    }

    // The turn is over; the agent is not. Nothing else will be read from it.
    let (_, diagnostics) = session.process.stop().await;
    if !completed {
        log.push(AgentEvent::Stderr(
            "the provider closed before reporting a turn result".into(),
        ));
    }
    if !diagnostics.is_empty() {
        log.push(AgentEvent::Stderr(diagnostics));
    }

    // The session id is what `/resume` reads back out of the log, in the shape
    // the provider's own transcoder would have written it.
    log.insert(
        0,
        AgentEvent::Json(json!({"type": "session_start", "session_id": session_id})),
    );

    Ok(finish(
        transcoder,
        &events,
        AgentOutput {
            provider,
            events: log,
            success,
            exit_code: Some(i32::from(!success)),
        },
    ))
}

/// Puts the agent's permission request to the user and sends back their answer.
///
/// Every path out of here writes exactly one response, because the turn is
/// blocked until one arrives. Anything Ducky cannot put to a user is rejected —
/// never allowed.
async fn answer(
    session: &mut Session,
    value: &Value,
    events: &Option<EventSink>,
    interactions: &Option<InteractionReceiver>,
    provider: ProviderId,
    approval: ApprovalMode,
) -> Result<()> {
    let id = value.get("id").cloned().unwrap_or(Value::Null);
    if provider == ProviderId::Cursor
        && matches!(
            value.get("method").and_then(Value::as_str),
            Some("cursor/ask_question" | "cursor/create_plan")
        )
    {
        return super::cursor::answer(session, value, events, interactions).await;
    }
    if value.get("method").and_then(Value::as_str) != Some("session/request_permission") {
        // Something else ACP allows an agent to ask for — reading a file through
        // the client, say. Ducky declines those capabilities at `initialize`, so
        // this should not arrive; it gets an error rather than silence.
        return session
            .send(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": "ducky does not service this request"}
            }))
            .await;
    }

    let options = value
        .pointer("/params/options")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if provider == ProviderId::Cursor
        && crate::provider::approval::cursor_permission_auto(
            approval,
            value
                .pointer("/params/toolCall/kind")
                .and_then(Value::as_str),
        )
    {
        return respond(
            session,
            &id,
            option(&options, "allow_once").or_else(|| reject(&options)),
        )
        .await;
    }
    let Some(request) = permission_request(value) else {
        return respond(session, &id, reject(&options)).await;
    };

    // ACP has no field for a reason, so all three refusals look the same on the
    // wire: the reject option, which is what `reject` picks.
    let Ok(response) = ask(&request, events, interactions).await else {
        return respond(session, &id, reject(&options)).await;
    };

    let chosen = match response {
        InteractionResponse::Approval { decision, .. } => match decision {
            ApprovalDecision::ApproveOnce => option(&options, "allow_once"),
            ApprovalDecision::ApproveForSession => {
                session_scoped(&options).or_else(|| option(&options, "allow_once"))
            }
            ApprovalDecision::Decline | ApprovalDecision::Cancel => reject(&options),
        },
        _ => reject(&options),
    };
    respond(session, &id, chosen).await
}

/// The option the user picked, or a rejection if the agent did not offer it.
async fn respond(session: &mut Session, id: &Value, option: Option<String>) -> Result<()> {
    let outcome = match option {
        Some(option_id) => json!({"outcome": "selected", "optionId": option_id}),
        // ACP's own word for "no answer was given", which is not the same as a
        // rejection and is what an agent expects when nobody chose.
        None => json!({"outcome": "cancelled"}),
    };
    session
        .send(&json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": outcome}}))
        .await
}

/// The first option of a kind, by ACP's own classification rather than by id:
/// the ids are the agent's to choose, the kinds are the protocol's.
fn option(options: &[Value], kind: &str) -> Option<String> {
    options
        .iter()
        .find(|option| option.get("kind").and_then(Value::as_str) == Some(kind))
        .and_then(|option| option.get("optionId").and_then(Value::as_str))
        .map(str::to_owned)
}

/// "Approve for this session" — and only for this session.
///
/// ACP calls both "remember for this session" and "remember forever"
/// `allow_always`, and tells them apart only by the agent's own option id. Vibe
/// offers `allow_always` and `allow_always_permanent`; the permanent one writes a
/// standing rule into Vibe's own config. Ducky never chooses it: the dialog says
/// "for this session", and "just this once" must never quietly become "forever".
/// This is the same line the trust store draws.
fn session_scoped(options: &[Value]) -> Option<String> {
    options
        .iter()
        .filter(|option| option.get("kind").and_then(Value::as_str) == Some("allow_always"))
        .filter_map(|option| option.get("optionId").and_then(Value::as_str))
        .find(|id| *id == "allow_always")
        .map(str::to_owned)
}

/// The safe answer. `reject_once` where offered; otherwise no selection at all,
/// which ACP reads as cancelled — never an allow.
fn reject(options: &[Value]) -> Option<String> {
    option(options, "reject_once")
}

/// Translates a `session/request_permission` into Ducky's vocabulary.
///
/// ACP asks about a tool call, so this is always an approval. "Approve for this
/// session" is offered only when the agent itself offers a session-scoped option.
pub fn permission_request(value: &Value) -> Option<InteractionRequest> {
    let params = value.get("params")?;
    let options = params.get("options").and_then(Value::as_array)?;
    let tool = params.pointer("/toolCall/title").and_then(Value::as_str);
    let detail = tool
        .map(str::to_owned)
        .or_else(|| {
            // Vibe sends only a toolCallId once it has already described the call
            // in a `session/update`. The pattern it wants to remember is the next
            // best description of what is about to happen.
            options
                .iter()
                .find_map(|option| {
                    option.pointer("/_meta/required_permissions/0/invocation_pattern")
                })
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "The agent wants to use a tool.".to_owned());
    Some(InteractionRequest {
        id: InteractionId(value.get("id")?.to_string()),
        kind: InteractionKind::Approval {
            title: "Approve tool call?".to_owned(),
            detail,
            allow_session: session_scoped(options).is_some(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "session/request_permission",
            "params": {
                "sessionId": "s1",
                "toolCall": {"toolCallId": "t1"},
                "options": [
                    {"kind": "allow_once", "name": "Allow once", "optionId": "allow_once"},
                    {"kind": "allow_always", "name": "Allow for remainder of this session",
                     "optionId": "allow_always",
                     "_meta": {"required_permissions": [
                        {"invocation_pattern": "rm -f hello.txt", "session_pattern": "rm *"}]}},
                    {"kind": "allow_always", "name": "Always allow",
                     "optionId": "allow_always_permanent"},
                    {"kind": "reject_once", "name": "Deny", "optionId": "reject_once"}
                ]
            }
        })
    }

    #[test]
    fn vibe_ships_acp_as_its_own_binary() {
        assert_eq!(acp_command("vibe"), "vibe-acp");
        assert_eq!(acp_command("/opt/x/vibe"), "/opt/x/vibe-acp");
    }

    #[test]
    fn approval_modes_use_the_agents_advertised_ids() {
        let opened = json!({"modes": {"availableModes": [
            {"id": "ask"}, {"id": "plan"}, {"id": "accept-edits"},
            {"id": "auto-approve"}, {"name": "no id"}
        ]}});
        let modes = available_modes(&opened);
        for (mode, id) in [
            (ApprovalMode::Ask, "ask"),
            (ApprovalMode::Plan, "plan"),
            (ApprovalMode::AcceptEdits, "accept-edits"),
            (ApprovalMode::AutoApprove, "auto-approve"),
        ] {
            assert_eq!(mode_call(mode, &modes), ModeCall::Set(id));
        }
        assert_eq!(
            mode_call(ApprovalMode::Plan, &["default"]),
            ModeCall::Missing("plan")
        );
        assert_eq!(mode_call(ApprovalMode::Ask, &[]), ModeCall::Unsupported);
        assert_eq!(
            mode_call(ApprovalMode::Ask, &["default"]),
            ModeCall::Set("default")
        );
        assert_eq!(
            mode_call(ApprovalMode::Ask, &["ask", "default"]),
            ModeCall::Set("ask")
        );
        assert_eq!(
            mode_call(ApprovalMode::Ask, &["auto-approve"]),
            ModeCall::Missing("ask")
        );
    }

    /// Ducky sends only the new message when it expects a resume, so a transport
    /// that started a fresh session anyway answered every turn after the first
    /// with no memory of the conversation — and looked perfectly healthy doing
    /// it. Nothing else in the turn reveals the loss, so it is asserted here.
    #[test]
    fn a_turn_continuing_a_conversation_loads_the_session_rather_than_starting_a_blank_one() {
        assert_eq!(
            session_call(Some("session-9"), true),
            SessionCall::Load("session-9")
        );
    }

    #[test]
    fn a_turn_with_nothing_to_continue_starts_a_session() {
        assert_eq!(session_call(None, true), SessionCall::New);
        assert_eq!(session_call(None, false), SessionCall::New);
    }

    /// Answering with a blank memory is the one outcome worse than failing: the
    /// user cannot see that it happened.
    #[test]
    fn an_agent_that_cannot_load_a_session_is_refused_rather_than_silently_forgetting() {
        assert_eq!(
            session_call(Some("session-9"), false),
            SessionCall::Unsupported
        );
    }

    /// The shape is Vibe's own, as reported by `vibe-acp` during `initialize`.
    /// Reading the capability from the wrong place would silently downgrade
    /// every resumable conversation to [`SessionCall::Unsupported`].
    #[test]
    fn the_load_capability_is_read_from_the_agents_handshake() {
        let handshake = json!({
            "agentCapabilities": {"loadSession": true, "promptCapabilities": {"image": true}},
            "agentInfo": {"name": "@mistralai/mistral-vibe", "version": "2.17.1"},
            "protocolVersion": 1
        });
        assert!(loads_sessions(&handshake));
        assert!(!loads_sessions(
            &json!({"agentCapabilities": {"loadSession": false}})
        ));
        // Optional in ACP: an agent that never mentions it cannot do it.
        assert!(!loads_sessions(&json!({"agentCapabilities": {}})));
    }

    /// The permanent option persists into Vibe's own configuration. Ducky offers
    /// "for this session" and must therefore never select it, however the user
    /// pressed the keys.
    #[test]
    fn approving_for_the_session_never_means_forever() {
        let options = request()["params"]["options"].as_array().unwrap().clone();
        assert_eq!(session_scoped(&options), Some("allow_always".to_owned()));
        assert_ne!(
            session_scoped(&options),
            Some("allow_always_permanent".to_owned()),
            "ducky must not write a standing rule into vibe's config"
        );
    }

    /// If the agent offers no session-scoped option, "approve for session" would
    /// have to become "forever" — so it is not offered at all.
    #[test]
    fn no_session_option_means_the_dialog_does_not_offer_one() {
        let mut value = request();
        value["params"]["options"] = json!([
            {"kind": "allow_once", "optionId": "allow_once"},
            {"kind": "allow_always", "optionId": "allow_always_permanent"},
            {"kind": "reject_once", "optionId": "reject_once"}
        ]);
        let mapped = permission_request(&value).unwrap();
        assert!(matches!(
            mapped.kind,
            InteractionKind::Approval {
                allow_session: false,
                ..
            }
        ));
        assert_eq!(
            session_scoped(value["params"]["options"].as_array().unwrap()),
            None
        );
    }

    #[test]
    fn a_permission_request_reads_as_the_command_it_will_run() {
        let mapped = permission_request(&request()).expect("mapped");
        let InteractionKind::Approval {
            detail,
            allow_session,
            ..
        } = mapped.kind
        else {
            panic!("an approval")
        };
        assert_eq!(detail, "rm -f hello.txt");
        assert!(allow_session);
    }

    /// A titled call is described by its title rather than by the pattern the
    /// agent wants to remember.
    #[test]
    fn a_titled_tool_call_uses_its_title() {
        let mut value = request();
        value["params"]["toolCall"]["title"] = json!("bash: rm -f hello.txt");
        let InteractionKind::Approval { detail, .. } = permission_request(&value).unwrap().kind
        else {
            panic!("an approval")
        };
        assert_eq!(detail, "bash: rm -f hello.txt");
    }

    #[test]
    fn the_options_are_chosen_by_protocol_kind_not_by_name() {
        let options = request()["params"]["options"].as_array().unwrap().clone();
        assert_eq!(
            option(&options, "allow_once"),
            Some("allow_once".to_owned())
        );
        assert_eq!(reject(&options), Some("reject_once".to_owned()));
    }

    /// An agent that offers no rejection still must not be told "allow".
    #[test]
    fn nothing_to_reject_with_is_answered_by_cancelling() {
        assert_eq!(reject(&[]), None);
    }

    /// An agent that asks something during `initialize` used to be ignored, and
    /// then waited for an answer while `call` waited for its reply behind it.
    /// The fake agent here withholds its handshake until it has been refused.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_request_made_during_setup_is_refused_rather_than_left_hanging() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::Duration;
        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("fake-acp");
        std::fs::write(
            &executable,
            r#"#!/bin/sh
read -r initialize
printf '%s\n' '{"jsonrpc":"2.0","id":"agent-1","method":"fs/read_text_file","params":{"path":"/etc/passwd"}}'
read -r reply
case "$reply" in
  *'"agent-1"'*) ;;
  *) exit 7 ;;
esac
case "$reply" in
  *'"error"'*) ;;
  *) exit 8 ;;
esac
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":false}}}'
read -r new_session
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1"}}'
read -r prompt
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"done"}}}}'
printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
"#,
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let output = tokio::time::timeout(
            Duration::from_secs(5),
            run_turn(
                executable.to_str().unwrap(),
                ProviderId::Mistral,
                RunRequest::new("synthetic prompt", temp.path()),
                None,
                None,
            ),
        )
        .await
        .expect("the handshake must not hang on an agent request")
        .expect("the turn runs once the request is refused");
        assert!(output.success, "{:?}", output.events);
    }

    #[test]
    fn persisted_vibe_baseline_reads_matching_session_counters_from_meta() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("session_20261102_17ce3c47");
        std::fs::create_dir_all(&session).unwrap();
        std::fs::write(
            session.join("meta.json"),
            json!({
                "session_id": "17ce3c47-3f0a-a475-496e-8ea063db493f",
                "stats": {
                    "session_prompt_tokens": 4998,
                    "session_completion_tokens": 50,
                    "session_cached_tokens": 120,
                }
            })
            .to_string(),
        )
        .unwrap();
        let baseline =
            persisted_vibe_baseline_in("17ce3c47-3f0a-a475-496e-8ea063db493f", temp.path())
                .unwrap();
        assert_eq!(
            baseline["params"]["update"]["_meta"],
            json!({
                "promptTokens": 4998,
                "completionTokens": 50,
                "cachedTokens": 120,
            })
        );
        assert!(persisted_vibe_baseline_in("../escape", temp.path()).is_none());
    }
}
