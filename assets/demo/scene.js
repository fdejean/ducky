// The README demo: a mama duck, her ducklings, and Ducky's real interface.
//
// Everything is a pure function of time. `renderAt(ms)` paints one frame, so
// render.mjs can step through the animation and capture it without a clock.
//
// The terminal is not drawn by hand: tape.js holds frames recorded from the
// real interface (see README.md beside this file), and this replays them.

const W = 1200;
const H = 836;
const MONO = '"JetBrainsMono Nerd Font Mono", "JetBrains Mono", "DejaVu Sans Mono", monospace';

const C = {
  page: "#07090c",
  term: "#0a0a0a",
  chrome: "#161616",
  chromeEdge: "#2b2b2b",
  text: "#eeeeee",
  muted: "#808080",
  peach: "#fab283",
  water: "#0c1f28",
  waterDeep: "#091820",
  ripple: "#1b4553",
  rippleBright: "#2c6475",
  success: "#7fd88f",
};

// ---------------------------------------------------------------- sprites

const MAMA = [
  "..............HBBBB.......",
  ".............HBBBBBBB.....",
  "............HBBBBBBBBB....",
  "............BBBBBBKWBB....",
  "............BBBBBBKKBBOOO.",
  "............BBBBBBBBBBOOOO",
  ".............BBBBBBBBDDDD.",
  "..............BBBBBB......",
  "H............BBBBBBB......",
  "HB.........BBBBBBBBBB.....",
  "BBB.....BBBBBBBBBBBBBB....",
  "BBBBBBBBBBBBBBBBBBBBBB....",
  ".BBBBBBSSSSSSSBBBBBBBB....",
  ".BBBBBSSSSSSSSSBBBBBBB....",
  "..BBBBBSSSSSSSBBBBBBB.....",
  "..BBBBBBBSSSSBBBBBBBB.....",
  "...BBBBBBBBBBBBBBBBB......",
  "....SSBBBBBBBBBBBSS.......",
  "......SSSSSSSSSSS.........",
];

// Four ducklings, each drawn after the CLI it stands for, so the label under it
// is confirming a guess rather than supplying one.

// Claude: the Claude Code mascot's block, clay and tall eyes on a duckling's
// frame. It swims in profile behind mama like the rest; its head is turned a
// little, so both eyes show, and the stub for a tail and the four legs under
// the water are the mascot's.
const CLAUDE = [
  ".........B.....",
  "......BBBBBB...",
  "......BBBBBB...",
  "......BBKBKBOO.",
  "......BBKBKBDD.",
  "......BBBBBB...",
  "..BBBBBBBBBB...",
  "BBBBBBBBBBBB...",
  "BBBBBWWWBBBB...",
  "..BBBWWWBBBB...",
  "..SSSSSSSSSS...",
  "...B.B..B.B....",
  "...B.B..B.B....",
];
const CLAUDE_ASLEEP = CLAUDE.map((row, at) => (at === 3 ? "......BBBBBBOO." : at === 4 ? "......BKKBKKDD." : row));

// Codex: its cloud, lavender down to blue, with the prompt on its side.
const CODEX = [
  ".......H111....",
  "......H11111...",
  "......1111K1OO.",
  "..11..111111OD.",
  ".2222..22222...",
  "222222.222222..",
  "2222222222222..",
  "3333W33333333..",
  ".3333W3333333..",
  ".444W4WWW444...",
  "..444444444....",
  "...5555555.....",
  "....SSSSS......",
];

// Vibe: Mistral's bands, yellow down to red, and its blocky M.
const VIBE = [
  ".......H111....",
  "......H11111...",
  "......1111K1OO.",
  "......222222OD.",
  ".......22222...",
  "3....3333333...",
  "33..333333333..",
  "3333M333M3333..",
  ".444MM4MM4444..",
  ".444M4M4M4444..",
  "..5555555555...",
  "...55555555....",
  "....SSSSSS.....",
];

// Cursor: a black duckling, the same shape as its siblings, wearing the logo
// where a wing would be. The rim is what lets a black duck show on a dark
// pond. The logo is its own small sprite, drawn at half the duck's pixel size:
// at the duck's own resolution six facets do not stay a cube, and at half of
// it they do.
const CURSOR = [
  ".......EEEE....",
  "......EBBBBE...",
  "......EBBBKBOO.",
  "......EBBBBBo..",
  ".......EBBBE...",
  "E....EEBBBBE...",
  "EE..EBBBBBBBE..",
  "EBEEBBBBBBBBE..",
  ".EBBBBBBBBBBE..",
  ".EBBBBBBBBBBE..",
  "..EBBBBBBBBE...",
  "...EBBBBBBE....",
  "....EEEEEE.....",
];

const CURSOR_CUBE = [
  ".....G.....",
  "...GGGDD...",
  ".GGGGGDDDD.",
  "WWWWWWWWWWW",
  "DDWWWWWWWLD",
  "DDDDWWWLLLD",
  "DDDDDWLLLDD",
  "DDDDGLLLLDD",
  "DDGGGLLLGDD",
  "GGGGGLLGGGG",
  ".GGGGLLGGG.",
  "...GGLGG...",
  ".....L.....",
];

const CHECK = [
  "......#",
  ".....##",
  "#...##.",
  "##.##..",
  ".###...",
  "..#....",
];

const STAR = [
  "...#...",
  "...#...",
  "#######",
  ".#####.",
  "..###..",
  ".##.##.",
  ".#...#.",
];

const ZED = [
  "#####",
  "...#.",
  "..#..",
  ".#...",
  "#####",
];

// What the scene needs to know about a duck beyond its picture: `crown` is the
// column over the middle of its head, `eye` the pixel to close when it sleeps
// (or `asleep`, a whole second sprite), `sunk` how many rows sit under water,
// and `lean` how far its label shifts off centre to sit under the body rather
// than the bill. `soon` marks a duckling Ducky cannot drive yet: it swims with
// the family and is never called on.
const SIDE = { crown: 8.5, eye: [10, 2], sunk: 1.3, lean: 1 };
const DUCKS = [
  {
    id: "mama",
    label: "ducky",
    ink: "#fab283",
    sprite: MAMA,
    pal: { B: "#fab283", S: "#e0905a", H: "#ffd6b3", O: "#ff8f3f", D: "#d9661a" },
    crown: 17,
    sunk: 2,
    lean: 2,
  },
  {
    id: "claude",
    label: "claude",
    ink: "#e58e70",
    sprite: CLAUDE,
    asleep: CLAUDE_ASLEEP,
    pal: { B: "#d97757", S: "#b9603f", W: "#c4633f", H: "#f0a58a", O: "#ffcf4a", D: "#efa63a" },
    crown: 9,
    sunk: 2,
    lean: 1.5,
  },
  {
    id: "codex",
    label: "codex",
    ink: "#a3acff",
    sprite: CODEX,
    pal: { 1: "#b1a7ff", 2: "#94a2ff", 3: "#7a9dff", 4: "#5670ff", 5: "#3941ff", H: "#dcd6ff", S: "#2a2fc4", W: "#ffffff", K: "#17173a", O: "#ffb347", D: "#e08a2b" },
    ...SIDE,
  },
  {
    id: "vibe",
    label: "vibe",
    ink: "#ff9a2e",
    sprite: VIBE,
    pal: { 1: "#ffd800", 2: "#ffaf00", 3: "#ff8205", 4: "#fa500f", 5: "#e10500", H: "#ffec80", S: "#a80400", M: "#1b1206", O: "#e10500", D: "#a80400" },
    ...SIDE,
  },
  {
    id: "cursor",
    label: "cursor",
    ink: "#c4c4c4",
    sprite: CURSOR,
    // The greys are the icon's own. `at` is where its corner sits on the duck,
    // in the duck's pixels; `zoom` is how its pixels compare with the duck's.
    badge: { sprite: CURSOR_CUBE, pal: { W: "#ffffff", L: "#e3e3e3", G: "#939393", D: "#444444" }, at: [4, 5], zoom: 0.5 },
    pal: { B: "#1e1f24", E: "#4a4b54", K: "#ffffff", O: "#ffffff", o: "#b9b9bd", H: "#e3e3e3" },
    ...SIDE,
  },
];

// The same palette with the colour let out of it: a provider that has run out.
function dull(pal) {
  const out = {};
  for (const [key, hex] of Object.entries(pal)) {
    const [r, g, b] = [1, 3, 5].map((at) => parseInt(hex.slice(at, at + 2), 16));
    const grey = 0.3 * r + 0.59 * g + 0.11 * b;
    out[key] = `#${[r, g, b].map((c) => Math.round((c * 0.3 + grey * 0.7) * 0.6).toString(16).padStart(2, "0")).join("")}`;
  }
  return out;
}

// Left edge and pixel size of each duck: on the pond, then in the band above
// the terminal. Mama leads, facing right. Every scale is an even number,
// because one badge is drawn at half of it and half a pixel is a blur.
const POND = { water: 628, scale: 8, x: { cursor: 184, vibe: 340, codex: 496, claude: 652, mama: 808 } };
const BAND = { water: 124, scale: 6, depth: 40, x: { cursor: 24, vibe: 128, codex: 232, claude: 336, mama: 440 } };

// The card GitHub shows when the repository is shared: the pond, still.
const CARD = { water: 458, scale: 8, x: { cursor: 240, vibe: 390, codex: 540, claude: 690, mama: 840 } };

// Where the family is: `k` runs from the pond (0) to the band (1).
function between(k) {
  return {
    band: k === 1,
    scale: lerp(POND.scale, BAND.scale, k),
    water: lerp(POND.water, BAND.water, k),
    x: (id) => lerp(POND.x[id], BAND.x[id], k),
    tag: lerp(21, 15, k),
    drop: lerp(40, 29, k),
  };
}

// ---------------------------------------------------------------- timeline

const story = window.TAPE.story;
const SPEED = 1.12; // the tape plays slightly faster than it was recorded
const SWIM = 1300; // how long one duck takes to cross onto the pond
const T = {
  morph: 1650, // the title card has been read; the pond shrinks into the band
  morphEnd: 2350,
  tape: 2200, // tape time zero
};
const g = (tapeMs) => T.tape + tapeMs / SPEED;

const texts = story.frames.map((frame) =>
  frame.r.map((row) => story.rows[row].map((run) => (typeof run[0] === "string" ? run[0] : run[0].join(""))).join("")).join("\n"),
);
function firstFrame(after, needle) {
  for (let i = 0; i < story.frames.length; i++) {
    if (story.frames[i].t >= after && texts[i].includes(needle)) return story.frames[i].t;
  }
  throw new Error(`the tape never shows ${needle}`);
}
const M = story.marks;
const E = {
  ask1: g(M.ask),
  claude1: g(firstFrame(M.turn1, "primary · claude")),
  claude1Done: g(M.answered1),
  ask2: g(M.ask2),
  claude2: g(M.turn2) + 120,
  failover: g(firstFrame(M.turn2, "out of quota")),
  codex: g(firstFrame(M.turn2, "primary · codex")),
  codexDone: g(M.answered2),
};
T.card = E.codexDone + 1500; // the end card comes up over the finished turn
// The loop closes where it opened: the family swims off, then back onto the
// pond under the title. Everything that moves on its own repeats every LOOP
// ms, so the length is rounded up to that and the last frame meets the first.
const LOOP = 4000;
const ARRIVE = SWIM + 4 * 110 + 60;
T.end = Math.ceil((T.card + 2500 + ARRIVE) / LOOP) * LOOP;
T.return = T.end - ARRIVE; // the pond again, empty, and the family on its way
T.leave = T.return - 900;
const TAPE_STOP = (T.card - T.tape) * SPEED + 400;

const TAGLINE = "One mama duck for all your coding agents.";
const REACH = "Claude Code · Codex · Mistral Vibe — on the subscriptions you already pay for";

const CAPTIONS = [
  [T.morphEnd - 150, "One prompt box.", "Claude Code, Codex and Mistral Vibe behind it."],
  [E.claude1 - 100, "Ducky picks the agent.", "This one is analysis, so it goes to Claude."],
  [E.claude2, "The follow-up stays with Claude…", "it already holds the conversation."],
  [E.failover, "…until Claude runs out of quota.", "Codex takes over, conversation and all."],
  [E.codexDone + 150, "Nothing lost. Nothing retyped.", "You just keep working."],
];

// ---------------------------------------------------------------- helpers

const clamp = (v, lo = 0, hi = 1) => Math.min(hi, Math.max(lo, v));
const lerp = (a, b, k) => a + (b - a) * k;
const ease = (k) => (k < 0.5 ? 4 * k * k * k : 1 - Math.pow(-2 * k + 2, 3) / 2);
const easeOut = (k) => 1 - Math.pow(1 - k, 3);
const span = (t, from, to) => clamp((t - from) / (to - from));

const canvas = document.getElementById("stage");
const ctx = canvas.getContext("2d");
const DPR = window.devicePixelRatio || 1;
canvas.width = W * DPR;
canvas.height = H * DPR;
canvas.style.width = `${W}px`;
canvas.style.height = `${H}px`;

const PIXEL = { K: "#141414" };
const stamps = new Map();
function stamp(rows, pal) {
  const key = rows.join("") + JSON.stringify(pal);
  if (!stamps.has(key)) {
    const tile = document.createElement("canvas");
    tile.width = rows[0].length;
    tile.height = rows.length;
    const paint = tile.getContext("2d");
    rows.forEach((row, j) => {
      Array.from(row).forEach((pixel, i) => {
        const colour = pal[pixel] || PIXEL[pixel];
        if (!colour) return;
        paint.fillStyle = colour;
        paint.fillRect(i, j, 1, 1);
      });
    });
    stamps.set(key, tile);
  }
  return stamps.get(key);
}

// Painted at one canvas pixel per sprite pixel and scaled up unsmoothed, so no
// zoom can open a seam between two of them.
function sprite(rows, pal, x, y, s, alpha = 1) {
  ctx.imageSmoothingEnabled = false;
  ctx.globalAlpha = alpha;
  ctx.drawImage(stamp(rows, pal), Math.round(x), Math.round(y), Math.round(rows[0].length * s), Math.round(rows.length * s));
  ctx.globalAlpha = 1;
}

function mono(size, weight = 400) {
  ctx.font = `${weight} ${size}px ${MONO}`;
}

// ---------------------------------------------------------------- terminal

const CELL_W = 12;
const CELL_H = 24;
const FONT = 20;
const BASELINE = 18;
const TERM = { x: 72, y: 172, w: 1056, bar: 34, pad: 12 };
TERM.h = TERM.bar + TERM.pad * 2 + story.height * CELL_H;
const GRID = { x: TERM.x + (TERM.w - story.width * CELL_W) / 2, y: TERM.y + TERM.bar + TERM.pad };

function frameAt(tape, ms) {
  const frames = tape.frames;
  let lo = 0;
  let hi = frames.length - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (frames[mid].t <= ms) lo = mid;
    else hi = mid - 1;
  }
  return frames[lo];
}

// Box-drawing: which of the four arms a glyph has, as [up, right, down, left].
const BOX = {
  "─": [0, 1, 0, 1], "│": [1, 0, 1, 0], "┌": [0, 1, 1, 0], "┐": [0, 0, 1, 1],
  "└": [1, 1, 0, 0], "┘": [1, 0, 0, 1], "├": [1, 1, 1, 0], "┤": [1, 0, 1, 1],
  "┬": [0, 1, 1, 1], "┴": [1, 1, 0, 1], "┼": [1, 1, 1, 1],
};

function glyph(symbol, x, y, colour, bold) {
  ctx.fillStyle = colour;
  const arms = BOX[symbol];
  if (arms) {
    // Drawn, not typeset, so borders join without a seam between rows.
    const cx = x + CELL_W / 2;
    const cy = y + CELL_H / 2;
    const w = 1.5;
    if (arms[0]) ctx.fillRect(cx - w / 2, y, w, CELL_H / 2 + w / 2);
    if (arms[2]) ctx.fillRect(cx - w / 2, cy - w / 2, w, CELL_H / 2 + w / 2);
    if (arms[1]) ctx.fillRect(cx - w / 2, cy - w / 2, CELL_W / 2 + w / 2, w);
    if (arms[3]) ctx.fillRect(x, cy - w / 2, CELL_W / 2 + w / 2, w);
    return;
  }
  if (symbol === "█") {
    ctx.fillRect(x, y, CELL_W, CELL_H);
    return;
  }
  if (symbol === "░") {
    ctx.globalAlpha = 0.25;
    ctx.fillRect(x, y, CELL_W, CELL_H);
    ctx.globalAlpha = 1;
    return;
  }
  const code = symbol.codePointAt(0);
  if (code >= 0x2800 && code <= 0x28ff) {
    // Braille, as dots: the spinner is the one glyph every font draws differently.
    const bits = code - 0x2800;
    const dots = [[0, 0, 1], [0, 1, 2], [0, 2, 4], [1, 0, 8], [1, 1, 16], [1, 2, 32], [0, 3, 64], [1, 3, 128]];
    for (const [col, row, bit] of dots) {
      if (!(bits & bit)) continue;
      ctx.beginPath();
      ctx.arc(x + 3.4 + col * 5.2, y + 5.5 + row * 4.4, 1.7, 0, Math.PI * 2);
      ctx.fill();
    }
    return;
  }
  mono(FONT, bold ? 700 : 400);
  if (code < 0x80) {
    ctx.fillText(symbol, x, y + BASELINE);
    return;
  }
  // Anything a fallback font may draw at its own width sits centred in its cell.
  const width = ctx.measureText(symbol).width;
  ctx.fillText(symbol, x + (CELL_W - width) / 2, y + BASELINE);
}

function drawGrid(tape, frame, ox, oy, cursorOn) {
  ctx.textBaseline = "alphabetic";
  for (let r = 0; r < frame.r.length; r++) {
    const y = oy + r * CELL_H;
    let col = 0;
    for (const [cells, fg, bg, flags] of tape.rows[frame.r[r]]) {
      const list = typeof cells === "string" ? Array.from(cells) : cells;
      if (bg && bg !== C.term) {
        ctx.fillStyle = bg;
        ctx.fillRect(ox + col * CELL_W, y, list.length * CELL_W, CELL_H);
      }
      for (const symbol of list) {
        if (symbol !== " " && symbol !== "") glyph(symbol, ox + col * CELL_W, y, fg || C.text, flags & 1);
        col += 1;
      }
    }
  }
  if (frame.c && cursorOn) {
    ctx.fillStyle = C.peach;
    ctx.fillRect(ox + frame.c[0] * CELL_W, oy + frame.c[1] * CELL_H + 2, CELL_W - 1, CELL_H - 4);
  }
}

function roundRect(x, y, w, h, r) {
  ctx.beginPath();
  ctx.roundRect(x, y, w, h, r);
}

function drawTerminal(t, y, alpha) {
  if (alpha <= 0) return;
  ctx.save();
  ctx.globalAlpha = alpha;
  ctx.translate(0, y - TERM.y);
  roundRect(TERM.x, TERM.y, TERM.w, TERM.h, 12);
  ctx.fillStyle = C.term;
  ctx.fill();
  ctx.save();
  roundRect(TERM.x, TERM.y, TERM.w, TERM.h, 12);
  ctx.clip();
  ctx.fillStyle = C.chrome;
  ctx.fillRect(TERM.x, TERM.y, TERM.w, TERM.bar);
  ctx.restore();
  roundRect(TERM.x + 0.5, TERM.y + 0.5, TERM.w - 1, TERM.h - 1, 12);
  ctx.strokeStyle = C.chromeEdge;
  ctx.lineWidth = 1;
  ctx.stroke();
  ["#ff5f57", "#febc2e", "#28c840"].forEach((colour, i) => {
    ctx.fillStyle = colour;
    ctx.beginPath();
    ctx.arc(TERM.x + 22 + i * 20, TERM.y + TERM.bar / 2, 6, 0, Math.PI * 2);
    ctx.fill();
  });
  mono(14, 500);
  ctx.fillStyle = C.muted;
  ctx.textAlign = "center";
  ctx.fillText("ducky", TERM.x + TERM.w / 2, TERM.y + TERM.bar / 2 + 5);
  ctx.textAlign = "left";

  const tapeMs = clamp((t - T.tape) * SPEED, 0, TAPE_STOP);
  const frame = frameAt(story, tapeMs);
  // The caret blinks at rest and stays lit while keys are landing.
  const typing = (tapeMs > M.ask && tapeMs < M.turn1) || (tapeMs > M.ask2 && tapeMs < M.turn2);
  drawGrid(story, frame, GRID.x, GRID.y, typing || Math.floor(t / 530) % 2 === 0);
  ctx.restore();
}

// ---------------------------------------------------------------- the pond

function drawWater(t, top, bottom, from = 0, to = W) {
  ctx.fillStyle = C.water;
  ctx.fillRect(from, top, to - from, bottom - top);
  ctx.fillStyle = C.waterDeep;
  ctx.fillRect(from, top + Math.min(26, (bottom - top) * 0.7), to - from, Math.max(0, bottom - top - 26));
  // Slow ripples: short dashes that drift left, as if the family were moving.
  for (let row = 0; row < 12; row++) {
    const y = top + 6 + row * 22;
    if (y > bottom - 4) break;
    const step = 96 + (row % 3) * 20;
    const drift = ((t % LOOP) / LOOP) * step * 2;
    ctx.fillStyle = row === 0 ? C.rippleBright : C.ripple;
    ctx.globalAlpha = row === 0 ? 0.9 : 0.55;
    for (let x = from - step * 2 + ((row * 37) % 96) - drift; x < to; x += step) {
      ctx.fillRect(Math.round(x), y, 28 - (row % 2) * 10, 2);
    }
  }
  ctx.globalAlpha = 1;
}

// What each duck is doing at `t`.
function mood(id, t) {
  // Back on the pond the story has not happened yet.
  if (t >= T.return) return { kind: "idle", since: 0 };
  if (id === "claude") {
    if (t >= E.failover) return { kind: "asleep", since: E.failover };
    if (t >= E.claude2) return { kind: "working", since: E.claude2 };
    if (t >= E.claude1Done && t < E.claude1Done + 1300) return { kind: "done", since: E.claude1Done };
    if (t >= E.claude1 && t < E.claude1Done) return { kind: "working", since: E.claude1 };
  }
  if (id === "codex") {
    if (t >= E.codexDone && t < E.codexDone + 1500) return { kind: "done", since: E.codexDone };
    if (t >= E.codex && t < E.codexDone) return { kind: "working", since: E.codex };
  }
  return { kind: "idle", since: 0 };
}

function drawFamily(t, where) {
  const { scale, water } = where;
  const back = t >= T.return;
  const leaving = back ? 0 : ease(span(t, T.leave, T.return)) * 1400;

  DUCKS.forEach((duck, order) => {
    // Follow the leader: each one arrives a beat behind the one in front.
    const arrive = back ? easeOut(span(t, T.return + order * 110, T.return + SWIM + order * 110)) : 1;
    const x = where.x(duck.id) - (1 - arrive) * 1100 + leaving;
    const state = mood(duck.id, t);
    const asleep = state.kind === "asleep";
    const picture = asleep && duck.asleep ? duck.asleep : duck.sprite;
    const rows = picture.length;
    const { sunk } = duck;

    // Bobbing, a whole pixel at a time, each on its own beat.
    let lift = Math.sin((t / 2000) * Math.PI * 2 + order * 1.7) > 0.25 ? 1 : 0;
    if (state.kind === "working") {
      const since = t - state.since;
      // Two hops when called on, then a quicker bob while it works.
      lift = since < 520 ? Math.round(Math.abs(Math.sin((since / 260) * Math.PI)) * 4) : Math.sin(t / 150) > 0 ? 1 : 0;
    }
    if (state.kind === "asleep") lift = 0;
    const y = water - (rows - sunk) * scale - lift * scale;
    const fade = asleep ? lerp(1, 0.75, span(t, state.since, state.since + 500)) : 1;
    const pal = asleep ? dull(duck.pal) : duck.pal;
    sprite(picture, pal, x, y, scale, fade);
    if (duck.badge) {
      const { sprite: mark, pal: inks, at, zoom } = duck.badge;
      sprite(mark, asleep ? dull(inks) : inks, x + at[0] * scale, y + at[1] * scale, scale * zoom, fade);
    }
    if (asleep && !duck.asleep) {
      // A closed eye, for a duck with no sleeping picture of its own.
      const [col, row] = duck.eye;
      ctx.fillStyle = pal.B;
      ctx.fillRect(Math.round(x + col * scale), Math.round(y + row * scale), Math.ceil(scale), Math.ceil(scale));
      ctx.fillStyle = "#1c1c1c";
      ctx.fillRect(Math.round(x + (col - 1) * scale), Math.round(y + (row + 0.6) * scale), Math.ceil(scale * 2), Math.ceil(scale * 0.4));
    }

    // The water closes over whatever sits below the line.
    ctx.fillStyle = C.water;
    ctx.globalAlpha = 0.82;
    ctx.fillRect(Math.round(x - scale), water, duck.sprite[0].length * scale + scale * 2, sunk * scale + scale);
    ctx.globalAlpha = 1;
    ctx.fillStyle = C.rippleBright;
    const wide = duck.sprite[0].length * scale;
    const wobble = Math.floor(t / 400 + order) % 2;
    ctx.fillRect(Math.round(x - scale * (1 + wobble)), water, Math.round(scale * 2.5), Math.max(2, scale / 2));
    ctx.fillRect(Math.round(x + wide - scale * (1.5 - wobble)), water, Math.round(scale * 2.5), Math.max(2, scale / 2));

    // Name tags.
    if (duck.label) {
      mono(where.tag, 700);
      ctx.textAlign = "center";
      ctx.fillStyle = asleep ? "#6a6a6a" : duck.ink;
      const shown = back ? span(t, T.return + SWIM - 300 + order * 90, T.return + SWIM + 60 + order * 90) : 1;
      ctx.globalAlpha = shown;
      const tag = asleep ? "no quota" : duck.label;
      ctx.fillText(tag, x + wide / 2 - scale * duck.lean, water + where.drop);
      if (duck.soon) {
        // Not hatched into an adapter yet, and the picture says so.
        const size = Math.round(scale * 2.3);
        mono(size, 700);
        const width = Math.round(ctx.measureText("soon").width) + size;
        const left = Math.round(x + duck.crown * scale - width / 2);
        const top = Math.round(y - size * 2.1);
        roundRect(left + 0.5, top + 0.5, width, size + 7, (size + 7) / 2);
        ctx.fillStyle = "#15161a";
        ctx.fill();
        ctx.strokeStyle = "#5c5d66";
        ctx.lineWidth = 1;
        ctx.stroke();
        ctx.fillStyle = "#c9cad2";
        ctx.fillText("soon", left + width / 2, top + size + 1.5);
      }
      ctx.globalAlpha = 1;
      ctx.textAlign = "left";
    }

    // What it is up to, above its head.
    const head = { x: x + duck.crown * scale, y: y - 5 * scale };
    if (state.kind === "working" && t - state.since > 520) {
      const beat = Math.floor((t - state.since) / 180) % 4;
      for (let dot = 0; dot < 3; dot++) {
        ctx.fillStyle = duck.pal.H;
        ctx.globalAlpha = dot < beat ? 1 : 0.28;
        ctx.fillRect(Math.round(head.x - 11 + dot * 11), Math.round(head.y + 6), 6, 6);
      }
      ctx.globalAlpha = 1;
    }
    if (state.kind === "done") {
      const pop = easeOut(span(t, state.since, state.since + 220));
      sprite(CHECK, { "#": C.success }, head.x - 12, head.y + 8 - pop * 6, 3, pop * (1 - span(t, state.since + 1000, state.since + 1300)));
    }
    if (asleep) {
      for (let z = 0; z < 2; z++) {
        const phase = ((t - state.since) / 1400 + z * 0.5) % 1;
        sprite(ZED, { "#": "#a8a8a8" }, head.x + 10 + phase * 16 + z * 5, head.y + 16 - phase * 24, 2 + z, Math.sin(phase * Math.PI));
      }
    }
  });

  // Mama calls the next duckling up, by name.
  for (const [at, who] of [[E.claude1 - 250, "claude"], [E.failover + 80, "codex"]]) {
    const life = span(t, at, at + 1300);
    if (life <= 0 || life >= 1 || !where.band) continue;
    const pop = easeOut(clamp(life * 6)) * (1 - clamp((life - 0.85) / 0.15));
    mono(16, 800);
    const label = `${who}!`;
    const width = Math.round(ctx.measureText(label).width) + 26;
    const bx = BAND.x.mama + 12 * BAND.scale - width;
    const by = 6 - (1 - pop) * 4;
    ctx.globalAlpha = pop;
    ctx.fillStyle = C.text;
    roundRect(bx, by, width, 30, 9);
    ctx.fill();
    ctx.beginPath();
    ctx.moveTo(bx + width - 22, by + 28);
    ctx.lineTo(bx + width + 4, by + 42);
    ctx.lineTo(bx + width - 6, by + 22);
    ctx.fill();
    ctx.fillStyle = "#151515";
    ctx.textAlign = "center";
    ctx.fillText(label, bx + width / 2, by + 21);
    ctx.textAlign = "left";
    ctx.globalAlpha = 1;
  }
}

function drawCaption(t) {
  for (let i = 0; i < CAPTIONS.length; i++) {
    const [from, head, sub] = CAPTIONS[i];
    const until = i + 1 < CAPTIONS.length ? CAPTIONS[i + 1][0] : T.card + 200;
    if (t < from || t >= until) continue;
    const inK = easeOut(span(t, from, from + 260));
    const outK = span(t, until - 160, until);
    ctx.globalAlpha = inK * (1 - outK);
    const x = 620 + (1 - inK) * 14;
    mono(27, 800);
    ctx.fillStyle = C.text;
    ctx.fillText(head, x, 70);
    mono(17, 400);
    ctx.fillStyle = "#9a9a9a";
    ctx.fillText(sub, x, 102);
    ctx.globalAlpha = 1;
  }
}

function drawTitle(t, cx, y, size = 1) {
  const back = t >= T.return;
  const rise = back ? easeOut(span(t, T.return + 200, T.return + 750)) : 1;
  const tag = back ? easeOut(span(t, T.return + 700, T.return + 1200)) : 1;
  const alpha = back ? 1 : 1 - span(t, T.morph - 100, T.morph + 250);
  if (alpha <= 0) return;
  ctx.textAlign = "center";
  ctx.globalAlpha = alpha * rise;
  mono(138 * size, 800);
  ctx.fillStyle = C.peach;
  ctx.fillText("ducky", cx, y + (1 - rise) * 18);
  ctx.globalAlpha = alpha * tag;
  mono(30 * size, 700);
  ctx.fillStyle = C.text;
  ctx.fillText(TAGLINE, cx, y + 74 * size + (1 - tag) * 10);
  ctx.globalAlpha = 1;
  ctx.textAlign = "left";
}

function drawCard(t) {
  const k = easeOut(span(t, T.card, T.card + 380));
  if (k <= 0) return;
  ctx.globalAlpha = 0.94 * k;
  ctx.fillStyle = C.page;
  ctx.fillRect(0, BAND.water + BAND.depth, W, H);
  ctx.globalAlpha = k;
  ctx.textAlign = "center";
  mono(118, 800);
  ctx.fillStyle = C.peach;
  ctx.fillText("ducky", W / 2, 424 + (1 - k) * 14);
  mono(29, 700);
  ctx.fillStyle = C.text;
  ctx.fillText(TAGLINE, W / 2, 492 + (1 - k) * 10);
  mono(19, 400);
  ctx.fillStyle = "#9a9a9a";
  ctx.fillText(REACH, W / 2, 538);
  const cta = easeOut(span(t, T.card + 450, T.card + 800));
  ctx.globalAlpha = k * cta;
  mono(24, 700);
  const label = "github.com/fdejean/ducky";
  const text = ctx.measureText(label).width;
  const width = text + 104;
  roundRect(W / 2 - width / 2, 588, width, 56, 28);
  ctx.fillStyle = C.peach;
  ctx.fill();
  ctx.fillStyle = "#151515";
  ctx.textAlign = "left";
  ctx.fillText(label, W / 2 - text / 2 + 16, 624);
  sprite(STAR, { "#": "#151515" }, W / 2 - text / 2 - 20, 606, 3, k * cta);
}

// ---------------------------------------------------------------- a frame

function renderAt(ms) {
  const t = clamp(ms, 0, T.end);
  ctx.setTransform(DPR, 0, 0, DPR, 0, 0);
  ctx.globalAlpha = 1;
  ctx.fillStyle = C.page;
  ctx.fillRect(0, 0, W, H);

  // 0 on the pond, 1 in the band above the terminal.
  const k = t >= T.return ? 0 : ease(span(t, T.morph, T.morphEnd));
  const water = lerp(POND.water, BAND.water, k);
  const waterBottom = lerp(H, BAND.water + BAND.depth, k);

  drawTitle(t, W / 2, 312);
  drawTerminal(t, lerp(H + 20, TERM.y, k), k);
  drawWater(t, water, waterBottom);
  drawFamily(t, between(k));
  if (k === 1) drawCaption(t);
  if (t < T.return) drawCard(t);

  // Through black between the end card and the pond.
  const dark = t < T.return ? span(t, T.return - 300, T.return) : 1 - span(t, T.return, T.return + 320);
  if (dark > 0) {
    ctx.globalAlpha = dark;
    ctx.fillStyle = C.page;
    ctx.fillRect(0, 0, W, H);
    ctx.globalAlpha = 1;
  }
}

// The same title card, cut to the shape GitHub's social preview wants.
function renderSocial() {
  const w = 1280;
  const h = 640;
  canvas.width = w * DPR;
  canvas.height = h * DPR;
  canvas.style.width = `${w}px`;
  canvas.style.height = `${h}px`;
  ctx.setTransform(DPR, 0, 0, DPR, 0, 0);
  ctx.fillStyle = C.page;
  ctx.fillRect(0, 0, w, h);
  drawTitle(0, w / 2, 176, 0.92);
  mono(20, 400);
  ctx.textAlign = "center";
  ctx.fillStyle = "#9a9a9a";
  ctx.fillText(REACH, w / 2, 290);
  ctx.textAlign = "left";
  drawWater(0, CARD.water, h, 0, w);
  drawFamily(0, { band: false, scale: CARD.scale, water: CARD.water, x: (id) => CARD.x[id], tag: 21, drop: 40 });
  return { width: w, height: h };
}

// A single still of the providers panel, for the README.
function renderPanel() {
  const panel = window.TAPE.panel;
  const frame = panel.frames[panel.frames.length - 1];
  const pad = 20;
  const w = panel.width * CELL_W + pad * 2;
  const h = panel.height * CELL_H + pad * 2;
  canvas.width = w * DPR;
  canvas.height = h * DPR;
  canvas.style.width = `${w}px`;
  canvas.style.height = `${h}px`;
  ctx.setTransform(DPR, 0, 0, DPR, 0, 0);
  ctx.fillStyle = C.term;
  ctx.fillRect(0, 0, w, h);
  drawGrid(panel, frame, pad, pad, false);
  return { width: w, height: h };
}

window.DEMO = { duration: T.end, width: W, height: H, renderAt, renderPanel, renderSocial, events: E, timeline: T };
// Opened in a browser it simply plays; render.mjs asks for `?capture` and steps
// through the frames itself.
if (!new URLSearchParams(location.search).has("capture")) {
  const began = performance.now();
  const loop = () => {
    renderAt((performance.now() - began) % T.end);
    requestAnimationFrame(loop);
  };
  loop();
}
