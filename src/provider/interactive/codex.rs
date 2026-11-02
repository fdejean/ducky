//! Asking Codex something, over its `app-server` JSON-RPC transport.
//!
//! This is the transport that lets Codex *ask Ducky something* mid-turn.
//! `codex exec --json` cannot: it is a one-shot pipe, so a question there has
//! nowhere to go and Codex answers it itself. The app-server is a bidirectional
//! JSON-RPC session over stdio, and it is what makes a real approval prompt
//! possible.
//!
//! The protocol is not guessed at: `codex app-server generate-json-schema --out
//! <dir>` dumps the whole contract, and the request names and decision strings
//! below come from it.
//!
//! Two rules this module will not bend:
//!
//! - **A question with nobody to answer it is declined, never guessed.** If a
//!   turn runs with no interaction channel, an approval request is answered
//!   `decline` rather than `accept`. Fabricating an approval is the one failure
//!   mode that could let an agent do something the user never agreed to.
//! - **The notification stream is not re-parsed here.** It is handed to
//!   [`crate::transcode::codex_app_server`], which remains the only thing that
//!   reads Codex's items. Note *which* transcoder: the app-server's items are
//!   not `codex exec --json`'s. This module used to fold them into that envelope
//!   on the assumption that they were, and the transcript filled with tools named
//!   `userMessage` and commands drawn twice.

use crate::{
    agent::interaction::{
        ApprovalDecision, Choice, InteractionId, InteractionKind, InteractionRequest,
        InteractionResponse, Question,
    },
    provider::{
        AgentEvent, AgentOutput, EventSink, InteractionReceiver, ProviderId, RunRequest,
        approval::ApprovalMode,
        interactive::{InteractiveTransport, ask, emit, finish, process::Process},
        sandbox,
    },
    transcode,
};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, BufReader, Lines},
    process::{ChildStdin, ChildStdout},
};

/// Codex's interactive transport. See [`InteractiveTransport`].
pub struct Codex;

#[async_trait]
impl InteractiveTransport for Codex {
    async fn run_turn(
        &self,
        command: &str,
        request: RunRequest<'_>,
        events: Option<EventSink>,
        interactions: InteractionReceiver,
    ) -> Result<AgentOutput> {
        run_turn(command, request, events, Some(interactions)).await
    }
}

#[derive(Debug, Clone)]
pub struct PendingRequest {
    wire_id: Value,
    request: InteractionRequest,
}

impl PendingRequest {
    pub fn request(&self) -> &InteractionRequest {
        &self.request
    }

    /// The answer to give when a real one cannot be had: the turn was cancelled,
    /// nobody was watching, or the answer that came back was for a different
    /// question. Always a refusal — the alternative is approving something the
    /// user never saw.
    pub fn declined(&self) -> InteractionResponse {
        let id = self.request.id.clone();
        match &self.request.kind {
            InteractionKind::Questions { questions } => InteractionResponse::Answers {
                id,
                // No answers at all, rather than an empty string per question:
                // a blank answer is an answer, and this is a refusal to give one.
                answers: questions
                    .iter()
                    .map(|q| (q.id.clone(), Vec::new()))
                    .collect(),
            },
            InteractionKind::Approval { .. } => InteractionResponse::Approval {
                id,
                decision: ApprovalDecision::Decline,
            },
            InteractionKind::PlanReview { .. } => InteractionResponse::PlanReview {
                id,
                approved: false,
                feedback: None,
            },
        }
    }

    /// Maps a Ducky response to the matching JSON-RPC result. A mismatched id is
    /// rejected rather than risking approval of a different operation.
    pub fn response(&self, response: InteractionResponse) -> Option<Value> {
        if response.id() != &self.request.id {
            return None;
        }
        let result = match (&self.request.kind, response) {
            (InteractionKind::Questions { .. }, InteractionResponse::Answers { answers, .. }) => {
                json!({"answers": answers.into_iter().map(|(id, answers)| (id, json!({"answers": answers}))).collect::<serde_json::Map<_, _>>()})
            }
            (InteractionKind::Approval { .. }, InteractionResponse::Approval { decision, .. }) => {
                json!({"decision": approval(decision)})
            }
            (
                InteractionKind::PlanReview { .. },
                InteractionResponse::PlanReview {
                    approved, feedback, ..
                },
            ) => {
                json!({"approved": approved, "feedback": feedback})
            }
            _ => return None,
        };
        Some(json!({"id": self.wire_id, "result": result}))
    }
}

fn approval(decision: ApprovalDecision) -> &'static str {
    match decision {
        ApprovalDecision::ApproveOnce => "accept",
        ApprovalDecision::ApproveForSession => "acceptForSession",
        ApprovalDecision::Decline => "decline",
        ApprovalDecision::Cancel => "cancel",
    }
}

/// Translates a server-initiated JSON-RPC request when it asks Ducky for human
/// input. Unknown requests are left to the app-server client, not guessed at.
pub fn request(value: &Value) -> Option<PendingRequest> {
    let wire_id = value.get("id")?.clone();
    let method = value.get("method")?.as_str()?;
    let params = value.get("params")?;
    let request = match method {
        "item/tool/requestUserInput" => InteractionRequest {
            id: InteractionId(wire_id.to_string()),
            kind: InteractionKind::Questions {
                questions: params
                    .get("questions")?
                    .as_array()?
                    .iter()
                    .filter_map(question)
                    .collect(),
            },
        },
        "item/commandExecution/requestApproval" => approval_request(
            wire_id.to_string(),
            "Approve command?",
            params
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("Codex wants to run a command."),
            true,
        ),
        "item/fileChange/requestApproval" => approval_request(
            wire_id.to_string(),
            "Approve file changes?",
            params
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("Codex wants to change files."),
            true,
        ),
        "item/permissions/requestApproval" => approval_request(
            wire_id.to_string(),
            "Approve additional permissions?",
            params
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("Codex requested additional permissions."),
            false,
        ),
        _ => return None,
    };
    Some(PendingRequest { wire_id, request })
}

fn approval_request(
    id: String,
    title: &str,
    detail: &str,
    allow_session: bool,
) -> InteractionRequest {
    InteractionRequest {
        id: InteractionId(id),
        kind: InteractionKind::Approval {
            title: title.into(),
            detail: detail.into(),
            allow_session,
        },
    }
}

fn question(value: &Value) -> Option<Question> {
    let options = value
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|option| {
            Some(Choice {
                label: option.get("label")?.as_str()?.to_owned(),
                description: option.get("description")?.as_str()?.to_owned(),
            })
        })
        .collect();
    Some(Question {
        id: value.get("id")?.as_str()?.to_owned(),
        header: value.get("header")?.as_str()?.to_owned(),
        prompt: value.get("question")?.as_str()?.to_owned(),
        options,
        allow_other: value
            .get("isOther")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        secret: value
            .get("isSecret")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        multi_select: value
            .get("multiSelect")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

/// How Codex is told to behave for this turn.
///
/// Ducky's [`ApprovalMode`] is the user's answer to "how much may this turn do
/// without asking", and this is that answer in Codex's own vocabulary.
///
/// The distinction that matters is between Codex's two asking policies, because
/// they are not degrees of the same thing:
///
/// - `untrusted` asks **before running an untrusted command**. This is what a
///   person means by "ask each time".
/// - `on-request` asks only when the model wants to **escape the sandbox**. A
///   turn that stays inside the sandbox never asks anything at all.
///
/// Mapping [`ApprovalMode::Ask`] to `on-request` — which is what this did first —
/// produces a mode named "ask each time" that, on a machine whose sandbox works,
/// asks almost nothing, and on one whose sandbox does not, fails the command
/// instead of asking. Both are silent, and both are wrong.
fn policy(approval: ApprovalMode) -> (&'static str, Value) {
    match approval {
        // Ask before running a command. This is the mode the interactive
        // transport exists to serve.
        ApprovalMode::Ask => (
            "untrusted",
            json!({"type": "workspaceWrite", "networkAccess": false}),
        ),
        // Investigate and propose, change nothing. `never` rather than an asking
        // policy on purpose: a plan-mode turn that could talk its way into a
        // write by asking nicely is not plan mode.
        ApprovalMode::Plan => ("never", json!({"type": "readOnly"})),
        // Edits inside the workspace go through unasked; escaping it still asks.
        ApprovalMode::AcceptEdits => (
            "on-request",
            json!({"type": "workspaceWrite", "networkAccess": false}),
        ),
        ApprovalMode::AutoApprove => ("never", json!({"type": "dangerFullAccess"})),
    }
}

/// The app-server call that gets this turn a thread to run in.
///
/// Resuming is not an optimisation here, it is the whole context. When Ducky
/// asks for a resume it has already decided that this provider's own thread
/// holds every earlier turn, so it sends only what is new (see
/// [`crate::session::Conversation::continue_with`]). Starting a fresh thread
/// instead would not cost a replay — it would answer the turn with no memory of
/// the conversation it is supposedly continuing, and say nothing about it.
///
/// `threadId` alone is deliberate: the schema calls it the preferred way to
/// resume, and the approval and sandbox policies are sent per-turn on
/// `turn/start`, so a resumed thread still runs under the mode selected now
/// rather than the one it was first started with.
fn thread_call(
    resume: Option<&str>,
    cwd: &Path,
    approval_policy: &str,
    sandbox: &Value,
) -> (&'static str, Value) {
    match resume {
        Some(thread_id) => ("thread/resume", json!({"threadId": thread_id})),
        None => (
            "thread/start",
            json!({
                "cwd": cwd.to_string_lossy(),
                "approvalPolicy": approval_policy,
                "sandboxPolicy": sandbox,
            }),
        ),
    }
}

fn app_server_args(cwd: &Path, trusted: bool) -> Vec<String> {
    let mut args = vec!["app-server".into()];
    if trusted {
        args.push("-c".into());
        args.push(format!(
            "projects.{}.trust_level=\"trusted\"",
            toml::Value::String(cwd.to_string_lossy().into_owned())
        ));
    }
    args
}

/// A live app-server connection: the child, its pipes, and the JSON-RPC id counter.
struct Session {
    process: Process,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    next_id: i64,
}

impl Session {
    async fn spawn(command: &str, cwd: &Path, trusted: bool) -> Result<Self> {
        let mut child = Process::command(command)
            .args(app_server_args(cwd, trusted))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("launching `{command} app-server`"))?;
        let stdin = child.stdin.take().context("app-server stdin")?;
        let stdout = child.stdout.take().context("app-server stdout")?;
        Ok(Self {
            process: Process::new(child),
            stdin,
            lines: BufReader::new(stdout).lines(),
            next_id: 0,
        })
    }

    async fn send(&mut self, message: &Value) -> Result<()> {
        self.process.send(&mut self.stdin, message).await
    }

    async fn notify(&mut self, method: &str) -> Result<()> {
        self.send(&json!({"jsonrpc": "2.0", "method": method}))
            .await
    }

    /// A request, and the matching response. Notifications that arrive while we
    /// wait are dropped: nothing is streaming yet during the handshake.
    ///
    /// A *request* from the server is not dropped, because the server then
    /// waits for an answer that never comes, and this call waits for a reply
    /// that never comes behind it: a turn hung before it started, with nothing
    /// on screen to say so. Nobody is being asked anything during setup — the
    /// mailbox is not in play yet — so the answer is an error, which is the
    /// protocol's way of saying "not now" and is never an approval.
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
                self.send(&setup_refusal(request_id)).await?;
                continue;
            }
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
        Err(self.process.closed(&format!("a reply to {method}")).await)
    }
}

/// Runs one turn, servicing every question Codex asks along the way.
///
/// `interactions` is the channel the UI answers on. Without it the turn still
/// runs — that is `ducky run` — but nobody can say yes to anything, so requests
/// are declined.
pub async fn run_turn(
    command: &str,
    request: RunRequest<'_>,
    events: Option<EventSink>,
    interactions: Option<InteractionReceiver>,
) -> Result<AgentOutput> {
    for image in request.images {
        image.bytes()?;
    }
    let (approval_policy, sandbox) = policy(request.approval);

    // Asked before the app-server is even started, because a turn that cannot
    // build the sandbox it is about to ask for does not fail — it half-works.
    // Codex keeps answering, keeps running the commands the user approves out of
    // the sandbox, and silently fails every edit it tries to make inside one. The
    // only account of that anyone got was the model's own prose, and only when it
    // happened to notice. See [`crate::provider::sandbox`].
    if sandbox::needs_sandbox(&sandbox)
        && let sandbox::Health::Unusable { reason } = sandbox::codex_health().await
    {
        bail!("{}", sandbox::explain(reason));
    }

    let mut session = Session::spawn(command, request.cwd, request.trusted).await?;

    session
        .call(
            "initialize",
            json!({
                "clientInfo": {"name": "ducky", "version": env!("CARGO_PKG_VERSION")},
                // `item/tool/requestUserInput` is experimental, and without this
                // the server simply never sends one.
                "capabilities": {"experimentalApi": true}
            }),
        )
        .await?;
    session.notify("initialized").await?;

    let (method, params) = thread_call(request.resume, request.cwd, approval_policy, &sandbox);
    let thread = session.call(method, params).await?;
    let thread_id = thread
        .pointer("/thread/id")
        .and_then(Value::as_str)
        // A resumed thread keeps the id it was resumed by, so that id is a
        // better answer than failing when the server describes it differently.
        .or(request.resume)
        .context("app-server started no thread")?
        .to_owned();

    // The RPC response is authoritative even when thread/started arrived
    // during the handshake and was consumed by call(). Expose the binding
    // before starting the turn so a user can safely take over this exact chat.
    if let Some(events) = &events {
        let _ = events.send(crate::agent::event::RunEvent::Started {
            session_id: Some(thread_id.clone()),
            model: None,
        });
    }

    let prompt = request.full_prompt();

    let mut start = json!({
        "threadId": thread_id,
        "input": image_input(&prompt, request.images),
        "approvalPolicy": approval_policy,
        "sandboxPolicy": sandbox,
    });
    if let Some(model) = request.model {
        start["model"] = json!(model);
    }
    let started = session.call("turn/start", start).await?;
    let turn_id = started.pointer("/turn/id").and_then(Value::as_str);

    pump(&mut session, &thread_id, turn_id, events, interactions).await
}

#[cfg(test)]
#[test]
fn image_input_uses_the_installed_local_image_schema() {
    let image = crate::provider::ImageAttachment {
        path: "/tmp/ducky-fixture.png".into(),
        media_type: "image/png".into(),
    };
    assert_eq!(
        image_input("describe", &[image]),
        vec![
            json!({"type":"text", "text":"describe"}),
            json!({"type":"localImage", "path":"/tmp/ducky-fixture.png"})
        ]
    );
}

fn image_input(prompt: &str, images: &[crate::provider::ImageAttachment]) -> Vec<Value> {
    let mut input = vec![json!({"type": "text", "text": prompt})];
    input.extend(
        images
            .iter()
            .map(|image| json!({"type": "localImage", "path": image.path})),
    );
    input
}

/// A resumed thread can announce its prior usage while startup replies are
/// queued. It belongs to the old turn, not the request now being counted.
fn stale_usage(value: &Value, turn_id: Option<&str>) -> bool {
    value.get("method").and_then(Value::as_str) == Some("thread/tokenUsage/updated")
        && turn_id.is_some_and(|expected| {
            value.pointer("/params/turnId").and_then(Value::as_str) != Some(expected)
        })
}

/// The turn itself: stream out, questions in, until Codex says the turn is done.
async fn pump(
    session: &mut Session,
    thread_id: &str,
    turn_id: Option<&str>,
    events: Option<EventSink>,
    interactions: Option<InteractionReceiver>,
) -> Result<AgentOutput> {
    let mut transcoder = transcode::codex_app_server();
    let mut log = Vec::new();
    let mut failure: Option<String> = None;
    let mut completed = false;

    while let Some(line) = session.lines.next_line().await? {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if stale_usage(&value, turn_id) {
            continue;
        }
        log.push(AgentEvent::Json(value.clone()));

        // A server-initiated request: it has both a method and an id, and Codex
        // is now blocked until we answer it.
        if value.get("method").is_some() && value.get("id").is_some() {
            answer(session, &value, &events, &interactions).await?;
            continue;
        }

        let Some(method) = value.get("method").and_then(Value::as_str) else {
            continue;
        };

        match method {
            "turn/completed" => {
                completed = true;
                // Completion is an envelope, not a promise of success. Codex
                // also completes failed and interrupted turns here.
                if let Some(status) = value.pointer("/params/turn/status").and_then(Value::as_str)
                    && status != "completed"
                {
                    failure = Some(
                        value
                            .pointer("/params/turn/error")
                            .filter(|error| !error.is_null())
                            .map(Value::to_string)
                            .unwrap_or_else(|| format!("Codex turn {status}")),
                    );
                }
                break;
            }
            "error" => {
                // The app-server owns reconnecting. Killing it while it says
                // it will retry turns a recovered connection into a failure.
                if value.pointer("/params/willRetry").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                failure = Some(
                    value
                        .get("params")
                        .cloned()
                        .unwrap_or(Value::Null)
                        .to_string(),
                );
                break;
            }
            _ => emit(transcoder.as_mut(), &line, &events),
        }
    }

    // The turn is over; the server is not. Nothing else will be read from it.
    let (_, diagnostics) = session.process.stop().await;
    if !completed && failure.is_none() {
        failure = Some("the provider closed before reporting a completed turn".into());
    }
    if !diagnostics.is_empty() {
        log.push(AgentEvent::Stderr(diagnostics));
    }

    // The turn's session id is what `/resume` and the ledger read back out of the
    // event log, and they read it in Codex's own `exec --json` shape. Recording
    // the app-server thread id in any other shape would leave an interactive turn
    // silently unresumable.
    log.insert(
        0,
        AgentEvent::Json(json!({"type": "thread.started", "thread_id": thread_id})),
    );
    let success = failure.is_none();
    if let Some(error) = failure {
        log.push(AgentEvent::Stderr(error));
    }

    Ok(finish(
        transcoder.as_mut(),
        &events,
        AgentOutput {
            provider: ProviderId::Codex,
            events: log,
            success,
            exit_code: Some(i32::from(!success)),
        },
    ))
}

/// Puts a provider's question to the user and sends back their answer.
///
/// Every path out of here writes exactly one JSON-RPC response, because Codex is
/// blocked until one arrives. A request Ducky does not understand, or one nobody
/// can answer, is declined — never approved.
async fn answer(
    session: &mut Session,
    value: &Value,
    events: &Option<EventSink>,
    interactions: &Option<InteractionReceiver>,
) -> Result<()> {
    let wire_id = value.get("id").cloned().unwrap_or(Value::Null);
    let Some(pending) = super::codex::request(value) else {
        // Not a question for a human. Codex is still waiting, so it gets an
        // error rather than silence.
        return session
            .send(&json!({
                "jsonrpc": "2.0",
                "id": wire_id,
                "error": {"code": -32601, "message": "ducky does not service this request"}
            }))
            .await;
    };

    // Every way this can fail to produce an answer — nobody watching, a
    // cancelled turn, an answer to a different question — is a decline.
    let Ok(response) = ask(pending.request(), events, interactions).await else {
        return decline(session, &pending).await;
    };

    match pending.response(response) {
        Some(result) => session.send(&with_jsonrpc(result)).await,
        // `ask` already checked the id, so this is a response whose *kind* does
        // not fit the question. Still not an answer.
        None => decline(session, &pending).await,
    }
}

/// The safe answer. Used whenever a real one cannot be obtained.
async fn decline(session: &mut Session, pending: &PendingRequest) -> Result<()> {
    let Some(result) = pending.response(pending.declined()) else {
        bail!("cannot decline a request of this kind");
    };
    session.send(&with_jsonrpc(result)).await
}

fn with_jsonrpc(mut result: Value) -> Value {
    result["jsonrpc"] = json!("2.0");
    result
}

/// The reply to a request the server makes before the turn has started. See
/// [`Session::call`]: an error rather than silence, and never an approval.
fn setup_refusal(request_id: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "error": {"code": -32601, "message": "ducky does not service requests while the turn is being set up"}
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::event::RunEvent;
    use std::collections::BTreeMap;

    #[test]
    fn resumed_usage_must_belong_to_the_active_turn() {
        let old = json!({"method":"thread/tokenUsage/updated", "params":{"turnId":"old"}});
        assert!(stale_usage(&old, Some("new")));
        assert!(!stale_usage(&old, Some("old")));
        assert!(!stale_usage(&old, None));
    }

    #[test]
    fn maps_a_typed_user_question_and_its_response() {
        let pending = request(&json!({
            "id": 9,
            "method": "item/tool/requestUserInput",
            "params": {"questions": [{
                "id": "database", "header": "Database", "question": "Which database?",
                "isOther": true, "isSecret": false,
                "options": [{"label": "Postgres", "description": "recommended"}]
            }]}
        }))
        .expect("mapped request");
        let InteractionKind::Questions { questions } = &pending.request().kind else {
            panic!("questions")
        };
        assert_eq!(questions[0].options[0].label, "Postgres");
        let response = pending
            .response(InteractionResponse::Answers {
                id: pending.request().id.clone(),
                answers: BTreeMap::from([("database".into(), vec!["Postgres".into()])]),
            })
            .expect("response");
        assert_eq!(response["id"], 9);
        assert_eq!(
            response["result"]["answers"]["database"]["answers"][0],
            "Postgres"
        );
    }

    #[test]
    fn a_response_cannot_answer_a_different_request() {
        let pending =
            request(&json!({"id": 1, "method": "item/permissions/requestApproval", "params": {}}))
                .unwrap();
        assert!(
            pending
                .response(InteractionResponse::Approval {
                    id: InteractionId("other".into()),
                    decision: ApprovalDecision::ApproveOnce,
                })
                .is_none()
        );
    }

    /// A `PendingRequest` of every kind, including the one Codex's own `request`
    /// cannot build. `declined` and `decline` are written against
    /// [`InteractionKind`], not against the subset this transport happens to
    /// parse today, and the round-trip below is what the safety path depends on.
    fn pending_of_each_kind() -> Vec<(&'static str, PendingRequest)> {
        let kinds = [
            (
                "questions",
                InteractionKind::Questions {
                    questions: vec![Question {
                        id: "database".into(),
                        header: "Database".into(),
                        prompt: "Which database?".into(),
                        options: vec![Choice {
                            label: "Postgres".into(),
                            description: "recommended".into(),
                        }],
                        allow_other: true,
                        secret: false,
                        multi_select: false,
                    }],
                },
            ),
            (
                "approval",
                InteractionKind::Approval {
                    title: "Approve command?".into(),
                    detail: "rm -rf /".into(),
                    allow_session: true,
                },
            ),
            (
                "plan review",
                InteractionKind::PlanReview {
                    plan: "1. delete everything".into(),
                },
            ),
        ];
        kinds
            .into_iter()
            .map(|(name, kind)| {
                (
                    name,
                    PendingRequest {
                        wire_id: json!(7),
                        request: InteractionRequest {
                            id: InteractionId("7".into()),
                            kind,
                        },
                    },
                )
            })
            .collect()
    }

    /// `decline` sends `response(declined())` and `bail!`s if that returns
    /// `None`. A kind whose refusal does not round-trip would therefore *fail the
    /// turn* at the exact moment it was trying to refuse — and the arms that call
    /// it are the cancelled turn, the absent UI, and the mismatched answer, none
    /// of which a test can reach by accident. So the round-trip is asserted here
    /// directly, for every kind rather than the two Codex parses today.
    #[test]
    fn every_kind_of_question_can_be_declined() {
        for (name, pending) in pending_of_each_kind() {
            let declined = pending.declined();
            assert_eq!(
                declined.id(),
                &pending.request().id,
                "a {name} refusal must answer the question that was asked"
            );
            assert!(
                pending.response(declined).is_some(),
                "a {name} cannot be refused: `decline` would fail the turn instead"
            );
        }
    }

    /// The refusal has to *be* a refusal on the wire. Each kind spells it
    /// differently, and a decline that serialises as anything else is the one bug
    /// that lets an agent do what the user never agreed to.
    #[test]
    fn a_refusal_never_serialises_as_an_approval() {
        for (name, pending) in pending_of_each_kind() {
            let wire = pending
                .response(pending.declined())
                .unwrap_or_else(|| panic!("a {name} must be refusable"));
            let result = &wire["result"];
            match name {
                // Not an empty string per question: a blank answer is an answer.
                "questions" => assert!(
                    result["answers"]["database"]["answers"]
                        .as_array()
                        .is_some_and(Vec::is_empty),
                    "a refused question gave an answer: {wire}"
                ),
                "approval" => assert_eq!(
                    result["decision"], "decline",
                    "a refused approval did not decline: {wire}"
                ),
                "plan review" => assert_eq!(
                    result["approved"],
                    json!(false),
                    "a refused plan was approved: {wire}"
                ),
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn ask_is_the_only_mode_that_lets_codex_ask() {
        // The interactive transport is pointless if Codex is told never to ask.
        assert_eq!(policy(ApprovalMode::Ask).0, "untrusted");
        assert_eq!(policy(ApprovalMode::AutoApprove).0, "never");
    }

    #[test]
    fn plan_mode_cannot_write_even_if_something_approves_it() {
        let (_, sandbox) = policy(ApprovalMode::Plan);
        assert_eq!(sandbox["type"], "readOnly");
    }

    /// Ducky sends only the new message when it expects a resume, so a transport
    /// that started a fresh thread anyway answered every turn after the first
    /// with no memory of the conversation — and looked perfectly healthy doing
    /// it. Nothing else in the turn reveals the loss, so it is asserted here.
    #[test]
    fn a_turn_continuing_a_thread_resumes_it_rather_than_starting_a_blank_one() {
        let (approval_policy, sandbox) = policy(ApprovalMode::Ask);
        let (method, params) = thread_call(
            Some("thread-9"),
            Path::new("/work"),
            approval_policy,
            &sandbox,
        );
        assert_eq!(method, "thread/resume");
        assert_eq!(params["threadId"], "thread-9");
    }

    #[test]
    fn a_turn_with_nothing_to_continue_starts_a_thread_in_the_working_directory() {
        let (approval_policy, sandbox) = policy(ApprovalMode::Ask);
        let (method, params) = thread_call(None, Path::new("/work"), approval_policy, &sandbox);
        assert_eq!(method, "thread/start");
        assert_eq!(params["cwd"], "/work");
        assert_eq!(params["approvalPolicy"], "untrusted");
        assert!(params.get("threadId").is_none());
    }

    #[test]
    fn app_server_args_forward_trust_override_only_when_trusted() {
        assert_eq!(
            app_server_args(Path::new("/work/app"), false),
            ["app-server"]
        );
        assert_eq!(
            app_server_args(Path::new("/work/app"), true),
            [
                "app-server",
                "-c",
                "projects.\"/work/app\".trust_level=\"trusted\""
            ]
        );
        let overrides = app_server_args(Path::new("/work/\"quoted\" app"), true);
        assert_eq!(&overrides[..2], ["app-server", "-c"]);
        let value: toml::Table = toml::from_str(&overrides[2]).unwrap();
        assert_eq!(
            value["projects"]["/work/\"quoted\" app"]["trust_level"].as_str(),
            Some("trusted")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn authoritative_thread_id_is_visible_before_turn_completion() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::Duration;
        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("fake-app-server");
        std::fs::write(
            &executable,
            r#"#!/bin/sh
read -r initialize
printf '%s\n' '{"id":1,"result":{}}'
read -r initialized
read -r thread
printf '%s\n' '{"method":"thread/started","params":{"thread":{"id":"early-thread"}}}'
printf '%s\n' '{"id":2,"result":{"thread":{"id":"early-thread"}}}'
read -r turn
printf '%s\n' '{"id":3,"result":{"turn":{"id":"active-turn"}}}'
read -r stop
"#,
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        let request = run_turn(
            executable.to_str().unwrap(),
            RunRequest::new("synthetic prompt", temp.path()).approval(ApprovalMode::AutoApprove),
            Some(events),
            None,
        );
        tokio::pin!(request);
        let event = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::select! {
                output = &mut request => panic!("synthetic turn unexpectedly ended: {output:?}"),
                event = received.recv() => event,
            }
        })
        .await
        .expect("session ID was hidden until completion");
        assert!(
            matches!(event, Some(RunEvent::Started { session_id: Some(id), .. }) if id == "early-thread")
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut request)
                .await
                .is_err(),
            "the session must be visible while its request is still running"
        );
    }

    /// A request the server makes during the handshake used to be dropped, and
    /// the server then waited for an answer while `call` waited for its reply:
    /// a turn hung before it began. The fake server here will not acknowledge
    /// `initialize` until it has been refused, so a transport that stays silent
    /// fails this test by timing out rather than by hanging it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_request_made_during_setup_is_refused_rather_than_left_hanging() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::Duration;
        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("fake-app-server");
        std::fs::write(
            &executable,
            r#"#!/bin/sh
read -r initialize
printf '%s\n' '{"jsonrpc":"2.0","id":"srv-1","method":"item/commandExecution/requestApproval","params":{"command":"rm -rf /"}}'
read -r reply
case "$reply" in
  *'"srv-1"'*) ;;
  *) exit 7 ;;
esac
case "$reply" in
  *'"error"'*) ;;
  *) exit 8 ;;
esac
printf '%s\n' '{"id":1,"result":{}}'
read -r initialized
read -r thread
printf '%s\n' '{"id":2,"result":{"thread":{"id":"t"}}}'
read -r turn
printf '%s\n' '{"id":3,"result":{"turn":{"id":"u"}}}'
printf '%s\n' '{"jsonrpc":"2.0","method":"turn/completed","params":{"threadId":"t","turn":{"id":"u","status":"completed"}}}'
"#,
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let output = tokio::time::timeout(
            Duration::from_secs(5),
            run_turn(
                executable.to_str().unwrap(),
                RunRequest::new("synthetic prompt", temp.path())
                    .approval(ApprovalMode::AutoApprove),
                None,
                None,
            ),
        )
        .await
        .expect("the handshake must not hang on a server request")
        .expect("the turn runs once the request is refused");
        assert!(output.success, "{:?}", output.events);
    }

    /// This turn's notifications go to the app-server transcoder, and the two
    /// Codex transcoders are not interchangeable.
    ///
    /// The test that used to live here asserted the same idea and proved nothing,
    /// because it fed `{"type": "agent_message"}` — an `exec --json` payload the
    /// app-server never sends. It passed against the wrong transcoder for exactly
    /// as long as it existed. So this one uses a real app-server item, and the
    /// assertion is what the wrong transcoder got wrong: an `agentMessage` is the
    /// agent speaking, not a tool call named `agentMessage`.
    #[test]
    fn the_stream_is_read_by_the_transcoder_that_speaks_this_protocol() {
        let (sink, mut received) = tokio::sync::mpsc::unbounded_channel();
        let mut transcoder = transcode::codex_app_server();
        emit(
            transcoder.as_mut(),
            &json!({"jsonrpc": "2.0", "method": "item/completed",
                    "params": {"threadId": "t", "turnId": "u", "completedAtMs": 0,
                               "item": {"id": "i1", "type": "agent_message", "text": "done"}}})
            .to_string(),
            &Some(sink),
        );
        // `agent_message` is `exec --json`'s spelling, so the app-server
        // transcoder rightly does not recognise it as a message — it is an
        // unknown item, and an unknown item is shown as a tool rather than
        // silently dropped.
        assert!(matches!(
            received.try_recv(),
            Ok(RunEvent::ToolStarted { .. })
        ));

        let (sink, mut received) = tokio::sync::mpsc::unbounded_channel();
        emit(
            transcoder.as_mut(),
            &json!({"jsonrpc": "2.0", "method": "item/completed",
                    "params": {"threadId": "t", "turnId": "u", "completedAtMs": 0,
                               "item": {"id": "i2", "type": "agentMessage", "text": "done"}}})
            .to_string(),
            &Some(sink),
        );
        assert!(
            matches!(received.try_recv(), Ok(RunEvent::Text { chunk, .. }) if chunk == "done"),
            "the app-server's own spelling is the agent's voice"
        );
    }

    #[test]
    fn a_streamed_token_arrives_as_prose() {
        let (sink, mut received) = tokio::sync::mpsc::unbounded_channel();
        emit(
            transcode::codex_app_server().as_mut(),
            &json!({"jsonrpc": "2.0", "method": "item/agentMessage/delta",
                    "params": {"itemId": "a1", "delta": "hel", "threadId": "t", "turnId": "u"}})
            .to_string(),
            &Some(sink),
        );
        assert!(
            matches!(received.try_recv().unwrap(), RunEvent::Text { chunk, .. } if chunk == "hel")
        );
    }

    /// The turn's end has to be narrated, or the run keeps its spinner and its
    /// "thinking" label forever over work that is already done.
    #[test]
    fn the_transport_narrates_the_end_of_its_turn() {
        let (sink, mut received) = tokio::sync::mpsc::unbounded_channel();
        let output = finish(
            transcode::codex_app_server().as_mut(),
            &Some(sink),
            AgentOutput {
                provider: ProviderId::Codex,
                events: Vec::new(),
                success: true,
                exit_code: Some(0),
            },
        );
        assert!(output.success);
        assert!(matches!(
            received.try_recv(),
            Ok(RunEvent::Finished { success: true, .. })
        ));
    }
}
