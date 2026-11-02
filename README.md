<div align="center">

<img src="assets/ducky-demo.gif" width="900" alt="Ducky sends a question to Claude, keeps the follow-up there, and hands the whole conversation to Codex when Claude runs out of quota.">

# Ducky

**One mama duck for all your coding agents.**

Claude Code, Codex, Mistral Vibe, OpenCode and Cursor are the ducklings.<br>
Ducky is who they follow: one terminal, one conversation, and the subscriptions you already pay for.

[![CI](https://github.com/fdejean/ducky/actions/workflows/ci.yml/badge.svg)](https://github.com/fdejean/ducky/actions/workflows/ci.yml)
[![Line coverage](https://github.com/fdejean/ducky/raw/refs/heads/coverage/coverage.svg)](https://github.com/fdejean/ducky/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-fab283)](LICENSE)
![Built with Rust](https://img.shields.io/badge/built_with-Rust-fab283)
![Platform: Linux](https://img.shields.io/badge/platform-Linux-808080)

[Quick start](#quick-start) · [What it does](#what-it-does) · [Every command and key](docs/features.md) · [User stories](docs/user-stories.md)

</div>

## Why

You pay for more than one coding agent because each is good at something different, and
because each one runs out. So the afternoon goes to separate terminals and
half-conversations, and pasting context out of the one that just hit its limit into the
one that hasn't.

Ducky is a full-screen terminal interface in front of the agent CLIs you are already
logged into. You type a prompt. Ducky picks the agent, shows you what it is doing while
it does it, and keeps the conversation alive when a provider can't.

## What it does

- **Spends the subscriptions you already have.** Ducky drives the installed `claude`,
  `codex`, `vibe`, `opencode` and `cursor-agent` CLIs using their existing authentication. Ducky adds no direct paid API integration or telemetry: your prompts and
  your code only ever travel through the provider CLIs you already use.
- **Picks the agent for the task.** A prompt is classified — debugging, review,
  implementation, research — and matched against what each provider is good at. `/use`
  and `/model` lock a provider or an exact model whenever you disagree.
- **Routes around an empty tank.** Choose the policy: best fit, most headroom, or
  whichever window resets soonest. When a provider reports its limit mid-conversation,
  Ducky cools it down and hands the *whole conversation* to the next one. That is the
  GIF above.
- **Tells the truth about quota.** A bar is a percentage only when the provider reported
  one. Missing data reads `unknown`, never `0%`, and what Ducky observed locally is never
  dressed up as your subscription.
- **Gets a second opinion when it matters.** A risky task can get an independent reviewer
  from a second provider, labelled as such and kept out of the conversation.
- **Finds your chats wherever they started.** `/resume` restores a conversation from any
  provider's own store, including ones Ducky never saw. `/session` opens it in that
  provider's native CLI and brings you back.
- **Lets you take it back.** `/diff` reviews what a conversation changed. `/rewind` undoes
  a turn, and undoes the undo.

<p align="center">
  <img src="assets/providers.png" width="760" alt="The Providers tab: quota bars for Claude and Codex, and Vibe marked as reporting no live quota.">
  <br>
  <sub>Two providers reported a quota window and one did not, so the panel says exactly that.</sub>
</p>

## Quick start

Ducky needs Rust, and at least one of Claude Code, Codex, Mistral Vibe, OpenCode, or Cursor CLI installed and
logged in. Linux is the currently verified platform for builds and live provider sessions.

```sh
git clone https://github.com/fdejean/ducky && cd ducky
cargo install --locked --path . --force
ducky config --init    # write the default config
ducky doctor           # says what is wrong with the machine, and what to type to fix it
ducky                  # quack
```

Type a prompt and press Enter. `/` or `Ctrl+P` browses commands, `F1` lists every key, and
[docs/features.md](docs/features.md) is the full inventory: every command, key, flag and
setting.

If Ducky saves you one context paste, a ⭐ helps the next person find it.

## Tests and coverage

CI uses Rust 1.99.0 to check formatting and Clippy, runs the offline tests, and verifies the packaged
crate. It also measures line coverage with `cargo-llvm-cov`; live provider tests
remain ignored because they require authentication and spend quota. The coverage
badge updates after a successful CI run on `master`. Download that run's
`coverage-report` artifact to browse the HTML report.

## About the demo

The terminal in the GIF is Ducky's real interface, recorded frame by frame through its own
test harness. The providers are scripted, so no model was called and no quota was spent
making it; the ducks are drawn. [assets/demo](assets/demo) has the recorder, the scene, and
the commands that rebuild it.

The demo follows Claude Code and Codex through a turn, with Mistral Vibe and Cursor swimming behind; each duckling is drawn after its own CLI. The current build also supports OpenCode, which has no duckling yet. [AGENTS.md](AGENTS.md) describes the provider boundary.

---

The rest of this page is the manual.

## Interactive controls

Type `/` — or press `Ctrl+P` — to browse commands. Matching is fuzzy, so `/tsm` finds
`/timestamps`. Use Up/Down to select and Tab to complete.

The prompt box takes the editing keys you already know — word movement, kills, undo,
selection — and `/help` lists them. From an empty box, Up walks back through prompts
you've already sent. `Ctrl+X` opens the draft in `$VISUAL` when it wants a real editor.
Paste a wall of text and it folds into a chip you can see past; `Ctrl+T` shows it in full,
and what gets sent is the whole thing either way. Type `@` to name a file — `@srmn` finds
`src/main.rs` — and it lights up only once the file is really there, so a typo is yours to
catch rather than the agent's to report back.


In a local desktop terminal, **Ctrl+V** attaches a clipboard image as a visible draft chip,
with text as the fallback. Backspace removes the image; Ctrl+Z and Ctrl+Y undo and redo.
Images stay with stashed or queued drafts and saved conversations. Claude, Codex,
Vibe and OpenCode receive image inputs when their transport advertises image
support; unsupported versions report an error before sending the prompt. Clipboard reads are unavailable over SSH or inside tmux/screen;
use terminal text paste there. Private PNG attachments are stored beside Ducky's ledger.
Images over 5 MiB or the decoded-memory limit are rejected before a provider request.
Returning to the terminal window repaints the current input surface and restores its
caret, without switching keyboard focus away from a panel or provider-session selector.
See the [manual verification checklist](docs/ui-verification.md) for image, cursor and
layout checks.

```text
@                   Name a file; Tab completes it from the repo
Alt+Enter           Add a line without sending
Alt+←/→             Move a word at a time
Shift+←/→           Select (add Alt to select a word)
Ctrl+W              Delete the word behind the cursor
Ctrl+K / Ctrl+U     Delete to the end / start of the line
Ctrl+A / Ctrl+E     Jump to the start / end of the line
Ctrl+Z / Ctrl+Y     Undo / redo the prompt
Ctrl+X              Write the prompt in $VISUAL / $EDITOR
Ctrl+T              Show a large paste in full, or fold it back up
Ctrl+V              Paste a clipboard image or text into the draft
Ctrl+Q              Manage the messages queued behind a running turn
Up                  Recall a previous prompt, from an empty box
F1                  Every command and key
F2                  Cycle the effort: Frontier, Balanced, Fast
Alt+↑/↓             Jump to the previous / next message
Ctrl+↑/↓            Scroll the transcript one line
PgUp/PgDn           Scroll the transcript half a screen
Esc                 Dismiss suggestions or panels; otherwise stop the turn
Ctrl+C              Clear the composer; twice in a row, exit Ducky
Ctrl+D              Exit
```

```text
/status             Open the panel on session and routing state
/stats              Open the panel on all-time local activity
/usage              Open the panel on observed usage
/usage <provider>   Print locally observed requests/tokens/cost
/config             Open the panel on the loaded configuration
/use <name>         Lock a provider while retaining the model tier
/use auto           Restore automatic provider routing
/model <p>/<id>     Lock a concrete provider model
/model auto         Restore automatic model selection
/tier frontier      Maximum capability
/tier balanced      Quality/speed default
/tier fast          Lowest latency/quota pressure
/routing            Show the provider-selection policy and the quota behind it
/routing <strategy> smart | order | capability | quota-aware | preserve-quota
/routing order <p>  Try these providers in this order
/routing limit <n>  Skip a provider once it has used n% of its quota
/routing prefer|avoid <providers>
/routing reset      Restore the configured policy
/agents auto|off    Control adaptive reviewer sub-agents
/agents             Open the panel on agent activity
/review [mode]      Have a second provider check this work
/trust              Answer, or revise, whether you trust this directory
/resume [provider]  Restore a stored chat from any provider
/session [provider] Resume a Ducky chat in its provider CLI
/rewind             Take back what a turn did to your files, or put it back
/fork               Branch a new conversation from before a message
/rename <name>      Name this conversation something you'll recognise
/retry [provider]   Send the last prompt again, here or elsewhere
/stash              Park the draft; Ctrl+Q brings it back
/copy               Copy the transcript to the clipboard
/export [path]      Write the conversation to a file
/diff               Review what this conversation changed
/details            Expand thinking, sub-agents, protocol, or long code
/theme [dark|light] Switch between the dark and light appearance
/timestamps         Show when each message happened
/animations         Toggle startup, surface, and spinner animations
/new                Clear the conversation
/quit               Exit
```

## The panel

`/status`, `/stats`, `/usage`, `/agents`, and `/config` all open one interactive panel over the transcript. Every tab is reachable from any of them with Tab/Shift-Tab, including Providers:

```text
 Status   Stats   Providers   Usage   Agents   Config
```

| Key | Action |
| --- | --- |
| `←` `→` `Tab` `Shift-Tab` | Switch tab |
| `1`–`6` | Jump straight to a tab |
| `s`, `Shift-←/→` | Switch section on a tab that has sub-tabs, such as Config |
| `↑` `↓` `PgUp` `PgDn` `Home` `End` | Scroll; the panel reports how many lines are hidden above and below |
| `r` | Refresh provider status and quota |
| `Esc` `q` | Close |

Status shows the version, working directory, config path, version control, current routing selection, effort, session tokens, and the captured provider chat. Stats provides all-time local session, conversation, outcome, provider, token, and cost totals. Providers shows per-provider health with quota bars. Usage separates this Ducky session, locally observed requests, and provider-reported limits — observed usage is never labeled as subscription quota. Config is a read-only view of the loaded file, split into Routing, Policy, and Providers sections.

## Trusting a directory

Ducky asks whether you trust the selected workspace when it opens, before a provider request or native CLI starts. “No” is focused and **Don't ask again** is off. A declined workspace stays blocked until you change the answer with `/trust`. Restoring another directory or creating a new session worktree requires consent for that exact location too.

Trust includes reading files and loading the workspace's instructions, settings, hooks and tools. Once you approve, Ducky also forwards that consent when opening the provider CLI: Vibe receives its invocation-only `--trust` flag, Codex receives a scoped project trust override, and Claude's recognized workspace guard is confirmed automatically. Tool approval and sandbox modes remain unchanged; unrelated provider questions remain yours to answer.

Ducky remembers the answer in `~/.config/ducky/trust.toml` only when you tick **Don't ask again**. A native provider may independently remember its own consent for the folder or its Git repository, including other worktrees, even when Ducky's checkbox is off. The startup dialog explains that scope before you choose. Cursor’s `--trust` also persists workspace consent inside Cursor when used for a headless request; Ducky passes it only after you have vouched for that workspace. Ducky never writes directly to a provider's trust file. Older Ducky trust entries ask once again before enabling this native consent forwarding.

Provider-specific preflight still describes missing protection: Codex refuses an untracked directory without consent, and Vibe may otherwise ignore project instructions. Git can only restore files it already tracks.

## Resizing

Ducky redraws on every terminal resize rather than waiting for the next keystroke, including while a provider request is in flight. The panel, transcript, and composer are measured against the current terminal on each frame: the composer grows as input wraps and stops before it crowds out the transcript, the metadata and session rows drop out on a short terminal before anything can overlap, key hints shorten instead of being clipped, and a terminal too small for the panel gets a message instead of a broken frame. A resize also reaches the prewarmed provider pseudo-terminal, so an attached session opens at the correct size.

The conversation uses a transcript-first layout with a single bordered composer. Its empty state gets a small ASCII Ducky welcome; it scrolls away with the conversation rather than becoming a persistent header. Compact lines beneath the composer show the active provider/model, effort tier, session input/output tokens, and the selected provider's remaining quota. Vibe is labeled as context remaining because its available percentage is a session-context metric, not subscription quota.

An answer is written into the transcript as the agent produces it, not after the provider exits. While a request is running, Ducky animates routing inside the answer area, and each agent then narrates itself: its prose as it arrives, its tool calls as they start and finish, and its elapsed time and tokens when it is done. Press `Esc` to dismiss suggestions or an open inspection surface; otherwise it cancels the active provider process: `Ctrl-C` clears the
composer, a second consecutive `Ctrl-C` within two seconds cancels and exits,
and `Ctrl-D` cancels and exits. Typing another key disarms the double-press exit.

While a turn runs, Up/Down, Ctrl+Up/Down, Alt+Up/Down and PgUp/PgDn still navigate the transcript. Manual scrolling stays put when the turn finishes. `/` and Ctrl+P open command completion; Tab accepts it. Inspection commands such as `/agents`, `/status`, and `/details` run immediately, and Esc dismisses suggestions or closes an open panel before it cancels a turn. Dismissing suggestions keeps the draft; editing it or pressing Ctrl+P reopens them. Messages and commands that replace the conversation or hand off the terminal wait in the queue.

Shift+Tab during a turn stops the current request and continues the task under the selected approval mode. This applies the provider's sandbox and permission policy together with the planning instructions. Work already performed remains on disk, and Ducky carries the interrupted session forward when the provider reports its session id.

An agent that delegates to a sub-agent shows it nested where it was spawned, with the task it was given and the model running it. The sub-agent stays open and streaming while it works, then folds down to one summary line—its tool count, tokens, and duration—so a long run stays readable. `/details thinking` expands completed sub-agents and their reasoning; `/details` expands all details. Ducky's own reviewer is drawn the same way, because it is the same thing: an agent Ducky started.

Interactive provider cancellation stops the request's Unix process group, including tool subprocesses. A reviewer failure preserves the completed primary answer and appears as a failed review. Quota handover carries partial work from the interrupted attempt; returning from a native CLI synchronizes repeated messages in order and resolves an exact captured session even when it is older than the recent-chat picker.

## Restoring a chat

`/resume` restores a past conversation into Ducky, from any provider, whether or not Ducky started it. Every supported CLI keeps its own conversations on disk, so the picker reads those stores directly instead of a separate Ducky copy: a chat you had in plain `claude`, `codex`, or `vibe` is restorable here, and a chat you restore stays the same conversation for the provider.

The picker opens over the transcript and lists chats across all directories, newest first. Type to filter by title, provider, directory, or ID; `Ctrl-A` toggles between the current directory and every directory; `↑/↓` selects; `Enter` restores; `Esc` closes. `/resume <provider>` lists one provider's chats.

New sessions create a persistent Git worktree from the repository's default branch, once you have answered the workspace question — nothing is written into a repository you have not vouched for, and the answer you give for the directory covers the worktrees Ducky makes from it. Uncommitted edits stay in the original checkout. Set `interface.worktree_base = "current"` to start from the branch Ducky was started on instead. Use `ducky --no-worktree` to work in the original directory. Resuming a session offers its saved worktree or the original checkout. On exit, Ducky prints `ducky --resume <session-id>` so you can return to it. A session you opened and closed without saying anything leaves nothing behind: its worktree and branch are removed, provided nothing was changed in them by hand, and it is not offered for resumption. If Git or a branch is unavailable, Ducky explains why it is using the original directory.

Restoring replaces the transcript with the stored conversation and pins the next prompt to that chat, which the provider then continues with its own context — Ducky does not replay the transcript as text. The restored chat also joins the session strip, so `Enter` on it opens the same conversation in the provider's interactive CLI.

Only what the two parties said is restored. Tool calls, tool results, sub-agent sidechains, and locally handled slash commands are left out, and a restored answer is not labeled with a model, because the provider stores do not record which model wrote each turn. A very long chat restores its most recent turns and says so; the provider still holds the whole conversation.

Continuing a restored chat from the composer works with Claude Code, Codex, Mistral Vibe, and OpenCode.

## Native provider sessions

After Ducky receives an answer, it captures that CLI's native session/thread ID and adds the actual conversation as a dot beneath the composer. Press Down at the bottom of the transcript to focus the strip, Left/Right to choose a completed chat, and Enter to resume that exact conversation in the provider's interactive CLI. This does not discard a draft: typing returns to the composer and keeps the same keystroke. `/session <provider>` resumes the latest matching chat and `Ctrl-O` resumes the latest chat overall. Ducky clears its frame before handing over input and reserves a bottom row showing how to return. When you return — by detaching or exiting — Ducky reloads that exact provider session and appends its new messages to the transcript before repainting. On exit, Ducky paints its complete frame over the provider inside a synchronized terminal update without exposing the shell or a blank clear.

`Ctrl-B` returns to Ducky **without ending the session**. Quitting the provider CLI itself (its own `Ctrl-C` twice, `/exit`, and so on) closes the agent as usual; the detach key instead steps back to Ducky and leaves the provider process running. `Ctrl-C` is passed straight through so it still interrupts the provider's own work. A detached session reads as `detached` in the session strip and re-attaches with Enter, replaying whatever it printed while you were away. Sending a new Ducky prompt closes that CLI process before resuming the same conversation, releasing its writer lock. Switching conversations (`/new`, `/resume`) ends a detached session, as it belongs to the chat you left.

Exact-ID handoff is supported for Claude Code, Codex, Mistral Vibe, and OpenCode. OpenCode runs in standalone mode and resumes the same native session ID.

Provider resume capability is probed in the background. Selecting and entering a session never waits for a version or help command. Ducky keeps its current screen visible during native CLI initialization; the provider replaces it on its first render, so the underlying shell does not flash between the two interfaces.

For Claude, Ducky also prewarms the latest completed conversation in a hidden pseudo-terminal. The session strip shows `warming` until Claude has rendered and `ready` afterward. Enter then attaches to that existing process and replays its buffered screen atomically, avoiding Claude's normal cold-start delay. Ducky keeps at most one prewarmed process, terminates it when another task starts or `/new` is used, and never sends it a model prompt.

The PTY bridge contains the provider's alternate-screen enter/leave controls so Claude cannot reveal the underlying shell during shutdown. Once the provider exits, Ducky drains only the final output already in flight and repaints immediately rather than waiting for PTY descendants to close.

Model tiers currently map to replaceable provider suggestions:

| Tier | Claude | Codex | Mistral Vibe | OpenCode | Cursor |
|---|---|---|---|---|---|
| Frontier | Opus | GPT-6 Astra | Medium 3.5 | `openai/gpt-6-astra` | `claude-opus-5-5[context=300k,effort=medium,fast=false]` |
| Balanced | Sonnet | GPT-6.1 Sol | Medium 3.5 | `openai/gpt-6.1-sol` | `composer-2.5` |
| Fast | Haiku | GPT-6 Luna | Devstral Small | `openai/gpt-6-luna` | `composer-2.5[fast=true]` |

Availability depends on the installed CLI, subscription, region, and rollout. Direct `/model` selection accepts newer provider model IDs before Ducky's catalog is updated.

Older Ducky configs gain the OpenCode default automatically; an explicit disabled or customized OpenCode entry is preserved.

OpenCode 2.x is supported (verified with [2.0.26](https://github.com/anomalyco/opencode/tree/v2.0.26/packages/cli/src/acp)). `/use opencode` locks it, and `/model opencode/openai/gpt-6.1-sol` selects an exact provider-qualified model. Authenticate through OpenCode itself; Ducky reuses that account and does not import credentials. These suggestions do not prove account access. OpenCode can use the same OpenAI account as Codex, so the two CLIs are not necessarily separate quota pools. OpenCode’s existing native saved tool permissions still apply in Ask mode. Ducky never chooses OpenCode’s permanent “Always allow” response; its approval dialog offers allow once or reject.

Cursor CLI is supported through [ACP](https://prod.cursor.com/docs/cli/acp) (verified with `2026.10.01-e373342`). Authenticate using `cursor-agent login`, then select `/use cursor` or `/model cursor/composer-2.5`. Ducky uses that existing login; it does not start a browser login flow during a turn. Cursor models are suggestions, checked against the installed CLI, and account access can vary. Cursor ACP chats resume inside Ducky. Native CLI takeover is unavailable because Cursor stores ACP and native chats separately; Ducky reports that limitation rather than opening an unrelated chat. Cursor’s native `ask` mode is read-only Q&A; Ducky’s Ask approval setting uses Cursor’s editable Agent mode with its ordinary permission prompts. Ducky never selects Cursor’s permanent “Allow always” response.

These defaults were checked on October 9, 2026 against the [official Codex model recommendations](https://learn.chatgpt.com/docs/models) and the installed CLI's model list. Claude's `opus`, `sonnet`, and `haiku` aliases follow the [current Claude Code versions](https://code.claude.com/docs/en/model-config). Vibe uses configured aliases (`mistral-medium-3.5` and `devstral-small`), rather than substituting [Mistral API model IDs](https://docs.mistral.ai/vibe/code/cli/configuration).

## Routing policy

Automatic provider choice is governed by a policy you define, so Ducky can spend
the subscription you want it to spend. The policy applies only when routing is
automatic: a `/use` or `/model` lock always wins.

```toml
[routing.provider_policy]
strategy = "smart"              # smart | order | capability | quota-aware | preserve-quota
max_quota_used_percent = 95.0   # skip a provider at or above this usage
allow_over_limit_fallback = true # when all are over it, use the least-used one
unknown_quota = "cautious"      # cautious | optimistic | avoid
prefer = ["codex", "claude"]    # favour these, most preferred first
order = ["claude", "codex"]     # the sequence `strategy = "order"` follows
avoid = []                      # never route here automatically
require_tier_model = true       # skip a provider with no model for the tier

[routing.provider_policy.tier_providers]
frontier = ["claude", "codex"]  # only these may serve the Frontier tier
```

`smart` is the default. It spends the quota window that resets soonest, so a
subscription about to refill is used before one with hours left, and task fit
only breaks a tie. A provider that reports no reset time is ranked by
`unknown_quota`. `order` ignores that and tries the providers in `order`, first
to last; anyone left off the list is tried only after it. `capability` picks
the best task match and uses quota only to exclude a provider over the limit.
`quota-aware` weighs task fit and remaining quota together. `preserve-quota`
always spends from the provider with the most headroom. (`closest-reset` is the
older name for `smart`. `always-least`, `focus-one`, and `closest` are accepted
as aliases.)

Only provider-reported account windows steer routing, taken from the same
refresh the providers panel draws. Vibe's session-context percentage is not
subscription quota and is ignored here. A provider that reports nothing is
`unknown`: by default it ranks below any provider with measured headroom, since
treating "no data" as "plenty left" would hand every decision to the CLIs that
publish no numbers. `optimistic` ranks it as untouched instead, and `avoid`
skips it whenever another provider does report.

`/routing` prints the policy in force, the quota percentage per provider, and
adjusts it for the session; `config.toml` remains the default.

## Usage dashboard

The status page refreshes provider-specific usage in the background and lists each provider as a compact block: a health line, then one short bar per reported quota window. Every bar names the limit it measures, so unlike windows are never treated as interchangeable. A window without a provider-reported percentage shows an empty bar and `—`, never `0%`. Press `r` to refresh, Up/Down to scroll, `Tab` to switch to the agents view, and `Esc` to return to the chat.

- Claude uses the OAuth usage service behind `/usage` for current-session and weekly limits.
- Codex uses app-server `account/rateLimits/read`.
- Vibe uses ACP `usage_update` during a session and persisted `/status` statistics for latest-session context usage.
- Cursor subscription quota stays `unknown`; `/usage` reports only activity Ducky observed.
- OpenCode subscription quota stays `unknown`: Ducky has no account-level quota surface for it. `/usage` still shows observed activity.

`/usage` separately reports requests and tokens observed through Ducky. Percentages from incompatible provider windows are never averaged into a misleading global percentage.

## Scripted workflows

```sh
ducky run "Implement pagination and add tests"
ducky run --agent claude "Review authentication"
ducky --yes run "Fix the parser bug"
ducky --yes run --trust "Fix the parser bug"   # a directory a provider needs vouched for
ducky providers doctor
```

`ducky run` works in an isolated Git worktree, with adaptive review and central integration
approval. `--yes` answers Ducky's own two questions — launch, and apply the changes. It does
not answer a provider's trust question: that is `--trust`, which waives Codex's git guard for
the run and passes Vibe and Cursor their `--trust` (Cursor remembers it). Without `--trust`
the question is asked on the terminal, and a run with no terminal to answer on declines.
The lead's worktree is removed once its changes are applied, or when it made none; a
worktree whose changes you declined stays, and the run prints where.

## Taking a turn back

`/rewind` undoes what a turn did to your files; `/rewind` again puts it back. It reverses
only that turn — what you wrote afterwards is yours, and where the two are close enough to
be ambiguous it refuses and moves nothing rather than choosing between you.

It asks git, not the transcript. Ducky records what each provider *said* it changed, which
is enough to draw a diff and not enough to act on: an edit that failed to apply is still an
edit the provider announced. So a checkpoint is taken before each turn with
`git stash create` — which touches neither your working tree, your index, nor your stash
stack — and the rewind is `git apply -R` of the difference. A file the turn *created* is
reported and left: git cannot see an untracked file, and deleting one is the only part of
this that could not be undone again.

In a directory git does not track there is nothing to rewind, which is exactly what
`/trust` warns about before a provider edits anything.

## Reviewing changes

`/diff` opens a full-screen review of every file this conversation's turns changed: a file
tree on the left, the diff on the right.

```text
n / p     Next / previous file        v    Unified or side-by-side
] / [     Next / previous change      w    Wrap long lines
tab       Tree or diff                s    Every file as one patch
← / →     Collapse / expand           E    Expand everything
b         Show or hide the tree       ?    All of the above · esc closes
```

What the viewer can show depends on what each provider reports about its own edits, and
they do not report the same things:

| Provider | What it reports | What you see |
| --- | --- | --- |
| Claude | The fragment it replaced, and its replacement | The change, with no line numbers — it never says where the fragment landed |
| Codex, in the TUI | A real unified diff | Full diffs, with line numbers |
| Codex, under `ducky run` | Nothing yet | Its changes do not appear |
| Vibe | Nothing yet | Its changes do not appear |
| OpenCode | Nothing yet | Its changes do not appear |
| Cursor | Nothing yet | Its changes do not appear |

Where a provider did not say where a change landed, Ducky draws no line-number gutter and
heads the hunk `@@ position not reported @@` rather than working the numbers out for
itself: a wrong line number is read as a fact.

The blanks are not oversights: a provider's edit format cannot be read until somebody has
seen one, and writing a parser from a vendor's documentation is how you get a diff that is
plausible and wrong. Codex appears twice because a provider is not one format — which one
a turn uses depends on how it was run. See
[docs/capturing-provider-edits.md](docs/capturing-provider-edits.md).

## Theme

Every colour in the interface comes from `src/ui/theme.rs`, named by the role it
plays rather than by its hue — `text_muted`, `border_active`, `primary`. Views
never name a colour directly, and the sixteen ANSI colours go unused: they are
whatever the user's terminal says they are, which is the control a palette needs
to keep.

Ducky draws dark by default. For a light terminal, in `config.toml`:

```toml
[interface]
appearance = "light"   # or "dark"
notify = true          # raise a terminal notification when a long turn ends
```

`notify` asks the terminal to do it, with OSC 9, so it still reaches you when
Ducky is running over SSH. Turns under 15 seconds pass without one — you were
still watching. Terminals that don't know the escape drop it silently; the same
is true of `/copy`, which offers the transcript over OSC 52.

The dark and light palettes copy [OpenCode's default TUI theme](https://github.com/anomalyco/opencode/blob/388406238bd5ca15564a762840a2362c3a45bd9c/packages/tui/src/theme/assets/opencode.json)
exactly for shared tokens, including peach accents in dark mode and blue accents
in light mode. Ducky paints the entire terminal background and uses separate
composer and panel surfaces. The pinned source and MIT license are recorded in
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). Provider labels and activity
graphs use additional roles derived from that palette.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
cargo package --locked
```

Tests never invoke external models or consume subscription quota. CI runs these
checks on stable Rust and also tests the packaged source with `--all-features`,
which enables the UI harness after Cargo removes its self dev-dependency.

For a release, run the checks from a clean checkout, then install that checkout
with `cargo install --locked --path . --force`. Run `ducky doctor` after installing
and authenticate the provider CLIs you intend to use. Packaging creates
`target/package/ducky-cli-<version>.crate`; it does not publish it. The project is
[MIT licensed](LICENSE), with upstream theme attribution in
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

The supported provider config keys are `claude`, `codex`, `mistral`, `opencode`, and `cursor`. Remove retired provider sections from existing config files; unknown provider keys are rejected. Use `/tier fast` to choose speed, rather than adding `fast` to a provider’s task strengths.

`ducky providers doctor` checks every configured CLI version against Ducky's
supported minimum and consults its public release registry for an available newer
version. It never installs or updates anything; unavailable release data is
reported as `could not check`.
