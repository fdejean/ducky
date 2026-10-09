//! How much a turn may do without asking, and how each provider CLI spells it.
//!
//! This is the autonomy the turn is granted up front, cycled with Shift+Tab in
//! the composer. For a provider with an interactive transport
//! ([`crate::provider::interactive`]) it decides how often the provider comes
//! back to ask; for one without, it is the whole of the autonomy it will ever
//! have, because nothing can be put to the user once the turn is running.
//!
//! [`ApprovalMode::Plan`] is the one mode no flag fully expresses: a read-only
//! sandbox stops a provider from editing without ever telling it to plan
//! instead, so it would spend the turn discovering it cannot work. Plan mode
//! therefore also carries a [`preamble`](ApprovalMode::preamble) into the prompt
//! — the prompt asks for the plan, and the flag is what makes the answer safe to
//! trust rather than a promise.

use crate::provider::ProviderId;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalMode {
    /// The provider's own defaults, whatever they are. Ducky waives nothing.
    #[default]
    Ask,
    /// Read-only: investigate and propose, change nothing.
    Plan,
    /// File edits are applied unasked. Everything else still follows the
    /// provider's defaults.
    AcceptEdits,
    /// Every tool call is approved, commands included.
    AutoApprove,
}

impl ApprovalMode {
    /// The Shift+Tab cycle, in the order it is stepped through.
    const CYCLE: [Self; 4] = [Self::Ask, Self::Plan, Self::AcceptEdits, Self::AutoApprove];

    pub fn next(self) -> Self {
        let index = Self::CYCLE
            .iter()
            .position(|mode| *mode == self)
            .unwrap_or_default();
        Self::CYCLE[(index + 1) % Self::CYCLE.len()]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ask => "ask each time",
            Self::Plan => "plan mode",
            Self::AcceptEdits => "accept edits",
            Self::AutoApprove => "auto approve",
        }
    }

    /// What the composer shows. `Ask` is the default and shows nothing: a badge
    /// on the ordinary case would only be noise.
    pub fn badge(self) -> Option<&'static str> {
        match self {
            Self::Ask => None,
            Self::Plan => Some("⏸ plan mode"),
            Self::AcceptEdits => Some("⏵⏵ accept edits"),
            Self::AutoApprove => Some("⏵⏵ auto approve"),
        }
    }

    /// What the prompt has to say for a mode a flag cannot fully express.
    pub fn preamble(self) -> Option<&'static str> {
        match self {
            Self::Plan => Some(
                "Plan mode: research and propose, do not act. Do not create, modify, or delete \
                 any file, and do not run any command that changes state. Answer with the plan \
                 you would carry out.",
            ),
            Self::Ask | Self::AcceptEdits | Self::AutoApprove => None,
        }
    }
}

/// Vibe's own name for `mode`.
///
/// Vibe names its whole approval policy as an agent, and its builtins are very
/// nearly Ducky's own modes. The same four names reach Vibe two different ways —
/// as `--agent` on the command line, and as an ACP session mode id
/// ([`crate::provider::interactive::acp`]) — so they are written once here. The
/// two paths disagreeing would mean a turn running under an autonomy the
/// composer is not showing, which is the failure [`apply`] exists to prevent.
pub(crate) fn vibe_agent(mode: ApprovalMode) -> &'static str {
    match mode {
        ApprovalMode::Ask => "ask",
        ApprovalMode::Plan => "plan",
        ApprovalMode::AcceptEdits => "accept-edits",
        ApprovalMode::AutoApprove => "auto-approve",
    }
}

/// Rewrite a provider's command line to run the turn under `mode`.
///
/// Each CLI spells this its own way, and Codex spells it in a flag that is
/// already in its configured arguments — so its sandbox is replaced in place
/// rather than appended, which would leave the command line self-contradictory.
pub(super) fn apply(provider: ProviderId, mode: ApprovalMode, args: &mut Vec<String>) {
    use ApprovalMode::*;
    use ProviderId::*;
    match (provider, mode) {
        // Vibe names its whole approval policy as an agent, and its builtins are
        // very nearly Ducky's own modes. Unlike every other provider, `Ask` is
        // spelled out rather than left off: `--agent` unset falls back to Vibe's
        // `default_agent` config, which the user may have set to `auto-approve`.
        // Ducky's composer would then show "ask each time" — no badge — over a
        // turn approving everything, and a mode that lies about autonomy is
        // worse than no mode at all.
        (Mistral, mode) => args.extend(["--agent".to_owned(), vibe_agent(mode).to_owned()]),
        // Permission policy is supplied through opencode_config at the process
        // boundary; never use --auto, which would override individual asks.
        (OpenCode, mode) => {
            // A saved invocation must not silently override the current badge.
            args.retain(|arg| arg != "--auto");
            while let Some(index) = args.iter().position(|arg| arg == "--agent") {
                let end = (index + 2).min(args.len());
                args.drain(index..end);
            }
            args.extend([
                "--agent".to_owned(),
                if mode == Plan { "plan" } else { "build" }.to_owned(),
            ]);
        }
        (Cursor, mode) => {
            // Cursor's --mode ask is read-only Q&A, not tool approval. Its
            // default agent handles Ask; only explicit Auto gets --force.
            args.retain(|arg| {
                !matches!(
                    arg.as_str(),
                    "--force" | "-f" | "--yolo" | "--auto-review" | "--plan"
                ) && ![
                    "--force=",
                    "--yolo=",
                    "--auto-review=",
                    "--plan=",
                    "--mode=",
                ]
                .iter()
                .any(|flag| arg.starts_with(flag))
            });
            while let Some(index) = args.iter().position(|arg| arg == "--mode") {
                let end = (index + 2).min(args.len());
                args.drain(index..end);
            }
            match mode {
                Plan => args.extend(["--mode".into(), "plan".into()]),
                AutoApprove => args.push("--force".into()),
                Ask | AcceptEdits => {}
            }
        }
        (_, Ask) => {}
        (Claude, mode) => args.extend([
            "--permission-mode".to_owned(),
            match mode {
                Plan => "plan",
                AcceptEdits => "acceptEdits",
                AutoApprove => "bypassPermissions",
                Ask => unreachable!("handled above"),
            }
            .to_owned(),
        ]),
        (Codex, AutoApprove) => {
            // Codex refuses `--sandbox` alongside the bypass flag, so the
            // sandbox it was configured with has to go.
            remove_sandbox(args);
            args.push("--dangerously-bypass-approvals-and-sandbox".to_owned());
        }
        (Codex, mode) => set_sandbox(
            args,
            match mode {
                Plan => "read-only",
                AcceptEdits => "workspace-write",
                Ask | AutoApprove => unreachable!("handled above"),
            },
        ),
    }
}

/// Decide only real ACP permission requests. Cursor has no CLI flag granting
/// edits alone; ACP can accept an offered edit once while shell tools still ask.
pub(crate) fn cursor_permission_auto(mode: ApprovalMode, kind: Option<&str>) -> bool {
    match mode {
        ApprovalMode::AutoApprove => true,
        ApprovalMode::AcceptEdits => kind == Some("edit"),
        ApprovalMode::Ask | ApprovalMode::Plan => false,
    }
}

/// OpenCode 2 uses native permission rules, independent of the agent selected
/// through ACP. Keep unrelated invocation configuration and explicit denials;
/// replace permissive rules with the autonomy the composer actually granted.
/// Managed provider policies still evaluate after these authored rules.
pub(crate) fn opencode_config(
    mode: ApprovalMode,
    existing: Option<&str>,
) -> anyhow::Result<String> {
    use serde_json::{Value, json};
    let mut config: Value = match existing {
        Some(existing) => serde_json::from_str(existing)?,
        None => json!({}),
    };
    let object = config
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("OPENCODE_CONFIG_CONTENT must be a JSON object"))?;
    let default = match mode {
        ApprovalMode::Plan => "deny",
        ApprovalMode::Ask | ApprovalMode::AcceptEdits => "ask",
        ApprovalMode::AutoApprove => "allow",
    };
    let mut rules = vec![json!({"action":"*", "resource":"*", "effect":default})];
    if mode == ApprovalMode::Plan {
        for action in ["read", "glob", "grep", "list"] {
            rules.push(json!({"action":action,"resource":"*","effect":"allow"}));
        }
    } else if mode == ApprovalMode::AcceptEdits {
        rules.push(json!({"action":"edit","resource":"*","effect":"allow"}));
    }
    fn replace_rules(
        target: &mut serde_json::Map<String, Value>,
        rules: &[Value],
    ) -> anyhow::Result<()> {
        let mut policy = rules.to_vec();
        if let Some(previous) = target.get("permissions") {
            let previous = previous.as_array().ok_or_else(|| {
                anyhow::anyhow!("OpenCode permissions must be an array of native rules")
            })?;
            policy.extend(
                previous
                    .iter()
                    .filter(|rule| rule.get("effect").and_then(Value::as_str) == Some("deny"))
                    .cloned(),
            );
        }
        target.insert("permissions".into(), Value::Array(policy));
        Ok(())
    }
    let global_denials = object
        .get("permissions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|rule| rule.get("effect").and_then(Value::as_str) == Some("deny"))
        .cloned()
        .collect::<Vec<_>>();
    replace_rules(object, &rules)?;
    // Agent rules have later precedence than global rules. Carry global
    // denials into the agent override too, so a wildcard grant cannot erase one.
    rules.extend(global_denials);
    let agents = object
        .entry("agents")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("OpenCode agents must be an object"))?;
    for name in ["build", "plan"] {
        agents.entry(name).or_insert_with(|| json!({}));
    }
    for agent in agents.values_mut() {
        let agent = agent
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("OpenCode agent settings must be an object"))?;
        replace_rules(agent, &rules)?;
    }
    Ok(serde_json::to_string(&config)?)
}

/// Point an existing `--sandbox` at `value`, or add the pair if the configured
/// command line has none.
fn set_sandbox(args: &mut Vec<String>, value: &str) {
    match sandbox_flag(args) {
        Some(flag) => args[flag + 1] = value.to_owned(),
        None => args.extend(["--sandbox".to_owned(), value.to_owned()]),
    }
}

fn remove_sandbox(args: &mut Vec<String>) {
    if let Some(flag) = sandbox_flag(args) {
        args.drain(flag..flag + 2);
    }
}

/// The position of a `--sandbox` that is followed by its value. A trailing
/// `--sandbox` with nothing after it is a broken configuration, and is left
/// alone rather than being indexed past the end.
fn sandbox_flag(args: &[String]) -> Option<usize> {
    args.iter()
        .position(|arg| arg == "--sandbox")
        .filter(|flag| flag + 1 < args.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_policy_tracks_all_modes_preserving_config_and_explicit_denials() {
        use serde_json::{Value, json};
        for (mode, default) in [
            (ApprovalMode::Ask, "ask"),
            (ApprovalMode::Plan, "deny"),
            (ApprovalMode::AcceptEdits, "ask"),
            (ApprovalMode::AutoApprove, "allow"),
        ] {
            let existing = json!({"model":"custom/model", "permissions":[{"action":"bash","resource":"rm *","effect":"deny"}], "agents":{"build":{"description":"mine","permissions":[{"action":"edit","resource":"protected/*","effect":"deny"}]}}});
            let config: Value =
                serde_json::from_str(&opencode_config(mode, Some(&existing.to_string())).unwrap())
                    .unwrap();
            assert_eq!(config["model"], "custom/model");
            assert_eq!(config["permissions"][0]["effect"], default);
            assert_eq!(
                config["permissions"].as_array().unwrap().last().unwrap()["effect"],
                "deny"
            );
            assert_eq!(config["agents"]["build"]["description"], "mine");
            assert_eq!(
                config["agents"]["build"]["permissions"]
                    .as_array()
                    .unwrap()
                    .last()
                    .unwrap()["resource"],
                "protected/*"
            );
            let plan = config["agents"]["plan"]["permissions"].as_array().unwrap();
            assert_eq!(plan[0]["effect"], default);
            assert_eq!(
                plan.last().unwrap(),
                &json!({"action":"bash","resource":"rm *","effect":"deny"})
            );
            if mode == ApprovalMode::Plan {
                assert_eq!(plan.len(), 6);
                assert!(
                    !plan
                        .iter()
                        .any(|rule| rule["action"] == "bash" && rule["effect"] == "allow")
                );
            }
            if mode == ApprovalMode::AcceptEdits {
                assert_eq!(
                    plan[1],
                    json!({"action":"edit","resource":"*","effect":"allow"})
                );
            }
        }
        for invalid in [
            "invalid",
            "null",
            "[]",
            r#"{"agents":[]}"#,
            r#"{"permissions":"allow"}"#,
        ] {
            assert!(
                opencode_config(ApprovalMode::Ask, Some(invalid)).is_err(),
                "invalid existing config must not silently disappear: {invalid}"
            );
        }
    }

    #[test]
    fn opencode_saved_auto_flag_cannot_override_the_current_mode() {
        assert_eq!(
            applied(
                ProviderId::OpenCode,
                ApprovalMode::Plan,
                &["run", "--auto", "--agent", "build", "prompt"]
            ),
            ["run", "prompt", "--agent", "plan"]
        );
        assert_eq!(
            applied(
                ProviderId::OpenCode,
                ApprovalMode::Ask,
                &["run", "--auto", "prompt"]
            ),
            ["run", "prompt", "--agent", "build"]
        );
    }

    #[test]
    fn cursor_flags_and_permission_decisions_match_the_granted_mode() {
        let configured = [
            "--print",
            "--force",
            "--auto-review",
            "--mode",
            "ask",
            "prompt",
        ];
        assert_eq!(
            applied(ProviderId::Cursor, ApprovalMode::Ask, &configured),
            ["--print", "prompt"]
        );
        assert_eq!(
            applied(ProviderId::Cursor, ApprovalMode::Plan, &configured),
            ["--print", "prompt", "--mode", "plan"]
        );
        assert_eq!(
            applied(ProviderId::Cursor, ApprovalMode::AutoApprove, &configured),
            ["--print", "prompt", "--force"]
        );
        assert_eq!(
            applied(
                ProviderId::Cursor,
                ApprovalMode::Ask,
                &["--force=true", "--mode=plan", "prompt"]
            ),
            ["prompt"]
        );
        for kind in [None, Some("edit"), Some("execute"), Some("read")] {
            assert!(!cursor_permission_auto(ApprovalMode::Ask, kind));
            assert!(!cursor_permission_auto(ApprovalMode::Plan, kind));
            assert_eq!(
                cursor_permission_auto(ApprovalMode::AcceptEdits, kind),
                kind == Some("edit")
            );
            assert!(cursor_permission_auto(ApprovalMode::AutoApprove, kind));
        }
    }

    fn applied(provider: ProviderId, mode: ApprovalMode, args: &[&str]) -> Vec<String> {
        let mut args = args.iter().map(|arg| (*arg).to_owned()).collect();
        apply(provider, mode, &mut args);
        args
    }

    #[test]
    fn shift_tab_cycles_back_to_the_provider_defaults() {
        let mut mode = ApprovalMode::Ask;
        let mut seen = Vec::new();
        for _ in 0..ApprovalMode::CYCLE.len() {
            mode = mode.next();
            seen.push(mode);
        }
        assert_eq!(
            seen,
            [
                ApprovalMode::Plan,
                ApprovalMode::AcceptEdits,
                ApprovalMode::AutoApprove,
                ApprovalMode::Ask
            ]
        );
    }

    /// The default mode is the one Ducky shipped with: nothing is waived, and the
    /// provider's configured command line is left as it was.
    ///
    /// Vibe is not in this list — it is the one provider that must be *told* to
    /// ask; see [`vibe_is_told_which_agent_to_be_in_every_mode`].
    #[test]
    fn asking_first_changes_no_command_line() {
        for provider in [ProviderId::Claude, ProviderId::Codex] {
            assert_eq!(
                applied(
                    provider,
                    ApprovalMode::Ask,
                    &["exec", "--sandbox", "workspace-write"]
                ),
                ["exec", "--sandbox", "workspace-write"],
                "{provider} was given autonomy the user never granted"
            );
        }
    }

    /// Codex is the awkward one: its sandbox is already on the command line, so
    /// a mode has to overwrite it. Two `--sandbox` flags, or a sandbox next to
    /// the bypass flag, and Codex refuses to start.
    #[test]
    fn codex_keeps_exactly_one_sandbox_decision() {
        let configured = ["exec", "--json", "--sandbox", "workspace-write", "go"];
        assert_eq!(
            applied(ProviderId::Codex, ApprovalMode::Plan, &configured),
            ["exec", "--json", "--sandbox", "read-only", "go"]
        );
        assert_eq!(
            applied(ProviderId::Codex, ApprovalMode::AutoApprove, &configured),
            [
                "exec",
                "--json",
                "go",
                "--dangerously-bypass-approvals-and-sandbox"
            ]
        );
        assert_eq!(
            applied(ProviderId::Codex, ApprovalMode::Plan, &["exec", "go"]),
            ["exec", "go", "--sandbox", "read-only"],
            "a configuration without a sandbox still has to get one"
        );
    }

    /// Vibe names its approval policy as an agent, and its builtins line up with
    /// Ducky's modes almost exactly.
    ///
    /// Every mode is spelled out, `Ask` included. Leaving `--agent` off would
    /// hand the decision to Vibe's own `default_agent` config: a user who set
    /// that to `auto-approve` would get a turn approving everything while
    /// Ducky's composer showed no badge at all.
    #[test]
    fn vibe_is_told_which_agent_to_be_in_every_mode() {
        for (mode, agent) in [
            (ApprovalMode::Ask, "ask"),
            (ApprovalMode::Plan, "plan"),
            (ApprovalMode::AcceptEdits, "accept-edits"),
            (ApprovalMode::AutoApprove, "auto-approve"),
        ] {
            assert_eq!(
                applied(ProviderId::Mistral, mode, &["--prompt", "go"]),
                ["--prompt", "go", "--agent", agent],
                "{mode:?} must not be left to Vibe's own default_agent setting"
            );
        }
    }

    /// Plan mode is asked for in the prompt as well as enforced by the flag: the
    /// flag alone would leave a provider discovering it cannot write, rather than
    /// knowing it was asked to plan.
    #[test]
    fn plan_mode_says_so_in_the_prompt_too() {
        assert!(ApprovalMode::Plan.preamble().is_some());
        for mode in [
            ApprovalMode::Ask,
            ApprovalMode::AcceptEdits,
            ApprovalMode::AutoApprove,
        ] {
            assert!(mode.preamble().is_none(), "{mode:?} needs no preamble");
        }
    }
}
