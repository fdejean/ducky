//! Asking an agent something over the Agent Client Protocol.
//!
//! ACP <https://agentclientprotocol.com> is a standard, not one vendor's idea,
//! so this is an ACP *client* rather than a Vibe transport that happens to use
//! JSON-RPC. Vibe is currently the only agent bound to it
//! ([`Vibe`]); Gemini speaks ACP too, if it is ever wanted back.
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
    agent::{
        event::{AgentPath, RunEvent},
        interaction::{
            ApprovalDecision, InteractionId, InteractionKind, InteractionRequest,
            InteractionResponse,
        },
    },
    provider::{
        AgentEvent, AgentOutput, EventSink, InteractionReceiver, ProviderId, RunRequest,
        interactive::{InteractiveTransport, emit, finish},
    },
    transcode,
};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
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

/// A live ACP connection: the child, its pipes, and the JSON-RPC id counter.
struct Session {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    next_id: i64,
}

impl Session {
    async fn spawn(command: &str, cwd: &std::path::Path) -> Result<Self> {
        let mut child = Command::new(command)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| {
                format!("launching `{command}`. Vibe ships ACP as a separate binary next to `vibe`")
            })?;
        let stdin = child.stdin.take().context("acp stdin")?;
        let stdout = child.stdout.take().context("acp stdout")?;
        Ok(Self {
            child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            next_id: 0,
        })
    }

    async fn send(&mut self, message: &Value) -> Result<()> {
        self.stdin.write_all(message.to_string().as_bytes()).await?;
        self.stdin.write_all(b"\n").await?;
        self.stdin.flush().await?;
        Ok(())
    }

    /// A request and its response, ignoring anything that arrives meanwhile.
    /// Used for the handshake, and for loading a session — which the agent
    /// answers only after replaying the whole conversation at us, none of which
    /// is news to Ducky.
    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        while let Some(line) = self.lines.next_line().await? {
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("id").and_then(Value::as_i64) != Some(id) {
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
        bail!("the ACP agent closed while waiting for {method}")
    }
}

/// Runs one turn over ACP, answering every permission request along the way.
pub async fn run_turn(
    command: &str,
    provider: ProviderId,
    request: RunRequest<'_>,
    events: Option<EventSink>,
    interactions: Option<InteractionReceiver>,
) -> Result<AgentOutput> {
    let mut session = Session::spawn(command, request.cwd).await?;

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
                "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}}
            }),
        )
        .await?;

    let session_id = match session_call(request.resume, loads_sessions(&handshake)) {
        SessionCall::Load(session_id) => {
            // The agent replays the conversation as notifications before it
            // answers this call. They are the history Ducky already has on
            // screen, and `call` drops anything that is not the reply.
            session
                .call(
                    "session/load",
                    json!({
                        "sessionId": session_id,
                        "cwd": request.cwd.to_string_lossy(),
                        "mcpServers": [],
                    }),
                )
                .await?;
            session_id.to_owned()
        }
        SessionCall::New => {
            let new_session = session
                .call(
                    "session/new",
                    json!({"cwd": request.cwd.to_string_lossy(), "mcpServers": []}),
                )
                .await?;
            new_session
                .get("sessionId")
                .and_then(Value::as_str)
                .context("the ACP agent started no session")?
                .to_owned()
        }
        SessionCall::Unsupported => {
            bail!("{provider} cannot continue this conversation: it does not load sessions")
        }
    };

    let mut prompt = String::new();
    if let Some(preamble) = request.approval.preamble() {
        prompt.push_str(preamble);
        prompt.push_str("\n\n");
    }
    prompt.push_str(request.prompt);

    session.next_id += 1;
    let turn = session.next_id;
    session
        .send(&json!({
            "jsonrpc": "2.0",
            "id": turn,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": prompt}]
            }
        }))
        .await?;

    pump(
        &mut session,
        provider,
        turn,
        &session_id,
        events,
        interactions,
    )
    .await
}

/// The turn itself: narration out, permission requests in, until `session/prompt`
/// returns.
async fn pump(
    session: &mut Session,
    provider: ProviderId,
    turn: i64,
    session_id: &str,
    events: Option<EventSink>,
    interactions: Option<InteractionReceiver>,
) -> Result<AgentOutput> {
    let mut transcoder = transcode::acp();
    let mut log = Vec::new();
    let mut success = true;

    while let Some(line) = session.lines.next_line().await? {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };

        // A request from the agent: it has a method and an id, and the turn is
        // blocked until it is answered.
        if value.get("method").is_some() && value.get("id").is_some() {
            answer(session, &value, &events, &interactions).await?;
            continue;
        }

        if value.get("id").and_then(Value::as_i64) == Some(turn) {
            if let Some(error) = value.get("error") {
                success = false;
                log.push(AgentEvent::Stderr(error.to_string()));
            }
            log.push(AgentEvent::Json(value));
            break;
        }

        emit(transcoder.as_mut(), &line, &events);
        log.push(AgentEvent::Json(value));
    }

    // The turn is over; the agent is not. Nothing else will be read from it.
    let _ = session.child.start_kill();

    // The session id is what `/resume` reads back out of the log, in the shape
    // the provider's own transcoder would have written it.
    log.insert(
        0,
        AgentEvent::Json(json!({"type": "session_start", "session_id": session_id})),
    );

    Ok(finish(
        transcoder.as_mut(),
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
) -> Result<()> {
    let id = value.get("id").cloned().unwrap_or(Value::Null);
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
    let Some(request) = permission_request(value) else {
        return respond(session, &id, reject(&options)).await;
    };

    let (Some(sink), Some(interactions)) = (events, interactions) else {
        return respond(session, &id, reject(&options)).await;
    };
    let _ = sink.send(RunEvent::InteractionRequested {
        path: AgentPath::root(),
        request: request.clone(),
    });

    let Some(response) = interactions.lock().await.recv().await else {
        return respond(session, &id, reject(&options)).await;
    };
    if response.id() != &request.id {
        // The answer belongs to a different question. Refusing it is the point.
        return respond(session, &id, reject(&options)).await;
    }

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
        .find(|id| !id.contains("permanent"))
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
}
