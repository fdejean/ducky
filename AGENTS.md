# AGENTS.md

This file is the working guide for coding agents contributing to Ducky.

## Project intent

Ducky is a Rust terminal UI that provides one coding-agent interface over subscription-backed provider CLIs: Claude Code, Codex, Gemini CLI, and Mistral Vibe. It routes a task to a suitable provider, supports automatic or explicit model selection, and presents provider activity without exposing raw event streams by default.

Keep Ducky local-first. Prefer invoking an installed provider CLI over adding direct paid API integration. Do not claim access to quota information a provider does not expose.

## Essential commands

Run these before handing off a change:

```sh
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test
cargo build
```

Tests must not invoke external models, consume subscription quota, require provider authentication, or depend on network access. Use fixtures and synthetic JSON events for provider parsing tests.

For a manual UI smoke test:

```sh
cargo run
```

Check the 80-column layout as well as a wider terminal. Verify `/` completion, command entry, scrolling, status views, and clean exit. Avoid sending a real prompt unless the task specifically requires an end-to-end provider test.

## Architecture

- `src/main.rs`: command-line entry point and non-interactive subcommands.
- `src/tui4.rs`: full-screen Ratatui application, input editing, command completion, views, rendering, and interaction state.
- `src/orchestrator3.rs`: provider/model resolution, routing, primary execution, and adaptive reviewer execution.
- `src/provider3.rs`: provider process adapters, command construction, streamed events, cancellation, and doctor checks.
- `src/run_event.rs`: `RunEvent`, the one vocabulary every provider's output is translated into, and `AgentPath`, which names an agent by the calls that spawned it.
- `src/transcode/`: one state machine per provider translating its wire format into `RunEvent`. **The only place that parses a provider's JSON.** Each is tested against a real recorded stream in `tests/fixtures/streams/`; re-record those rather than hand-editing them.
- `src/agent_tree.rs`: the tree a run folds into — agents owning prose, tool calls, and other agents — and the per-agent token attribution the UI renders.
- `src/models.rs`: provider-independent selection modes, model tiers, catalog entries, aliases, and friendly model labels.
- `src/metadata.rs`: extraction of actual and additional model names from structured provider output.
- `src/native_session.rs`: bounded provider PTY prewarming, buffered screen replay, terminal resizing, raw input forwarding, and cleanup.
- `src/history.rs`: discovery and parsing of each provider's own on-disk chat store, behind one `ProviderHistory` trait.
- `src/resume.rs`: selection state for the restore picker: filtering, scope, and what a keypress means.
- `src/quota_fixed.rs`: conservative parsing of provider quota/rate-limit events.
- `src/usage2.rs`: locally observed request, token, and cost accounting.
- `src/router.rs`: task classification and route decisions.
- `src/routing_policy.rs`: the user-defined provider-selection policy, quota snapshots, and provider scoring.
- `src/policy.rs`: review and approval policy.
- `src/config.rs`: persisted configuration.
- `src/store.rs`: SQLite-backed local state.
- `src/worktree.rs`: isolated Git worktree workflow for scripted runs.

Some active modules use numbered filenames while the public module names remain stable through `#[path = ...]` declarations in `src/lib.rs`. Do not accidentally revive older draft implementations. If renaming these files, do it as a focused mechanical change and update `src/lib.rs` in the same commit.

## Product vocabulary

Use these capability tiers consistently:

- `Frontier`: maximum capability; higher latency and quota pressure are acceptable.
- `Balanced`: default quality/speed tradeoff.
- `Fast`: low latency and lower quota pressure.

`optimal` remains an input alias for `Balanced`; `efficient` remains an alias for `Fast`. User-facing text should prefer Frontier, Balanced, and Fast.

Selection modes are distinct:

- Auto: Ducky selects the provider and maps the chosen tier to its model.
- Provider lock: the user selects a provider and Ducky maps the tier.
- Model lock: the user selects an exact provider-native model identifier.

Never present a suggested catalog model as verified availability. Models vary by CLI version, subscription, region, and rollout. The actual model reported by a provider event takes precedence in the UI.

## Provider integration rules

Treat provider output as an evolving external protocol:

- Parse JSON defensively and ignore unknown event fields.
- Keep raw events available behind `/details`, not in the normal conversation.
- Preserve stderr and exit status sufficiently for useful error messages. A provider explains a refusal on stderr and produces no answer, so a failure message built only from the answer stream is empty exactly when the reason is needed. Failures use `AgentOutput::failure_text`, which includes stderr; `display_text` hides it and is for answers.
- Ensure cancellation terminates child processes and restores the terminal.
- Pass model selection at the provider boundary. Standard CLIs use their model argument; Vibe currently uses `VIBE_ACTIVE_MODEL`, which it resolves against the `alias` field of the `[[models]]` entries in its own `~/.vibe/config.toml` and rejects outright otherwise ("Active model not found in configuration"). A Mistral catalog id is one of those aliases, not a Mistral API model name.
- Never silently fall back from a user-locked exact model. Report the provider error clearly.

A provider's own safety guard is not Ducky's to waive:

- Anything Ducky can predict a provider will do to an unvouched-for directory belongs in `src/preflight.rs`, checked before a session is created or a request is spent. Codex refuses a directory git does not track (`TrustNeed::Refuses`), because its `workspace-write` edits could not be undone there. Vibe runs but drops the project's `AGENTS.md` (`TrustNeed::Degrades`). State the consequence each provider actually has; do not flatten them into one warning.
- Put it to the user as a question, not a failed request: what will happen, why, and what they are agreeing to. Never bypass another tool's guard on the user's behalf, and never quietly. The prompt that raised the question rides on it, so answering resends the turn instead of making the user retype it.
- An answer applies to the session. It reaches `~/.config/ducky/trust.toml` only when the user ticks "don't ask again": "yes, just this once" must never become "yes, forever". This is the split Vibe draws between `trusted_folders.toml` and `--trust`.
- Trust is Ducky's own and is only ever passed outward, per invocation — `--skip-git-repo-check` to Codex, `--trust` to Vibe. Never write to a provider's trust file. Read one only to avoid asking a question that provider has already had answered.
- Default the dialog's focus to "No" and the checkbox to off. A safety question must not be answerable by a reflex Enter.

Quota data must remain honest:

- A gauge percentage is numeric only when a native provider account/session surface supplies a valid percentage.
- Missing data is `unknown`, never `0%`.
- A reset time or `allowed` status is not evidence of remaining percentage.
- `/usage` is local observed activity and must not be labeled subscription quota.
- Only provider-reported account windows may steer routing. A session-context metric, such as Vibe's, is not subscription quota. A provider that reports nothing stays `unknown`; the routing policy decides how to rank it and must never invent a percentage.
- Do not combine incompatible windows into a global percentage. A global summary may report how many providers have known data.

Live status collectors are in `src/native_usage.rs`: Claude uses the OAuth service behind `/usage`, Codex uses app-server `account/rateLimits/read`, Gemini uses Code Assist `retrieveUserQuota`, and Vibe uses ACP/persisted session context usage. Keep credentials out of process arguments and logs. Treat Vibe context usage as a session-context metric, not an account subscription quota.

Provider CLI behavior and model IDs change. Before changing command flags or hard-coded models, verify against the installed CLI help and current official provider documentation.

## Restoring chats

Ducky restores a conversation by reading the provider's own store, never a second copy of the transcript. Keep it that way: it is what makes a chat created outside Ducky restorable, and what keeps a restored chat the same conversation for the provider's `--resume`.

- Treat a provider store as an evolving external format. Skip a record that does not parse rather than failing the chat, and skip a chat that does not parse rather than failing the listing. A missing store means no chats, not an error.
- Restore conversation only. Tool calls, tool results, sub-agent sidechains, injected context, and locally handled slash commands were never part of the chat.
- Do not attribute a model to a restored turn. The stores do not record which model wrote it.
- Scope a listing by the working directory each store recorded, not by the directory key in its path. Claude's project slug and Gemini's project hash are lookup hints, and a slug is ambiguous.
- Keep the scan off the UI thread and bounded. A long-lived store holds thousands of conversations.
- A resumed prompt is passed to the provider's own resume flag, and the provider supplies the context. Do not also replay Ducky's transcript wrapper into it.
- A restored chat pins its provider. A lock on a different provider is a conflict to report, not something to resolve by switching the conversation or the model.
- Never let a prompt silently start a new conversation under a restored transcript. A CLI that cannot resume non-interactively — Gemini 0.11.0 has no exact `--resume` — restores read-only and says so.

## TUI conventions

Ducky should feel like a coding agent, not a provider log viewer.

- Do not add a persistent chat header. Keep the transcript dominant and put provider/model/effort plus token and limit metadata below the composer.
- The composer is the only persistent bordered footer element. Metadata and the native-session selector beneath it are unboxed.
- Stream an answer into the transcript as it is produced. A turn must never appear all at once when the provider exits.
- Render routing inline at the end of the transcript, where the answer will appear. Once a provider is running it narrates itself, so do not also animate a phase on its behalf.
- Show elapsed time and tokens on each completed run, and on each agent within it.
- Render system state and errors in a visually distinct boxed status message.
- Keep primary-agent and reviewer/sub-agent activity separate from chat content.
- Reviewer output must be labeled and excluded from the primary conversation context unless a deliberate workflow feature says otherwise. A sub-agent's working notes are likewise not the assistant's answer: only an agent's own prose is.
- Every slash command belongs in the central command registry so help and completion stay synchronized.
- Slash completion opens after `/`; Up/Down changes selection and Tab accepts it.
- Preserve Unicode-safe cursor movement and editing.
- Account for wrapped visual height when implementing scrolling. Follow output only while the user is at the bottom; manual scrolling must not snap back.
- Test narrow layouts. Compact or clip optional metadata and session hints before allowing overlap or panic.

Status surfaces live in one interactive panel, not in separate full-screen pages:

- `/status`, `/usage`, `/agents`, and `/config` open the same panel on their tab. A new surface becomes a tab, or a sub-tab section of one, rather than another view. A tab does not need its own command: Providers is reachable from any of them with Tab, and giving it one (`/providers`) only put a plural one letter from `/provider`, which silently swallowed the argument.
- No command may be a prefix of another. A command that takes an argument and a command that ignores one must not be a Tab-completion away from each other; `no_command_is_a_prefix_of_another` enforces this.
- The panel is an overlay. The transcript keeps the rows above it, so the tail of the conversation stays readable while it is open.
- Tabs switch with Left/Right, Tab/Shift-Tab, or a digit; sections switch with `s` or Shift+Left/Right; content scrolls with the arrow, page, Home, and End keys; `r` refreshes; Esc closes.
- `draw` measures the rendered content and owns the scroll upper bound. Key handling clamps against that measurement instead of guessing a height.
- The panel reports hidden content as a count above and below rather than scrolling silently.

Every frame is measured against the current terminal, and a resize repaints on its own:

- Handle `Event::Resize` in the event loop. A resize must never wait for the next keypress to reach the screen, including while a provider request is in flight.
- Forward the new size to a prewarmed provider PTY so an attached session opens correctly laid out.
- Derive optional rows from the available height. Drop metadata and session hints, shorten key hints, and show a message when the terminal is too small for a surface. Never clip a border or panic.
- The composer wraps on exact character boundaries so the cursor stays on the character it belongs to; word wrapping would desynchronize them.
- Keep Ducky's alternate screen active in both directions. While a native provider starts, leave Ducky visible until its first render. On provider exit, reassert terminal modes and paint Ducky inside one synchronized update without restoring to the shell or clearing to a blank intermediate frame.
- Always restore the terminal on success, error, cancellation, and panic paths where practical.
- Keep provider waits outside the normal input handler's blocking path. The active run loop must continue redrawing phase/elapsed-time feedback and accept `Esc` cancellation.
- Capture provider-native session IDs from structured output (`session_id` for Claude/Gemini/Vibe and `thread_id` for Codex). Vibe programmatic output omits the ID, so associate its newly written `meta.json` by working directory and run start time.
- `/session` pauses Ratatui rendering and resumes the selected Ducky conversation in its provider's native interactive CLI without restoring the underlying shell first. Never substitute a fresh provider session when an exact ID is missing. Reinitialize and redraw Ducky atomically after every provider exit or launch failure.
- Prewarm at most one exact Claude session. Never send a prompt during prewarm, cancel it before a new Ducky task, and terminate/reap it on replacement, `/new`, or application exit. Preserve raw terminal bytes and resize the provider PTY when attached.
- Strip nested provider alternate-screen enter/leave sequences at the PTY boundary, including sequences split across reads. Keep the post-exit drain bounded; a lingering reader or descendant must never delay Ducky's repaint.
- From an empty composer, Down focuses the completed-session strip; Left/Right selects a captured chat, Up returns to the composer, and Enter resumes the selected chat.

Current interactive commands are documented in `README.md`. Update that list whenever adding, removing, or changing a command.

## Sub-agents and review

Two different things are called a sub-agent, and both are drawn by the same code:

- **Ducky's reviewer.** A second provider CLI Ducky runs against the same task. Optional, controlled by `/agents auto|off`; in automatic mode routing policy decides whether a task warrants review. Do not imply that every task launches multiple agents.
- **A provider's own sub-agents.** Agents a provider spawns for itself, such as Claude's `Agent` tool. Ducky does not request these and cannot control them; it only reports them.

Both are an [`AgentRun`](src/agent_tree.rs) with a root agent, so the transcript, the `/agents` roster, and per-agent token attribution treat them alike. A run is a *tree*: an agent owns prose, tool calls, and other agents, in the order they happened.

Nesting is detected from the shape of the stream, never from a tool's name. A tool call becomes an agent when the provider says so (Claude's `subagent_type`) **or** when events start arriving that claim it as their parent. The spawning tool was called `Task` and is now called `Agent`; keying on the name would break on the next rename.

When extending agent workflows, make these states explicit in the UI:

- which provider/model is the primary agent;
- whether a reviewer was requested, skipped by policy, running, completed, or failed;
- which provider/model performed the review;
- which agent spent which tokens;
- whether review findings changed the final result.

Avoid recursively launching provider sub-agents without a bounded policy, clear cancellation behavior, and visible user control.

## Change guidelines

- Preserve unrelated workspace changes.
- Prefer small typed structures over passing unstructured JSON beyond parser boundaries.
- Add parsing fixtures for every new provider event shape, including malformed and partial variants.
- Add unit tests for tier aliases, catalog fallback, direct model selection, quota bounds, and command parsing when those areas change.
- Avoid panics on provider-controlled strings, terminal dimensions, missing binaries, malformed JSON, or absent optional fields.
- Keep user-facing errors actionable: name the provider, failed operation, and relevant recovery command such as `ducky providers doctor`.
- Do not add telemetry or transmit local prompts, repository data, usage history, or credentials outside the selected provider CLI.

## Documentation handoff

For behavior changes, update `README.md` and this file when architectural guidance changes. In the final report, state which checks ran and call out any provider behavior that could not be verified without consuming quota or requiring external authentication.
