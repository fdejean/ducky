# Ducky — every feature

**The inventory.** Everything Ducky does, listed once, in the terms you type it.

Ducky has four documents and they answer four different questions. This one answers
*"what is there?"* — exhaustively and tersely.

| Document | Answers |
|---|---|
| **features.md** (this) | What is there — every command, key, flag and setting |
| [user-stories.md](user-stories.md) | Why it is there, and how it feels to use |
| [ui-gaps.md](ui-gaps.md) | What is *not* there, and whether it should be |
| [AGENTS.md](../AGENTS.md) | How it is built |

**The two big tables are checked against the code.** `the_features_doc_lists_every_command`
and `..._every_key` in `ui/command.rs` compare the tables below against `COMMANDS` and
`KEYS` — in both directions. A command added without a row here fails the build, and so
does a row here for a command that no longer exists. This document cannot silently rot,
which is the only way an inventory is worth having: the *planning* document was wrong about
Ducky six times before anybody checked.

The command line, the configuration and the provider matrix are hand-kept. They change
rarely; the two above changed thirty times in a week.

---

## The command line

`ducky` with no subcommand opens the interface. Everything else is scripted use.

| Command | Does |
|---|---|
| `ducky` | Open the interface in the current directory |
| `ducky <PATH>` | Open the interface in `PATH` |
| `ducky --resume <SESSION_ID>` | Resume a saved Ducky conversation and choose its checkout |
| `ducky run <task>` | Run one task headless, with the same routing and review |
| `ducky status` | Print provider status and quota |
| `ducky doctor` | What is wrong with this machine, and what to type to fix it |
| `ducky providers doctor` | The same check. The older spelling, kept working |
| `ducky config` | Print the config path |
| `ducky config --init` | Write a default config and print where |

| Flag | On | Does |
|---|---|---|
| `--no-worktree` | interactive | Keep new sessions in the original directory |
| `--resume <SESSION_ID>` | interactive | Restore the conversation, including provider sessions and settings |
| `--yes` | any | Approve Ducky's own launch and integration prompts without asking. Not a provider's trust question |
| `--agent <provider>` | `run` | Lead with this provider instead of routing |
| `--cwd <path>` | `run` | Where to run it (default `.`) |
| `--trust` | `run` | Vouch for the directory for a provider that needs it: Codex's git guard is waived for the run, Vibe and Cursor are passed `--trust` (Cursor remembers it). Without it the question is asked on the terminal, and a run with no terminal declines |
| `--version`, `--help` | any | As usual |

`ducky run` prints the session id, the provider that led, whether the work was integrated,
and the worktree path if it kept one: a lead worktree whose changes were applied, or that
changed nothing, is removed; one whose changes were declined stays, and the run says where.

---

Interactive sessions create a persistent Git worktree by default, starting from the
repository's default branch — after the workspace question is answered, never before, and
the answer for the directory covers the worktrees made from it. Uncommitted edits remain in
the original checkout. Set `interface.worktree_base` to `current` to start from the branch
Ducky was started on. Without Git or that branch, Ducky explains why it is using the
original directory. `/new` creates another checkout. A session closed with nothing said in
it takes its worktree and branch with it, unless something in the checkout was changed by
hand.
`/resume` lists sessions across all directories and asks whether to continue in the saved
worktree or original checkout. Missing worktrees can be resumed in the original checkout.
On exit Ducky prints `ducky --resume <SESSION_ID>` for a saved conversation.

## Slash commands

Type `/` or press `Ctrl+P`. Matching is fuzzy: `/tsm` finds `/timestamps`. `Tab` completes
the command *and its argument*, from the real enum — so a completion can never offer
something the parser would reject. Typing `/model` opens the model choices immediately;
`Enter` or a click on a model applies that choice, while `Tab` fills it for editing.
Clicking other completions fills the draft. The mouse wheel moves through an open
completion list or scrolls the transcript when outside the list. Hold Shift for native
terminal text selection in terminals that support it.

### Who runs the turn

| Command | Does |
|---|---|
| `/use` | Choose auto or one provider |
| `/model` | Choose auto or a concrete model |
| `/tier` | Choose Frontier, Balanced, or Fast |
| `/routing` | Set the quota policy for automatic provider choice |
| `/agents` | Enable, disable, or inspect sub-agents |
| `/review` | Have a second provider check this work |
| `/retry` | Send the last prompt again, here or elsewhere |

### The conversation

| Command | Does |
|---|---|
| `/new` | Start a new conversation |
| `/rewind` | Take back what a turn did to your files, or put it back |
| `/fork` | Branch a new conversation from before a message |
| `/rename` | Name this conversation something you'll recognise |
| `/resume` | Restore a past chat from any provider |
| `/session` | Resume this chat in its provider CLI |
| `/stash` | Park the draft; Ctrl+Q brings it back |

### Getting things out

| Command | Does |
|---|---|
| `/copy` | Copy selected text, the marked message, or the transcript |
| `/export` | Write the conversation to a file |
| `/diff` | Review what this conversation changed |

### What you can see

| Command | Does |
|---|---|
| `/status` | Open the session and provider panel |
| `/stats` | Open all-time local activity statistics |
| `/usage` | Open the panel on observed usage |
| `/config` | Open the panel on configuration |
| `/details` | Unfold an agent's thinking, the protocol, or long code |
| `/timestamps` | Show when each message happened |
| `/theme` | Switch between the dark and light appearance |
| `/animations` | Toggle startup, surface, and spinner animations |

### The rest

| Command | Does |
|---|---|
| `/trust` | Allow providers to edit this directory without git |
| `/help` | Show commands and keys |
| `/quit` | Exit Ducky |

**Aliases**, which are not in the table above because they are spellings rather than
features: `/exit` and `/q` for `/quit`; `/clear` for `/new`; `/keys` and `/?` for `/help`;
`/times` for `/timestamps`.

---

## Keys

| Key | Does |
|---|---|
| `Shift+Tab` | Cycle how much a turn may do without asking |
| `F2` | Cycle the effort: Frontier, Balanced, Fast |
| `F3` | Focus provider sessions, preserving the draft |
| `Tab` | Complete the command or file being typed |
| `@` | Name a file in the prompt, and see that it is really there |
| `F1` | Show this list |
| `Ctrl+P` | Browse every command, from an empty composer |
| `Ctrl+O` | Open the latest chat in its provider CLI |
| `Mouse drag` | Select transcript text; Ctrl+C copies, Esc clears |
| `Ctrl+X` | Write the prompt in $VISUAL / $EDITOR |
| `Ctrl+Q` | Manage the messages queued behind a running turn |
| `Alt+Enter` | Add a line to the prompt without sending it |
| `Alt+←/→` | Move the cursor a word at a time |
| `Shift+←/→` | Select; add Alt to select a word at a time |
| `Ctrl+W` | Delete the word before the cursor |
| `Ctrl+K / Ctrl+U` | Delete to the end / start of the line |
| `Ctrl+A / Ctrl+E` | Jump to the start / end of the line |
| `Ctrl+Z / Ctrl+Y` | Undo / redo the prompt |
| `Ctrl+T` | Show a large paste in full, or fold it back up |
| `Ctrl+V` | Paste a clipboard image or text into the draft |
| `Alt+↑/↓` | Jump to the previous / next message |
| `Ctrl+↑/↓` | Scroll the transcript one line |
| `PgUp/PgDn` | Scroll the transcript half a screen |
| `Esc` | Dismiss suggestions or panels; otherwise stop the running turn |
| `Ctrl+C` | Clear the composer; twice in a row, exit Ducky |
| `Ctrl+D` | Exit Ducky, when the composer is empty |

**Also bound, and not in the table** because they belong to one surface rather than to
Ducky: `Enter` sends (or queues, mid-turn); `Up`/`Down` mean five things resolved in order
(completion list → history walk → multi-line draft → history from an empty box →
transcript scroll); the diff viewer, the panel, the resume picker and the queued strip each
own the keyboard while they have it, and say so on screen.
At the bottom of the transcript, `Down` from the last draft line focuses provider
sessions. `F3` reaches them directly even with a draft or suggestions open; `←`/`→`
choose a session, `Enter` opens its CLI, and `Up` or `Esc` returns to the draft.
These keys also work during a turn. The active provider appears immediately as
starting, then becomes available once it reports its native session ID. `Enter`,
`Ctrl+O`, or `/session [provider]` stops the streaming request, saves its progress,
and opens that exact native session. Before an ID arrives, Ducky keeps the turn
running and explains that the session is still starting.

---

## Configuration

`~/.config/ducky/config.toml`. `ducky config --init` writes it; `ducky config` says where it
is. Every key has a default, so the file is optional and a partial file is fine.

Settings a `/command` also changes are **session-only** in the interface: `config.toml` is
the standing answer, and nothing in the TUI writes to it.

| Key | Default | Does |
|---|---|---|
| `interface.appearance` | `dark` | `dark` or `light`, to match the terminal it is drawn in |
| `interface.notify` | `true` | Ask the terminal to raise a notification when a long turn ends |
| `interface.animations` | `true` | Whether anything moves on its own |
| `interface.worktree_base` | `default` | `default` starts a session worktree from the default branch; `current` uses the branch Ducky was started on |
| `routing.adaptive_team` | `true` | Let routing nominate sub-agents |
| `routing.review_risky_tasks` | `true` | Review when the prompt looks risky |
| `routing.cooldown_seconds` | `300` | How long a provider is rested after a failure |
| `routing.provider_policy.strategy` | `smart` | `smart`, `order`, `capability`, `quota-aware`, `preserve-quota` (`closest-reset` is an alias of `smart`) |
| `routing.provider_policy.max_quota_used_percent` | `95.0` | Skip a provider past this, or `none` |
| `routing.provider_policy.allow_over_limit_fallback` | `true` | Use a provider over the limit rather than failing |
| `routing.provider_policy.unknown_quota` | `cautious` | `optimistic`, `cautious`, or `avoid`, for a provider that will not say |
| `routing.provider_policy.prefer` | `[]` | Providers to favour, most preferred first |
| `routing.provider_policy.order` | `[]` | Provider sequence when `strategy` is `order` |
| `routing.provider_policy.avoid` | `[]` | Providers to try last |
| `routing.provider_policy.require_tier_model` | `true` | Only use a provider that has a model at the asked-for tier |
| `routing.provider_policy.tier_providers` | `{}` | Per-tier provider lists |
| `policy.require_launch_approval` | `true` | `ducky run`: ask before launching a provider |
| `policy.require_integration_approval` | `true` | `ducky run`: ask before integrating a worktree |
| `providers.<id>.enabled` | `true` | Whether Ducky may use it |
| `providers.<id>.command` | per provider | The binary to run |
| `providers.<id>.args` | per provider | Its arguments; `{prompt}` is substituted |
| `providers.<id>.review_args` | per provider | Arguments for a review run, where it has a native one |
| `providers.<id>.strengths` | per provider | Task kinds it claims — from `TaskKind::ALL`. A word outside it could never match, so Ducky refuses to start rather than ignore it |

`<id>` is `claude`, `codex`, `mistral`, `opencode`, or `cursor`.

---

## By provider

Ducky drives five CLIs and they are not equally capable. The interface says so rather than
averaging them.

| | Claude | Codex | Vibe (Mistral) | OpenCode | Cursor |
|---|---|---|---|---|---|
| Binary | `claude` | `codex` | `vibe` | `opencode` (2.x) | `cursor-agent` |
| Streamed transcript | ✅ | ✅ | ✅ | ✅ | ✅ |
| Answer a question mid-turn | ✅ stream-json control | ✅ `app-server` JSON-RPC | ✅ ACP | ✅ ACP | ✅ ACP plus question/plan extensions |
| Resume its own session | ✅ | ✅ | ✅ | ✅ standalone session | ✅ ACP; native takeover unavailable |
| Reports file edits for `/diff` | ⚠️ fragments, no line numbers | ✅ real unified diff | ❌ nothing yet | ❌ nothing yet | ❌ nothing yet |
| Subscription quota | Native account windows | Native account windows | Unknown; session context is separate | Unknown | Unknown |
| Todo state | Not transcoded | Not transcoded | Not transcoded | Not transcoded | Not transcoded |

OpenCode is selected with `/use opencode`. Exact models retain their backend prefix:
`/model opencode/openai/gpt-6.1-sol`. Ducky reuses the installed CLI's authentication;
a suggested model is not proof that the account can use it. OpenCode and Codex can share
an OpenAI account, so they must not be treated as independent subscription quota pools. OpenCode’s existing native saved tool permissions still apply in Ask mode. Ducky never chooses OpenCode’s permanent “Always allow” response; its approval dialog offers allow once or reject.
OpenCode native chats can be restored from its local SQLite store, and terminal handoff
resumes the same session with `opencode --standalone --session ID`.

Cursor is selected with `/use cursor` or `/model cursor/composer-2.5`. Run
`cursor-agent login` before starting Ducky. Its ACP question and plan-review extensions
wait for your answer; an unanswered request is declined. Ducky Ask uses editable Agent
mode, rather than Cursor’s read-only native Ask mode. Existing native permissions apply,
and Ducky offers allow once or reject without choosing persistent Allow always.

The edit gaps require recorded provider streams — see
[capturing-provider-edits.md](capturing-provider-edits.md). Until then `/diff` is honest
about what it does not know (`@@ position not reported @@`, and no files at all from Vibe,
OpenCode or Cursor) rather than guessing.

---

## Deliberately not built

Listed in full, with reasons, in [user-stories.md](user-stories.md#not-built). In short: no
direct paid API access; no second copy of your transcript; no quota Ducky cannot honestly
source; and Ducky never asks a question on a provider's behalf.

Drag over transcript text to select it, then press Ctrl+C or use `/copy`. Local desktop sessions use the system clipboard; SSH and terminal multiplexers use OSC 52. Shift-drag remains available for the terminal’s native selection and copy shortcut.
