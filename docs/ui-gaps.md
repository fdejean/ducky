# Ducky — interface gaps against opencode

What opencode's terminal interface does that Ducky's does not, as a user would feel it.
This is a **planning document**: the counterpart to [user-stories.md](user-stories.md),
which covers only behaviour that exists today, and to [features.md](features.md), which
lists it.

**Read this one last.** It is the only document here that is a claim about Ducky rather
than a description of it, and it has been wrong six times — see the Summary.

Each entry is written twice on purpose: **UX** is what the user does and expects, **UI**
is the element that has to be drawn for them to do it. They are different problems and
they are usually solved by different people.

**Scope.** Ducky is not a harness. Everything tied to *being* the agent — MCP servers,
LSP, skills, plugins, tool definitions, context compaction, provider auth, opencode's
hosted sharing and workspaces — is excluded by design and does not appear below.
What remains is interface: the surface between the user and whichever harness is running.

**Provenance.** Derived from opencode's keymap (`packages/tui/src/config/keybind.ts`,
164 bound commands) and its component tree at `dev`, read July 2026. The UX lines follow
their command descriptions. The UI lines describe what *Ducky* would need, informed by
their component names — not a transcription of their rendering.

**Effort** is a rough build size for Ducky specifically: **S** ≈ a day, **M** ≈ a few
days, **L** ≈ a week or more.

**Status.** Entries marked **✅ built** are done; the rest are as written. Built so far:
**all of §1**; **all of §2**; §3.1–§3.8 and §3.10; **all of §4**; §5.1–§5.7, §5.9 and
§5.10; §6.1, §6.2, §6.5 and §6.7; §8.1 and §8.2; §9.3, and §9.1's browsing.

**§4's source, decided:** the viewer is fed by the providers' own edit reports, not by
git. The consequence is unevenness, and it is the viewer's job to be honest about it:
Codex hands over a real unified diff; Claude hands over a fragment with no idea where it
landed, so its hunks are drawn without a line-number gutter and headed
`@@ position not reported @@`; Vibe report nothing yet and so contribute no
files at all. Fixing the last one needs a captured stream from each — see the *No file
edits* notes in `transcode/acp.rs`.

---

## 1. The composer

The single largest gap, and the one felt on every prompt. It is also entirely Ducky's
own surface: no harness is involved in the box you type into.

### 1.1 Explicit newline — ✅ built
**UX** — A modified Enter inserts a line break instead of submitting. Bare `Enter` still
sends. Bound to Shift/Ctrl/Alt+Enter together, because only Alt+Enter reaches Ducky on a
terminal without the keyboard-enhancement protocol.
**UI** — The composer grows for a newline as it does for a wrap. `wrap_columns` breaks a
row at `\n`, and `cursor_position` walks the same lines so the caret cannot drift from
its text — dividing the index by the width no longer answers that.
*opencode:* `input_newline` · *Ducky:* `ui/mod.rs` key dispatch, `ui/composer.rs`

### 1.2 Word-wise cursor movement — ✅ built
**UX** — `Alt+Left`/`Alt+Right` and `Ctrl+Left`/`Ctrl+Right` jump a word at a time,
over any whitespace and then over the word.
**UI** — None. Cursor position only.
*opencode:* `input_word_forward`, `input_word_backward` · *Ducky:* `ui/composer.rs`

### 1.3 Word and line deletion — ✅ built
**UX** — `Ctrl+W` deletes the word behind the cursor, `Ctrl+K` to end of line, `Ctrl+U`
to start of line — on the logical line, not the wrapped row. `Ctrl+K` at a line's end eats
the newline and pulls the next line up, so pressing it twice is not a no-op.
**UI** — None.
*opencode:* `input_delete_word_backward/forward`, `input_delete_to_line_end/start`,
`input_delete_line` · *Ducky:* `ui/composer.rs`

### 1.4 Undo and redo — ✅ built
**UX** — `Ctrl+Z` steps the draft back, `Ctrl+Y` forward. A run of typing collapses to a
step per word, a caret move ends a run, and a kill or a clear is one step — undoing a
sentence a character at a time is not undo. A sent draft is not undoable: it is gone
rather than lost.
**Note:** `Ctrl+Z` is the terminal's suspend key everywhere else. Ducky does not suspend —
§5.7 settled that, and this key is why: inside a text box, Ctrl+Z means undo.
**UI** — None. Behind the draft, a stack of snapshots capped at 200.
*opencode:* `input_undo`, `input_redo` · *Ducky:* `ui/mod.rs` (`input`, `cursor`)

### 1.5 Text selection — ✅ built
**UX** — `Shift`+`Left`/`Right`/`Home`/`End` extend a selection; adding `Ctrl` or `Alt`
extends by word. Typing over a selection replaces it, and backspace takes all of it —
each in one undo step. Moving without Shift puts the selection down.
**Not done:** `Shift`+`Up`/`Down`, because those keys already answer to four things
(see §2.1) and a fifth would make them unpredictable. Nor select-all: `Ctrl+A` is line
home, and `Ctrl+C` already empties the box, which is what select-all was mostly for.
**UI** — The selected range draws with `theme().primary` behind `theme().selected_text`,
the pair the palette already carried for exactly this. Rows are drawn from `wrap_rows`,
which reports the character each row starts at — a selection is a range over the whole
draft, and a row otherwise knows nothing about it.
*opencode:* `input_select_*` (12 commands) · *Ducky:* `ui/composer.rs`

### 1.6 Readline chords for line home/end — ✅ built
**UX** — `Ctrl+A`/`Ctrl+E` for line start/end, alongside `Home`/`End`. Built with 1.3:
`Ctrl+K`/`Ctrl+U` without them is half a set.
**UI** — None.
*opencode:* `input_line_home`, `input_line_end` · *Ducky:* `ui/mod.rs`

### 1.7 Paste, and a summary for large pastes — ✅ built
**UX** — Bracketed paste is on, so a paste arrives as text. It had been arriving as
keystrokes, which made every newline in it an `Enter`: pasting 20 lines sent 20 prompts.
Anything over five lines collapses to a `[#1 pasted 500 lines]` chip rather than filling
the composer with a wall the user then has to scroll past to find their own cursor.
`Ctrl+T` shows the pastes in full and folds them back up. What is sent is always the
whole body.
**UI** — The chip is real text in the draft, so the caret, selection, undo and wrapping
need to know nothing about it; a side registry maps chip to body, and expansion happens
at `dispatch`, where the text leaves for the provider. A queued message keeps its chip so
`Ctrl+Q` can bring it back. Drawn in `primary` on `background_element`; selection
outranks it.
*opencode:* `input_paste`, `app_toggle_paste_summary` · *Ducky:* `ui/paste.rs`

### 1.8 Clear-input on its own key — ✅ built
**UX** — `Esc` interrupts the turn and nothing else; `Ctrl+C` clears the composer;
`Ctrl+D` exits. Stopping an agent no longer throws the draft away as well.
**UI** — None. `Ctrl+D` is checked ahead of every modal, which is the invariant `Ctrl+C`
used to carry: a dialog must never be able to trap the user.
*opencode:* `input_clear` vs `session_interrupt` · *Ducky:* `ui/mod.rs`

---

## 2. Prompt content

### 2.1 Prompt history — ✅ built
**UX** — `Up` from an empty composer walks back through prompts already sent; `Down`
walks forward, and past the newest returns the draft the walk interrupted. Editing a
recalled prompt ends the walk, so `Up` cannot step away and take the edit with it.
**Conflict, resolved:** `Up`/`Down` were already the transcript's. Rather than move
scrolling, history is scoped to an empty box or a walk already underway — the four
claimants are ordered in `App::key`. Transcript scroll is untouched otherwise.
**Storage:** none added. History is read back out of the transcript's `Entry::User`
items, which already hold every prompt sent — including the failed ones, which are the
ones worth recalling — and which `restore.rs` rebuilds from the conversation. Nothing is
written twice, so the "no second copy of your transcript" constraint stands.
**UI** — None new; the composer fills with the recalled text.
*opencode:* `history_previous`, `history_next`, `prompt/history.tsx` · *Ducky:* new

### 2.2 Prompt stash — ✅ built
**UX** — `/stash` parks the draft and empties the box; `Ctrl+Q` takes it back, drops it, or
reorders it. A stash you have to clear the composer after has not done its job, which was
to give you an empty box to think in — and `Ctrl+Z` still reaches back past it, which is
the difference between parking a draft and losing one.
**UI** — Not the stash dialog. **The queued strip already was this**, minus one bit: a
queued message and a stash are the same object — something written, not sent, and takeable
back — and they differ only in whether Ducky sends it for you. So `queued: Vec<String>`
became `Vec<Pending>` with a `send` flag, and the stash inherits the strip's list, its
selection, its per-entry delete, its reorder, and its take-back. A dialog would have been
a second list of pending messages with a second way to delete from it, one row further
from the box they both came out of. The strip sitting above the composer is the indicator
the entry asked for.
**The bug this design had to avoid:** `send_queued` took `queued.remove(0)`. A stash at the
head of the strip would have gone out — so it now takes the first message *waiting to go*,
which also stops a stash blocking the queue behind it.
*opencode:* `prompt_stash`, `prompt_stash_pop`, `prompt_stash_list`, `stash_delete`,
`prompt/stash.tsx` · *Ducky:* `ui/composer.rs` (`Pending`)

### 2.3 File mentions and autocomplete — ✅ built
**UX** — `@` fuzzy-searches the repo and Tab or Enter writes a real path in. A mention is
drawn as one *only when the file exists*, so the composer finds the typo the agent used
to find a turn later — which was the point, and is the part that had to be more than a
completion list.
**UI** — The `/` popover, taught that a completion replaces a *span* rather than the whole
draft: a command is the whole box, a mention is one token in a sentence that has to
survive being completed into. The index is `git ls-files` (`.gitignore` for free, and it
is what a person means by "the files here"), rebuilt on each `@` and never otherwise;
a bounded walk covers directories git does not track. Enter mirrors `is_complete_command`
— a path already typed in full sends rather than being swapped for whatever ranked first.
**Not built:** the row of attached-context chips. The path *is* the context: every
provider can read a file it is given the name of, so inlining bytes into the prompt would
duplicate, less well, what their own read tools do. Revisit if a provider is ever found
that cannot.
*opencode:* `component/prompt/autocomplete.tsx` (24 KB) · *Ducky:* `ui/mention.rs`

### 2.4 Attachments — ✅ built *(as far as a terminal goes)*
This entry is two halves with two different answers, and the premise between them —
"it can route on multimodality it has no way to accept" — **is wrong**. Ducky never needs
to accept an image. Every provider it drives is an agent with a filesystem, and the right
place for a picture is a path.

**Attach a file: ✅, and it was §2.3.** `@docs/arch.svg` names it, styles it once it is
really there, and travels in the prompt. The provider opens it. The attachment chips this
entry asks for are the mention chips, one row up, in the box rather than under it.

**The routing was the real gap, and it is fixed.** `classify` matched the *words*
"screenshot / image / diagram / visual", so `have a look at @arch.svg` — which points at a
picture instead of describing one — routed as General and never reached a multimodal
provider. It now also matches image suffixes. The word list could only ever catch prompts
that described the picture; the mention is the prompt that *is* one.

**Paste an image: not built, and not buildable here.** A terminal does not hand a TUI image
data — `Event::Paste` is text, and there is no other event. Reading the *system* clipboard
instead would need Ducky to be on the same machine as the user, which is the exact
assumption `clipboard.rs` refuses to make: OSC 52 exists so `/copy` reaches the clipboard
at the user's desk rather than the one on the far end of an SSH connection. Accepting a
pasted image would work locally and quietly fail over SSH, and that trade was already
decided the other way for good reasons.
*opencode:* `component/prompt/local-attachment.ts` · *Ducky:* `ui/mention.rs`, `routing/mod.rs`

### 2.5 External editor — ✅ built
**UX** — `Ctrl+X` opens the draft in `$VISUAL`, or `$EDITOR`; what is saved comes back.
Readline spells this `Ctrl+X Ctrl+E`, and Ducky has no chords to spell it with. The
escape hatch for everything the composer is not — your keybindings, your highlighting,
your muscle memory — and the reason it need not grow them.
**UI** — None. Reuses `resume_ducky_screen`, the repaint the Ctrl+O provider handoff
already had. Offered only while idle: this gives the terminal away, and the run loop
holds it for the whole of a turn.
*opencode:* `editor_open` · *Ducky:* `ui/editor.rs`

### 2.6 Queued prompt management — ✅ built
**UX** — `Ctrl+Q` gives the queued strip focus: `↑↓` selects, `Alt+↑↓` reorders, `⌫`
drops, `⏎` takes a message back into the composer to change, `Esc` puts the list down.
Taking one back needs an empty box — the draft in there is a message too, and swapping
one for the other unasked is how the one nobody asked about gets lost.
**Where it had to live:** a message is nearly always queued *while a turn runs*, and that
is exactly when `App::key` is not the reader — `running_key` is. A strip only the idle
reader could drive would be unreachable at the one moment it has anything in it, so both
readers route to it, and `Esc` leaves the strip rather than cancelling the turn behind it.
**UI** — The existing strip, with the selected row marked and lit. It claims one more row
when focused, for the line that says what its keys do: nothing else on the screen would
have said, and a list you can delete from should tell you where you are looking.
*opencode:* `session_queued_prompts` · *Ducky:* `ui/composer.rs` (`queued_key`)

---

## 3. The transcript

### 3.1 Message-level navigation — ✅ built
**UX** — `Alt+↑/↓` walks the conversation a message at a time; the message lands at the
top of the screen with a bar down its margin saying where it ends. Walking back stops at
the oldest rather than wrapping — a walk that wraps is one you cannot tell the end of.
Walking forward past the newest returns to following the live conversation, which is where
someone walking forward is going. Status cards are skipped: the welcome, a routing report
and a help card are Ducky talking about itself, not somebody's message.
**UI** — The message unit the transcript never had. `transcript()` built one flat `Text`;
it now builds **one block per entry** and joins them, which costs nothing (ratatui wraps
each line independently, so the blocks' heights sum to the whole) and yields the anchor
every jump needs. The draw records those anchors — the key handler is never told a
geometry, and `Measured` is where the draw leaves what it measured.
`scroll` stays the single authority on position; the mark is a highlight, and scrolling by
hand puts it down, because the user has gone somewhere it no longer describes. The mark is
drawn in the margin rather than in the text, so marking a message does not reflow it.
**Not built:** first/last and `last_user` as keys of their own. Alt+↑ reaches the oldest by
repeating and Alt+↓ returns to the newest, so they would be a third and fourth meaning for
keys that already carry five.
*opencode:* `messages_next/previous/first/last/last_user` · *Ducky:* `ui/transcript.rs`

### 3.2 Copy — ✅ built
**UX** — `/copy` offers the clipboard the message marked by §3.1, or the whole transcript
when nothing is marked. Over OSC 52, so it works over SSH, where the clipboard the user
means is on the far end of the connection. Per-message copy waited on 3.1's message unit
and cost about ten lines once it existed.
**UI** — A status card, worded as a report of what was *sent*: OSC 52 gets no reply, so
"copied" would be a claim Ducky cannot make. It names the size when a payload is large
enough that terminals commonly refuse it.
*opencode:* `messages_copy`, `session_copy` · *Ducky:* new

### 3.3 Finer scrolling — ✅ built
**UX** — `Ctrl+↑/↓` nudges one line; the page keys move half the transcript's *actual*
height rather than the flat 12 rows they used to, which was a page on nobody's screen.
Half a page rather than a whole one: the overlap is how you know where you were.
**UI** — None, but the key handler had never been told how tall anything is — the layout
that decides it lives in `draw_chat` and depends on what else is on screen. The draw
records the height it measured (`transcript_height`), rather than a second copy of that
sum living in the handler and being wrong first.
*opencode:* `messages_line_up/down`, `messages_half_page_up/down` · *Ducky:* `ui/mod.rs`

### 3.4 Scrollbar — ✅ built
**UX** — A gutter appears beside the transcript when, and only when, there is more of it
than fits.
**UI** — One column, in the margin the transcript already left empty on its right; a light
track rather than ratatui's default double rule, which is louder than the conversation
beside it, and no arrows, since nothing can click them.
**Not built:** the toggle. A gutter that appears exactly when it has something to say is
already doing what a toggle would be for, and the toggle would be a key to learn,
document, and remember the state of — for one column.
*opencode:* `scrollbar_toggle` · *Ducky:* `ui/transcript.rs`

### 3.5 Timestamps — ✅ built
**UX** — `/timestamps` puts the time on each message header; off by default, because the
time is what you want on the way *back* to a conversation and clutter while you are having
it. The format answers the question the entry names: `14:32` for today, `9 Mar 14:32` for
anything older — a transcript from last week whose every line reads `14:32` answers
"when?" wrongly rather than not at all.
**UI** — A muted time (`theme().text_subtle`) beside the header rather than right-aligned:
the transcript is built without knowing its width — it is the same text `/copy` hands to
the clipboard — so a column padded to a guess breaks at every other width.
**The honest part.** A run always knew when it started (`Agent::started_at`, stored), but
`Turn` recorded **no time at all**, so a restored prompt had none. `Turn::at` is now
`Option<DateTime<Utc>>` with `#[serde(default)]`: a turn had here records it, a turn
rebuilt from a *provider's* store leaves it empty, and a conversation written down before
the field existed comes back saying it does not know. A message with no recorded time
shows none — the same rule the model and the duration already follow. `Turn::new` (for
reconstruction) and `Turn::sent` (for now) is where that split lives.
*opencode:* `session_toggle_timestamps` · *Ducky:* `ui/transcript.rs`, `session/mod.rs`

### 3.6 Code block concealment — ✅ built
**UX** — A fenced block over twelve lines folds to `▸ 30 lines of rust`; `/details code`
gives it back. Twelve is generous on purpose: a short block is usually the answer you were
reading, and folding it would hide the thing you asked for. A fifty-line one buries the
conversation it is part of, and what it did to your files is `/diff`'s job anyway.
**UI** — The block concept the renderer did not have, which turned up **a bug worth more
than the fold**: `markdown_lines` went line by line, so everything inside a fence was
parsed as prose — a `*` in a shell glob turned the rest of the snippet italic, and the
fence itself rendered as a stray backtick. Code is now literal between its fences,
including a block still streaming that has not got its closing fence yet.
**Where it lives:** `/details code`, beside `thinking` and `protocol`. All three fold by
default and for the same reason — noise in the common case, the only thing that matters in
the rare one — and they are separate switches because those rare cases have nothing to do
with each other.
*opencode:* `messages_toggle_conceal` · *Ducky:* `ui/markdown.rs`

### 3.7 Thinking and protocol toggles — ✅ built
**UX** — `/details thinking` and `/details protocol` are independent; `/details all`,
`/details off`, and a bare `/details` for everything-or-nothing, which is what the single
switch did. Both fold to a counted line (`▸ 2 protocol`) rather than vanishing, so what is
hidden is known to be there.
**UI** — Splitting the switch turned up a **bug worth the whole entry**: `/details`
described itself as toggling "raw provider events" and toggled only the thinking. Every
transcode reports `RunEvent::Note`; `AgentRun::notes` collected them from every provider
and **nothing ever drew them** — the field's own doc said "Shown only under `/details`".
The split is what gave that half somewhere to appear.
**Not built:** opencode's third toggle, `session_toggle_generic_tool_output`. Ducky's
`ToolCall` is `{ call, name, summary, outcome }` — it has no tool output to toggle. Adding
one is a transcode change, not a UI one, and belongs with capturing the provider streams.
*opencode:* `display_thinking`, `tool_details`,
`session_toggle_generic_tool_output` · *Ducky:* `ui/transcript.rs` (`Details`)

### 3.8 Fork from a message — ✅ built
**UX** — `/fork` branches a new conversation from before the marked message (`Alt+↑`,
§3.1) or the last prompt. It keeps every turn before that prompt, hands the prompt itself
back to the composer — the reason to rewind to it is nearly always to ask it differently —
and leaves the original untouched under `/resume`.
**The caveat was wrong, and backwards.** It said Ducky's transcripts live in the providers'
stores so a fork means "asking a provider CLI to resume from a point", unverified. Ducky
has its *own* store: `Conversation.turns` is the conversation, and `continue_with` already
replays it as text to any provider that cannot resume it. **A fork needs nothing from the
provider CLIs and works the same on all of them** — it is precisely the case
`session/mod.rs` was written for.
**The real hazard is the opposite one.** `native_session()` reads the session id off the
last kept turn, so a fork that kept it would *resume* the provider's own session — and that
session still holds the turns being dropped. The provider would silently be handed the
context the fork existed to escape. So `fork()` **strips every session id**, which is the
whole of what makes it a fork rather than a copy.
**The fiddly bit** was `Entry::User::turn`. A prompt whose turn failed leaves an entry with
no turn behind it, so counting prompts and counting turns disagree the moment anything goes
wrong — and going wrong is *when people fork*. The turn is stamped by `record_turn` rather
than counted, and forking a prompt that never became a turn says so instead of guessing.
*opencode:* `session_fork`, `routes/session/dialog-fork-from-timeline.tsx` ·
*Ducky:* `session/mod.rs` (`fork`), `ui/command.rs`

### 3.9 Timeline — **M** *(the transcript already is one)*
**UX** — A condensed spine of the session — messages, tool calls, sub-agents — to jump
around by, instead of scrolling prose.
**Measured, rather than argued.** Rendering the stream fixtures through the transcript:

| stream | events | lines drawn | unfolded |
|---|---|---|---|
| `claude_subagent` | 26 | **6** | 17 |
| `codex_tool` | 8 | **7** | 9 |
| `vibe_tool` | 8 | **7** | 16 |

A 26-event run draws in six lines — *denser than one line per event*, because a finished
sub-agent folds to one line and so do the thinking (§3.7), the protocol (§3.7) and a long
code block (§3.6). **A timeline listing one entry per event would be longer than the
transcript it indexes.** The folding work delivered this entry's value by another route,
and the entry cannot see that because it was written before the folding existed.
**What is left is jumping**, and `Alt+↑/↓` (§3.1) does that at message granularity — which
is the granularity people think in ("where did I ask about auth?"). Landing on a *specific
tool call* is a different question, and it is a search rather than an index: you know the
file, not the ordinal.
**So: not built, and the reason is evidence rather than cost.** Worth revisiting if
somebody finds themselves scrolling a transcript that is already this dense — at which
point the thing to build is probably search.
*opencode:* `session_timeline`, `routes/session/dialog-timeline.tsx` · *Ducky:* new

### 3.10 Message undo/redo — ✅ built
**UX** — `/rewind` takes back what a turn did to your files; `/rewind` again puts it back.
The marked message (`Alt+↑`) or the last one. It reverses **only that turn** — what you
wrote afterwards is not its doing and is not its to undo.
**The design question, answered by what Ducky already says.** The trust dialog tells people
that without git "nothing it changed could be undone", and offers `git init` as "the safety
net". An undo that worked without git would make that warning a lie. So: git, and in a
directory git does not track `/rewind` says exactly what `/trust` already said.
**The transcript may not be used for this, and that is the whole point.** `FileChange` is
what the provider *claimed* — `edit_scale`'s own doc says "an edit that failed to apply is
still an edit the provider announced", and Claude's `Replacement` has no line numbers at
all. A viewer can report a claim and be honest about it (§4 does). A thing that writes to
your files cannot: reverting an edit that never landed is how you lose work. Rewind asks
git what actually happened.
**How it works.** `git stash create` before a turn — a dangling commit of the working tree
that touches neither the tree, the index, nor the stash stack. `git diff` against it when
the turn ends is the patch, kept with the turn. Rewind is `git apply -R`; redo is the same
patch without `-R`, which is why one command does both and why it is always reversible.
**Four things git taught us that guesswork would not have** (each is a test):
- `git stash create` prints **nothing** on a clean tree → fall back to `HEAD`.
- `git apply --3way -R` **fails** on the very tree this is for — "does not match index",
  because unstaged edits are not in the index. Plain `git apply -R` is correct *and*
  stricter.
- `git apply` is **atomic**: a patch that will not apply moves nothing. That property is
  the only reason this is safe to offer.
- `git diff` cannot see untracked files — not even against `stash create -u`. So a file the
  turn created is **reported and left**, which is also the right call: reversing a tracked
  change is undoable, deleting somebody's new file is not.
**The boundary, stated:** `git apply` matches three lines of context, so an edit of your own
*beside* the turn's is ambiguous — and rewind refuses rather than choosing between you.
**UI** — No confirm dialog: the operation is reversible by the same command, atomic on
failure, and reports what it moved. A confirm guards what cannot be undone; this can. The
marker the entry asks for is `⟲ rewound` on the prompt.
*opencode:* `messages_undo`, `messages_redo` · *Ducky:* `rewind.rs`

---

## 4. Diff viewing — ✅ built

`/diff` opens a full-screen review of everything the conversation's turns changed. This
was the largest single missing surface, and the only remaining item that changed the daily
experience rather than smoothing it.

### 4.1 The diff viewer — ✅ built
**UX** — `/diff` opens it; `Esc` or `q` closes. Empty conversations get a card naming
which providers report changes rather than a blank screen.
**UI** — A full-screen route beside chat and the panel. It yields to a trust or approval
dialog rather than sitting over one: a question is blocking a provider, and a review is
not.
*opencode:* `diff_open`, `diff_close` · *Ducky:* `ui/diff/`

### 4.2 File tree — ✅ built
**UX** — See every changed file at once, expand/collapse folders, jump between files
with `n`/`p`, move focus between tree and diff with `Tab`.
**UI** — A collapsible tree pane with per-file add/remove counts; toggleable to give the
diff the full width.
*opencode:* `diff_toggle_file_tree`, `diff_next_file`, `diff_previous_file`,
`diff_switch_focus`, `diff-viewer-file-tree.tsx`

### 4.3 Hunk navigation — ✅ built
**UX** — `]`/`[` jump between hunks rather than scrolling to find the next change.
**UI** — Hunk headers as anchors, with the current hunk marked.
*opencode:* `diff_next_hunk`, `diff_previous_hunk`

### 4.4 Split vs unified, and wrapping — ✅ built
**UX** — `v` toggles side-by-side against inline; `w` toggles wrapping. Side-by-side
pairs a run of removals with the run of additions that follows it, line for line, and pads
the shorter side — so an insertion reads as an insertion rather than as a replacement of
whatever line happened to be next to it.
**UI** — Two layouts over one model. The diff tokens are ported now that something draws
them; the two backgrounds sit close to the background, because a whole line washed in
colour is unreadable and the sign already says which way it went.
*opencode:* `diff_toggle_view`, `app_toggle_diffwrap`

### 4.5 Expand, collapse, single patch, source switch — ✅ built
**UX** — `←`/`→` collapse and expand, `⏎`/`space` fold a file or folder, `E` expands
everything, `s` shows every file as one patch.
**Not built:** `diff_switch_source`. opencode can point its viewer at different sources;
Ducky has exactly one — what the providers reported — so a switch would offer a choice
that does not exist.
*opencode:* `diff_expand`, `diff_expand_all`, `diff_collapse`, `diff_single_patch`

### 4.6 Its own help — ✅ built
**UX** — `?` lists the viewer's keys; any key puts the list away, so nobody has to guess
which one does. A mode with this many keys has to explain itself where it is used rather
than sending people to `/help`.
**UI** — A centred overlay.
*opencode:* `diff_help`

---

## 5. Feedback and chrome

### 5.1 Toasts — ✅ built
**UX** — One-line reports that appear and go: "Sent 42 lines to the clipboard",
"Dropped …", "Nothing is queued". Four seconds, three at a time.
**The rule it draws:** a toast is for what would otherwise go unsaid; a **card** is for
what needs reading. `/copy`'s routine success is a toast; its "this is large, check it
arrived" and its failures stay cards, because a line that vanishes in four seconds is a
line the user may never have read. That split is why the transcript stops collecting
entries that are not part of the work — a reader scrolling back a week later should not
have to step over "3 queued".
**UI** — A stacking, self-dismissing overlay at the bottom-right of the transcript,
nearest the composer and clear of the prose. Severity from `theme().success`/`info`/
`warning`, over `background_element`. Expiry drives its own repaint: the idle loop only
paints when something has happened, and a toast going out is something happening that
nobody pressed a key for.
*opencode:* `ui/toast.tsx` · *Ducky:* `ui/toast.rs`

### 5.2 Desktop notifications — ✅ built
**UX** — A terminal notification when a turn ends, on success or failure. Turns under
15 seconds pass silently — the user was still watching, and telling them what they just
saw is how a notification becomes noise to be switched off. Cancelled turns say nothing:
the user stopped that one themselves.
**UI** — None in-TUI. OSC 9, for the same reason as `/copy`'s OSC 52, plus
`[interface] notify` in `config.toml`. Best-effort: kitty and urxvt use different
escapes, and a terminal that ignores this must never fail a turn over it.
*opencode:* `feature-plugins/system/notifications.ts` · *Ducky:* new

### 5.3 Which-key — ✅ built *(as its value, not its shape)*
**The trigger fired.** This entry said "low value at Ducky's current five keys — but if §1
lands, it stops being optional". §1 landed and `/help` is at twenty-two keys, so it was
right to come back to.
**The premise did not survive it.** A which-key menu discloses what follows a **leader**.
Ducky has no leader: its keys are flat chords — `Ctrl+X`, `Shift+Tab`, `F2` — with no tree
to walk down and no prefix to press first. There is nothing for a grouped, paged overlay
to group or page.
**What is left of the idea is "discoverability without a manual"**, and that is `F1`:
every command and every key, generated from `COMMANDS` and `KEYS` so neither half can drift
from what the parser accepts. F1 is the one key somebody who knows nothing about Ducky
already knows. Twenty KB and eleven bindings buys progressive disclosure of a tree Ducky
does not have.
*opencode:* `feature-plugins/system/which-key.tsx` · *Ducky:* `ui/command.rs` (`help_card`)

### 5.4 Command palette — ✅ built
**UX** — `Ctrl+P` opens the command list, and matching is **fuzzy**: `/tsm` finds
`/timestamps`. Those were the two complaints — that `/` was the only way in, and that it
matched on prefix only.
**UI** — Not the fuzzy select dialog (5.8), and it did not need one. Ctrl+P *types the
`/`*: the completion popup over the composer already is the command list, so a second
surface would be a second thing to keep in step with the first — and a worse one, because
this one can be read while you finish typing the command it describes. The matcher is
`mention::score`, built for §2.3.
**The list is filtered by the score, not sorted by it.** `COMMANDS` is curated, roughly in
the order people reach for things; ranking would resort it by how the query was typed.
Fuzzy decides what is in the list, the list decides the order.
**Deliberate:** Ctrl+P on a non-empty box does nothing but say why. Someone mid-sentence is
not hunting for a command, and replacing what they wrote — even undoably — is not worth
the keystroke.
*opencode:* `command_list` · *Ducky:* `ui/command.rs`

### 5.5 Help dialog — ✅ built
**UX** — `/help` lists every command and every key. It listed five keys when this document
was written; §1–§3 grew it to twenty, which was the entry's own condition ("would need to
grow with §1's bindings").
**UI** — A status card, and deliberately not a dialog. Help is read *while* typing the
thing it describes, and a modal covers the composer and has to be dismissed to use what it
just taught you. The card scrolls with the transcript and the box stays live underneath.
Both halves are generated from `COMMANDS` and `KEYS`, so neither can drift from what the
parser accepts.
*opencode:* `help_show`, `ui/dialog-help.tsx` · *Ducky:* `ui/command.rs`

### 5.6 Errors and retry — ✅ built
**UX** — `/retry` sends the last prompt again; `/retry codex` sends it to somebody else and
moves the conversation with it — somebody who has just watched one provider fail is
unlikely to want the next message going back to it. The failure card now says so, and
**names a provider that did not just fail**: a hint reading `<provider>` is a word you have
to go and look up, and one naming the provider that just failed is advice to do the same
thing again.
**UI** — Not an action row. Ducky's shape is commands and cards, and a card that says what
to do about the failure is the same object as the card that said what went wrong. This is
where the router has something opencode structurally cannot offer — four subscriptions
behind one interface means "that failed" and "try someone else" are one command apart.
**No new state.** The prompt comes back out of the transcript, which already holds every
one that was sent, including the failed ones — which are exactly the ones worth retrying.
**One constraint worth naming:** `dispatch` is what calls `command`, so a command cannot
call `dispatch` back without boxing a mutual async recursion. `/retry` *queues* instead —
and the queue is already the thing that sends a message the moment the provider is free.
*opencode:* `component/error-component.tsx`, `component/dialog-retry-action.tsx` ·
*Ducky:* `ui/command.rs` (`retry`)

### 5.7 Terminal citizenship — ✅ built *(title only)*
**UX** — The window is named after the directory — `ducky · ducky` — and says `● ducky ·
codex` while a turn runs. Somebody with four of these open needs to tell them apart, and
all four are Ducky; the bullet answers from the tab bar the question the desktop
notification (§5.2) answers when it stops being true.
**UI** — OSC 2, in `ui/notify.rs` beside OSC 9 and on the same best-effort bargain: a
terminal that does not know it drops it. The title is borrowed and handed back with the
terminal's own stack (`CSI 22;2t`/`CSI 23;2t`), because Ducky cannot ask what the title
was and so could not put it back itself. Sent only when the answer changes — a frame is
drawn per keystroke and the title is the same for nearly all of them — and re-asserted
after a provider CLI has had the terminal and named the window after itself. A directory
name is a string off the filesystem, so it is stripped of control characters exactly as a
model name is.
**Not built: suspend.** `Ctrl+Z` is undo (§1.4), decided deliberately: Ducky's main
surface is a text box, and inside one Ctrl+Z means undo. Suspend would need a key nobody
would guess, and Ducky already hands the terminal over two ways (`Ctrl+O`, `Ctrl+X`) and
leaves by `Ctrl+D`. Worth revisiting only if somebody asks for it.
*opencode:* `terminal_suspend`, `terminal_title_toggle` · *Ducky:* `ui/notify.rs`

### 5.8 A generic fuzzy select dialog — **M** *(nothing has needed it)*
**UX** — One consistent way to pick from a list — sessions, models, themes, files — with
fuzzy matching, rather than a bespoke picker per list.
**This entry called itself "the reusable primitive most of the rest of this document
depends on".** Four of the five lists it named have since been built, and **none of them
wanted a dialog**:
- *files* (§2.3) and *models* (§9.1) and *commands* (§5.4) — the completion popover over
  the composer, which is better than a dialog for all three: you read it while typing the
  thing it is completing, and a modal would cover that up.
- *sessions* (§6.1) — `ui/picker.rs`, which already existed.
- *themes* (§8.1) — a list of two, one of which is the one you are looking at. A toggle.
**What was actually shared was the matcher, not the dialog.** `mention::score` is ~30 lines
and now serves files, commands, models and session titles. The reusable primitive turned
out to be a function.
**So this is not blocked, it is unrequested.** Worth building when a list appears that has
nowhere to live — none has yet, across four attempts.
*opencode:* `ui/dialog-select.tsx` · *Ducky:* generalise `ui/picker.rs`

### 5.9 Polish — ✅ built *(the half that was not delight)*
This entry was five things wearing one label. Four are delight and one is access, and they
should never have been costed together.

**The animations off-switch — ✅ built.** `/animations`, and `animations` in `[interface]`.
Off, the spinner holds still and a running turn repaints once a second instead of ten
times. Two people want this and neither is being fussy: a slow terminal — or a slow link —
is repainting a whole transcript at 10Hz to move one braille dot, and a screen reader
announces every one of those repaints. Still means *one glyph*, not a blank: "this is
running" is as true at rest, so what is dropped is the movement, not the meaning. The
elapsed clock keeps counting either way, because a clock is information.
**The trap:** the 100ms tick is also **how `Esc` is heard** mid-turn. Slowing it would make
a cancel take a second to land, which is a cancel the user presses twice — so the tick
stays put and the *repaint* counts ticks instead.
**The other four: not built, and not obviously worth it.** A logo — the welcome card is a
duck in ASCII, and that is the logo. A startup loading state — Ducky is up before there is
anything to say. A richer spinner set and a background pulse — 27 KB of opencode is spent
here, and it is a real part of why that interface reads as polished, but it is the part
Ducky would be copying rather than deciding. Worth doing when somebody wants Ducky to feel
a particular way, which is a brief, not a gap.
*opencode:* `ui/spinner.ts`, `component/bg-pulse.tsx`, `component/startup-loading.tsx`,
`component/logo.tsx`, `app_toggle_animations` · *Ducky:* `ui/mod.rs`, `config.rs`

### 5.10 Home tips — ✅ built
**UX** — The empty composer teaches the interface, not only how to phrase a request. It
showed five example prompts and one tip; it now also names `@`, `Ctrl+P`, `F1`,
`Shift+Tab`, `F2`, `Alt+↑`, `/stash` and `/retry` — every one of them a thing you would
otherwise have to be told.
**UI** — No tips panel. The ghosted hint is already **in the box you are about to type
in**, which is where the reader is looking, and it needs no dismissing because it vanishes
the moment you type. A panel would be a thing to read, then close, then act on. One hint
is picked per run rather than per frame, so it holds still while you think.
**A test keeps them honest:** a hint that names a command checks it against `COMMANDS`, so
a tip can never teach a key that was renamed out from under it — and a second test proves
that check bites, because a lying hint is worse than an empty box.
*opencode:* `feature-plugins/home/tips.tsx`, `tips-view.tsx` · *Ducky:* `ui/composer.rs`

---

## 6. Sessions

Ducky has `/new`, `/resume`, and `/session`. Its session model genuinely differs — chats
live in the providers' own stores — so parts of this map poorly and are flagged.

### 6.1 Session list — ✅ built
**UX** — `/resume` fuzzy-searches every session by title: `fxprsr` finds "fix the parser",
which is what you want from a sentence you typed on Tuesday and half-remember now. The
title is matched fuzzily; the provider, the id and the directory stay substring matches,
because those are identifiers and a fuzzy match over a long absolute path hits everything.
Filtered by the match, never reordered by it — the list arrives newest-first and that
order is the useful one.
**"A switcher to live in" does not apply.** Ducky has one conversation at a time, by
design, and `/resume` is how you change which. Restoring *is* switching here; there is no
second live session to switch to.
**UI** — Not the fuzzy select dialog (5.8). The picker exists, and the per-row provider
colour this entry asks for was already there (`restore.rs`, `provider_color`).
*opencode:* `session_list`, `component/dialog-session-list.tsx` · *Ducky:* `ui/picker.rs`

### 6.2 Rename — ✅ built
**UX** — `/rename the parser rewrite` names the conversation; `/rename off` puts it back to
the first prompt, which is the right title nearly always — what you asked first is what a
conversation is about. This is for the one that turned into something else. The whole line
is the name, not the first word of it.
**UI** — No dialog: the composer is a text field, and one you are already typing in.
`Conversation::name` is `Option<String>` with `#[serde(default)]`, so a conversation stored
before this existed comes back unnamed rather than not at all.
**The trap this had:** `successor()` builds `/new`'s conversation with `..self.clone()`, so
the name would have carried to a conversation it says nothing true about. A name describes
the conversation that had it; the settings it was had under are what `/new` keeps.
*opencode:* `session_rename`, `component/dialog-session-rename.tsx` · *Ducky:* `session/mod.rs`

### 6.3 Delete — **S** *(the caveat has an answer)*
**UX** — Remove a session you don't want kept.
**The decision, proposed:** delete Ducky's own conversations — Ducky wrote them, they are
in Ducky's store, and destroying them is a promise Ducky can keep. **Refuse to delete a
provider's chat**, and say why: it is not Ducky's data, the provider's CLI is where it
lives, and reaching into somebody else's store to destroy what Ducky did not write is a
different promise from the one the same key would make one row above. The picker already
distinguishes the two (`Restorable::Ducky` vs `Restorable::Provider`), so the split costs
nothing to draw.
**Not built** only because it is the one entry here that destroys data, and that wants a
human to agree with the paragraph above before it ships.
*opencode:* `session_delete`, `component/dialog-session-delete-failed.tsx`

### 6.4 Pin and quick-switch — **M** *(premise does not hold)*
**UX** — Pin the sessions you're actually working in; `Ctrl+X 1..9` jumps to a slot
directly. The entry's own justification is that this "makes many concurrent sessions usable
rather than merely possible" — **and Ducky has no concurrent sessions.** One conversation
at a time is the model; `/resume` changes which one, and `/new` starts another beside it.
Slots to jump between are slots between things that do not exist yet.
**The key is taken anyway:** `Ctrl+X` is the editor (§2.5).
**What is left of it** once the premise goes is pinning a conversation to the top of the
`/resume` list — which fuzzy search (§6.1) and newest-first ordering already mostly do.
Worth revisiting only if Ducky ever runs more than one conversation at once, which would
be a product change, not an interface one.
*opencode:* `session_pin_toggle`, `session_quick_switch_1..9`

### 6.5 Export — ✅ built
**UX** — `/export` writes the conversation to `ducky-fix-the-parser-20260716-2143.txt` in
the working directory; `/export somewhere.txt` puts it where you say. Named after the
conversation and stamped, because the two things anybody does with an export are find it
again and send it to somebody, and the stamp is what stops a second export replacing the
first.
**UI** — No options dialog. Both options it would offer are already decided, and decided
the same way `/copy` decided them:
- *What to include:* what is on screen. Rebuilding it from Ducky's own record would drop
  the status cards and the routing notes, which are usually why somebody is getting a
  conversation out at all.
- *Format:* plain text. What is on screen **was** markdown and no longer is — it was
  consumed to draw the bold and the bullets. Emitting `.md` would need a second renderer
  that agrees with the first about everything, and naming the file `.md` without one would
  be a lie about its contents. Worth revisiting only if somebody wants markdown badly
  enough to keep two renderers in step.
*opencode:* `session_export`, `ui/dialog-export-options.tsx` · *Ducky:* `ui/command.rs`

### 6.6 Sub-session navigation — **M** *(half of it built by §3.1)*
**Already works:** Ducky's reviewer is a second `AgentRun` beside the primary's — an
`Entry::Run` of its own — so `Alt+↑/↓` (§3.1) already walks onto it and marks it. That is
`session_child_cycle` for the child Ducky itself spawns, and it fell out of the message
unit for free.
**The rest is answered the way §3.9 is.** A *provider's* own sub-agent is a `Node::Agent`
nested in a run's tree, so a jump cannot land on one — §3.1's anchors are per entry, and
node-level anchors are the work. But **a finished sub-agent draws as one line**: a
26-event run with sub-agents is six lines on screen (see §3.9's table). Jumping to a thing
that is one line inside a six-line run, when `Alt+↑/↓` already lands on the run, is
machinery for a scroll of four lines.
**What does not map:** `session_parent`/`session_background`. opencode's sub-agents have
their own sessions to switch into; Ducky's are drawn inline in the tree where they
happened, so there is nowhere to go *to* — the parent is on the same screen, six rows up.
There is no footer saying where you are because you are never anywhere else.
*opencode:* `session_parent`, `session_child_cycle`, `session_child_first`,
`session_background`, `routes/session/dialog-subagent.tsx` · *Ducky:* `agent/tree.rs`

### 6.7 Directory filter — ✅ built *(and already was)*
**UX** — `/resume` opens scoped to the directory you are in, and `Ctrl+A` widens it to
everywhere. Scoped-first because the conversation you want is nearly always about the code
you are looking at.
**UI** — `ResumePicker::scope`, which has been there since the picker was written. This
entry was on the list because the survey read opencode's keymap rather than Ducky's — the
lesson being that the gap list is a claim about Ducky, and claims about Ducky are worth
checking against Ducky.
*opencode:* `app_toggle_session_directory_filter` · *Ducky:* `ui/picker.rs` (`Scope`)

---

## 7. Sidebar

### 7.1 A persistent side rail — **L** *(all three sections are now spoken for)*
**UX** — Keep live context visible while you work: files touched this session, the todo
list, context usage.
**Its three sections have each been answered since this was written:**
- *files* (§7.3) — every edit is drawn in the transcript where it happened, with its scale;
  `/diff` is the list with counts.
- *todo* (§7.2) — **there is nothing to show.** Ducky does not transcode todo state; this
  is blocked on capturing the provider streams, not on a rail.
- *context* — the footer already carries it, persistently: provider, model, effort, tokens
  in and out, and quota left. That is this entry's own requirement, met by a row that costs
  no columns.
**And the premise is thinner than it reads.** "Nothing about the current turn is ever
persistently visible" was not true when written — the footer and the composer's mode badge
are both always there — and it is less true now: the window title says which project is
busy (§5.7), and a scrollbar says where you are (§3.4).
**What a rail would really buy** is width spent on things the transcript is already showing
in one line each (§3.9's table: 26 events, 6 lines). On a narrow terminal Ducky already
drops rows in order rather than crowd the conversation — a rail is the opposite bet.
**Not built, and it needs a reason to exist rather than a week.**
*opencode:* `sidebar_toggle`, `feature-plugins/sidebar/{files,todo,context}.tsx`

### 7.2 Todo list — **M** *(this entry was wrong)*
**UX** — See the agent's plan and watch items complete.
**The correction:** this entry says "Ducky transcodes their events and doesn't surface
this". It does not transcode them. There is no `RunEvent::Todo`, and no mention of todo
state anywhere in `transcode/` or `agent/` — checked. Nothing is being dropped on the
floor here; the events were never picked up.
**So this is not a UI gap.** It is a transcode gap wearing a sidebar's clothes, and it
belongs with *capturing the provider edit streams*: the same four captures that would tell
§4 what Vibe changed would tell this what any of them planned. Building the checklist
first would be building a view of nothing.
*opencode:* `feature-plugins/sidebar/todo.tsx`, `component/todo-item.tsx` ·
*Ducky:* `transcode/`

### 7.3 Files touched — **M** *(mostly answered by §4)*
**UX** — See which files this turn has changed, as it changes them. The natural entry
point into the diff viewer (§4).
**Already there, twice over:** each edit is drawn in the transcript where it happened, with
its scale (`edit_scale`, `+12 -3`), and `/diff` opens a file tree of everything the
conversation changed — which *is* the list with change counts this entry asks for, and it
is the entry point into the viewer because it is inside it.
**What is actually left** is the word *persistently*: a list visible while you work rather
than one you open. That is not this entry, it is §7.1 — the rail — and it is the only
thing §7.1 would show that Ducky cannot already answer in one keystroke.
*opencode:* `feature-plugins/sidebar/files.tsx`

---

## 8. Theme

### 8.1 Theme picker — ✅ built *(as §8.2; see there)*
**UX** — `/theme` switches; `/theme dark|light` picks. With two appearances, browsing and
flipping are the same gesture, so this is 8.2 and there is no separate picker.
**UI** — Not the fuzzy select dialog (5.8), and not a live preview. A list of two, where
one of them is the one you are looking at, is a toggle wearing a dialog. A third theme
(§8.3) is what would make a picker worth drawing.
*opencode:* `theme_list`, `component/dialog-theme-list.tsx` · *Ducky:* `ui/theme.rs`

### 8.2 Light/dark switch and lock — ✅ built
**UX** — `/theme` flips the appearance and the next frame is in it. Tab-completes from the
real enum. For this session only, like `/use` and `/routing`: `appearance` in
`config.toml` stays the standing answer and nothing here writes to it.
**The blocker, resolved.** `set_appearance` was a `OnceLock`, and the invariant it was
protecting turned out not to be the one it enforced. What matters is that **no frame is
drawn from two palettes** — not that the choice is made once. `theme()` is now a read of
an `AtomicU8` returning a `Copy` palette; a frame is drawn synchronously inside a single
`terminal.draw`, and the only writer is the key handler on the same thread, between
frames. The invariant holds and the restart is gone. `theme()` returns by value now — a
borrow of a cell that can change is a borrow that outlives what it describes.
**The lock half needs nothing.** It exists in opencode because their appearance follows
the terminal's. Ducky's never has — "configured rather than detected: asking a terminal
for its background colour works on some and quietly lies on others" (`ui/theme.rs`) — so
Ducky is already locked, and always was.
*opencode:* `theme_switch_mode`, `theme_mode_lock` · *Ducky:* `ui/theme.rs`

### 8.3 More themes, and user themes — **M**
**UX** — Pick from a real set, or bring your own. opencode ships 30+ (`theme/assets/*.json`)
and takes user JSON. Ducky has two.
**UI** — The picker §8.1 did not need. The work is a loader and a schema; `Theme` is
already a flat token struct, so it is close to being deserialisable as-is, and §8.2 made
the palette swappable at runtime, which was the other half.
**The real question is not the loader.** Ducky's two palettes are held to contrast floors
by tests — `text_stays_legible_on_its_background`, `every_hue_is_legible_as_text`,
`providers_stay_distinguishable`. A user theme cannot be, and a ported theme tuned for
accents will fail them, because Ducky prints nearly every token as text where opencode
fills shapes with them. So this needs a decision first: refuse a theme that fails the
floors, warn once and draw it, or drop the floors for user themes and keep them for ours.
*opencode:* `theme/assets/` · *Ducky:* `ui/theme.rs`

---

## 9. Models and agents

Ducky has `/model`, `/use`, `/tier`, and `/agents` as text commands with completion, plus
routing that opencode has no equivalent for. The gap is presentation, not capability.

### 9.1 Model dialog — **M** *(browsing built)*
**Browsing: ✅.** `/model` lists every model of every provider with its tier and display
name, and matching is now **fuzzy** — which turned up a real defect. A model is named
`provider/model-id`, so the prefix match meant `/model opus` found *nothing*: you could
only browse "across providers" by naming a provider first, which is the opposite of the
thing. `/model opus` now finds `claude/opus`. Fuzzy is used for this argument and no
other: the rest are single short words where a prefix is already the whole name.
**Still open: favourites and recents.** These are new state, and they cut against
something load-bearing — Ducky asks for a *tier* precisely so intent survives a model
rename (§2.2). A favourites list is a list of concrete model IDs, and it is a list that
rots. `model_cycle_recent`'s `F2` is now the tier cycle (§9.3), which is Ducky's answer to
the same question one level up. Worth doing only if somebody wants the pin badly enough to
keep it fed.
*opencode:* `model_list`, `model_favorite_toggle`, `model_cycle_recent`,
`component/dialog-model.tsx` · *Ducky:* `ui/command.rs`

### 9.2 Agent picker and cycling — **not applicable as specced**
**The shape does not transfer.** opencode's agents are configured personas you pick
between, so a list and a cycle key follow. Ducky's sub-agents are the provider's own, plus
Ducky's reviewer, and **routing decides** — that is the product. There is no list of
agents to pick from, so a picker has nothing to put in it. The whole control surface is
`/agents on|off|auto` (whether they may spawn) and `/review always|never|auto` (whether a
second provider checks), and both are already there.
**What would be worth building** is not this entry: it is §6.6, going *to* a sub-agent
Ducky already runs and renders. That is navigation, not selection.
*opencode:* `agent_list`, `agent_cycle`, `component/dialog-agent.tsx`

### 9.3 Variant cycling — ✅ built
**UX** — `F2` cycles the effort: Frontier → Balanced → Fast, and round. The sibling of
Shift+Tab — both answer "what should this turn cost me", one in autonomy and one in
effort, and both are per-prompt decisions a command makes you spell out.
**UI** — None new: the footer already names the tier (`effort Balanced`), which is what
made this an S. A function key because every chord a composer can spare is spoken for, and
because this is a setting rather than an edit.
**One decision.** From a pinned model (`/model codex/gpt-5-codex`) there is no tier to
step from, so `F2` lets the pin go and keeps the provider: asking for a different amount
of effort is asking for whatever model gives it, and holding the pin would mean silently
ignoring the key that was just pressed. `/tier` and `F2` share `set_tier`, so the two
cannot drift.
*opencode:* `variant_cycle`, `variant_list` · *Ducky:* `ui/composer.rs`

---

## Summary

| Area | Items | Notes |
|---|---|---|
| Composer | 8 | Built |
| Prompt content | 6 | Built |
| Transcript | 10 | Built but for §3.9, which is answered by the folding it postdates |
| Diff viewing | 6 | Built. Uneven by provider: real diffs from Codex only |
| Feedback/chrome | 10 | Built but for §5.8's generic dialog, which nothing has needed yet |
| Sessions | 7 | List, rename, export and filter built; §6.3 needs a decision, §6.4 does not map |
| Sidebar | 3 | All three sections answered elsewhere; §7.2 needs a capture, not a rail |
| Theme | 3 | Switching built; §8.3's user themes need a decision, not a loader |
| Models/agents | 3 | Effort cycling and model browsing built; §9.2's shape does not transfer |

**Every entry now carries a verdict.** Forty-seven are built. The rest divide into three
kinds, and none of them is "not got round to it":

**Waiting on you — two decisions, each a promise rather than a feature.**
- **§6.3 Delete.** Proposed: delete Ducky's own conversations, refuse a provider's chat and
  say why. Unbuilt only because it is the one entry that destroys data.
- **§8.3 User themes.** The loader is easy; the question is what to do with a theme that
  fails the contrast floors Ducky's own palettes are held to — refuse, warn, or exempt.

**Waiting on a capture — two, and the same one.**
- **§2.4's routing** is fixed, but **§7.2 Todo** and **§4's Vibe coverage** both need the
  provider streams captured. See [capturing-provider-edits.md](capturing-provider-edits.md):
  four CLIs, one prompt each, and a `tee`. **This is still the sharpest edge on the
  product**, and now by a long way — everything around it is done.

**Answered, rather than pending — the entries whose premise did not survive contact.**
- **§9.2** agents, **§6.4** pins: both assume something Ducky does not have (a roster to
  pick from; concurrent sessions).
- **§5.3** which-key assumes a leader key; **§5.8**'s dialog was wanted by none of the five
  lists it named; **§7.1**'s rail has had all three of its sections answered elsewhere.
- **§3.9** timeline and **§6.6**'s remainder are answered by a *measurement*: a 26-event run
  draws in six lines, so an index of it would be longer than it is.

**What this exercise was actually worth.** Six of these entries were wrong about Ducky, and
finding out cost less than building them would have. Three were bugs hiding as features —
paste sending one prompt per line (§1.7), `/details` toggling protocol lines that were
collected and never drawn (§3.7), markdown parsing the inside of code fences (§3.6) — and
one was a lie the router told: it matched the *word* "diagram" and missed `@arch.svg`
(§2.4). The gap list is a claim about Ducky, and claims about Ducky are worth checking
against Ducky.

**Not on this list, and worth remembering:** quota-aware routing, the usage dashboard,
Stats, trust, and multi-provider handoff. opencode has none of them. The interface gap is
real, but it is not the axis Ducky competes on.
