# Ducky

Ducky is a full-screen coding-agent interface over subscription-backed Claude Code, Codex, Gemini CLI, and Mistral Vibe.

```sh
cargo install --path . --force
ducky config --init
ducky
```

## Interactive controls

Type `/` to open command completion. Use Up/Down to select and Tab to complete.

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
/routing <strategy> capability | quota-aware | preserve-quota | closest-reset
/routing limit <n>  Skip a provider once it has used n% of its quota
/routing prefer|avoid <providers>
/routing reset      Restore the configured policy
/agents auto|off    Control adaptive reviewer sub-agents
/agents             Open the panel on agent activity
/trust              Answer, or revise, whether you trust this directory
/resume [provider]  Restore a stored chat from any provider
/session [provider] Resume a Ducky chat in its provider CLI
/details            Toggle raw provider events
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

Some providers will not work properly in a directory nobody has vouched for. Codex refuses to edit one that git does not track at all, because nothing it changed there could be undone. Vibe runs, but ignores the project's `AGENTS.md`, so the agent silently works without your instructions. Claude and Gemini have no such requirement.

Rather than letting either surface as a failed request, Ducky asks — before it spends anything:

```text
┌─ Trust this directory? ───────────────────────────────────────┐
│ Codex will not edit files here at all, because git does not   │
│ track this directory and nothing it changed could be undone.  │
│                                                               │
│   /home/you/project                                           │
│                                                               │
│ Trusting lets providers work here normally. Their edits still │
│ cannot be undone by git, so trust a directory you would not   │
│ mind an agent changing.                                       │
│                                                               │
│ [ ] Don't ask again for this directory                        │
│                                                               │
│  Yes, trust it    No                                          │
│ ←/→ choose · Space toggles · Enter confirms · y/n · Esc       │
└───────────────────────────────────────────────────────────────┘
```

Answering sends the prompt the question interrupted; you never retype it. "No" starts focused, so a reflex Enter cannot trust a directory by accident.

An answer applies for the session. It is written to `~/.config/ducky/trust.toml` only if you tick **Don't ask again** — "yes, just this once" never quietly becomes "yes, forever". This is the same split Vibe draws between its own `trusted_folders.toml` and its `--trust` flag. `/trust` asks the question again whenever you want to give or revise an answer, and Status always shows where the working directory stands.

Trust is Ducky's, and it is only ever passed on: a trusted directory sends `--skip-git-repo-check` to Codex and `--trust` to Vibe, each for that invocation only. Ducky never writes to a provider's own trust file.

## Resizing

Ducky redraws on every terminal resize rather than waiting for the next keystroke, including while a provider request is in flight. The panel, transcript, and composer are measured against the current terminal on each frame: the composer grows as input wraps and stops before it crowds out the transcript, the metadata and session rows drop out on a short terminal before anything can overlap, key hints shorten instead of being clipped, and a terminal too small for the panel gets a message instead of a broken frame. A resize also reaches the prewarmed provider pseudo-terminal, so an attached session opens at the correct size.

The conversation uses a transcript-first layout with a single bordered composer. Its empty state gets a small ASCII Ducky welcome; it scrolls away with the conversation rather than becoming a persistent header. Compact lines beneath the composer show the active provider/model, effort tier, session input/output tokens, and the selected provider's remaining quota. Vibe is labeled as context remaining because its available percentage is a session-context metric, not subscription quota.

An answer is written into the transcript as the agent produces it, not after the provider exits. While a request is running, Ducky animates routing inside the answer area, and each agent then narrates itself: its prose as it arrives, its tool calls as they start and finish, and its elapsed time and tokens when it is done. Press `Esc` to cancel the active provider process. `Ctrl-C` cancels and exits.

An agent that delegates to a sub-agent shows it nested where it was spawned, with the task it was given and the model running it. The sub-agent stays open and streaming while it works, then folds down to one summary line—its tool count, tokens, and duration—so a long run stays readable. `/details` reveals the reasoning behind an answer. Ducky's own reviewer is drawn the same way, because it is the same thing: an agent Ducky started.

## Restoring a chat

`/resume` restores a past conversation into Ducky, from any provider, whether or not Ducky started it. Every supported CLI keeps its own conversations on disk, so the picker reads those stores directly instead of a separate Ducky copy: a chat you had in plain `claude`, `codex`, `gemini`, or `vibe` is restorable here, and a chat you restore stays the same conversation for the provider.

The picker opens over the transcript and lists the chats recorded for the current directory, newest first. Type to filter by title, provider, directory, or ID; `Ctrl-A` widens the search to every directory; `↑/↓` selects; `Enter` restores; `Esc` closes. `/resume <provider>` lists one provider's chats.

Restoring replaces the transcript with the stored conversation and pins the next prompt to that chat, which the provider then continues with its own context — Ducky does not replay the transcript as text. The restored chat also joins the session strip, so `Enter` on it opens the same conversation in the provider's interactive CLI.

Only what the two parties said is restored. Tool calls, tool results, sub-agent sidechains, and locally handled slash commands are left out, and a restored answer is not labeled with a model, because the provider stores do not record which model wrote each turn. A very long chat restores its most recent turns and says so; the provider still holds the whole conversation.

Continuing a restored chat from the composer works with Claude Code, Codex, and Mistral Vibe. Gemini CLI 0.11.0 has no exact `--resume`, so its chats restore read-only: Ducky says the next prompt would start a new conversation rather than quietly starting one, and offers the native-CLI handoff instead.

## Native provider sessions

After Ducky receives an answer, it captures that CLI's native session/thread ID and adds the actual conversation as a dot beneath the composer. Press Down at the bottom of the transcript to focus the strip, Left/Right to choose a completed chat, and Enter to resume that exact conversation in the provider's interactive CLI. This does not discard a draft: typing returns to the composer and keeps the same keystroke. `/session <provider>` resumes the latest matching chat and `Ctrl-O` resumes the latest chat overall. Ducky stops rendering while the native CLI owns input, but keeps its screen visible until the provider's first render. When you return — by detaching or exiting — Ducky reloads that exact provider session and appends its new messages to the transcript before repainting. On exit, Ducky paints its complete frame over the provider inside a synchronized terminal update without exposing the shell or a blank clear.

`Ctrl-B` returns to Ducky **without ending the session**. Quitting the provider CLI itself (its own `Ctrl-C` twice, `/exit`, and so on) closes the agent as usual; the detach key instead steps back to Ducky and leaves the provider process running. `Ctrl-C` is passed straight through so it still interrupts the provider's own work. A detached session reads as `detached` in the session strip, survives sending further Ducky messages, and re-attaches with Enter — replaying whatever it printed while you were away. Switching conversations (`/new`, `/resume`) ends a detached session, as it belongs to the chat you left.

Exact-ID handoff is supported for Claude Code, Codex, and Mistral Vibe. Current Gemini CLI versions also accept an exact ID through `--resume`; Ducky checks the installed CLI before handoff because older releases, including 0.11.0, do not expose that option. An unsupported installation gets an upgrade message instead of opening an unrelated conversation.

Provider resume capability is probed in the background. Selecting and entering a session never waits for a version or help command. Ducky keeps its current screen visible during native CLI initialization; the provider replaces it on its first render, so the underlying shell does not flash between the two interfaces.

For Claude, Ducky also prewarms the latest completed conversation in a hidden pseudo-terminal. The session strip shows `warming` until Claude has rendered and `ready` afterward. Enter then attaches to that existing process and replays its buffered screen atomically, avoiding Claude's normal cold-start delay. Ducky keeps at most one prewarmed process, terminates it when another task starts or `/new` is used, and never sends it a model prompt.

The PTY bridge contains the provider's alternate-screen enter/leave controls so Claude cannot reveal the underlying shell during shutdown. Once the provider exits, Ducky drains only the final output already in flight and repaints immediately rather than waiting for PTY descendants to close.

Model tiers currently map to replaceable provider suggestions:

| Tier | Claude | Codex | Gemini | Mistral Vibe |
|---|---|---|---|---|
| Frontier | Opus | GPT-5.6 Sol | Pro | Medium |
| Balanced | Sonnet | GPT-5.6 Terra | Flash | Medium |
| Fast | Haiku | GPT-5.6 Luna | Flash Lite | Devstral Small |

Availability depends on the installed CLI, subscription, region, and rollout. Direct `/model` selection accepts newer provider model IDs before Ducky's catalog is updated.

## Routing policy

Automatic provider choice is governed by a policy you define, so Ducky can spend
the subscription you want it to spend. The policy applies only when routing is
automatic: a `/provider` or `/model` lock always wins.

```toml
[routing.provider_policy]
strategy = "quota-aware"        # capability | quota-aware | preserve-quota | closest-reset
max_quota_used_percent = 95.0   # skip a provider at or above this usage
allow_over_limit_fallback = true # when all are over it, use the least-used one
unknown_quota = "cautious"      # cautious | optimistic | avoid
prefer = ["codex", "claude"]    # favour these, most preferred first
avoid = []                      # never route here automatically
require_tier_model = true       # skip a provider with no model for the tier

[routing.provider_policy.tier_providers]
frontier = ["claude", "codex"]  # only these may serve the Frontier tier
```

`capability` picks the best task match and uses quota only to exclude a provider
over the limit — it focuses on one provider and only switches when that one is
full. `quota-aware` weighs task fit and remaining quota together.
`preserve-quota` always spends from the provider with the most headroom, using
task fit only to break ties. `closest-reset` instead focuses on whichever
provider's quota window resets soonest, burning down the window that is about to
refill anyway; it falls back to `unknown_quota` handling for a provider that
reports no reset time. (`always-least`, `focus-one`, and `closest` are accepted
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
- Gemini uses Code Assist `retrieveUserQuota` and reports model-bucket usage/reset times.
- Vibe uses ACP `usage_update` during a session and persisted `/status` statistics for latest-session context usage.

`/usage` separately reports requests and tokens observed through Ducky. Percentages from incompatible provider windows are never averaged into a misleading global percentage.

## Scripted workflows

```sh
ducky run "Implement pagination and add tests"
ducky run --agent claude "Review authentication"
ducky --yes run "Fix the parser bug"
ducky providers doctor
```

`ducky run` retains isolated Git worktrees, adaptive review, and central integration approval.

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

Tests never invoke external models or consume subscription quota.

`ducky providers doctor` checks every configured CLI version against Ducky's
supported minimum and consults its public release registry for an available newer
version. It never installs or updates anything; unavailable release data is
reported as `could not check`.
