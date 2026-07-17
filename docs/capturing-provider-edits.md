# Capturing provider edits

**Status:** not started. This is the work that makes `/diff` (see
[ui-gaps.md](ui-gaps.md) §4) tell the truth for every provider instead of two.

**Shape of the job:** mostly not programming. It is running four CLIs once each,
keeping what they print, and then writing a small parser against a real example.
The parser is an hour; getting the example is the task.

---

## Why this is blocked on a capture

`/diff` is fed by what each provider *says* it did — that was a deliberate choice
(see §4 in [ui-gaps.md](ui-gaps.md)) and the cost is that every provider says it
differently. Four transcoders currently extract no edits, so their changes do not
appear in the viewer at all.

They are not written because **nobody has seen what these providers emit when
they edit a file.** The four fixtures in `tests/fixtures/streams/` are real
captured runs and not one of them contains an edit, and the test suite never
invokes a model — by design (`docs/user-stories.md`, *Development*).

Writing the parsers from the vendors' documentation is the specific mistake
`src/transcode/codex_app_server.rs` exists to document:

> Ducky once ran the app-server's notifications through `super::codex` on the
> belief that the payloads matched. They do not, and nothing failed loudly.

A diff parser that is nearly right does not throw. It draws a plausible,
slightly-wrong diff, and a wrong diff is worse than no diff — the whole point of
the viewer is to be trusted about what changed on disk.

So: capture first, then parse.

---

## What already works, and what does not

| Transcoder | Invocation | Edits | Fixture with an edit |
|---|---|---|---|
| `claude.rs` | `claude -p --output-format stream-json` | ✅ built | ✗ — tested against hand-built JSON |
| `codex_app_server.rs` | `codex app-server` (interactive) | ✅ built | ✗ — tested against hand-built JSON |
| `codex.rs` | `codex exec --json` | ✗ **missing** | ✗ |
| `vibe.rs` | `vibe --prompt … --output streaming` | ✗ **missing** | ✗ |
| `acp.rs` | `vibe-acp` (interactive) | ✗ **missing** | ✗ |

Two things worth noticing in that table.

**A provider is not one format.** Codex and Vibe each have two, and which one a
turn uses depends on how it was run — the interactive transport when somebody is
there to answer a question, the one-shot pipe otherwise
(`provider/interactive/mod.rs::transport_for`). So today **Codex reports its
edits in the TUI and not under `ducky run`**, which is an inconsistency in the
same provider rather than a missing provider.

**Even the two that work have no captured evidence.** `claude.rs` and
`codex_app_server.rs` are tested against JSON written by hand from the field
names. That was enough to build on — Codex's contract is dumpable
(`codex app-server generate-json-schema`) and Claude's `Edit` shape is stable —
but a real fixture for each would turn "this is what we believe" into "this is
what it sent".

---

## Capturing

Do this in a scratch directory, not in a repo you care about: the point is to let
an agent really edit a file.

```sh
mkdir -p /tmp/ducky-capture && cd /tmp/ducky-capture
git init -q                       # Codex refuses to edit untracked directories
printf 'one\ntwo\nthree\n' > hello.txt
git add -A && git commit -qm one
```

Use a prompt that forces exactly one small edit to an existing file, so the
capture is short enough to read:

> Replace the word "two" with "TWO" in hello.txt. Change nothing else.

Then, per format — each of these costs one request against that subscription:

```sh
# Vibe, its own streaming format
vibe --prompt 'Replace the word "two" with "TWO" in hello.txt. Change nothing else.' \
  --output streaming | tee vibe_edit.jsonl

# Codex, the one-shot format `ducky run` uses
codex exec --json 'Replace the word "two" with "TWO" in hello.txt. Change nothing else.' \
  | tee codex_edit.jsonl
```

Reset the file between runs (`git checkout hello.txt`) so each provider is
editing the same thing.

### The awkward one: ACP

`vibe-acp` is not a one-shot pipe. It is a JSON-RPC **server** over stdio and
says nothing until a client initialises a session, so `tee` alone gets an empty
file. Two ways:

- **Drive it from Ducky and log.** Add a temporary `eprintln!` of every inbound
  line at the top of `transcode/acp.rs::line`, run Ducky against Vibe with a
  prompt that edits a file, and capture stderr. Remember to take it out.
- **Hand-drive the handshake.** `provider/interactive/acp.rs` already spells out
  the sequence Ducky sends; replaying it by hand into `vibe-acp` gets the same
  stream without touching Ducky.

The first is less work. **Vibe is not installed on this machine** — `vibe` and
`vibe-acp` are both absent — so this one needs a box that has it, or an install
first.

### What to keep

Trim each capture to the run itself and drop anything with a credential or a
path from your home directory in it — these become checked-in fixtures. The
existing four are the model for length: a couple of dozen lines.

```
tests/fixtures/streams/vibe_edit.jsonl
tests/fixtures/streams/codex_edit.jsonl
tests/fixtures/streams/vibe_acp_edit.jsonl
```

---

## Then the parser

Per transcoder, the change is small and there are two worked examples to copy.

**The shapes to fill in** are in `agent/event.rs`:

```rust
pub enum FileChange {
    Patch(String),                              // a real unified diff
    Replacement { before: String, after: String }, // a fragment, position unknown
    Written(String),                            // the whole file
    Deleted,
}
```

Pick the one the provider actually gives. **Do not upgrade a `Replacement` into a
`Patch` by re-reading the file** — `ui/diff/model.rs` deliberately drops the
line-number gutter for anything unpositioned, and the viewer heads those hunks
`@@ position not reported @@`. A guessed line number is read as a fact.

**The two patterns:**

- `codex_app_server.rs::edits` — the provider hands over a diff; take it.
- `claude.rs::tool_edits` — the provider describes a tool call; read the
  arguments of the tools whose shape you know, and return nothing for the rest.
  A tool Ducky has not heard of contributes no change; that is the honest answer
  rather than a parsed one.

**Report an edit when it lands, not when it is announced.** Both existing
transcoders hold the edit until the result says it applied — Claude in
`PendingCall::edits`, Codex by only reading `item/completed`. An edit the user
declined, or one that failed to match, is not a change to show.

**Per transcoder, roughly:**

1. Add a fixture test that runs the capture through `transcode_all` and asserts
   the `FileEdited` events it should produce.
2. Extract the edit, following whichever pattern fits.
3. Delete the `# No file edits` section from that file's module docs.
4. For `codex.rs`, check its `file_change` item against
   `codex_app_server.rs` — the app-server's is camelCase `fileChange` with
   `changes: [{path, kind, diff}]`, and the exec format is snake_case, but
   whether the payloads match is exactly the assumption that broke last time.

---

## Done when

- Each of the four transcoders emits `RunEvent::FileEdited` for a real captured
  edit, with a test against the fixture.
- The per-provider table in `README.md` ("Reviewing changes") says so, and the
  rows saying Vibe show nothing are gone.
- `ui-gaps.md` §4's note about the source's unevenness is narrowed to what is
  still true: Codex gives real diffs, Claude gives positionless fragments.
- `/diff` in a Ducky session driven by each provider in turn shows that
  provider's changes.

The last one is the only test that matters. The rest is how you get there.
