# The README demo

`assets/ducky-demo.gif` is not a mock-up. The terminal in it is Ducky's own
interface, recorded frame by frame; only the pond around it is drawn.

| | |
|---|---|
| **Real** | Every terminal frame. They are painted by `App::draw` through the `harness` feature's `TestScreen` — the same seam `tests/e2e_*.rs` use — so the routing decision, the handover card, the footer, and the quota bars are whatever the code does today. |
| **Scripted** | The providers. `recorder/record.rs` supplies three `AgentAdapter`s that narrate canned `RunEvent`s on a timer. No CLI is spawned, no token is spent, nothing touches the network or the machine's own Ducky data. Quota windows are seeded with `Fixture::with_quota`. |
| **Drawn** | The ducks, the pond, the captions and the end card, in `scene.js`. |

The story it tells is one Ducky really runs: a question is classified as
analysis and goes to Claude, the follow-up stays with Claude because Claude holds
the conversation, Claude reports `usage limit reached`, and the orchestrator puts
it in cooldown and re-runs the turn with Codex.

## Files

| File | What it is |
|---|---|
| `scene.js` | The whole animation as a pure function of time: `DEMO.renderAt(ms)` |
| `tape.js` | The recorded frames, written by `pack.py`. Generated — do not edit |
| `demo.html` | Open it in a browser to watch the loop live |
| `render.mjs` | Steps `demo.html` through headless Chrome and saves PNGs. No dependencies |
| `pack.py` | Packs the recorder's JSON into `tape.js` |
| `recorder/record.rs` | Drives the interface and dumps coloured frames |
| `recorder/harness.patch` | The four small additions to the test harness the recorder needs |

## Regenerating

Needs Node 22+, Chrome, ffmpeg, and JetBrains Mono (any monospace font works; the
box-drawing and the spinner are drawn rather than typeset, so borders stay joined).

**1. Record**, when the interface has changed. The recorder needs styled frames
and a way to script timing, which the harness does not offer, so it is applied
as a patch and taken off again:

```sh
git apply assets/demo/recorder/harness.patch
mkdir -p examples && cp assets/demo/recorder/record.rs examples/demo_record.rs

cargo run --example demo_record --features harness -- /tmp/story.json
DEMO_H=18 cargo run --example demo_record --features harness -- /tmp/panel.json panel
python3 assets/demo/pack.py /tmp/story.json /tmp/panel.json assets/demo/tape.js

git apply -R assets/demo/recorder/harness.patch && rm examples/demo_record.rs
```

`DEMO_TEXT=1` prints every frame as plain text, which is the quick way to read a
recording before rendering it.

**2. Render**, when the recording or the scene has changed:

```sh
node assets/demo/render.mjs frames /tmp/frames 20 2      # 400 PNGs, 20fps, 2x

ffmpeg -y -framerate 20 -i /tmp/frames/%04d.png -loop 0 -vf \
  "scale=1200:-1:flags=lanczos,split[a][b];[a]palettegen=max_colors=256:stats_mode=diff[p];[b][p]paletteuse=dither=none:diff_mode=rectangle" \
  assets/ducky-demo.gif

ffmpeg -y -framerate 20 -i /tmp/frames/%04d.png -vf "scale=1800:-2:flags=lanczos" \
  -c:v libx264 -pix_fmt yuv420p -crf 17 -preset slow -movflags +faststart \
  assets/ducky-demo.mp4

node assets/demo/render.mjs panel  assets/providers.png 2
node assets/demo/render.mjs social assets/social-preview.png 1
```

`node assets/demo/render.mjs still /tmp/frame.png 9000` saves the frame at one
moment, for checking a change without rendering all of it.

## Things worth keeping true

- **The loop closes.** The first frame is the title card, so the GIF has a poster
  wherever it does not autoplay, and the family swims back onto that same card
  at the end. Everything that moves on its own repeats every `LOOP` ms and the
  length is rounded up to it; frame 0 and the frame at `DEMO.duration` are
  identical.
- **A duckling says which providers work.** Each is drawn after its CLI — the
  Claude Code mascot with a bill, Codex's blue cloud and prompt, Mistral's bands
  and blocky M, Cursor's cube as a badge on a black duckling — so these are the
  provider's own colours, not the ones `src/ui/theme.rs` gives it in the
  interface. Draw a new one from the provider's published mark rather than from
  memory: the first Claude duckling wore a spark nobody recognised. A duckling
  for a provider Ducky cannot drive yet carries `soon: true` in `DUCKS`, which
  draws a tag over its head; Cursor wore one until its adapter landed. OpenCode
  has an adapter and no duckling yet.
- **Captions say what the code did.** "This one is analysis, so it goes to
  Claude" is `TaskKind::classify` and the default `strengths`; if routing
  changes, the caption changes with it.
