//! Asking Claude something, over its stream-json control protocol.
//!
//! Claude Code speaks a bidirectional control protocol on the same stdio pipes
//! it streams its answer over. When it is spawned with
//! `--permission-prompt-tool stdio`, a tool call it cannot approve by itself
//! becomes a `control_request` addressed to us, and the turn blocks until a
//! `control_response` comes back.
//!
//! The protocol is not guessed at: the official `@anthropic-ai/claude-agent-sdk`
//! passes exactly `--permission-prompt-tool stdio` for its `canUseTool`
//! callback, and answers the same `can_use_tool` request this module does.
//!
//! **Claude auto-allows read-only commands.** `cat`, `ls` and friends never
//! produce a request, so a turn that asks nothing is not evidence this is
//! broken — it is evidence the turn wanted nothing dangerous. Anything that
//! tests this must use a command that mutates.

use crate::{
    agent::{
        event::{AgentPath, RunEvent},
        interaction::{ApprovalDecision, InteractionId, InteractionKind, InteractionRequest},
    },
    provider::{
        AgentEvent, AgentOutput, EventSink, InteractionReceiver, ProviderId, RunRequest,
        interactive::{InteractiveTransport, emit, finish},
    },
    transcode,
};
use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
};

/// Claude's interactive transport. See [`InteractiveTransport`].
pub struct Claude;

#[async_trait]
impl InteractiveTransport for Claude {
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

/// A live Claude session: the child and its pipes.
struct Session {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

impl Session {
    async fn spawn(command: &str, request: &RunRequest<'_>) -> Result<Self> {
        let mut args = vec![
            "--print".to_owned(),
            // `--output-format stream-json` is refused with `--print` unless
            // `--verbose` is also given. Claude says so and exits.
            "--verbose".to_owned(),
            "--input-format".to_owned(),
            "stream-json".to_owned(),
            "--output-format".to_owned(),
            "stream-json".to_owned(),
            // The whole reason this transport exists: route permission decisions
            // to us over stdio instead of Claude deciding for itself.
            "--permission-prompt-tool".to_owned(),
            "stdio".to_owned(),
        ];
        if let Some(model) = request.model {
            args.extend(["--model".to_owned(), model.to_owned()]);
        }
        if let Some(session_id) = request.resume {
            args.extend(["--resume".to_owned(), session_id.to_owned()]);
        }
        crate::provider::approval::apply(ProviderId::Claude, request.approval, &mut args);

        let mut child = Command::new(command)
            .args(args)
            .current_dir(request.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("launching `{command}` in stream-json mode"))?;
        let stdin = child.stdin.take().context("claude stdin")?;
        let stdout = child.stdout.take().context("claude stdout")?;
        Ok(Self {
            child,
            stdin,
            lines: BufReader::new(stdout).lines(),
        })
    }

    async fn send(&mut self, message: &Value) -> Result<()> {
        self.stdin.write_all(message.to_string().as_bytes()).await?;
        self.stdin.write_all(b"\n").await?;
        self.stdin.flush().await?;
        Ok(())
    }
}

/// Runs one turn, answering every permission request Claude raises along the way.
pub async fn run_turn(
    command: &str,
    request: RunRequest<'_>,
    events: Option<EventSink>,
    interactions: Option<InteractionReceiver>,
) -> Result<AgentOutput> {
    let mut session = Session::spawn(command, &request).await?;

    // The SDK opens with this, and Claude answers with the session's commands and
    // capabilities. It is also what puts the control channel in play.
    session
        .send(&json!({
            "type": "control_request",
            "request_id": "ducky-init",
            "request": {"subtype": "initialize"}
        }))
        .await?;

    let mut prompt = String::new();
    if let Some(preamble) = request.approval.preamble() {
        prompt.push_str(preamble);
        prompt.push_str("\n\n");
    }
    prompt.push_str(request.prompt);
    session
        .send(&json!({
            "type": "user",
            "message": {"role": "user", "content": prompt}
        }))
        .await?;

    pump(&mut session, events, interactions).await
}

/// The turn itself: stream out, permission requests in, until Claude reports a
/// result.
async fn pump(
    session: &mut Session,
    events: Option<EventSink>,
    interactions: Option<InteractionReceiver>,
) -> Result<AgentOutput> {
    let mut transcoder = transcode::for_provider(ProviderId::Claude);
    let mut log = Vec::new();
    let mut success = true;

    while let Some(line) = session.lines.next_line().await? {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("control_request") => {
                answer(session, &value, &events, &interactions).await?;
                // Not part of the answer: Ducky's own question, not Claude's work.
                continue;
            }
            // Our own initialize being acknowledged.
            Some("control_response") => continue,
            Some("result") => {
                success = value.get("is_error").and_then(Value::as_bool) != Some(true);
                log.push(AgentEvent::Json(value.clone()));
                emit(transcoder.as_mut(), &line, &events);
                break;
            }
            _ => {}
        }
        log.push(AgentEvent::Json(value));
        emit(transcoder.as_mut(), &line, &events);
    }

    // The turn is over; nothing more will be read from the child.
    let _ = session.child.start_kill();

    // Claude's stream-json is the same shape the ordinary `--print` path
    // produces, so it went to the existing transcoder rather than a second
    // parser. Codex's app-server is not — see [`super::codex`].
    Ok(finish(
        transcoder.as_mut(),
        &events,
        AgentOutput {
            provider: ProviderId::Claude,
            events: log,
            success,
            exit_code: Some(i32::from(!success)),
        },
    ))
}

/// Puts Claude's permission request to the user and sends back their answer.
///
/// Every path out of here writes exactly one `control_response`, because the
/// turn is blocked until one arrives. Anything Ducky cannot put to a user is
/// denied — never allowed.
async fn answer(
    session: &mut Session,
    value: &Value,
    events: &Option<EventSink>,
    interactions: &Option<InteractionReceiver>,
) -> Result<()> {
    let request_id = value
        .get("request_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let Some(pending) = permission_request(value) else {
        // A control request Ducky does not service. Claude is still waiting, so
        // it gets an error rather than silence.
        return session
            .send(&json!({
                "type": "control_response",
                "response": {
                    "subtype": "error",
                    "request_id": request_id,
                    "error": "ducky does not service this request"
                }
            }))
            .await;
    };

    let (Some(sink), Some(interactions)) = (events, interactions) else {
        return deny(session, &request_id, "no one is watching this turn").await;
    };
    let _ = sink.send(RunEvent::InteractionRequested {
        path: AgentPath::root(),
        request: pending.clone(),
    });

    let Some(response) = interactions.lock().await.recv().await else {
        return deny(session, &request_id, "the turn was cancelled").await;
    };
    if response.id() != &pending.id {
        // The answer is to a different question. Refusing it is the point: the
        // alternative is allowing the wrong tool call.
        return deny(session, &request_id, "answered a different request").await;
    }

    use crate::agent::interaction::InteractionResponse;
    match response {
        InteractionResponse::Approval { decision, .. } => match decision {
            ApprovalDecision::ApproveOnce | ApprovalDecision::ApproveForSession => {
                allow(session, &request_id, value).await
            }
            ApprovalDecision::Decline | ApprovalDecision::Cancel => {
                deny(session, &request_id, "the user declined").await
            }
        },
        // A rejected plan is the one denial that is not the end of the road:
        // Claude reads the message and plans again, so the user's feedback is
        // worth more here than anywhere else. Without it Claude only learns
        // that it was wrong, not how.
        InteractionResponse::PlanReview {
            approved, feedback, ..
        } => match (approved, feedback) {
            (true, _) => allow(session, &request_id, value).await,
            (false, Some(feedback)) => deny(session, &request_id, &feedback).await,
            (false, None) => {
                deny(
                    session,
                    &request_id,
                    "the user rejected this plan; revise it",
                )
                .await
            }
        },
        InteractionResponse::Answers { .. } => {
            deny(session, &request_id, "the wrong kind of answer").await
        }
    }
}

/// `allow` echoes the tool input back: Claude re-reads it, so this is where an
/// edited input would go. Ducky does not edit it — the user approved what they
/// were shown, and sending back anything else would make the dialog a lie.
async fn allow(session: &mut Session, request_id: &str, request: &Value) -> Result<()> {
    let input = request
        .pointer("/request/input")
        .cloned()
        .unwrap_or_else(|| json!({}));
    session
        .send(&json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": request_id,
                "response": {"behavior": "allow", "updatedInput": input}
            }
        }))
        .await
}

/// The safe answer, used whenever a real approval cannot be obtained.
async fn deny(session: &mut Session, request_id: &str, message: &str) -> Result<()> {
    session
        .send(&json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": request_id,
                "response": {"behavior": "deny", "message": message}
            }
        }))
        .await
}

/// Translates a `can_use_tool` control request into Ducky's vocabulary.
///
/// Claude asks about a *tool call*, so this is an approval rather than a
/// question — except for the one tool call that is really a question:
/// [`ExitPlanMode`](plan_review). `permission_suggestions` is Claude offering a
/// rule that would stop it asking again, which is exactly what "approve for this
/// session" means.
pub fn permission_request(value: &Value) -> Option<InteractionRequest> {
    let request = value.get("request")?;
    if request.get("subtype").and_then(Value::as_str)? != "can_use_tool" {
        return None;
    }
    let id = InteractionId(value.get("request_id")?.as_str()?.to_owned());
    if let Some(plan) = plan_review(request) {
        return Some(InteractionRequest {
            id,
            kind: InteractionKind::PlanReview { plan },
        });
    }
    let tool = request
        .get("display_name")
        .or_else(|| request.get("tool_name"))
        .and_then(Value::as_str)
        .unwrap_or("a tool");
    let detail = request
        .get("description")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            request
                .get("input")
                .map(|input| summarise(request.get("tool_name").and_then(Value::as_str), input))
        })
        .unwrap_or_else(|| format!("Claude wants to use {tool}."));
    Some(InteractionRequest {
        id,
        kind: InteractionKind::Approval {
            title: format!("Approve {tool}?"),
            detail,
            allow_session: request
                .get("permission_suggestions")
                .and_then(Value::as_array)
                .is_some_and(|suggestions| !suggestions.is_empty()),
        },
    })
}

/// The plan, when this request is Claude presenting one.
///
/// `ExitPlanMode` arrives as an ordinary tool call needing permission, but it is
/// not one: nothing happens to the machine either way. Claude is asking whether
/// the plan is right before it starts work, and "may I use ExitPlanMode?" is a
/// question about a tool where the user is being asked about a plan. This is the
/// one place a provider genuinely asks for a plan review, and it is what
/// [`InteractionKind::PlanReview`] is for.
fn plan_review(request: &Value) -> Option<String> {
    (request.get("tool_name").and_then(Value::as_str) == Some("ExitPlanMode"))
        .then(|| {
            request
                .pointer("/input/plan")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .flatten()
}

/// What the tool is about to do, in one line the user can judge.
fn summarise(tool: Option<&str>, input: &Value) -> String {
    let field = match tool {
        Some("Bash") => "command",
        Some("Read" | "Write" | "Edit") => "file_path",
        _ => "",
    };
    input
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| input.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn can_use_tool() -> Value {
        json!({
            "type": "control_request",
            "request_id": "req-1",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "display_name": "Bash",
                "input": {"command": "rm -rf /", "description": "Remove everything"},
                "description": "Remove everything",
                "permission_suggestions": [{"type": "addRules", "rules": []}]
            }
        })
    }

    #[test]
    fn a_tool_claude_cannot_approve_itself_becomes_an_approval() {
        let request = permission_request(&can_use_tool()).expect("mapped");
        assert_eq!(request.id, InteractionId("req-1".into()));
        let InteractionKind::Approval {
            title,
            detail,
            allow_session,
        } = request.kind
        else {
            panic!("an approval")
        };
        assert_eq!(title, "Approve Bash?");
        assert_eq!(detail, "Remove everything");
        assert!(
            allow_session,
            "claude offered a rule, which is what approve-for-session means"
        );
    }

    /// Without a suggested rule there is nothing to remember, so the dialog must
    /// not offer to remember it.
    #[test]
    fn no_suggested_rule_means_no_session_approval() {
        let mut value = can_use_tool();
        value["request"]["permission_suggestions"] = json!([]);
        let request = permission_request(&value).unwrap();
        assert!(matches!(
            request.kind,
            InteractionKind::Approval {
                allow_session: false,
                ..
            }
        ));
    }

    /// The user judges the command, not the JSON. A Bash call with no
    /// description still has to read as the command it will run.
    #[test]
    fn a_bash_call_is_summarised_as_its_command() {
        let mut value = can_use_tool();
        value["request"]
            .as_object_mut()
            .unwrap()
            .remove("description");
        let request = permission_request(&value).unwrap();
        let InteractionKind::Approval { detail, .. } = request.kind else {
            panic!("an approval")
        };
        assert_eq!(detail, "rm -rf /");
    }

    /// `ExitPlanMode` is a tool call in the protocol and a question in reality.
    /// It is the only thing any provider sends that is genuinely a plan review.
    #[test]
    fn exit_plan_mode_is_a_plan_review_not_a_tool_approval() {
        let request = permission_request(&json!({
            "type": "control_request",
            "request_id": "plan-1",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "ExitPlanMode",
                "display_name": "ExitPlanMode",
                "input": {"plan": "# Add subtract\n\nEdit calc.py."},
                "permission_suggestions": []
            }
        }))
        .expect("mapped");
        assert_eq!(
            request.kind,
            InteractionKind::PlanReview {
                plan: "# Add subtract\n\nEdit calc.py.".into()
            },
            "approving a plan is not approving a tool call: nothing happens to \
             the machine either way, and the user is judging the plan"
        );
    }

    /// Claude sends other control requests. Only the permission ones are ours.
    #[test]
    fn other_control_requests_are_not_ours_to_answer() {
        assert!(
            permission_request(&json!({
                "type": "control_request",
                "request_id": "x",
                "request": {"subtype": "request_user_dialog"}
            }))
            .is_none()
        );
    }
}
