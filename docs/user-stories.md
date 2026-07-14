# Ducky — user stories

What Ducky does, as the user experiences it, and where each capability lives in the
code. This is a **trace document**: it exists so a person or an agent can answer "does
Ducky do X, and where?" without reading 14k lines first.

Every story is written against behaviour that exists today. Nothing here is planned
work — see [Not built](#not-built) at the end for the boundary.

**The one-line premise:** the user already pays for Claude Code, Codex, Gemini CLI, and
Mistral Vibe. Ducky is one interface over all four that spends those subscriptions
deliberately instead of guessing.

---

## 1. Running a turn

### 1.1 Send a prompt without choosing a provider
**As** a developer with four coding-agent subscriptions,
**I want** to type a prompt and have Ducky pick the provider,
**so that** I don't have to keep a mental model of who is good at what and who has quota left.

Ducky classifies the prompt into a `TaskKind` (implementation, debugging, review,
research, large-context, multimodal, general), scores every *available* provider against
the routing policy and the quota they last reported, and runs the winner. If no provider
satisfies the policy, the turn fails with a reason rather than silently falling back.

`routing/mod.rs` (`route`, `TaskKind::classify`) · `routing/policy.rs` (`rank`) · `orchestrator.rs`

### 1.2 Watch the answer as it is written
**As** a user waiting on a slow model,
**I want** to see prose, tool calls, and sub-agents appear as they happen,
**so that** I can tell the difference between "thinking" and "hung", and stop early if it's going wrong.

The provider's stdout is transcoded into `RunEvent`s live and folded into a run tree the
transcript renders. A turn with no progress channel still completes — that's `ducky run`
— it simply isn't watched.

`transcode/` · `agent/event.rs`, `agent/tree.rs` · `ui/chat.rs`, `ui/transcript.rs` · `orchestrator.rs` (`ChatProgress`)

### 1.3 Stop a turn that is going wrong
**As** a user who can see the agent heading the wrong way,
**I want** Esc to stop the run,
**so that** I stop paying for a turn I've already decided to throw away.

Esc clears the composer, or stops the running turn. Cancellation kills the child process
and restores the terminal.

`ui/chat.rs` · `ui/composer.rs` · Key: `Esc`

### 1.4 See sub-agents as sub-agents
**As** a user whose provider spawned four parallel agents,
**I want** the transcript to show them nested, each with its own tokens,
**so that** a wall of interleaved output doesn't become unreadable.

An agent owns prose, tool calls, and other agents, in the order they happened. Ducky's own
reviewer is *not* a special case: it is a second `AgentRun` beside the primary's and
renders through the same code as a provider's native sub-agent.

`agent/tree.rs` (`AgentRun`, `AgentPath`) · `ui/transcript.rs`

### 1.5 Get a second opinion automatically
**As** a user making a risky change,
**I want** Ducky to route a reviewer to a *different* provider when the task warrants it,
**so that** I get a cross-check without asking two CLIs the same question by hand.

Routing may nominate a reviewer alongside the lead. `/agents` enables, disables, or
inspects this. The reviewer does not inherit the turn's approval mode.

`routing/mod.rs` (`RouteDecision::reviewer`) · `orchestrator.rs` · Command: `/agents`

---

## 2. Control over who runs it

### 2.1 Pin a provider
**As** a user who knows this task suits Codex,
**I want** `/use codex` to lock routing to it,
**so that** my judgement beats the router's.

`/use auto` hands control back. Tab-completes from the real provider list.

Command: `/use` · `ui/command.rs` · `provider/catalog.rs` (`SelectionMode`)

### 2.2 Ask for a capability, not a product name
**As** a user who wants "the best one" without tracking model releases,
**I want** `/tier frontier | balanced | fast`,
**so that** my intent survives the next model rename.

Tiers describe intent; the catalog translates them to a provider-native model at the edge.
`optimal` is an alias for balanced, `efficient` for fast.

Command: `/tier` · `provider/catalog.rs` (`ModelTier`)

### 2.3 Pin an exact model
**As** a user who needs one specific model,
**I want** `/model provider/model-id`,
**so that** I can reproduce a result exactly.

A suggested catalog model is never presented as verified availability — the model a
provider actually reports in its events takes precedence in the UI.

Command: `/model` · `provider/catalog.rs`

### 2.4 Tell the router how to treat quota
**As** a user near the end of a billing window,
**I want** to say "skip anything above 80% used" or "avoid providers that won't tell me",
**so that** Ducky doesn't burn my scarcest subscription first.

`/routing` sets, for this session, the strategy, the `max_quota_used_percent` cutoff,
whether to fall back over the limit rather than fail, preferred providers, and how to
treat a provider whose quota is unknown (`optimistic` / `cautious` / `avoid`).

Command: `/routing` · `routing/policy.rs` (`ProviderPolicy`, `UnknownQuota`)

---

## 3. Autonomy and safety

### 3.1 Decide how much a turn may do without asking
**As** a user about to let an agent loose on my repo,
**I want** Shift+Tab to cycle **ask each time → plan mode → accept edits → auto approve**,
**so that** I grant exactly the autonomy this turn needs and no more.

The mode is the standing answer for the turn: it decides what the provider may do on its
own, and therefore how often it comes back to ask. The current mode shows as a badge in
the composer (`ask` shows nothing, being the ordinary case).

Each CLI spells this its own way and Ducky always says it outright: Codex gets a sandbox
and an approval policy, Claude a `--permission-mode`, Vibe an `--agent`. Vibe is named
even for "ask each time", because leaving it off would hand the decision to Vibe's own
`default_agent` setting — and a composer showing no badge over a turn that approves
everything is worse than having no modes at all.

Plan mode is the one mode no flag fully expresses, so it also carries a preamble into the
prompt: the flag alone would leave the agent discovering it cannot write, rather than
knowing it was asked to plan. The prompt asks; the flag is what makes the answer safe to
trust.

Key: `Shift+Tab` · `provider/approval.rs` (`ApprovalMode`) · `ui/composer.rs`

### 3.2 Answer a provider's question mid-turn
**As** a user whose agent is about to run a command I didn't foresee,
**I want** it to stop and ask me, in Ducky, while the turn is still running,
**so that** I approve the actual thing it wants to do rather than pre-authorising a category.

A dialog opens over the transcript with what the provider wants and why. **Decline is
focused**, so a reflex Enter refuses — approving takes a deliberate second key. Where the
provider supports it, "approve matching requests for this session" is offered, and that
takes two deliberate keys of its own.

This only works where the provider's transport can carry a question back — **Codex** over
its `app-server` JSON-RPC session, **Claude** over its stream-json control protocol, and
**Vibe** over ACP. Each also has a one-shot mode (`codex exec --json`, `claude --print`,
`vibe -p`) which is a plain pipe with nowhere to put a question, so Ducky uses the
interactive transport exactly when somebody is there to answer, and the ordinary path
otherwise.

**A question nobody can answer is declined, never guessed** — a turn that stops is
recoverable, an unasked-for `rm -rf` is not. This holds when there is no dialog, when the
turn is cancelled, and when the answer that comes back belongs to a different question.

Where a provider offers to remember an answer *permanently*, Ducky does not take it. The
dialog's "approve for this session" means this session, and nothing Ducky does writes a
standing permission into a provider's own config — the same rule the trust dialog follows
(§3.4).

`agent/interaction.rs` (the provider-neutral vocabulary) · `provider/interactive/` (`mod.rs` decides who can be asked; `codex.rs` and `claude.rs` are the transports) · `ui/interaction.rs` (the dialog)

### 3.3 Approve or reject the plan before any work starts
**As** a user who asked for a plan,
**I want** to read it and say no — with a reason — before the agent touches anything,
**so that** plan mode is a conversation rather than a formality.

In plan mode Claude presents its plan and waits. Approving lets it start; rejecting sends
your feedback back, and it plans again rather than giving up — the rejection is the useful
half, so the feedback goes with it.

This is the one place a provider genuinely asks for a plan review: Claude's `ExitPlanMode`
arrives as a tool call needing permission, but nothing happens to the machine either way —
what is being judged is the plan.

Key: `Shift+Tab` to plan mode · `provider/interactive/claude.rs` (`plan_review`) · `agent/interaction.rs` (`InteractionKind::PlanReview`)

### 3.4 Be asked before an agent works in an unprotected directory
**As** a user about to run an agent somewhere git can't undo it,
**I want** Ducky to ask me first, and to know *why* it's asking,
**so that** no tool waives its own safety guard on my behalf, silently.

Ducky works out **before spending a request** whether a provider needs the directory
vouched for, and what happens if it isn't:

- **Refuses** — Codex will not run at all in a directory git does not track, because its
  `workspace-write` edits could not be undone there.
- **Degrades** — Vibe runs, but ignores `AGENTS.md` in a folder it does not trust, so the
  agent silently loses the project's instructions.

The answer is the user's to give. "Don't ask again" persists it; without that, it holds
for this session only.

`trust/preflight.rs` (`TrustNeed`, `TrustRequest`) · `trust/mod.rs` (`TrustStore`) · `ui/trust.rs` · Command: `/trust`

### 3.5 Approve before a scripted run touches my checkout
**As** someone running `ducky run` in a script,
**I want** a y/N before it spends a request and before it merges,
**so that** automation can't quietly rewrite my working tree.

`--yes` answers all of them. This is the **only** module in the crate that reads stdin;
the TUI never routes through it, because a blocking `read_line` inside a full-screen
terminal would corrupt the frame.

`confirm.rs` (`Confirmations`) · `config.toml` → `[policy]`

### 3.6 Review a scripted run's changes before they land
**As** a user of `ducky run`,
**I want** the work done on its own branch,
**so that** I can review it, and discard it without touching my primary checkout.

`worktree.rs` · CLI: `ducky run`

---

## 4. Knowing what it cost

### 4.1 See what's actually left
**As** a user on four subscriptions,
**I want** one panel showing each provider's remaining quota,
**so that** I stop discovering a limit by hitting it.

Ducky distinguishes **what the provider reported** about its own limits from **what Ducky
observed locally** from run events — and labels which is which (`ProviderReported`,
`ConfiguredEstimate`, `ObservedLocally`). It does not claim access to quota a provider
does not expose.

Commands: `/status`, `/usage` · `usage/quota.rs`, `usage/mod.rs`, `usage/native.rs` · `ui/gauge.rs`, `ui/pages.rs`

### 4.2 Review Ducky's own activity
**As** a user who wants the high-level usage picture Claude Code offers,
**I want** an all-time local Stats tab,
**so that** I can see my sessions, conversation turns, outcomes, lead providers, and observed token/cost totals together.

Stats only reports facts Ducky saved locally. Provider-reported costs and tokens remain
separate from subscription quota, which remains on Usage and Providers.

Command: `/stats` · `store.rs` (`DuckyStatistics`) · `ui/pages.rs` (`stats_text`)

### 4.3 Check the provider CLIs are actually working
**As** a user whose turn just failed,
**I want** `ducky providers doctor`,
**so that** I can tell "not installed" from "not authenticated" from "Ducky's bug".

Reports installed / available / unavailable plus version per provider.

CLI: `ducky providers doctor`, `ducky status` · `main.rs`

### 4.4 See the raw provider events when I don't trust the pretty view
**As** a user debugging Ducky itself,
**I want** `/details` to toggle the raw stream,
**so that** the abstraction is inspectable rather than a black box.

Command: `/details` · `provider/display.rs`

---

## 5. Continuity

### 5.1 Restore any past chat, including ones Ducky never saw
**As** a user returning to yesterday's work,
**I want** to browse and restore past conversations from *any* provider,
**so that** my history isn't fragmented across four CLIs.

Ducky reads each provider's **own on-disk chat store** rather than keeping a second copy.
Two consequences that matter: a chat started outside Ducky (in bare `claude`, say) is just
as restorable as one Ducky created; and a chat resumed in Ducky stays the same
conversation for the provider's own `--resume`.

Commands: `/resume`, `/session` · `history/` · `ui/picker.rs`, `ui/restore.rs`

### 5.2 Drop into the provider's own CLI, mid-conversation
**As** a user who needs a feature only the native CLI has,
**I want** Ctrl+O to hand the terminal to it, on this same conversation,
**so that** Ducky is never a dead end.

Ducky stops drawing, the provider takes the screen over a PTY, and on exit Ducky repaints
inside a synchronized update — the shell underneath is never exposed between the two
interfaces.

Key: `Ctrl+O` · Command: `/session` · `provider/handoff.rs` · `ui/session.rs`

### 5.3 Start clean
`/new` clears the conversation, the resume target, and the session token counters.

Command: `/new`

---

## 6. Using the thing

### 6.1 Discover commands without leaving the composer
Tab completes the command being typed, and completes its *argument* from the real enum —
providers, tiers — so a completion list can never drift from what the parser accepts.
`/help` lists every command and every key.

Key: `Tab` · Command: `/help` · `ui/command.rs`

### 6.2 Work in a narrow terminal
The panel tracks the terminal rather than assuming a size, and key hints shorten with the
width instead of being cut off mid-word. 80 columns is a supported layout.

`ui/panel.rs`, `ui/composer.rs`

### 6.3 Configure it once
`ducky config --init` writes a `config.toml` holding each provider's non-interactive
command line, its declared `strengths`, the routing policy, and the approval policy.

CLI: `ducky config` · `config.rs`

---

## 7. Scripted use

### 7.1 Run one task, non-interactively
**As** someone wiring Ducky into a script or CI,
**I want** `ducky run "<task>" [--agent X] [--cwd P] [--yes]`,
**so that** the same routing and review I get in the TUI is available headless.

Prints the session id, the provider that led, whether the work was integrated, and the
worktree path.

CLI: `ducky run` · `orchestrator.rs`

---

## Not built

Stated plainly, so nobody has to go looking:

- **No direct paid API access.** Ducky invokes installed provider CLIs and rides the
  user's existing subscription. This is a deliberate product constraint, not a gap.
- **No second copy of your transcript.** History is read from the providers' own stores;
  Ducky's ledger (`store.rs`) records only the turns it ran, not their contents.
- **No quota Ducky can't honestly source.** Where a provider doesn't expose a limit, the
  UI says so rather than estimating and presenting it as fact.
- **Gemini has no interactive transport** — dropped by decision (Google is winding the CLI
  down), not by capability.
- **Ducky never asks on a provider's behalf.** Every question in §3.2 and §3.3 is one the
  provider actually asked. Ducky does not invent approval prompts around a provider that
  did not request one, because a prompt Ducky could raise is a prompt Ducky could also
  answer, and then the guard is Ducky's rather than the provider's.

---

## Traceability

| Area | Modules |
|---|---|
| Running a provider | `provider/mod.rs` (`CommandAdapter`) — the only thing that spawns one |
| Provider wire formats | `transcode/{claude,codex,gemini,vibe}.rs` — the only place that should parse provider JSON |
| What a run *is* | `agent/event.rs` (`RunEvent`), `agent/tree.rs` (`AgentRun`) |
| Who runs it | `routing/mod.rs`, `routing/policy.rs` |
| May it run here | `trust/`, and `provider/approval.rs` for how much it may do |
| Asking the user mid-turn | `agent/interaction.rs` (vocabulary), `provider/interactive/` (`transport_for` is the only table of who can be asked), `ui/interaction.rs` (the dialog) |
| What it cost | `usage/` (observed vs. reported vs. estimated — three different things) |
| Past chats | `history/` — one reader per provider |
| Driving a turn | `orchestrator.rs` |
| The terminal | `ui/` — nothing below it knows the UI exists |

Architecture, layering rules, and known debt: **AGENTS.md**.
