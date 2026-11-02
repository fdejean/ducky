# Ducky — user stories

What Ducky does, as the user experiences it, and where each capability lives in the
code. This is a **trace document**: it exists so a person or an agent can answer "does
Ducky do X, and where?" without reading 14k lines first.

Every story is written against behaviour that exists today. Nothing here is planned
work — see [Not built](#not-built) at the end for the boundary.

For the *list* rather than the reasons — every command, key, flag and setting, in one
place and checked against the code — see [features.md](features.md).

**The one-line premise:** the user already has coding-agent accounts. Ducky puts Claude Code, Codex, Mistral Vibe, OpenCode and Cursor behind one interface, reusing each CLI's authentication and preserving the conversation when switching.

---

## 1. Running a turn

### 1.1 Send a prompt without choosing a provider
**As** a developer with multiple coding-agent accounts,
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

Esc stops the running turn, and does only that. Cancellation kills the child process and
restores the terminal. Clearing the composer is Ctrl+C, and leaving is Ctrl+D — Esc used
to clear as well, which meant the gesture for "stop the agent" also threw away whatever
the user had typed.

`ui/chat.rs` · `ui/composer.rs` · Keys: `Esc`, `Ctrl+C`, `Ctrl+D`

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
inspects this. The reviewer always runs in Plan (read-only) mode, independently of
the primary turn's approval mode.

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

`F2` cycles it — Frontier, Balanced, Fast, and round — for the times it is a per-prompt
decision rather than a session one. The footer already names the current tier, so there is
nothing extra to look at. It is the sibling of `Shift+Tab`: both answer "what should this
turn cost me", one in autonomy and one in effort.

From a pinned model, `F2` lets the pin go and keeps its provider — asking for a different
amount of effort is asking for whatever model gives it.

Command: `/tier` · Key: `F2` · `provider/catalog.rs` (`ModelTier`)

### 2.3 Pin an exact model
**As** a user who needs one specific model,
**I want** `/model provider/model-id`,
**so that** I can reproduce a result exactly.

A suggested catalog model is never presented as verified availability — the model a
provider actually reports in its events takes precedence in the UI.

`/model` on its own lists every model of every provider with its tier and display name, and
matching is fuzzy over the whole name: `/model opus` finds `claude/opus` without your
having to remember whose it is. That is the one argument matched fuzzily — the rest are
single short words where a prefix is already the whole name.

Command: `/model` · `provider/catalog.rs`

### 2.4 Tell the router how to treat quota
**As** a user near the end of a billing window,
**I want** to say "skip anything above 80% used" or "avoid providers that won't tell me",
**so that** Ducky doesn't burn my scarcest subscription first.

`/routing` sets, for this session, the strategy, the `max_quota_used_percent` cutoff,
whether to fall back over the limit rather than fail, preferred providers, and how to
treat a provider whose quota is unknown (`optimistic` / `cautious` / `avoid`).

The default strategy is `smart`: spend the quota window that resets soonest.
`/routing order claude codex mistral` switches to a sequence you choose. Anyone
left off that list is tried only after it. `closest-reset` is the older name
for `smart`.

Command: `/routing` · `routing/policy.rs` (`ProviderPolicy`, `UnknownQuota`)

### 2.5 Try the same thing on somebody else
**As** a user whose turn just failed,
**I want** to send it again — here, or to a different provider — without retyping it,
**so that** a failure costs a command instead of an afternoon.

`/retry` sends the last prompt again. `/retry codex` sends it to Codex and moves the
conversation there: somebody who has just watched one provider fail is unlikely to want
the next message going back to it. The failure card says so, and names a provider that did
*not* just fail — naming the one that did would be advice to do the same thing again.

This is the thing multiple providers behind one interface buys you, and it costs no new
state: the prompt comes back out of the transcript, which already holds every one that was
sent, including the failed ones.

Command: `/retry` · `ui/command.rs` (`retry`)

OpenCode is selected with `/use opencode` or an exact `/model opencode/openai/gpt-6.1-sol`. Its models include a backend prefix; availability depends on its configured authentication. Native handoff resumes that same session using standalone mode. Subscription quota remains unknown, and sharing an OpenAI account with Codex does not create a second quota pool.

`provider/catalog.rs` · `provider/mod.rs` (`native_resume_args`) · `provider/interactive/acp.rs`

Cursor CLI is selected with `/use cursor` or `/model cursor/composer-2.5`, using the login created by `cursor-agent login`. It can ask multiple-choice questions and present a plan for review while a turn runs. These requests wait for the user; cancellation or a malformed answer never grants permission. Ducky Ask means editable Agent mode with Cursor’s permission defaults, while Cursor’s own Ask mode is read-only Q&A. Subscription quota remains unknown. ACP conversations resume in Ducky; native CLI takeover is unavailable because Cursor keeps ACP sessions in a separate store.

`provider/interactive/acp.rs` · `provider/interactive/cursor.rs` · `provider/catalog.rs`

### 2.6 Branch from before it went wrong
**As** a user whose agent went off the rails at a known point,
**I want** to branch a new conversation from before that message,
**so that** I can try again from good context without losing what I had.

*This is the conversation; [2.7](#27-take-back-what-a-turn-did-to-your-files) is the files.
`/fork` changes what the next turn is told; `/rewind` changes what is on disk. They are
often wanted together and are deliberately separate commands, because either without the
other is a real thing to want.*

`/fork` branches from before the marked message (`Alt+↑`) or the last prompt. It keeps
every turn before it, hands the prompt back to the composer to be asked differently, and
leaves the original untouched under `/resume`.

**A fork drops every provider session id, and that is what makes it a fork.** The
provider's own session still holds this conversation *including the turns being left
behind*, so resuming it would hand the branch exactly the context it was forked to escape —
silently. Without a session to resume, the kept turns are replayed as text, which is what
`session/mod.rs` already does for any provider that never served a conversation. A fork is
exactly that, so it needs nothing from the provider CLIs and works the same on all of them.

You can only fork from a prompt that became a turn: one whose turn failed never entered the
conversation, so there is nothing to branch from — and `/retry` is what was wanted anyway.

Command: `/fork` · `session/mod.rs` (`fork`) · Key: `Alt+↑` to choose where

### 2.7 Take back what a turn did to your files
**As** a user whose agent made a change I did not want,
**I want** to undo that turn's edits without undoing my own work,
**so that** a bad turn costs a command rather than an hour of `git diff`.

`/rewind` takes back what a turn changed; `/rewind` again puts it back. The marked message
(`Alt+↑`) or the last one. The prompt wears `⟲ rewound` while its changes are off, because
a conversation you can read whose files no longer match it is a conversation that lies.

It reverses **only that turn**. What you wrote afterwards is not its doing and is not its
to undo — and where the two are close enough to be ambiguous (git matches three lines of
context), it refuses and moves nothing rather than choosing between you.

**It asks git, never the transcript.** Ducky records what each provider *claimed* it
changed, and that is good enough to draw (§6.17) but not to act on: an edit that failed to
apply is still an edit the provider announced, and Claude reports fragments with no line
numbers. So a checkpoint is taken before the turn — `git stash create`, which touches
neither your tree, your index, nor your stash stack — and what the turn did is the
difference. Reverting is `git apply -R`; it is atomic, so a rewind that cannot apply
cleanly applies nothing.

**A file the turn created is reported and left.** git cannot see an untracked file, and
deleting one is the only part of this that could not be undone again.

Without git there is nothing to rewind, and `/rewind` says exactly what `/trust` says
before any of this starts: nothing that happens here can be undone, and `git init` is the
safety net.

Command: `/rewind` · `rewind.rs` · Key: `Alt+↑` to choose which turn

### 2.8 Find a conversation you had on Tuesday
`/resume` lists every conversation — Ducky's own first, then the providers' — newest first,
across all directories, with `Ctrl+A` to narrow it to the current directory. Typing filters
by title *fuzzily*: `fxprsr` finds "fix the parser", which is what you need from a sentence
you typed days ago and half-remember. The provider, the id and the directory stay
substring matches — those are identifiers, and a fuzzy match over a long absolute path
would hit everything.

The list is filtered by the match and never reordered by it: newest-first is the useful
order and the search should not take it away.

`/rename the parser rewrite` gives a conversation a name you will recognise tomorrow;
`/rename off` puts it back to the first prompt, which is the right title nearly always —
what you asked first is what a conversation is about.

New sessions get their own Git worktree from the repository's default branch; existing
edits stay in the original checkout. `interface.worktree_base = "current"` starts that
worktree from the branch Ducky was started on instead. `/resume` asks whether to use the
saved worktree or the original checkout. Quitting prints `ducky --resume <id>` to return
to this conversation later. Use `ducky --no-worktree` to keep new sessions in the original
checkout.

The worktree is made only after the workspace question (§3.4) is answered — it is a branch
and a checkout written into the repository's `.git`, and whether Ducky may work in that
repository is exactly the question — and the answer given for the directory covers the
worktrees made from it (`Conversation::trust_root`). A session that is opened and closed
with nothing said in it leaves no worktree, no branch, and no entry in `/resume`, so long
as nothing in the checkout was touched by hand (`worktree::discard_session`). One that was
edited by hand, or that had a conversation, stays.

Ducky has one conversation at a time, by design. Restoring *is* switching here.

Command: `/resume`, `/rename` · Key: `Ctrl+A` · `ui/picker.rs`, `session/mod.rs`

### 2.9 Get a conversation out as a file
`/export` writes it to `ducky-fix-the-parser-20260716-2143.txt` in the working directory;
`/export somewhere.txt` puts it where you say. Named after the conversation and stamped:
the two things anybody does with an export are find it again and send it to somebody, and
the stamp is what stops a second export replacing the first.

What is written is what is on screen — the same lines `/copy` sends, including Ducky's own
status cards and routing notes, which are usually why somebody is getting a conversation
out in the first place. Plain text rather than markdown: what is on screen *was* markdown
and no longer is, having been consumed to draw the bold and the bullets.

Command: `/export` · `ui/command.rs` (`export_transcript`)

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
**Vibe**, **OpenCode** and **Cursor** over ACP. Each also has a one-shot mode (`codex exec --json`, `claude --print`,
`vibe -p`, `opencode run --standalone --format json`, `cursor-agent --print --output-format stream-json`) which is a plain pipe with nowhere to put a question, so Ducky uses the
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

The TUI asks at startup for the selected workspace, before any provider request or native prewarm. Declining blocks both until `/trust` changes the answer. Consent is exact to the directory, so restoring another location asks again. The default is No, with "Don't ask again" off.

After consent Ducky confirms the native provider's workspace guard, using Vibe's `--trust`, a scoped Codex config override, or the recognized Claude startup dialog. This does not change tool approval or sandbox settings. Ducky persists consent only when the checkbox is ticked; a native provider may remember its own consent for the folder or whole Git repository independently. The dialog discloses that before asking. Cursor’s headless `--trust` likewise lets Cursor remember that workspace, and is passed only after explicit consent; Ducky never writes Cursor’s marker itself. Old trust records without this disclosure ask once again.

`trust/preflight.rs` (`TrustNeed`, `TrustRequest`) · `trust/mod.rs` (`TrustStore`) · `ui/trust.rs` · Command: `/trust`

### 3.5 Approve before a scripted run touches my checkout
**As** someone running `ducky run` in a script,
**I want** a y/N before it spends a request and before it merges,
**so that** automation can't quietly rewrite my working tree.

`--yes` answers both of Ducky's own questions. It does not answer a *provider's* trust
question (§3.4), and neither does turning `require_launch_approval` off: vouching for a
directory is its own decision, and `ducky run --trust` is the only way to make it without
a terminal. Without it the question is put on the terminal, and a run with no terminal to
answer on declines. This is the **only** module in the crate that reads stdin; the TUI
never routes through it, because a blocking `read_line` inside a full-screen terminal
would corrupt the frame.

`confirm.rs` (`Confirmations`) · `config.toml` → `[policy]`

### 3.6 Review a scripted run's changes before they land
**As** a user of `ducky run`,
**I want** the work done on its own branch,
**so that** I can review it, and discard it without touching my primary checkout.

`worktree.rs` · CLI: `ducky run`

---

## 4. Knowing what it cost

### 4.1 See what's actually left
**As** a user with multiple coding-agent accounts,
**I want** one panel showing each provider's remaining quota,
**so that** I stop discovering a limit by hitting it.

Ducky distinguishes **what the provider reported** about its own limits from **what Ducky
observed locally** from run events — and labels which is which (`ProviderReported`,
`ConfiguredEstimate`, `ObservedLocally`). It does not claim access to quota a provider
does not expose. Missing token telemetry is shown as “not reported”, rather than zero.
Vibe context occupancy is labeled separately from subscription quota.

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

The active provider is visible before the turn ends. `F3` (or `Down` from the last
draft line) focuses its session strip; arrows choose, and `Esc` or `Up` returns to
the draft. Once the provider reports a native ID, `Enter`, `Ctrl+O`, or `/session`
stops the streaming request, saves its progress, and opens that exact session.
Before the ID arrives, the turn continues and Ducky explains that it is starting.

Keys: `F3`, `Ctrl+O` · Command: `/session` · `provider/handoff.rs` · `ui/session.rs` · `ui/chat.rs`

### 5.3 Start clean
`/new` clears the conversation, the resume target, and the session token counters.

Command: `/new`

---

## 6. Using the thing

### 6.1 Discover commands without leaving the composer
`/` or `Ctrl+P` opens the command list; matching is fuzzy, so `/tsm` finds `/timestamps`
and a half-remembered name still lands. Tab completes the command, and completes its
*argument* from the real enum — providers, tiers — so a completion list can never drift
from what the parser accepts. `/help` lists every command and every key, generated from
the same tables.

The list is filtered by the fuzzy score but never reordered by it: the commands are
declared roughly in the order people reach for them, and ranking would resort them by how
the query was typed.

There is no separate palette or help dialog. The popup over the composer already *is* the
command list, and the help card scrolls with the transcript — both are things you read
while typing the command they describe, which a modal would cover up.

`F1` — or `/help` — lists every command and every key. There is no which-key menu: that
discloses what follows a *leader*, and Ducky's keys are flat chords with no leader to press
and no tree to walk down. What is left of the idea is one key and one card.

The empty composer teaches the interface rather than sitting there: it ghosts a hint —
sometimes how to phrase a request, sometimes `@`, `Ctrl+P`, `F2`, `/stash`. It is in the
box you are about to type in, which is where you are already looking, and it needs no
dismissing because it vanishes the moment you type. A test checks every hint that names a
command against the real list, so a tip cannot teach a key that was renamed out from
under it.

Keys: `F1`, `Ctrl+P`, `Tab` · Command: `/help` · `ui/command.rs`

### 6.2 Write the prompt without fighting the box
The composer takes the editing keys a shell user already has: word movement (`Alt+←/→`),
word and line kills (`Ctrl+W`, `Ctrl+K`, `Ctrl+U`), line ends (`Ctrl+A`/`Ctrl+E`),
selection (`Shift`+arrows), undo and redo (`Ctrl+Z`/`Ctrl+Y`), and a newline that does not
send (`Alt+Enter`). Kills work on the logical line rather than the wrapped row, because
the row is a fact about the terminal's width and the line is a fact about the text.

Undo collapses a run of typing to a step per word: undoing a sentence a character at a
time is not undo. A *sent* draft is not undoable — it is gone rather than lost.

`ui/composer.rs` (`composer_key`) · Keys: see `/help`

### 6.3 Recall a prompt already sent
`Up` from an empty composer walks back through the prompts of this conversation; `Down`
walks forward and, past the newest, gives back the draft the walk interrupted. Editing a
recalled prompt ends the walk, so `Up` cannot then step away and take the edit with it.

Nothing is stored for this. The prompts are read back out of the transcript, which already
holds every one that was sent — including the failed ones — and which is rebuilt from the
conversation on a restore.

`ui/composer.rs` (`history_previous`) · Key: `Up`

### 6.4 Write a long prompt somewhere better
`Ctrl+X` hands the draft to `$VISUAL` or `$EDITOR` and takes back what is saved. Ducky's
box has editing keys; it does not have your keybindings or your muscle memory, and this is
why it need not grow them.

`ui/editor.rs` · Key: `Ctrl+X`

### 6.5 Paste a wall of text without losing the composer
A paste arrives as text rather than as keystrokes, so the newlines in it are newlines. They
had been arriving as `Enter`: pasting a twenty-line stack trace sent twenty prompts, one
per line, and the fix is one escape sequence the terminal has been waiting for.

Over five lines, the paste folds to a `[#1 pasted 500 lines]` chip. The wall is still
there — `Ctrl+T` shows it, and folds it back — and what gets sent is always the whole
body, whether or not it was ever unfolded. The chip is real text in the draft, so the
caret, selection, undo and wrapping need to know nothing about it; a chip deleted is a
paste dropped, which is what deleting it looks like.

`ui/paste.rs` · Key: `Ctrl+T`

### 6.6 Name a file without typing the path
`@` opens a fuzzy search over the files here — `@srmn` finds `src/main.rs` — and Tab or
Enter writes the real path in. The list is `git ls-files`, so it is what `.gitignore` says
it is, and it is rebuilt each time an `@` is typed, so a file the last turn wrote is in
it. Where git tracks nothing, a bounded walk stands in.

A mention is drawn as a mention **only when the file exists**. That is the feature: a typo
stops looking like a path while the prompt is still being written, instead of costing a
whole turn to discover. The same rule tells Enter what to do — a path already typed in
full is finished, so Enter sends it rather than swapping it for whatever ranked first.

The path is the context. Every provider Ducky drives can read a file it is given the name
of, so the mention travels as ordinary text and nothing has to be expanded on the way out.

A path mention remains ordinary text. To send actual image data, use **Ctrl+V** in a
local desktop terminal. Ducky reads an image before falling back to clipboard text,
saves a private PNG beside its ledger, and adds a visible image chip to the draft.
Backspace/Delete removes the chip as one edit; Ctrl+Z/Ctrl+Y undo and redo it. An image
can be sent on its own or with a question, and remains attached when queued or stashed.
Only intact chips send images, so deleting or editing one removes its attachment.

Claude and Codex receive structured image inputs. Vibe, OpenCode and Cursor ACP support images when
their handshake advertises that capability; unsupported versions fail clearly before the
prompt is sent. Attachments are recorded with conversation turns for future provider
handover. Clipboard reads do not reach the user's desktop over SSH or terminal
multiplexers, so Ducky reports that limitation instead of reading another machine's
clipboard. Ordinary terminal text paste continues to work there.

`ui/clipboard.rs` · `ui/paste.rs` · Key: `Ctrl+V`

`ui/mention.rs` · Key: `@`, then `Tab`

### 6.7 Park a message, or change your mind about one
Messages typed while a turn runs are queued (§1). `Ctrl+Q` gives that strip focus: select
with `↑↓`, reorder with `Alt+↑↓`, drop with `⌫`, or press `⏎` to take one back into the
composer and change it. Taking one back needs an empty box — the draft in there is a
message too.

`/stash` puts a draft on the same strip without sending it — parked until you ask for it,
where a queued message goes out on its own when the provider is free. They share the strip
because they are the same thing: something you wrote, have not sent, and can take back.
The glyph says which is which (`⏎` on its way, `⊙` parked), and `Ctrl+Z` still reaches back
past a stash, which is the difference between parking a draft and losing one.

Driven from both keyboard readers, because a message is nearly always queued while a turn
is running and that is exactly when `App::key` is not the one reading.

`ui/composer.rs` (`queued_key`, `Pending`), `ui/chat.rs` (`running_key`) · Key: `Ctrl+Q` ·
Command: `/stash`

### 6.8 Find your way around a long conversation
`Alt+↑/↓` walks the conversation a message at a time, rather than scrolling by lines and
hunting. The message lands at the top of the screen with a bar down its margin saying
where it ends; walking back stops at the oldest, and walking forward past the newest
returns to following the live conversation. Ducky's own status cards are skipped — the
welcome and a routing report are not somebody's message.

`Ctrl+↑/↓` nudges a single line, and the page keys move half the screen you actually have.
A gutter appears on the right when there is more transcript than fits, and only then.

Underneath, the transcript is built as one block per entry and joined, so each message has
an addressable height. That is what a jump needs, and it is what `/copy` needed to be able
to offer one message instead of all of them.

`ui/transcript.rs` · Keys: `Alt+↑/↓`, `Ctrl+↑/↓`, `PgUp/PgDn`

### 6.9 See what the agent thought, or what the provider said
`/details thinking` expands the reasoning an agent produced on its way to acting.
`/details protocol` shows what the provider said that was about the transport rather than
the task. `/details code` gives back a fenced code block longer than twelve lines, which
otherwise folds so it does not bury the conversation around it.

Three switches, not one, because the jobs have nothing to do with each other: reading an
agent's reasoning, working out why a transport is misbehaving, and reading a long snippet.
`/details` on its own still means all of it or none of it.

All three fold to a counted line (`▸ 2 protocol`, `▸ 30 lines of rust`) rather than
disappearing, so what is hidden is known to be there. Code between fences is drawn
literally — a `*` in a shell glob is a glob, not the start of an italic.

`ui/transcript.rs` (`Details`) · Command: `/details`

### 6.10 Know when something happened
`/timestamps` puts the time on each message. Off by default — the time is what you want on
your way back to a conversation, and clutter while you are having it. Today's messages
show `14:32`; anything older says which day, because a transcript from last week whose
every line reads `14:32` answers the question wrongly rather than not at all.

**A message with no recorded time shows none.** A run always knew when it started, but a
prompt only knows if Ducky was there when it was sent: `Turn::at` records it for a turn
had here, and stays empty for one rebuilt from a provider's own store or written down
before Ducky kept the field. That is the same rule the model and the duration follow — a
restored turn claims nothing it was not told.

`ui/transcript.rs`, `session/mod.rs` (`Turn::at`) · Command: `/timestamps`

### 6.11 Find the right window among four of them
The terminal window is named after the directory — `ducky · ducky` — and says
`● ducky · codex` while a turn is running. Somebody running four Duckies needs to tell
them apart, and all four are Ducky; the bullet answers from the tab bar the same question
the desktop notification answers when it stops being true.

Sent as OSC 2, on the same best-effort terms as the notification and the clipboard: a
terminal that does not know it drops it. The title is borrowed with the terminal's own
title stack and handed back on exit, and re-asserted after a provider CLI has had the
screen and named the window after itself.

Ducky does not suspend. `Ctrl+Z` is undo — the main surface here is a text box, and inside
one that is what Ctrl+Z means. `Ctrl+O` and `Ctrl+X` hand the terminal over; `Ctrl+D`
leaves.

`ui/notify.rs` (`set_title`) · Keys: `Ctrl+Z` is undo, not suspend

Returning to the terminal window repaints the current input surface and restores
its caret without a keypress. Window focus never changes keyboard ownership: a
panel or provider-session selector stays selected, and the draft and its cursor
position are preserved. Focus reporting is enabled while Ducky owns the terminal,
released for native CLIs and editors, then restored on return. This depends on
the terminal supporting focus reports.

`ui/screen.rs`, `ui/mouse.rs`, `ui/mod.rs`, `ui/chat.rs` · `tests/e2e_focus.rs`

### 6.12 Change the palette without restarting
`/theme` flips between the dark and light appearance and the next frame is in it;
`/theme dark` or `/theme light` picks one. For this session only — `appearance` in
`config.toml` is the standing answer, as it is for `/use` and `/routing`.

There is no theme picker. With two appearances, one of which is the one you are looking
at, a list is a toggle wearing a dialog.

The appearance is **configured, never detected**. Asking a terminal for its background
colour works on some and quietly lies on others, and a palette that guesses wrong is worse
than one that was told — so Ducky never follows the terminal, and there is nothing to lock
it against.

`ui/theme.rs` (`Appearance`, `set_appearance`) · Command: `/theme`

### 6.13 Stop the interface moving
`/animations` holds the startup duck and spinner still and drops a running turn from ten repaints a second
to one. `animations = false` in `[interface]` makes that the standing answer.

Two people want this and neither is being fussy: a slow terminal — or a slow link — is
repainting a whole transcript at 10Hz to move one braille dot, and a screen reader
announces every one of those repaints.

Still means one glyph, not a blank: a running agent is still running, so what is dropped is
the movement rather than the meaning. The elapsed clock keeps counting either way, because
a clock is information. And the underlying 100ms tick never slows, whatever the setting —
it is also how `Esc` is heard mid-turn, and a cancel that takes a second to land is a
cancel you press twice.

`ui/mod.rs` (`spinner`, `repaint_every`) · Command: `/animations`

### 6.14 Get the conversation out
Drag over transcript text, then press Ctrl+C or use `/copy` to copy the selection.
Without a selection, `/copy` copies the marked message or the transcript. Local sessions
write to the desktop clipboard; SSH and terminal multiplexers use OSC 52 and report
only that the request was sent. Esc clears a selection without discarding the draft.

Command: `/copy` · `ui/clipboard.rs`

### 6.15 Be told a small thing, once
One-line reports — "Sent 42 lines to the clipboard", "Dropped …" — appear at the
bottom-right for four seconds and go. Three stack; the oldest is pushed off.

The line Ducky draws: a **toast** is for what would otherwise go unsaid; a **status card**
is for what needs reading. Anything carrying an error, a caveat, or an instruction stays a
card, because a message that vanishes in four seconds is one the user may never have seen.
This is also why the transcript no longer collects entries that are not part of the work.

`ui/toast.rs`

### 6.16 Be told when a long turn ends
A turn that ran longer than 15 seconds raises a terminal notification when it finishes or
fails. Cancelled turns say nothing — the user stopped that one themselves. Off with
`[interface] notify = false`.

`ui/notify.rs` · `config.rs`

### 6.17 Review what the agents changed
`/diff` opens a full-screen review of every file this conversation's turns changed: a file
tree on the left, the diff on the right. `n`/`p` move between files, `]`/`[` between
changes, `v` switches unified and side-by-side, `?` lists the rest, `esc` closes.

The changes come from what the providers reported, not from git — so what Ducky can show
depends on what each one says, and they do not say the same things. **Codex** hands over a
real unified diff, but only through the interactive transport the TUI uses; the same turn
under `ducky run` reports nothing. **Claude** hands over the fragment it replaced and
nothing about where it landed, so its hunks are drawn with no line-number gutter and
headed `@@ position not reported @@` rather than with numbers Ducky worked out for itself.
**Vibe**, **OpenCode** and **Cursor** report no edits to the viewer yet.

The remaining edit extraction needs recorded streams: guessing what a provider emits
when it edits a file fails silently rather than loudly. See
[capturing-provider-edits.md](capturing-provider-edits.md).

`ui/diff/` · `agent/event.rs` (`FileChange`) · Command: `/diff`

### 6.18 Work in a narrow terminal
The panel tracks the terminal rather than assuming a size, and key hints shorten with the
width instead of being cut off mid-word. 80 columns is a supported layout.

`ui/panel.rs`, `ui/composer.rs`

### 6.19 Configure it once
`ducky config --init` writes a `config.toml` holding each provider's non-interactive
command line, its declared `strengths`, the routing policy, and the approval policy.

CLI: `ducky config` · `config.rs`

---

## 7. Scripted use

### 7.1 Run one task, non-interactively
**As** someone wiring Ducky into a script or CI,
**I want** `ducky run "<task>" [--agent X] [--cwd P] [--yes] [--trust]`,
**so that** the same routing and review I get in the TUI is available headless.

Prints the session id, the provider that led, whether the work was integrated, and the
worktree path if one was kept. The lead's worktree is removed once its changes are applied
to the checkout, or when it changed nothing; one whose changes you declined stays, and the
run says where.

CLI: `ducky run` · `orchestrator.rs`

### 7.2 Find out why a provider will not run
**As** somebody whose turn just failed with "provider unavailable",
**I want** one command that checks the machine and tells me what to type,
**so that** I am not guessing at which of four CLIs is missing, old, or logged out.

`ducky doctor` reports each provider — installed, version, authenticated — and names the
command that fixes what is wrong. `ducky providers doctor` is the older spelling and still
works: it appears in Ducky's own messages, and breaking the command a message tells you to
run is a poor way to introduce a shorter one.

A provider that is simply not installed is **not an issue** — it is a choice. The report
counts problems, and "you do not use Vibe" is not a problem.

CLI: `ducky doctor` · `doctor.rs`, `provider/doctor.rs`

### 7.3 Where the settings live
`ducky config` prints the path; `ducky config --init` writes a default file there. It is the
one subcommand that works when the config is missing or unparseable — it never builds an
orchestrator, because the thing you run when your config is broken must not need your
config.

Every key has a default, so the file is optional and a partial one is fine. Every setting
is listed in [features.md](features.md#configuration).

CLI: `ducky config` · `config.rs`

---

## Not built

Stated plainly, so nobody has to go looking:

- **No direct paid API access.** Ducky invokes installed provider CLIs and rides the
  user's existing subscription. This is a deliberate product constraint, not a gap.
- **No second copy of your transcript.** History is read from the providers' own stores;
  Ducky's ledger (`store.rs`) records only the turns it ran, not their contents.
- **No quota Ducky can't honestly source.** Where a provider doesn't expose a limit, the
  UI says so rather than estimating and presenting it as fact.
- **Ducky never asks on a provider's behalf.** Every question in §3.2 and §3.3 is one the
  provider actually asked. Ducky does not invent approval prompts around a provider that
  did not request one, because a prompt Ducky could raise is a prompt Ducky could also
  answer, and then the guard is Ducky's rather than the provider's.

---

## Traceability

| Area | Modules |
|---|---|
| Running a provider | `provider/mod.rs` (`CommandAdapter`) — the only thing that spawns one |
| Provider wire formats | `transcode/{claude,codex,vibe}.rs` — the only place that should parse provider JSON |
| What a run *is* | `agent/event.rs` (`RunEvent`), `agent/tree.rs` (`AgentRun`) |
| Who runs it | `routing/mod.rs`, `routing/policy.rs` |
| May it run here | `trust/`, and `provider/approval.rs` for how much it may do |
| Asking the user mid-turn | `agent/interaction.rs` (vocabulary), `provider/interactive/` (`transport_for` is the only table of who can be asked), `ui/interaction.rs` (the dialog) |
| What it cost | `usage/` (observed vs. reported vs. estimated — three different things) |
| Past chats | `history/` — one reader per provider |
| Driving a turn | `orchestrator.rs` |
| The terminal | `ui/` — nothing below it knows the UI exists |

Architecture, layering rules, and known debt: **AGENTS.md**.
