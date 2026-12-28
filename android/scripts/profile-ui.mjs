#!/usr/bin/env node
// Measure what the app's screens cost, in an Android emulator, against a
// throwaway Trill with a made-up library. See "Profiling the screens" in
// android/README.md. It only ever talks to the emulator it starts.
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { createServer } from "node:net";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { parseArgs } from "node:util";
import { stock, sweep, web as mediaServer } from "./profile-views.mjs";

const ROOT = path.resolve(import.meta.dirname, "../..");
const { values: opt } = parseArgs({ options: {
  avd: { type: "string", default: "trill-profile" },
  apk: { type: "string", default: path.join(ROOT, "android/app/build/outputs/apk/play/debug/app-play-debug.apk") },
  web: { type: "string", multiple: true, default: [] }, // folders with app.js and app.css to try in place of the APK's
  albums: { type: "string", default: "1800" },
  seconds: { type: "string", default: "20" },
  screens: { type: "string", default: "now,albums,scroll,lyrics,paused" },
  port: { type: "string", default: "5582" },
  gpu: { type: "string", default: "host" },
  json: { type: "string" },
  views: { type: "string" }, // "all", or part of the names of the views to measure
  states: { type: "string", default: "playing,stopped,scrolling,hidden,asleep" },
} });
const seconds = Number(opt.seconds), albums = Number(opt.albums), serial = `emulator-${opt.port}`;
const cache = process.env.TRILL_PROFILE_CACHE || path.join(process.env.XDG_CACHE_HOME || path.join(os.homedir(), ".cache"), "trill/profile");
const sdk = process.env.ANDROID_HOME;
if (!sdk) throw new Error("Set ANDROID_HOME to an SDK with the emulator and a system image");
const everyView = opt.views != null;
let login; // the made-up person for --views
const APP = "com.trillplayer.android", PLAYER = "02:18:92:00:0f:01";
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const adb = (...args) => execFileSync(path.join(sdk, "platform-tools/adb"), ["-s", serial, ...args], { encoding: "utf8", maxBuffer: 1 << 28, timeout: 120_000, stdio: ["ignore", "pipe", "ignore"] });
const sh = (command) => adb("shell", command);
async function until(what, check, limit = 60) {
  for (const end = Date.now() + limit * 1000; Date.now() < end; await sleep(500)) {
    try { const value = await check(); if (value) return value; } catch {}
  }
  throw new Error(`Gave up waiting for ${what}`);
}
const freePort = () => new Promise((done) => { const s = createServer().listen(0, "127.0.0.1", () => { const { port } = s.address(); s.close(() => done(port)); }); });

// One long song with lyrics, then as many small albums as asked for.
async function library() {
  const root = path.join(cache, `tagged-${albums}`);
  if (fs.existsSync(path.join(root, ".done"))) return root;
  console.log(`Making a library of ${albums} albums in ${root}`);
  const ffmpeg = (...args) => new Promise((done, fail) => spawn("ffmpeg", ["-v", "error", "-y", ...args], { stdio: "inherit" })
    .on("close", (code) => code ? fail(new Error("ffmpeg failed")) : done()).on("error", fail));
  fs.mkdirSync(root, { recursive: true });
  const covers = await Promise.all(Array.from({ length: 24 }, async (_, i) => {
    const file = path.join(root, `cover${i}.jpg`);
    await ffmpeg("-f", "lavfi", "-i", `mandelbrot=s=600x600:start_scale=${.4 + i / 12}`, "-frames:v", "1", file);
    return file;
  }));
  // Spread over the alphabet the way real titles are, as the list has a section for each letter.
  const words = "Songs Silver Summer Street Stars Bright Blue Best Black Midnight Moon Music Christmas City Crazy Later Love Live Heart Home High Paper People Party Tomorrow Time Tall Dancing Dream Down Greatest Golden Red River Wild Winter World Forever Fire Never Night Island Into Everything Echo Another All One Open Just Jazz Kind Under Very Yellow Zero 1999 Queen Xanadu".split(" ");
  const make = async (i) => {
    const name = i ? `${words[i % words.length]} Record ${i}` : "A Long Song", dir = path.join(root, `Artist ${i % 300}`, name);
    fs.mkdirSync(dir, { recursive: true });
    await ffmpeg("-f", "lavfi", "-i", `sine=frequency=440:duration=${i ? 2 : 900}:sample_rate=22050`, "-metadata", `title=${i ? "Song" : name}`,
      "-metadata", `artist=Artist ${i % 300}`, "-metadata", `album=${name}`, "-metadata", "track=1",
      "-metadata", `genre=${["Rock", "Pop", "Jazz", "Folk", "Electronic", "Christmas"][i % 41 ? i % 5 : 5]}`, "-metadata", `date=${1960 + i % 65}`, path.join(dir, "01.flac"));
    fs.copyFileSync(covers[i % covers.length], path.join(dir, "cover.jpg"));
    if (!i) fs.writeFileSync(path.join(dir, "01.lrc"), Array.from({ length: 290 }, (_, n) =>
      `[${String(Math.floor(n * 3 / 60)).padStart(2, "0")}:${String(n * 3 % 60).padStart(2, "0")}.00]This is the line sung at second ${n * 3}\n`).join(""));
  };
  let next = 0;
  await Promise.all(Array.from({ length: os.availableParallelism() }, async () => { while (next < albums) await make(next++); }));
  covers.forEach((file) => fs.rmSync(file));
  fs.writeFileSync(path.join(root, ".done"), "");
  return root;
}

const children = [], start = (command, args, log, options = {}) => {
  const out = fs.openSync(path.join(cache, log), "w"), child = spawn(command, args, { stdio: ["ignore", out, out], ...options });
  children.push(child);
  return child;
};

class Page {
  static async open(port) {
    const target = await until("the app's page", async () => (await (await fetch(`http://127.0.0.1:${port}/json`)).json()).find((x) => x.type === "page"));
    const page = new Page(); page.id = 0; page.waiting = new Map(); page.on = {};
    page.ws = new WebSocket(target.webSocketDebuggerUrl);
    await new Promise((done, fail) => { page.ws.onopen = done; page.ws.onerror = () => fail(new Error("Can't debug the app's page")); });
    page.ws.onmessage = ({ data }) => {
      const m = JSON.parse(data);
      if (m.id) { const w = page.waiting.get(m.id); page.waiting.delete(m.id); m.error ? w.fail(new Error(m.error.message)) : w.done(m.result); }
      else page.on[m.method]?.(m.params);
    };
    return page;
  }
  send(method, params = {}) {
    return new Promise((done, fail) => { this.waiting.set(++this.id, { done, fail }); this.ws.send(JSON.stringify({ id: this.id, method, params })); });
  }
  async js(expression) {
    const r = await this.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
    return r.result.value;
  }
  // The page's own work, in milliseconds a second.
  async trace(ms, during) {
    const events = [];
    this.on["Tracing.dataCollected"] = ({ value }) => events.push(...value);
    await this.send("Tracing.start", { transferMode: "ReportEvents", traceConfig: { includedCategories: ["devtools.timeline", "disabled-by-default-devtools.timeline"] } });
    const from = Date.now();
    while (Date.now() - from < ms) await (during ? during() : sleep(100));
    const span = Date.now() - from, done = new Promise((r) => (this.on["Tracing.tracingComplete"] = r));
    await this.send("Tracing.end"); await done;
    const mains = new Set(events.filter((e) => e.name === "thread_name" && e.args.name === "CrRendererMain").map((e) => `${e.pid}/${e.tid}`));
    const main = events.filter((e) => e.ph === "X" && mains.has(`${e.pid}/${e.tid}`));
    const sum = (...names) => main.filter((e) => names.includes(e.name)).reduce((t, e) => t + e.dur, 0) / span;
    return { "page ms/s": sum("RunTask", "ThreadControllerImpl::RunTask") / (sum("RunTask") && sum("ThreadControllerImpl::RunTask") ? 2 : 1), "style ms/s": sum("UpdateLayoutTree"), "layout ms/s": sum("Layout"), "commit ms/s": sum("Commit"),
      "biggest restyle": Math.max(0, ...main.filter((e) => e.name === "UpdateLayoutTree").map((e) => e.args.elementCount || 0)) };
  }
}

// Processor time by process, as a share of one core.
function usage() {
  const out = sh(`cat /proc/uptime; for p in $(pgrep -f ${APP}); do echo "$p $(tr '\\0' ' ' </proc/$p/cmdline | cut -c1-90) | $(cat /proc/$p/stat)"; done; dumpsys gfxinfo ${APP} | grep 'Total frames'`);
  const at = { app: 0, page: 0 };
  for (const line of out.split("\n")) {
    const m = line.match(/^\d+ (com\.trillplayer\.android\S*).*\| .*\) \S (.*)/);
    if (!m || m[1].includes(":engine")) continue;
    const f = m[2].split(" ");
    at[m[1].includes("sandboxed") ? "page" : "app"] += Number(f[10]) + Number(f[11]);
  }
  return { ...at, up: Number(out.split(" ")[0]), frames: Number(out.match(/Total frames rendered: (\d+)/)?.[1] || 0) };
}

async function measure(page, during) {
  const a = usage(), end = Date.now() + seconds * 1000;
  while (Date.now() < end) await (during ? during() : sleep(200));
  const b = usage(), t = b.up - a.up, traced = await page.trace(5000, during);
  return { "app %": (b.app - a.app) / t, "page %": (b.page - a.page) / t, "total %": (b.app + b.page - a.app - a.page) / t, "frames/s": (b.frames - a.frames) / t, ...traced };
}

// The APK with another version's app.js and app.css in it. (The WebView's
// debugger can't swap files that the app itself serves.)
function repack(web) {
  const tools = path.join(buildTools(), "/"), work = path.join(data, "apk");
  fs.rmSync(work, { recursive: true, force: true });
  fs.mkdirSync(path.join(work, "assets/ui"), { recursive: true });
  for (const file of ["app.js", "app.css"]) fs.copyFileSync(path.join(web, file), path.join(work, "assets/ui", file));
  fs.copyFileSync(opt.apk, path.join(work, "in.apk"));
  const step = (command, args) => execFileSync(command, args, { cwd: work, stdio: ["ignore", "ignore", "inherit"] });
  step("zip", ["-q", "in.apk", "assets/ui/app.js", "assets/ui/app.css"]);
  step(`${tools}zipalign`, ["-P", "16", "4", "in.apk", "out.apk"]);
  step(`${tools}apksigner`, ["sign", "--ks", path.join(os.homedir(), ".android/debug.keystore"), "--ks-pass", "pass:android", "out.apk"]);
  return path.join(work, "out.apk");
}
function buildTools() {
  const dir = path.join(process.env.TRILL_BUILD_TOOLS || path.join(sdk, "build-tools"));
  if (fs.existsSync(path.join(dir, "zipalign"))) return dir;
  const newest = fs.existsSync(dir) && fs.readdirSync(dir).sort((a, b) => a.localeCompare(b, "en", { numeric: true })).at(-1);
  if (!newest) throw new Error("--web needs the SDK's build-tools: set TRILL_BUILD_TOOLS");
  return path.join(dir, newest);
}

async function run(label, web, port) {
  sh(`pm uninstall ${APP} || true`); // a fresh start: it remembers the last run's server
  adb("install", "-g", web ? repack(web) : opt.apk);
  sh(`am start -W -n ${APP}/.MainActivity`);
  const pid = await until("the app", () => sh(`pidof ${APP}`).trim());
  const local = await freePort();
  adb("forward", `tcp:${local}`, `localabstract:webview_devtools_remote_${pid}`);
  const page = await Page.open(local), rpc = (...command) => page.js(`rpc(${JSON.stringify(PLAYER)}, ${JSON.stringify(command)})`);
  // The app asks for the server's address. 10.0.2.2 is this computer.
  await until("the app's first page", () => page.js(`!!document.querySelector(".android-connect input")`));
  await page.js(`(() => { const f = document.querySelector(".android-connect"); f.querySelector("input").value = "http://10.0.2.2:${port}"; f.requestSubmit(); })()`);
  if (web) {
    const loaded = await page.js(`fetch("/ui/app.css").then((r) => r.text())`);
    if (loaded !== fs.readFileSync(path.join(web, "app.css"), "utf8")) throw new Error(`The app isn't running the files in ${web}`);
  }
  if (login) {
    await until("someone to choose", () => page.js(`!!document.querySelector(".who-card")`));
    await page.js(`webFetch("/api/login", { method: "POST", headers: { "content-type": "application/json" }, body: ${JSON.stringify(JSON.stringify(login))} }).then(() => location.reload())`);
    await sleep(2500);
  }
  await until("the player", () => page.js(`S.players.some((p) => p.playerid === ${JSON.stringify(PLAYER)})`));
  await page.js(`choosePlayer(${JSON.stringify(PLAYER)})`);
  const long = (await rpc("albums", 0, 1, "search:A Long Song")).albums_loop[0];
  await rpc("playlistcontrol", "cmd:load", `album_id:${long.id}`);
  await until("playback", () => page.js(`S.status?.mode === "play"`));
  const go = async (hash) => { await page.js(`location.hash = ${JSON.stringify(hash)}`); await sleep(6000); };
  const pane = (which) => page.js(`if (!view.classList.contains("show-${which}")) document.querySelector(".now-pane-toggle").click()`);
  const swipe = async () => { await page.send("Input.synthesizeScrollGesture", { x: 200, y: 600, yDistance: -1400, speed: 2600, gestureSourceType: "touch" }); await sleep(500); };
  const screens = {
    now: async () => { await go("#/now"); await pane("queue"); await sleep(1000); return measure(page); },
    albums: async () => { await go("#/music/albums"); return { tiles: await page.js(`document.querySelectorAll("[data-album]").length`), ...await measure(page) }; },
    scroll: async () => { await go("#/music/albums"); return measure(page, swipe); },
    lyrics: async () => { await go("#/now"); await pane("words"); await sleep(1000); return measure(page); },
    paused: async () => { await go("#/now"); await rpc("pause", 1); await sleep(2000); return measure(page); },
  };
  if (everyView) {
    const rows = await sweep({ page, rpc, sleep, until, sh, app: APP, seconds, only: opt.views, states: opt.states.split(","), log: path.join(cache, `server-${opt.port}.log`),
      router: fs.readFileSync(path.join(web || path.join(ROOT, "web"), "app.js"), "utf8") });
    page.ws.close(); adb("forward", "--remove", `tcp:${local}`);
    return rows.map((row) => ({ build: label, ...row }));
  }
  const rows = [];
  for (const name of opt.screens.split(",")) {
    const row = await screens[name]();
    rows.push({ build: label, screen: name, ...Object.fromEntries(Object.entries(row).map(([k, v]) => [k, Number(v.toFixed(1))])) });
    console.log(JSON.stringify(rows.at(-1)));
  }
  page.ws.close(); adb("forward", "--remove", `tcp:${local}`);
  return rows;
}

fs.mkdirSync(cache, { recursive: true });
const data = fs.mkdtempSync(path.join(cache, "server-"));
let failed = 0;
const tidy = async () => {
  if (children.length) try { adb("emu", "kill"); } catch {} // ours, never one that was running already
  await sleep(3000);
  await Promise.all(children.filter((c) => c.exitCode == null && c.signalCode == null).map((c) => new Promise((done) => { c.once("exit", done); c.kill(); setTimeout(done, 10_000); })));
  fs.rmSync(data, { recursive: true, force: true });
};
for (const signal of ["SIGINT", "SIGTERM"]) process.on(signal, () => tidy().then(() => process.exit(1)));
try {
  if (spawnSync(path.join(sdk, "platform-tools/adb"), ["devices"], { encoding: "utf8" }).stdout.includes(serial)) throw new Error(`${serial} is already running: choose another --port`);
  const music = await library(), [http, cli, slim] = [await freePort(), await freePort(), await freePort()];
  const emulator = start(path.join(sdk, "emulator/emulator"), ["-avd", opt.avd, "-port", opt.port, "-no-window", "-no-audio", "-no-boot-anim", "-no-snapshot", "-read-only", "-gpu", opt.gpu], `emulator-${opt.port}.log`);
  emulator.on("exit", (code) => { if (code) console.error(`The emulator stopped (${code}): see ${cache}/emulator-${opt.port}.log`); });
  const media = everyView ? await mediaServer() : null, extra = everyView ? await stock(cache, music) : null;
  fs.mkdirSync(path.join(data, "data"));
  if (extra) fs.cpSync(extra.guides, path.join(data, "data/tours"), { recursive: true });
  // (Nothing here is real, so it mustn't be looked up online.)
  fs.writeFileSync(path.join(data, "trill.toml"), `[cast]\nenabled = false\n[lyrics]\nfetch = false\n[backup]\nkeep = 0\n` + (extra ? `[network]\nprivate_media = ["127.0.0.1:${media.port}"]\n[library]\nclassical_dirs = [${JSON.stringify(extra.classical)}]\n` : ""));
  start(path.join(ROOT, "target/release/trill"), ["--config", path.join(data, "trill.toml"), "--bind", "127.0.0.1", "--http-port", http, "--cli-port", cli,
    "--slimproto-port", slim, "--music", music, "--data-dir", path.join(data, "data"),
    ...(extra ? ["--audiobooks", extra.books, "--log", "debug"] : [])].map(String), `server-${opt.port}.log`);
  const ask = async (...command) => (await (await fetch(`http://127.0.0.1:${http}/jsonrpc.js`, { method: "POST", body: JSON.stringify({ id: 1, method: "slim.request", params: ["", command] }) })).json()).result;
  await until("the library scan", async () => (await ask("albums", 0, 1)).count >= albums, 180);
  start(path.join(ROOT, "slimproto-player/target/debug/slimproto-player"), [`127.0.0.1:${slim}`, PLAYER, "Profile", "--clock"], `player-${opt.port}.log`);
  if (extra) login = await media.fill(`http://127.0.0.1:${http}`, PLAYER, extra);
  await until("the emulator", () => sh("getprop sys.boot_completed").trim() === "1", 240);
  sh("settings put global window_animation_scale 1; svc power stayon true; input keyevent KEYCODE_WAKEUP; wm dismiss-keyguard");
  console.log(sh("getprop ro.build.version.release").trim(), sh("dumpsys webviewupdate | grep -m1 'Current WebView package'").trim());
  await sleep(15_000); // let the system settle after starting
  const rows = [];
  for (const web of opt.web.length ? opt.web : [null]) rows.push(...await run(web ? path.basename(path.resolve(web)) : "apk", web && path.resolve(web), http));
  console.table(rows);
  if (opt.json) fs.writeFileSync(opt.json, JSON.stringify(rows, null, 1));
} catch (error) {
  console.error(error.message); failed = 1;
} finally {
  await tidy();
}
process.exit(failed);
