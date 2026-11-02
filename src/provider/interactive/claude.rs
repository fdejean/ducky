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
    agent::interaction::{
        ApprovalDecision, Choice, InteractionId, InteractionKind, InteractionRequest, Question,
    },
    provider::{
        AgentEvent, AgentOutput, EventSink, InteractionReceiver, ProviderId, RunRequest,
        interactive::{InteractiveTransport, ask, emit, finish, process::Process},
    },
    transcode,
};
use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, BufReader, Lines},
    process::{ChildStdin, ChildStdout},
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
    process: Process,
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

        let mut child = Process::command(command)
            .args(args)
            .current_dir(request.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("launching `{command}` in stream-json mode"))?;
        let stdin = child.stdin.take().context("claude stdin")?;
        let stdout = child.stdout.take().context("claude stdout")?;
        Ok(Self {
            process: Process::new(child),
            stdin,
            lines: BufReader::new(stdout).lines(),
        })
    }

    async fn send(&mut self, message: &Value) -> Result<()> {
        self.process.send(&mut self.stdin, message).await
    }
}

/// Runs one turn, answering every permission request Claude raises along the way.
pub async fn run_turn(
    command: &str,
    request: RunRequest<'_>,
    events: Option<EventSink>,
    interactions: Option<InteractionReceiver>,
) -> Result<AgentOutput> {
    let message = user_message(&request)?;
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

    session.send(&message).await?;

    pump(&mut session, events, interactions).await
}

/// The turn's opening message, in Claude's stream-json shape.
///
/// Split from [`run_turn`] so that what Claude is actually *told* can be
/// asserted without a child process. Everything else in this transport is the
/// protocol; this is the turn.
fn user_message(request: &RunRequest<'_>) -> Result<Value> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let content = if request.images.is_empty() {
        json!(request.full_prompt())
    } else {
        let mut blocks = vec![json!({"type": "text", "text": request.full_prompt()})];
        for image in request.images {
            let bytes = image.bytes()?;
            blocks.push(json!({"type": "image", "source": {
                "type": "base64", "media_type": image.media_type, "data": STANDARD.encode(bytes)
            }}));
        }
        json!(blocks)
    };
    Ok(json!({"type": "user", "message": {"role": "user", "content": content}}))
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
    let mut success = false;
    let mut completed = false;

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
                completed = true;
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
    let (_, diagnostics) = session.process.stop().await;
    if !completed {
        log.push(AgentEvent::Stderr(
            "the provider closed before reporting a turn result".into(),
        ));
    }
    if !diagnostics.is_empty() {
        log.push(AgentEvent::Stderr(diagnostics));
    }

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

    // Claude's protocol carries a reason back, so the denial says which of the
    // three it was rather than only that it was refused.
    let response = match ask(&pending, events, interactions).await {
        Ok(response) => response,
        Err(unanswered) => return deny(session, &request_id, unanswered.why()).await,
    };

    use crate::agent::interaction::InteractionResponse;
    match response {
        InteractionResponse::Approval { decision, .. } => match decision {
            ApprovalDecision::ApproveOnce => allow(session, &request_id, value).await,
            // "For the session" has to reach Claude, or it is "once" wearing a
            // different label: the dialog said the question would not come
            // back, and Claude would ask it again on the next command.
            ApprovalDecision::ApproveForSession => {
                allow_for_session(session, &request_id, value).await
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
        // `AskUserQuestion` is the one tool answered with choices rather than a
        // yes/no. The picks travel back inside the tool's own input, which is
        // what Claude re-reads to produce the tool result.
        InteractionResponse::Answers { answers, .. } => {
            if answers.values().all(Vec::is_empty) {
                // Every question was left blank: that is a refusal, not an answer.
                return deny(session, &request_id, "the user declined to answer").await;
            }
            allow_questions(session, &request_id, value, &answers).await
        }
    }
}

/// Echoes the tool input back with the user's picks folded in, the way Claude
/// expects `AskUserQuestion` answers: `updatedInput.answers` maps each question's
/// prompt to the chosen label(s), joined with `, ` when more than one was picked.
async fn allow_questions(
    session: &mut Session,
    request_id: &str,
    request: &Value,
    answers: &std::collections::BTreeMap<String, Vec<String>>,
) -> Result<()> {
    let mut input = request
        .pointer("/request/input")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let picks = answers
        .iter()
        .filter(|(_, chosen)| !chosen.is_empty())
        .map(|(question, chosen)| (question.clone(), Value::from(chosen.join(", "))))
        .collect::<serde_json::Map<_, _>>();
    if let Some(object) = input.as_object_mut() {
        object.insert("answers".to_owned(), Value::Object(picks));
    }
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

/// `allow`, plus the rules that stop Claude asking again — for this session.
///
/// The SDK's `PermissionResult` carries them as `updatedPermissions`, and the
/// ones sent are Claude's own suggestions from the request, re-scoped by
/// [`session_rules`]. Nothing here is invented: Ducky only ever hands back a
/// rule Claude proposed, and only with the destination the dialog promised.
async fn allow_for_session(session: &mut Session, request_id: &str, request: &Value) -> Result<()> {
    let input = request
        .pointer("/request/input")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let rules = request
        .get("request")
        .map(session_rules)
        .unwrap_or_default();
    session
        .send(&json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": request_id,
                "response": {
                    "behavior": "allow",
                    "updatedInput": input,
                    "updatedPermissions": rules
                }
            }
        }))
        .await
}

/// The rules Claude suggested remembering, scoped to this session and nothing
/// wider.
///
/// `permission_suggestions` are the SDK's `PermissionUpdate`s. Each names a
/// `destination`, and Claude's own interface writes some of them to
/// `localSettings` or `projectSettings` — which is "forever", on disk, in a file
/// that is Claude's and not Ducky's. The dialog said "for this session", so
/// every suggestion goes back with `destination: "session"`, the one that lives
/// and dies with the process. This is the line [`super::acp::session_scoped`]
/// draws for ACP and the trust store draws for directories: "just this once"
/// must never quietly become "always".
///
/// Only `addRules` is sent at all. A `setMode` suggestion would change how much
/// the whole turn may do, and nothing but Shift+Tab in the composer may do that.
fn session_rules(request: &Value) -> Vec<Value> {
    request
        .get("permission_suggestions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|suggestion| suggestion.get("type").and_then(Value::as_str) == Some("addRules"))
        .map(|suggestion| {
            let mut rule = suggestion.clone();
            rule["destination"] = json!("session");
            rule
        })
        .collect()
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
    if let Some(questions) = ask_user_questions(request) {
        return Some(InteractionRequest {
            id,
            kind: InteractionKind::Questions { questions },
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
            // Offered only when there is a rule Ducky would actually send back:
            // a button that says "for the session" over an answer that is
            // really "once" is the dialog lying.
            allow_session: !session_rules(request).is_empty(),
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

/// The questions, when this request is Claude asking the user to choose.
///
/// `AskUserQuestion` arrives as an ordinary tool call needing permission, but —
/// like [`ExitPlanMode`](plan_review) — nothing happens to the machine when it
/// runs. It is Claude asking the user to pick between options, so it becomes a
/// [`InteractionKind::Questions`] rather than a raw approval whose `detail` is a
/// wall of JSON. The user's answers travel back in the tool's `updatedInput`;
/// see [`allow_questions`].
///
/// Each question's [`Question::id`] is its own prompt text, because that is the
/// key Claude expects in the `answers` map it reads back.
fn ask_user_questions(request: &Value) -> Option<Vec<Question>> {
    if request.get("tool_name").and_then(Value::as_str)? != "AskUserQuestion" {
        return None;
    }
    let questions = request
        .pointer("/input/questions")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(ask_user_question)
        .collect::<Vec<_>>();
    (!questions.is_empty()).then_some(questions)
}

/// One `AskUserQuestion` entry, in Ducky's vocabulary.
fn ask_user_question(value: &Value) -> Option<Question> {
    let prompt = value.get("question")?.as_str()?.to_owned();
    let options = value
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|option| {
            Some(Choice {
                label: option.get("label")?.as_str()?.to_owned(),
                description: option
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            })
        })
        .collect();
    Some(Question {
        header: value
            .get("header")
            .and_then(Value::as_str)
            .unwrap_or("Question")
            .to_owned(),
        // The prompt is the answer key Claude reads back, so it is also the id.
        id: prompt.clone(),
        prompt,
        options,
        // AskUserQuestion always lets the user write their own answer.
        allow_other: true,
        secret: false,
        multi_select: value
            .get("multiSelect")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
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
    use crate::provider::approval::ApprovalMode;
    use std::path::Path;

    #[test]
    fn images_are_real_base64_blocks_and_missing_files_fail() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("image.png");
        std::fs::write(&path, crate::provider::test_image()).unwrap();
        let images = [crate::provider::ImageAttachment {
            path: path.clone(),
            media_type: "image/png".into(),
        }];
        let request = RunRequest::new("describe", temp.path()).images(&images);
        let message = user_message(&request).unwrap();
        assert_eq!(
            message["message"]["content"][1],
            json!({"type":"image", "source":{"type":"base64", "media_type":"image/png", "data":base64::Engine::encode(&base64::engine::general_purpose::STANDARD, crate::provider::test_image())}})
        );
        std::fs::remove_file(path).unwrap();
        assert!(
            user_message(&request)
                .unwrap_err()
                .to_string()
                .contains("reading image attachment")
        );
    }

    /// What Claude is told, in the shape it is told it. The interactive
    /// transports each build this themselves, and this one had no test that the
    /// prompt survived the trip at all — a turn whose message was malformed
    /// would look like a provider that answered nothing.
    #[test]
    fn the_turn_carries_the_users_prompt_to_claude() {
        let message =
            user_message(&RunRequest::new("rename the lexer", Path::new("/work"))).unwrap();

        assert_eq!(message["type"], "user");
        assert_eq!(message["message"]["role"], "user");
        assert_eq!(message["message"]["content"], "rename the lexer");
    }

    /// Plan mode reaches Claude two ways — `--permission-mode plan` on the
    /// command line, and the preamble in the prompt. This transport does not
    /// render a command line, so the preamble is the *only* thing telling Claude
    /// to plan here, and a turn that lost it would argue with a sandbox it was
    /// never told about rather than answering with a plan.
    #[test]
    fn a_plan_mode_turn_tells_claude_to_plan() {
        let message = user_message(
            &RunRequest::new("rename the lexer", Path::new("/work")).approval(ApprovalMode::Plan),
        )
        .unwrap();

        let content = message["message"]["content"]
            .as_str()
            .expect("the content is text");
        assert!(
            content.starts_with(ApprovalMode::Plan.preamble().unwrap()),
            "claude was not told to plan: {content}"
        );
        assert!(content.ends_with("rename the lexer"), "{content}");
    }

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
    /// not offer to remember it. A suggestion Ducky will not send back — a mode
    /// change — counts as nothing to remember.
    #[test]
    fn no_suggested_rule_means_no_session_approval() {
        for suggestions in [
            json!([]),
            json!([{"type": "setMode", "mode": "bypassPermissions", "destination": "session"}]),
        ] {
            let mut value = can_use_tool();
            value["request"]["permission_suggestions"] = suggestions.clone();
            let request = permission_request(&value).unwrap();
            assert!(
                matches!(
                    request.kind,
                    InteractionKind::Approval {
                        allow_session: false,
                        ..
                    }
                ),
                "offered to remember {suggestions} when nothing would be sent back"
            );
        }
    }

    /// "For the session" is kept to the session. Claude's suggestion may name a
    /// settings file as its destination — that is Claude's own "don't ask again"
    /// writing to disk — and it goes back re-scoped, so the answer the dialog
    /// described is the answer Claude receives. A `setMode` suggestion is not
    /// sent at all: only Shift+Tab changes how much a turn may do.
    #[test]
    fn approving_for_the_session_never_writes_a_rule_to_disk_or_changes_the_mode() {
        let request = json!({
            "subtype": "can_use_tool",
            "tool_name": "Bash",
            "input": {"command": "cargo test"},
            "permission_suggestions": [
                {"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": "cargo test:*"}],
                 "behavior": "allow", "destination": "localSettings"},
                {"type": "setMode", "mode": "bypassPermissions", "destination": "session"}
            ]
        });
        let rules = session_rules(&request);
        assert_eq!(rules.len(), 1, "only the rule is sent back: {rules:?}");
        assert_eq!(rules[0]["type"], "addRules");
        assert_eq!(rules[0]["rules"][0]["ruleContent"], "cargo test:*");
        assert_eq!(
            rules[0]["destination"], "session",
            "a rule Claude wanted in a settings file was sent there"
        );
        assert!(
            !rules.iter().any(|rule| rule["type"] == "setMode"),
            "a mode change rode along on an approval"
        );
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

    /// `AskUserQuestion` is a tool call in the protocol and a menu in reality:
    /// nothing happens to the machine when it runs, so it becomes a structured
    /// [`InteractionKind::Questions`] rather than an approval whose detail is a
    /// wall of JSON — the failure this parsing exists to prevent.
    #[test]
    fn ask_user_question_becomes_a_structured_question_not_a_json_approval() {
        let request = permission_request(&json!({
            "type": "control_request",
            "request_id": "ask-1",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "AskUserQuestion",
                "input": {"questions": [{
                    "header": "Scope",
                    "question": "Replace or add alongside?",
                    "multiSelect": false,
                    "options": [
                        {"label": "Replace the existing three", "description": "breaking change"},
                        {"label": "Add alongside", "description": "grows the enum"}
                    ]
                }]},
                "permission_suggestions": []
            }
        }))
        .expect("mapped");
        let InteractionKind::Questions { questions } = request.kind else {
            panic!("a structured question, not a raw approval")
        };
        assert_eq!(questions.len(), 1);
        let question = &questions[0];
        assert_eq!(question.header, "Scope");
        assert_eq!(question.prompt, "Replace or add alongside?");
        // The prompt doubles as the id, because it is the key Claude reads back.
        assert_eq!(question.id, "Replace or add alongside?");
        assert!(!question.multi_select);
        assert!(
            question.allow_other,
            "AskUserQuestion always allows free text"
        );
        assert_eq!(question.options.len(), 2);
        assert_eq!(question.options[0].label, "Replace the existing three");
    }

    /// A multi-select question keeps its flag, so the UI can render checkboxes
    /// and the answer can carry more than one label.
    #[test]
    fn ask_user_question_preserves_multi_select() {
        let request = permission_request(&json!({
            "type": "control_request",
            "request_id": "ask-2",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "AskUserQuestion",
                "input": {"questions": [{
                    "header": "Features",
                    "question": "Which to enable?",
                    "multiSelect": true,
                    "options": [{"label": "A", "description": ""}, {"label": "B", "description": ""}]
                }]}
            }
        }))
        .expect("mapped");
        let InteractionKind::Questions { questions } = request.kind else {
            panic!("questions")
        };
        assert!(questions[0].multi_select);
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
