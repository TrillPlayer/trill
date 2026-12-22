// Started by test-volume-sliders.py with a port and two grouped players. Runs
// the slider code from web/app.js with stand-in elements against that server.
import { readFileSync } from "node:fs";

const [port, A, B] = process.argv.slice(2);
const src = readFileSync(new URL("../web/app.js", import.meta.url), "utf8");
const cut = (from, to) => {
  const start = src.indexOf(from), end = src.indexOf(to, start);
  if (start < 0 || end < 0) throw new Error(`web/app.js has changed: can't find ${start < 0 ? from : to}`);
  return src.slice(start, end);
};
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
class Element extends EventTarget { value = 0; textContent = ""; matches() { return false; } }
const elements = {}, $ = (selector) => (elements[selector] ??= new Element());
const S = { pid: A, status: null, volDrag: false };
let replyDelay = () => 0, eventDelay = 0, sent = [], jumps = [], expected = null;

async function request(player, command, signal) {
  const reply = await fetch(`http://127.0.0.1:${port}/jsonrpc.js`, { method: "POST", signal,
    headers: { "content-type": "application/json" }, body: JSON.stringify({ id: 1, method: "slim.request", params: [player, command] }) });
  return (await reply.json()).result || {};
}
async function rpc(player, command, { signal } = {}) {
  if (command[0] === "mixer") sent.push(Date.now());
  const result = await request(player, command, signal);
  await sleep(replyDelay());
  return result;
}
const volume = async (player) => (await request(player, ["mixer", "volume", "?"]))._volume;

const sliders = cut("let volSending", "function setPopupVolume");
const guard = cut("    if (volLatest.has(S.pid))", "    S.status = st;");
const card = cut("      oninput: (event) => sendVolume", "\n    const power").replace(/\}\);\s*$/, "");
const app = new Function("$", "S", "rpc", "volumeAvailable", "refreshStatus", "toast", `${sliders}
  return {
    apply(st) {
      ${guard}
      S.status = st;
      if (!S.volDrag) { $("#b-vol").value = selectedVolume(); paintVolumePopup(selectedVolume()); }
    },
    card: (id) => ({ ${card} }),
  };`)($, S, rpc, () => true, () => rpc(A, ["status", "-", 1]).then((st) => app.apply(st)), console.error);

const events = await fetch(`http://127.0.0.1:${port}/events?tags=a&player=${encodeURIComponent(A)}`);
(async () => {
  let text = "";
  for await (const part of events.body.pipeThrough(new TextDecoderStream())) {
    text += part;
    for (let end; (end = text.indexOf("\n\n")) >= 0; text = text.slice(end + 2)) {
      const event = text.slice(0, end);
      if (!/^event: ?status/m.test(event)) continue;
      const status = JSON.parse(event.match(/^data: ?(.*)$/m)[1]);
      setTimeout(() => {
        app.apply(status);
        const shown = Number($("#b-vol").value);
        if (expected != null && shown !== expected) jumps.push(shown);
      }, eventDelay);
    }
  }
})().catch(() => {});
await sleep(500);
app.apply(await request(A, ["status", "-", 1]));

const main = { player: A, other: B,
  input(v) { $("#b-vol").value = expected = v; $("#b-vol").dispatchEvent(new Event("input")); },
  change() { $("#b-vol").dispatchEvent(new Event("change")); } };
const cardFor = (player, other) => {
  const handlers = app.card(player), target = { value: 0 };
  return { player, other, input(v) { target.value = v; handlers.oninput({ target }); }, change() { handlers.onchange({ target }); } };
};
let failed = 0;
function report(ok, text) { if (!ok) failed++; console.log(ok ? "ok  " : "FAIL", text); }

async function run(name, slider, steps, gap) {
  sent = []; jumps = []; expected = null;
  const other = await volume(slider.other);
  for (const v of steps) { slider.input(v); await sleep(gap); }
  slider.change();
  await sleep(2000 + eventDelay);
  const last = steps.at(-1), landed = await volume(slider.player);
  const closest = Math.min(...sent.slice(1).map((at, i) => at - sent[i]));
  const ok = landed === last && !jumps.length && closest >= 75 && await volume(slider.other) === other
    && (slider !== main || Number($("#b-vol").value) === last);
  report(ok, `${name}: ${steps.length} moves, ${sent.length} sent, ended at ${landed} of ${last}, jumped to [${jumps}]`);
}
const drag = Array.from({ length: 60 }, (_, i) => 21 + Math.round(i * 50 / 59));
for (const [server, replies, late] of [
  ["prompt server", () => 0, 0],
  ["everything 300 ms late", () => 300, 300],
  ["uneven replies, events 700 ms late", () => Math.random() * 250, 700],
]) {
  replyDelay = replies; eventDelay = late;
  for (const [kind, slider] of [["main slider", main], ["player card", cardFor(B, A)], ["selected player's card", cardFor(A, B)]]) {
    await run(`${kind}, drag, ${server}`, slider, drag, 16);
    await run(`${kind}, flick, ${server}`, slider, [60, 35, 12], 8);
    await run(`${kind}, tap, ${server}`, slider, [44], 0);
  }
}
replyDelay = () => 0; eventDelay = 0; expected = null;
const one = cardFor(A, B), two = cardFor(B, A);
for (let i = 1; i <= 60; i++) { one.input(i); two.input(100 - i); await sleep(16); }
one.change(); two.change();
await sleep(600);
report(await volume(A) === 60 && await volume(B) === 40, "two sliders at once");
process.exit(failed ? 1 : 0);
