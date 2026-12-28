// Every view in the app, for profile-ui.mjs --views: a library with something
// on each of them, and what each costs while it's left alone.
import { spawn } from "node:child_process";
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const post = async (url, body, method = "POST", cookie = "") => {
  const reply = await fetch(url, { method, headers: { "Content-Type": "application/json", Cookie: cookie }, body: JSON.stringify(body) });
  const text = await reply.text();
  if (!reply.ok) throw new Error(`${method} ${new URL(url).pathname}: ${reply.status} ${text.slice(0, 200)}`);
  return { json: text ? JSON.parse(text) : null, cookie: (reply.headers.get("set-cookie") || "").split(";")[0] };
};

// Podcast feeds and nothing else. It's on this computer, so no real one is asked.
export async function web() {
  const server = http.createServer((request, reply) => {
    const show = request.url.match(/show(\d+)\.xml/)?.[1];
    if (!show) { reply.writeHead(404); return reply.end(); }
    reply.setHeader("Content-Type", "application/rss+xml");
    reply.end(`<?xml version="1.0"?><rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd"><channel><title>Made-up Show ${show}</title><itunes:author>Nobody</itunes:author><description>A show that doesn't exist.</description>${
      Array.from({ length: 200 }, (_, i) => `<item><title>Episode ${200 - i}</title><guid>${show}-${i}</guid><pubDate>${new Date(Date.UTC(2026, 5, 1) - i * 864e5).toUTCString()}</pubDate><itunes:duration>1800</itunes:duration><description>What happened in episode ${200 - i}.</description><enclosure url="http://127.0.0.1:${server.address().port}/none.mp3" type="audio/mpeg" length="1"/></item>`).join("")}</channel></rss>`);
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  server.unref();
  const { port } = server.address();
  // What needs a running Trill: someone signed in, playlists, stations, shows.
  const fill = async (base, player, { albums }) => {
    const id = (await post(`${base}/api/people`, { name: "Tester", role: "admin", pin: "1234" })).json.id, login = { user_id: id, pin: "1234" };
    const { cookie } = await post(`${base}/api/login`, login);
    const ask = async (...command) => {
      const { json } = await post(`${base}/jsonrpc.js`, { id: 1, method: "slim.request", params: [player, command] }, "POST", cookie);
      if (json.error) throw new Error(`${command.slice(0, 2)}: ${JSON.stringify(json.error)}`);
      return json.result;
    };
    for (let tries = 0; !(await ask("serverstatus", 0, 9)).players_loop?.some((p) => p.playerid === player); tries++) {
      if (tries > 40) throw new Error("The test player didn't connect");
      await new Promise((done) => setTimeout(done, 250));
    }
    for (const plugin of (await (await fetch(`${base}/api/plugins`, { headers: { Cookie: cookie } })).json()).plugins) {
      if (!["bbc", "apple-podcasts", "tours"].includes(plugin.id)) await post(`${base}/api/plugins/${plugin.id}`, { action: "disable" }, "PUT", cookie).catch(() => {});
    }
    await post(`${base}/api/internet-radio`, { action: "enable", enabled: true }, "PUT", cookie);
    for (let i = 1; i <= 40; i++) await post(`${base}/api/internet-radio`, { action: "adopt", title: `Station ${i}`, stream: `http://127.0.0.1:${port}/station${i}`, tags: ["test"], codec: "MP3", bitrate: 128 }, "PUT", cookie);
    for (let i = 1; i <= 8; i++) await ask("podcasts", "subscribe", `url:http://127.0.0.1:${port}/show${i}.xml`);
    const some = (await ask("albums", 0, 400)).albums_loop;
    for (let i = 0; i < 12; i++) {
      await ask("playlistcontrol", "cmd:load", `album_id:${some[i * 30].id}`);
      if (!i) for (const album of some.slice(1, 150)) await ask("playlistcontrol", "cmd:add", `album_id:${album.id}`);
      await ask("savedplaylists", "save", `name:Playlist ${i + 1}`);
    }
    for (const album of some.slice(0, 60)) await ask("favorites", "add", `url:db:album.id=${album.id}`, `title:${album.album}`).catch(() => {});
    await ask("stop"); await ask("playlist", "clear");
    return login;
  };
  return { port, fill };
}

// Audiobooks, classical albums and a ranked guide, kept between runs.
export async function stock(cache, music) {
  const root = path.join(cache, "extras-1"), books = path.join(root, "books"), classical = path.join(root, "classical"), guides = path.join(root, "guides");
  if (!fs.existsSync(path.join(root, ".done"))) {
    console.log("Making audiobooks, classical albums and a guide");
    const jobs = [], tone = (file, seconds, tags) => jobs.push(() => new Promise((done, fail) => {
      fs.mkdirSync(path.dirname(file), { recursive: true });
      spawn("ffmpeg", ["-v", "error", "-y", "-f", "lavfi", "-i", `sine=frequency=330:duration=${seconds}:sample_rate=22050`, ...Object.entries(tags).flatMap(([k, v]) => ["-metadata", `${k}=${v}`]), file], { stdio: "inherit" })
        .on("close", (code) => code ? fail(new Error("ffmpeg failed")) : done()).on("error", fail);
    }));
    for (let b = 1; b <= 40; b++) for (let c = 1; c <= (b === 1 ? 24 : 3); c++) tone(path.join(books, `Writer ${b % 9}`, `Story ${b}`, `${String(c).padStart(2, "0")}.flac`), b === 1 ? 120 : 5,
      { title: `Chapter ${c}`, artist: `Writer ${b % 9}`, album: `Story ${b}`, genre: "Audiobook", track: c, ...(b % 9 === 3 ? { SERIES: "The Long Series", "SERIES-PART": Math.ceil(b / 9) } : {}) });
    const composers = ["Ludwig van Beethoven", "Johann Sebastian Bach", "Wolfgang Amadeus Mozart", "Franz Schubert"];
    for (let a = 0; a < 24; a++) for (let t = 1; t <= 4; t++) tone(path.join(classical, `Recital ${a + 1}`, `0${t}.flac`), 5,
      { title: `Symphony No. ${a % 9 + 1}: Movement ${t}`, artist: `Orchestra ${a % 5}`, album: `${composers[a % 4]}: Symphony No. ${a % 9 + 1}`, composer: composers[a % 4], genre: "Classical", track: t });
    let next = 0;
    await Promise.all(Array.from({ length: os.availableParallelism() }, async () => { while (next < jobs.length) await jobs[next++](); }));
    // The best 400 albums, so covers have award icons.
    const stops = [];
    for (const artist of fs.readdirSync(music).filter((d) => d.startsWith("Artist"))) for (const title of fs.readdirSync(path.join(music, artist))) if (stops.length < 400) stops.push({ section: "Albums", rank: stops.length + 1, album: { artist, title }, text: "It was made for this." });
    fs.mkdirSync(guides, { recursive: true });
    fs.writeFileSync(path.join(guides, "best.tour.json"), JSON.stringify({ trill_guide: 1, id: "best", title: "The Best 400", summary: "Made up.", stops }));
    fs.writeFileSync(path.join(root, ".done"), "");
  }
  return { books, classical, guides };
}

// Name, where it is, and what to do once there. "$x" is filled in by the page.
const click = (selector) => `document.querySelector(${JSON.stringify(selector)}).click()`;
export const VIEWS = [
  ["Search with no results", "#/search/zzzzqq"], // the baseline: a page with nothing on it
  ["Now Playing", "#/now", `view.classList.contains("show-queue") || document.querySelector(".now-pane-toggle").click()`],
  ["Now Playing: lyrics", "#/now", `view.classList.contains("show-words") || document.querySelector(".now-pane-toggle").click()`],
  ["Featured", "#/music"], ["New music", "#/music/new"],
  ["Albums", "#/music/albums", null, { albumLayout: "grid", albumSort: "album" }], ["Albums: list", "#/music/albums", null, { albumLayout: "list" }], ["Albums: by artist", "#/music/albums", null, { albumLayout: "shelves" }],
  ["Artists", "#/music/artists"], ["Genres", "#/music/genres"], ["Years", "#/music/years"], ["Playlists", "#/music/playlists"],
  ["Playlist", "$playlist"], ["Album", "$album"], ["Artist", "$artist"], ["Outside artist", "#/artist/name/Nobody"], ["Mix: genre", "#/mix/genre%3ARock"],
  ["Search", "#/search/Record"], ["Favourites", "#/favourites"], ["Christmas", "#/christmas"],
  ["Classical", "#/classical"], ["Classical: works", "#/classical/works"], ["Classical: performers", "#/classical/performers"], ["Classical: albums", "#/classical/albums"], ["Composer", "$composer"], ["Work", "$work"],
  ["Guides", "#/guides"], ["Guide", "#/guide/best"],
  ["Books", "#/books"], ["Book", "$book"], ["Series", "#/series/The%20Long%20Series"],
  ["Radio", "#/radio"], ["Radio: BBC", "#/radio/provider/bbc"], ["Radio: internet", "#/radio/provider/internet-radio"], ["Radio: podcasts", "#/radio/provider/podcasts"], ["Podcast", "$podcast"], ["Radio: find podcasts", "#/radio/provider/apple-podcasts"],
  ["Medic", "#/medic"], ["Medic: options", "#/medic/options"],
  ...["preferences", "devices", "library", "announcements", "agent", "plugins", "security", "activity"].map((tab) => [`Settings: ${tab}`, `#/settings/${tab}`]), ["Settings: a player", "$player"],
  ["Downloads", "#/downloads"], ["Album wall", "#/music/years", "openRandomGrid({ player: S.pid })"],
  ["Player picker", "#/music/years", "openPicker()"], ["DJ", "#/music/years", "openDjPanel()"], ["Announce", "#/music/years", "openAnnounce()"], ["Ask", "#/music/years", click("#ask-btn")], ["Volume", "#/now", click("#b-volbtn")],
  ["Edit album", "$album", "editAlbum(location.hash.split('/')[2])"], ["Save playlist", "#/now", "savePlaylistDialog(S.pid, S.status?.playlist_timestamp)"], ["Who's listening", "#/music/years", "whoIsListening(true)"],
  // These two take over, so they come last. (Bedtime plays the story even in "stopped".)
  ["Bedtime", "#/now", `rpc(S.pid, ["bedtime", "play", "album_id:" + $book.split("/").at(-1)])`], ["Choose a server", "#/music/years", "mobile.setup()"],
];
// Pages in the router that only send you to another one, or are another name for one.
const ELSEWHERE = new Set(["home", "bbc", "source", "podcasts", "players", "player", "household", "tours", "tour"]);

const PLACES = `(async () => {
  const one = async (...c) => (await rpc(S.pid, c)), at = {}, find = async (name, f) => { try { at[name] = await f(); } catch (e) { at[name] = "undefined: " + e.message; } };
  const long = (await one("albums", 0, 1, "search:A Long Song", "tags:lS")).albums_loop[0];
  at.album = "#/album/" + long.id; at.artist = "#/artist/" + long.artist_id;
  at.player = "#/settings/devices/" + encodeURIComponent(S.pid);
  await find("playlist", async () => "#/playlist/" + (await one("savedplaylists", "list")).playlists.sort((a, b) => b.count - a.count)[0].id);
  await find("book", async () => "#/book/" + (await one("albums", 0, 1, "search:Story 1", "library_id:audiobooks")).albums_loop[0].id);
  const from = async (hash, link) => { location.hash = hash; for (let i = 0; i < 40; i++) { await new Promise((r) => setTimeout(r, 150)); const a = view.querySelector('a[href^="' + link + '"]'); if (a) return a.getAttribute("href"); } throw new Error("no " + link + " on " + hash); };
  await find("work", () => from("#/classical/works", "#/work/"));
  await find("composer", () => from("#/classical", "#/composer/"));
  await find("podcast", () => from("#/radio/provider/podcasts", "#/radio/provider/podcasts/"));
  return at;
})()`;
// Counts the page's own timers and messages to the app.
const COUNTERS = `(() => {
  const n = window.__n = { timers: 0, frames: 0, bridge: 0 };
  const count = (name, key) => { const real = window[name]; window[name] = (f, ...rest) => real.call(window, typeof f === "function" ? function (...a) { n[key]++; return f.apply(this, a); } : f, ...rest); };
  count("setTimeout", "timers"); count("setInterval", "timers"); count("requestAnimationFrame", "frames");
})()`;

export async function sweep({ page, rpc, sleep, until, sh, app, seconds, only, states, log, router }) {
  const start = router.indexOf("async function routeNow"), known = new Set(VIEWS.map(([, hash]) => hash.match(/^#\/([a-z]+)/)?.[1] || hash.slice(1)));
  const missing = [...router.slice(start, router.indexOf("\nasync function", start + 10)).matchAll(/case "([a-z]+)"/g)].map((m) => m[1]).filter((name) => !known.has(name) && !ELSEWHERE.has(name));
  if (missing.length) console.log(`NOT COVERED, add to VIEWS in profile-views.mjs: ${missing.join(", ")}`);

  await page.send("Page.enable"); await page.send("Performance.enable");
  await page.send("Page.addScriptToEvaluateOnNewDocument", { source: COUNTERS });
  const reload = async () => {
    await page.send("Page.reload"); await sleep(2500);
    await until("the page", () => page.js(`!!S.me && !!S.pid && !document.querySelector("dialog[open]")`));
    // (The app's side of the page isn't there yet when a page begins.)
    await page.js(`(() => { const native = window.TrillNative, send = native.postMessage; native.postMessage = function (m) { __n.bridge++; return send.call(native, m); }; })()`);
  };
  await reload();
  const places = await page.js(PLACES), long = places.album.split("/").at(-1);
  // Processor time (hundredths of a second) and times a thread woke, for the app and its page.
  const threads = () => {
    const t = { app: 0, page: 0, wakes: new Map(), frames: 0, up: 0 };
    let kind = "app";
    for (const line of sh(`cat /proc/uptime; for p in $(pgrep -f ${app}); do echo "P $(tr '\\0' ' ' </proc/$p/cmdline)"; cat /proc/$p/stat; grep ^voluntary /proc/$p/task/*/status; done; dumpsys gfxinfo ${app} | grep 'Total frames'`).split("\n")) {
      if (line.startsWith("P ")) kind = !line.startsWith(`P ${app}`) || line.includes(":engine") ? null : line.includes("sandboxed") ? "page" : "app";
      else if (line.includes(":voluntary")) { if (kind) t.wakes.set(line.split(":")[0], Number(line.split(/\s+/)[1])); }
      else if (/^\d+ \(/.test(line)) { const f = line.slice(line.lastIndexOf(")") + 2).split(" "); if (kind) t[kind] += Number(f[11]) + Number(f[12]); }
      else if (/^\d+\.\d+ /.test(line)) t.up = Number(line.split(" ")[0]);
      else if (line.includes("Total frames")) t.frames = Number(line.split(": ")[1]);
    }
    return t;
  };
  const requests = () => fs.readFileSync(log, "utf8").split("\n").filter((l) => / (GET|POST|PUT) \/\S* -> /.test(l)).map((l) => l.match(/ (GET|POST|PUT) (\/\S*)/)[2].replace(/\d+/g, "N"));
  const counters = async () => ({ ...(await page.js("({ ...window.__n })")), ...Object.fromEntries((await page.send("Performance.getMetrics")).metrics.map((m) => [m.name, m.value])) });
  const cost = async (during, awake = true) => {
    const n0 = awake && await counters(), r0 = requests().length, a = threads(), end = Date.now() + seconds * 1000;
    while (Date.now() < end) await (during ? during() : sleep(200));
    const b = threads(), r1 = requests().slice(r0), n1 = awake && await counters(), t = b.up - a.up;
    const row = { "page %": (b.page - a.page) / t, "app %": (b.app - a.app) / t, "total %": (b.page + b.app - a.page - a.app) / t, "wakeups/s": [...b.wakes].reduce((n, [thread, wakes]) => n + wakes - (a.wakes.get(thread) || 0), 0) / t, "frames/s": (b.frames - a.frames) / t, "requests/min": r1.length * 60 / t };
    if (awake) {
      const per = (key) => (n1[key] - n0[key]) / t;
      Object.assign(row, { "timers/s": per("timers"), "bridge/min": per("bridge") * 60, "styles/s": per("RecalcStyleCount"), "layouts/s": per("LayoutCount"), "work ms/s": per("TaskDuration") * 1000 });
      const events = []; page.on["Tracing.dataCollected"] = ({ value }) => events.push(...value);
      await page.send("Tracing.start", { transferMode: "ReportEvents", traceConfig: { includedCategories: ["devtools.timeline"] } });
      const from = Date.now(); while (Date.now() - from < 2000) await (during ? during() : sleep(200));
      const span = Date.now() - from, done = new Promise((r) => (page.on["Tracing.tracingComplete"] = r));
      await page.send("Tracing.end"); await done;
      row["restyled/s"] = events.filter((e) => e.name === "UpdateLayoutTree" && e.ph === "X").reduce((n, e) => n + (e.args.elementCount || 0), 0) / span * 1000;
    }
    const busiest = Object.entries(Object.groupBy(r1, (x) => x)).sort((x, y) => y[1].length - x[1].length).slice(0, 3).map(([k, v]) => `${v.length} ${k}`).join(", ");
    return { ...Object.fromEntries(Object.entries(row).map(([k, v]) => [k, Number(v.toFixed(1))])), requests: busiest };
  };
  const play = async () => { await rpc("playlistcontrol", "cmd:load", `album_id:${long}`); await until("playback", () => page.js(`S.status?.mode === "play"`)); };
  const open = async ([, hash, then, prefs]) => {
    await page.js(`(() => { document.querySelectorAll("dialog[open]").forEach((d) => { d.close(); }); closePicker?.(); document.querySelector("#ask:not([hidden])") && document.querySelector("#ask-btn").click(); })()`);
    for (const [key, value] of Object.entries(prefs || {})) await page.js(`store.set(${JSON.stringify(key)}, ${JSON.stringify(value)})`);
    await page.js(`location.hash = "#/search/zzzzqq"`); await sleep(700);
    const to = hash.startsWith("$") ? places[hash.slice(1)] : hash;
    if (!to || /undefined/.test(to)) throw new Error(`nothing to open (${to})`);
    await page.js(`location.hash = ${JSON.stringify(to)}`); await sleep(2000);
    if (then) await page.js(`(() => { ${then.replace("$book", JSON.stringify(places.book))}; })()`);
    await sleep(2500);
    const wrong = await page.js(`view.innerText.includes("Something went wrong loading this page") ? view.innerText.slice(0, 160) : ""`);
    if (wrong) throw new Error(wrong);
  };
  const views = VIEWS.filter(([name]) => !only || only === "all" || only.split(",").some((x) => name.toLowerCase().includes(x.toLowerCase())) || name === VIEWS[0][0]);
  const rows = [], add = (row) => { rows.push(row); console.log(JSON.stringify(row)); };
  for (const state of states) {
    if (state === "hidden" || state === "asleep") { // another app in front, or the screen off
      for (const playing of [true, false]) for (const view of views.filter(([name]) => only !== "all" || ["Search with no results", "Now Playing", "Now Playing: lyrics", "Albums", "Album wall", "Radio", "Medic", "Settings: devices", "Player picker"].includes(name))) {
        await page.js(`document.hidden`); if (playing) await play(); else await rpc("stop");
        await open(view); sh(`input keyevent ${state === "hidden" ? "KEYCODE_HOME" : "KEYCODE_SLEEP"}`); await sleep(4000);
        add({ view: view[0], state: `${state}, ${playing ? "playing" : "stopped"}`, ...await cost(null, false) });
        sh("input keyevent KEYCODE_WAKEUP; wm dismiss-keyguard"); sh(`am start -W -n ${app}/.MainActivity`); await sleep(2500);
      }
      continue;
    }
    if (state === "stopped") await rpc("stop"); else await play();
    for (const view of views) {
      try {
        if (state !== "stopped" && await page.js(`(S.status?.time || 0) > 700`)) await play();
        await open(view);
        const size = await page.js(`[document.querySelectorAll("*").length, view.scrollHeight / view.clientHeight]`);
        if (state === "scrolling" && size[1] < 3) continue;
        const swipe = async () => { await page.send("Input.synthesizeScrollGesture", { x: 200, y: 600, yDistance: -1400, speed: 2600, gestureSourceType: "touch" }); await sleep(400); };
        add({ view: view[0], state, elements: size[0], ...await cost(state === "scrolling" ? swipe : null) });
        if (["Bedtime", "Choose a server"].includes(view[0])) { await rpc("stop"); await page.js("bedtimeMode.on && exitBedtime()"); await reload(); if (state !== "stopped") await play(); }
      } catch (error) { add({ view: view[0], state, error: error.message.slice(0, 200) }); }
    }
  }
  // Dear next to a page with nothing on it.
  for (const row of rows.filter((r) => !r.error && r.state !== "scrolling")) {
    const idle = rows.find((r) => r.view === VIEWS[0][0] && r.state === row.state), over = [];
    for (const [key, times, plus] of [["total %", 2, 1], ["wakeups/s", 1.6, 25], ["frames/s", 1, 3], ["requests/min", 1, 25], ["restyled/s", 1, 150], ["timers/s", 1, 4]]) if (row[key] > idle[key] * times + plus) over.push(key);
    row.over = over.join(", ");
  }
  return rows;
}
