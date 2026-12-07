// Retake the website's screenshots from a running Trill server.
//
//   npm run screenshots                 every shot, light and dark
//   npm run screenshots -- web-medic    only shots whose names contain this
//
// Each shot is saved as src/assets/screens/<name>-<light|dark>.png. The name
// says what's in it, so it can be retaken when the app changes. The page
// is opened as an agent (a token from agent-tokens, see docs/agent-access.md),
// which has admin rights and skips the "Who's listening?" picker. Nothing is
// played or changed: the shots only look.
//
// TRILL_URL (default http://127.0.0.1:9000), TRILL_AGENT (default claude),
// TRILL_PLAYER (the player for Now Playing shots; default: the one with the
// longest queue), TRILL_TV (the TV's adb address; no TV shot without it).

import { chromium } from "playwright-core";
import { readFileSync } from "node:fs";
import { homedir } from "node:os";

const BASE = process.env.TRILL_URL || "http://127.0.0.1:9000";
const AGENT = process.env.TRILL_AGENT || "claude";
const OUT = new URL("../src/assets/screens/", import.meta.url).pathname;
const rpc = async (player, cmd) => (await (await fetch(`${BASE}/jsonrpc.js`, { method: "POST",
  body: JSON.stringify({ id: 1, method: "slim.request", params: [player, cmd] }) })).json()).result;
async function busiestPlayer() {
  if (process.env.TRILL_PLAYER) return process.env.TRILL_PLAYER;
  let best = null, most = -1;
  for (const p of (await rpc("", ["players", 0, 100])).players_loop || []) {
    const n = (await rpc(p.playerid, ["status", "-", 1])).playlist_tracks || 0;
    if (n > most) { most = n; best = p.playerid; }
  }
  return best;
}
const STUDIO = await busiestPlayer();

const SHOTS = [
  { name: "web-music-home", about: "Music home: Because you played, recently added, random picks",
    url: "#/music", size: [1440, 900] },
  { name: "web-artist-discovery", about: "Artist page: biography, similar artists with reasons, top tracks with download buttons for missing ones",
    url: "#/artist/923", size: [1440, 1000], wait: 5000 },
  { name: "web-now-playing-lyrics", about: "Now Playing with synced lyrics and the queue",
    url: "#/now", size: [1440, 900], player: STUDIO, wait: 4000 },
  { name: "web-ask-tour-plan", about: "The Ask panel: a planned tour of discovery through the library",
    url: "#/artist/923", size: [1440, 900], wait: 3000, js: "askOpen(2)" },
  { name: "web-audiobook", about: "An audiobook page: place, parts, series and synopsis",
    url: "#/book/2265", size: [1440, 900], wait: 3000 },
  { name: "web-medic", about: "Settings → Medic: library health findings with fixes",
    url: "#/settings/medic", size: [1440, 1000], wait: 3000 },
  { name: "web-phone-now-playing", about: "The web app on a phone: Now Playing",
    url: "#/now", size: [390, 844], player: STUDIO, wait: 4000 },
];

const token = readFileSync(`${homedir()}/.config/trill/agent-tokens`, "utf8").split("\n")
  .map((l) => l.trim().split(/\s+/)).find((p) => p[0] === AGENT)?.[1];
if (!token) throw new Error(`No ${AGENT} line in agent-tokens`);
const only = process.argv[2];

// The TV app (Android TV, one theme): captured over adb, only when Trill is
// the app on screen, so nothing on the TV is changed.
const TV = process.env.TRILL_TV;
const TV_SHOTS = [{ name: "tv-now-playing-lyrics", about: "The TV app's Now Playing with lyrics beside the cover" }];
for (const shot of TV_SHOTS.filter((s) => TV && (!only || s.name.includes(only)))) {
  const { execFileSync } = await import("node:child_process");
  const { writeFileSync } = await import("node:fs");
  const adb = (...args) => execFileSync("adb", ["-s", TV, ...args], { maxBuffer: 64 << 20, timeout: 30000 });
  try {
    const focus = adb("shell", "dumpsys window | grep mCurrentFocus").toString();
    if (!focus.includes("com.trillplayer.tv")) { console.log(`${shot.name}: skipped, Trill isn't on the TV's screen`); continue; }
    writeFileSync(`${OUT}${shot.name}.png`, adb("exec-out", "screencap", "-p"));
    console.log(`${shot.name}.png  (${shot.about})`);
  } catch (e) { console.log(`${shot.name}: skipped (${e.message.split("\n")[0]})`); }
}

const browser = await chromium.launch();
for (const shot of SHOTS.filter((s) => !only || s.name.includes(only))) {
  for (const theme of ["light", "dark"]) {
    const [width, height] = shot.size;
    const ctx = await browser.newContext({ viewport: { width, height }, deviceScaleFactor: 2, colorScheme: theme,
      extraHTTPHeaders: { Authorization: `Bearer ${token}` }, isMobile: width < 600, hasTouch: width < 600 });
    if (shot.player) await ctx.addInitScript((p) => localStorage.setItem("player", p), shot.player);
    const page = await ctx.newPage();
    page.on("pageerror", (e) => console.error(`  ${shot.name}: ${e.message}`));
    await page.goto(`${BASE}/${shot.url}`, { waitUntil: "domcontentloaded" });
    await page.waitForTimeout(shot.wait || 2500);
    if (shot.js) { await page.evaluate(shot.js); await page.waitForTimeout(2500); }
    await page.screenshot({ path: `${OUT}${shot.name}-${theme}.png` });
    await ctx.close();
    console.log(`${shot.name}-${theme}.png  (${shot.about})`);
  }
}
await browser.close();
