# AGENTS.md

This file is the working guide for coding agents contributing to Ducky.

## Project intent

Ducky is a Rust terminal UI that provides one coding-agent interface over subscription-backed provider CLIs: Claude Code, Codex, Mistral Vibe, OpenCode, and Cursor. It routes a task to a suitable provider, supports automatic or explicit model selection, and presents provider activity without exposing raw event streams by default.

Keep Ducky local-first. Prefer invoking an installed provider CLI over adding direct paid API integration. Do not claim access to quota information a provider does not expose.

## Essential commands

Run these before handing off a change:

```sh
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test
cargo build
```

The rules that checklist used to stand in for now live in `[lints]` in `Cargo.toml`,
so a build enforces them rather than a reviewer remembering to. The set is narrow on
purpose: every lint in it was measured at zero hits before being added, because a
table that starts out noisy is a table that teaches people to write `#[allow]`. This
crate has no `#[allow]` anywhere, which is worth more than any lint in the list —
**prefer dropping a lint to allowing it.** Two are recorded there as tried and
rejected, with the reason, so they are not proposed again.

Tests must not invoke external models, consume subscription quota, require provider authentication, or depend on network access. Use fixtures and synthetic JSON events for provider parsing tests.

They must also not touch the machine running them. Every file Ducky owns has a seam,
and a test that skips one is reading or writing the developer's own: `Store::open_at`
(the ledger), `Orchestrator::with_store` (which starts with an **in-memory**
`TrustStore` and with the providers' homes set to **nowhere** — only
`Orchestrator::new` loads `trust.toml` and `ProviderHomes::from_environment`),
`TrustStore::at`, `HistoryIndex::new` and `ClaudeHistory::new` (the provider chat
stores), and `usage::open_at`. `usage::sample`, `native::claude_windows` and
`native::mistral_metadata` are pure and need no seam at all — prefer those.

The files Ducky reads of a *provider's* have the same seam. `provider::ProviderHomes`
is where the CLIs keep their state — Vibe's `trusted_folders.toml`, and the `meta.json`
it writes per session — and every read of one goes through it: `preflight::trust_need`
takes it, `CommandAdapter::with_homes` hands it to the adapter, and the adapter passes
it to its transport on `RunRequest::provider_home`. `ProviderHomes::none()` reads
nothing, and is what `with_store` and the fixtures start with; `with_vibe` points a
test at a temporary home. Before this, `preflight` found `~/.vibe` on its own, so
whether an e2e test saw Vibe's trust question depended on what the developer had
trusted in Vibe.

A seam that exists is not a seam that is *used*. `usage::open_at` was on that list
while every caller in the interface went through `usage::open`, which finds the ledger
in the user's data directory — so opening `/stats` in a test folded the developer's own
history into the panel, and the test passed either way. The figures on screen came from
whoever ran it. Reading is as much of a violation as writing, and it is the quieter one:
a test that writes somewhere it should not eventually corrupts something and gets found,
while a test that reads just quietly asserts against the wrong machine. `usage` now has
`summaries_at`, `activity::rows_at`, `record_at`, `capture_at` and `format_at` beside the real-path versions, and
`Orchestrator::with_usage_database` is what the interface reads through. **When adding a
seam, grep for the unseamed call and change it too**, or the seam is decoration.

`Orchestrator::with_adapters` supplies the providers. It is the seam that makes the
turn itself testable — routing, failover, and the reviewer — without an executable on
disk, and `orchestrator.rs`'s `FakeProvider` is the stand-in to copy. Note the split
in what proves what: the shell scripts in `tests/failover_integration.rs` are there
because *that* file is proving Ducky drives a real child process; a unit test about
which provider Ducky picks gains nothing from a subprocess but a way to fail.

### The interface has a seam too, and the keyboard is behind it

`ui/screen.rs` puts the terminal behind a `Screen` trait — `render`, `suspend`,
`resume`, `drain_events` — so `App::key` can be driven without one. `ui/harness.rs` is what
a test drives it with: a `Fixture` owning a temporary store and directory, and a
`Harness` that presses real `KeyEvent`s into the same `App::key` the event loop calls
and paints into an in-memory buffer. Both are behind the `harness` feature, which the
self dev-dependency in `Cargo.toml` turns on for the test build, so `cargo test` gets
them and the shipped binary does not.

The `tests/e2e_*.rs` files use it. They exist because of a specific failure: **every
piece of the interface was unit-tested and the arbitration between them was not.**
`App::key` resolves Up into five different things in order, and `src/ui/mod.rs` — the
file that does it — had no tests at all, because `key` took a `DefaultTerminal`. That
is how Up shipped meaning both "walk the prompt history" and "scroll the transcript",
with the history winning every time, so the transcript could not be scrolled at all.

So: **assert on the frame, not on the field.** `app.scroll` was correct throughout that
bug; the key never reached it. `Harness::text` is the honest question. Reserve
`Harness::composer` for saying what was typed.

| File | Proves |
|---|---|
| `tests/e2e_keys.rs` | The overloaded keys resolve to one thing each |
| `tests/e2e_modals.rs` | Exactly one surface owns the keyboard at a time |
| `tests/e2e_composer.rs` | The editing keys, and `@` mentions |
| `tests/e2e_commands.rs` | A slash command typed and sent reaches its command |
| `tests/e2e_panels.rs` | The panels show the figures the store really holds |
| `tests/e2e_exit.rs` | Ducky can be left, and not by accident |
| `tests/e2e_turn.rs` | A prompt typed and sent comes back answered and recorded |
| `tests/e2e_running.rs` | The keys that only exist while a provider is working |

`Fixture::with_quota` seeds provider metadata before the interface is built;
`Fixture::with_directory_trust` grants only in-memory fixture trust. Use those seams
rather than probing a provider account or trust file to arrange a UI test.

`Fixture::with_repository` makes the fixture directory a real repository, which the
marker `Fixture::new` leaves is not; `Harness::start_session_with_worktree` then starts
the session the way the binary does — the workspace question first, the worktree after —
and `Harness::leave` ends it the way the event loop does, letting go of a worktree
nothing was said in. `tests/e2e_workspaces.rs` is what those prove: no worktree before
consent, none left behind after an unused session.

Fixtures replace the CLI adapters, disable native account/session probes with
`Orchestrator::without_native_usage`, and use their own usage ledger for both reads
and completed-turn writes. A panel refresh must never probe real credentials or
provider sessions from a test.

`Fixture::store`, `Fixture::seed_usage` and `Fixture::working_directory` are how a test
gives the interface something to show. All three have to be used **before**
`Fixture::harness`: the panels read their figures once, when the interface is built.

**Ducky reads the keyboard from two places, and they have to agree.** `App::key` reads it
when nothing is happening; a running turn reads it itself, on a 100ms tick, because
`App::key` does not return until the turn it started has finished. That second reader is
why `Ctrl+C` once disarmed an exit when idle and armed one mid-turn. A test reaches it
with `Harness::queue_key` — pressed keys go to the idle reader, queued ones to the turn —
and needs `Fixture::answering_slowly`, because a turn that answers instantly never reaches
a tick. Use `queue_key_after(1, ..)` for anything about the turn itself: the ticker's first
tick fires before the provider has been asked anything.

Mid-turn inspection commands run immediately; commands that replace the conversation,
start another turn, or hand off the terminal remain queued. Panels keep keyboard
ownership in both readers. Approval-mode changes stop and restart the active request
with a fresh conversation snapshot, carrying its interrupted native session forward;
a UI badge or auto-answer alone cannot change a running provider's sandbox or Plan preamble.
`Harness::frames` exposes intermediate frames when an assertion must prove something
was visible before the provider finished. `/details thinking` also unfolds completed
sub-agents, whose stored collapse state otherwise hides their contents.

A new test here is worth writing when a key means two things, or when a surface claims
the keyboard. A test that presses one key and asserts one field belongs in `src/ui/`
beside the code, where the other 557 are.

For a manual UI smoke test:

```sh
cargo run
```

Check the 80-column layout as well as a wider terminal. Verify `/` completion, command entry, scrolling, status views, and clean exit. Avoid sending a real prompt unless the task specifically requires an end-to-end provider test.

## Architecture

`docs/features.md` is the inventory: every command, key, flag and setting, in one place.
Its command and key tables are checked against `COMMANDS` and `KEYS` by tests in
`ui/command.rs`, in both directions — **add a command and the build fails until you write
the row.** That is deliberate. This repository's planning document was wrong about Ducky
six times because nothing checked it.

`docs/user-stories.md` is what Ducky does, from the user's side, with a code pointer on
every story. Read it first if you are new here: it is the fastest way to find the module
that owns a behaviour, and it states what Ducky deliberately does *not* do.

The crate is layered, and the layers only point downwards. Every module carries a
`//!` header saying what it is for; read that before changing it.

**The provider boundary**

- `src/provider/`: a coding-agent CLI, as a subprocess. `mod.rs` is the only thing that spawns one: it renders the command line, streams the child's stdout through a transcoder, and returns the raw event log. `catalog.rs` (which models it offers), `approval.rs` (how much it may do without asking, and how each CLI spells that), `metadata.rs` (what it says it used), `display.rs` (raw output for `/details`), `handoff.rs` (giving the terminal to its interactive CLI).

  The `ApprovalMode` on a `RunRequest` is the autonomy the turn is granted. Shift+Tab in the composer cycles it, and nothing else may put a permission flag on a command line — the same rule `trust_flag` follows.

- `src/provider/interactive/`: the transports over which a provider can *ask something back*. `mod.rs` holds the `InteractiveTransport` trait and `transport_for`, which is the **only** table of which providers can be asked — nothing else may name a provider to decide this. `codex.rs` (app-server JSON-RPC), `claude.rs` (stream-json control protocol) and `acp.rs` (the Agent Client Protocol, a standard rather than one vendor's, which is why it is named for the protocol) are the three transports; ACP serves Vibe, OpenCode, and Cursor, and each maps its protocol to `agent::interaction` and back.

  Who can be asked, and why:

  | Provider | Transport | Notes |
  |---|---|---|
  | Codex | `app-server` JSON-RPC over stdio | `codex exec --json` is one-shot and cannot |
  | Claude | `--input-format stream-json` + `--permission-prompt-tool stdio` | `--verbose` is mandatory alongside `--print`; `claude --print` alone cannot |
  | Vibe | ACP (JSON-RPC) via the **`vibe-acp`** binary | a *separate* executable shipped beside `vibe`, not `vibe acp` — which is swallowed as a prompt |
  | OpenCode | ACP via `opencode acp` | v2 protocol and modes must be verified against the installed CLI and tagged source; model IDs are provider-qualified, such as `openai/gpt-6.1-sol` |
  | Cursor | ACP via `cursor-agent acp` | Existing CLI login; native Ask is read-only Q&A, while Ducky Ask maps to Agent mode |

  A cautionary tale, because it was written into this file as fact: `vibe acp` opening the
  TUI was taken as proof Vibe had no ACP mode, and "do not plan a transport for it" became
  a rule here. The entry point was simply a different binary, already installed. **One
  negative probe is not a capability audit** — check the provider's own docs before
  recording something as impossible, and prefer "not wired yet" to "impossible" unless you
  have looked.

  Rules for anything added here:

  - **A question nobody can answer is declined, never guessed.** No interaction channel or a cancelled turn means `decline`. An answer whose id does not match the question is never applied to it — it is set aside and the question stays open, because declining it would leave its dialog standing on the user's screen, and the answer they then gave it would arrive as the stray for the next question. Fabricating an approval is the one bug that lets an agent do what the user never agreed to.

    `interactive::ask` is that rule, and it is the only copy. Each transport used to carry its own, which is three chances at the one bug — and all three rested on the `#[ignore]`d live tests below, which is to say on nothing that runs. Ask it, and refuse on any `Err`. *How* to refuse stays yours, because it is protocol: Claude carries a reason (`Unanswered::why`), ACP picks its reject option, Codex sends what `declined` builds. *When* to refuse is not yours to decide.
  - **Send `RunRequest::full_prompt`, never `RunRequest::prompt`.** Plan mode is a thing to be told as well as enforced, and `full_prompt` is where the preamble meets the prompt. All four ways of starting a turn used to assemble that themselves, and only the command-line one was tested — the three transports here could each have dropped it silently, because a Plan-mode turn that lost its preamble still refuses to write. It does not fail; it just stops explaining itself and starts arguing with a sandbox nobody told it about. One copy, one test.
  - **Verify the mapping against the live CLI, not against a fixture.** Fixtures prove the shape and nothing else. An interactive transport that passes every fixture and asks nothing is the expected failure here, and it is silent. Ground the protocol from the source — `codex app-server generate-json-schema --out <dir>` dumps Codex's whole contract, and the installed `@anthropic-ai/claude-agent-sdk` is the reference for Claude's — then prove it with the ignored live tests:
    ```sh
    cargo test --test codex_live  -- --ignored --nocapture
    cargo test --test claude_live -- --ignored --nocapture
    cargo test --test vibe_live   -- --ignored --nocapture
    cargo test --lib -- --ignored --nocapture   # the real dialog against all three
    ```
  - **A live test that stops at `RunEvent`s does not test the transcript.** Every question can be carried correctly and the screen still be wrong. Fold the events into an `AgentRun` — the same tree the TUI renders — and assert on what the user would see: each tool drawn once, no tool named after a message type, nothing left spinning. That assertion is what found Vibe re-announcing one `tool_call` id twice to refine its title, which no `RunEvent`-level count would have shown.
  - **A live test must use a command that mutates.** Claude auto-allows read-only Bash (`cat`, `ls`), so a test built on one passes while proving nothing — "it didn't ask" is not evidence the transport is broken. The Claude tests assert on a file that must or must not still exist, which is the only thing a response that never arrived cannot fake.
  - **Do not add a second parser — but do check which transcoder you need.** Notifications go to `transcode/`, never re-read here. Which one is a real question: Claude's stream-json is the same shape `--print` emits, so it reuses `transcode::for_provider`, while Codex's app-server and ACP each have their own (`transcode::codex_app_server`, `transcode::acp`).

    A second cautionary tale, because this too was written into this file as fact — "both transports carry the same payloads their one-shot modes emit". Codex's do not. `codex exec --json` says `agent_message` and `command_execution`; the app-server says `agentMessage` and `commandExecution`, adds items for the user's own message, and streams prose as deltas. The two were close enough to look identical and were wired together. **Nothing failed.** Every unrecognised item fell through the transcoder's "must be a tool call" arm, so the turn ran, the questions worked, the answer arrived — and the transcript showed a `✓ userMessage` tool, a `reasoning` tool spinning forever, and every command drawn twice. A test asserted the wiring and passed, because it fed the app-server transcoder an `exec --json` payload the app-server never sends. **Two formats being nearly the same is a reason to keep them apart, not to merge them**, and a fallback arm that renders the unknown will hide the mistake from everything except a screenshot.
  - **Narrate the end of the turn.** A transport owns its whole turn, so nothing above it knows when the turn is over — call `interactive::finish`, which sends `RunEvent::Finished`. All three transports forgot at once, and nothing failed there either: the runs simply kept their spinner and their "thinking" label forever, and never printed what they cost. `ChatProgress::RunFinished` settles a run the orchestrator knows has ended, but it is a backstop — only the run's own `Finished` knows whether it *succeeded*.
  - Interactive child lifetime is shared by `interactive/process.rs`: each Unix provider owns a process group, cancellation stops its tool descendants, completed requests reap the child before another request can resume its writer, and stderr is drained with a bounded retained tail. An EOF before a protocol completion is a failure, never a successful empty answer. Keep stderr readers owned by the request too.
  - Vibe 2.26 renamed its Ask agent to `ask` and hides Plan from the unified picker while still supporting explicit native Plan. ACP pins `VIBE_DEFAULT_AGENT=plan` for native Plan, then verifies and selects the advertised mode. Other modes are selected from the advertised list, including the older `default` Ask alias. A restored session can pin its old model above the startup environment, so modern ACP selects the requested advertised alias through `session/set_config_option` before prompting. Do not substitute a more permissive mode when one is missing.
  - Cursor's `cursor/ask_question` and `cursor/create_plan` extensions are blocking requests, not notifications. Map them to typed questions and plan review. Decline malformed or unanswered requests with the extension's valid rejected/cancelled outcome: returning a JSON-RPC method error to `create_plan` can trigger the CLI's local success fallback. `cursor/update_todos`, `cursor/task` and `cursor/generate_image` are notifications. Never select its persistent `allow-always` permission option. Do not call ACP `authenticate` blindly: it opens a browser when logged out; report the CLI's authentication error and let the user run `cursor-agent login`.
  - OpenCode 2.0.26 has provider-qualified model IDs and native `--standalone --session ID` resume. Reuse its existing authentication; never copy credentials or assume its OpenAI quota is independent from Codex. No account quota percentage is exposed to Ducky, so keep it unknown. Ground its ACP mode, model and permission mappings in the tagged v2 source rather than v1 docs.
  - The providers' asking policies are not degrees of one thing. Cursor Ducky Ask selects editable ACP `agent`, while its native `ask` is read-only Q&A; existing native permission rules can auto-allow actions before Ducky sees a request. Codex: `untrusted` asks before running an untrusted command (this is "ask each time"), while `on-request` only asks when the model wants out of the sandbox — a sandboxed turn under it asks nothing. Claude: `--permission-prompt-tool stdio` is what routes decisions to Ducky at all; without it Claude decides for itself.
  - `ExitPlanMode` is the one tool call that is really a question, and it is why `InteractionKind::PlanReview` exists. Rejecting a plan sends the user's feedback back as the denial message, so Claude re-plans instead of stopping.
- `src/transcode/`: one state machine per **wire format**, translating it into `RunEvent`. **This is the layer that is supposed to be the only place parsing a provider's JSON** — see the debt note below. Each is tested against a real recorded stream in `tests/fixtures/streams/`; re-record those rather than hand-editing them.

  Per format, not per provider: `for_provider` covers each CLI's own stdout, while `acp()` and `codex_app_server()` are keyed by protocol because a provider can speak more than one. Codex speaks two, Vibe speaks its own and ACP, and ACP is a standard any agent may speak. Which transcoder a turn needs therefore depends on *how it was run*, and that is the transport's business rather than the provider's.
- `src/config.rs`: the persisted config, including each provider's non-interactive command line.

**The domain**

- `src/agent/`: what a run *is*, independent of who ran it. `event.rs` holds `RunEvent`, the one vocabulary every provider's output is translated into, and `AgentPath`, which names an agent by the calls that spawned it. `tree.rs` folds those events into the tree the UI renders: agents owning prose, tool calls, and other agents, with per-agent token attribution. The tree is serializable and wall-clocked, because `session` stores it and reads it back.
- `src/session/`: **a Ducky conversation, which is not a provider conversation.** A provider's session holds only the turns that provider served; a Ducky conversation outlives that, because it moves between providers. `Conversation::continue_with` is the single rule for how any given provider is spoken to: the one that answered last is *resumed* (it already holds the context), and anyone else is *handed the conversation as text*. That is what makes a quota failover lossless, and it is why prompt assembly lives here and not in the UI — only something that can rebuild the prompt for a different provider can change its mind about who serves a turn.
- `src/routing/`: `mod.rs` classifies the task and decides the route; `policy.rs` holds the user-defined provider policy, quota snapshots, and scoring.
- `src/trust/`: whether agents may work in this directory. `mod.rs` remembers the answer, `preflight.rs` works out whether the question needs asking and for which provider.
- `src/usage/`: `mod.rs` is what Ducky observed, `quota.rs` is what a provider reported about its own limits, `native.rs` asks the provider's account API. Three different things; keep them apart.

  **Every collector here splits the decision from the I/O**, and each half is named: `activity::fold` folds rows `activity::read` fetched; `mod::sample` reads a run that `mod::capture` then records; `native::claude_windows` and `native::mistral_metadata` are the whole of what `claude` and `mistral` decide once the token, the network, and the session directory are out of the way. Keep new ones to that shape. It is not tidiness — the honesty rules below are *only* enforceable on the pure half. `capture` writes to the ledger in the user's data directory, so a test of the numbers going through it would spend its time inserting rows into whoever's machine ran it, and that is why these functions had no tests for so long while carrying the rule that a missing percentage is `unknown` rather than `0%`.
- `src/history/`: each provider's own on-disk chat store behind one `ProviderHistory` trait, one reader per provider. This is the *other* kind of restore: prose only, and only that provider's half of the conversation.
- `src/orchestrator.rs`: drives one turn end to end and narrates it as it goes — including re-routing it. A lead that reports itself out of quota (`provider::limits`) has not failed the turn: it goes into cooldown, and the turn is re-run by whoever routing picks instead. The cooldown is the whole mechanism — it stamps `ProviderStatus::cooldown_until`, and every routing rule already refuses an unavailable provider, so nothing in `routing/` needed to learn about quota exhaustion. A provider the user *locked* is never routed around; that is reported instead.
  The successor also receives the interrupted attempt's normalized primary prose in an ephemeral snapshot, with an instruction to inspect work already done. Do not rebuild that context by parsing the raw event log again. The normalized narration is drained before announcing completion so final stream events cannot race the orchestrator backstop.
- `src/store.rs`: Ducky's own records — the ledger of turns it ran (`SessionRecord`), and the conversations it is having, stored whole as JSON documents.
- `src/confirm.rs`, `src/worktree.rs`: the non-interactive `ducky run` path. `confirm.rs` asks the user the y/N questions that path needs, and is the **only** module in the crate that reads stdin.

**The interface**

- `src/ui/`: the terminal. `mod.rs` owns `App` and the event loop; each sibling owns one job and holds its own slice of `impl App`: `chat.rs` (a turn: send, stream, settle), `command.rs` (slash commands), `composer.rs` (the prompt line and footer), `transcript.rs` (the conversation, including nested sub-agents), `panel.rs` + `pages.rs` (the overlay and its five tabs), `gauge.rs` (quota bars), `session.rs` (native session strip), `picker.rs` + `restore.rs` (restoring a chat), `trust.rs` (the trust dialog), `format.rs` (shared formatting). Nothing below `ui` knows the UI exists.

  `App::conversation` is the session state, and it is the *only* copy of it: the selection, the approval mode, the sub-agent switch and the provider sessions all live on the `Conversation`, so that resuming one restores what it was being had under. `App::entries` is the screen — the same turns plus the status cards and the run currently streaming — and is derived from the conversation, never the other way round. Anything that starts to look like a second copy of conversation state (a `resume_target`, a session list kept alongside) belongs on the `Conversation` instead; that duplication is what the session module was introduced to end.

Items moved out of `ui/mod.rs` are `pub(super)`, which is visible inside `ui` and
nowhere else. Keep it that way: if something in `ui` needs to be `pub`, that is a
sign it belongs in the domain, not the interface.

**Known debt.** `transcode/` is *not yet* the only JSON parser: `provider/metadata.rs`,
`usage/quota.rs`, `usage/mod.rs` and `provider/display.rs` still sniff provider JSON
independently, and `ui/chat.rs::finish_chat` re-derives the session id, model, and
usage from the raw log even though the stream already delivered them as `RunEvent`s.
`retitle_run` exists only to reconcile the two. Collapse these into the stream rather
than adding a sixth parser.

Where a recorded log *is* replayed through a transcoder (`transcode::normalized_output`,
which `usage::sample` uses for the ledger), the transcoder is chosen by protocol **and**
provider: JSON-RPC from Codex is its app-server, and JSON-RPC from anyone else is ACP.
It used to be "JSON-RPC means ACP", and every interactive Codex turn went into the
ledger as costing nothing while the footer beside it showed the real count — the same
two-formats-nearly-alike mistake described under the interactive transports, made again
one layer up.

Provider status is probed once a minute, not once a turn. `Orchestrator::statuses`
answers from the last probe for `STATUS_CACHE_TTL`; the panel's `r` always asks and
what it learns is what the next turn routes by. Cooldowns are laid over the cached
answer, never stored in it, and a probe in which any provider errored or timed out is
not cached at all.

*Approval* now means exactly one thing: `provider::approval::ApprovalMode`, how much a
turn may do without asking. The y/N questions `ducky run` puts to the user on the
terminal are `crate::confirm`, which is the asking. Keep those two apart.

`CommandAdapter` still branches on the provider it is running: `--model` is withheld
from Mistral, and `resume_args` matches on the id. Each such branch is provider
knowledge living outside `config.toml`, and is why adding a provider still touches more
than one file. Two of them are not caught by the compiler when a provider is added:
`--model` (`provider/mod.rs`) and the `VIBE_ACTIVE_MODEL` env var that is its other
half test `self.id != ProviderId::Mistral` rather than matching exhaustively, so a
fourth provider silently takes the non-Mistral path. `trust_flag` and `resume_args`
`match` and would fail the build, which is the shape to prefer.

`strengths` is matched against `TaskKind::strength` by string equality, so a word
outside that vocabulary can never match. `Config::validate` now refuses one on load
rather than letting it sit inert: a strength match outweighs every other routing
signal, so a typo silently routed the *opposite* of what the user asked for. Ducky
shipped that exact bug itself (`"fast"`, a tier word in a task-kind list). Validation
runs on `Config::load` only — a `Config` built in code is not checked, which is what
lets the tests construct deliberately invalid ones.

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
- Pass model selection at the provider boundary. Standard CLIs use their model argument; Vibe uses `VIBE_ACTIVE_MODEL`, which it resolves against configured model aliases. Older versions reject a missing alias, while Vibe 2.26 can silently fall back; modern ACP therefore checks advertised aliases and selects the model explicitly before sending a prompt. A Mistral catalog id is a configured alias, not a Mistral API model name.
- Never silently fall back from a user-locked exact model. Report the provider error clearly.

A provider's own safety guard is not Ducky's to waive:

- Git preflight validates the nearest `.git` marker and its metadata, including
  worktree `commondir`; an empty marker is not version control, and a broken nested
  repository must not inherit a parent repository’s protection.
- Anything Ducky can predict a provider will do to an unvouched-for directory belongs in `src/trust/preflight.rs`, checked before a session is created or a request is spent. Codex refuses a directory git does not track (`TrustNeed::Refuses`), because its `workspace-write` edits could not be undone there. Vibe runs but drops the project's `AGENTS.md` (`TrustNeed::Degrades`). State the consequence each provider actually has; do not flatten them into one warning.
- Put it to the user as a question, not a failed request: what will happen, why, and what they are agreeing to. Never bypass another tool's guard on the user's behalf, and never quietly. The prompt that raised the question rides on it, so answering resends the turn instead of making the user retype it.
- An answer applies to the session. It reaches `~/.config/ducky/trust.toml` only when the user ticks "don't ask again": "yes, just this once" must never become "yes, forever". This is the split Vibe draws between `trusted_folders.toml` and `--trust`. The same line runs through a provider's own "remember this": Claude's "approve for the session" sends back only the rules Claude itself suggested, each re-scoped to `destination: "session"` (`claude::session_rules`), and ACP's picks `allow_always` and never `allow_always_permanent`.
- The answer is given for the directory the user opened, and it covers the session worktrees Ducky makes from it (`Conversation::trust_root`). The worktree is made *after* the answer, never before: it is a branch and a checkout written into the repository's `.git`, and whether Ducky may work in that repository is the question. A session closed with nothing said in it takes its worktree and branch with it (`worktree::discard_session`), which refuses anything that is not a linked Ducky worktree on a `ducky/` branch — it is the one operation in the crate that deletes a checkout, and the path it is given comes from a saved record.
- Trust is Ducky's own and is only ever passed outward, per invocation — `--skip-git-repo-check` to Codex, `--trust` to Vibe. Never write to a provider's trust file. Read one only to avoid asking a question that provider has already had answered. In `ducky run` that outward pass is `--trust`, and nothing else: `--yes` answers Ducky's own launch and integration questions and does not vouch for a directory, and neither does `require_launch_approval = false`. Both used to, which handed Cursor a persistent `--trust` to anyone who found the launch prompt tedious.
- Cursor `--trust` is provider-persistent, unlike Vibe’s per-invocation flag. Pass it only after explicit Ducky workspace consent with the provider-persistence disclosure; the CLI writes its own marker, never Ducky. Ducky’s unchecked remember box controls only Ducky’s trust store.
- Default the dialog's focus to "No" and the checkbox to off. A safety question must not be answerable by a reflex Enter.

Quota data must remain honest:

- A gauge percentage is numeric only when a native provider account/session surface supplies a valid percentage.
- Missing data is `unknown`, never `0%`.
- A reset time or `allowed` status is not evidence of remaining percentage.
- `/usage` is local observed activity and must not be labeled subscription quota.
- Only provider-reported account windows may steer routing. A session-context metric, such as Vibe's, is not subscription quota. A provider that reports nothing stays `unknown`; the routing policy decides how to rank it and must never invent a percentage.
- Do not combine incompatible windows into a global percentage. A global summary may report how many providers have known data.

Cursor and OpenCode have no account quota collectors; report unknown and keep their observed usage separate. OpenCode may share the same OpenAI account as Codex.

Live status collectors are in `src/usage/native.rs`: Claude uses the OAuth service behind `/usage`, Codex uses app-server `account/rateLimits/read`, and Vibe uses ACP/persisted session context usage. Keep credentials out of process arguments and logs. Treat Vibe context usage as a session-context metric, not an account subscription quota.

Provider CLI behavior and model IDs change. Before changing command flags or hard-coded models, verify against the installed CLI help and current official provider documentation.

## Image attachments

Image pastes are structured `provider::ImageAttachment` inputs, never instructions
asking the model to open a filename. `Turn.images` persists their managed local
paths; `Conversation::continue_with` carries recent images when switching providers
and leaves prior images in the native session when resuming. Keep current images on
every failover and approval restart, and pass them to independent review too.
Claude uses base64 image sources, Codex uses `localImage` input, and ACP uses image
content blocks after checking the advertised image capability. Validate saved files
before spending a request; a missing attachment is an error, never silently omitted.

Managed image files belong beside the selected ledger through
`Orchestrator::attachment_directory` / `Store::attachment_directory`, so
`Store::open_at` keeps fixture attachments isolated. UI clipboard tests inject RGBA
or text through the harness rather than reading the developer's desktop clipboard.

## Restoring chats

Ducky restores a conversation by reading the provider's own store, never a second copy of the transcript. Keep it that way: it is what makes a chat created outside Ducky restorable, and what keeps a restored chat the same conversation for the provider's `--resume`.

- Treat a provider store as an evolving external format. Skip a record that does not parse rather than failing the chat, and skip a chat that does not parse rather than failing the listing. A missing store means no chats, not an error.
- Restore conversation only. Tool calls, tool results, sub-agent sidechains, injected context, and locally handled slash commands were never part of the chat.
- Do not attribute a model to a restored turn. The stores do not record which model wrote it.
- Scope a listing by the working directory each store recorded, not by the directory key in its path. Claude's project slug is a lookup hint, and a slug is ambiguous.
- Keep the scan off the UI thread and bounded. A long-lived store holds thousands of conversations.
- A resumed prompt is passed to the provider's own resume flag, and the provider supplies the context. Do not also replay Ducky's transcript wrapper into it.
- A restored chat pins its provider. A lock on a different provider is a conflict to report, not something to resolve by switching the conversation or the model.
- Never let a prompt silently start a new conversation under a restored transcript.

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
- Capture provider-native session IDs from structured output (`session_id` for Claude/Vibe and `thread_id` for Codex). Vibe programmatic output omits the ID, so associate its newly written `meta.json` by working directory and run start time.
- `/session` pauses Ratatui rendering and resumes the selected Ducky conversation in its provider's native interactive CLI without restoring the underlying shell first. Never substitute a fresh provider session when an exact ID is missing. Reinitialize and redraw Ducky atomically after every provider exit or launch failure.
- Prewarm at most one exact Claude session. Never send a prompt during prewarm, cancel it before a new Ducky task, and terminate/reap it on replacement, `/new`, or application exit. Preserve raw terminal bytes and resize the provider PTY when attached.
- Strip nested provider alternate-screen enter/leave sequences at the PTY boundary, including sequences split across reads. Keep the post-exit drain bounded; a lingering reader or descendant must never delay Ducky's repaint.
- From an empty composer, Down focuses the completed-session strip; Left/Right selects a captured chat, Up returns to the composer, and Enter resumes the selected chat.

Current interactive commands are documented in `README.md`. Update that list whenever adding, removing, or changing a command.

## Sub-agents and review

Two different things are called a sub-agent, and both are drawn by the same code:

- **Ducky's reviewer.** A second provider CLI Ducky runs against the same task. Optional, controlled by `/agents auto|off`; in automatic mode routing policy decides whether a task warrants review. Do not imply that every task launches multiple agents.
- **A provider's own sub-agents.** Agents a provider spawns for itself, such as Claude's `Agent` tool. Ducky does not request these and cannot control them; it only reports them.

Both are an [`AgentRun`](src/agent/tree.rs) with a root agent, so the transcript, the `/agents` roster, and per-agent token attribution treat them alike. A run is a *tree*: an agent owns prose, tool calls, and other agents, in the order they happened.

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
