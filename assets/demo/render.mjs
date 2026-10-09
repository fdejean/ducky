// Steps demo.html through its timeline in headless Chrome and saves each frame.
//
//   node render.mjs frames <out-dir> [fps] [scale]   every frame, as PNG
//   node render.mjs still <out.png> <ms> [scale]     one frame
//   node render.mjs panel <out.png> [scale]          the providers panel
//   node render.mjs social <out.png> [scale]         the 1280x640 social card
//
// No dependencies: Chrome is driven over the DevTools protocol with Node's own
// WebSocket. Set CHROME to use a browser other than `google-chrome`.

import { spawn } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const [mode = "frames", target = "frames", ...rest] = process.argv.slice(2);

async function launch(scale) {
  const profile = mkdtempSync(join(tmpdir(), "ducky-demo-"));
  const chrome = spawn(
    process.env.CHROME || "google-chrome",
    [
      "--headless=new",
      "--remote-debugging-port=0",
      `--user-data-dir=${profile}`,
      "--hide-scrollbars",
      "--no-first-run",
      "--disable-extensions",
      `--force-device-scale-factor=${scale}`,
      "about:blank",
    ],
    { stdio: ["ignore", "ignore", "pipe"] },
  );
  const endpoint = await new Promise((done, fail) => {
    let seen = "";
    chrome.stderr.on("data", (chunk) => {
      seen += chunk;
      const found = seen.match(/DevTools listening on (ws:\/\/\S+)/);
      if (found) done(found[1]);
    });
    chrome.on("exit", (code) => fail(new Error(`chrome exited (${code}) before it was ready:\n${seen}`)));
  });
  const port = new URL(endpoint).port;
  const pages = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
  const socket = new WebSocket(pages.find((page) => page.type === "page").webSocketDebuggerUrl);
  await new Promise((done, fail) => {
    socket.onopen = done;
    socket.onerror = fail;
  });
  let next = 0;
  const waiting = new Map();
  const listeners = new Map();
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    if (message.id !== undefined) {
      const { done, fail } = waiting.get(message.id);
      waiting.delete(message.id);
      if (message.error) fail(new Error(message.error.message));
      else done(message.result);
    } else listeners.get(message.method)?.(message.params);
  };
  const send = (method, params = {}) =>
    new Promise((done, fail) => {
      waiting.set(++next, { done, fail });
      socket.send(JSON.stringify({ id: next, method, params }));
    });
  const once = (method) => new Promise((done) => listeners.set(method, done));
  const close = () => {
    socket.close();
    chrome.kill();
    rmSync(profile, { recursive: true, force: true, maxRetries: 5 });
  };
  return { send, once, close };
}

async function open(scale) {
  const browser = await launch(scale);
  const { send, once } = browser;
  await send("Page.enable");
  await send("Runtime.enable");
  const loaded = once("Page.loadEventFired");
  await send("Page.navigate", { url: `${pathToFileURL(join(here, "demo.html"))}?capture` });
  await loaded;
  const evaluate = async (expression) => {
    const { result, exceptionDetails } = await send("Runtime.evaluate", {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    if (exceptionDetails) throw new Error(exceptionDetails.exception?.description || exceptionDetails.text);
    return result.value;
  };
  const size = async (width, height) =>
    send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: scale, mobile: false });
  const shot = async (file) => {
    const { data } = await send("Page.captureScreenshot", { format: "png" });
    writeFileSync(file, Buffer.from(data, "base64"));
  };
  const demo = await evaluate("({ duration: DEMO.duration, width: DEMO.width, height: DEMO.height })");
  await size(demo.width, demo.height);
  // Warm the fonts: the first glyph drawn in a face is the one that loads it.
  await evaluate("DEMO.renderAt(DEMO.duration / 2); document.fonts.ready.then(() => true)");
  return { ...browser, evaluate, size, shot, demo };
}

if (mode === "frames") {
  const fps = Number(rest[0] || 20);
  const page = await open(Number(rest[1] || 2));
  const out = resolve(target);
  mkdirSync(out, { recursive: true });
  const count = Math.floor((page.demo.duration / 1000) * fps);
  for (let frame = 0; frame < count; frame++) {
    await page.evaluate(`DEMO.renderAt(${(frame * 1000) / fps})`);
    await page.shot(join(out, `${String(frame).padStart(4, "0")}.png`));
  }
  console.log(`${count} frames at ${fps}fps (${(page.demo.duration / 1000).toFixed(2)}s) in ${out}`);
  page.close();
} else if (mode === "still") {
  const page = await open(Number(rest[1] || 2));
  await page.evaluate(`DEMO.renderAt(${Number(rest[0] || 0)})`);
  await page.shot(resolve(target));
  page.close();
} else if (mode === "panel" || mode === "social") {
  const draw = mode === "panel" ? "DEMO.renderPanel()" : "DEMO.renderSocial()";
  const page = await open(Number(rest[0] || 2));
  const { width, height } = await page.evaluate(draw);
  await page.size(width, height);
  await page.evaluate(draw);
  await page.shot(resolve(target));
  page.close();
} else if (mode === "info") {
  const page = await open(1);
  console.log(JSON.stringify(await page.evaluate("({ timeline: DEMO.timeline, events: DEMO.events })"), null, 1));
  page.close();
} else {
  console.error(`unknown mode ${mode}`);
  process.exit(1);
}
